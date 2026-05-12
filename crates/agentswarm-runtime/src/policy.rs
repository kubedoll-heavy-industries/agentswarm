//! Spawn-time policy validation.
//!
//! This module provides `validate_spawn`, which checks a `SpawnSpec` and its
//! resolved `AgentPolicy` before the adapter creates any harness resources.
//! It is a placeholder for the full UCAN capability system: later work will
//! replace or augment these checks with UCAN attenuation and delegation
//! verification, but the call site and error shape remain the same.

use crate::error::RuntimeError;
use crate::harness::SpawnSpec;
use crate::identity::AgentPolicy;

/// Result of policy validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyResult {
    /// All checks passed.
    Allow,
    /// One or more checks failed. The string is a human-readable reason.
    Deny(String),
}

/// Validate a spawn request against an agent's policy.
///
/// Checks performed (in order):
/// 1. `allowed_capabilities` — if non-empty, the harness must be listed.
/// 2. `denied_capabilities` — if the harness is listed, spawn is denied.
/// 3. `workspace` — if `allowed_filesystem_paths` is non-empty, the spawn
///    workspace must be within one of the allowed paths.
///
/// **Note:** This is validation-only. The caller (adapter) is responsible for
/// returning the error to the user and aborting the spawn.
pub fn validate_spawn(spec: &SpawnSpec, policy: &AgentPolicy) -> PolicyResult {
    let harness = spec.agent.as_deref().unwrap_or("default");

    // 1. Deny list takes precedence.
    if policy.denied_capabilities.iter().any(|c| c == harness) {
        return PolicyResult::Deny(format!("capability '{harness}' is in the denied list"));
    }

    // 2. Allow list, if specified, is restrictive.
    if !policy.allowed_capabilities.is_empty()
        && !policy.allowed_capabilities.iter().any(|c| c == harness)
    {
        return PolicyResult::Deny(format!(
            "capability '{harness}' is not in the allowed list: {:?}",
            policy.allowed_capabilities
        ));
    }

    // 3. Workspace path check.
    if let Some(workspace) = spec
        .permission
        .as_ref()
        .and_then(|p| p.get("workspace"))
        .and_then(|v| v.as_str())
    {
        let path_allowed = policy.allowed_filesystem_paths.is_empty()
            || policy
                .allowed_filesystem_paths
                .iter()
                .any(|prefix| workspace.starts_with(prefix));
        if !path_allowed {
            return PolicyResult::Deny(format!(
                "workspace '{workspace}' is outside allowed paths: {:?}",
                policy.allowed_filesystem_paths
            ));
        }
    }

    PolicyResult::Allow
}

/// Convenience: turn a `PolicyResult::Deny` into a `RuntimeError`.
pub fn policy_result_or_err(result: PolicyResult) -> Result<(), RuntimeError> {
    match result {
        PolicyResult::Allow => Ok(()),
        PolicyResult::Deny(reason) => Err(RuntimeError::AgentError(format!(
            "POLICY_VALIDATION_FAILED: {reason}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::TeamId;

    fn dummy_spec() -> SpawnSpec {
        SpawnSpec {
            team_id: TeamId("t1".into()),
            name: "worker".into(),
            agent: Some("opencode".into()),
            model: None,
            prompt: None,
            permission: None,
        }
    }

    #[test]
    fn empty_policy_allows_everything() {
        let policy = AgentPolicy::default();
        assert_eq!(validate_spawn(&dummy_spec(), &policy), PolicyResult::Allow);
    }

    #[test]
    fn denied_capability_blocks() {
        let mut policy = AgentPolicy::default();
        policy.denied_capabilities.push("opencode".into());
        assert!(
            matches!(
                validate_spawn(&dummy_spec(), &policy),
                PolicyResult::Deny(_)
            ),
            "denied capability should block spawn"
        );
    }

    #[test]
    fn missing_allowed_capability_blocks() {
        let mut policy = AgentPolicy::default();
        policy.allowed_capabilities.push("codex_app_server".into());
        assert!(
            matches!(
                validate_spawn(&dummy_spec(), &policy),
                PolicyResult::Deny(_)
            ),
            "missing allowed capability should block spawn"
        );
    }

    #[test]
    fn present_allowed_capability_allows() {
        let mut policy = AgentPolicy::default();
        policy.allowed_capabilities.push("opencode".into());
        assert_eq!(validate_spawn(&dummy_spec(), &policy), PolicyResult::Allow);
    }

    #[test]
    fn workspace_outside_allowed_paths_blocks() {
        let mut policy = AgentPolicy::default();
        policy.allowed_filesystem_paths.push("/safe".into());
        let mut spec = dummy_spec();
        spec.permission = Some(serde_json::json!({"workspace": "/unsafe/project"}));
        assert!(
            matches!(validate_spawn(&spec, &policy), PolicyResult::Deny(_)),
            "workspace outside allowed paths should block"
        );
    }

    #[test]
    fn workspace_inside_allowed_paths_allows() {
        let mut policy = AgentPolicy::default();
        policy.allowed_filesystem_paths.push("/safe".into());
        let mut spec = dummy_spec();
        spec.permission = Some(serde_json::json!({"workspace": "/safe/project"}));
        assert_eq!(validate_spawn(&spec, &policy), PolicyResult::Allow);
    }

    #[test]
    fn policy_result_or_err_converts_deny() {
        let err = policy_result_or_err(PolicyResult::Deny("nope".into()));
        assert!(err.is_err());
        let msg = format!("{}", err.unwrap_err());
        assert!(msg.contains("POLICY_VALIDATION_FAILED"));
        assert!(msg.contains("nope"));
    }
}
