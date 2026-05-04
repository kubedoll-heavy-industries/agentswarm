//! Peer discovery traits and event types.

use libp2p::{Multiaddr, PeerId};

/// Trait for discovering peers on the network.
pub trait PeerDiscovery {
    /// Returns currently known peers.
    fn known_peers(&self) -> Vec<PeerId>;

    /// Returns the addresses known for a given peer.
    fn addresses_of(&self, peer: &PeerId) -> Vec<Multiaddr>;

    /// Returns `true` if the given peer is currently connected.
    fn is_connected(&self, peer: &PeerId) -> bool;
}

/// Trait for routing messages to peers.
pub trait MessageRouter {
    /// Send a JSON-RPC request to a specific peer and receive the response.
    fn send_rpc(
        &self,
        peer: PeerId,
        request: agentswarm_proto::jsonrpc::JsonRpcRequest,
    ) -> impl std::future::Future<
        Output = crate::error::NetResult<agentswarm_proto::jsonrpc::JsonRpcResponse>,
    > + Send;

    /// Publish a message to a GossipSub topic.
    fn publish(
        &self,
        topic: &str,
        data: Vec<u8>,
    ) -> impl std::future::Future<Output = crate::error::NetResult<()>> + Send;

    /// Store a key-value pair in the Kademlia DHT.
    fn dht_put(
        &self,
        key: Vec<u8>,
        value: Vec<u8>,
    ) -> impl std::future::Future<Output = crate::error::NetResult<()>> + Send;

    /// Retrieve a value from the Kademlia DHT.
    fn dht_get(
        &self,
        key: Vec<u8>,
    ) -> impl std::future::Future<Output = crate::error::NetResult<Option<Vec<u8>>>> + Send;
}
