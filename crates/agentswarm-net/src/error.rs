//! Error types for the agentswarm-net crate.

/// Errors originating from the networking layer.
#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("transport error: {0}")]
    Transport(String),

    #[error("dial error: {0}")]
    Dial(String),

    #[error("listen error: {0}")]
    Listen(String),

    #[error("subscription failed for topic `{topic}`: {reason}")]
    Subscription { topic: String, reason: String },

    #[error("publish failed for topic `{topic}`: {reason}")]
    Publish { topic: String, reason: String },

    #[error("DHT store failed: {0}")]
    DhtStore(String),

    #[error("DHT lookup failed: {0}")]
    DhtLookup(String),

    #[error("request-response error: {0}")]
    RequestResponse(String),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("peer not found: {0}")]
    PeerNotFound(libp2p::PeerId),

    #[error("swarm not running")]
    SwarmNotRunning,

    #[error("channel closed")]
    ChannelClosed,

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Result alias for networking operations.
pub type NetResult<T> = Result<T, NetError>;
