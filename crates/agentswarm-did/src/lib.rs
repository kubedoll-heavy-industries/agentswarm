//! W3C DID identity layer for agentswarm.
//!
//! Implements the `did:p2p` method, which derives Decentralized Identifiers
//! from libp2p PeerIds (Ed25519 keypairs). Provides DID Document creation,
//! resolution, and key management.
//!
//! # Architecture
//!
//! - [`document`] — DID Document types (W3C DID Core v1.1)
//! - [`method`] — `did:p2p` method (DID creation and resolution)
//! - [`resolver`] — DID resolution dispatch
//! - [`key_manager`] — Ed25519 key generation, storage, and rotation
//! - [`ucan`] — UCAN capability delegation for A2A skills
//! - [`convert`] — Conversion traits for ssi interop
//! - [`error`] — Error types
//!
//! # Example
//!
//! ```
//! use agentswarm_did::prelude::*;
//!
//! // Generate a key and create a DID
//! let mut keys = Ed25519KeyManager::generate_new().unwrap();
//! let method = DidP2p::new();
//! let did = method.create(keys.keypair().unwrap()).unwrap();
//! assert!(did.starts_with("did:p2p:"));
//!
//! // Resolve to a DID Document
//! let doc = method.resolve_with_key(&did, &keys.public_key().unwrap(), None).unwrap();
//! assert_eq!(doc.id, did);
//! ```

pub mod convert;
pub mod document;
pub mod error;
pub mod key_manager;
pub mod method;
pub mod resolver;
pub mod ucan;

/// Convenience re-exports for common usage.
pub mod prelude {
    pub use crate::document::{DidDocument, Service, VerificationMethod};
    pub use crate::error::{DidError, DidResult};
    pub use crate::key_manager::{Ed25519KeyManager, KeyManager};
    pub use crate::method::{DID_P2P_PREFIX, DidMethod, DidP2p};
    pub use crate::resolver::{DidP2pResolver, DidResolver};
    pub use crate::ucan::{Capability, UcanBuilder, UcanToken, UcanVerifier};
}

// Top-level re-exports
pub use document::{DidDocument, Service, VerificationMethod};
pub use error::{DidError, DidResult};
pub use key_manager::{Ed25519KeyManager, KeyManager};
pub use method::{DID_P2P_PREFIX, DidMethod, DidP2p};
pub use resolver::{DidP2pResolver, DidResolver};

#[cfg(test)]
mod tests {
    use super::*;

    /// Integration test: full lifecycle from key generation to DID Document.
    #[test]
    fn test_full_lifecycle() {
        // 1. Generate keys
        let mut keys = Ed25519KeyManager::generate_new().unwrap();
        let peer_id = keys.peer_id().unwrap();

        // 2. Create DID
        let method = DidP2p::new();
        let did = method.create(keys.keypair().unwrap()).unwrap();
        assert!(did.starts_with(DID_P2P_PREFIX));

        // 3. Verify PeerId roundtrip
        let extracted_peer = DidP2p::peer_id_from_did(&did).unwrap();
        assert_eq!(peer_id, extracted_peer);

        // 4. Resolve to DID Document with key material
        let doc = method
            .resolve_with_key(&did, &keys.public_key().unwrap(), None)
            .unwrap();
        assert_eq!(doc.id, did);
        assert_eq!(doc.verification_method.len(), 1);
        assert!(doc.verification_method[0].public_key_multibase.is_some());

        // 5. Serialize to JSON and back
        let json = doc.to_json().unwrap();
        let parsed = DidDocument::from_json(&json).unwrap();
        assert_eq!(doc, parsed);

        // 6. Resolve via resolver
        let resolver = DidP2pResolver::new();
        let resolved = resolver.resolve(&did).unwrap();
        assert_eq!(resolved.id, did);

        // 7. Rotate keys and create new DID
        keys.rotate().unwrap();
        let new_did = method.create(keys.keypair().unwrap()).unwrap();
        assert_ne!(did, new_did);
        assert_eq!(keys.previous_key_count(), 1);
    }

    /// Test that DID Documents serialize with correct JSON-LD structure.
    #[test]
    fn test_json_ld_structure() {
        let keys = Ed25519KeyManager::generate_new().unwrap();
        let method = DidP2p::new();
        let did = method.create(keys.keypair().unwrap()).unwrap();
        let doc = method
            .resolve_with_key(&did, &keys.public_key().unwrap(), None)
            .unwrap();

        let json: serde_json::Value = serde_json::from_str(&doc.to_json().unwrap()).unwrap();

        // Verify JSON-LD required fields
        assert!(json["@context"].is_array());
        assert!(json["id"].is_string());
        assert!(json["verificationMethod"].is_array());
        assert!(json["authentication"].is_array());

        // Verify camelCase serialization
        let vm = &json["verificationMethod"][0];
        assert!(vm["publicKeyMultibase"].is_string());
        assert!(vm["type"].is_string());
        assert_eq!(vm["type"], "Ed25519VerificationKey2020");
    }

    /// Test service endpoints in DID Documents.
    #[test]
    fn test_service_endpoints() {
        let keys = Ed25519KeyManager::generate_new().unwrap();
        let method = DidP2p::new();
        let did = method.create(keys.keypair().unwrap()).unwrap();

        let mut doc = method
            .resolve_with_key(&did, &keys.public_key().unwrap(), None)
            .unwrap();

        doc.add_service(Service::a2a_agent(
            &did,
            "/ip4/127.0.0.1/tcp/9000/p2p/peer123",
        ));

        let json = doc.to_json().unwrap();
        let parsed = DidDocument::from_json(&json).unwrap();

        assert_eq!(parsed.service.len(), 1);
        assert_eq!(parsed.service[0].type_, "A2AAgent");
        assert!(
            parsed.service[0]
                .service_endpoint
                .first_uri()
                .unwrap()
                .contains("/ip4/")
        );
    }

    /// Different keypairs produce different DIDs.
    #[test]
    fn test_unique_dids() {
        let method = DidP2p::new();
        let kp1 = libp2p_identity::Keypair::generate_ed25519();
        let kp2 = libp2p_identity::Keypair::generate_ed25519();

        let did1 = method.create(&kp1).unwrap();
        let did2 = method.create(&kp2).unwrap();
        assert_ne!(did1, did2);
    }
}
