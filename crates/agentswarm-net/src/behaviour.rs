//! Composite libp2p `NetworkBehaviour` for agentswarm.
//!
//! Combines Kademlia DHT, GossipSub, mDNS, Identify, and a
//! request-response protocol for A2A JSON-RPC messages.

use std::time::Duration;

use libp2p::swarm::behaviour::toggle::Toggle;
use libp2p::{
    StreamProtocol, gossipsub, identify, kad, mdns,
    request_response::{self, ProtocolSupport},
    swarm::NetworkBehaviour,
};

use crate::codec::A2ACodec;

/// Well-known GossipSub topic channels.
pub mod topics {
    /// Topic for broadcasting agent cards.
    pub const AGENT_CARDS: &str = "agent-cards";
    /// Topic for task lifecycle events.
    pub const TASKS: &str = "tasks";
    /// Topic for inter-agent messages.
    pub const MESSAGES: &str = "messages";
}

/// The composite `NetworkBehaviour` driving the agentswarm swarm.
#[derive(NetworkBehaviour)]
pub struct SwarmBehaviour {
    /// Kademlia DHT for peer discovery and DID Document storage.
    pub kademlia: Toggle<kad::Behaviour<kad::store::MemoryStore>>,
    /// GossipSub for pub/sub messaging.
    pub gossipsub: gossipsub::Behaviour,
    /// mDNS for local peer discovery.
    pub mdns: Toggle<mdns::tokio::Behaviour>,
    /// Identify protocol for exchanging peer info.
    pub identify: identify::Behaviour,
    /// Request-response for A2A JSON-RPC messages.
    pub rpc: request_response::Behaviour<A2ACodec>,
}

/// Build a [`kad::Behaviour`] with sensible defaults.
///
/// Uses [`kad::store::MemoryStore`] which does **not** enforce a maximum
/// record count natively. For strict enforcement of `dht_max_records`,
/// a custom store wrapper is required.
pub fn build_kademlia(peer_id: libp2p::PeerId) -> kad::Behaviour<kad::store::MemoryStore> {
    let store = kad::store::MemoryStore::new(peer_id);
    let mut config = kad::Config::new(StreamProtocol::new("/agentswarm/kad/1.0.0"));
    config.set_query_timeout(Duration::from_secs(30));
    let mut behaviour = kad::Behaviour::with_config(peer_id, store, config);
    behaviour.set_mode(Some(kad::Mode::Server));
    behaviour
}

/// Build a [`gossipsub::Behaviour`] with BLAKE3-based message IDs.
///
/// Uses BLAKE3 for fast, collision-resistant message deduplication,
/// aligned with the IPLD/content-addressing model used throughout
/// agentswarm (CIDs use BLAKE3 as the default hash).
pub fn build_gossipsub(
    keypair: &libp2p::identity::Keypair,
) -> Result<gossipsub::Behaviour, &'static str> {
    let message_id_fn = |message: &gossipsub::Message| {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&message.data);
        if let Some(source) = &message.source {
            hasher.update(&source.to_bytes());
        }
        let hash = hasher.finalize();
        gossipsub::MessageId::from(hex::encode(hash.as_bytes()))
    };
    let config = gossipsub::ConfigBuilder::default()
        .heartbeat_interval(Duration::from_secs(5))
        .validation_mode(gossipsub::ValidationMode::Strict)
        .message_id_fn(message_id_fn)
        .build()
        .map_err(|_| "invalid gossipsub config")?;
    gossipsub::Behaviour::new(
        gossipsub::MessageAuthenticity::Signed(keypair.clone()),
        config,
    )
}

/// Build the A2A request-response behaviour.
pub fn build_rpc() -> request_response::Behaviour<A2ACodec> {
    request_response::Behaviour::new(
        [(
            StreamProtocol::new("/agentswarm/a2a/1.0.0"),
            ProtocolSupport::Full,
        )],
        request_response::Config::default().with_request_timeout(Duration::from_secs(30)),
    )
}
