---
title: Agent Operator Guide
draft: false
---

This page is for agents using AgentSwarm through MCP. It describes the stable
operator path and avoids the older harness-specific naming trap.

## Default MCP workflow

Use the unified MCP server:

```bash
agentswarm mcp serve
```

Configure MCP clients with one shared AgentSwarm server block for that command
(`agentswarm` plus `mcp serve` args). Do not create separate Codex/OpenCode MCP
blocks; harness selection happens inside the unified tool surface.

Prefer the `agentswarm.*` tools for new work:

- `agentswarm.list` - discover persistent agents and runtime bindings.
- `agentswarm.delegate` - create or reuse a worker and send work.
- `agentswarm.abort` - stop in-flight OpenCode work, or interrupt a Codex
  app-server turn when `harness: "codex_app_server"` and `turnId` or a stored
  last-turn cursor is available.
- `agentswarm.steer` - add steering context to an in-flight Codex app-server
  turn, using `turnId` or the stored last-turn cursor.
- `agentswarm.retry` - create a fresh OpenCode binding for an alias and send a
  replacement prompt.
- `agentswarm.wait` - wait for a worker or turn to finish.
- `agentswarm.status` - inspect one alias compactly and refresh the selected
  registry binding's `lastActive` timestamp.
- `agentswarm.batchStatus` - summarize multiple aliases without fetching
  transcripts, traces, or raw payloads.
- `agentswarm.batchArtifacts` - collect persisted artifact envelopes for
  multiple aliases without fetching transcripts or raw provider payloads.
- `agentswarm.transcript` - read visible messages.
- `agentswarm.trace` - inspect normalized trace data.
- `agentswarm.artifacts` - replay persisted artifact envelopes from the JSONL
  artifact index.
- `agentswarm.diff` - fetch stable OpenCode diff artifacts, or partial Codex
  app-server diff/file-change projections from thread state.
- `agentswarm.events` - replay normalized runtime events from the JSONL event log.
- `agentswarm.conformance` - inspect the machine-readable harness capability matrix.
  Release mode also includes `runnerEvidence`, which maps capability claims to
  exact test or live-smoke commands.

Legacy harness-specific tools still exist only for compatibility:

- `opencode.*` is the OpenCode-specific surface.
- `agents.*` is the Codex app-server-specific surface.

Do not assume `agents.*` means every AgentSwarm agent. For new workflows,
`agentswarm.*` is the neutral surface.

## Harness selection

`agentswarm.*` defaults to OpenCode because OpenCode is the current reference
adapter.

Pass a harness only when needed:

```json
{
  "harness": "codex_app_server"
}
```

Use Codex only when a Codex app-server session and state file already exist.
If Codex state is missing, that is not an MCP startup failure; it means that
the Codex harness has not been initialized for this workspace yet.

## Persistent agent rules

- Reuse stable aliases. Do not create a new agent profile for every turn.
- Name persistent agents by repository role, not by model. Good aliases include
  `runtime-implementer`, `harness-specialist`, `docs-operator`,
  `conformance-reviewer`, and `security-reviewer`. Model choices such as Kimi,
  DeepSeek, or GLM belong in the binding metadata for that role.
- Treat runtime handles as implementation details. Prefer aliases in prompts
  and tool calls.
- Unified `agentswarm.*` inspection tools resolve an existing alias through the
  registry first. If an alias already has a Codex binding, the tool targets
  Codex even when `harness` is omitted.
- If an inspection call names an explicit harness for an existing alias, that
  alias must have a matching binding. AgentSwarm reports the missing binding
  instead of silently reading another harness.
- Inspection calls require registered aliases. Raw runtime IDs such as
  `ses_*` / `opencode:ses_*` OpenCode sessions and `thread_*` /
  `codex-app-server:thread_*` Codex threads are still accepted, but
  alias-shaped misses fail with a registration/binding error instead of being
  passed to a harness as if they were runtime IDs.
- `agentswarm.delegate` also checks registry bindings first for existing
  aliases. New/unregistered aliases still fall back to the OpenCode default
  unless you pass an explicit harness.
- In `agentswarm.delegate`, `name` is the create/reuse alias. If you also pass
  `target`, that target must be an existing registry binding or a raw runtime
  ID; AgentSwarm will not silently create a new worker for a typoed target.
- `agentswarm.list` is covered at the MCP request-handler level, so it is the
  safest first probe when checking whether the MCP server and registry view are
  coherent.
- `agentswarm.list` and `opencode.list` include `bindingLiveness` for OpenCode
  bindings. A `stale` value means the persisted session ID was not found on the
  reachable OpenCode endpoint.
  Non-OpenCode bindings also include `bindingLiveness`, but report
  `unverified` with `liveness_unsupported` until that harness has a real
  liveness probe.
  AgentSwarm caps per-list liveness probes for large teams; entries beyond the
  cap report `unverified` with `probe_limit_exceeded` instead of issuing an
  unbounded number of session lookups.
- Keep agents persistent until an operator explicitly unregisters or cleans
  them up.
- Clean up aliases that describe one-off tasks or model vendors once their work
  is absorbed into docs, issues, or code. Do not keep `roadmap-kimi`-style
  helpers as long-lived repository profiles.
- Unregistering an alias writes a registry tombstone so legacy harness state
  cannot immediately recreate that alias during automatic migration. Re-register
  the alias intentionally when you want to reuse the name for a new persistent
  role.
- If an entire legacy OpenCode team is obsolete, archive `.agentswarm/opencode.json`
  as an operator cleanup step after unregistering its aliases. The tombstone
  prevents resurrection; archiving removes stale forensic clutter.
- When a worker returns no visible text, inspect trace/transcript with reasoning
  enabled before assuming it failed.

## Handle-first observation

Delegation returns handles first. Follow-up inspection is separate by design.

Recommended loop:

1. Call `agentswarm.delegate`.
2. Save the returned alias/session/turn handle.
3. Poll one worker with `agentswarm.wait` for bounded intervals, or poll a
   role batch with `agentswarm.batchStatus`.
4. Use `agentswarm.abort` when an OpenCode worker must be stopped without
   queueing a replacement prompt, or when a Codex app-server turn must be
   interrupted by `turnId`.
5. Use `agentswarm.steer` when a Codex app-server turn is active and needs
   additional context without starting a replacement turn.
6. Use `agentswarm.retry` when a stale or not-found OpenCode session needs a
   fresh binding and replacement prompt.
7. Use `agentswarm.transcript` for human-readable output.
8. Use `agentswarm.trace` for reasoning-only, tool, raw, or provider-specific
   shapes.
9. Use `agentswarm.batchArtifacts` to collect compact artifact envelopes across
   a role batch after completion.
10. Use `agentswarm.artifacts` when you need persisted artifact envelopes for one
   alias after a restart or after an adapter collection call.
11. Use `agentswarm.diff` for OpenCode file artifacts, or for partial Codex
    file-change projections when a Codex thread has diff-like items.
12. Use `agentswarm.events` when you need persisted lifecycle/event replay.

Avoid long blocking waits. MCP wait calls are capped; poll repeatedly for long
work.

## Event and artifact expectations

The runtime adapter contract exposes a live event bus and bounded event store.

Current behavior:

- Fake, OpenCode, and Codex adapters emit lifecycle events.
- OpenCode normalizes SSE message/status events into the shared event model.
- Codex app-server approval, permission, user-input, and dynamic-tool
  notifications are surfaced as permission-request events instead of being
  hidden behind a silent wait.
- Artifact refs have a versioned envelope projection with stable categories for
  transcript, trace, diff, command log, raw event export, and provider payload.
  Raw event exports and provider payloads are marked as raw payloads, so agents
  should treat them as adapter-specific data that may need redaction.
- MCP transcript and trace responses include `artifactEnvelope` metadata with
  `schemaVersion`, stable `kind`, harness `sourceKind`, `targetId`, and
  `rawPayload` so agents can reason about artifacts without parsing
  harness-specific payload shape first.
- Event persistence is behind the `HarnessEventStore` boundary. The default
  `EventStore` remains a bounded in-memory index with optional JSONL
  write-through and restart replay.
- Artifact persistence is behind the `HarnessArtifactStore` boundary. The
  default `ArtifactStore` provides bounded in-memory indexing, optional JSONL
  write-through, and envelope replay.
- Adapter `artifacts()` calls write collected artifact refs into the shared
  artifact store, so callers can inspect stable envelopes after collection
  instead of relying only on the immediate harness response.
- `agentswarm.artifacts` replays the JSONL artifact index by registry alias or
  raw `agent_*` ID and returns stable artifact envelopes. It defaults to
  `artifacts.jsonl` next to the configured event log and accepts `artifactLog`
  for explicit replay paths.
- Artifact replay redacts raw/provider payload envelopes unless `includeRaw` is
  set. Use the default redacted view for routing and only opt into raw payloads
  when debugging adapter-specific data.
- Restart/resume coverage includes a fresh MCP-handler recovery test for the
  registry alias, stored unread-event cursor, and default artifact index:
  `cargo test -p agentswarm
  mcp_request_handler_recovers_events_and_artifacts_after_restart`.
- Cursor and message-handle state is represented by the shared
  `HarnessCursorState` shape. Codex registry bindings now write
  `options.cursor.lastTurnId` while preserving legacy `options.lastTurnId` for
  older state readers.
- Adapter run commands default to `.agentswarm/events.jsonl` and expose
  `--event-log` to override the replay log location.
- `agentswarm.events` replays the JSONL log by registry alias or raw agent ID.
- Event replay requires a registered alias or a raw `agent_*` ID. Alias-shaped
  misses fail with a registration error instead of returning an empty replay.
- Event replay returns `cursorBefore`, `nextCursor`, and a per-event `cursor`.
  Pass `afterCursor` on the next call to fetch only events after the last
  observed cursor.
- Registry aliases can also persist named replay checkpoints. Pass
  `cursorKey`, `useStoredCursor`, and `updateStoredCursor` to read/write
  `options.eventCursors` on the selected runtime binding. This is for
  agent-specific unread-event loops; raw `agent_*` IDs require explicit
  `afterCursor` because they have no registry binding to update.
- When `limit` is supplied, event replay keeps only the latest matching events
  after `afterCursor` while scanning the JSONL log. `nextCursor` still advances
  to the last matching event in the log, so clients can checkpoint without
  replaying events hidden by the limit.
- `agentswarm.events` redacts raw fallback payloads unless `includeRaw` is set.
  Redacted RawFallback entries retain only a bounded shape summary, such as
  value type, event type, and top-level keys.
- Event-log replay skips malformed JSONL records so one corrupt line does not
  hide the rest of an agent's event history.
- Registry-backed `agentswarm.delegate` and `agentswarm.wait` calls append
  normalized lifecycle events to the MCP event log so delegated work is visible
  to replay. Event-log append failures are reported as sidecar warnings and do
  not turn a successful delegate or wait operation into a failed tool call.
- `agentswarm.wait` logs terminal wait states, including `not_found`, as
  completion events unless the wait timed out.
- `agentswarm.batchStatus` is the compact dogfood polling surface for about
  eight persistent role aliases. It returns binding handles, liveness, and
  latest event summaries only; it does not inline transcripts, traces, artifacts,
  or raw provider payloads.
- `agentswarm.batchArtifacts` is the compact dogfood artifact-collection
  surface for about eight persistent role aliases. It replays stable artifact
  envelopes from the JSONL artifact index, redacts raw/provider payload
  envelopes unless `includeRaw` is set, and does not inline transcripts or
  traces.
- MCP transcript and trace tools still read harness APIs by default; event-log
  replay remains available through `agentswarm.events`.

## Failure interpretation

- `agentswarm.list` empty: no persisted registry/harness agents were found.
- `agents.list` empty: Codex app-server state is missing or uninitialized.
- `opencode.list` empty: OpenCode state is missing or uninitialized.
- Codex app-server MCP failures include `error.data.category` where AgentSwarm
  can classify the recovery path. Current categories include
  `missing_codex_binary`, `missing_codex_state`, `missing_codex_socket`,
  `non_resumable_codex_worker`, and `unsupported`.
- Delegate timed out at the MCP layer: the worker may still be running. Check
  `agentswarm.wait`, `agentswarm.transcript`, or `agentswarm.trace`.
- Worker is busy or runaway: use `agentswarm.abort` first when you need to stop
  in-flight OpenCode work without sending another prompt. For Codex app-server,
  use `agentswarm.steer` only when the active turn should continue with added
  guidance; use `agentswarm.abort` when it should be interrupted.
- Completed with no visible text: inspect reasoning or raw trace before
  retrying.
- Capability claim unclear: inspect `agentswarm conformance --release` and use
  `runnerEvidence` to find the exact command that supports or limits that
  claim. Stable and partial capability rows are covered by a test invariant
  requiring matching runner evidence.
- Live-only harness rows are non-release-required gates. Run the listed
  `runnerEvidence.command` only when the required external runtime is installed
  and explicitly in scope for the smoke.

## Safe operating defaults

- Keep outputs compact unless `includeRaw` is explicitly needed.
- Use `includeRaw` only for debugging provider-specific shapes.
- Do not run package installs from agent turns unless an operator approved the
  supply-chain posture.
- Prefer small worker batches and explicit review before merging changes.
