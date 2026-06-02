---
title: Schema Versions
draft: false
---

AgentSwarm uses explicit schema fields for persisted operator-facing data so
agents can distinguish stable contracts from adapter-specific payloads.

## Artifact envelopes

Current artifact envelopes use `schemaVersion: "agentswarm.artifact.v1"`.

Envelope fields are stable at the MCP boundary:

- `kind` identifies transcript, trace, diff, command log, raw event export, or
  provider payload.
- `sourceKind` records the tool or adapter surface that produced the artifact.
- `target` records the alias or runtime handle used for lookup.
- `schemaVersion` marks the envelope contract.
- `rawPayload` tells callers whether explicit raw access is required.

Tools should return envelope metadata by default and avoid inlining large
transcripts, provider payloads, or raw events unless the caller explicitly asks
for them.

## Event log records

The default event store is JSONL-backed. Each valid record is one normalized
event. Malformed records are skipped during replay so one corrupt line does not
hide later valid events.

Event consumers should treat these fields as the compatibility boundary:

- event ID or cursor
- target alias or runtime handle
- harness
- event kind
- timestamp
- compact summary
- artifact references
- raw fallback shape summary when `includeRaw` is not set

Provider-specific raw data is not stable and must not be required for normal
operator flows.

## Cursor state

Registry-backed cursor state stores observation progress in binding options.
The shared shape is `options.cursor`.

Cursor state may include:

- last turn ID
- last message ID
- unread-event cursor key
- transcript or trace checkpoint
- harness-specific handle metadata

Consumers should update cursors through AgentSwarm tools rather than editing
registry files directly.

## Registry records

Registry identities, bindings, and tombstones are local compatibility records.
They are stable enough for MCP discovery and restart/resume, but the long-term
roadmap still moves toward a redb/DHT-backed registry boundary.

Important compatibility rules:

- aliases are role/profile names, not provider names
- bindings connect aliases to harness runtime IDs
- tombstones block legacy state from recreating deleted aliases
- liveness is probe-derived and can be stale between checks
- raw harness state is migration input, not the source of truth for new tools

## Versioning rules

When changing a schema:

- add a new `schemaVersion` before making incompatible field changes
- preserve old readers until migration is explicit
- keep compact defaults redacted
- require `includeRaw` for provider payloads and raw event exports
- add conformance or MCP regression coverage for new stable fields
- document migration and retention behavior in release evidence
