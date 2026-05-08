//! Persisted agent record schema. The registry stores `AgentRecord` per alias,
//! with each record's `bindings` vector holding one or more harness-specific
//! `RuntimeBindingV1` entries.

use agentswarm_runtime::identity::{AgentIdentity, DelegationRef, WorkloadIdentity};
use serde::{Deserialize, Serialize};

/// Schema version for the persisted registry. Bump when `AgentRecord` shape
/// changes in a backward-incompatible way.
pub const REGISTRY_SCHEMA_VERSION: u32 = 1;

/// Top-level persisted record per agent alias.
///
/// **Encoding:** record bodies are persisted as `serde_json` byte vectors
/// inside the backing key-value store. JSON over `bincode` for two reasons:
/// (1) the backend (sled today, lattica when its deps are unstuck) takes
/// `Vec<u8>` for values so encoding choice is ours, and (2) JSON survives
/// schema evolution gracefully — unknown fields are ignored on read and new
/// optional fields don't break existing records.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRecord {
    pub identity: AgentIdentity,
    #[serde(default)]
    pub bindings: Vec<RuntimeBindingV1>,
    #[serde(default)]
    pub policy: AgentPolicy,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub updated_at: Option<String>,
    /// Forward-compatibility flag: `Local` records stay node-local; `Published`
    /// records are eligible for DHT advertisement when peers are configured.
    /// Always `Local` in the v0.2 release; the field exists so the schema
    /// doesn't migrate when multi-node ships.
    #[serde(default)]
    pub scope: RecordScope,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecordScope {
    #[default]
    Local,
    Published,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeBindingV1 {
    pub id: String,
    pub agent_id: String,
    pub agent_did: String,
    /// Harness identifier as a flat string. Validation belongs at the adapter
    /// boundary, not at the registry layer — a future custom harness can
    /// register without recompiling this crate.
    pub harness: String,
    /// Harness-specific session/thread/run identifier (e.g. OpenCode session
    /// ID, Codex thread ID).
    pub external_id: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub model: Option<ModelRef>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub workspace: Option<String>,
    /// Per-harness options blob. Schema is owned by each adapter; the registry
    /// is harness-agnostic. Adapters validate against their own typed
    /// `XxxOptions` struct at use-site.
    #[serde(default)]
    pub options: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_active: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub workload: Option<WorkloadIdentity>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub delegation: Option<DelegationRef>,
    #[serde(default)]
    pub metadata: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelRef {
    pub provider_id: String,
    pub model_id: String,
}

/// Declarative policy slot. Mirrors agentcontainers' `OrgPolicy` shape.
/// Schema-only in v0.2 — no enforcement code reads these fields yet.
/// The forward-compat layer is intentional: adding real enforcement later
/// must not require a schema migration.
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
    /// to the working tree). When `agentswarm.review` ships, setting this to
    /// false routes completed work to a staging area instead.
    #[serde(default = "default_auto_merge")]
    pub auto_merge: bool,
    #[serde(default)]
    pub custom: serde_json::Value,
}

fn default_auto_merge() -> bool {
    true
}

/// What [`AgentRegistry::resolve_target`] returns: the stable identity plus
/// the runtime binding selected for the call.
#[derive(Debug, Clone)]
pub struct ResolvedTarget {
    pub identity: AgentIdentity,
    pub binding: RuntimeBindingV1,
}

impl AgentRecord {
    /// Find the most-recently-active binding for `harness`, if any. Bindings
    /// without `last_active` set sort below those with timestamps.
    pub fn most_recent_binding_for(&self, harness: &str) -> Option<&RuntimeBindingV1> {
        self.bindings
            .iter()
            .filter(|b| b.harness == harness)
            .max_by(|a, b| a.last_active.cmp(&b.last_active))
    }

    /// Find the most-recently-active binding overall.
    pub fn most_recent_binding(&self) -> Option<&RuntimeBindingV1> {
        self.bindings
            .iter()
            .max_by(|a, b| a.last_active.cmp(&b.last_active))
    }
}
