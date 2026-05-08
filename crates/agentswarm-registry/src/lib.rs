//! Persistent agent record + runtime binding registry.
//!
//! The registry is the single source of truth for *agents own identity,
//! harnesses own runtime bindings* (per ROADMAP H1). Replaces the previous
//! per-harness JSON state files (`.agentswarm/opencode.json`,
//! `.agentswarm/codex-app-server.json`) with one `kubedoll-heavy-industries/lattica`-backed
//! record store that works in local-only mode by default and graduates to
//! DHT publication automatically when peers are configured.
//!
//! ```no_run
//! # use agentswarm_registry::{AgentRegistry, AgentPolicy, RuntimeBindingV1, ModelRef};
//! # use agentswarm_runtime::identity::AgentIdentity;
//! # async fn example() -> agentswarm_registry::Result<()> {
//! let registry = AgentRegistry::open(".agentswarm").await?;
//!
//! let identity = AgentIdentity::new("coder", "did:p2p:peer", "peer");
//! let policy = AgentPolicy::default();
//! let binding = RuntimeBindingV1 {
//!     id: "binding_01".into(),
//!     agent_id: identity.id.clone(),
//!     agent_did: identity.did.clone(),
//!     harness: "opencode".into(),
//!     external_id: "ses_xyz".into(),
//!     model: Some(ModelRef { provider_id: "opencode-go".into(), model_id: "deepseek-v4-pro".into() }),
//!     workspace: Some("/repo".into()),
//!     options: serde_json::json!({}),
//!     last_active: Some("2026-05-07T12:00:00Z".into()),
//!     workload: None,
//!     delegation: None,
//!     metadata: serde_json::Value::Null,
//! };
//!
//! registry.register_agent("coder", identity, policy, binding).await?;
//! let resolved = registry.resolve_target("coder", Some("opencode")).await?;
//! assert_eq!(resolved.binding.harness, "opencode");
//! # Ok(())
//! # }
//! ```

pub mod error;
pub mod record;
pub mod store;

pub use error::{RegistryError, Result};
pub use record::{
    AgentPolicy, AgentRecord, ModelRef, REGISTRY_SCHEMA_VERSION, RecordScope, ResolvedTarget,
    RuntimeBindingV1,
};
pub use store::AgentRegistry;
