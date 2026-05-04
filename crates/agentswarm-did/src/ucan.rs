//! UCAN (User Controlled Authorization Network) capability delegation.
//!
//! Implements UCAN-inspired capability tokens for delegating A2A skills
//! between agents. An agent (issuer) can grant another agent (audience)
//! permission to use specific skills, with optional further delegation.
//!
//! Tokens are signed JWTs using Ed25519, with capabilities mapped to
//! A2A agent skills.
//!
//! Verification uses libp2p-identity's `PublicKey::verify()` for Ed25519
//! signatures, and proper Multihash extraction to obtain public keys from
//! PeerIds embedded in `did:p2p` DIDs.
//!
//! Reference: <https://github.com/ucan-wg/spec>

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use ed25519_dalek::{Signer, SigningKey};
use serde::{Deserialize, Serialize};

use crate::error::{DidError, DidResult};
use crate::method::{DidMethod, DidP2p, peer_id_to_public_key};

/// UCAN version we implement.
pub const UCAN_VERSION: &str = "0.10.0";

/// A UCAN token for capability delegation between agents.
///
/// The token is a signed JWT containing:
/// - `iss`: the issuer's DID (delegator)
/// - `aud`: the audience's DID (delegatee)
/// - `exp`: expiration time
/// - `att`: attenuated capabilities (A2A skills)
/// - `prf`: proof chain (parent UCAN tokens)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UcanToken {
    /// JWT header.
    pub header: UcanHeader,
    /// JWT payload.
    pub payload: UcanPayload,
    /// Base64url-encoded Ed25519 signature.
    pub signature: String,
}

/// UCAN JWT header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UcanHeader {
    /// Algorithm (always `"EdDSA"` for Ed25519).
    pub alg: String,
    /// Token type.
    pub typ: String,
    /// UCAN version.
    pub ucv: String,
}

impl Default for UcanHeader {
    fn default() -> Self {
        Self {
            alg: "EdDSA".to_string(),
            typ: "JWT".to_string(),
            ucv: UCAN_VERSION.to_string(),
        }
    }
}

/// UCAN JWT payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UcanPayload {
    /// Issuer DID (the agent granting capabilities).
    pub iss: String,
    /// Audience DID (the agent receiving capabilities).
    pub aud: String,
    /// Expiration time (Unix timestamp).
    pub exp: i64,
    /// Not-before time (Unix timestamp, optional).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nbf: Option<i64>,
    /// Nonce (optional, for replay protection).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nnc: Option<String>,
    /// Attenuated capabilities (A2A skills being delegated).
    pub att: Vec<Capability>,
    /// Proof chain — encoded parent UCAN tokens that authorize this delegation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prf: Vec<String>,
}

/// A capability being delegated (maps to an A2A skill).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capability {
    /// The resource being accessed (e.g., `"a2a://<did>/skills/<skill-id>"`).
    pub with: String,
    /// The action permitted (e.g., `"a2a/invoke"`, `"a2a/delegate"`).
    pub can: String,
    /// Additional constraints (optional).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nb: Option<serde_json::Value>,
}

impl Capability {
    /// Create a capability to invoke an A2A skill.
    pub fn invoke_skill(issuer_did: &str, skill_id: &str) -> Self {
        Self {
            with: format!("a2a://{issuer_did}/skills/{skill_id}"),
            can: "a2a/invoke".to_string(),
            nb: None,
        }
    }

    /// Create a capability to delegate an A2A skill (allows further delegation).
    pub fn delegate_skill(issuer_did: &str, skill_id: &str) -> Self {
        Self {
            with: format!("a2a://{issuer_did}/skills/{skill_id}"),
            can: "a2a/delegate".to_string(),
            nb: None,
        }
    }

    /// Check if this capability is for skill invocation.
    pub fn is_invoke(&self) -> bool {
        self.can == "a2a/invoke"
    }

    /// Check if this capability allows further delegation.
    pub fn is_delegate(&self) -> bool {
        self.can == "a2a/delegate"
    }
}

// ============================================================================
// UcanBuilder
// ============================================================================

/// Builder for creating UCAN tokens.
///
/// # Example
///
/// ```
/// use agentswarm_did::ucan::{UcanBuilder, Capability};
/// use agentswarm_did::{DidP2p, DidMethod, Ed25519KeyManager, KeyManager};
///
/// let mut issuer_keys = Ed25519KeyManager::generate_new().unwrap();
/// let mut audience_keys = Ed25519KeyManager::generate_new().unwrap();
/// let method = DidP2p::new();
///
/// let issuer_did = method.create(issuer_keys.keypair().unwrap()).unwrap();
/// let audience_did = method.create(audience_keys.keypair().unwrap()).unwrap();
///
/// let token = UcanBuilder::new(&issuer_did, &audience_did)
///     .with_lifetime_hours(24)
///     .capability(Capability::invoke_skill(&issuer_did, "summarize"))
///     .sign(issuer_keys.keypair().unwrap())
///     .unwrap();
/// ```
pub struct UcanBuilder {
    issuer: String,
    audience: String,
    expiration: Option<i64>,
    not_before: Option<i64>,
    nonce: Option<String>,
    capabilities: Vec<Capability>,
    proofs: Vec<String>,
}

impl UcanBuilder {
    /// Create a new UCAN builder.
    pub fn new(issuer_did: &str, audience_did: &str) -> Self {
        Self {
            issuer: issuer_did.to_string(),
            audience: audience_did.to_string(),
            expiration: None,
            not_before: None,
            nonce: None,
            capabilities: Vec::new(),
            proofs: Vec::new(),
        }
    }

    /// Set the expiration as a Unix timestamp.
    pub fn expires_at(mut self, timestamp: i64) -> Self {
        self.expiration = Some(timestamp);
        self
    }

    /// Set the expiration as a duration from now.
    pub fn with_lifetime(mut self, duration: Duration) -> Self {
        self.expiration = Some((Utc::now() + duration).timestamp());
        self
    }

    /// Set the expiration as hours from now (convenience).
    pub fn with_lifetime_hours(self, hours: i64) -> Self {
        self.with_lifetime(Duration::hours(hours))
    }

    /// Set the not-before time.
    pub fn not_before(mut self, timestamp: i64) -> Self {
        self.not_before = Some(timestamp);
        self
    }

    /// Set a nonce for replay protection.
    pub fn with_nonce(mut self, nonce: String) -> Self {
        self.nonce = Some(nonce);
        self
    }

    /// Add a capability.
    pub fn capability(mut self, cap: Capability) -> Self {
        self.capabilities.push(cap);
        self
    }

    /// Add multiple capabilities.
    pub fn capabilities(mut self, caps: Vec<Capability>) -> Self {
        self.capabilities.extend(caps);
        self
    }

    /// Add a parent UCAN token as proof (for delegation chains).
    pub fn proof(mut self, encoded_ucan: String) -> Self {
        self.proofs.push(encoded_ucan);
        self
    }

    /// Sign the UCAN with the issuer's keypair.
    pub fn sign(self, keypair: &libp2p_identity::Keypair) -> DidResult<UcanToken> {
        let expected_did = DidP2p::new()
            .create_from_public_key(&keypair.public())
            .map_err(|e| DidError::KeyError(format!("keypair DID mismatch: {e}")))?;
        if expected_did != self.issuer {
            return Err(DidError::KeyError(format!(
                "keypair does not match issuer DID: expected {expected_did}, got {}",
                self.issuer
            )));
        }

        let expiration = self
            .expiration
            .unwrap_or_else(|| (Utc::now() + Duration::hours(1)).timestamp());

        let header = UcanHeader::default();
        let payload = UcanPayload {
            iss: self.issuer,
            aud: self.audience,
            exp: expiration,
            nbf: self.not_before,
            nnc: self.nonce,
            att: self.capabilities,
            prf: self.proofs,
        };

        let signing_input = encode_signing_input(&header, &payload)?;
        let signature = sign_ed25519(keypair, signing_input.as_bytes())?;

        Ok(UcanToken {
            header,
            payload,
            signature,
        })
    }
}

// ============================================================================
// UcanVerifier
// ============================================================================

/// Verifies UCAN tokens and delegation chains.
#[derive(Debug, Clone, Default)]
pub struct UcanVerifier;

impl UcanVerifier {
    /// Create a new verifier.
    pub fn new() -> Self {
        Self
    }

    /// Verify a UCAN token's signature and time validity.
    ///
    /// This checks:
    /// 1. The signature is valid for the issuer's public key
    /// 2. The token has not expired
    /// 3. The not-before time has passed (if set)
    pub fn verify(&self, token: &UcanToken) -> DidResult<()> {
        self.verify_at(token, Utc::now())
    }

    /// Verify a UCAN token at a specific time.
    pub fn verify_at(&self, token: &UcanToken, now: DateTime<Utc>) -> DidResult<()> {
        let now_ts = now.timestamp();
        if now_ts > token.payload.exp {
            return Err(DidError::ResolutionFailed("UCAN has expired".to_string()));
        }
        if let Some(nbf) = token.payload.nbf
            && now_ts < nbf
        {
            return Err(DidError::ResolutionFailed(
                "UCAN is not yet valid".to_string(),
            ));
        }

        let peer_id = DidP2p::peer_id_from_did(&token.payload.iss)?;
        let public_key = peer_id_to_public_key(&peer_id)?;

        let signing_input = encode_signing_input(&token.header, &token.payload)?;
        verify_ed25519(&public_key, signing_input.as_bytes(), &token.signature)?;

        Ok(())
    }

    /// Verify a delegation chain: a sequence of UCAN tokens where each
    /// token's audience matches the next token's issuer.
    ///
    /// Returns `Ok(())` if the entire chain is valid.
    pub fn verify_chain(&self, chain: &[UcanToken]) -> DidResult<()> {
        if chain.is_empty() {
            return Err(DidError::InvalidFormat(
                "delegation chain is empty".to_string(),
            ));
        }

        for (i, token) in chain.iter().enumerate() {
            self.verify(token)?;

            if i + 1 < chain.len() {
                let next = &chain[i + 1];
                if token.payload.aud != next.payload.iss {
                    return Err(DidError::InvalidFormat(format!(
                        "chain broken at index {i}: audience '{}' != next issuer '{}'",
                        token.payload.aud, next.payload.iss
                    )));
                }
            }

            for (j, prf) in token.payload.prf.iter().enumerate() {
                let parent = UcanToken::decode(prf)?;
                self.verify(&parent)?;
                if parent.payload.aud != token.payload.iss {
                    return Err(DidError::InvalidFormat(format!(
                        "proof {j} of token {i} audience '{}' does not match token issuer '{}'",
                        parent.payload.aud, token.payload.iss
                    )));
                }
            }
        }

        Ok(())
    }

    /// Check if a delegation chain grants a specific capability, properly
    /// attenuating through each link.
    ///
    /// The root token grants capabilities. Each subsequent token in the
    /// chain must either inherit or narrow the scope. A `delegate` capability
    /// allows passing the skill down; an `invoke` capability allows using
    /// it but not further delegating.
    pub fn has_capability(&self, chain: &[UcanToken], resource: &str, action: &str) -> bool {
        if chain.is_empty() {
            return false;
        }

        if self.verify_chain(chain).is_err() {
            return false;
        }

        // Walk the chain: each token's capabilities must be a subset of
        // what was granted to it by the previous token.
        for (i, token) in chain.iter().enumerate() {
            let has_matching_cap = token.payload.att.iter().any(|cap| {
                if cap.with != resource {
                    return false;
                }
                // "delegate" grants both delegation and invocation.
                // "invoke" only grants invocation.
                match action {
                    "a2a/delegate" => cap.can == "a2a/delegate",
                    "a2a/invoke" => cap.can == "a2a/invoke" || cap.can == "a2a/delegate",
                    _ => cap.can == action,
                }
            });

            if !has_matching_cap {
                return false;
            }

            // After the first token, check that the previous token
            // actually delegated the capability to this token's issuer.
            if i > 0 {
                let prev = &chain[i - 1];
                let prev_delegates = prev.payload.att.iter().any(|cap| {
                    if cap.with != resource {
                        return false;
                    }
                    // The previous token must have 'delegate' rights to pass it down.
                    cap.can == "a2a/delegate"
                });
                if !prev_delegates {
                    return false;
                }
            }
        }

        true
    }
}

// ============================================================================
// UcanToken encoding/decoding
// ============================================================================

impl UcanToken {
    /// Encode the UCAN as a JWT string (header.payload.signature).
    pub fn encode(&self) -> DidResult<String> {
        let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&self.header)?);
        let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&self.payload)?);
        Ok(format!("{header_b64}.{payload_b64}.{}", self.signature))
    }

    /// Decode a UCAN from a JWT string.
    pub fn decode(jwt: &str) -> DidResult<Self> {
        let parts: Vec<&str> = jwt.split('.').collect();
        if parts.len() != 3 {
            return Err(DidError::InvalidFormat(
                "JWT must have 3 parts separated by '.'".to_string(),
            ));
        }

        let header_bytes = URL_SAFE_NO_PAD
            .decode(parts[0])
            .map_err(|e| DidError::InvalidFormat(format!("invalid base64 header: {e}")))?;
        let payload_bytes = URL_SAFE_NO_PAD
            .decode(parts[1])
            .map_err(|e| DidError::InvalidFormat(format!("invalid base64 payload: {e}")))?;

        let header: UcanHeader = serde_json::from_slice(&header_bytes)?;
        let payload: UcanPayload = serde_json::from_slice(&payload_bytes)?;

        if header.alg != "EdDSA" {
            return Err(DidError::InvalidFormat(format!(
                "unsupported algorithm: {}",
                header.alg
            )));
        }

        Ok(UcanToken {
            header,
            payload,
            signature: parts[2].to_string(),
        })
    }
}

// ============================================================================
// Internal helpers — using libp2p-identity for signing/verification
// ============================================================================

fn encode_signing_input(header: &UcanHeader, payload: &UcanPayload) -> DidResult<String> {
    let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(header)?);
    let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(payload)?);
    Ok(format!("{header_b64}.{payload_b64}"))
}

/// Sign a message using a libp2p Ed25519 keypair via ed25519-dalek.
fn sign_ed25519(keypair: &libp2p_identity::Keypair, message: &[u8]) -> DidResult<String> {
    let ed_keypair = keypair
        .clone()
        .try_into_ed25519()
        .map_err(|_| DidError::NotEd25519)?;

    // Extract secret key bytes and create a dalek SigningKey.
    // libp2p's Ed25519 secret key is 32 bytes when accessed via as_ref().
    let secret: [u8; 32] = ed_keypair
        .secret()
        .as_ref()
        .try_into()
        .map_err(|_| DidError::KeyError("invalid secret key length".to_string()))?;
    let signing_key = SigningKey::from_bytes(&secret);
    let signature = signing_key.sign(message);
    Ok(URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}

/// Verify an Ed25519 signature using a libp2p PublicKey.
///
/// Uses libp2p-identity's `PublicKey::verify()` when possible, falling
/// back to ed25519-dalek for base64url signature decoding.
fn verify_ed25519(
    public_key: &libp2p_identity::PublicKey,
    message: &[u8],
    signature_b64: &str,
) -> DidResult<()> {
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(signature_b64)
        .map_err(|e| DidError::InvalidFormat(format!("invalid base64 signature: {e}")))?;

    if public_key.verify(message, &sig_bytes) {
        Ok(())
    } else {
        Err(DidError::ResolutionFailed(
            "signature verification failed".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_manager::{Ed25519KeyManager, KeyManager};
    use crate::method::DidMethod;

    fn setup_agent() -> (Ed25519KeyManager, String) {
        let keys = Ed25519KeyManager::generate_new().unwrap();
        let method = DidP2p::new();
        let did = method.create(keys.keypair().unwrap()).unwrap();
        (keys, did)
    }

    #[test]
    fn test_build_and_sign() {
        let (keys, did) = setup_agent();
        let (_, audience_did) = setup_agent();

        let token = UcanBuilder::new(&did, &audience_did)
            .with_lifetime_hours(24)
            .capability(Capability::invoke_skill(&did, "summarize"))
            .sign(keys.keypair().unwrap())
            .unwrap();

        assert_eq!(token.payload.iss, did);
        assert_eq!(token.payload.aud, audience_did);
        assert_eq!(token.payload.att.len(), 1);
        assert!(token.payload.att[0].is_invoke());
        assert_eq!(token.header.alg, "EdDSA");
        assert_eq!(token.header.ucv, UCAN_VERSION);
    }

    #[test]
    fn test_verify_valid_token() {
        let (keys, did) = setup_agent();
        let (_, audience_did) = setup_agent();

        let token = UcanBuilder::new(&did, &audience_did)
            .with_lifetime_hours(24)
            .capability(Capability::invoke_skill(&did, "translate"))
            .sign(keys.keypair().unwrap())
            .unwrap();

        let verifier = UcanVerifier::new();
        assert!(verifier.verify(&token).is_ok());
    }

    #[test]
    fn test_verify_expired_token() {
        let (keys, did) = setup_agent();
        let (_, audience_did) = setup_agent();

        let token = UcanBuilder::new(&did, &audience_did)
            .expires_at(0)
            .capability(Capability::invoke_skill(&did, "test"))
            .sign(keys.keypair().unwrap())
            .unwrap();

        let verifier = UcanVerifier::new();
        assert!(verifier.verify(&token).is_err());
    }

    #[test]
    fn test_verify_not_yet_valid() {
        let (keys, did) = setup_agent();
        let (_, audience_did) = setup_agent();

        let far_future = (Utc::now() + Duration::hours(100)).timestamp();
        let token = UcanBuilder::new(&did, &audience_did)
            .with_lifetime_hours(200)
            .not_before(far_future)
            .capability(Capability::invoke_skill(&did, "test"))
            .sign(keys.keypair().unwrap())
            .unwrap();

        let verifier = UcanVerifier::new();
        assert!(verifier.verify(&token).is_err());
    }

    #[test]
    fn test_encode_decode_roundtrip() {
        let (keys, did) = setup_agent();
        let (_, audience_did) = setup_agent();

        let token = UcanBuilder::new(&did, &audience_did)
            .with_lifetime_hours(1)
            .capability(Capability::invoke_skill(&did, "search"))
            .with_nonce("abc123".to_string())
            .sign(keys.keypair().unwrap())
            .unwrap();

        let encoded = token.encode().unwrap();
        let decoded = UcanToken::decode(&encoded).unwrap();

        assert_eq!(token.header, decoded.header);
        assert_eq!(token.payload, decoded.payload);
        assert_eq!(token.signature, decoded.signature);
    }

    #[test]
    fn test_verify_decoded_token() {
        let (keys, did) = setup_agent();
        let (_, audience_did) = setup_agent();

        let token = UcanBuilder::new(&did, &audience_did)
            .with_lifetime_hours(1)
            .capability(Capability::invoke_skill(&did, "search"))
            .sign(keys.keypair().unwrap())
            .unwrap();

        let encoded = token.encode().unwrap();
        let decoded = UcanToken::decode(&encoded).unwrap();

        let verifier = UcanVerifier::new();
        assert!(verifier.verify(&decoded).is_ok());
    }

    #[test]
    fn test_issuer_keypair_mismatch() {
        let (_, did_a) = setup_agent();
        let (keys_b, _) = setup_agent();

        let result = UcanBuilder::new(&did_a, &did_a)
            .with_lifetime_hours(1)
            .sign(keys_b.keypair().unwrap());

        assert!(result.is_err());
    }

    #[test]
    fn test_tampered_token_fails_verification() {
        let (keys, did) = setup_agent();
        let (_, audience_did) = setup_agent();

        let mut token = UcanBuilder::new(&did, &audience_did)
            .with_lifetime_hours(1)
            .capability(Capability::invoke_skill(&did, "search"))
            .sign(keys.keypair().unwrap())
            .unwrap();

        token
            .payload
            .att
            .push(Capability::invoke_skill(&did, "admin"));

        let verifier = UcanVerifier::new();
        assert!(verifier.verify(&token).is_err());
    }

    #[test]
    fn test_delegation_chain_a_to_b_to_c() {
        let (keys_a, did_a) = setup_agent();
        let (keys_b, did_b) = setup_agent();
        let (_, did_c) = setup_agent();

        let token_ab = UcanBuilder::new(&did_a, &did_b)
            .with_lifetime_hours(24)
            .capability(Capability::delegate_skill(&did_a, "summarize"))
            .sign(keys_a.keypair().unwrap())
            .unwrap();

        let token_bc = UcanBuilder::new(&did_b, &did_c)
            .with_lifetime_hours(12)
            .capability(Capability::invoke_skill(&did_a, "summarize"))
            .proof(token_ab.encode().unwrap())
            .sign(keys_b.keypair().unwrap())
            .unwrap();

        let verifier = UcanVerifier::new();

        assert!(verifier.verify(&token_ab).is_ok());
        assert!(verifier.verify(&token_bc).is_ok());
        assert!(verifier.verify_chain(&[token_ab, token_bc]).is_ok());
    }

    #[test]
    fn test_broken_chain() {
        let (keys_a, did_a) = setup_agent();
        let (_, did_b) = setup_agent();
        let (keys_c, did_c) = setup_agent();
        let (_, did_d) = setup_agent();

        let token_ab = UcanBuilder::new(&did_a, &did_b)
            .with_lifetime_hours(24)
            .capability(Capability::delegate_skill(&did_a, "test"))
            .sign(keys_a.keypair().unwrap())
            .unwrap();

        let token_cd = UcanBuilder::new(&did_c, &did_d)
            .with_lifetime_hours(24)
            .capability(Capability::invoke_skill(&did_c, "test"))
            .sign(keys_c.keypair().unwrap())
            .unwrap();

        let verifier = UcanVerifier::new();
        assert!(verifier.verify_chain(&[token_ab, token_cd]).is_err());
    }

    #[test]
    fn test_empty_chain_fails() {
        let verifier = UcanVerifier::new();
        assert!(verifier.verify_chain(&[]).is_err());
    }

    #[test]
    fn test_has_capability_invoke_granted() {
        let (keys_a, did_a) = setup_agent();
        let (_, did_b) = setup_agent();

        let token = UcanBuilder::new(&did_a, &did_b)
            .with_lifetime_hours(1)
            .capability(Capability::invoke_skill(&did_a, "summarize"))
            .sign(keys_a.keypair().unwrap())
            .unwrap();

        let verifier = UcanVerifier::new();
        let chain = [token];
        let resource = format!("a2a://{did_a}/skills/summarize");

        // invoke is granted by an invoke capability
        assert!(verifier.has_capability(&chain, &resource, "a2a/invoke"));
        // invoke does NOT grant delegate
        assert!(!verifier.has_capability(&chain, &resource, "a2a/delegate"));
    }

    #[test]
    fn test_has_capability_delegate_grants_invoke() {
        let (keys_a, did_a) = setup_agent();
        let (_, did_b) = setup_agent();

        let token = UcanBuilder::new(&did_a, &did_b)
            .with_lifetime_hours(1)
            .capability(Capability::delegate_skill(&did_a, "translate"))
            .sign(keys_a.keypair().unwrap())
            .unwrap();

        let verifier = UcanVerifier::new();
        let chain = [token];
        let resource = format!("a2a://{did_a}/skills/translate");

        // delegate grants both invoke and delegate
        assert!(verifier.has_capability(&chain, &resource, "a2a/invoke"));
        assert!(verifier.has_capability(&chain, &resource, "a2a/delegate"));
    }

    #[test]
    fn test_has_capability_delegation_chain_attenuation() {
        let (keys_a, did_a) = setup_agent();
        let (keys_b, did_b) = setup_agent();
        let (_, did_c) = setup_agent();

        // A delegates "summarize" to B with delegate rights
        let token_ab = UcanBuilder::new(&did_a, &did_b)
            .with_lifetime_hours(24)
            .capability(Capability::delegate_skill(&did_a, "summarize"))
            .sign(keys_a.keypair().unwrap())
            .unwrap();

        // B delegates "summarize" to C with invoke-only (attenuated)
        let token_bc = UcanBuilder::new(&did_b, &did_c)
            .with_lifetime_hours(12)
            .capability(Capability::invoke_skill(&did_a, "summarize"))
            .proof(token_ab.encode().unwrap())
            .sign(keys_b.keypair().unwrap())
            .unwrap();

        let verifier = UcanVerifier::new();
        let chain = [token_ab, token_bc];
        let resource = format!("a2a://{did_a}/skills/summarize");

        // C can invoke but NOT delegate (B only gave invoke rights)
        assert!(verifier.has_capability(&chain, &resource, "a2a/invoke"));
        assert!(!verifier.has_capability(&chain, &resource, "a2a/delegate"));
    }

    #[test]
    fn test_has_capability_wrong_resource() {
        let (keys_a, did_a) = setup_agent();
        let (_, did_b) = setup_agent();

        let token = UcanBuilder::new(&did_a, &did_b)
            .with_lifetime_hours(1)
            .capability(Capability::invoke_skill(&did_a, "summarize"))
            .sign(keys_a.keypair().unwrap())
            .unwrap();

        let verifier = UcanVerifier::new();
        let chain = [token];
        let wrong_resource = format!("a2a://{did_a}/skills/nonexistent");

        assert!(!verifier.has_capability(&chain, &wrong_resource, "a2a/invoke"));
    }

    #[test]
    fn test_multiple_capabilities() {
        let (keys, did) = setup_agent();
        let (_, aud) = setup_agent();

        let token = UcanBuilder::new(&did, &aud)
            .with_lifetime_hours(1)
            .capabilities(vec![
                Capability::invoke_skill(&did, "summarize"),
                Capability::invoke_skill(&did, "translate"),
                Capability::delegate_skill(&did, "search"),
            ])
            .sign(keys.keypair().unwrap())
            .unwrap();

        assert_eq!(token.payload.att.len(), 3);
    }

    #[test]
    fn test_capability_constructors() {
        let did = "did:p2p:12D3KooWTest";
        let invoke = Capability::invoke_skill(did, "summarize");
        assert_eq!(invoke.with, "a2a://did:p2p:12D3KooWTest/skills/summarize");
        assert_eq!(invoke.can, "a2a/invoke");
        assert!(invoke.is_invoke());
        assert!(!invoke.is_delegate());

        let delegate = Capability::delegate_skill(did, "translate");
        assert_eq!(delegate.can, "a2a/delegate");
        assert!(delegate.is_delegate());
        assert!(!delegate.is_invoke());
    }

    #[test]
    fn test_decode_invalid_jwt() {
        assert!(UcanToken::decode("not-a-jwt").is_err());
        assert!(UcanToken::decode("a.b").is_err());
        assert!(UcanToken::decode("a.b.c.d").is_err());
    }

    #[test]
    fn test_peer_id_to_public_key_roundtrip() {
        let keys = Ed25519KeyManager::generate_new().unwrap();
        let keypair = keys.keypair().unwrap();
        let peer_id = libp2p_identity::PeerId::from_public_key(&keypair.public());

        let extracted = peer_id_to_public_key(&peer_id).unwrap();
        assert_eq!(extracted, keypair.public());
    }
}
