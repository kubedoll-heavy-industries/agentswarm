//! DID resolution.
//!
//! Resolves DID strings to DID Documents. The resolver dispatches to the
//! appropriate DID method implementation based on the DID method prefix.

use crate::document::DidDocument;
use crate::error::{DidError, DidResult};
use crate::method::{DID_P2P_PREFIX, DidMethod, DidP2p};

/// Trait for resolving DIDs to DID Documents.
pub trait DidResolver {
    /// Resolve a DID string to its DID Document.
    fn resolve(&self, did: &str) -> DidResult<DidDocument>;
}

/// Multi-method DID resolver.
///
/// Currently supports only `did:p2p`, but designed for extensibility.
#[derive(Debug, Clone, Default)]
pub struct DidP2pResolver {
    method: DidP2p,
}

impl DidP2pResolver {
    /// Create a new resolver.
    pub fn new() -> Self {
        Self {
            method: DidP2p::new(),
        }
    }

    /// Get a reference to the underlying `did:p2p` method.
    pub fn method(&self) -> &DidP2p {
        &self.method
    }
}

impl DidResolver for DidP2pResolver {
    fn resolve(&self, did: &str) -> DidResult<DidDocument> {
        if !did.starts_with("did:") {
            return Err(DidError::InvalidFormat(format!("not a valid DID: {did}")));
        }

        if did.starts_with(DID_P2P_PREFIX) {
            self.method.resolve(did)
        } else {
            // Extract method name for the error message
            let method = did
                .strip_prefix("did:")
                .and_then(|s| s.split(':').next())
                .unwrap_or("unknown");
            Err(DidError::UnsupportedMethod(method.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p_identity::Keypair;

    #[test]
    fn test_resolve_p2p_did() {
        let resolver = DidP2pResolver::new();
        let keypair = Keypair::generate_ed25519();
        let did = DidP2p::new().create(&keypair).unwrap();

        let doc = resolver.resolve(&did).unwrap();
        assert_eq!(doc.id, did);
        assert!(!doc.verification_method.is_empty());
        // Key material must be present (no null publicKeyMultibase).
        assert!(doc.verification_method[0].public_key_multibase.is_some());
    }

    #[test]
    fn test_resolve_unsupported_method() {
        let resolver = DidP2pResolver::new();
        let result = resolver.resolve("did:key:z6MkTest");
        assert!(matches!(result, Err(DidError::UnsupportedMethod(m)) if m == "key"));
    }

    #[test]
    fn test_resolve_invalid_did() {
        let resolver = DidP2pResolver::new();
        assert!(resolver.resolve("not-a-did").is_err());
    }

    #[test]
    fn test_resolve_invalid_peer_id() {
        let resolver = DidP2pResolver::new();
        let result = resolver.resolve("did:p2p:not-a-valid-peer-id!!!");
        assert!(result.is_err());
    }
}
