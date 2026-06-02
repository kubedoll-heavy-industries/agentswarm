---
title: Q4 Roadmap
draft: false
---

This roadmap starts after the Q3 closure gate. Q3 proved the local
MCP/registry control plane, persistent role operation, compact event/artifact
replay, explicit abort/steer/retry recovery, release evidence packaging,
key/UCAN hardening, and bounded node/two-node readiness. Q4 should turn that
foundation into distributed reliability without overclaiming production P2P.

## Current stage

- Q4.1 is complete: release evidence packaging, registry hardening, and the
  local/two-node readiness gates are in place.
- Q4.2 is complete: remote delegation evidence is tracked in
  `agentswarm conformance --release` with explicit two-node failure and restart
  semantics coverage.
- Q4.3 is complete: harness parity is tracked with explicit `partial` and
  `live-only` boundaries, and periodic conformance reviews are producing stable
  release evidence.
- Q4.4 is complete: operator/agent UX is documented and validated through MCP
  handler tests plus concrete command-run evidence for stale/busy/idle-not-ready
  and missing-binary recovery classes.

## Q4 objective

Move AgentSwarm from local orchestration that can prove bounded two-node
behavior into a distributed agent substrate with explicit registry durability,
remote delegation semantics, harness parity boundaries, and agent-readable
operator documentation.

## Principles

- Keep `agentswarm mcp serve` as the canonical MCP entrypoint.
- Keep persistent role aliases as the operator abstraction; model/provider
  choices remain binding metadata.
- Treat OpenCode as the reference high-fidelity harness.
- Treat Codex app-server artifacts as partial until fixture and live evidence
  prove stable parity.
- Keep UCAN ingress fail-closed and scoped to explicit resources/actions.
- Prefer narrow, repeatable smokes over broad claims.
- Do not add package dependencies without the existing pnpm/Rust supply-chain
  guardrails.

## Milestones

### Q4.1: Release and registry hardening

Goal: make the Q3 state shippable and make registry behavior durable enough for
remote work.

Deliverables:

- Package Q3 release notes from `agentswarm conformance --release` and
  [Q3 Release Evidence](./q3-release-evidence/).
- Add a registry durability design for the transition from local sled/JSONL
  state to redb/DHT-backed persistence.
- Define alias conflict semantics for multi-node discovery.
- Add registry migration/readiness checks that fail closed when local state is
  inconsistent.
- Add operator docs for safe registry cleanup, tombstones, and binding repair.

Validation gates:

- Q3 release checklist remains green.
- Registry tests cover alias conflict, tombstone, migration, and binding repair
  behavior.
- Release notes distinguish stable, partial, live-only, and unsupported
  capability rows directly from the conformance matrix.

Q4.1 gate:

```bash
agentswarm conformance --release
cargo test -p agentswarm-registry
cargo test -p agentswarm mcp_request_handler_serves_unified_list_tool_without_stdio
cargo test -p agentswarm --test mcp_stdio_smoke
cargo clippy -p agentswarm-registry -p agentswarm --all-targets -- -D warnings
(cd docs && pnpm run build:check)
bash .github/scripts/check-supply-chain-policy.sh
bash .github/scripts/check-rust-supply-chain-policy.sh
```

### Q4.2: Remote delegation MVP

Goal: promote the bounded two-node smoke into an explicit remote delegation MVP.

Deliverables:

- Define the remote delegation state machine for accepted, working, completed,
  canceled, failed, timed-out, and not-found tasks.
- Add a narrow remote `SendMessage`/`GetTask` delegation flow that does not rely
  on local MCP registry state.
- Add cancellation, retry, timeout, missing-task, expired-token, and wrong-scope
  failure coverage.
- Persist remote task handles and replayable status events.
- Document what is production-ready and what remains smoke-only.

Validation gates:

- Two-node smoke covers remote delegation with restart persistence.
- Failure matrix proves expected JSON-RPC error codes.
- Release report marks distributed delegation according to evidence, not intent.

Current required evidence set:

- `agentswarm conformance --release`
- `agentswarm run --smoke --two-node --config agent.toml`
- `q4 two-node runnerEvidence` ids in
  `node.two_node_discovery`, `node.two_node_task_lifecycle`,
  `node.two_node_streaming_events`, `node.two_node_failure_semantics`,
  `node.two_node_restart_persistence`, `node.two_node_smoke`

Planned checks:

```bash
agentswarm conformance --release
agentswarm run --smoke --two-node --config agent.toml
```

Conformance evidence IDs expected at release time:

- `node.two_node_discovery`
- `node.two_node_task_lifecycle`
- `node.two_node_streaming_events`
- `node.two_node_failure_semantics`
- `node.two_node_restart_persistence`
- `node.two_node_smoke`

### Q4.3: Harness parity and artifact stability

Execution target: keep OpenCode stable and keep partial harnesses explicit until
evidence is strong enough for stable status.

- Confirm all harness conformance entries (`opencode`, `codex_app_server`,
  `pi`, `claude_sdk`) remain correctly classified in `agentswarm conformance`.
- Confirm artifact/event parity claims for each harness use explicit `partial` and
  `live-only` boundaries.

Run this gate for parity status updates:

```bash
cargo test -p agentswarm-runtime --test harness_conformance
agentswarm conformance --release
```

- Required evidence IDs: existing adapter evidence rows in
  `agentswarm conformance --release` for all stable/partial claims.

### Q4.4: Operator and agent UX

Execution target: persistent role operations and recovery playbooks must be
documented as the practical operating contract.

- Ensure role templates and operator guidance exist for onboarding and drill
  execution.
- Keep stale/busy/idle-empty/reasoning-only and missing-binary recovery paths
  documented in guides and validated by dogfood drills.

- Q4.4 validation status: completed and evidence is captured under
  [Q4 release evidence](../q4-release-evidence/).

Run this gate:

```bash
agentswarm conformance --release
agentswarm mcp serve
(cd docs && pnpm run build:check)
```

- Required documentation set:
  - [agent-operator-guide](../agent-operator-guide/)
  - [first-swarm](../first-swarm/)
  - [troubleshooting](../troubleshooting/)
  - [role-profiles](../role-profiles/)

## Execution order

1. Q4.1 first: release packaging and registry hardening.
2. Q4.2 second: remote delegation MVP.
3. Q4.3 in parallel once Q4.1 registry semantics are stable.
4. Q4.4 completed; close with Q5 milestone planning and operator handoff.

## Explicit non-goals

- Do not claim production multi-hop scheduling in Q4.1.
- Do not replace the local MCP workflow before remote delegation has stronger
  evidence.
- Do not mark Codex artifacts stable because a projection exists; stability
  requires stronger fixture/live evidence.
- Do not introduce new JS package installation paths outside pnpm guardrails.
- Do not store key material or harness credentials in repository files.
