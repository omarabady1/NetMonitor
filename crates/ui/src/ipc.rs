//! Background auto-reconnecting named-pipe IPC bridge for the Slint desktop UI.

use std::collections::HashSet;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use protocol::{
    AlertFiredEvent, AlertRule, ClientMessage, GlobalLimit, MAX_IPC_FRAME_LEN,
    PIPE_NAME, PROTOCOL_VERSION, RequestPayload, ResponseData, Rule,
    ServerEvent, ServerMessage, ServiceStatus, Settings, Snapshot, UsageReport,
};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use tokio::sync::mpsc;
use tokio::time::sleep;
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use tracing::{debug, info, warn};

/// Events pushed from the background IPC thread to the Slint UI event loop.
#[derive(Debug, Clone)]
pub enum UiEvent {
    /// Named-pipe connection state changed.
    Connected(bool),
    /// 1 Hz live traffic snapshot received.
    Tick(Snapshot),
    /// Rules, global limits, or pause state updated.
    RulesChanged {
        global: GlobalLimit,
        paused: bool,
        rules: Vec<Rule>,
    },
    /// Service status updated.
    Status(ServiceStatus),
    /// Persisted user settings loaded.
    Settings(Settings),
    /// Historical usage report response received.
    Usage(UsageReport),
    /// Answer to [`IpcClient::send_today_usage`].
    TodayUsage(UsageReport),
    /// Full list of configured usage alerts loaded.
    Alerts(Vec<AlertRule>),
    /// Single created or updated alert rule saved.
    AlertSaved(AlertRule),
    /// Real-time notification that a usage alert crossed its threshold.
    AlertFired(AlertFiredEvent),
    /// Service returned an error for a request.
    Error(String),
}

/// A request and where its answer goes.
struct Outgoing {
    payload: RequestPayload,
    /// Deliver the usage report as [`UiEvent::TodayUsage`], so that it does not
    /// replace the one on the Usage page.
    for_today: bool,
}

/// Non-blocking IPC sender handle used by Slint UI callbacks.
#[derive(Clone)]
pub struct IpcClient {
    cmd_tx: mpsc::UnboundedSender<Outgoing>,
}

impl IpcClient {
    /// Spawns a lightweight background thread running a single-threaded Tokio
    /// runtime that maintains the named-pipe connection and delivers
    /// [`UiEvent`]s via `on_event`.
    pub fn start(on_event: impl Fn(UiEvent) + Send + Sync + 'static) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let _ = std::thread::Builder::new()
            .name("nm-ui-ipc".to_string())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("failed to start UI IPC runtime");
                rt.block_on(supervisor(cmd_rx, on_event));
            });
        Self { cmd_tx }
    }

    /// Queues an IPC request to be sent to `netmonitor-service`.
    pub fn send(&self, payload: RequestPayload) {
        let _ = self.cmd_tx.send(Outgoing {
            payload,
            for_today: false,
        });
    }

    /// Queues a usage query answered by [`UiEvent::TodayUsage`].
    pub fn send_today_usage(&self, query: RequestPayload) {
        let _ = self.cmd_tx.send(Outgoing {
            payload: query,
            for_today: true,
        });
    }
}

async fn supervisor(
    mut cmd_rx: mpsc::UnboundedReceiver<Outgoing>,
    on_event: impl Fn(UiEvent),
) {
    let mut backoff_ms = 500u64;

    loop {
        match connect_and_handshake().await {
            Ok(framed) => {
                backoff_ms = 500;
                on_event(UiEvent::Connected(true));
                info!("Connected to NetMonitor service over named pipe");

                if let Err(err) =
                    run_session(framed, &mut cmd_rx, &on_event).await
                {
                    debug!(error = %err, "IPC session closed");
                }

                on_event(UiEvent::Connected(false));
                warn!("Disconnected from NetMonitor service; reconnecting...");
            }
            Err(err) => {
                debug!(error = %err, backoff_ms, "service pipe unavailable");
                while cmd_rx.try_recv().is_ok() {}
            }
        }

        tokio::select! {
            _ = sleep(Duration::from_millis(backoff_ms)) => {}
            maybe_cmd = cmd_rx.recv() => {
                if maybe_cmd.is_none() {
                    break;
                }
                on_event(UiEvent::Error(
                    "NetMonitor service is not connected".to_string(),
                ));
            }
        }
        backoff_ms = (backoff_ms * 2).min(5_000);
    }
}

async fn connect_and_handshake()
-> Result<Framed<NamedPipeClient, LengthDelimitedCodec>, String> {
    let pipe = ClientOptions::new()
        .open(PIPE_NAME)
        .map_err(|e| e.to_string())?;
    let codec = LengthDelimitedCodec::builder()
        .max_frame_length(MAX_IPC_FRAME_LEN)
        .new_codec();
    let mut framed = Framed::new(pipe, codec);

    let hello = ClientMessage::Hello {
        protocol_version: PROTOCOL_VERSION,
    };
    send_msg(&mut framed, &hello).await?;

    let raw = framed
        .next()
        .await
        .ok_or_else(|| "pipe closed during handshake".to_string())?
        .map_err(|e| e.to_string())?;
    let msg: ServerMessage =
        serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    match msg {
        ServerMessage::Response {
            result: Ok(ResponseData::HelloAck { .. }),
            ..
        } => Ok(framed),
        ServerMessage::Response {
            result: Err(err), ..
        } => Err(format!("{}: {}", err.code, err.message)),
        other => Err(format!("unexpected handshake reply: {other:?}")),
    }
}

async fn run_session(
    mut framed: Framed<NamedPipeClient, LengthDelimitedCodec>,
    cmd_rx: &mut mpsc::UnboundedReceiver<Outgoing>,
    on_event: &impl Fn(UiEvent),
) -> Result<(), String> {
    let mut next_id = 1u64;
    let mut today_ids = HashSet::new();
    for init in [
        RequestPayload::Subscribe,
        RequestPayload::GetStatus,
        RequestPayload::ListRules,
        RequestPayload::ListAlerts,
        RequestPayload::GetSettings,
        RequestPayload::GetSnapshot,
    ] {
        let id = next_id;
        next_id += 1;
        send_msg(&mut framed, &ClientMessage::Request { id, payload: init })
            .await?;
    }

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                let Some(Outgoing { payload, for_today }) = cmd else {
                    break;
                };
                let id = next_id;
                next_id += 1;
                if for_today {
                    today_ids.insert(id);
                }
                send_msg(&mut framed, &ClientMessage::Request { id, payload }).await?;
            }
            frame = framed.next() => {
                let Some(frame) = frame else {
                    return Ok(());
                };
                let bytes = frame.map_err(|e| e.to_string())?;
                match serde_json::from_slice::<ServerMessage>(&bytes) {
                    Ok(ServerMessage::Response { id, result })
                        if today_ids.remove(&id) =>
                    {
                        match result {
                            Ok(ResponseData::Usage(report)) => {
                                on_event(UiEvent::TodayUsage(report));
                            }
                            other => {
                                debug!(?other, "today's usage unavailable");
                            }
                        }
                    }
                    Ok(msg) => dispatch_server_msg(msg, on_event),
                    Err(err) => warn!(error = %err, "invalid IPC frame"),
                }
            }
        }
    }
    Ok(())
}

fn dispatch_server_msg(msg: ServerMessage, on_event: &impl Fn(UiEvent)) {
    match msg {
        ServerMessage::Response { result, .. } => match result {
            Ok(ResponseData::Status(status)) => {
                on_event(UiEvent::Status(status))
            }
            Ok(ResponseData::Snapshot(snap)) => on_event(UiEvent::Tick(snap)),
            Ok(ResponseData::Rules {
                global,
                paused,
                rules,
            }) => on_event(UiEvent::RulesChanged {
                global,
                paused,
                rules,
            }),
            Ok(ResponseData::Settings(settings)) => {
                on_event(UiEvent::Settings(settings));
            }
            Ok(ResponseData::Usage(report)) => {
                on_event(UiEvent::Usage(report));
            }
            Ok(ResponseData::Alerts(alerts)) => {
                on_event(UiEvent::Alerts(alerts));
            }
            Ok(ResponseData::Alert(alert)) => {
                on_event(UiEvent::AlertSaved(alert));
            }
            Ok(_) => {}
            Err(err) => {
                on_event(UiEvent::Error(format!(
                    "{}: {}",
                    err.code, err.message
                )));
            }
        },
        ServerMessage::Event(event) => match event {
            ServerEvent::Tick(snap) => on_event(UiEvent::Tick(snap)),
            ServerEvent::RulesChanged {
                global,
                paused,
                rules,
            } => on_event(UiEvent::RulesChanged {
                global,
                paused,
                rules,
            }),
            ServerEvent::ServiceState(status) => {
                on_event(UiEvent::Status(status))
            }
            ServerEvent::AlertFired(alert_evt) => {
                on_event(UiEvent::AlertFired(alert_evt));
            }
        },
    }
}

async fn send_msg(
    framed: &mut Framed<NamedPipeClient, LengthDelimitedCodec>,
    msg: &ClientMessage,
) -> Result<(), String> {
    let payload = serde_json::to_vec(msg).map_err(|e| e.to_string())?;
    framed
        .send(Bytes::from(payload))
        .await
        .map_err(|e| e.to_string())
}
