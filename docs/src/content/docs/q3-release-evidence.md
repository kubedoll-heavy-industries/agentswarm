---
title: Q3 Release Evidence
draft: false
---

This page records the Q3 closure evidence that should be attached or cited with
release notes. It focuses on the MCP/operator UX, persistent role operation,
release evidence packaging, and bounded node/auth readiness gates in the Q3
roadmap.

## Machine-readable release report

Command:

```bash
agentswarm conformance --release
```

Required Q3 `runnerEvidence` entries:

- `mcp.stdio`
- `mcp.restart_resume`
- `node.check`
- `node.local_smoke`
- `node.two_node_smoke`
- `docs.build_check`
- `supply_chain.policy`
- `binary.release_build`

The release report is the source of truth for stable, partial, and live-only
harness claims. Release notes must not manually upgrade any harness beyond the
machine-readable matrix.

## Unified MCP entrypoint

The configured MCP server entrypoint is still one command:

```bash
agentswarm mcp serve
```

Q3 operator work keeps harness selection inside unified `agentswarm.*` tools
instead of adding Codex-, OpenCode-, or model-specific MCP server blocks.

Copy-paste MCP client snippets live in [MCP Entrypoint](../mcp/). Operator
vocabulary and schema compatibility notes live in
[Concepts Glossary](../concepts-glossary/) and
[Schema Versions](../schema-versions/).

The binary-level MCP smoke gate is:

```bash
cargo test -p agentswarm --test mcp_stdio_smoke
```

The tool list must include the handle-first operational surface:

- `agentswarm.list`
- `agentswarm.delegate`
- `agentswarm.wait`
- `agentswarm.status`
- `agentswarm.transcript`
- `agentswarm.trace`
- `agentswarm.diff` for stable OpenCode diff artifacts and partial Codex
  app-server diff/file-change projections; Codex artifact/diff support remains
  partial and must be described from the conformance matrix.
- `agentswarm.artifacts`
- `agentswarm.batchStatus`
- `agentswarm.batchArtifacts`
- `agentswarm.events`
- `agentswarm.abort`
- `agentswarm.steer`
- `agentswarm.retry`
- `agentswarm.conformance`

## Persistent role dogfood

Q3 dogfood should use persistent role aliases rather than vendor/model aliases.
The current role set is:

- `agentswarm-q2`
- `runtime-implementer`
- `harness-specialist`
- `conformance-reviewer`
- `docs-operator`
- `security-reviewer`
- `release-manager`

Required observations:

- `agentswarm.list` shows stable role aliases and live harness bindings.
- Delegation returns a handle-first response without mandatory transcript
  expansion.
- `agentswarm.wait` distinguishes completed, busy, timed-out, stale, and
  not-found workers.
- `agentswarm.status` gives a lightweight single-alias probe and refreshes the
  selected registry binding's `lastActive` timestamp.
- Blank `idle` replies are diagnosed with `agentswarm.trace` or
  `agentswarm.transcript` before retry.
- Busy workers are not treated as dead workers.
- `agentswarm.abort` can stop in-flight OpenCode work and interrupt
  registry-backed Codex app-server turns.
- `agentswarm.steer` appends guidance to a registry-backed Codex app-server
  turn without replacing the persistent worker binding.
- `agentswarm.retry` creates a fresh OpenCode binding for a stuck alias.
- Artifact replay works through `agentswarm.artifacts` or
  `agentswarm.batchArtifacts` without raw provider payloads by default.

## Validated gates

Run these focused gates before calling Q3 complete:

```bash
cargo test -p agentswarm-runtime --test harness_conformance
cargo test -p agentswarm-runtime capability_matrix
cargo test -p agentswarm-runtime auth::tests
cargo test -p agentswarm-did key_manager::tests
cargo test -p agentswarm mcp_agentswarm_ -- --test-threads=1
cargo test -p agentswarm mcp_agentswarm_abort_interrupts_registry_backed_codex_turn
cargo test -p agentswarm mcp_agentswarm_steer_sends_registry_backed_codex_turn
cargo test -p agentswarm mcp_request_handler_returns_single_status_and_updates_last_active
cargo test -p agentswarm --test mcp_stdio_smoke
cargo test -p agentswarm mcp_request_handler_recovers_events_and_artifacts_after_restart
cargo check -p agentswarm-runtime -p agentswarm
cargo clippy -p agentswarm-runtime -p agentswarm --all-targets -- -D warnings
(cd docs && pnpm run build:check)
bash .github/scripts/check-supply-chain-policy.sh
bash .github/scripts/check-rust-supply-chain-policy.sh
cargo build -p agentswarm --release
agentswarm conformance --release
```

Docs dependency work remains pnpm-only. Do not use `npm`, ad-hoc `npx`,
`pnpm dlx`, or unconditional scanner installers for release evidence.

## Node and auth smoke

Q3 still treats node readiness as bounded, explicit evidence:

```bash
agentswarm run --check --config agent.toml
agentswarm run --smoke --config agent.toml
agentswarm run --smoke --two-node --config agent.toml
```

The two-node smoke is the cross-node proof for loopback peer dial, DHT
DID/AgentCard retrieval, scoped UCAN rejection and acceptance, one authorized
remote task lifecycle, incremental task status gossip, representative failure
semantics, and restart readback.

## Boundaries

Q3 proves local MCP/registry reliability, persistent role operations, compact
artifact/event replay, explicit abort/retry recovery, guarded documentation
release evidence, keychain-aware local identity documentation, an explicit
DID key-manager scrub boundary for replacement, rotation eviction, and manager
drop, UCAN ingress audience enforcement, nonce replay rejection, and bounded
node/two-node smoke coverage.

It does not claim production multi-hop scheduling, broad artifact-stream
fanout, full Codex diff/artifact parity, fully distributed registry
replacement, or live external harness availability without the runtime-specific
smoke commands passing in the target environment.
