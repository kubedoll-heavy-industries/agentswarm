---
title: Q3 Release Notes
draft: false
---

Q3 stabilizes the local AgentSwarm control plane. Release claims on this page
are sourced from `agentswarm conformance --release`; do not manually upgrade a
harness beyond the machine-readable report.

## Summary

Q3 delivers:

- one canonical MCP entrypoint: `agentswarm mcp serve`
- persistent role aliases backed by the registry
- compact `agentswarm.*` operator tools for delegate, wait, status, transcript,
  trace, diff, artifact replay, events, abort, steer, retry, and conformance
- restart-safe event and artifact replay through JSONL-backed stores
- explicit recovery controls for stale, busy, blank, and interrupted workers
- keychain-aware identity setup plus explicit file-key fallback
- UCAN audience and nonce replay enforcement at ingress boundaries
- bounded runnable-node, single-node smoke, and two-node discovery/auth/task
  evidence

## Capability claims

Capability support is sourced from `agentswarm conformance --release`.

## Stable

- Fake harness lifecycle, wait, events, artifacts, interrupt, and live smoke.
- OpenCode lifecycle, wait, events, artifacts, and interrupt support.
- Codex app-server lifecycle, wait, events, and interrupt support.
- Unified MCP stdio startup and registry-backed list/read/recovery surfaces.
- Runnable-node readiness and bounded node smoke gates.

## Partial

- Codex app-server artifacts. Codex exposes raw app-server artifact events plus
  file-change and diff projections, but Q3 does not claim full artifact parity.
- Pi RPC adapter capabilities.
- Claude SDK adapter capabilities.

## Live-only

- OpenCode live smoke requires `opencode serve`.
- Codex app-server live smoke requires an installed socket-backed Codex CLI.
- Pi RPC live smoke requires `pi --mode rpc`.
- Claude SDK live smoke requires the sidecar protocol runtime.

## Required release evidence

- `agentswarm conformance --release`
- `cargo test -p agentswarm-runtime --test harness_conformance`
- `cargo test -p agentswarm-runtime capability_matrix`
- `cargo test -p agentswarm --test mcp_stdio_smoke`
- `cargo test -p agentswarm mcp_request_handler_recovers_events_and_artifacts_after_restart`
- `cargo clippy -p agentswarm-runtime -p agentswarm --all-targets -- -D warnings`
- `(cd docs && pnpm run build:check)`
- `bash .github/scripts/check-supply-chain-policy.sh`
- `bash .github/scripts/check-rust-supply-chain-policy.sh`
- `cargo build -p agentswarm --release`

## Non-goals

- Production multi-hop scheduling.
- Full Codex artifact parity.
- Broad artifact fanout.
- Fully distributed registry replacement.
- Live external harness availability without the corresponding live smoke in
  the target environment.

