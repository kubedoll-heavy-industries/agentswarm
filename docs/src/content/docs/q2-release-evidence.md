---
title: Q2 Release Evidence
draft: false
---

This page records the Q2 completion evidence that should be attached or cited
with release notes.

## Machine-readable release report

Command:

```bash
agentswarm conformance --release
```

Required Q2 `runnerEvidence` entries confirmed on May 25, 2026:

- `node.check`
- `node.local_smoke`
- `node.two_node_smoke`
- `docs.build_check`
- `supply_chain.policy`
- `binary.release_build`

These entries make the node, P2P smoke, documentation, supply-chain, and binary
build gates part of the release-readiness report instead of separate tribal
knowledge.

## Persistent role dogfood drill

Persistent aliases observed with `agentswarm agent list`:

- `agentswarm-q2`
- `runtime-implementer`
- `harness-specialist`
- `conformance-reviewer`
- `docs-operator`
- `security-reviewer`
- `release-manager`

All listed aliases are role names, not model-vendor aliases, and are bound to
the OpenCode harness.

Live OpenCode health check:

```json
{"healthy":true,"version":"1.15.5"}
```

Compact delegation command:

```bash
agentswarm opencode delegate release-manager \
  'Q2 dogfood drill. Reply with one compact JSON object only: {"role":"release-manager","status":"ok","observation":"persistent alias reused"}. Do not inspect files.' \
  --json-summary \
  --stream-timeout-ms 60000
```

Observed handle-first result:

```json
{
  "target": "release-manager",
  "team": "agentswarm-q2",
  "runtimeHandle": "opencode:ses_1a53c6fc4ffe6SvJnHaoTedqhY",
  "stream": {
    "completed": true,
    "assistantText": "{\"role\":\"release-manager\",\"status\":\"ok\",\"observation\":\"persistent alias reused\"}"
  }
}
```

Wait result for the delegated role:

```json
{
  "target": "release-manager",
  "sessionID": "ses_1a53c6fc4ffe6SvJnHaoTedqhY",
  "wait": {
    "completed": true,
    "finalStatus": "idle",
    "timedOut": false
  }
}
```

Not-found wait result:

```json
{
  "target": "definitely-not-a-q2-worker",
  "wait": {
    "completed": false,
    "finalStatus": "not_found",
    "timedOut": false
  }
}
```

Regression coverage for additional wait/liveness states:

- `cargo test -p agentswarm-runtime --test harness_conformance conformance_wait`
  covers mixed idle/busy wait semantics.
- `cargo test -p agentswarm-runtime --test harness_conformance conformance_status_not_found`
  covers not-found status behavior.
- `cargo test -p agentswarm opencode_mcp_list_marks_missing_persisted_session_stale`
  covers stale persisted OpenCode sessions.

Operational recovery rule:

- If a worker returns blank visible text while idle, inspect transcript, trace,
  and reasoning/raw event artifacts before retrying.
- Raw provider payloads require explicit `includeRaw`.
- Redacted RawFallback entries keep only bounded shape summaries.

## Validated gates

The following gates were run during Q2 completion work:

```bash
cargo build --workspace
cargo test -p agentswarm-runtime release_readiness_report_includes_conformance_and_smoke_commands
cargo test -p agentswarm conformance
cargo test -p agentswarm two_node_smoke
cargo test -p agentswarm run_node_smoke
cargo clippy -p agentswarm-runtime -p agentswarm-registry -p agentswarm --all-targets -- -D warnings
(cd docs && pnpm run build:check)
bash .github/scripts/check-supply-chain-policy.sh
cargo build -p agentswarm --release
```

Installed binary smoke checks also verified:

- `agentswarm run --smoke --two-node --config <temp agent.toml>` reports
  incremental task status events for `SendStreamingMessage`.
- `failureSemantics` rejects expired UCANs, missing tasks, read-only
  cancellation attempts, and invalid completed-task cancellation.
- `agentswarm conformance --release` exposes the required Q2 evidence IDs.

## Boundaries

Q2 proves local MCP/registry reliability, persistent role aliases, harness
conformance metadata, bounded runnable-node readiness, and bounded two-node
cross-node task evidence. It does not claim production multi-hop scheduling,
full graph execution, broad artifact-stream fanout, or migration to a distributed
registry/DHT-backed control plane.
