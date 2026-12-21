//! NetMonitor service executable supporting Windows SCM and console modes.

mod ipc;
mod rules_file;
mod runtime;
mod state;
mod win_service;

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use platform_windows::is_elevated;
use protocol::PIPE_NAME;
use runtime::{DEFAULT_DB_PATH, RuntimeConfig};
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "netmonitor-service", about = "NetMonitor background service")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Runs live monitoring, shaping, and IPC interactively in the console.
    Console {
        /// Exit after printing this many 1-second ticks.
        #[arg(long)]
        ticks: Option<u64>,
        /// Append ticks with timestamp headers instead of clearing the screen.
        #[arg(long)]
        plain: bool,
        /// Optional JSON rules file override, reloaded on change.
        #[arg(long)]
        rules: Option<PathBuf>,
        /// SQLite database path.
        #[arg(long, default_value = DEFAULT_DB_PATH)]
        db: PathBuf,
    },
    /// Runs as a Windows Service under the Service Control Manager.
    Service,
    /// Installs and starts the NetMonitor Windows Service (Admin required).
    Install,
    /// Stops and removes the NetMonitor Windows Service (Admin required).
    Uninstall,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Commands::Service => match win_service::run_as_service() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("Error: {err:#}");
                ExitCode::from(1)
            }
        },
        Commands::Install => {
            init_console_tracing();
            run_elevated_action(win_service::install_service)
        }
        Commands::Uninstall => {
            init_console_tracing();
            run_elevated_action(win_service::uninstall_service)
        }
        Commands::Console {
            ticks,
            plain,
            rules,
            db,
        } => {
            init_console_tracing();
            run_elevated_action(move || run_console(ticks, plain, rules, db))
        }
    }
}

fn init_console_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .try_init();
}

fn run_elevated_action(action: impl FnOnce() -> Result<()>) -> ExitCode {
    if !is_elevated() {
        eprintln!("Run this from an Administrator terminal");
        return ExitCode::from(1);
    }
    match action() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %err, "command failed");
            eprintln!("Error: {err:#}");
            ExitCode::from(1)
        }
    }
}

fn run_console(
    ticks: Option<u64>,
    plain: bool,
    rules: Option<PathBuf>,
    db: PathBuf,
) -> Result<()> {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    ctrlc::set_handler(move || {
        let _ = shutdown_tx.send(true);
    })
    .context("failed to install Ctrl+C handler")?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to build Tokio runtime")?;

    let config = RuntimeConfig {
        db_path: db,
        pipe_name: PIPE_NAME.to_string(),
        rules_file: rules,
        max_ticks: ticks,
        render_console: true,
        plain,
    };
    rt.block_on(runtime::run(config, shutdown_rx))
}
