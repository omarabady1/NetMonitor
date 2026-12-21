//! IP Helper API connection snapshots for TCP and UDP (IPv4 and IPv6).

use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::ptr;

use engine::flow::{FlowKey, Protocol};
use tracing::warn;
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID,
    MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
    MIB_UDP6ROW_OWNER_PID, MIB_UDP6TABLE_OWNER_PID, MIB_UDPROW_OWNER_PID,
    MIB_UDPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};

/// Returns all active TCP and UDP flows with their owning PIDs.
pub fn snapshot_connections() -> Vec<(FlowKey, u32)> {
    let mut entries = Vec::new();
    collect_tcp_v4(&mut entries);
    collect_tcp_v6(&mut entries);
    collect_udp_v4(&mut entries);
    collect_udp_v6(&mut entries);
    entries
}

fn fetch_table(
    mut query: impl FnMut(Option<*mut c_void>, *mut u32) -> u32,
) -> Option<Vec<u8>> {
    let mut size = 0u32;
    let first = query(None, &mut size);
    if first != ERROR_INSUFFICIENT_BUFFER.0 && first != NO_ERROR.0 {
        return None;
    }
    if size == 0 {
        return None;
    }

    for _ in 0..4 {
        let mut buf = vec![0u8; size as usize];
        let code = query(Some(buf.as_mut_ptr().cast::<c_void>()), &mut size);
        if code == NO_ERROR.0 {
            return Some(buf);
        }
        if code != ERROR_INSUFFICIENT_BUFFER.0 {
            warn!(error_code = code, "IP Helper table query failed");
            return None;
        }
    }
    None
}

fn read_rows<Row: Copy>(buf: &[u8], table_offset: usize) -> Vec<Row> {
    if buf.len() < size_of::<u32>() {
        return Vec::new();
    }
    // SAFETY: buf has at least 4 bytes; dwNumEntries is the first u32 field.
    let count =
        unsafe { ptr::read_unaligned(buf.as_ptr().cast::<u32>()) } as usize;
    let row_size = size_of::<Row>();
    let available = buf.len().saturating_sub(table_offset) / row_size;
    let n = count.min(available);
    let mut rows = Vec::with_capacity(n);
    for i in 0..n {
        let ptr = unsafe { buf.as_ptr().add(table_offset + i * row_size) };
        rows.push(unsafe { ptr::read_unaligned(ptr.cast::<Row>()) });
    }
    rows
}

fn port_from_dw(port: u32) -> u16 {
    u16::from_be(port as u16)
}

fn collect_tcp_v4(out: &mut Vec<(FlowKey, u32)>) {
    let Some(buf) = fetch_table(|ptr, size| unsafe {
        GetExtendedTcpTable(
            ptr,
            size,
            false,
            u32::from(AF_INET.0),
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    }) else {
        return;
    };
    let rows: Vec<MIB_TCPROW_OWNER_PID> =
        read_rows(&buf, offset_of!(MIB_TCPTABLE_OWNER_PID, table));
    for row in rows {
        let local = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes())),
            port_from_dw(row.dwLocalPort),
        );
        let remote = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::from(row.dwRemoteAddr.to_ne_bytes())),
            port_from_dw(row.dwRemotePort),
        );
        out.push((FlowKey::new(Protocol::Tcp, local, remote), row.dwOwningPid));
    }
}

fn collect_tcp_v6(out: &mut Vec<(FlowKey, u32)>) {
    let Some(buf) = fetch_table(|ptr, size| unsafe {
        GetExtendedTcpTable(
            ptr,
            size,
            false,
            u32::from(AF_INET6.0),
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    }) else {
        return;
    };
    let rows: Vec<MIB_TCP6ROW_OWNER_PID> =
        read_rows(&buf, offset_of!(MIB_TCP6TABLE_OWNER_PID, table));
    for row in rows {
        let local = SocketAddr::new(
            IpAddr::V6(Ipv6Addr::from(row.ucLocalAddr)),
            port_from_dw(row.dwLocalPort),
        );
        let remote = SocketAddr::new(
            IpAddr::V6(Ipv6Addr::from(row.ucRemoteAddr)),
            port_from_dw(row.dwRemotePort),
        );
        out.push((FlowKey::new(Protocol::Tcp, local, remote), row.dwOwningPid));
    }
}

fn collect_udp_v4(out: &mut Vec<(FlowKey, u32)>) {
    let Some(buf) = fetch_table(|ptr, size| unsafe {
        GetExtendedUdpTable(
            ptr,
            size,
            false,
            u32::from(AF_INET.0),
            UDP_TABLE_OWNER_PID,
            0,
        )
    }) else {
        return;
    };
    let rows: Vec<MIB_UDPROW_OWNER_PID> =
        read_rows(&buf, offset_of!(MIB_UDPTABLE_OWNER_PID, table));
    let remote = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
    for row in rows {
        let local = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes())),
            port_from_dw(row.dwLocalPort),
        );
        out.push((FlowKey::new(Protocol::Udp, local, remote), row.dwOwningPid));
    }
}

fn collect_udp_v6(out: &mut Vec<(FlowKey, u32)>) {
    let Some(buf) = fetch_table(|ptr, size| unsafe {
        GetExtendedUdpTable(
            ptr,
            size,
            false,
            u32::from(AF_INET6.0),
            UDP_TABLE_OWNER_PID,
            0,
        )
    }) else {
        return;
    };
    let rows: Vec<MIB_UDP6ROW_OWNER_PID> =
        read_rows(&buf, offset_of!(MIB_UDP6TABLE_OWNER_PID, table));
    let remote = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0);
    for row in rows {
        let local = SocketAddr::new(
            IpAddr::V6(Ipv6Addr::from(row.ucLocalAddr)),
            port_from_dw(row.dwLocalPort),
        );
        out.push((FlowKey::new(Protocol::Udp, local, remote), row.dwOwningPid));
    }
}
