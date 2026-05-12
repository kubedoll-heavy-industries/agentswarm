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

This exposes:

- `agents.*` tools (Codex app-server orchestration)
- `opencode.*` tools (OpenCode orchestration)

Legacy command still exists for compatibility:

```bash
agentswarm mcp codex-app-server
```

...but it forwards to the same implementation as `serve` and is deprecated.

For MCP clients, point them to the `agentswarm mcp serve` process you keep
running for the full shared handle model.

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

## 7) Local conventions to follow in this repo

- Keep config updates in source control as examples.
- Keep generated local runtime state (e.g., `.agentswarm/`) out of commits.
- Use explicit config options rather than shell aliases when onboarding agents
  repeatedly.
