//! Error types for the agentswarm-did crate.

/// Errors that can occur during DID operations.
#[derive(Debug, thiserror::Error)]
pub enum DidError {
    /// The DID string does not conform to the expected format.
    #[error("invalid DID format: {0}")]
    InvalidFormat(String),

    /// The DID method is not supported (only `did:p2p` is supported).
    #[error("unsupported DID method: {0}")]
    UnsupportedMethod(String),

    /// The key is not Ed25519.
    #[error("key is not Ed25519")]
    NotEd25519,

    /// Key generation or derivation failed.
    #[error("key error: {0}")]
    KeyError(String),

    /// DID resolution failed.
    #[error("resolution failed: {0}")]
    ResolutionFailed(String),

    /// JSON serialization/deserialization error.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

/// Result type alias for DID operations.
pub type DidResult<T> = Result<T, DidError>;
