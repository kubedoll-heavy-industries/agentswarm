//! UCAN capability authentication middleware for the runtime.
//!
//! Verifies UCAN tokens embedded in JSON-RPC requests, enforcing
//! capability-based access control for A2A methods.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use agentswarm_did::ucan::{UcanToken, UcanVerifier};
use agentswarm_proto::jsonrpc::error_codes;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("UCAN token required but not provided")]
    TokenMissing,
    #[error("UCAN token invalid: {0}")]
    TokenInvalid(String),
    #[error("UCAN token expired")]
    TokenExpired,
    #[error("UCAN audience mismatch: {0}")]
    AudienceMismatch(String),
    #[error("UCAN replay detected: {0}")]
    ReplayDetected(String),
    #[error("capability denied: {0}")]
    CapabilityDenied(String),
}

pub struct AuthMiddleware {
    verifier: UcanVerifier,
    require_auth: bool,
    audience_did: Option<String>,
    seen_nonces: Arc<Mutex<HashSet<String>>>,
}

impl Default for AuthMiddleware {
    fn default() -> Self {
        Self::new()
    }
}

impl AuthMiddleware {
    pub fn new() -> Self {
        Self {
            verifier: UcanVerifier::new(),
            require_auth: true,
            audience_did: None,
            seen_nonces: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn for_audience(audience_did: impl Into<String>) -> Self {
        Self::new().with_audience(audience_did)
    }

    pub fn with_audience(mut self, audience_did: impl Into<String>) -> Self {
        self.audience_did = Some(audience_did.into());
        self
    }

    pub fn with_optional_auth(mut self) -> Self {
        self.require_auth = false;
        self
    }

    pub async fn verify_request(
        &self,
        ucan_token: Option<&str>,
        resource: &str,
        action: &str,
    ) -> Result<(), AuthError> {
        let token = match ucan_token {
            Some(t) => t,
            None if !self.require_auth => return Ok(()),
            None => return Err(AuthError::TokenMissing),
        };

        let ucan = UcanToken::decode(token).map_err(|e| AuthError::TokenInvalid(e.to_string()))?;

        let now = chrono::Utc::now().timestamp();
        if now > ucan.payload.exp {
            return Err(AuthError::TokenExpired);
        }
        if let Some(nbf) = ucan.payload.nbf
            && now < nbf
        {
            return Err(AuthError::TokenExpired);
        }

        self.verifier
            .verify(&ucan)
            .map_err(|e| AuthError::TokenInvalid(e.to_string()))?;

        if let Some(expected_audience) = &self.audience_did
            && &ucan.payload.aud != expected_audience
        {
            return Err(AuthError::AudienceMismatch(format!(
                "expected {expected_audience}, got {}",
                ucan.payload.aud
            )));
        }

        if let Some(nonce) = &ucan.payload.nnc {
            let replay_key = format!("{}|{}|{nonce}", ucan.payload.iss, ucan.payload.aud);
            let mut seen_nonces = self
                .seen_nonces
                .lock()
                .map_err(|_| AuthError::TokenInvalid("nonce cache poisoned".to_string()))?;
            if !seen_nonces.insert(replay_key.clone()) {
                return Err(AuthError::ReplayDetected(replay_key));
            }
        }

        if !self.verifier.has_capability(&[ucan], resource, action) {
            return Err(AuthError::CapabilityDenied(format!(
                "{action} on {resource}"
            )));
        }

        Ok(())
    }
}

pub fn auth_error_code(err: &AuthError) -> i32 {
    match err {
        AuthError::TokenMissing => error_codes::AUTH_REQUIRED,
        AuthError::TokenInvalid(_) => error_codes::AUTH_INVALID,
        AuthError::TokenExpired => error_codes::AUTH_INVALID,
        AuthError::AudienceMismatch(_) => error_codes::AUTH_INVALID,
        AuthError::ReplayDetected(_) => error_codes::AUTH_INVALID,
        AuthError::CapabilityDenied(_) => error_codes::AUTH_INVALID,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentswarm_did::key_manager::{Ed25519KeyManager, KeyManager};
    use agentswarm_did::method::{DidMethod, DidP2p};
    use agentswarm_did::ucan::{Capability, UcanBuilder};

    fn setup_agent() -> (Ed25519KeyManager, String) {
        let keys = Ed25519KeyManager::generate_new().unwrap();
        let did = DidP2p::new().create(keys.keypair().unwrap()).unwrap();
        (keys, did)
    }

    #[tokio::test]
    async fn verify_request_rejects_ucan_for_different_audience() {
        let (issuer_keys, issuer_did) = setup_agent();
        let (_, node_did) = setup_agent();
        let (_, other_did) = setup_agent();
        let resource = format!("a2a://{node_did}/tasks");
        let token = UcanBuilder::new(&issuer_did, &other_did)
            .with_lifetime_hours(1)
            .capability(Capability {
                with: resource.clone(),
                can: "a2a/invoke".to_string(),
                nb: None,
            })
            .sign(issuer_keys.keypair().unwrap())
            .unwrap()
            .encode()
            .unwrap();

        let err = AuthMiddleware::for_audience(node_did)
            .verify_request(Some(&token), &resource, "a2a/invoke")
            .await
            .unwrap_err();

        assert!(matches!(err, AuthError::AudienceMismatch(_)));
    }

    #[tokio::test]
    async fn verify_request_rejects_replayed_ucan_nonce() {
        let (issuer_keys, issuer_did) = setup_agent();
        let (_, node_did) = setup_agent();
        let resource = format!("a2a://{node_did}/tasks");
        let token = UcanBuilder::new(&issuer_did, &node_did)
            .with_lifetime_hours(1)
            .with_nonce("nonce-replay-smoke".to_string())
            .capability(Capability {
                with: resource.clone(),
                can: "a2a/invoke".to_string(),
                nb: None,
            })
            .sign(issuer_keys.keypair().unwrap())
            .unwrap()
            .encode()
            .unwrap();
        let auth = AuthMiddleware::for_audience(node_did);

        auth.verify_request(Some(&token), &resource, "a2a/invoke")
            .await
            .unwrap();
        let err = auth
            .verify_request(Some(&token), &resource, "a2a/invoke")
            .await
            .unwrap_err();

        assert!(matches!(err, AuthError::ReplayDetected(_)));
    }
}
