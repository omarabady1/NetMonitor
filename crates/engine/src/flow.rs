//! Flow table mapping network 5-tuples to owning process IDs.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};

/// Transport-layer protocol tracked by the flow table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Protocol {
    /// Transmission Control Protocol.
    Tcp,
    /// User Datagram Protocol.
    Udp,
}

/// Canonical 5-tuple identifying a network flow from the local host's view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FlowKey {
    /// Transport protocol.
    pub protocol: Protocol,
    /// Local endpoint address and port.
    pub local: SocketAddr,
    /// Remote endpoint address and port.
    pub remote: SocketAddr,
}

impl FlowKey {
    /// Creates a normalized [`FlowKey`], converting IPv4-mapped IPv6
    /// addresses into plain IPv4 addresses.
    pub fn new(
        protocol: Protocol,
        local: SocketAddr,
        remote: SocketAddr,
    ) -> Self {
        Self {
            protocol,
            local: normalize_socket_addr(local),
            remote: normalize_socket_addr(remote),
        }
    }
}

fn normalize_socket_addr(addr: SocketAddr) -> SocketAddr {
    match addr.ip() {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), addr.port()),
            None => addr,
        },
        IpAddr::V4(_) => addr,
    }
}

/// Maps active network flows to process IDs with a local-port UDP fallback.
#[derive(Debug, Default)]
pub struct FlowTable {
    exact: HashMap<FlowKey, u32>,
    udp_ports: HashMap<u16, u32>,
}

impl FlowTable {
    /// Creates an empty [`FlowTable`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or updates a flow-to-PID mapping.
    pub fn insert(&mut self, key: FlowKey, pid: u32) {
        self.exact.insert(key, pid);
        if key.protocol == Protocol::Udp && key.local.port() != 0 {
            self.udp_ports.insert(key.local.port(), pid);
        }
    }

    /// Removes an exact flow entry.
    pub fn remove(&mut self, key: &FlowKey) {
        if let Some(pid) = self.exact.remove(key)
            && key.protocol == Protocol::Udp
        {
            let port = key.local.port();
            let still_used = self
                .exact
                .keys()
                .any(|k| k.protocol == Protocol::Udp && k.local.port() == port);
            if !still_used && self.udp_ports.get(&port) == Some(&pid) {
                self.udp_ports.remove(&port);
            }
        }
    }

    /// Looks up the owning PID for a flow, falling back to local port for UDP.
    pub fn lookup(&self, key: &FlowKey) -> Option<u32> {
        if let Some(&pid) = self.exact.get(key) {
            return Some(pid);
        }
        if key.protocol == Protocol::Udp {
            return self.udp_ports.get(&key.local.port()).copied();
        }
        None
    }

    /// Keeps only entries whose PID satisfies `is_alive`.
    pub fn retain_pids<F>(&mut self, mut is_alive: F)
    where
        F: FnMut(u32) -> bool,
    {
        self.exact.retain(|_, pid| is_alive(*pid));
        self.udp_ports.retain(|_, pid| is_alive(*pid));
    }

    /// Replaces all entries with a fresh connection snapshot.
    pub fn replace_from_snapshot<I>(&mut self, entries: I)
    where
        I: IntoIterator<Item = (FlowKey, u32)>,
    {
        self.exact.clear();
        self.udp_ports.clear();
        self.merge_from_snapshot(entries);
    }

    /// Merges entries from a connection snapshot into the existing table.
    pub fn merge_from_snapshot<I>(&mut self, entries: I)
    where
        I: IntoIterator<Item = (FlowKey, u32)>,
    {
        for (key, pid) in entries {
            self.insert(key, pid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn exact_lookup_and_removal() {
        let mut table = FlowTable::new();
        let key = FlowKey::new(
            Protocol::Tcp,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 50000)),
            SocketAddr::from((Ipv4Addr::new(93, 184, 216, 34), 443)),
        );
        table.insert(key, 1234);
        assert_eq!(table.lookup(&key), Some(1234));
        table.remove(&key);
        assert_eq!(table.lookup(&key), None);
    }

    #[test]
    fn udp_fallback_matches_by_local_port() {
        let mut table = FlowTable::new();
        let unbound = FlowKey::new(
            Protocol::Udp,
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 5353)),
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        );
        table.insert(unbound, 42);

        let packet_key = FlowKey::new(
            Protocol::Udp,
            SocketAddr::from((Ipv4Addr::new(192, 168, 1, 10), 5353)),
            SocketAddr::from((Ipv4Addr::new(8, 8, 8, 8), 53)),
        );
        assert_eq!(table.lookup(&packet_key), Some(42));
    }

    #[test]
    fn ipv4_mapped_ipv6_is_normalized() {
        let mut table = FlowTable::new();
        let v6_mapped = Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x0102, 0x0304);
        let key_v6 = FlowKey::new(
            Protocol::Tcp,
            SocketAddr::from((v6_mapped, 12345)),
            SocketAddr::from((v6_mapped, 443)),
        );
        let key_v4 = FlowKey::new(
            Protocol::Tcp,
            SocketAddr::from((Ipv4Addr::new(1, 2, 3, 4), 12345)),
            SocketAddr::from((Ipv4Addr::new(1, 2, 3, 4), 443)),
        );
        table.insert(key_v6, 99);
        assert_eq!(table.lookup(&key_v4), Some(99));
    }

    #[test]
    fn retain_pids_drops_dead_entries() {
        let mut table = FlowTable::new();
        let k1 = FlowKey::new(
            Protocol::Udp,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 1000)),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 2000)),
        );
        let k2 = FlowKey::new(
            Protocol::Tcp,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 1001)),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 2001)),
        );
        table.insert(k1, 10);
        table.insert(k2, 20);
        table.retain_pids(|pid| pid == 20);
        assert_eq!(table.lookup(&k1), None);
        assert_eq!(table.lookup(&k2), Some(20));
    }
}
