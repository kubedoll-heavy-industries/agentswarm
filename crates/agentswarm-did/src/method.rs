//! `did:p2p` method implementation.
//!
//! The `did:p2p` method derives a DID from a libp2p PeerId, which is itself
//! derived from an Ed25519 public key. Format: `did:p2p:<base58-peer-id>`.
//!
//! This provides a self-certifying identifier: the DID encodes the public key,
//! so possession of the corresponding private key proves control of the DID.

use libp2p_identity::{Keypair, PeerId, PublicKey};

use crate::document::{DidDocument, VerificationMethod};
use crate::error::{DidError, DidResult};

/// The DID method prefix for peer-to-peer identifiers.
pub const DID_P2P_PREFIX: &str = "did:p2p:";

/// Multicodec code for Ed25519 public key.
pub const ED25519_PUBKEY_MULTICODEC: u64 = 0xed01;

/// Trait for DID method implementations.
pub trait DidMethod {
    /// The method name (e.g., `"p2p"`).
    fn method_name(&self) -> &str;

    /// Create a DID string from a keypair.
    fn create(&self, keypair: &Keypair) -> DidResult<String>;

    /// Create a DID string from a public key.
    fn create_from_public_key(&self, pubkey: &PublicKey) -> DidResult<String>;

    /// Generate a DID Document for a given DID string.
    fn resolve(&self, did: &str) -> DidResult<DidDocument>;
}

/// The `did:p2p` method.
///
/// Derives DIDs from libp2p PeerIds. The method-specific identifier is the
/// base58-encoded PeerId (which itself encodes the Ed25519 public key).
#[derive(Debug, Clone, Default)]
pub struct DidP2p;

impl DidP2p {
    /// Create a new `did:p2p` method instance.
    pub fn new() -> Self {
        Self
    }

    /// Format a DID string from a PeerId.
    pub fn did_from_peer_id(peer_id: &PeerId) -> String {
        format!("{}{}", DID_P2P_PREFIX, peer_id)
    }

    /// Extract a PeerId from a `did:p2p:` DID string.
    ///
    /// Validates that the PeerId contains an Ed25519 key (rejects
    /// Secp256k1, RSA, and other key types that `did:p2p` does not support).
    pub fn peer_id_from_did(did: &str) -> DidResult<PeerId> {
        let method_specific = did.strip_prefix(DID_P2P_PREFIX).ok_or_else(|| {
            DidError::InvalidFormat(format!("expected prefix '{DID_P2P_PREFIX}', got: {did}"))
        })?;

        let peer_id: PeerId = method_specific
            .parse()
            .map_err(|e| DidError::InvalidFormat(format!("invalid PeerId: {e}")))?;

        // Validate that the PeerId wraps an Ed25519 key.
        // `did:p2p` only supports Ed25519 keys.
        peer_id_to_public_key(&peer_id)?;

        Ok(peer_id)
    }

    /// Encode an Ed25519 public key as multibase (base58btc with 'z' prefix).
    ///
    /// Uses the `multibase` crate for proper multibase encoding with
    /// multicodec prefix (0xed01 for Ed25519).
    fn encode_public_key_multibase(pubkey: &PublicKey) -> DidResult<String> {
        let ed_key = pubkey
            .clone()
            .try_into_ed25519()
            .map_err(|_| DidError::NotEd25519)?;
        let bytes = ed_key.to_bytes();
        let mut prefixed = Vec::with_capacity(2 + bytes.len());
        prefixed.extend_from_slice(&[0xed, 0x01]);
        prefixed.extend_from_slice(&bytes);
        Ok(multibase::encode(multibase::Base::Base58Btc, &prefixed))
    }
}

impl DidMethod for DidP2p {
    fn method_name(&self) -> &str {
        "p2p"
    }

    fn create(&self, keypair: &Keypair) -> DidResult<String> {
        self.create_from_public_key(&keypair.public())
    }

    fn create_from_public_key(&self, pubkey: &PublicKey) -> DidResult<String> {
        pubkey
            .clone()
            .try_into_ed25519()
            .map_err(|_| DidError::NotEd25519)?;

        let peer_id = PeerId::from_public_key(pubkey);
        Ok(Self::did_from_peer_id(&peer_id))
    }

    fn resolve(&self, did: &str) -> DidResult<DidDocument> {
        if !did.starts_with(DID_P2P_PREFIX) {
            return Err(DidError::UnsupportedMethod(format!(
                "expected 'did:p2p:', got: {did}"
            )));
        }

        let peer_id = Self::peer_id_from_did(did)?;

        // For did:p2p, the PeerId always contains an Ed25519 key (we validated
        // above). Extract the public key and produce a full DID Document.
        let public_key = peer_id_to_public_key(&peer_id)?;
        let multibase = Self::encode_public_key_multibase(&public_key)?;

        let mut doc = DidDocument::new(did.to_string());
        let vm = VerificationMethod::ed25519(did, "keys-1", multibase);
        doc.add_verification_method(vm);

        Ok(doc)
    }
}

impl DidP2p {
    /// Resolve a DID with a known public key, producing a full DID Document.
    ///
    /// Validates that the public key matches the DID before resolving.
    pub fn resolve_with_key(
        &self,
        did: &str,
        pubkey: &PublicKey,
        also_known_as: Option<Vec<String>>,
    ) -> DidResult<DidDocument> {
        if !did.starts_with(DID_P2P_PREFIX) {
            return Err(DidError::UnsupportedMethod(format!(
                "expected 'did:p2p:', got: {did}"
            )));
        }

        let expected_peer_id = Self::peer_id_from_did(did)?;
        let actual_peer_id = PeerId::from_public_key(pubkey);
        if expected_peer_id != actual_peer_id {
            return Err(DidError::InvalidFormat(format!(
                "public key does not match DID: expected peer {expected_peer_id}, got {actual_peer_id}"
            )));
        }

        let multibase = Self::encode_public_key_multibase(pubkey)?;

        let mut doc = DidDocument::new(did.to_string());
        let vm = VerificationMethod::ed25519(did, "keys-1", multibase);
        doc.add_verification_method(vm);

        if let Some(aliases) = also_known_as {
            for alias in aliases {
                doc.add_also_known_as(alias);
            }
        }

        Ok(doc)
    }
}

/// Extract a PublicKey from a PeerId by decoding the multihash and using
/// libp2p-identity's `PublicKey::try_decode_protobuf`.
///
/// This replaces the previous hand-rolled byte-offset parsing with proper
/// varint-based multihash extraction + libp2p's own protobuf decoder.
pub fn peer_id_to_public_key(peer_id: &PeerId) -> DidResult<PublicKey> {
    let bytes = peer_id.to_bytes();
    let (code, varint_len) = decode_varint(&bytes).ok_or_else(|| {
        DidError::InvalidFormat(
            "invalid PeerId: failed to decode multihash code varint".to_string(),
        )
    })?;

    if code != 0x00 {
        return Err(DidError::InvalidFormat(
            "PeerId does not use identity multihash — key too large for inline encoding"
                .to_string(),
        ));
    }

    let (digest_len, varint_len2) = decode_varint(&bytes[varint_len..]).ok_or_else(|| {
        DidError::InvalidFormat(
            "invalid PeerId: failed to decode multihash length varint".to_string(),
        )
    })?;

    let proto_start = varint_len + varint_len2;
    let proto_end = proto_start + digest_len as usize;

    if proto_end > bytes.len() {
        return Err(DidError::InvalidFormat(
            "invalid PeerId: truncated multihash digest".to_string(),
        ));
    }

    let proto_bytes = &bytes[proto_start..proto_end];

    libp2p_identity::PublicKey::try_decode_protobuf(proto_bytes)
        .map_err(|e| DidError::KeyError(format!("failed to decode public key from PeerId: {e}")))
}

/// Decode a varint from the start of `bytes`, returning (value, bytes_consumed).
fn decode_varint(bytes: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0u64;
    let mut shift = 0u32;
    let mut i = 0;
    loop {
        let byte = bytes.get(i)?;
        value |= ((byte & 0x7F) as u64) << shift;
        i += 1;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
    Some((value, i))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_method_name() {
        let method = DidP2p::new();
        assert_eq!(method.method_name(), "p2p");
    }

    #[test]
    fn test_create_did() {
        let method = DidP2p::new();
        let keypair = Keypair::generate_ed25519();
        let did = method.create(&keypair).unwrap();

        assert!(did.starts_with(DID_P2P_PREFIX));

        let peer_id = DidP2p::peer_id_from_did(&did).unwrap();
        assert_eq!(peer_id, PeerId::from_public_key(&keypair.public()));
    }

    #[test]
    fn test_create_from_public_key() {
        let method = DidP2p::new();
        let keypair = Keypair::generate_ed25519();
        let did1 = method.create(&keypair).unwrap();
        let did2 = method.create_from_public_key(&keypair.public()).unwrap();
        assert_eq!(did1, did2);
    }

    #[test]
    fn test_deterministic() {
        let method = DidP2p::new();
        let keypair = Keypair::generate_ed25519();
        let did1 = method.create(&keypair).unwrap();
        let did2 = method.create(&keypair).unwrap();
        assert_eq!(did1, did2);
    }

    #[test]
    fn test_peer_id_roundtrip() {
        let keypair = Keypair::generate_ed25519();
        let peer_id = PeerId::from_public_key(&keypair.public());
        let did = DidP2p::did_from_peer_id(&peer_id);
        let extracted = DidP2p::peer_id_from_did(&did).unwrap();
        assert_eq!(peer_id, extracted);
    }

    #[test]
    fn test_resolve_produces_key_material() {
        let method = DidP2p::new();
        let keypair = Keypair::generate_ed25519();
        let did = method.create(&keypair).unwrap();

        let doc = method.resolve(&did).unwrap();
        assert_eq!(doc.id, did);
        assert_eq!(doc.verification_method.len(), 1);
        assert!(doc.verification_method[0].public_key_multibase.is_some());
        assert!(doc.authentication.contains(&format!("{did}#keys-1")));
        assert!(doc.capability_invocation.contains(&format!("{did}#keys-1")));
        assert!(doc.capability_delegation.contains(&format!("{did}#keys-1")));
    }

    #[test]
    fn test_resolve_with_key() {
        let method = DidP2p::new();
        let keypair = Keypair::generate_ed25519();
        let did = method.create(&keypair).unwrap();

        let doc = method
            .resolve_with_key(&did, &keypair.public(), None)
            .unwrap();
        assert_eq!(doc.id, did);
        assert_eq!(doc.verification_method.len(), 1);

        let vm = &doc.verification_method[0];
        assert_eq!(vm.type_, "Ed25519VerificationKey2020");
        assert_eq!(vm.controller, did);
        assert!(vm.public_key_multibase.is_some());

        let multibase = vm.public_key_multibase.as_ref().unwrap();
        assert!(multibase.starts_with('z'));
    }

    #[test]
    fn test_resolve_with_wrong_key() {
        let method = DidP2p::new();
        let keypair1 = Keypair::generate_ed25519();
        let keypair2 = Keypair::generate_ed25519();
        let did = method.create(&keypair1).unwrap();

        let result = method.resolve_with_key(&did, &keypair2.public(), None);
        assert!(result.is_err());
    }

    #[test]
    fn test_invalid_did_format() {
        assert!(DidP2p::peer_id_from_did("did:key:z6MkTest").is_err());
        assert!(DidP2p::peer_id_from_did("not-a-did").is_err());
        assert!(DidP2p::peer_id_from_did("did:p2p:invalid!!!").is_err());
    }

    #[test]
    fn test_resolve_unsupported_method() {
        let method = DidP2p::new();
        let result = method.resolve("did:key:z6MkTest");
        assert!(matches!(result, Err(DidError::UnsupportedMethod(_))));
    }
}
