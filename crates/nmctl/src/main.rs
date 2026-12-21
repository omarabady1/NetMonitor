//! Command-line control client for the NetMonitor background service.

use std::io::{self, Write};
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use clap::{Parser, Subcommand};
use engine::format::{format_bytes, format_speed};
use futures_util::{SinkExt, StreamExt};
use protocol::{
    AppKey, ClientMessage, GlobalLimit, MAX_IPC_FRAME_LEN, PIPE_NAME,
    PROTOCOL_VERSION, RequestPayload, ResponseData, Rule, ServerEvent,
    ServerMessage, Snapshot,
};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use tokio_util::codec::{Framed, LengthDelimitedCodec};

const TOP_APPS_LIMIT: usize = 15;

#[derive(Parser)]
#[command(name = "nmctl", about = "Control the NetMonitor background service")]
struct Cli {
    /// Override the named-pipe path.
    #[arg(long, default_value = PIPE_NAME)]
    pipe: String,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Show service status, global limits, and saved rules.
    Status,
    /// Set download and/or upload speed limits for an executable path.
    Limit {
        /// Executable path or app key (e.g. C:\Windows\System32\curl.exe).
        exe: String,
        /// Download limit (e.g. 500KB, 2MB, none).
        #[arg(long)]
        down: Option<String>,
        /// Upload limit (e.g. 100KB, 1MB, none).
        #[arg(long)]
        up: Option<String>,
    },
    /// Block an application from all internet traffic.
    Block {
        /// Executable path or app key.
        exe: String,
    },
    /// Unblock an application while keeping any configured speed limits.
    Unblock {
        /// Executable path or app key.
        exe: String,
    },
    /// Remove a saved rule for an application.
    Remove {
        /// Executable path or app key.
        exe: String,
    },
    /// Configure or clear machine-wide download/upload speed limits.
    Global {
        /// Global download limit (e.g. 5MB, none).
        #[arg(long)]
        down: Option<String>,
        /// Global upload limit (e.g. 1MB, none).
        #[arg(long)]
        up: Option<String>,
        /// Clear both global limits.
        #[arg(long)]
        clear: bool,
    },
    /// Temporarily pause all bandwidth limits and blocks.
    Pause,
    /// Resume all bandwidth limits and blocks.
    Resume,
    /// Stream live per-application traffic speeds from the service.
    Watch {
        /// Exit after printing this many 1-second ticks.
        #[arg(long)]
        ticks: Option<u64>,
        /// Append ticks instead of clearing the screen.
        #[arg(long)]
        plain: bool,
    },
}

struct IpcClient {
    framed: Framed<NamedPipeClient, LengthDelimitedCodec>,
    next_id: u64,
}

impl IpcClient {
    async fn connect(pipe_name: &str) -> Result<Self> {
        let pipe = ClientOptions::new().open(pipe_name).with_context(|| {
            format!(
                "could not connect to NetMonitor service at {pipe_name}. \
                 Start it with `netmonitor-service install` or \
                 `netmonitor-service console`"
            )
        })?;
        let codec = LengthDelimitedCodec::builder()
            .max_frame_length(MAX_IPC_FRAME_LEN)
            .new_codec();
        let mut client = Self {
            framed: Framed::new(pipe, codec),
            next_id: 1,
        };
        client.hello().await?;
        Ok(client)
    }

    async fn hello(&mut self) -> Result<()> {
        let msg = ClientMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
        };
        self.send(&msg).await?;
        match self.recv().await? {
            ServerMessage::Response {
                result: Ok(ResponseData::HelloAck { .. }),
                ..
            } => Ok(()),
            ServerMessage::Response {
                result: Err(err), ..
            } => bail!("handshake rejected ({}): {}", err.code, err.message),
            other => bail!("unexpected handshake reply: {other:?}"),
        }
    }

    async fn request(
        &mut self,
        payload: RequestPayload,
    ) -> Result<ResponseData> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = ClientMessage::Request { id, payload };
        self.send(&msg).await?;

        loop {
            match self.recv().await? {
                ServerMessage::Response {
                    id: resp_id,
                    result,
                } if resp_id == id => {
                    return result.map_err(|e| {
                        anyhow!("service error ({}): {}", e.code, e.message)
                    });
                }
                ServerMessage::Event(_) => continue,
                ServerMessage::Response { .. } => continue,
            }
        }
    }

    async fn send(&mut self, msg: &ClientMessage) -> Result<()> {
        let payload = serde_json::to_vec(msg)?;
        self.framed.send(Bytes::from(payload)).await?;
        Ok(())
    }

    async fn recv(&mut self) -> Result<ServerMessage> {
        let frame = self
            .framed
            .next()
            .await
            .ok_or_else(|| anyhow!("service closed IPC connection"))??;
        Ok(serde_json::from_slice(&frame)?)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Error: {err:#}");
            ExitCode::from(1)
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    let mut client = IpcClient::connect(&cli.pipe).await?;
    match cli.command {
        Commands::Status => cmd_status(&mut client).await,
        Commands::Limit { exe, down, up } => {
            cmd_limit(&mut client, &exe, down, up).await
        }
        Commands::Block { exe } => cmd_set_block(&mut client, &exe, true).await,
        Commands::Unblock { exe } => {
            cmd_set_block(&mut client, &exe, false).await
        }
        Commands::Remove { exe } => cmd_remove(&mut client, &exe).await,
        Commands::Global { down, up, clear } => {
            cmd_global(&mut client, down, up, clear).await
        }
        Commands::Pause => {
            client
                .request(RequestPayload::SetPaused { paused: true })
                .await?;
            println!("Shaping paused.");
            Ok(())
        }
        Commands::Resume => {
            client
                .request(RequestPayload::SetPaused { paused: false })
                .await?;
            println!("Shaping resumed.");
            Ok(())
        }
        Commands::Watch { ticks, plain } => {
            cmd_watch(&mut client, ticks, plain).await
        }
    }
}

async fn cmd_status(client: &mut IpcClient) -> Result<()> {
    let ResponseData::Status(status) =
        client.request(RequestPayload::GetStatus).await?
    else {
        bail!("unexpected status response");
    };
    let ResponseData::Rules { rules, .. } =
        client.request(RequestPayload::ListRules).await?
    else {
        bail!("unexpected rules response");
    };

    println!(
        "NetMonitor Service v{} (protocol v{})",
        status.version, status.protocol_version
    );
    println!(
        "State: {} | Shaper handle: {}",
        if status.paused { "PAUSED" } else { "RUNNING" },
        if status.shaping_active {
            "ACTIVE"
        } else {
            "OFF"
        }
    );
    println!(
        "Global limit: Down={} | Up={}",
        format_opt_speed(status.global_limit.down_limit_bps),
        format_opt_speed(status.global_limit.up_limit_bps)
    );
    if rules.is_empty() {
        println!("Rules: none");
    } else {
        println!("Rules ({}):", rules.len());
        for rule in rules {
            println!(
                "  {}  [{}]  Down={}  Up={}  {}",
                rule.app_key.as_str(),
                if rule.enabled { "enabled" } else { "disabled" },
                format_opt_speed(rule.down_limit_bps),
                format_opt_speed(rule.up_limit_bps),
                if rule.blocked { "BLOCKED" } else { "" },
            );
        }
    }
    Ok(())
}

async fn cmd_limit(
    client: &mut IpcClient,
    exe: &str,
    down: Option<String>,
    up: Option<String>,
) -> Result<()> {
    if down.is_none() && up.is_none() {
        bail!("specify at least one of --down or --up");
    }
    let key = AppKey::from_exe_path(exe);
    let mut rule = find_rule(client, &key).await?.unwrap_or(Rule {
        app_key: key,
        down_limit_bps: None,
        up_limit_bps: None,
        blocked: false,
        enabled: true,
    });
    if let Some(d) = down {
        rule.down_limit_bps = parse_speed_opt(&d)?;
    }
    if let Some(u) = up {
        rule.up_limit_bps = parse_speed_opt(&u)?;
    }
    rule.enabled = true;
    client
        .request(RequestPayload::SetRule { rule: rule.clone() })
        .await?;
    println!(
        "Rule saved for {}: Down={} Up={}",
        rule.app_key.as_str(),
        format_opt_speed(rule.down_limit_bps),
        format_opt_speed(rule.up_limit_bps),
    );
    Ok(())
}

async fn cmd_set_block(
    client: &mut IpcClient,
    exe: &str,
    blocked: bool,
) -> Result<()> {
    let key = AppKey::from_exe_path(exe);
    let mut rule = find_rule(client, &key).await?.unwrap_or(Rule {
        app_key: key,
        down_limit_bps: None,
        up_limit_bps: None,
        blocked,
        enabled: true,
    });
    rule.blocked = blocked;
    rule.enabled = true;
    client
        .request(RequestPayload::SetRule { rule: rule.clone() })
        .await?;
    println!(
        "{} {}",
        if blocked { "Blocked" } else { "Unblocked" },
        rule.app_key.as_str()
    );
    Ok(())
}

async fn cmd_remove(client: &mut IpcClient, exe: &str) -> Result<()> {
    let key = AppKey::from_exe_path(exe);
    client
        .request(RequestPayload::RemoveRule {
            app_key: key.clone(),
        })
        .await?;
    println!("Removed rule for {}", key.as_str());
    Ok(())
}

async fn cmd_global(
    client: &mut IpcClient,
    down: Option<String>,
    up: Option<String>,
    clear: bool,
) -> Result<()> {
    let limit = if clear {
        GlobalLimit::default()
    } else {
        if down.is_none() && up.is_none() {
            bail!("specify --down, --up, or --clear");
        }
        let ResponseData::Status(status) =
            client.request(RequestPayload::GetStatus).await?
        else {
            bail!("unexpected status response");
        };
        let mut current = status.global_limit;
        if let Some(d) = down {
            current.down_limit_bps = parse_speed_opt(&d)?;
        }
        if let Some(u) = up {
            current.up_limit_bps = parse_speed_opt(&u)?;
        }
        current
    };
    client
        .request(RequestPayload::SetGlobalLimit { limit })
        .await?;
    println!(
        "Global limit saved: Down={} Up={}",
        format_opt_speed(limit.down_limit_bps),
        format_opt_speed(limit.up_limit_bps),
    );
    Ok(())
}

async fn cmd_watch(
    client: &mut IpcClient,
    max_ticks: Option<u64>,
    plain: bool,
) -> Result<()> {
    client.request(RequestPayload::Subscribe).await?;
    let mut count = 0u64;
    loop {
        match client.recv().await? {
            ServerMessage::Event(ServerEvent::Tick(snapshot)) => {
                render_snapshot(&snapshot, plain)?;
                count += 1;
                if let Some(limit) = max_ticks
                    && count >= limit
                {
                    break;
                }
            }
            ServerMessage::Event(_) | ServerMessage::Response { .. } => {}
        }
    }
    Ok(())
}

async fn find_rule(
    client: &mut IpcClient,
    key: &AppKey,
) -> Result<Option<Rule>> {
    let ResponseData::Rules { rules, .. } =
        client.request(RequestPayload::ListRules).await?
    else {
        bail!("unexpected rules response");
    };
    Ok(rules.into_iter().find(|r| &r.app_key == key))
}

fn format_opt_speed(limit: Option<u64>) -> String {
    match limit {
        Some(bps) => format_speed(bps),
        None => "unlimited".to_string(),
    }
}

fn parse_speed_opt(raw: &str) -> Result<Option<u64>> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed == "none" || trimmed == "unlimited" || trimmed == "off" {
        return Ok(None);
    }
    let stripped = trimmed.strip_suffix("/s").unwrap_or(&trimmed);
    let (num_str, mult): (&str, f64) =
        if let Some(v) = stripped.strip_suffix("gb") {
            (v, 1024.0 * 1024.0 * 1024.0)
        } else if let Some(v) = stripped.strip_suffix("mb") {
            (v, 1024.0 * 1024.0)
        } else if let Some(v) = stripped.strip_suffix("kb") {
            (v, 1024.0)
        } else if let Some(v) = stripped.strip_suffix('b') {
            (v, 1.0)
        } else {
            (stripped, 1.0)
        };
    let val: f64 = num_str
        .trim()
        .parse()
        .with_context(|| format!("invalid speed value '{raw}'"))?;
    if !val.is_finite() || val < 0.0 {
        bail!("invalid speed value '{raw}'");
    }
    Ok(Some((val * mult).round() as u64))
}

fn render_snapshot(snapshot: &Snapshot, plain: bool) -> Result<()> {
    let mut out = io::stdout().lock();
    if plain {
        writeln!(out, "=== tick ts={}ms ===", snapshot.timestamp_ms)?;
    } else {
        write!(out, "\x1B[2J\x1B[H")?;
    }
    writeln!(
        out,
        "NetMonitor (live) | Down: {:>11} | Up: {:>11}",
        format_speed(snapshot.total_down_bps),
        format_speed(snapshot.total_up_bps),
    )?;
    writeln!(
        out,
        "{:<28} {:>11} {:>11} {:>10} {:>10}  PIDs",
        "Application", "Down/s", "Up/s", "Sess Down", "Sess Up"
    )?;
    writeln!(out, "{}", "-".repeat(82))?;
    for app in snapshot.apps.iter().take(TOP_APPS_LIMIT) {
        let name = truncate(&app.display_name, 28);
        let pids = format_pids(&app.pids);
        writeln!(
            out,
            "{:<28} {:>11} {:>11} {:>10} {:>10}  {}",
            name,
            format_speed(app.down_bps),
            format_speed(app.up_bps),
            format_bytes(app.session_down),
            format_bytes(app.session_up),
            pids,
        )?;
    }
    out.flush()?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_human_readable_speeds() {
        assert_eq!(parse_speed_opt("500KB").expect("500KB"), Some(512_000));
        assert_eq!(
            parse_speed_opt("1.5MB/s").expect("1.5MB/s"),
            Some(1_572_864)
        );
        assert_eq!(parse_speed_opt("256B").expect("256B"), Some(256));
        assert_eq!(parse_speed_opt("1000").expect("raw"), Some(1000));
        assert_eq!(parse_speed_opt("none").expect("none"), None);
        assert_eq!(parse_speed_opt("unlimited").expect("unlimited"), None);
    }
}
