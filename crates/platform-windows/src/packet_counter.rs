//! WinDivert NETWORK layer packet sniffer counting per-PID traffic bytes.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::thread;

use crossbeam_channel::Sender;
use engine::counters::TrafficCounters;
use engine::flow::{FlowKey, FlowTable, Protocol};
use etherparse::{NetSlice, SlicedPacket, TransportSlice};
use parking_lot::{Mutex, RwLock};
use protocol::Direction;
use tracing::{debug, warn};
use windivert::prelude::{
    NetworkLayer, WinDivert, WinDivertError, WinDivertFlags, WinDivertRecvError,
};

use crate::error::{PlatformError, map_open_error};

const FILTER: &str = "!loopback and (ip or ipv6)";
const SNIFF_PRIORITY: i16 = -1000;
const MAX_PACKET_BYTES: usize = 65_575;

pub(crate) fn spawn(
    flow_table: Arc<RwLock<FlowTable>>,
    counters: Arc<Mutex<TrafficCounters>>,
    refresh_tx: Sender<()>,
) -> Result<thread::JoinHandle<()>, PlatformError> {
    let flags = WinDivertFlags::new().set_sniff().set_recv_only();
    let handle =
        WinDivert::<NetworkLayer>::network(FILTER, SNIFF_PRIORITY, flags)
            .map_err(map_open_error)?;

    let join = thread::Builder::new()
        .name("nm-packet-counter".to_string())
        .spawn(move || run_loop(handle, flow_table, counters, refresh_tx))
        .map_err(|err| PlatformError::WinDivertOpen(err.to_string()))?;

    Ok(join)
}

fn run_loop(
    handle: WinDivert<NetworkLayer>,
    flow_table: Arc<RwLock<FlowTable>>,
    counters: Arc<Mutex<TrafficCounters>>,
    refresh_tx: Sender<()>,
) {
    let mut buffer = vec![0u8; MAX_PACKET_BYTES];
    loop {
        match handle.recv(Some(&mut buffer)) {
            Ok(packet) => {
                let outbound = packet.address.outbound();
                let direction = if outbound {
                    Direction::Upload
                } else {
                    Direction::Download
                };
                let bytes = packet.data.len() as u64;
                let pid = match parse_flow_key(&packet.data, outbound) {
                    Some(key) => lookup_pid(&flow_table, &key, &refresh_tx),
                    None => 0,
                };
                counters.lock().add(pid, direction, bytes);
            }
            Err(WinDivertError::Recv(WinDivertRecvError::NoData)) => {
                debug!("packet sniffer handle shut down");
                break;
            }
            Err(err) => {
                warn!(error = %err, "WinDivert NETWORK recv error");
            }
        }
    }
}

fn lookup_pid(
    flow_table: &Arc<RwLock<FlowTable>>,
    key: &FlowKey,
    refresh_tx: &Sender<()>,
) -> u32 {
    if let Some(pid) = flow_table.read().lookup(key) {
        return pid;
    }
    let _ = refresh_tx.try_send(());
    0
}

pub(crate) fn parse_flow_key(data: &[u8], outbound: bool) -> Option<FlowKey> {
    let parsed = SlicedPacket::from_ip(data).ok()?;
    let (src_ip, dst_ip) = match parsed.net? {
        NetSlice::Ipv4(v4) => (
            IpAddr::V4(v4.header().source_addr()),
            IpAddr::V4(v4.header().destination_addr()),
        ),
        NetSlice::Ipv6(v6) => (
            IpAddr::V6(v6.header().source_addr()),
            IpAddr::V6(v6.header().destination_addr()),
        ),
        NetSlice::Arp(_) => return None,
    };

    let (protocol, src_port, dst_port) = match parsed.transport? {
        TransportSlice::Tcp(tcp) => {
            (Protocol::Tcp, tcp.source_port(), tcp.destination_port())
        }
        TransportSlice::Udp(udp) => {
            (Protocol::Udp, udp.source_port(), udp.destination_port())
        }
        _ => return None,
    };

    let (local, remote) = if outbound {
        (
            SocketAddr::new(src_ip, src_port),
            SocketAddr::new(dst_ip, dst_port),
        )
    } else {
        (
            SocketAddr::new(dst_ip, dst_port),
            SocketAddr::new(src_ip, src_port),
        )
    };
    Some(FlowKey::new(protocol, local, remote))
}
