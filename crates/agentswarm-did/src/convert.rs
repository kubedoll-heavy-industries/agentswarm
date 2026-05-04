//! Conversion traits between agentswarm DID types and ssi crate types.
//!
//! Provides interoperability with the `ssi` ecosystem for DID Documents,
//! DID strings, and JWK key types.

use base64::Engine;
use serde_json::Value;

use crate::document::{DidDocument, Service, VerificationMethod};
use crate::error::{DidError, DidResult};

/// Convert our `DidDocument` to an ssi-compatible JSON `Value`.
///
/// This produces a JSON-LD DID Document that can be consumed by ssi's
/// verification and resolution infrastructure.
impl DidDocument {
    /// Serialize to an ssi-compatible JSON-LD value.
    ///
    /// The output is compatible with `ssi::dids::Document` deserialization.
    pub fn to_ssi_json(&self) -> DidResult<Value> {
        // Our serialization is already W3C DID Core v1.1 compliant,
        // so we just serialize to JSON Value.
        Ok(serde_json::to_value(self)?)
    }

    /// Create from an ssi-compatible JSON-LD value.
    ///
    /// Accepts JSON that follows the W3C DID Core v1.1 structure.
    pub fn from_ssi_json(value: &Value) -> DidResult<Self> {
        serde_json::from_value(value.clone()).map_err(DidError::from)
    }
}

/// Convert between libp2p Ed25519 keypair and ssi JWK format.
pub mod jwk {
    use super::*;

    /// Convert a libp2p Ed25519 public key to an ssi JWK JSON value.
    ///
    /// The resulting JWK has:
    /// - `kty`: `"OKP"`
    /// - `crv`: `"Ed25519"`
    /// - `x`: base64url-encoded public key
    pub fn ed25519_pubkey_to_jwk(pubkey: &libp2p_identity::PublicKey) -> DidResult<Value> {
        let ed_key = pubkey
            .clone()
            .try_into_ed25519()
            .map_err(|_| DidError::NotEd25519)?;
        let bytes = ed_key.to_bytes();
        let x = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);

        Ok(serde_json::json!({
            "kty": "OKP",
            "crv": "Ed25519",
            "x": x,
        }))
    }

    /// Convert a libp2p Ed25519 keypair to an ssi JWK JSON value (with private key).
    ///
    /// The resulting JWK includes both public (`x`) and private (`d`) key components.
    pub fn ed25519_keypair_to_jwk(keypair: &libp2p_identity::Keypair) -> DidResult<Value> {
        let ed_keypair = keypair
            .clone()
            .try_into_ed25519()
            .map_err(|_| DidError::NotEd25519)?;

        let pubkey_bytes = ed_keypair.public().to_bytes();
        let secret = ed_keypair.secret();
        let secret_bytes = secret.as_ref();

        let x = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pubkey_bytes);
        let d = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&secret_bytes[..32]);

        Ok(serde_json::json!({
            "kty": "OKP",
            "crv": "Ed25519",
            "x": x,
            "d": d,
        }))
    }

    /// Extract an Ed25519 public key from a JWK JSON value and create a
    /// libp2p `PublicKey`.
    pub fn jwk_to_ed25519_pubkey(jwk: &Value) -> DidResult<libp2p_identity::PublicKey> {
        let kty = jwk["kty"]
            .as_str()
            .ok_or_else(|| DidError::InvalidFormat("JWK missing 'kty'".to_string()))?;
        let crv = jwk["crv"]
            .as_str()
            .ok_or_else(|| DidError::InvalidFormat("JWK missing 'crv'".to_string()))?;

        if kty != "OKP" || crv != "Ed25519" {
            return Err(DidError::InvalidFormat(format!(
                "expected OKP/Ed25519 JWK, got {kty}/{crv}"
            )));
        }

        let x = jwk["x"]
            .as_str()
            .ok_or_else(|| DidError::InvalidFormat("JWK missing 'x'".to_string()))?;

        let pubkey_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(x)
            .map_err(|e| DidError::InvalidFormat(format!("invalid base64 in JWK 'x': {e}")))?;

        let ed_pubkey = libp2p_identity::ed25519::PublicKey::try_from_bytes(&pubkey_bytes)
            .map_err(|e| DidError::KeyError(format!("invalid Ed25519 key from JWK: {e}")))?;

        Ok(libp2p_identity::PublicKey::from(ed_pubkey))
    }
}

/// Convert our `VerificationMethod` to/from ssi-compatible JSON.
impl VerificationMethod {
    /// Convert to ssi-compatible JSON value.
    pub fn to_ssi_json(&self) -> DidResult<Value> {
        Ok(serde_json::to_value(self)?)
    }
}

/// Convert our `Service` to/from ssi-compatible JSON.
impl Service {
    /// Convert to ssi-compatible JSON value.
    pub fn to_ssi_json(&self) -> DidResult<Value> {
        Ok(serde_json::to_value(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_manager::{Ed25519KeyManager, KeyManager};
    use crate::method::{DidMethod, DidP2p};

    #[test]
    fn test_did_document_to_ssi_json() {
        let keys = Ed25519KeyManager::generate_new().unwrap();
        let method = DidP2p::new();
        let did = method.create(keys.keypair().unwrap()).unwrap();
        let doc = method
            .resolve_with_key(&did, &keys.public_key().unwrap(), None)
            .unwrap();

        let json = doc.to_ssi_json().unwrap();

        assert_eq!(json["id"], did);
        assert!(json["@context"].is_array());
        assert!(json["verificationMethod"].is_array());
    }

    #[test]
    fn test_did_document_ssi_json_roundtrip() {
        let keys = Ed25519KeyManager::generate_new().unwrap();
        let method = DidP2p::new();
        let did = method.create(keys.keypair().unwrap()).unwrap();

        let mut doc = method
            .resolve_with_key(&did, &keys.public_key().unwrap(), None)
            .unwrap();
        doc.add_service(crate::document::Service::a2a_agent(
            &did,
            "/ip4/127.0.0.1/tcp/9000",
        ));

        let json = doc.to_ssi_json().unwrap();
        let roundtripped = DidDocument::from_ssi_json(&json).unwrap();

        assert_eq!(doc, roundtripped);
    }

    #[test]
    fn test_ed25519_pubkey_to_jwk() {
        let keys = Ed25519KeyManager::generate_new().unwrap();
        let pubkey = keys.public_key().unwrap();

        let jwk_val = jwk::ed25519_pubkey_to_jwk(&pubkey).unwrap();

        assert_eq!(jwk_val["kty"], "OKP");
        assert_eq!(jwk_val["crv"], "Ed25519");
        assert!(jwk_val["x"].is_string());
        // No private key
        assert!(jwk_val.get("d").is_none());
    }

    #[test]
    fn test_ed25519_keypair_to_jwk() {
        let keys = Ed25519KeyManager::generate_new().unwrap();

        let jwk_val = jwk::ed25519_keypair_to_jwk(keys.keypair().unwrap()).unwrap();

        assert_eq!(jwk_val["kty"], "OKP");
        assert_eq!(jwk_val["crv"], "Ed25519");
        assert!(jwk_val["x"].is_string());
        assert!(jwk_val["d"].is_string());
    }

    #[test]
    fn test_jwk_pubkey_roundtrip() {
        let keys = Ed25519KeyManager::generate_new().unwrap();
        let original = keys.public_key().unwrap();

        let jwk_val = jwk::ed25519_pubkey_to_jwk(&original).unwrap();
        let recovered = jwk::jwk_to_ed25519_pubkey(&jwk_val).unwrap();

        assert_eq!(original, recovered);
    }

    #[test]
    fn test_jwk_invalid_format() {
        let bad_jwk = serde_json::json!({"kty": "RSA", "n": "abc"});
        assert!(jwk::jwk_to_ed25519_pubkey(&bad_jwk).is_err());

        let missing_x = serde_json::json!({"kty": "OKP", "crv": "Ed25519"});
        assert!(jwk::jwk_to_ed25519_pubkey(&missing_x).is_err());
    }

    #[test]
    fn test_verification_method_to_ssi_json() {
        let vm = VerificationMethod::ed25519("did:p2p:test", "keys-1", "zBase58Key".to_string());
        let json = vm.to_ssi_json().unwrap();

        assert_eq!(json["type"], "Ed25519VerificationKey2020");
        assert_eq!(json["controller"], "did:p2p:test");
        assert!(json["publicKeyMultibase"].is_string());
    }

    #[test]
    fn test_service_to_ssi_json() {
        let svc = Service::a2a_agent("did:p2p:test", "/ip4/127.0.0.1/tcp/9000");
        let json = svc.to_ssi_json().unwrap();

        assert_eq!(json["type"], "A2AAgent");
        assert_eq!(json["serviceEndpoint"], "/ip4/127.0.0.1/tcp/9000");
    }
}
