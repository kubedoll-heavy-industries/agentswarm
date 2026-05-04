//! W3C DID Document types per DID Core v1.1.
//!
//! Implements the DID Document data model for `did:p2p` identity in agentswarm.
//! Includes all required verification relationships, `alsoKnownAs` for key
//! rotation continuity, and multi-valued service endpoints.
//!
//! Reference: <https://www.w3.org/TR/did-core/>

use serde::{Deserialize, Serialize};

/// The standard DID Core v1.1 JSON-LD context.
pub const DID_CONTEXT_V1: &str = "https://www.w3.org/ns/did/v1";

/// The Ed25519 verification key 2020 suite context.
pub const ED25519_CONTEXT: &str = "https://w3id.org/security/suites/ed25519-2020/v1";

/// W3C DID Document (DID Core v1.1).
///
/// Contains the DID subject's public keys, verification relationships,
/// service endpoints, and identity continuity fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DidDocument {
    /// JSON-LD context(s).
    #[serde(rename = "@context")]
    pub context: Vec<String>,

    /// The DID subject (e.g., `did:p2p:<base58-peer-id>`).
    pub id: String,

    /// Other identifiers for the same subject (key rotation, migration).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_known_as: Vec<String>,

    /// Public keys / verification methods.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification_method: Vec<VerificationMethod>,

    /// References to verification methods used for authentication.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authentication: Vec<String>,

    /// References to verification methods used for assertions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assertion_method: Vec<String>,

    /// References to verification methods for key agreement (encryption).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_agreement: Vec<String>,

    /// References to verification methods for capability invocation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capability_invocation: Vec<String>,

    /// References to verification methods for capability delegation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capability_delegation: Vec<String>,

    /// Service endpoints (e.g., A2A agent endpoint).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service: Vec<Service>,
}

impl DidDocument {
    /// Create a new DID Document with default contexts.
    pub fn new(id: String) -> Self {
        Self {
            context: vec![DID_CONTEXT_V1.to_string(), ED25519_CONTEXT.to_string()],
            id,
            also_known_as: Vec::new(),
            verification_method: Vec::new(),
            authentication: Vec::new(),
            assertion_method: Vec::new(),
            key_agreement: Vec::new(),
            capability_invocation: Vec::new(),
            capability_delegation: Vec::new(),
            service: Vec::new(),
        }
    }

    /// Add a verification method and register it for all applicable purposes.
    ///
    /// Registers the key for `authentication`, `assertion_method`,
    /// `capability_invocation`, and `capability_delegation` — the standard
    /// set for an Ed25519 key used by a `did:p2p` agent.
    pub fn add_verification_method(&mut self, method: VerificationMethod) {
        let id = method.id.clone();
        self.verification_method.push(method);
        self.authentication.push(id.clone());
        self.assertion_method.push(id.clone());
        self.capability_invocation.push(id.clone());
        self.capability_delegation.push(id);
    }

    /// Add an `alsoKnownAs` reference (for DID continuity across key rotation).
    pub fn add_also_known_as(&mut self, did: String) {
        self.also_known_as.push(did);
    }

    /// Add a service endpoint.
    pub fn add_service(&mut self, service: Service) {
        self.service.push(service);
    }

    /// Serialize to JSON string.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Deserialize from JSON string.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }
}

/// A verification method within a DID Document.
///
/// Represents a public key that can be used to authenticate the DID subject
/// or verify signatures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationMethod {
    /// Fragment identifier (e.g., `did:p2p:<peer-id>#keys-1`).
    pub id: String,

    /// The type of key (e.g., `Ed25519VerificationKey2020` or `Multikey`).
    #[serde(rename = "type")]
    pub type_: String,

    /// The DID that controls this key.
    pub controller: String,

    /// The public key encoded as multibase (base58btc with 'z' prefix).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_key_multibase: Option<String>,
}

impl VerificationMethod {
    /// Create a new Ed25519 verification method.
    pub fn ed25519(did: &str, key_id: &str, public_key_multibase: String) -> Self {
        Self {
            id: format!("{}#{}", did, key_id),
            type_: "Ed25519VerificationKey2020".to_string(),
            controller: did.to_string(),
            public_key_multibase: Some(public_key_multibase),
        }
    }

    /// Create a Multikey verification method (the newer W3C standard).
    pub fn multikey(did: &str, key_id: &str, public_key_multibase: String) -> Self {
        Self {
            id: format!("{}#{}", did, key_id),
            type_: "Multikey".to_string(),
            controller: did.to_string(),
            public_key_multibase: Some(public_key_multibase),
        }
    }
}

/// A service endpoint value per DID Core v1.1.
///
/// `serviceEndpoint` can be a string, a map, or an array. This enum covers
/// all three cases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ServiceEndpoint {
    Uri(String),
    Map(serde_json::Map<String, serde_json::Value>),
    Array(Vec<String>),
}

impl ServiceEndpoint {
    pub fn first_uri(&self) -> Option<&str> {
        match self {
            ServiceEndpoint::Uri(s) => Some(s),
            ServiceEndpoint::Array(v) => v.first().map(|s| s.as_str()),
            ServiceEndpoint::Map(_) => None,
        }
    }
}

/// A service endpoint in a DID Document.
///
/// Describes a network service operated by the DID subject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Service {
    /// Fragment identifier (e.g., `did:p2p:<peer-id>#a2a`).
    pub id: String,

    /// The type of service (e.g., `A2AAgent`).
    #[serde(rename = "type")]
    pub type_: String,

    /// The service endpoint — URI, structured map, or array.
    pub service_endpoint: ServiceEndpoint,
}

impl Service {
    /// Create a new A2A agent service endpoint (single URI).
    pub fn a2a_agent(did: &str, endpoint: &str) -> Self {
        Self {
            id: format!("{}#a2a", did),
            type_: "A2AAgent".to_string(),
            service_endpoint: ServiceEndpoint::Uri(endpoint.to_string()),
        }
    }

    /// Create a new A2A agent service endpoint with multiple addresses.
    pub fn a2a_agent_multi(did: &str, endpoints: Vec<String>) -> Self {
        Self {
            id: format!("{}#a2a", did),
            type_: "A2AAgent".to_string(),
            service_endpoint: ServiceEndpoint::Array(endpoints),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_did_document_new() {
        let doc = DidDocument::new("did:p2p:12D3KooWTest".to_string());
        assert_eq!(doc.id, "did:p2p:12D3KooWTest");
        assert_eq!(doc.context.len(), 2);
        assert_eq!(doc.context[0], DID_CONTEXT_V1);
        assert_eq!(doc.context[1], ED25519_CONTEXT);
        assert!(doc.verification_method.is_empty());
        assert!(doc.authentication.is_empty());
        assert!(doc.service.is_empty());
        assert!(doc.also_known_as.is_empty());
        assert!(doc.capability_delegation.is_empty());
        assert!(doc.capability_invocation.is_empty());
        assert!(doc.key_agreement.is_empty());
    }

    #[test]
    fn test_add_verification_method() {
        let did = "did:p2p:12D3KooWTest";
        let mut doc = DidDocument::new(did.to_string());
        let vm = VerificationMethod::ed25519(did, "keys-1", "zBase58EncodedKey".to_string());
        doc.add_verification_method(vm);

        assert_eq!(doc.verification_method.len(), 1);
        assert_eq!(doc.authentication, vec!["did:p2p:12D3KooWTest#keys-1"]);
        assert_eq!(doc.assertion_method, vec!["did:p2p:12D3KooWTest#keys-1"]);
        assert_eq!(
            doc.capability_invocation,
            vec!["did:p2p:12D3KooWTest#keys-1"]
        );
        assert_eq!(
            doc.capability_delegation,
            vec!["did:p2p:12D3KooWTest#keys-1"]
        );
    }

    #[test]
    fn test_add_also_known_as() {
        let mut doc = DidDocument::new("did:p2p:newid".to_string());
        doc.add_also_known_as("did:p2p:oldid".to_string());
        assert_eq!(doc.also_known_as, vec!["did:p2p:oldid"]);
    }

    #[test]
    fn test_multikey_verification_method() {
        let did = "did:p2p:12D3KooWTest";
        let vm = VerificationMethod::multikey(did, "keys-1", "z6MkTestKey".to_string());
        assert_eq!(vm.type_, "Multikey");
        assert_eq!(vm.id, "did:p2p:12D3KooWTest#keys-1");
    }

    #[test]
    fn test_service_endpoint_variants() {
        let uri = ServiceEndpoint::Uri("/ip4/127.0.0.1/tcp/9000".to_string());
        let json = serde_json::to_string(&uri).unwrap();
        assert!(json.starts_with('"'));

        let arr = ServiceEndpoint::Array(vec!["addr1".to_string(), "addr2".to_string()]);
        let json = serde_json::to_string(&arr).unwrap();
        assert!(json.starts_with('['));
    }

    #[test]
    fn test_add_service() {
        let did = "did:p2p:12D3KooWTest";
        let mut doc = DidDocument::new(did.to_string());
        doc.add_service(Service::a2a_agent(did, "/ip4/127.0.0.1/tcp/9000"));

        assert_eq!(doc.service.len(), 1);
        assert_eq!(doc.service[0].type_, "A2AAgent");
    }

    #[test]
    fn test_json_roundtrip() {
        let did = "did:p2p:12D3KooWTest";
        let mut doc = DidDocument::new(did.to_string());
        doc.add_verification_method(VerificationMethod::ed25519(
            did,
            "keys-1",
            "zBase58Key".to_string(),
        ));
        doc.add_also_known_as("did:p2p:oldid".to_string());
        doc.add_service(Service::a2a_agent(did, "/ip4/127.0.0.1/tcp/9000"));

        let json = doc.to_json().unwrap();
        let parsed = DidDocument::from_json(&json).unwrap();
        assert_eq!(doc, parsed);
    }

    #[test]
    fn test_json_roundtrip_multi_endpoint() {
        let did = "did:p2p:12D3KooWTest";
        let mut doc = DidDocument::new(did.to_string());
        doc.add_service(Service::a2a_agent_multi(
            did,
            vec![
                "/ip4/1.2.3.4/tcp/9000".to_string(),
                "/ip4/5.6.7.8/tcp/9000".to_string(),
            ],
        ));

        let json = doc.to_json().unwrap();
        let parsed = DidDocument::from_json(&json).unwrap();
        assert_eq!(doc, parsed);
    }

    #[test]
    fn test_json_ld_context_field() {
        let doc = DidDocument::new("did:p2p:test".to_string());
        let json = doc.to_json().unwrap();
        assert!(json.contains("\"@context\""));
        assert!(json.contains(DID_CONTEXT_V1));
    }

    #[test]
    fn test_camel_case_serialization() {
        let did = "did:p2p:test";
        let vm = VerificationMethod::ed25519(did, "keys-1", "zKey".to_string());
        let json = serde_json::to_string(&vm).unwrap();
        assert!(json.contains("\"publicKeyMultibase\""));
        assert!(json.contains("\"type\""));
        assert!(!json.contains("\"type_\""));
    }

    #[test]
    fn test_capability_fields_in_json() {
        let did = "did:p2p:test";
        let mut doc = DidDocument::new(did.to_string());
        doc.add_verification_method(VerificationMethod::ed25519(
            did,
            "keys-1",
            "zKey".to_string(),
        ));
        doc.add_also_known_as("did:p2p:previous-key".to_string());
        let val: serde_json::Value = serde_json::to_value(&doc).unwrap();
        assert!(val.get("capabilityInvocation").is_some());
        assert!(val.get("capabilityDelegation").is_some());
        assert!(val.get("keyAgreement").is_none());
        assert!(val.get("alsoKnownAs").is_some());
    }
}
