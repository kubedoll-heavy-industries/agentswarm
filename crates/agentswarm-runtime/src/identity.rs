//! Harness-neutral agent identity and runtime binding model.
//!
//! Agent identity is stable and portable. Harness sessions are disposable
//! runtime bindings that may move between OpenCode, Codex, Pi, or any other
//! execution substrate.

use std::collections::BTreeMap;

use agentswarm_did::method::DidP2p;
use agentswarm_proto::agent_card::AgentCard;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::RuntimeError;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentIdentity {
    /// Stable AgentSwarm identity record ID. This is not a harness handle.
    pub id: String,
    /// Human-readable alias in the local registry.
    pub name: String,
    /// Stable W3C DID for the agent.
    pub did: String,
    /// libp2p PeerId bound to the current DID key.
    pub peer_id: String,
    /// Optional local key reference. This is a reference, not key material.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_ref: Option<String>,
    /// Optional A2A agent card for network publication.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_card: Option<AgentCard>,
    /// Stable capability metadata. UCAN material can later point here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub capabilities: BTreeMap<String, serde_json::Value>,
    /// Additional implementation-specific metadata.
    #[serde(default)]
    pub metadata: serde_json::Value,
}

impl AgentIdentity {
    pub fn new(
        name: impl Into<String>,
        did: impl Into<String>,
        peer_id: impl Into<String>,
    ) -> Self {
        let peer_id = peer_id.into();
        Self {
            id: format!("agent_{peer_id}"),
            name: name.into(),
            did: did.into(),
            peer_id,
            key_ref: None,
            agent_card: None,
            capabilities: BTreeMap::new(),
            metadata: serde_json::Value::Null,
        }
    }

    /// Build an identity from a `did:p2p` DID and validate the DID/PeerId binding.
    pub fn from_did_p2p(
        name: impl Into<String>,
        did: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        let did = did.into();
        let peer_id = DidP2p::peer_id_from_did(&did)
            .map_err(|error| RuntimeError::AgentError(format!("invalid agent DID: {error}")))?;
        Ok(Self::new(name, did, peer_id.to_string()))
    }

    pub fn with_key_ref(mut self, key_ref: impl Into<String>) -> Self {
        self.key_ref = Some(key_ref.into());
        self
    }

    pub fn with_agent_card(mut self, agent_card: AgentCard) -> Self {
        self.agent_card = Some(agent_card);
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeBinding {
    /// Stable binding record ID. A single agent can have many bindings over time.
    pub id: String,
    /// Stable AgentSwarm identity record ID.
    pub agent_id: String,
    /// Stable agent DID this binding is authorized to act for.
    pub agent_did: String,
    /// Harness-specific runtime identity.
    pub kind: RuntimeBindingKind,
    /// Workspace/cwd for this runtime, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Workload identity or attestation material for the running process.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workload: Option<WorkloadIdentity>,
    /// Capability delegation reference authorizing the runtime to act as the agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegation: Option<DelegationRef>,
    /// Runtime-specific metadata and original harness payloads.
    #[serde(default)]
    pub metadata: serde_json::Value,
}

impl RuntimeBinding {
    pub fn new(identity: &AgentIdentity, kind: RuntimeBindingKind) -> Self {
        Self {
            id: format!("binding_{}", Uuid::now_v7()),
            agent_id: identity.id.clone(),
            agent_did: identity.did.clone(),
            kind,
            workspace: None,
            workload: None,
            delegation: None,
            metadata: serde_json::Value::Null,
        }
    }

    pub fn with_workspace(mut self, workspace: impl Into<String>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }

    pub fn with_metadata(mut self, metadata: serde_json::Value) -> Self {
        self.metadata = metadata;
        self
    }

    pub fn harness(&self) -> &str {
        self.kind.harness()
    }

    pub fn external_id(&self) -> &str {
        self.kind.external_id()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "harness", rename_all = "snake_case")]
pub enum RuntimeBindingKind {
    #[serde(rename = "opencode")]
    OpenCode {
        #[serde(rename = "sessionID")]
        session_id: String,
    },
    #[serde(rename = "codex_app_server")]
    CodexAppServer {
        #[serde(rename = "threadID")]
        thread_id: String,
    },
    #[serde(rename = "pi")]
    Pi {
        #[serde(rename = "sessionID")]
        session_id: String,
    },
    #[serde(rename = "claude_sdk")]
    ClaudeSdk {
        #[serde(rename = "sessionID")]
        session_id: String,
    },
    Other {
        harness_id: String,
        external_id: String,
    },
}

impl RuntimeBindingKind {
    pub fn harness(&self) -> &str {
        match self {
            Self::OpenCode { .. } => "opencode",
            Self::CodexAppServer { .. } => "codex_app_server",
            Self::Pi { .. } => "pi",
            Self::ClaudeSdk { .. } => "claude_sdk",
            Self::Other { harness_id, .. } => harness_id,
        }
    }

    pub fn external_id(&self) -> &str {
        match self {
            Self::OpenCode { session_id }
            | Self::Pi { session_id }
            | Self::ClaudeSdk { session_id } => session_id,
            Self::CodexAppServer { thread_id } => thread_id,
            Self::Other { external_id, .. } => external_id,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadIdentity {
    /// SPIFFE ID, for example `spiffe://example.org/agent/researcher/runtime/opencode`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spiffe_id: Option<String>,
    /// Reference to an SVID or local workload credential, not the credential itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub svid_ref: Option<String>,
    /// Attestation statement or reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attestation: Option<serde_json::Value>,
    /// RFC3339 expiration timestamp, if the workload credential is short-lived.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegationRef {
    /// Delegation mechanism, such as `ucan` or `spiffe-jwt-svid`.
    pub kind: String,
    /// Reference or compact token depending on the configured trust backend.
    pub token_ref: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer_did: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRegistry {
    pub agents: BTreeMap<String, AgentIdentity>,
    pub bindings: BTreeMap<String, Vec<RuntimeBinding>>,
}

/// Declarative policy slot for an agent.
///
/// Lives in `agentswarm-runtime` so that adapter code can validate spawn
/// requests without introducing a circular dependency on `agentswarm-registry`.
/// The registry re-exports this type (or imports it) for persistence.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPolicy {
    #[serde(default)]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_filesystem_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_network_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_mcp_images: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tool_calls_per_session: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub require_approval_for: Vec<String>,
    /// Default true preserves existing behavior (worker output applied directly
    /// to the working tree). When review/staging ships, setting this to false
    /// routes completed work to a staging area instead.
    #[serde(default = "default_auto_merge")]
    pub auto_merge: bool,
    #[serde(default)]
    pub custom: serde_json::Value,
}

fn default_auto_merge() -> bool {
    true
}

impl AgentRegistry {
    pub fn insert_agent(&mut self, identity: AgentIdentity) -> Option<AgentIdentity> {
        self.agents.insert(identity.name.clone(), identity)
    }

    pub fn agent(&self, name: &str) -> Option<&AgentIdentity> {
        self.agents.get(name)
    }

    pub fn bind_runtime(&mut self, agent_name: &str, binding: RuntimeBinding) {
        self.bindings
            .entry(agent_name.to_string())
            .or_default()
            .push(binding);
    }

    pub fn current_binding(&self, agent_name: &str, harness: &str) -> Option<&RuntimeBinding> {
        self.bindings
            .get(agent_name)?
            .iter()
            .rev()
            .find(|binding| binding.harness() == harness)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentswarm_did::key_manager::{Ed25519KeyManager, KeyManager};
    use agentswarm_did::method::{DidMethod, DidP2p};

    #[test]
    fn derives_peer_id_from_did_p2p() {
        let keys = Ed25519KeyManager::generate_new().unwrap();
        let did = DidP2p::new().create(keys.keypair().unwrap()).unwrap();
        let identity = AgentIdentity::from_did_p2p("researcher", did.clone()).unwrap();

        assert_eq!(identity.name, "researcher");
        assert_eq!(identity.did, did);
        assert_eq!(identity.peer_id, keys.peer_id().unwrap().to_string());
    }

    #[test]
    fn runtime_binding_exposes_harness_and_external_id() {
        let identity = AgentIdentity::new("researcher", "did:p2p:peer", "peer");
        let binding = RuntimeBinding::new(
            &identity,
            RuntimeBindingKind::OpenCode {
                session_id: "ses_123".to_string(),
            },
        );

        assert_eq!(binding.harness(), "opencode");
        assert_eq!(binding.external_id(), "ses_123");
        assert_eq!(binding.agent_did, identity.did);
    }

    #[test]
    fn registry_returns_latest_binding_for_harness() {
        let identity = AgentIdentity::new("researcher", "did:p2p:peer", "peer");
        let mut registry = AgentRegistry::default();
        registry.insert_agent(identity.clone());
        registry.bind_runtime(
            "researcher",
            RuntimeBinding::new(
                &identity,
                RuntimeBindingKind::OpenCode {
                    session_id: "old".to_string(),
                },
            ),
        );
        registry.bind_runtime(
            "researcher",
            RuntimeBinding::new(
                &identity,
                RuntimeBindingKind::OpenCode {
                    session_id: "new".to_string(),
                },
            ),
        );

        let binding = registry.current_binding("researcher", "opencode").unwrap();
        assert_eq!(binding.external_id(), "new");
    }
}
