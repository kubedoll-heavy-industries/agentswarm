//! Key management for DID operations.
//!
//! Provides Ed25519 key generation, storage, and rotation using
//! libp2p-identity primitives. Key rotation history is bounded to
//! prevent unbounded memory growth.
//!
//! ## DID continuity
//!
//! When rotating keys, the previous DID is recorded in the new DID Document's
//! `alsoKnownAs` field, maintaining identity continuity across key rotations.

use libp2p_identity::{Keypair, PeerId, PublicKey};
use zeroize::Zeroize;

use crate::document::DidDocument;
use crate::error::{DidError, DidResult};
use crate::method::{DidMethod, DidP2p};

/// Maximum number of previous keys retained after rotation.
const DEFAULT_MAX_PREVIOUS_KEYS: usize = 16;

/// Trait for managing cryptographic keys used in DID operations.
pub trait KeyManager {
    /// Generate a new Ed25519 keypair and set it as the active key.
    fn generate(&mut self) -> DidResult<()>;

    /// Get the active keypair.
    fn keypair(&self) -> DidResult<&Keypair>;

    /// Get the public key of the active keypair.
    fn public_key(&self) -> DidResult<PublicKey>;

    /// Get the PeerId derived from the active keypair.
    fn peer_id(&self) -> DidResult<PeerId>;

    /// Rotate the key: generate a new keypair, push the old one to history.
    fn rotate(&mut self) -> DidResult<()>;

    /// Get the number of previous keys (not counting the active key).
    fn previous_key_count(&self) -> usize;

    /// Generate a DID Document reflecting current identity, with previous
    /// DIDs listed in `alsoKnownAs` for key rotation continuity.
    fn did_document(&self) -> DidResult<DidDocument>;
}

/// In-memory Ed25519 key manager.
///
/// Manages an active Ed25519 keypair and keeps a bounded history of
/// rotated keys. Keys are held in memory only (not persisted to disk).
/// History depth is configurable; rotating beyond the limit discards the
/// oldest key.
#[derive(Debug)]
pub struct Ed25519KeyManager {
    active: Option<Keypair>,
    previous: Vec<Keypair>,
    max_previous: usize,
}

impl Ed25519KeyManager {
    /// Create a new key manager with no keys.
    pub fn new() -> Self {
        Self {
            active: None,
            previous: Vec::new(),
            max_previous: DEFAULT_MAX_PREVIOUS_KEYS,
        }
    }

    /// Create a new key manager with an auto-generated keypair.
    pub fn generate_new() -> DidResult<Self> {
        let mut mgr = Self::new();
        mgr.generate()?;
        Ok(mgr)
    }

    /// Create a key manager from an existing keypair.
    pub fn from_keypair(keypair: Keypair) -> DidResult<Self> {
        keypair
            .public()
            .try_into_ed25519()
            .map_err(|_| DidError::NotEd25519)?;
        Ok(Self {
            active: Some(keypair),
            previous: Vec::new(),
            max_previous: DEFAULT_MAX_PREVIOUS_KEYS,
        })
    }

    /// Create a key manager with a custom max history depth.
    pub fn with_max_previous(mut self, max: usize) -> Self {
        self.max_previous = max;
        self
    }

    /// Get all previous keypairs (oldest first).
    pub fn previous_keys(&self) -> &[Keypair] {
        &self.previous
    }
}

impl Default for Ed25519KeyManager {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyManager for Ed25519KeyManager {
    fn generate(&mut self) -> DidResult<()> {
        let keypair = Keypair::generate_ed25519();
        self.active = Some(keypair);
        Ok(())
    }

    fn keypair(&self) -> DidResult<&Keypair> {
        self.active
            .as_ref()
            .ok_or_else(|| DidError::KeyError("no active keypair".to_string()))
    }

    fn public_key(&self) -> DidResult<PublicKey> {
        Ok(self.keypair()?.public())
    }

    fn peer_id(&self) -> DidResult<PeerId> {
        Ok(PeerId::from_public_key(&self.keypair()?.public()))
    }

    fn rotate(&mut self) -> DidResult<()> {
        let old = self
            .active
            .take()
            .ok_or_else(|| DidError::KeyError("no active keypair to rotate".to_string()))?;

        // Evict oldest if at capacity.
        if self.previous.len() >= self.max_previous {
            let evicted = self.previous.remove(0);
            if let Ok(ed_kp) = evicted.try_into_ed25519() {
                let mut secret: [u8; 32] = ed_kp.secret().as_ref().try_into().unwrap_or([0u8; 32]);
                secret.zeroize();
            }
        }
        self.previous.push(old);

        let new_keypair = Keypair::generate_ed25519();
        self.active = Some(new_keypair);
        Ok(())
    }

    fn previous_key_count(&self) -> usize {
        self.previous.len()
    }

    fn did_document(&self) -> DidResult<DidDocument> {
        let method = DidP2p::new();
        let did = method.create(self.keypair()?)?;
        let also_known_as: Vec<String> = self
            .previous
            .iter()
            .filter_map(|kp| method.create(kp).ok())
            .collect();
        method.resolve_with_key(&did, &self.keypair()?.public(), Some(also_known_as))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_has_no_keys() {
        let mgr = Ed25519KeyManager::new();
        assert!(mgr.keypair().is_err());
        assert!(mgr.peer_id().is_err());
    }

    #[test]
    fn test_generate_new() {
        let mgr = Ed25519KeyManager::generate_new().unwrap();
        assert!(mgr.keypair().is_ok());
        assert!(mgr.peer_id().is_ok());
        assert_eq!(mgr.previous_key_count(), 0);
    }

    #[test]
    fn test_from_keypair() {
        let keypair = Keypair::generate_ed25519();
        let peer_id = PeerId::from_public_key(&keypair.public());

        let mgr = Ed25519KeyManager::from_keypair(keypair).unwrap();
        assert_eq!(mgr.peer_id().unwrap(), peer_id);
    }

    #[test]
    fn test_generate_replaces_active() {
        let mut mgr = Ed25519KeyManager::generate_new().unwrap();
        let peer_id1 = mgr.peer_id().unwrap();

        mgr.generate().unwrap();
        let peer_id2 = mgr.peer_id().unwrap();

        assert_ne!(peer_id1, peer_id2);
        // generate() does not push to history (that's rotate's job)
        assert_eq!(mgr.previous_key_count(), 0);
    }

    #[test]
    fn test_rotate() {
        let mut mgr = Ed25519KeyManager::generate_new().unwrap();
        let peer_id1 = mgr.peer_id().unwrap();

        mgr.rotate().unwrap();
        let peer_id2 = mgr.peer_id().unwrap();

        assert_ne!(peer_id1, peer_id2);
        assert_eq!(mgr.previous_key_count(), 1);

        // Old key is preserved
        let old_peer = PeerId::from_public_key(&mgr.previous_keys()[0].public());
        assert_eq!(old_peer, peer_id1);
    }

    #[test]
    fn test_rotate_multiple() {
        let mut mgr = Ed25519KeyManager::generate_new().unwrap();
        let id0 = mgr.peer_id().unwrap();

        mgr.rotate().unwrap();
        let id1 = mgr.peer_id().unwrap();

        mgr.rotate().unwrap();
        let id2 = mgr.peer_id().unwrap();

        assert_eq!(mgr.previous_key_count(), 2);
        assert_eq!(
            PeerId::from_public_key(&mgr.previous_keys()[0].public()),
            id0
        );
        assert_eq!(
            PeerId::from_public_key(&mgr.previous_keys()[1].public()),
            id1
        );
        assert_eq!(mgr.peer_id().unwrap(), id2);
    }

    #[test]
    fn test_rotate_evicts_oldest_at_capacity() {
        let mut mgr = Ed25519KeyManager::generate_new().unwrap();

        // Rotate more than the default max.
        for _ in 0..DEFAULT_MAX_PREVIOUS_KEYS + 4 {
            mgr.rotate().unwrap();
        }

        // Previous keys should be capped.
        assert!(mgr.previous_key_count() <= DEFAULT_MAX_PREVIOUS_KEYS);
    }

    #[test]
    fn test_rotate_without_active_fails() {
        let mut mgr = Ed25519KeyManager::new();
        assert!(mgr.rotate().is_err());
    }

    #[test]
    fn test_custom_max_previous() {
        let mgr = Ed25519KeyManager::generate_new()
            .unwrap()
            .with_max_previous(3);
        // Can't set max_previous after construction in current API,
        // but the builder works.
        assert_eq!(mgr.max_previous, 3);
    }

    #[test]
    fn test_public_key() {
        let mgr = Ed25519KeyManager::generate_new().unwrap();
        let pubkey = mgr.public_key().unwrap();
        assert!(pubkey.try_into_ed25519().is_ok());
    }
}
