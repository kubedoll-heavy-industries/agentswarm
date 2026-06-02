---
title: Concepts Glossary
draft: false
---

Use these terms consistently in operator docs, roadmap items, and agent
instructions.

## Agent identity

A stable local identity for an AgentSwarm participant. It includes the local
agent name, DID, peer ID, advertised capabilities, and storage/key backend.

## Alias

A human-readable registry name for a persistent role or worker, such as
`harness-specialist` or `docs-operator`. Operators should prefer role aliases
over vendor/model aliases so workflows survive model or provider changes.

## Artifact envelope

A normalized wrapper around harness output such as transcript, trace, diff,
command log, raw event export, or provider payload. Envelopes carry kind,
source, schema version, raw-payload flags, and provider-specific metadata
without forcing the MCP response to inline large or sensitive content.

## Binding

The registry record that connects an AgentSwarm alias to a harness runtime
handle. A binding records the harness, external runtime ID, liveness metadata,
cursor options, timestamps, and preferred inspection tools.

## Cursor

A resumable observation position for event replay, message handles, transcripts,
or traces. MCP tools expose cursors so agents can poll incrementally instead of
re-reading entire transcripts.

## Event

A normalized runtime observation such as lifecycle, message, permission request,
tool call, status update, artifact, or raw fallback. Events are persisted in the
JSONL event log by default and replayed through `agentswarm.events`.

## Handle-first response

An MCP response that returns durable handles and compact status before expensive
transcript or raw-payload expansion. Follow-up tools such as
`agentswarm.wait`, `agentswarm.transcript`, `agentswarm.trace`, and
`agentswarm.artifacts` inspect details when needed.

## Harness

An execution backend such as OpenCode, Codex app-server, Pi RPC, Claude SDK, or
the fake conformance harness. Harness selection belongs inside AgentSwarm tools,
not in separate MCP server blocks.

## Liveness

The current ability to reach or resume a runtime binding. AgentSwarm reports
states such as live, busy, stale, not found, and unverified so operators can
decide whether to wait, abort, retry, or repair local harness state.

## Persistent role

A long-lived alias/profile for a repository function, such as
`release-manager`, `security-reviewer`, or `runtime-implementer`. Persistent
roles should stay available across sessions instead of being recreated ad hoc.

## Raw payload

Provider- or harness-specific data that can be large, sensitive, unstable, or
not part of the normalized AgentSwarm contract. Raw payloads require explicit
`includeRaw` opt-in.

## Registry

The local source of truth for AgentSwarm aliases, identities, runtime bindings,
cursor metadata, and tombstones. MCP discovery reads the registry first, then
uses harness-specific state only for compatibility and migration.

## Runtime handle

A durable identifier for a harness object, such as an OpenCode session ID or
Codex thread/turn handle. Operators normally address aliases; handles are used
for diagnostics and recovery.

## Tombstone

A registry marker that prevents removed aliases from being silently recreated by
legacy harness-state migration. Tombstones are important when cleaning up stale
roles or bad bindings.

## UCAN scope

The capability and resource boundary encoded in a UCAN token. Q3 node smoke
proves unauthenticated, wrong-scope, expired, missing-task, read-only
cancellation, and invalid-state failures before accepting a scoped remote task.
