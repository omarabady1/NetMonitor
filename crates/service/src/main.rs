//! NetMonitor service executable and console diagnostic frontend.

mod rules_file;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use engine::aggregator::RateAggregator;
use engine::format::{format_bytes, format_speed};
use engine::policy::PolicySnapshot;
use platform_windows::{Monitor, MonitorHandle, is_elevated};
use protocol::Snapshot;
use rules_file::RulesWatcher;
use tracing_subscriber::EnvFilter;

const TOP_APPS_LIMIT: usize = 15;
const TICK_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Parser)]
#[command(name = "netmonitor-service", about = "NetMonitor background service")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Runs live per-application traffic monitoring and shaping in the console.
    Console {
        /// Exit after printing this many 1-second ticks.
        #[arg(long)]
        ticks: Option<u64>,
        /// Append ticks with timestamp headers instead of clearing the screen.
        #[arg(long)]
        plain: bool,
        /// Optional JSON file containing shaping rules, reloaded on change.
        #[arg(long)]
        rules: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    init_tracing();
    let cli = Cli::parse();
    match cli.command {
        Commands::Console {
            ticks,
            plain,
            rules,
        } => run_console_entry(ticks, plain, rules),
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .init();
}

fn run_console_entry(
    ticks: Option<u64>,
    plain: bool,
    rules_path: Option<PathBuf>,
) -> ExitCode {
    if !is_elevated() {
        eprintln!("Run this from an Administrator terminal");
        return ExitCode::from(1);
    }
    match run_console(ticks, plain, rules_path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %err, "console monitor failed");
            eprintln!("Error: {err:#}");
            ExitCode::from(1)
        }
    }
}

fn run_console(
    max_ticks: Option<u64>,
    plain: bool,
    rules_path: Option<PathBuf>,
) -> Result<()> {
    let running = Arc::new(AtomicBool::new(true));
    let signal_flag = Arc::clone(&running);
    ctrlc::set_handler(move || {
        signal_flag.store(false, Ordering::SeqCst);
    })
    .context("failed to install Ctrl+C handler")?;

    let monitor =
        Monitor::start().context("failed to start network monitor")?;
    let resolver = monitor.resolver();
    let mut watcher = rules_path.map(RulesWatcher::new);
    let mut current_policy = PolicySnapshot::default();
    if let Some(w) = watcher.as_mut() {
        current_policy = w.load_initial();
        apply_policy_logged(&monitor, current_policy.clone());
    }

    let mut aggregator = RateAggregator::new();
    let mut last_tick = Instant::now();
    let mut tick_count = 0u64;

    while running.load(Ordering::SeqCst) {
        sleep_interruptible(TICK_INTERVAL, &running);
        if !running.load(Ordering::SeqCst) {
            break;
        }
        if let Some(w) = watcher.as_mut()
            && let Some(updated) = w.poll_change()
        {
            current_policy = updated;
            apply_policy_logged(&monitor, current_policy.clone());
        }

        let now = Instant::now();
        let elapsed = now.duration_since(last_tick);
        last_tick = now;

        let counters = monitor.take_counters();
        let snapshot = aggregator.tick(
            counters,
            elapsed,
            resolver.as_ref(),
            unix_now_ms(),
        );
        render_snapshot(
            &snapshot,
            &current_policy,
            monitor.is_shaping_active(),
            plain,
        )?;

        tick_count += 1;
        if let Some(limit) = max_ticks
            && tick_count >= limit
        {
            break;
        }
    }
    Ok(())
}

fn apply_policy_logged(monitor: &MonitorHandle, policy: PolicySnapshot) {
    if let Err(err) = monitor.apply_policy(policy) {
        tracing::error!(error = %err, "failed to apply shaping policy");
    }
}

fn sleep_interruptible(duration: Duration, running: &AtomicBool) {
    let deadline = Instant::now() + duration;
    while running.load(Ordering::SeqCst) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn render_snapshot(
    snapshot: &Snapshot,
    policy: &PolicySnapshot,
    shaping_active: bool,
    plain: bool,
) -> Result<()> {
    let mut out = io::stdout().lock();
    if plain {
        writeln!(out, "=== tick ts={}ms ===", snapshot.timestamp_ms)?;
    } else {
        write!(out, "\x1B[2J\x1B[H")?;
    }

    let shaper_label = if policy.paused {
        "PAUSED"
    } else if shaping_active {
        "ACTIVE"
    } else {
        "OFF"
    };

    writeln!(
        out,
        "NetMonitor [Shaper: {}] | Down: {:>11} | Up: {:>11}",
        shaper_label,
        format_speed(snapshot.total_down_bps),
        format_speed(snapshot.total_up_bps),
    )?;
    writeln!(
        out,
        "{:<24} {:>11} {:>11} {:>10} {:>10}  {:<12} PIDs",
        "Application", "Down/s", "Up/s", "Sess Down", "Sess Up", "Limit"
    )?;
    writeln!(out, "{}", "-".repeat(92))?;

    for app in snapshot.apps.iter().take(TOP_APPS_LIMIT) {
        let name = truncate(&app.display_name, 24);
        let pids = format_pids(&app.pids);
        let limit = format_rule_tag(policy, &app.app_key);
        writeln!(
            out,
            "{:<24} {:>11} {:>11} {:>10} {:>10}  {:<12} {}",
            name,
            format_speed(app.down_bps),
            format_speed(app.up_bps),
            format_bytes(app.session_down),
            format_bytes(app.session_up),
            truncate(&limit, 12),
            pids,
        )?;
    }
    out.flush()?;
    Ok(())
}

fn format_rule_tag(
    policy: &PolicySnapshot,
    app_key: &protocol::AppKey,
) -> String {
    let Some(rule) = policy.rules.get(app_key).filter(|r| r.enabled) else {
        return "-".to_string();
    };
    if rule.blocked {
        return "BLOCKED".to_string();
    }
    match (rule.down_limit_bps, rule.up_limit_bps) {
        (Some(d), Some(u)) => {
            format!("D:{} U:{}", format_speed(d), format_speed(u))
        }
        (Some(d), None) => format!("D:{}", format_speed(d)),
        (None, Some(u)) => format!("U:{}", format_speed(u)),
        (None, None) => "-".to_string(),
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() && max_chars >= 3 {
        let short: String = prefix.chars().take(max_chars - 3).collect();
        format!("{short}...")
    } else {
        prefix
    }
}

fn format_pids(pids: &[u32]) -> String {
    if pids.is_empty() {
        return "-".to_string();
    }
    let shown: Vec<String> =
        pids.iter().take(4).map(|p| p.to_string()).collect();
    if pids.len() > 4 {
        format!("{}, +{}", shown.join(","), pids.len() - 4)
    } else {
        shown.join(",")
    }
}
