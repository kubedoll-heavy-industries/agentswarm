---
title: Q4 Release Notes
draft: false
---

Q4 advances the local control plane into bounded distributed readiness while keeping release claims conservative. All Q4 claims are sourced from `agentswarm conformance --release` and the Q4 gate commands below.

## Summary

Q4 adds:

- a canonical single MCP surface for local orchestration (`agentswarm mcp serve`), with
  `codex-app-server` retained as a compatibility alias
- registry-backed aliases and runtime bindings with persistent liveness/error metadata
- unified handle-first workflows under `agentswarm.*` and scoped fallback for
  harness-specific surfaces
- shared event/artifact replay for cross-run continuity and restart recovery
- two-node remote delegation smoke with scoped UCAN enforcement and task lifecycle
  evidence
- machine-readable release-readiness evidence, including node, MCP, harness, docs,
  and supply-chain gates

## Capability claims

Capability support remains the same conservative matrix from conformance:

- **stable**: Fake harness baseline, OpenCode lifecycle/wait/events/artifacts/interrupt,
  Codex app-server
  core lifecycle/wait/events/interrupt, MCP stdio startup/restart recovery, and
  runnable-node check/smoke/reporting.
- **partial**: Codex app-server artifacts, Pi RPC, and Claude SDK adapter rows.
- **live-only**: OpenCode/Codex/Pi/Claude SDK manual live smokes where external
  runtimes are installed.

Q4 does not claim production multi-hop scheduling or full distributed scheduler
behavior yet; claims are explicit where a bounded proof is available.

## Q4 checkpoints and release gates

Use these checkpoints before marking Q4 complete:

- `agentswarm conformance --release`
- `agentswarm run --check --config agent.toml`
- `agentswarm run --smoke --config agent.toml`
- `agentswarm run --smoke --two-node --config agent.toml`
- `cargo test -p agentswarm-runtime --test harness_conformance`
- `cargo test -p agentswarm-runtime capability_matrix`
- `cargo test -p agentswarm --test mcp_stdio_smoke`
- `cargo test -p agentswarm mcp_request_handler_recovers_events_and_artifacts_after_restart`
- `cargo check -p agentswarm-runtime -p agentswarm`
- `cargo clippy -p agentswarm-runtime -p agentswarm --all-targets -- -D warnings`
- `(cd docs && pnpm run build:check)`
- `bash .github/scripts/check-supply-chain-policy.sh`
- `bash .github/scripts/check-rust-supply-chain-policy.sh`
- `cargo build -p agentswarm --release`
- `cd docs && pnpm --config.minimum-release-age=10080 --config.block-exotic-subdeps=true run build:check`

## Key evidentiary outcomes

- bounded local node readiness confirms identity, storage, DHT/publication shape, and
  fail-closed auth posture for local ingress
- bounded two-node smoke confirms remote discovery, scoped UCAN delegation, remote
  task lifecycle/readback, incremental task status streaming, failure semantics for
  wrong-scope/expired token/missing task/completion-state transitions, and restart
  persistence
- MCP stdio and restart-recovery path retain registry and event/artifact replay state
  after handler restarts

## Non-goals for Q4

- production-ready distributed scheduling
- broad cross-node fault-matrix semantics beyond the bounded two-node smoke
- full artifact fanout at the network layer
- unconditional stable claims for Codex/Pi/Claude SDK artifact parity without explicit
  fixture/live evidence upgrades
