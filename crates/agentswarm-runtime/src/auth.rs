//! UCAN capability authentication middleware for the runtime.
//!
//! Verifies UCAN tokens embedded in JSON-RPC requests, enforcing
//! capability-based access control for A2A methods.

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
    #[error("capability denied: {0}")]
    CapabilityDenied(String),
}

pub struct AuthMiddleware {
    verifier: UcanVerifier,
    require_auth: bool,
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
        }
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
        AuthError::CapabilityDenied(_) => error_codes::AUTH_INVALID,
    }
}
