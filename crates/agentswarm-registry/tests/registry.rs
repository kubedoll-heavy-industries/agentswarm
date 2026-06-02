//! Integration tests for `AgentRegistry`. Each test scopes its lattica state
//! to a fresh `tempfile::TempDir` so they run in parallel without contention.

use agentswarm_registry::{
    AgentPolicy, AgentRecord, AgentRegistry, ModelRef, RecordScope, RegistryError, RuntimeBindingV1,
};
use agentswarm_runtime::identity::AgentIdentity;
use serde_json::json;
use tempfile::TempDir;

fn identity(name: &str) -> AgentIdentity {
    AgentIdentity::new(name, format!("did:p2p:peer-{name}"), format!("peer-{name}"))
}

fn binding(name: &str, harness: &str, last_active: Option<&str>) -> RuntimeBindingV1 {
    let id = format!("binding_{name}_{harness}");
    let did = format!("did:p2p:peer-{name}");
    let agent_id = format!("agent_peer-{name}");
    RuntimeBindingV1 {
        id,
        agent_id,
        agent_did: did,
        harness: harness.into(),
        external_id: format!("session_{name}_{harness}"),
        model: Some(ModelRef {
            provider_id: "opencode-go".into(),
            model_id: "deepseek-v4-pro".into(),
        }),
        workspace: Some("/repo".into()),
        options: json!({}),
        last_active: last_active.map(str::to_owned),
        workload: None,
        delegation: None,
        metadata: serde_json::Value::Null,
    }
}

async fn open_registry() -> (AgentRegistry, TempDir) {
    let tmp = TempDir::new().expect("tempdir");
    let registry = AgentRegistry::open(tmp.path())
        .await
        .expect("open registry");
    (registry, tmp)
}

#[tokio::test]
async fn register_get_list_unregister_round_trip() {
    let (registry, _tmp) = open_registry().await;

    let id = identity("coder");
    let did = id.did.clone();
    let bind = binding("coder", "opencode", Some("2026-05-07T12:00:00Z"));

    registry
        .register_agent("coder", id.clone(), AgentPolicy::default(), bind.clone())
        .await
        .expect("register");

    let fetched = registry
        .get_agent("coder")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(fetched.identity.name, "coder");
    assert_eq!(fetched.bindings.len(), 1);
    assert_eq!(fetched.bindings[0].id, bind.id);
    assert_eq!(fetched.scope, RecordScope::Local);
    assert!(fetched.created_at.is_some());

    let by_did = registry
        .get_agent_by_did(&did)
        .await
        .expect("get_by_did")
        .expect("present");
    assert_eq!(by_did.identity.name, "coder");

    let listed: Vec<AgentRecord> = registry.list_agents().await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].identity.name, "coder");

    assert!(
        registry
            .unregister_agent("coder")
            .await
            .expect("unregister")
    );
    assert!(registry.get_agent("coder").await.expect("get").is_none());
    assert!(
        registry
            .get_agent_by_did(&did)
            .await
            .expect("get_by_did")
            .is_none()
    );
    assert!(registry.list_agents().await.expect("list").is_empty());
    // Second unregister returns false.
    assert!(
        !registry
            .unregister_agent("coder")
            .await
            .expect("unregister-again")
    );
}

#[tokio::test]
async fn register_already_exists_errors() {
    let (registry, _tmp) = open_registry().await;
    let id = identity("coder");
    let bind = binding("coder", "opencode", None);

    registry
        .register_agent("coder", id.clone(), AgentPolicy::default(), bind.clone())
        .await
        .expect("register");

    let result = registry
        .register_agent("coder", id, AgentPolicy::default(), bind)
        .await;
    assert!(matches!(result, Err(RegistryError::AlreadyExists { .. })));
}

#[tokio::test]
async fn register_duplicate_did_errors() {
    let (registry, _tmp) = open_registry().await;
    let id = identity("coder");
    let mut duplicate = id.clone();
    duplicate.name = "reviewer".into();
    let bind = binding("coder", "opencode", None);
    let duplicate_bind = RuntimeBindingV1 {
        id: "binding_reviewer_opencode".into(),
        agent_id: duplicate.id.clone(),
        agent_did: duplicate.did.clone(),
        external_id: "session_reviewer_opencode".into(),
        ..binding("reviewer", "opencode", None)
    };

    registry
        .register_agent("coder", id, AgentPolicy::default(), bind)
        .await
        .expect("register");

    let result = registry
        .register_agent(
            "reviewer",
            duplicate,
            AgentPolicy::default(),
            duplicate_bind,
        )
        .await;
    assert!(matches!(
        result,
        Err(RegistryError::DidAlreadyExists { .. })
    ));
}

#[tokio::test]
async fn register_with_display_name_persists() {
    let (registry, _tmp) = open_registry().await;
    let id = identity("coder");
    let bind = binding("coder", "opencode", None);

    registry
        .register_agent_with_display_name(
            "coder",
            id,
            AgentPolicy::default(),
            bind,
            Some("Code Reviewer".into()),
        )
        .await
        .expect("register");

    let fetched = registry
        .get_agent("coder")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(fetched.display_name.as_deref(), Some("Code Reviewer"));
}

#[tokio::test]
async fn multi_binding_per_alias() {
    let (registry, _tmp) = open_registry().await;
    let id = identity("coder");
    let opencode_bind = binding("coder", "opencode", Some("2026-05-01T00:00:00Z"));
    let codex_bind = binding("coder", "codex", Some("2026-05-07T12:00:00Z"));

    registry
        .register_agent("coder", id, AgentPolicy::default(), opencode_bind.clone())
        .await
        .expect("register");
    registry
        .add_binding("coder", codex_bind.clone())
        .await
        .expect("add_binding");

    let fetched = registry
        .get_agent("coder")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(fetched.bindings.len(), 2);
    let harnesses: Vec<&str> = fetched
        .bindings
        .iter()
        .map(|b| b.harness.as_str())
        .collect();
    assert!(harnesses.contains(&"opencode"));
    assert!(harnesses.contains(&"codex"));
}

#[tokio::test]
async fn rebind_via_remove_add() {
    let (registry, _tmp) = open_registry().await;
    let id = identity("coder");
    let old = binding("coder", "opencode", Some("2026-05-01T00:00:00Z"));
    let new = RuntimeBindingV1 {
        id: "binding_coder_opencode_v2".into(),
        external_id: "session_v2".into(),
        last_active: Some("2026-05-07T12:00:00Z".into()),
        ..old.clone()
    };

    registry
        .register_agent("coder", id, AgentPolicy::default(), old.clone())
        .await
        .expect("register");

    assert!(
        registry
            .remove_binding("coder", &old.id)
            .await
            .expect("remove")
    );
    registry
        .add_binding("coder", new.clone())
        .await
        .expect("add_binding");

    let fetched = registry
        .get_agent("coder")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(fetched.bindings.len(), 1);
    assert_eq!(fetched.bindings[0].id, new.id);
    assert_eq!(fetched.bindings[0].external_id, "session_v2");
}

#[tokio::test]
async fn remove_unknown_binding_returns_false() {
    let (registry, _tmp) = open_registry().await;
    let id = identity("coder");
    let bind = binding("coder", "opencode", None);

    registry
        .register_agent("coder", id, AgentPolicy::default(), bind)
        .await
        .expect("register");

    assert!(
        !registry
            .remove_binding("coder", "binding_does_not_exist")
            .await
            .expect("remove")
    );
}

#[tokio::test]
async fn set_policy_persists() {
    let (registry, _tmp) = open_registry().await;
    let id = identity("coder");
    let bind = binding("coder", "opencode", None);

    registry
        .register_agent("coder", id, AgentPolicy::default(), bind)
        .await
        .expect("register");

    let policy = AgentPolicy {
        version: 1,
        allowed_filesystem_paths: vec!["/repo".into(), "/tmp/work".into()],
        require_approval_for: vec!["exec".into()],
        auto_merge: false,
        ..AgentPolicy::default()
    };
    registry
        .set_policy("coder", policy.clone())
        .await
        .expect("set_policy");

    let fetched = registry
        .get_agent("coder")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(
        fetched.policy.allowed_filesystem_paths,
        vec!["/repo".to_string(), "/tmp/work".to_string()]
    );
    assert_eq!(
        fetched.policy.require_approval_for,
        vec!["exec".to_string()]
    );
    assert!(!fetched.policy.auto_merge);
}

#[tokio::test]
async fn set_option_updates_binding() {
    let (registry, _tmp) = open_registry().await;
    let id = identity("coder");
    let bind = binding("coder", "opencode", Some("2026-05-07T12:00:00Z"));

    registry
        .register_agent("coder", id, AgentPolicy::default(), bind)
        .await
        .expect("register");

    registry
        .set_option("coder", "opencode", "thinkingEffort", json!("high"))
        .await
        .expect("set_option");

    let fetched = registry
        .get_agent("coder")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(fetched.bindings.len(), 1);
    assert_eq!(
        fetched.bindings[0].options.get("thinkingEffort").unwrap(),
        &json!("high")
    );
}

#[tokio::test]
async fn set_option_no_binding_for_harness_errors() {
    let (registry, _tmp) = open_registry().await;
    let id = identity("coder");
    let bind = binding("coder", "opencode", None);

    registry
        .register_agent("coder", id, AgentPolicy::default(), bind)
        .await
        .expect("register");

    let err = registry
        .set_option("coder", "codex", "thinkingEffort", json!("high"))
        .await
        .expect_err("should error");
    assert!(matches!(err, RegistryError::NoBindingForHarness { .. }));
}

#[tokio::test]
async fn resolve_target_prefers_requested_harness() {
    let (registry, _tmp) = open_registry().await;
    let id = identity("coder");
    let opencode_bind = binding("coder", "opencode", Some("2026-05-07T12:00:00Z"));
    let codex_bind = binding("coder", "codex", Some("2026-05-01T00:00:00Z"));

    registry
        .register_agent("coder", id, AgentPolicy::default(), opencode_bind.clone())
        .await
        .expect("register");
    registry
        .add_binding("coder", codex_bind.clone())
        .await
        .expect("add_binding");

    let resolved = registry
        .resolve_target("coder", Some("codex"))
        .await
        .expect("resolve");
    assert_eq!(resolved.binding.harness, "codex");
    assert_eq!(resolved.binding.id, codex_bind.id);

    // Without preference, should pick the most-recently-active binding.
    let resolved = registry
        .resolve_target("coder", None)
        .await
        .expect("resolve");
    assert_eq!(resolved.binding.harness, "opencode");
}

#[tokio::test]
async fn resolve_target_unknown_harness_errors() {
    let (registry, _tmp) = open_registry().await;
    let id = identity("coder");
    let bind = binding("coder", "opencode", None);

    registry
        .register_agent("coder", id, AgentPolicy::default(), bind)
        .await
        .expect("register");

    let err = registry
        .resolve_target("coder", Some("pi"))
        .await
        .expect_err("should error");
    assert!(matches!(err, RegistryError::NoBindingForHarness { .. }));
}

#[tokio::test]
async fn resolve_target_unknown_alias_errors() {
    let (registry, _tmp) = open_registry().await;
    let err = registry
        .resolve_target("ghost", None)
        .await
        .expect_err("should error");
    assert!(matches!(err, RegistryError::NotFound { .. }));
}

#[tokio::test]
async fn list_excludes_unregistered() {
    let (registry, _tmp) = open_registry().await;
    let alpha_id = identity("alpha");
    let bravo_id = identity("bravo");

    registry
        .register_agent(
            "alpha",
            alpha_id,
            AgentPolicy::default(),
            binding("alpha", "opencode", None),
        )
        .await
        .expect("register alpha");
    registry
        .register_agent(
            "bravo",
            bravo_id,
            AgentPolicy::default(),
            binding("bravo", "opencode", None),
        )
        .await
        .expect("register bravo");

    let listed = registry.list_agents().await.expect("list");
    assert_eq!(listed.len(), 2);

    registry
        .unregister_agent("alpha")
        .await
        .expect("unregister");

    let listed = registry.list_agents().await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].identity.name, "bravo");
}
