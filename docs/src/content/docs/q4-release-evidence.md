---
title: Q4 Release Evidence
draft: false
---

This page records the Q4 completion evidence that should be attached or cited in
Q4 release notes. It is scoped to remote delegation, adapter parity, and
operator UX completion milestones.

Companion summary: [Q4 release notes](../q4-release-notes/).

## Machine-readable release report

Command:

```bash
agentswarm conformance --release
```

Required Q4 `runnerEvidence` entries:

- `node.two_node_discovery`
- `node.two_node_task_lifecycle`
- `node.two_node_streaming_events`
- `node.two_node_failure_semantics`
- `node.two_node_restart_persistence`
- `node.two_node_smoke`
- `opencode.lifecycle`
- `opencode.wait`
- `opencode.events`
- `opencode.artifacts`
- `opencode.interrupt`
- `codex_app_server.lifecycle`
- `codex_app_server.wait`
- `codex_app_server.events`
- `codex_app_server.artifacts`
- `codex_app_server.interrupt`
- `pi.lifecycle`
- `pi.wait`
- `pi.events`
- `pi.artifacts`
- `pi.interrupt`
- `claude_sdk.lifecycle`
- `claude_sdk.wait`
- `claude_sdk.events`
- `claude_sdk.artifacts`
- `claude_sdk.interrupt`
- `mcp.stdio`
- `mcp.restart_resume`
- `docs.build_check`
- `supply_chain.policy`
- `rust_supply_chain.policy`
- `binary.release_build`

## Q4.2 remote delegation evidence

Run:

```bash
agentswarm conformance --release
agentswarm run --smoke --two-node --config agent.toml
```

Required JSON report keys:

- `mode = "two_node_discovery_auth_smoke"`
- `discovery.connected = true`
- `discovery.didDocumentRetrieved = true`
- `discovery.agentCardRetrieved = true`
- `remoteRpc.unauthenticatedRequestRejected = true`
- `remoteRpc.wrongScopeRejected = true`
- `scope.crossNodeDiscovery = true`
- `scope.crossNodeTaskLifecycle = true`
- `scope.crossNodeStreamingCompatibility = true`
- `scope.crossNodeIncrementalStreamingEvents = true`
- `scope.crossNodeRestartPersistence = true`
- `scope.crossNodeFailureSemantics = true`
- `scope.crossNodeDelegation = true`

Failure-semantic checks to keep visible in the log:

- `failureSemantics.expiredUcanRejected = true`
- `failureSemantics.expiredUcanErrorCode = -32006`
- `failureSemantics.missingTaskRejected = true`
- `failureSemantics.missingTaskErrorCode = -32001`
- `failureSemantics.cancelReadOnlyUcanRejected = true`
- `failureSemantics.cancelReadOnlyUcanErrorCode = -32006`
- `failureSemantics.cancelCompletedTaskRejected = true`
- `failureSemantics.cancelCompletedTaskErrorCode = -32002`

## Q4.3 harness parity evidence

- Confirm OpenCode remains stable and supports lifecycle/wait/events/artifacts/
  interrupt through fixture or conformance path.
- Confirm Codex app-server artifacts remain `partial` unless this file is
  updated with stronger fixture/live evidence.
- Confirm Pi and Claude SDK conformance remains `partial` with fallback-safe
  behavior and explicit unsupported paths where applicable.
- Confirm `agentswarm.conformance` capability rows for those harnesses do not move
  from partial to stable without updating this evidence set.

## Q4.4 operator and agent UX evidence

- Confirm role profile templates exist in [role profiles](../role-profiles/).
- Confirm operator docs are coherent from:
  - [agent operator guide](../agent-operator-guide/)
  - [first swarm runbook](../first-swarm/)
  - [troubleshooting guide](../troubleshooting/)
  - [cloudflare deploy](../cloudflare-deploy/)
  - [key storage guidance](../key-storage/)
- Run a dogfood drill that exercises:
  - `agentswarm.list`
  - `agentswarm.delegate`
  - `agentswarm.wait` / `agentswarm.batchStatus`
  - `agentswarm.trace` or `agentswarm.transcript` on blank replies
  - `agentswarm.artifacts` and `agentswarm.batchArtifacts`
  - recovery behavior after stale or missing worker states

## Closure evidence (2026-05-28)

- `cargo run -p agentswarm -- conformance --release` captured to
  `/tmp/agentswarm-q4-conformance.json` and contains all required runner IDs in
  `runnerEvidence`.
- `cargo run -p agentswarm -- run --smoke --two-node --config agent.toml` (using a generated temporary config with
  `network.allow_private_addrs = true`) captured to
  `/tmp/agentswarm-q4-two-node-smoke.json`; scope flags and failure semantics
  validated as required by Q4.2.
- MCP command coverage completed:
  - `cargo test -p agentswarm --test mcp_stdio_smoke`
  - `cargo test -p agentswarm mcp_request_handler_recovers_events_and_artifacts_after_restart`
  - `cargo test -p agentswarm --test mcp_request_handler_` (includes 23
    `mcp_*` coverage cases)
  - `cargo test -p agentswarm-runtime --test harness_conformance`
  - `cargo test -p agentswarm-runtime capability_matrix`
- Docs and policy checks completed:
  - `cd docs && pnpm --config.minimum-release-age=10080 --config.block-exotic-subdeps=true run build:check`
  - `bash .github/scripts/check-supply-chain-policy.sh`
  - `bash .github/scripts/check-rust-supply-chain-policy.sh`
- Node and binary readiness/build checks completed:
  - `cargo run -p agentswarm -- run --check --config <generated_temp_agent.toml>`
  - `cargo run -p agentswarm -- run --smoke --config <generated_temp_agent.toml>`
  - `cargo build -p agentswarm --release`

## Boundaries and non-goals

- Cross-node delegation is proven as a bounded local two-node smoke today, not as
  general production multi-hop scheduling.
- Runtime-level artifact-stream fanout and fully distributed scheduler behavior
  remain future milestones.
- External harness live smokes are optional environment gates and not required for
  Rust/MCP/node evidence by default.
