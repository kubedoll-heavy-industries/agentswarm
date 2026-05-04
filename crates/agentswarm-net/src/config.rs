//! Swarm configuration for agentswarm nodes.

use libp2p::Multiaddr;
use serde::{Deserialize, Serialize};

/// Configuration for the agentswarm network swarm.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmConfig {
    /// Multiaddrs to listen on (TCP and/or QUIC).
    pub listen_addrs: Vec<Multiaddr>,
    /// Bootstrap peer multiaddrs for Kademlia DHT.
    pub bootstrap_peers: Vec<Multiaddr>,
    /// Enable mDNS for local peer discovery.
    pub enable_mdns: bool,
    /// Enable Kademlia DHT.
    pub enable_dht: bool,
    /// GossipSub topic namespace.
    pub topic_namespace: String,
    /// Allow private/reserved IP addresses in peer announcements (e.g. loopback, 10.x, 192.168.x).
    pub allow_private_addrs: bool,
    /// Maximum number of DHT records (not enforced by MemoryStore; requires custom store for strict enforcement).
    pub dht_max_records: usize,
    /// Maximum size of a single DHT record in bytes.
    pub dht_max_record_size: usize,
}

impl Default for SwarmConfig {
    fn default() -> Self {
        Self {
            listen_addrs: vec!["/ip4/0.0.0.0/tcp/0".parse().expect("valid multiaddr")],
            bootstrap_peers: vec![],
            enable_mdns: true,
            enable_dht: true,
            topic_namespace: "agentswarm".to_string(),
            allow_private_addrs: false,
            dht_max_records: 1024,
            dht_max_record_size: 64 * 1024,
        }
    }
}

impl SwarmConfig {
    /// Builder helper: add a listen address.
    pub fn with_listen_addr(mut self, addr: Multiaddr) -> Self {
        self.listen_addrs.push(addr);
        self
    }

    /// Builder helper: add a bootstrap peer.
    pub fn with_bootstrap_peer(mut self, addr: Multiaddr) -> Self {
        self.bootstrap_peers.push(addr);
        self
    }

    /// Builder helper: toggle mDNS.
    pub fn with_mdns(mut self, enable: bool) -> Self {
        self.enable_mdns = enable;
        self
    }

    /// Builder helper: toggle DHT.
    pub fn with_dht(mut self, enable: bool) -> Self {
        self.enable_dht = enable;
        self
    }

    /// Returns the GossipSub topic string for the given channel.
    pub fn topic_for(&self, channel: &str) -> String {
        format!("/{}/{}", self.topic_namespace, channel)
    }
}
