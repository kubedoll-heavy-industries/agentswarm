# AgentSwarm Usage Guide

This guide is for operators who want to run Agentswarm locally, onboard agents,
and use the MCP surface for persistent sub-agent workflows.

## 1) Start a node identity

Create a new agent config and DID key:

```bash
agentswarm init --name code-reviewer --provider anthropic --model claude-sonnet-4
```

This writes `agent.toml` in the current directory and stores the initial DID key at:

```text
./keys/did.pem
```

Start the node:

```bash
agentswarm run --config agent.toml
```

Run a bounded local readiness check without starting the foreground node:

```bash
agentswarm run --check --config agent.toml
```

Show the current identity:

```bash
agentswarm identity --config agent.toml
```

## 2) Key storage modes

`storage.key_backend` controls where DID keys are persisted.

- `file` (default): keys are written as protobuf bytes to `storage.key_path`
  (or default `keys/did.pem`).
- `keychain`: keys are written to OS keyring/keychain and loaded by service/account.

Example `agent.toml` with file backend:

```toml
[agent]
name = "code-reviewer"
description = "Rust code review specialist"

[storage]
key_backend = "file"
key_path = "keys/did.pem"
```

Example `agent.toml` with keychain backend:

```toml
[agent]
name = "code-reviewer"
description = "Rust code review specialist"

[storage]
key_backend = "keychain"
keychain_service = "agentswarm"
keychain_account = "agentswarm-node.code-reviewer"
```

Note:
- `keychain` mode currently stores the protobuf key material directly in the key
  backend as hex text.
- Existing agents can remain on file-backed keys; default is still file mode for
  compatibility.

## 3) MCP entrypoint

Use the unified MCP server command:

```bash
agentswarm mcp serve
```

MCP client config should point to that exact entrypoint as one shared server:
`command = "agentswarm"` with args equivalent to `["mcp", "serve"]`. Do not
split the config into per-harness MCP blocks.

This exposes:

- `agentswarm.*` tools (preferred unified operator surface)
- `agents.*` tools (legacy Codex app-server orchestration)
- `opencode.*` tools (legacy OpenCode orchestration)

Legacy command still exists for compatibility:

```bash
agentswarm mcp codex-app-server
```

...but it forwards to the same implementation as `serve` and is deprecated.

For MCP clients, point them to the `agentswarm mcp serve` process you keep
running for the full shared handle model.

Use `agentswarm.*` for new workflows:

- `agentswarm.list` for registry-backed discovery
- `agentswarm.delegate` to create/reuse a persistent worker and send work
- `agentswarm.wait`, `agentswarm.transcript`, `agentswarm.trace`, and
  `agentswarm.diff` for observation/artifacts
- `agentswarm.events` to replay normalized runtime events from the JSONL event log
- `agentswarm.conformance` to inspect the machine-readable harness capability matrix

For `agentswarm.delegate`, use `name` as the create/reuse alias. If you pass
`target`, it must be an existing registry binding or a raw runtime ID; typoed
targets fail instead of creating phantom workers.

`agentswarm.*` defaults to OpenCode. Pass `harness: "codex_app_server"` when a
Codex app-server worker is the intended target.

`agents.*` and `opencode.*` remain available for compatibility, but they are
legacy harness-specific surfaces:

- `agents.*` uses persisted Codex app-server state. If `agents.list` reports no
  persisted Codex state, initialize a socket-backed Codex app-server session
  before expecting other agents to discover or message that Codex team.
- `opencode.*` uses persisted OpenCode state and can show OpenCode workers even
  when the Codex app-server surface has not been initialized.

## 4) Agent registry and persistence

The registry stores stable agent identities and runtime bindings by harness.
Use explicit commands for lifecycle operations:

- `agentswarm agent list` — inspect registered aliases
- `agentswarm agent show <alias>` — inspect one identity and bindings
- `agentswarm agent register ...` — add alias + first binding
- `agentswarm agent bind ...` — add harness binding
- `agentswarm agent unbind ...` — remove a binding
- `agentswarm agent unregister ...` — remove the agent entirely

Agents are not auto-pruned. Unregister explicitly when you want cleanup.

## 5) Persistent OpenCode workflow example

```bash
agentswarm opencode start --name coder
agentswarm opencode send --name coder --message "Review this patch"
agentswarm opencode status --name coder
```

For delegated use inside MCP tools, prefer handle-first flows:

- create/reuse alias first
- stream only the handle immediately
- inspect `transcript`, `trace`, and `wait` when needed

## 6) Persisted Codex workflow example

```bash
agentswarm codex-app-server serve --sock /tmp/codex.sock
agentswarm codex-app-server start --sock /tmp/codex.sock --title "Roadmap review"
agentswarm codex-app-server send --thread-id <thread_id> --message "Summarize milestones"
```

MCP equivalents (`agents.*`) follow the same state/handle model.

If the MCP server is already running but `agents.list` is empty, that means the
Codex app-server harness has not been initialized for this workspace. It does
not mean `agentswarm mcp serve` failed.

Codex persistence requires a long-running socket-backed app-server when you want
resumable workers or message-back through `agents.*`.

Current MCP limitations:

- `agents.list` and `opencode.list` are local persisted state views, not network
  peer discovery.
- Registry binding summaries include `bindingLiveness` for every harness.
  OpenCode can report live/stale/unverified; harnesses without liveness probes
  report `unverified` with `liveness_unsupported`.
- Message-back is polling-based today. Use wait, catchup, transcript, trace, and
  diff tools to observe agent replies.
- The runtime has a normalized event bus and bounded event store. Event stores
  can be JSONL-backed for replay. Adapter `run` commands default to
  `.agentswarm/events.jsonl`; `agentswarm.events` replays that log by alias or
  raw agent ID. Artifact envelopes mark raw event exports and provider payloads
  as raw payloads so consumers can redact adapter-specific data conservatively.
  Codex approval, permission, user-input, and dynamic-tool notifications are
  surfaced as permission-request events instead of silent waits.
  Redacted RawFallback events keep only a bounded shape summary unless
  `includeRaw` is set. MCP transcript and trace tools still use harness APIs by
  default.
- Wait calls are capped at 300 seconds per call; poll repeatedly for longer
  work.

## 7) Local conventions to follow in this repo

- Keep config updates in source control as examples.
- Keep generated local runtime state (e.g., `.agentswarm/`) out of commits.
- Use explicit config options rather than shell aliases when onboarding agents
  repeatedly.

## 8) Conformance report

Print the machine-readable harness capability matrix with:

```bash
agentswarm conformance
```

Include release smoke commands and known limitations with:

```bash
agentswarm conformance --release
```

Use this report when writing release notes so unsupported or live-only adapter
capabilities are not overclaimed.
