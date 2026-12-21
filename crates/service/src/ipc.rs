//! Windows named-pipe IPC server using length-prefixed JSON frames.

use std::sync::Arc;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use platform_windows::pipe_security::{PIPE_SDDL, SecurityAttributesGuard};
use protocol::{
    ApiError, ClientMessage, MAX_IPC_FRAME_LEN, PROTOCOL_VERSION,
    RequestPayload, ResponseData, ServerEvent, ServerMessage,
};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::{broadcast, watch};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use tracing::{debug, info, warn};

use crate::state::ServiceState;

/// Runs the named-pipe IPC accept loop until `shutdown` becomes `true`.
pub async fn run_server(
    pipe_name: String,
    state: Arc<ServiceState>,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let mut server = create_pipe_instance(&pipe_name, true)?;
    info!(pipe = %pipe_name, "IPC named-pipe server listening");

    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            res = server.connect() => {
                match res {
                    Ok(()) => {
                        let connected = server;
                        server = match create_pipe_instance(&pipe_name, false) {
                            Ok(next) => next,
                            Err(err) => {
                                warn!(error = %err, "failed to create next pipe instance");
                                break;
                            }
                        };
                        let client_state = Arc::clone(&state);
                        let client_shutdown = shutdown.clone();
                        tokio::spawn(async move {
                            handle_client(connected, client_state, client_shutdown).await;
                        });
                    }
                    Err(err) => {
                        warn!(error = %err, "named pipe accept error");
                    }
                }
            }
        }
    }
    info!("IPC named-pipe server stopped");
    Ok(())
}

fn create_pipe_instance(
    pipe_name: &str,
    first: bool,
) -> anyhow::Result<NamedPipeServer> {
    let mut guard = SecurityAttributesGuard::from_sddl(PIPE_SDDL)?;
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first);
    // SAFETY: `guard` owns a valid SECURITY_ATTRIBUTES with a heap-allocated
    // security descriptor that lives for the duration of this call.
    let server = unsafe {
        opts.create_with_security_attributes_raw(pipe_name, guard.as_mut_ptr())
    }?;
    Ok(server)
}

async fn handle_client(
    pipe: NamedPipeServer,
    state: Arc<ServiceState>,
    mut shutdown: watch::Receiver<bool>,
) {
    let codec = LengthDelimitedCodec::builder()
        .max_frame_length(MAX_IPC_FRAME_LEN)
        .new_codec();
    let mut framed = Framed::new(pipe, codec);

    if !perform_handshake(&mut framed).await {
        return;
    }

    let mut events_rx: Option<broadcast::Receiver<ServerEvent>> = None;

    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            frame = framed.next() => {
                let Some(frame) = frame else {
                    break;
                };
                let bytes = match frame {
                    Ok(b) => b,
                    Err(err) => {
                        debug!(error = %err, "IPC client read error");
                        break;
                    }
                };
                if !handle_frame(&bytes, &state, &mut events_rx, &mut framed).await {
                    break;
                }
            }
            evt = recv_event(&mut events_rx) => {
                if let Some(event) = evt {
                    let msg = ServerMessage::Event(event);
                    if send_message(&mut framed, &msg).await.is_err() {
                        break;
                    }
                }
            }
        }
    }
}

async fn perform_handshake(
    framed: &mut Framed<NamedPipeServer, LengthDelimitedCodec>,
) -> bool {
    let Some(Ok(raw)) = framed.next().await else {
        return false;
    };
    match serde_json::from_slice::<ClientMessage>(&raw) {
        Ok(ClientMessage::Hello { protocol_version })
            if protocol_version == PROTOCOL_VERSION =>
        {
            let ack = ServerMessage::Response {
                id: 0,
                result: Ok(ResponseData::HelloAck {
                    protocol_version: PROTOCOL_VERSION,
                    server_version: env!("CARGO_PKG_VERSION").to_string(),
                }),
            };
            send_message(framed, &ack).await.is_ok()
        }
        Ok(ClientMessage::Hello { protocol_version }) => {
            let err = ServerMessage::Response {
                id: 0,
                result: Err(ApiError {
                    code: "protocol_mismatch".to_string(),
                    message: format!(
                        "unsupported protocol version {protocol_version}, \
                         expected {PROTOCOL_VERSION}"
                    ),
                }),
            };
            let _ = send_message(framed, &err).await;
            false
        }
        _ => {
            let err = ServerMessage::Response {
                id: 0,
                result: Err(ApiError {
                    code: "expected_hello".to_string(),
                    message: "first IPC message must be Hello".to_string(),
                }),
            };
            let _ = send_message(framed, &err).await;
            false
        }
    }
}

async fn handle_frame(
    raw: &[u8],
    state: &Arc<ServiceState>,
    events_rx: &mut Option<broadcast::Receiver<ServerEvent>>,
    framed: &mut Framed<NamedPipeServer, LengthDelimitedCodec>,
) -> bool {
    let msg: ClientMessage = match serde_json::from_slice(raw) {
        Ok(m) => m,
        Err(err) => {
            let resp = ServerMessage::Response {
                id: 0,
                result: Err(ApiError {
                    code: "invalid_json".to_string(),
                    message: err.to_string(),
                }),
            };
            return send_message(framed, &resp).await.is_ok();
        }
    };

    match msg {
        ClientMessage::Hello { .. } => {
            let resp = ServerMessage::Response {
                id: 0,
                result: Ok(ResponseData::HelloAck {
                    protocol_version: PROTOCOL_VERSION,
                    server_version: env!("CARGO_PKG_VERSION").to_string(),
                }),
            };
            send_message(framed, &resp).await.is_ok()
        }
        ClientMessage::Request { id, payload } => {
            let result = dispatch_request(payload, state, events_rx);
            let resp = ServerMessage::Response { id, result };
            send_message(framed, &resp).await.is_ok()
        }
    }
}

fn dispatch_request(
    payload: RequestPayload,
    state: &Arc<ServiceState>,
    events_rx: &mut Option<broadcast::Receiver<ServerEvent>>,
) -> Result<ResponseData, ApiError> {
    match payload {
        RequestPayload::GetStatus => Ok(ResponseData::Status(state.status())),
        RequestPayload::GetSnapshot => {
            Ok(ResponseData::Snapshot(state.latest_snapshot()))
        }
        RequestPayload::Subscribe => {
            *events_rx = Some(state.subscribe());
            Ok(ResponseData::Subscribed)
        }
        RequestPayload::ListRules => {
            let (global, paused, rules) = state.list_rules();
            Ok(ResponseData::Rules {
                global,
                paused,
                rules,
            })
        }
        RequestPayload::SetRule { rule } => {
            state.set_rule(rule)?;
            Ok(ResponseData::Ack)
        }
        RequestPayload::RemoveRule { app_key } => {
            state.remove_rule(&app_key)?;
            Ok(ResponseData::Ack)
        }
        RequestPayload::SetGlobalLimit { limit } => {
            state.set_global_limit(limit)?;
            Ok(ResponseData::Ack)
        }
        RequestPayload::SetPaused { paused } => {
            state.set_paused(paused)?;
            Ok(ResponseData::Ack)
        }
        RequestPayload::GetUsage {
            app_key,
            from_ms,
            to_ms,
            granularity,
        } => {
            let report = state.query_usage(
                app_key.as_ref(),
                from_ms,
                to_ms,
                granularity,
            )?;
            Ok(ResponseData::Usage(report))
        }
        RequestPayload::GetSettings => {
            Ok(ResponseData::Settings(state.get_settings()?))
        }
        RequestPayload::UpdateSettings { settings } => {
            state.update_settings(&settings)?;
            Ok(ResponseData::Ack)
        }
        RequestPayload::ListAlerts => {
            Ok(ResponseData::Alerts(state.list_alerts()?))
        }
        RequestPayload::SetAlert { alert } => {
            Ok(ResponseData::Alert(state.set_alert(&alert)?))
        }
        RequestPayload::DeleteAlert { id } => {
            state.delete_alert(id)?;
            Ok(ResponseData::Ack)
        }
    }
}

async fn recv_event(
    rx: &mut Option<broadcast::Receiver<ServerEvent>>,
) -> Option<ServerEvent> {
    let Some(receiver) = rx.as_mut() else {
        std::future::pending::<()>().await;
        return None;
    };
    loop {
        match receiver.recv().await {
            Ok(event) => return Some(event),
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                debug!(skipped, "IPC subscriber lagged behind events");
            }
            Err(broadcast::error::RecvError::Closed) => return None,
        }
    }
}

async fn send_message(
    framed: &mut Framed<NamedPipeServer, LengthDelimitedCodec>,
    msg: &ServerMessage,
) -> anyhow::Result<()> {
    let payload = serde_json::to_vec(msg)?;
    framed.send(Bytes::from(payload)).await?;
    Ok(())
}
