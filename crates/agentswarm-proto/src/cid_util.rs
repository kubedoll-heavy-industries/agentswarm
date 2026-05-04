//! Content-addressing primitives using BLAKE3 and CIDs.
//!
//! Following the IPLD content-addressing model, agentswarm identifies content
//! by its BLAKE3 hash, wrapped in a CID (Content Identifier) using multihash
//! encoding. This makes all protocol objects tamper-evident and self-describing.
//!
//! # CID construction
//!
//! The default CID version is v1 with the BLAKE3-256 multihash code (0x1e)
//! and DAG-JSON (0x0129) codec, which is the natural serialization format
//! for A2A protocol types.

use blake3::Hasher;
use cid::Cid;
use multihash::Multihash;

/// Multicodec code for BLAKE3-256.
///
/// See: <https://github.com/multiformats/multicodec/blob/master/table.csv>
/// BLAKE3 is registered under code 0x1e (30).
pub const BLAKE3_256_CODE: u64 = 0x1e;

/// Multicodec code for DAG-JSON.
pub const DAG_JSON_CODE: u64 = 0x0129;

/// Compute a BLAKE3-256 hash of the input data.
pub fn blake3_hash(data: &[u8]) -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(data);
    hasher.finalize().into()
}

/// Create a CIDv1 from BLAKE3-256 hashed data, using DAG-JSON codec.
///
/// Uses the `multihash` crate for proper multihash construction and the
/// `cid` crate for CIDv1 encoding.
pub fn cid_from_blake3(data: &[u8]) -> Cid {
    let hash = blake3_hash(data);
    let mh = Multihash::wrap(BLAKE3_256_CODE, &hash)
        .expect("BLAKE3-256 hash is 32 bytes, within multihash size limits");
    Cid::new_v1(DAG_JSON_CODE, mh)
}

/// Create a CIDv1 from BLAKE3-256 hashed data with a custom codec.
pub fn cid_from_blake3_with_codec(data: &[u8], codec: u64) -> Cid {
    let hash = blake3_hash(data);
    let mh = Multihash::wrap(BLAKE3_256_CODE, &hash)
        .expect("BLAKE3-256 hash is 32 bytes, within multihash size limits");
    Cid::new_v1(codec, mh)
}

/// Parse a CID string into a `cid::Cid`.
pub fn parse_cid(s: &str) -> Result<Cid, cid::Error> {
    Cid::try_from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_blake3_hash_deterministic() {
        let data = b"hello agentswarm";
        let h1 = blake3_hash(data);
        let h2 = blake3_hash(data);
        assert_eq!(h1, h2);
    }

    #[test]
    fn test_blake3_hash_differs_on_input() {
        assert_ne!(blake3_hash(b"foo"), blake3_hash(b"bar"));
    }

    #[test]
    fn test_cid_roundtrip() {
        let data = br#"{"message_id":"m1","role":"user"}"#;
        let cid = cid_from_blake3(data);
        let cid_str = cid.to_string();
        let parsed = parse_cid(&cid_str).unwrap();
        assert_eq!(cid, parsed);
    }

    #[test]
    fn test_cid_different_data_different_cid() {
        let cid1 = cid_from_blake3(b"data-A");
        let cid2 = cid_from_blake3(b"data-B");
        assert_ne!(cid1, cid2);
    }

    #[test]
    fn test_cid_uses_blake3_multicodec() {
        let cid = cid_from_blake3(b"test");
        assert_eq!(cid.hash().code(), BLAKE3_256_CODE);
        assert_eq!(cid.codec(), DAG_JSON_CODE);
    }
}
