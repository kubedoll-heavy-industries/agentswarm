---
title: Q3 Roadmap Archive
draft: false
---

This archived plan records the completed Q3 Track H hardening program. It is
kept as release evidence and context for the active [Q4 roadmap](../q4-roadmap/).

## Quarter objectives

1. **Make the local control plane trustworthy.** Registry-backed identities,
   harness bindings, and MCP discovery must behave as one coherent system.
2. **Freeze the harness contract.** OpenCode and Codex should converge on the
   same adapter lifecycle, wait semantics, event model, artifact model, and
   conformance gates.
3. **Persist event and artifact history.** Transcript, trace, diff, command-log,
   permission-request, and raw-fallback data should survive restarts behind a
   shared store interface.
4. **Make Codex message-back real.** A Codex team session should be
   discoverable, resumable, and reachable through AgentSwarm rather than only
   through ad hoc harness state.
5. **Ship operator-grade onboarding.** A new operator or agent should be able to
   install, register, delegate, wait, inspect, and troubleshoot from docs alone.
6. **Prepare but do not overbuild P2P.** Runnable-node work should expose the
   local registry and tool model, while cross-node delegation waits for local
   harness semantics to stabilize.

## Sequencing decision

The quarter deliberately keeps local control-plane reliability ahead of full P2P
delegation. A narrow runnable-node and discovery-readiness lane is still in
scope because it prevents the project from becoming only an MCP wrapper, but
cross-node task delegation is not the critical path until registry, events,
policy, and adapter contracts are stable.

Decision boundary:

- Build node status, config validation, identity publication shape, and DHT/DID
  readiness hooks this quarter.
- Do not claim decentralized task execution until UCAN ingress, DHT
  publication/resolution, remote task lifecycle, and failure semantics are
  tested across multiple nodes.
- Prefer a narrow two-node smoke later over a broad graph DSL or HTTP bridge
  before local harness semantics are stable.

## 12-week sequence

### Weeks 1-2: Registry and MCP coherence

Deliverables:

- Finish registry write-through for every OpenCode and Codex create, attach,
  spawn, delegate, and send path.
- Make `agents.list` the registry discovery view and expose per-binding
  messaging tools so OpenCode-only agents are not mistaken for Codex-sendable
  agents.
- Add a focused MCP stdio smoke test for `initialize`, `tools/list`, and one
  registry-backed list call.
- Add stale-session detection for persisted OpenCode session IDs after
  `opencode serve` restarts.

Validation gates:

- `cargo check -p agentswarm -p agentswarm-registry`
- `cargo clippy -p agentswarm -p agentswarm-registry --all-targets -- -D warnings`
- `cargo test -p agentswarm-registry`
- binary-level MCP stdio smoke over `agentswarm mcp serve`

### Weeks 3-4: Shared event and artifact model

Deliverables:

- Promote event normalization from helper code into the adapter contract.
- Define stable event kinds for message deltas, tool calls, command logs, file
  changes, permission requests, completion, and raw fallback.
- Define artifact envelopes for transcript, trace, diff, command log, raw event
  export, and provider-specific payloads.
- Add golden fixture tests for fake, OpenCode-mock, and Codex-mock event and
  artifact normalization.

Validation gates:

- fake conformance covers event emission
- mock fixtures prove OpenCode and Codex normalization without installed
  harness binaries
- `includeRaw` remains opt-in everywhere

### Weeks 5-6: OpenCode reference adapter

Deliverables:

- Treat OpenCode as the reference high-fidelity adapter.
- Harden SSE-to-event normalization, status fallback, diff artifact handling,
  transcript/trace parity, abort semantics, workspace verification, and stale
  session detection.
- Add ignored live smoke tests over `opencode serve` for create team, spawn
  eight workers, send, wait, transcript, trace, diff, and abort.
- Ship a midpoint daily-driver flow: start MCP, delegate, list, wait,
  transcript, trace, diff, abort, and reuse profile.

Validation gates:

- fake and mock conformance remain green
- ignored OpenCode smoke is documented and runnable locally
- eight-worker OpenCode dogfood stays compact and handle-first

### Weeks 7-8: Codex session initialization and message-back

Deliverables:

- Add a first-class Codex team initialization path that creates or attaches a
  socket-backed app-server session and registers it in the shared registry.
- Make `agents.spawn`, `agents.send`, `agents.wait`, `agents.catchup`,
  `agents.transcript`, and `agents.trace` resolve through registry bindings
  before falling back to legacy state.
- Improve errors for missing Codex binary, missing socket state, and
  non-resumable workers.
- Add a manual Codex app-server smoke path that proves a worker can message back
  through wait/catchup/transcript.
- Handle approval, dynamic-tool, and user-input requests as explicit events
  rather than silent waits or deadlocks.

Validation gates:

- focused Codex app-server unit tests for missing-state errors
- ignored/manual Codex smoke test
- no raw `os error 2` surfaced through MCP tools

### Week 9: Persistent harness event store

Deliverables:

- Move event/artifact persistence behind a shared store interface. Initial
  `HarnessEventStore` and `HarnessArtifactStore` boundaries exist with bounded
  JSONL-backed default implementations, and adapter artifact collection writes
  through the shared artifact store. `agentswarm.artifacts` now exposes
  persisted artifact envelopes through the unified MCP surface; the
  registry/redb/DHT migration remains the next step.
- Persist observation cursors, message handles, artifact indexes, binding
  liveness, and unread-event cursors. Initial `HarnessCursorState` support now
  gives bindings a shared `options.cursor` shape for last turn/message handles;
  Codex last-turn state writes this shape while preserving legacy options.
  `agentswarm.events` now exposes stateless unread-event cursors with
  `afterCursor`, `cursorBefore`, `nextCursor`, and per-event cursor metadata,
  plus registry-backed named checkpoints through `cursorKey`,
  `useStoredCursor`, and `updateStoredCursor`.
- Keep JSON-file compatibility only as a migration/fallback path while defining
  the registry/redb/DHT migration boundary.
- Add restart/resume tests for aliases, events, transcripts, traces, and
  artifacts. Initial MCP restart/resume coverage now proves a fresh handler can
  recover a registry alias, resume unread events from a stored cursor, and fetch
  artifact envelopes from the default JSONL artifact index.

Validation gates:

- create work, restart CLI/MCP process, recover aliases, replay unread events,
  fetch artifacts; `cargo test -p agentswarm
  mcp_request_handler_recovers_events_and_artifacts_after_restart` is included
  in the release-readiness smoke commands
- raw payloads remain hidden unless explicitly requested
- retention/capping behavior is documented

### Week 10: Conformance runner and live smoke gates

Deliverables:

- Convert conformance from fake-only tests into a reusable adapter runner.
  Release readiness now includes machine-readable `runnerEvidence` entries
  linking capabilities to exact test or live-smoke commands, starting with fake
  lifecycle/wait/events/artifacts plus MCP stdio, restart/resume, node
  readiness, two-node P2P smoke, docs build, supply-chain policy, and release
  binary evidence. Every stable or partial capability claim in the matrix is now
  required by tests to have matching runner evidence, and Q2 node gates are
  first-class release evidence, so release notes cannot silently overclaim
  adapter or node support.
- Add capability matrix rows for OpenCode, Codex app-server, Pi RPC, and Claude
  SDK.
- Add feature/ignored gates for installed real harnesses.
- Emit machine-readable conformance reports so release notes do not overclaim
  adapter support.

Validation gates:

- `cargo test harness_conformance` for fake and mocks
- `agentswarm conformance --release` includes `runnerEvidence` so release notes
  cite exact commands rather than broad capability claims, including required Q2
  node, docs, supply-chain, and release-binary gates
- ignored smoke commands documented and runnable by operators
- live-only harness rows have explicit non-release-required gates in
  `runnerEvidence` and `smokeCommands` for OpenCode, Codex app-server, Pi RPC,
  and Claude SDK
- unsupported methods return explicit capability errors

### Week 11: MCP and dogfood scaling

Deliverables:

- Unify handle-first UX across `agents.*` and `opencode.*`, or introduce a
  registry-resolved `agentswarm.*` facade once the compatibility boundary is
  clear.
- Add batch-safe flows for teams of about eight: spawn group, send group, poll
  waits, summarize statuses, collect artifacts. `agentswarm.batchStatus` now
  provides compact multi-alias polling with binding handles, liveness, and
  latest event summaries without transcript/raw-payload expansion, and
  `agentswarm.batchArtifacts` now provides compact multi-alias artifact
  collection from the persisted JSONL index with raw/provider payload redaction
  by default.
- Keep default MCP responses compact; transcript, trace, diff, and raw payloads
  require explicit inspection calls.
- Run an eight-agent research/review dogfood drill and record recovery steps for
  stuck workers.

Validation gates:

- eight-agent dogfood completes without context explosion
- first-turn initialization is sequential where required
- artifact collection works after completion without giant inline transcripts
  or raw provider payloads by default

### Week 12: Hardening, docs, and release cut

Deliverables:

- Wire `agentswarm run` to load the registry, publish local identity/card
  metadata shape, expose configured tools or clearly reject unsupported tool
  config, and report health. Initial `run --check` coverage now reports the
  adjacent `.agentswarm` registry aliases and fails closed when `agent.toml`
  contains unsupported configured tools, instead of silently ignoring them.
  Runtime startup now publishes the local DID document and AgentCard metadata
  shape through the configured DHT/GossipSub surfaces, and `run --check`
  reports the exact DID document key, AgentCard key, and agent-card gossip
  topic for release evidence.
- Add a bounded runnable-node readiness smoke: one node starts from fresh config,
  prints DID/multiaddrs, serves inbound JSON-RPC, persists key/task DB, and
  exits cleanly. Initial `run --smoke` coverage now starts a local node, opens
  the configured task DB, publishes local metadata shape, exercises inbound
  `GetExtendedAgentCard` through the real executor, reports the auth posture,
  and shuts the swarm down.
- Define the next-quarter P2P gate: production streaming fanout semantics,
  representative cross-node failure matrices, and production-grade
  observability.
- Add a bounded two-node discovery/auth/task smoke. `run --smoke --two-node`
  coverage now starts a publisher plus verifier peer, dials over loopback,
  retrieves the DID document and AgentCard through DHT lookup, rejects
  unauthenticated and wrong-scope requests, then uses a scoped UCAN for one
  remote `SendMessage`/`GetTask` lifecycle. It now restarts the publisher from
  the same key/task DB and retrieves the task again, proving bounded remote task
  restart persistence. It also exercises remote `SendStreamingMessage` and
  verifies incremental task status events over the task GossipSub topic. It also
  proves representative cross-node failure semantics for expired UCANs, missing
  tasks, read-only cancellation attempts, and invalid terminal-state
  cancellation.
- Keep UCAN enforcement scoped to explicit ingress boundaries. Node inbound
  A2A JSON-RPC now attaches the UCAN middleware by default and `run --check`
  reports the auth posture, but do not claim full distributed security until
  remote delegation and token issuance are proven across peers.
- Add operator docs for first swarm, concepts glossary, troubleshooting, and
  supply-chain-safe docs workflow.
- Make DID key storage explicit and keychain-aware for new local identities;
  file-backed key material remains an explicit fallback instead of the silent
  operator default on supported platforms.
- Produce a release checklist covering MCP config, local state, key backend,
  smoke tests, and known limitations.
- Stabilize docs, compatibility tables, operational runbooks, failure-mode
  guides, schema-version notes, and known unsafe/unsupported matrices.

Validation gates:

- `agentswarm init`, `agentswarm run`, `agentswarm mcp serve`, and one OpenCode
  delegation are documented as a coherent path.
- `agentswarm run --check` reports registry visibility and publication keys
  without implying cross-node delegation.
- `agentswarm run --smoke` starts one local node, reports lifecycle/auth/storage
  evidence, and exits without implying cross-node delegation.
- `agentswarm run --smoke --two-node` reports peer connectivity, DHT retrieval of
  DID/AgentCard records, remote auth rejection, wrong-scope UCAN rejection, and
  one authorized remote task lifecycle plus `SendStreamingMessage` with
  incremental task status events, expired-token, missing-task, cancel-auth, and
  invalid-state failure codes, and post-restart task retrieval, while keeping
  production artifact-stream fanout and observability hardening out of scope.
- docs build path remains pnpm-only with lockfile discipline.
- runnable-node docs distinguish single-node readiness, bounded two-node task
  lifecycle evidence, and remaining production P2P gaps.
- conformance report, smoke report, docs build, examples, and release notes are
  attached to the release checklist.
- release notes distinguish single-node readiness, bounded two-node delegation
  evidence, and remaining production P2P gaps.

## Capacity plan

Run one eight-agent swarm per phase, not multiple swarms competing on the same
files.

| Role | Count | Responsibility |
| --- | ---: | --- |
| Lead integrator | 1 | Own sequencing, merge boundaries, and final review. |
| Runtime implementers | 2 | Registry, MCP, adapter, and node code changes. |
| Harness specialists | 2 | OpenCode and Codex behavior, smoke tests, failure modes. |
| Test/conformance agents | 1 | Contract tests, regression tests, and smoke gates. |
| Docs/operator agent | 1 | Guides, concepts, troubleshooting, and release notes. |
| Reviewer/risk agent | 1 | Pre-merge review, failure-mode audit, and scope control. |

Persistent role profiles should survive across sessions. Model-specific helpers
are disposable bindings, not durable roles. A healthy AgentSwarm registry for
this repository should converge on role aliases such as:

- `runtime-implementer`
- `harness-specialist`
- `conformance-reviewer`
- `docs-operator`
- `security-reviewer`
- `release-manager`

Kimi, DeepSeek, GLM, Codex, Claude, and OpenCode are execution choices for those
roles. They should not define the durable agent identity by themselves.

Use parallelism only where write scopes are disjoint. A typical sprint should
run four to six implementation/review agents, reserving the remaining capacity
for targeted verification or fast-follow fixes.

Operating rules:

- Keep at most three active implementation PRs stacked at once: contract/API,
  storage/events, and adapter/docs.
- Cap active implementation agents at six plus one coordinator and one reviewer.
- Start with contract, docs, and schema work before splitting adapter work.
- Use OpenCode as the reference adapter, not all harnesses equally.
- Initialize OpenCode worker batches sequentially until first-turn parallel
  hangs are closed.
- Do not let docs run ahead of verified behavior.

Recommended PR stack:

1. `contract-conformance`: freeze `HarnessAdapter`, expand fake conformance.
2. `events-artifacts`: normalized schemas and golden fixtures.
3. `opencode-reference`: SSE normalization, artifacts, live smoke.
4. `codex-parity`: request handling, cursors, trace/transcript parity.
5. `event-store-resume`: durable event/artifact/cursor store.
6. `mcp-scale-docs`: eight-agent workflows, compact UX, docs, smoke reports.

## Top risks

- **Registry and harness state drift.** Dual persistence is the highest
  near-term correctness risk until all create/send paths write through the
  registry.
- **Codex app-server deadlocks.** Approval, user-input, and dynamic-tool
  requests must become explicit events before Codex is reliable as an adapter.
- **Ambiguous tool namespaces.** Registry discovery and harness-specific
  messaging must remain clearly separated until unified `agentswarm.*` tools
  are ready.
- **Hidden provider output shapes.** Reasoning-only or blank-visible-text model
  output must be surfaced structurally, not treated as queued work.
- **Premature P2P claims.** Local discovery and MCP handles are not network peer
  discovery. Docs and demos must preserve that boundary.
- **Runnable-node drift.** `agentswarm run` is no longer just a placeholder, but
  it remains skeletal until it publishes identity/card data, wires configured
  tools, and exposes useful health/status.
- **Supply-chain shortcuts.** Docs dependency work must stay on pnpm with guard
  rails; no opportunistic npm installs.

## Do not do yet

- Do not start graph execution until registry-backed harness adapters are
  stable.
- Do not migrate from sled/redb/lattica storage until the registry API and
  persistence semantics are proven.
- Do not expose cross-node task delegation as a product feature until UCAN token
  issuance, capability checks, and observability are proven across peers.
- Do not let graph execution block the runnable-node readiness lane; graph work
  is a consumer of stable handles/events, not a prerequisite for proving node
  startup and network ingress shape.
- Do not collapse OpenCode and Codex quirks into one leaky abstraction before
  conformance tests define the contract.
- Do not make `includeRaw` or reasoning output default-visible.
