---
title: Usage Guide
draft: false
---

This page covers the local operator workflow used by the project.

## 1) Start an agent identity

Create a new local agent config and DID key:

```bash
agentswarm init code-reviewer --provider anthropic --model claude-sonnet-4
```

This writes `agent.toml` in the current directory and writes the initial key to
the configured key backend. On macOS, `agentswarm init` defaults to the OS
keychain. Use `--key-backend file` only when you intentionally need local
protobuf key bytes at `keys/did.pem`.

Start the node later with:

```bash
agentswarm run --config agent.toml
```

Show identity details:

```bash
agentswarm identity --config agent.toml
```

## 2) MCP entrypoint

The unified MCP entrypoint is:

```bash
agentswarm mcp serve
```

This exposes:

- `agentswarm.*` tools for the preferred unified operator workflow
- `agents.*` tools for legacy Codex app-server state and thread workflow
- `opencode.*` tools for legacy OpenCode persisted workers

Use `agentswarm.list`, `agentswarm.delegate`, `agentswarm.wait`,
`agentswarm.status`, `agentswarm.abort`, `agentswarm.steer`,
`agentswarm.retry`, `agentswarm.transcript`, `agentswarm.trace`,
`agentswarm.artifacts`, `agentswarm.batchArtifacts`, `agentswarm.events`, and
`agentswarm.diff` for new MCP workflows. These tools default to OpenCode where
that makes sense; pass `harness: "codex_app_server"` when targeting Codex
app-server workers.

Transcript and trace responses include an `artifactEnvelope` descriptor with a
stable artifact `kind`, harness `sourceKind`, `targetId`, and `schemaVersion`.
Use that descriptor before relying on harness-specific response fields.

Compatibility alias (deprecated):

```bash
agentswarm mcp codex-app-server
```

That command is deprecated and should be treated as an alias in transition. New
MCP client wiring should use `agentswarm mcp serve` only.

## 3) OpenCode workflow

```bash
agentswarm opencode start --name coder
agentswarm opencode send --name coder --message "Review this patch"
agentswarm opencode status --name coder
```

Preferred usage is handle-first:

- create or reuse a worker alias
- send work and monitor handles
- inspect transcript or wait only when needed

## 4) Codex workflow

```bash
agentswarm codex-app-server serve --sock /tmp/codex.sock
agentswarm codex-app-server start --sock /tmp/codex.sock --title "Roadmap review"
agentswarm codex-app-server send --thread-id <thread_id> --message "Summarize milestones"
```

MCP equivalents remain aligned with the same handle-first state model.

For a live message-back smoke against the installed Codex app-server adapter:

```bash
agentswarm codex-app-server run smoke-team \
  --worker smoke-worker \
  --prompt "Reply with ok" \
  --wait-ms 300000 \
  --artifacts \
  --event-log .agentswarm/codex-smoke-events.jsonl
```

This should create a team, spawn a worker, send a turn, wait for completion, and
return artifacts/events. Treat model-provider failures as environment failures,
not as proof that AgentSwarm message-back works.

Codex persistence requires a long-running socket-backed app-server when you want
resumable workers or message-back through `agents.*`. Without that persisted
state, `agents.list` may be empty even though the unified MCP server is running.
When Codex MCP tools fail, check `error.data.category`; AgentSwarm classifies
common recovery cases such as missing binaries, missing state, missing sockets,
and non-resumable workers.

## 5) Current MCP limitations

- `agents.list` and `opencode.list` are local persisted state views, not network
  peer discovery.
- Message-back is polling-based today. Use wait, catchup, transcript, trace, and
  diff tools to observe agent replies.
- Wait calls are capped at 300 seconds per call; poll repeatedly for longer
  work.

## 6) Local conventions

- Keep examples and configs in source control; keep generated local state out of
  git (`.agentswarm/`, local key files unless intentionally committed for tests).
- Prefer explicit config flags over shell aliases when onboarding repeatedly.
