//! Machine-readable harness conformance and capability reporting.
//!
//! This module is intentionally static for now. It gives release notes, docs,
//! and operator tooling one conservative source of truth for which adapters are
//! covered by the current contract and which parts still require live smoke
//! gates or are unsupported.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilitySupport {
    Stable,
    Partial,
    LiveOnly,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityStatus {
    pub capability: &'static str,
    pub support: CapabilitySupport,
    pub evidence: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessCapabilityReport {
    pub harness: &'static str,
    pub display_name: &'static str,
    pub capabilities: Vec<CapabilityStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConformanceEvidence {
    pub id: &'static str,
    pub harness: &'static str,
    pub capability: &'static str,
    pub command: &'static str,
    pub evidence: &'static str,
    pub required_for_release: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseReadinessReport {
    pub conformance: Vec<HarnessCapabilityReport>,
    pub runner_evidence: Vec<ConformanceEvidence>,
    pub smoke_commands: Vec<&'static str>,
    pub known_limitations: Vec<&'static str>,
}

impl HarnessCapabilityReport {
    pub fn support_for(&self, capability: &str) -> Option<CapabilitySupport> {
        self.capabilities
            .iter()
            .find(|status| status.capability == capability)
            .map(|status| status.support)
    }
}

pub const CAPABILITY_LIFECYCLE: &str = "lifecycle";
pub const CAPABILITY_WAIT: &str = "wait";
pub const CAPABILITY_EVENTS: &str = "events";
pub const CAPABILITY_ARTIFACTS: &str = "artifacts";
pub const CAPABILITY_INTERRUPT: &str = "interrupt";
pub const CAPABILITY_LIVE_SMOKE: &str = "live_smoke";
pub const CAPABILITY_CROSS_NODE_DISCOVERY: &str = "cross_node_discovery";
pub const CAPABILITY_CROSS_NODE_TASK_LIFECYCLE: &str = "cross_node_task_lifecycle";
pub const CAPABILITY_CROSS_NODE_STREAMING: &str = "cross_node_streaming";
pub const CAPABILITY_CROSS_NODE_FAILURES: &str = "cross_node_failures";
pub const CAPABILITY_CROSS_NODE_PERSISTENCE: &str = "cross_node_persistence";

pub const OPENCODE_LIVE_SMOKE_COMMAND: &str = r#"sh -c 'tmpdir=$(mktemp -d); state="$tmpdir/opencode.json"; opencode serve --hostname 127.0.0.1 --port 4496 --pure >/tmp/agentswarm-opencode-smoke.log 2>&1 & server=$!; trap "kill $server 2>/dev/null || true; rm -rf $tmpdir" EXIT; sleep 2; agentswarm opencode --base-url http://127.0.0.1:4496 health && agentswarm opencode --base-url http://127.0.0.1:4496 start --state "$state" --workspace "$tmpdir" smoke-team && agentswarm opencode --base-url http://127.0.0.1:4496 spawn --state "$state" smoke-worker && agentswarm opencode --base-url http://127.0.0.1:4496 wait --state "$state" smoke-worker --timeout-ms 5000 && agentswarm opencode --base-url http://127.0.0.1:4496 status --state "$state" smoke-worker'"#;
pub const CODEX_APP_SERVER_LIVE_SMOKE_COMMAND: &str = "agentswarm codex-app-server run smoke-team --worker smoke-worker --prompt \"Reply with ok\" --wait-ms 300000 --artifacts --event-log .agentswarm/codex-smoke-events.jsonl";
pub const PI_LIVE_SMOKE_COMMAND: &str = "agentswarm pi run smoke-team --worker smoke-worker --prompt \"Reply with ok\" --wait-ms 300000 --artifacts --event-log .agentswarm/pi-smoke-events.jsonl";
pub const CLAUDE_SDK_LIVE_SMOKE_COMMAND: &str = "agentswarm claude-sdk run smoke-team --worker smoke-worker --prompt \"Reply with ok\" --wait-ms 300000 --artifacts --event-log .agentswarm/claude-sdk-smoke-events.jsonl";

pub fn harness_capability_matrix() -> Vec<HarnessCapabilityReport> {
    vec![
        report(
            "fake",
            "Fake harness",
            [
                stable(CAPABILITY_LIFECYCLE, "harness_conformance full lifecycle"),
                stable(CAPABILITY_WAIT, "harness_conformance wait semantics"),
                stable(CAPABILITY_EVENTS, "harness_conformance event accessors"),
                stable(
                    CAPABILITY_ARTIFACTS,
                    "harness_conformance artifact projection",
                ),
                stable(
                    CAPABILITY_INTERRUPT,
                    "harness_conformance send with interrupt",
                ),
                stable(
                    CAPABILITY_LIVE_SMOKE,
                    "in-memory deterministic test harness",
                ),
            ],
        ),
        report(
            "opencode",
            "OpenCode",
            [
                stable(CAPABILITY_LIFECYCLE, "OpenCode orchestrator unit tests"),
                stable(CAPABILITY_WAIT, "OpenCode status/wait tests"),
                stable(CAPABILITY_EVENTS, "OpenCode SSE golden fixture tests"),
                stable(CAPABILITY_ARTIFACTS, "OpenCode transcript/trace/diff APIs"),
                stable(CAPABILITY_INTERRUPT, "OpenCode abort path"),
                live_only(CAPABILITY_LIVE_SMOKE, "requires opencode serve"),
            ],
        ),
        report(
            "codex_app_server",
            "Codex app-server",
            [
                stable(CAPABILITY_LIFECYCLE, "Codex fake app-server adapter test"),
                stable(CAPABILITY_WAIT, "Codex wait/catchup tests"),
                stable(
                    CAPABILITY_EVENTS,
                    "Codex lifecycle, artifact, and permission events",
                ),
                partial(
                    CAPABILITY_ARTIFACTS,
                    "raw app-server artifact events plus file changes",
                ),
                stable(CAPABILITY_INTERRUPT, "turn interrupt path"),
                live_only(CAPABILITY_LIVE_SMOKE, "requires codex app-server socket"),
            ],
        ),
        report(
            "pi",
            "Pi RPC",
            [
                partial(CAPABILITY_LIFECYCLE, "adapter implements HarnessAdapter"),
                partial(CAPABILITY_WAIT, "adapter emits lifecycle events"),
                partial(
                    CAPABILITY_EVENTS,
                    "adapter emits normalized lifecycle events",
                ),
                partial(
                    CAPABILITY_ARTIFACTS,
                    "Pi messages/events/export_html artifacts are adapter-specific",
                ),
                partial(CAPABILITY_INTERRUPT, "termination path implemented"),
                live_only(CAPABILITY_LIVE_SMOKE, "requires pi --mode rpc"),
            ],
        ),
        report(
            "claude_sdk",
            "Claude SDK",
            [
                partial(CAPABILITY_LIFECYCLE, "adapter implements HarnessAdapter"),
                partial(CAPABILITY_WAIT, "adapter emits lifecycle events"),
                partial(
                    CAPABILITY_EVENTS,
                    "adapter emits normalized lifecycle events",
                ),
                partial(
                    CAPABILITY_ARTIFACTS,
                    "Claude SDK artifacts/raw_events are adapter-specific",
                ),
                partial(CAPABILITY_INTERRUPT, "termination path implemented"),
                live_only(CAPABILITY_LIVE_SMOKE, "requires Claude SDK sidecar"),
            ],
        ),
    ]
}

pub fn release_readiness_report() -> ReleaseReadinessReport {
    ReleaseReadinessReport {
        conformance: harness_capability_matrix(),
        runner_evidence: conformance_runner_evidence(),
        smoke_commands: vec![
            "agentswarm conformance",
            "agentswarm run --check --config agent.toml",
            "agentswarm run --smoke --config agent.toml",
            "agentswarm run --smoke --two-node --config agent.toml",
            "agentswarm mcp serve",
            "cargo test -p agentswarm --test mcp_stdio_smoke",
            "cargo test -p agentswarm mcp_request_handler_recovers_events_and_artifacts_after_restart",
            OPENCODE_LIVE_SMOKE_COMMAND,
            CODEX_APP_SERVER_LIVE_SMOKE_COMMAND,
            PI_LIVE_SMOKE_COMMAND,
            CLAUDE_SDK_LIVE_SMOKE_COMMAND,
            "cargo test -p agentswarm-runtime --test harness_conformance",
            "cargo test -p agentswarm-runtime capability_matrix",
            "cargo test -p agentswarm mcp_request_handler_serves_unified_list_tool_without_stdio",
            "cargo check -p agentswarm-runtime -p agentswarm",
            "cargo clippy -p agentswarm-runtime -p agentswarm --all-targets -- -D warnings",
            "(cd docs && pnpm run build:check)",
            "bash .github/scripts/check-supply-chain-policy.sh",
            "bash .github/scripts/check-rust-supply-chain-policy.sh",
            "cargo build -p agentswarm --release",
            "cd docs && pnpm --config.minimum-release-age=10080 --config.block-exotic-subdeps=true run build:check",
        ],
        known_limitations: vec![
            "MCP discovery is local persisted state, not network peer discovery.",
            "Message-back is polling-based today.",
            "Raw payloads require explicit includeRaw.",
            "Runnable-node readiness is not cross-node task delegation.",
            "Live harness support requires installed external runtimes.",
            "Docs dependency changes must use pnpm with supply-chain guardrails enabled.",
        ],
    }
}

pub fn conformance_runner_evidence() -> Vec<ConformanceEvidence> {
    vec![
        runner_evidence(
            "fake.lifecycle",
            "fake",
            CAPABILITY_LIFECYCLE,
            "cargo test -p agentswarm-runtime --test harness_conformance conformance_full_lifecycle",
            "reusable HarnessAdapter lifecycle scenario over FakeHarnessAdapter",
            true,
        ),
        runner_evidence(
            "fake.wait",
            "fake",
            CAPABILITY_WAIT,
            "cargo test -p agentswarm-runtime --test harness_conformance conformance_wait",
            "reusable wait timeout and multi-target finality scenarios",
            true,
        ),
        runner_evidence(
            "fake.events",
            "fake",
            CAPABILITY_EVENTS,
            "cargo test -p agentswarm-runtime --test harness_conformance conformance_event",
            "normalized event emission and shared event store scenarios",
            true,
        ),
        runner_evidence(
            "fake.artifacts",
            "fake",
            CAPABILITY_ARTIFACTS,
            "cargo test -p agentswarm-runtime --test harness_conformance conformance_artifact",
            "artifact collection and envelope projection scenarios",
            true,
        ),
        runner_evidence(
            "fake.interrupt",
            "fake",
            CAPABILITY_INTERRUPT,
            "cargo test -p agentswarm-runtime --test harness_conformance conformance_send_with_interrupt",
            "send interrupt option is accepted by the reusable harness scenario",
            true,
        ),
        runner_evidence(
            "fake.live_smoke",
            "fake",
            CAPABILITY_LIVE_SMOKE,
            "cargo test -p agentswarm-runtime --test harness_conformance conformance_full_lifecycle",
            "in-memory fake harness lifecycle is deterministic and requires no external runtime",
            true,
        ),
        runner_evidence(
            "opencode.lifecycle",
            "opencode",
            CAPABILITY_LIFECYCLE,
            "cargo test -p agentswarm-runtime opencode::tests::orchestrator_creates_worker_sends_and_collects_artifacts",
            "OpenCode orchestrator create/spawn/send/artifact unit scenario",
            true,
        ),
        runner_evidence(
            "opencode.wait",
            "opencode",
            CAPABILITY_WAIT,
            "cargo test -p agentswarm-runtime opencode::tests::orchestrator_wait_empty_targets_returns_immediately",
            "OpenCode orchestrator wait behavior unit scenario",
            true,
        ),
        runner_evidence(
            "opencode.events",
            "opencode",
            CAPABILITY_EVENTS,
            "cargo test -p agentswarm-runtime opencode::tests::normalizes_opencode_event_stream_fixture_to_golden_sequence",
            "OpenCode SSE fixture normalizes into the shared event sequence",
            true,
        ),
        runner_evidence(
            "opencode.artifacts",
            "opencode",
            CAPABILITY_ARTIFACTS,
            "cargo test -p agentswarm-runtime opencode::tests::orchestrator_creates_worker_sends_and_collects_artifacts",
            "OpenCode orchestrator collects transcript/trace/diff artifacts",
            true,
        ),
        runner_evidence(
            "opencode.interrupt",
            "opencode",
            CAPABILITY_INTERRUPT,
            "cargo test -p agentswarm-runtime opencode::tests::client_round_trips_core_opencode_routes",
            "OpenCode client route coverage includes core control-plane operations",
            true,
        ),
        runner_evidence(
            "opencode.live_smoke",
            "opencode",
            CAPABILITY_LIVE_SMOKE,
            OPENCODE_LIVE_SMOKE_COMMAND,
            "manual live OpenCode smoke over opencode serve",
            false,
        ),
        runner_evidence(
            "codex_app_server.lifecycle",
            "codex_app_server",
            CAPABILITY_LIFECYCLE,
            "cargo test -p agentswarm-runtime codex_app_server::tests::adapter_maps_harness_calls_to_codex_threads_and_turns",
            "Codex app-server adapter maps harness lifecycle calls to thread/turn primitives",
            true,
        ),
        runner_evidence(
            "codex_app_server.wait",
            "codex_app_server",
            CAPABILITY_WAIT,
            "cargo test -p agentswarm-runtime codex_app_server::tests::client_maps_persistent_thread_primitives",
            "Codex app-server client maps persistent thread wait/catchup primitives",
            true,
        ),
        runner_evidence(
            "codex_app_server.events",
            "codex_app_server",
            CAPABILITY_EVENTS,
            "cargo test -p agentswarm-runtime --test harness_conformance codex_app_server_adapter_conformance_lifecycle_events",
            "Codex app-server adapter emits lifecycle events through the conformance harness",
            true,
        ),
        runner_evidence(
            "codex_app_server.artifacts",
            "codex_app_server",
            CAPABILITY_ARTIFACTS,
            "cargo test -p agentswarm-runtime codex_app_server::tests::codex_file_change_fixture_normalizes_paths_without_duplicates",
            "Codex file-change fixture normalizes adapter artifacts/events without duplicate paths",
            true,
        ),
        runner_evidence(
            "codex_app_server.interrupt",
            "codex_app_server",
            CAPABILITY_INTERRUPT,
            "cargo test -p agentswarm-runtime codex_app_server::tests::client_maps_persistent_thread_primitives",
            "Codex app-server persistent thread primitives cover turn control behavior",
            true,
        ),
        runner_evidence(
            "pi.lifecycle",
            "pi",
            CAPABILITY_LIFECYCLE,
            "cargo test -p agentswarm-runtime pi::tests",
            "Pi RPC protocol-shape tests cover adapter lifecycle primitives at partial support level",
            true,
        ),
        runner_evidence(
            "pi.wait",
            "pi",
            CAPABILITY_WAIT,
            "cargo test -p agentswarm-runtime pi::tests::pi_state_maps_busy_when_streaming_or_compacting",
            "Pi state mapping covers busy/wait status classification",
            true,
        ),
        runner_evidence(
            "pi.events",
            "pi",
            CAPABILITY_EVENTS,
            "cargo test -p agentswarm-runtime pi::tests::event_preserves_raw_unknown_json",
            "Pi event handling preserves raw unknown JSON for normalized fallback",
            true,
        ),
        runner_evidence(
            "pi.artifacts",
            "pi",
            CAPABILITY_ARTIFACTS,
            "cargo test -p agentswarm-runtime pi::tests::get_state_response_data_decodes_pi_state_shape",
            "Pi adapter-specific state payload decoding supports artifact/export surfaces",
            true,
        ),
        runner_evidence(
            "pi.interrupt",
            "pi",
            CAPABILITY_INTERRUPT,
            "cargo test -p agentswarm-runtime pi::tests::streaming_behavior_serializes_pi_camel_case",
            "Pi control payload serialization covers partial termination/control behavior",
            true,
        ),
        runner_evidence(
            "pi.live_smoke",
            "pi",
            CAPABILITY_LIVE_SMOKE,
            PI_LIVE_SMOKE_COMMAND,
            "manual live Pi RPC smoke over pi --mode rpc",
            false,
        ),
        runner_evidence(
            "claude_sdk.lifecycle",
            "claude_sdk",
            CAPABILITY_LIFECYCLE,
            "cargo test -p agentswarm-runtime claude_sdk::tests",
            "Claude SDK sidecar protocol tests cover adapter lifecycle primitives at partial support level",
            true,
        ),
        runner_evidence(
            "claude_sdk.wait",
            "claude_sdk",
            CAPABILITY_WAIT,
            "cargo test -p agentswarm-runtime claude_sdk::tests::parse_status_accepts_common_sidecar_shapes",
            "Claude SDK status parser covers common sidecar wait/status shapes",
            true,
        ),
        runner_evidence(
            "claude_sdk.events",
            "claude_sdk",
            CAPABILITY_EVENTS,
            "cargo test -p agentswarm-runtime claude_sdk::tests::client_correlates_responses_and_preserves_raw_events",
            "Claude SDK client preserves raw events while correlating sidecar responses",
            true,
        ),
        runner_evidence(
            "claude_sdk.artifacts",
            "claude_sdk",
            CAPABILITY_ARTIFACTS,
            "cargo test -p agentswarm-runtime claude_sdk::tests::client_correlates_responses_and_preserves_raw_events",
            "Claude SDK raw event preservation provides partial artifact/export evidence",
            true,
        ),
        runner_evidence(
            "claude_sdk.interrupt",
            "claude_sdk",
            CAPABILITY_INTERRUPT,
            "cargo test -p agentswarm-runtime claude_sdk::tests::adapter_maps_harness_calls_to_sidecar_rpc",
            "Claude SDK adapter maps harness control calls to sidecar RPC",
            true,
        ),
        runner_evidence(
            "claude_sdk.live_smoke",
            "claude_sdk",
            CAPABILITY_LIVE_SMOKE,
            CLAUDE_SDK_LIVE_SMOKE_COMMAND,
            "manual live Claude SDK smoke over the sidecar protocol",
            false,
        ),
        runner_evidence(
            "mcp.stdio",
            "agentswarm_mcp",
            CAPABILITY_LIFECYCLE,
            "cargo test -p agentswarm --test mcp_stdio_smoke",
            "binary MCP initialize/tools/list/list smoke over agentswarm mcp serve",
            true,
        ),
        runner_evidence(
            "mcp.restart_resume",
            "agentswarm_mcp",
            CAPABILITY_EVENTS,
            "cargo test -p agentswarm mcp_request_handler_recovers_events_and_artifacts_after_restart",
            "fresh handler recovers alias, stored unread-event cursor, and artifact envelopes",
            true,
        ),
        runner_evidence(
            "node.check",
            "agentswarm_node",
            "node_readiness",
            "agentswarm run --check --config agent.toml",
            "bounded node readiness report covers registry visibility, publication keys, auth posture, storage config, and explicit non-delegation scope",
            true,
        ),
        runner_evidence(
            "node.local_smoke",
            "agentswarm_node",
            "node_readiness",
            "agentswarm run --smoke --config agent.toml",
            "single-node smoke starts the runnable node, exercises inbound auth posture, verifies publication shape, and shuts down cleanly",
            true,
        ),
        runner_evidence(
            "node.two_node_smoke",
            "agentswarm_node",
            "cross_node_delegation",
            "agentswarm run --smoke --two-node --config agent.toml",
            "two-node smoke proves loopback peer dial, DHT DID/AgentCard retrieval, scoped UCAN remote task lifecycle, incremental task status gossip, representative failure semantics, and restart readback",
            true,
        ),
        runner_evidence(
            "node.two_node_discovery",
            "agentswarm_node",
            CAPABILITY_CROSS_NODE_DISCOVERY,
            "agentswarm run --smoke --two-node --config agent.toml",
            "two-node smoke proves peer connectivity and DHT retrieval of DID document and AgentCard payloads",
            true,
        ),
        runner_evidence(
            "node.two_node_task_lifecycle",
            "agentswarm_node",
            CAPABILITY_CROSS_NODE_TASK_LIFECYCLE,
            "agentswarm run --smoke --two-node --config agent.toml",
            "two-node smoke exercises scoped UCAN SendMessage/GetTask and streaming request-response compatibility",
            true,
        ),
        runner_evidence(
            "node.two_node_streaming_events",
            "agentswarm_node",
            CAPABILITY_CROSS_NODE_STREAMING,
            "agentswarm run --smoke --two-node --config agent.toml",
            "two-node smoke verifies SendStreamingMessage status updates and incremental GossipSub task events",
            true,
        ),
        runner_evidence(
            "node.two_node_failure_semantics",
            "agentswarm_node",
            CAPABILITY_CROSS_NODE_FAILURES,
            "agentswarm run --smoke --two-node --config agent.toml",
            "two-node smoke validates wrong-scope, expired token, missing-task, and completion-state failure codes",
            true,
        ),
        runner_evidence(
            "node.two_node_restart_persistence",
            "agentswarm_node",
            CAPABILITY_CROSS_NODE_PERSISTENCE,
            "agentswarm run --smoke --two-node --config agent.toml",
            "two-node smoke restarts publisher and confirms task replay from durable DB state",
            true,
        ),
        runner_evidence(
            "docs.build_check",
            "agentswarm_node",
            "documentation",
            "(cd docs && pnpm run build:check)",
            "Starlight documentation build and route assertion for operator docs and release checklist",
            true,
        ),
        runner_evidence(
            "supply_chain.policy",
            "agentswarm_node",
            "supply_chain",
            "bash .github/scripts/check-supply-chain-policy.sh",
            "pnpm supply-chain guardrail policy check for minimum release age and exotic subdependency blocking",
            true,
        ),
        runner_evidence(
            "rust_supply_chain.policy",
            "agentswarm_node",
            "supply_chain",
            "bash .github/scripts/check-rust-supply-chain-policy.sh",
            "Rust supply-chain policy check for pinned cargo-audit/cargo-deny configuration and CI wiring",
            true,
        ),
        runner_evidence(
            "binary.release_build",
            "agentswarm_node",
            "release_binary",
            "cargo build -p agentswarm --release",
            "optimized agentswarm binary build used for installed MCP and node smoke verification",
            true,
        ),
        runner_evidence(
            "codex.message_back",
            "codex_app_server",
            CAPABILITY_LIVE_SMOKE,
            CODEX_APP_SERVER_LIVE_SMOKE_COMMAND,
            "manual live Codex app-server message-back smoke path",
            false,
        ),
    ]
}

fn runner_evidence(
    id: &'static str,
    harness: &'static str,
    capability: &'static str,
    command: &'static str,
    evidence: &'static str,
    required_for_release: bool,
) -> ConformanceEvidence {
    ConformanceEvidence {
        id,
        harness,
        capability,
        command,
        evidence,
        required_for_release,
    }
}

fn report(
    harness: &'static str,
    display_name: &'static str,
    capabilities: impl IntoIterator<Item = CapabilityStatus>,
) -> HarnessCapabilityReport {
    HarnessCapabilityReport {
        harness,
        display_name,
        capabilities: capabilities.into_iter().collect(),
    }
}

fn stable(capability: &'static str, evidence: &'static str) -> CapabilityStatus {
    status(capability, CapabilitySupport::Stable, evidence)
}

fn partial(capability: &'static str, evidence: &'static str) -> CapabilityStatus {
    status(capability, CapabilitySupport::Partial, evidence)
}

fn live_only(capability: &'static str, evidence: &'static str) -> CapabilityStatus {
    status(capability, CapabilitySupport::LiveOnly, evidence)
}

fn status(
    capability: &'static str,
    support: CapabilitySupport,
    evidence: &'static str,
) -> CapabilityStatus {
    CapabilityStatus {
        capability,
        support,
        evidence,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_matrix_covers_expected_harnesses_and_capabilities() {
        let matrix = harness_capability_matrix();
        let harnesses = matrix
            .iter()
            .map(|report| report.harness)
            .collect::<Vec<_>>();
        assert_eq!(
            harnesses,
            vec!["fake", "opencode", "codex_app_server", "pi", "claude_sdk"]
        );

        for report in matrix {
            for capability in [
                CAPABILITY_LIFECYCLE,
                CAPABILITY_WAIT,
                CAPABILITY_EVENTS,
                CAPABILITY_ARTIFACTS,
                CAPABILITY_INTERRUPT,
                CAPABILITY_LIVE_SMOKE,
            ] {
                assert!(
                    report.support_for(capability).is_some(),
                    "{} missing {capability}",
                    report.harness
                );
            }
        }
    }

    #[test]
    fn capability_matrix_is_machine_readable_json() {
        let value = serde_json::to_value(harness_capability_matrix()).unwrap();
        assert_eq!(value[0]["harness"], "fake");
        assert_eq!(value[0]["capabilities"][0]["support"], "stable");
        assert!(
            value
                .as_array()
                .unwrap()
                .iter()
                .any(|report| report["harness"] == "codex_app_server")
        );
    }

    #[test]
    fn capability_matrix_does_not_underclaim_adapter_specific_artifacts() {
        let matrix = harness_capability_matrix();
        for harness in ["pi", "claude_sdk"] {
            let report = matrix
                .iter()
                .find(|report| report.harness == harness)
                .unwrap();
            assert_eq!(
                report.support_for(CAPABILITY_ARTIFACTS),
                Some(CapabilitySupport::Partial)
            );
        }
    }

    #[test]
    fn release_readiness_report_includes_conformance_and_smoke_commands() {
        let report = release_readiness_report();
        assert_eq!(report.conformance.len(), 5);
        assert!(report.runner_evidence.iter().any(|evidence| {
            evidence.id == "fake.lifecycle"
                && evidence.harness == "fake"
                && evidence.capability == CAPABILITY_LIFECYCLE
        }));
        assert!(report.runner_evidence.iter().any(|evidence| {
            evidence.id == "mcp.restart_resume"
                && evidence.harness == "agentswarm_mcp"
                && evidence.command
                    == "cargo test -p agentswarm mcp_request_handler_recovers_events_and_artifacts_after_restart"
        }));
        for required_id in [
            "node.check",
            "node.local_smoke",
            "node.two_node_smoke",
            "docs.build_check",
            "supply_chain.policy",
            "rust_supply_chain.policy",
            "binary.release_build",
        ] {
            assert!(
                report.runner_evidence.iter().any(|evidence| {
                    evidence.id == required_id
                        && evidence.harness == "agentswarm_node"
                        && evidence.required_for_release
                }),
                "missing required release evidence {required_id}"
            );
        }
        assert!(report.smoke_commands.contains(&"agentswarm conformance"));
        assert!(
            report
                .smoke_commands
                .contains(&"agentswarm run --check --config agent.toml")
        );
        assert!(
            report
                .smoke_commands
                .contains(&"agentswarm run --smoke --config agent.toml")
        );
        assert!(report.smoke_commands.contains(
            &"agentswarm run --smoke --two-node --config agent.toml"
        ));
        assert!(report.smoke_commands.contains(&"agentswarm mcp serve"));
        assert!(
            report
                .smoke_commands
                .contains(&"cargo test -p agentswarm --test mcp_stdio_smoke")
        );
        assert!(report.smoke_commands.contains(
            &"cargo test -p agentswarm mcp_request_handler_recovers_events_and_artifacts_after_restart"
        ));
        assert!(report.smoke_commands.contains(
            &"agentswarm codex-app-server run smoke-team --worker smoke-worker --prompt \"Reply with ok\" --wait-ms 300000 --artifacts --event-log .agentswarm/codex-smoke-events.jsonl"
        ));
        assert!(
            report
                .smoke_commands
                .contains(&"cd docs && pnpm --config.minimum-release-age=10080 --config.block-exotic-subdeps=true run build:check")
        );
        assert!(
            report
                .known_limitations
                .iter()
                .any(|limitation| limitation.contains("not network peer discovery"))
        );
    }

    #[test]
    fn release_readiness_runner_evidence_covers_supported_capability_claims() {
        let report = release_readiness_report();
        for harness in &report.conformance {
            for capability in &harness.capabilities {
                if matches!(
                    capability.support,
                    CapabilitySupport::Stable | CapabilitySupport::Partial
                ) {
                    assert!(
                        report.runner_evidence.iter().any(|evidence| {
                            evidence.harness == harness.harness
                                && evidence.capability == capability.capability
                        }),
                        "{} {} lacks runner evidence",
                        harness.harness,
                        capability.capability
                    );
                }
            }
        }
    }

    #[test]
    fn release_readiness_includes_q4_2_remote_delegation_evidence() {
        let report = release_readiness_report();
        for id in [
            "node.two_node_discovery",
            "node.two_node_task_lifecycle",
            "node.two_node_streaming_events",
            "node.two_node_failure_semantics",
            "node.two_node_restart_persistence",
            "node.two_node_smoke",
        ] {
            assert!(
                report
                    .runner_evidence
                    .iter()
                    .any(|evidence| evidence.id == id && evidence.required_for_release),
                "missing required Q4.2 evidence {id}"
            );
        }
    }

    #[test]
    fn release_readiness_includes_q4_3_harness_parity_evidence() {
        let report = release_readiness_report();
        for id in [
            "opencode.lifecycle",
            "opencode.wait",
            "opencode.events",
            "opencode.artifacts",
            "opencode.interrupt",
            "codex_app_server.lifecycle",
            "codex_app_server.wait",
            "codex_app_server.events",
            "codex_app_server.artifacts",
            "codex_app_server.interrupt",
            "pi.lifecycle",
            "pi.wait",
            "pi.events",
            "pi.artifacts",
            "pi.interrupt",
            "claude_sdk.lifecycle",
            "claude_sdk.wait",
            "claude_sdk.events",
            "claude_sdk.artifacts",
            "claude_sdk.interrupt",
            "mcp.stdio",
            "mcp.restart_resume",
        ] {
            assert!(
                report
                    .runner_evidence
                    .iter()
                    .any(|evidence| evidence.id == id && evidence.required_for_release),
                "missing required Q4.3 evidence {id}"
            );
        }
    }

    #[test]
    fn release_readiness_live_only_claims_have_explicit_non_required_gates() {
        let report = release_readiness_report();
        for harness in &report.conformance {
            for capability in &harness.capabilities {
                if capability.support == CapabilitySupport::LiveOnly {
                    let evidence = report
                        .runner_evidence
                        .iter()
                        .find(|evidence| {
                            evidence.harness == harness.harness
                                && evidence.capability == capability.capability
                        })
                        .unwrap_or_else(|| {
                            panic!(
                                "{} {} lacks live gate evidence",
                                harness.harness, capability.capability
                            )
                        });
                    assert!(
                        !evidence.required_for_release,
                        "{} {} live gate must not be release-required",
                        harness.harness, capability.capability
                    );
                    assert!(
                        report.smoke_commands.contains(&evidence.command),
                        "{} {} live gate is not listed in smoke commands",
                        harness.harness,
                        capability.capability
                    );
                }
            }
        }
    }
}
