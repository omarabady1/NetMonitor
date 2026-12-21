//! WinDivert FLOW layer listener maintaining the live 5-tuple to PID table.

use std::net::SocketAddr;
use std::sync::Arc;
use std::thread;

use engine::flow::{FlowKey, FlowTable, Protocol};
use parking_lot::RwLock;
use tracing::{debug, warn};
use windivert::address::WinDivertAddress;
use windivert::prelude::{
    FlowLayer, WinDivert, WinDivertError, WinDivertEvent, WinDivertFlags,
    WinDivertRecvError,
};

use crate::error::{PlatformError, map_open_error};

const IPPROTO_TCP: u8 = 6;
const IPPROTO_UDP: u8 = 17;
const FLOW_BATCH_SIZE: usize = 64;

pub(crate) fn spawn(
    flow_table: Arc<RwLock<FlowTable>>,
) -> Result<thread::JoinHandle<()>, PlatformError> {
    let handle = WinDivert::<FlowLayer>::flow("true", 0, WinDivertFlags::new())
        .map_err(map_open_error)?;

    let join = thread::Builder::new()
        .name("nm-flow-listener".to_string())
        .spawn(move || run_loop(handle, flow_table))
        .map_err(|err| PlatformError::WinDivertOpen(err.to_string()))?;

    Ok(join)
}

fn run_loop(handle: WinDivert<FlowLayer>, flow_table: Arc<RwLock<FlowTable>>) {
    loop {
        match handle.recv_ex(FLOW_BATCH_SIZE) {
            Ok(events) => apply_events(&events, &flow_table),
            Err(WinDivertError::Recv(WinDivertRecvError::NoData)) => {
                debug!("flow handle shut down");
                break;
            }
            Err(err) => {
                warn!(error = %err, "WinDivert FLOW recv_ex error");
            }
        }
    }
}

fn apply_events(
    events: &[windivert::packet::WinDivertPacket<'_, FlowLayer>],
    flow_table: &Arc<RwLock<FlowTable>>,
) {
    let mut table = flow_table.write();
    for event in events {
        let Some(key) = flow_key_from_addr(&event.address) else {
            continue;
        };
        match event.address.event() {
            WinDivertEvent::FlowStablished => {
                table.insert(key, event.address.process_id());
            }
            WinDivertEvent::FlowDeleted => {
                table.remove(&key);
            }
            _ => {}
        }
    }
}

fn flow_key_from_addr(addr: &WinDivertAddress<FlowLayer>) -> Option<FlowKey> {
    let protocol = match addr.protocol() {
        IPPROTO_TCP => Protocol::Tcp,
        IPPROTO_UDP => Protocol::Udp,
        _ => return None,
    };
    let local = SocketAddr::new(addr.local_address(), addr.local_port());
    let remote = SocketAddr::new(addr.remote_address(), addr.remote_port());
    Some(FlowKey::new(protocol, local, remote))
}
