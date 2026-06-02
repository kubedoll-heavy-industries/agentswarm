---
title: MCP Entrypoint
draft: false
---

Use a single shared command for MCP tooling:

```bash
agentswarm mcp serve
```

MCP client config should use that command directly as one shared server block,
for example `command: "agentswarm"` with `args: ["mcp", "serve"]`. Do not
create separate per-harness MCP server blocks for Codex or OpenCode.

Restart the MCP client after rebuilding or reinstalling `agentswarm`. MCP
clients cache tool schemas from the running server process, so newly added tools
will not appear until the server is restarted.

### Client config examples

Use the same command everywhere. Only the wrapper syntax changes by client.

Codex TOML:

```toml
[mcp_servers.agentswarm]
command = "agentswarm"
args = ["mcp", "serve"]
```

Claude Desktop JSON:

```json
{
  "mcpServers": {
    "agentswarm": {
      "command": "agentswarm",
      "args": ["mcp", "serve"]
    }
  }
}
```

Repository-local `.mcp.json`:

```json
{
  "mcpServers": {
    "agentswarm": {
      "command": "agentswarm",
      "args": ["mcp", "serve"]
    }
  }
}
```

OpenCode-style MCP config:

```json
{
  "mcp": {
    "agentswarm": {
      "type": "local",
      "command": ["agentswarm", "mcp", "serve"],
      "enabled": true
    }
  }
}
```

Common mistakes:

- defining separate `agents`, `opencode`, or `codex` MCP server blocks
- pointing at a stale build artifact instead of the installed binary on `PATH`
- rebuilding the binary but leaving the old MCP server process running
- adding `mcp serve` as a single shell string in clients that expect an argv
  array

### Why this command

The command starts one unified MCP server surface for this repo’s current workflows:

- `agentswarm.*` tools for the harness-neutral operator path
- `agents.*` tools for legacy Codex app-server orchestration
- `opencode.*` tools for legacy OpenCode orchestration

That single endpoint avoids per-harness branching at the client level.

### Operational contract

- Keep the server process running for local orchestration.
- Use stable aliases instead of ephemeral runtime identifiers in agent workflows.
- Prefer `agentswarm.*` tools for new workflows:
  - `agentswarm.list`
  - `agentswarm.delegate`
  - `agentswarm.wait`
  - `agentswarm.steer`
  - `agentswarm.status`
  - `agentswarm.batchStatus`
  - `agentswarm.transcript`
  - `agentswarm.trace`
  - `agentswarm.artifacts`
  - `agentswarm.batchArtifacts`
  - `agentswarm.diff`
  - `agentswarm.events`
  - `agentswarm.conformance`
- `agentswarm.*` defaults to OpenCode for delegation and inspection. Pass
  `harness: "codex_app_server"` when targeting Codex app-server workers.
- When an alias is already present in the registry, unified inspection tools
  resolve the stored runtime binding first and use that binding's external
  runtime ID. This prevents Codex-bound aliases from accidentally falling
  through to OpenCode just because `harness` was omitted.
- `agentswarm.delegate` follows the same registry-first rule for existing
  aliases, then falls back to the OpenCode default for new aliases.
- `agentswarm.steer` is the Codex app-server continuation path for an active
  turn. It resolves the persistent alias to the stored Codex thread and uses
  `turnId` or the registry cursor's last turn ID as `expectedTurnId`.
- For delegation, `name` is the create/reuse alias. An explicit `target` is
  strict: it must resolve to an existing registry binding or raw runtime ID, so
  a typoed target cannot silently create a new persistent worker.
- The MCP request handler has direct test coverage for advertising
  `initialize`, advertising `agentswarm.*` tools, and serving
  `agentswarm.list` without depending on a foreground stdio smoke process.
- Treat `agents.*` as the Codex app-server harness surface. It needs a persisted
  Codex app-server state file and socket-backed thread binding before other
  agents can discover or message that Codex team through AgentSwarm.
- Treat `opencode.*` as the OpenCode harness surface. OpenCode workers can be
  discoverable while Codex app-server state is still uninitialized.
- Request details only when needed:
  - compact output by default for normal operator use
  - full/payload detail with the explicit flags available on individual tool calls
- `agentswarm.diff` exposes stable OpenCode diffs and partial Codex
  app-server diff/file-change projections from thread state. Follow the
  conformance matrix when describing Codex artifact support.

### Compatibility alias (transition only)

```bash
agentswarm mcp codex-app-server
```

This command still exists for compatibility and forwards to the same implementation
currently, but it is deprecated. New workflows should keep one MCP server block
for `agentswarm mcp serve` and avoid per-harness configuration.

## Known behavior

- MCP tools are handle-first: operations return or stream durable handles first.
- Transcript/trace/diff are separate inspection calls to keep interactive sessions
  readable.
- `agentswarm.list` is the preferred discovery call. It reads the registry and
  local persisted harness state.
- Registry binding summaries always include `bindingLiveness`. OpenCode
  bindings can report live/stale/unverified; harnesses without a liveness probe
  report `unverified` with `liveness_unsupported`.
- `agentswarm.conformance` returns the same machine-readable harness capability
  matrix as `agentswarm conformance`, so agents can check stable/partial/live
  support without shell access.
- `agents.list` returning no agents means the Codex app-server state is not
  initialized yet; it is not an MCP server startup failure.
- Some providers can emit reasoning without visible assistant text. Use
  `opencode.trace` or `opencode.transcript` with reasoning enabled when a run
  completed but appears blank.
- If `opencode serve` auto-start fails, start it manually with logs while
  diagnosing:

  ```bash
  nohup opencode serve --hostname 127.0.0.1 --port 4096 --print-logs \
    >/tmp/agentswarm-opencode-serve.log 2>&1 &
  ```

  Then confirm `curl -m 2 -fsS http://127.0.0.1:4096/global/health`.

## Current limitations

- Discovery is local persisted state today. `agents.list` reads and may
  self-heal registry state across harnesses, while harness-specific views such
  as `opencode.list` read their persisted harness state.
- `agents.list` is a registry discovery view, not a Codex-only sendability
  guarantee. New registry bindings report `agentswarm.delegate` as the preferred
  messaging tool. Legacy harness-specific send/delegate tools remain available.
- MCP-created OpenCode delegates and Codex app-server workers write registry
  bindings when possible, so durable profiles stay discoverable across harnesses.
- Message-back is handle-first polling today, not async push. Use
  `agents.wait`, `agents.catchup`, `agents.transcript`, `agents.trace`, or the
  OpenCode equivalents to observe replies.
- Compact single and batch status are exposed through `agentswarm.status` and
  `agentswarm.batchStatus`; compact artifact replay is exposed through
  `agentswarm.batchArtifacts` on current MCP servers. Status calls refresh the
  selected registry binding's `lastActive` timestamp. If the tools are missing,
  restart the MCP client so it reloads the server schema.
- Runtime adapters expose a normalized event bus and bounded event store.
  OpenCode and Codex emit lifecycle events; OpenCode also normalizes SSE
  message/status events. Codex approval, permission, user-input, and
  dynamic-tool notifications are surfaced as permission-request events instead
  of silent waits. Artifact refs project into a versioned envelope with
  stable categories for transcript, trace, diff, command log, raw event export,
  and provider payload. Raw event exports and provider payload envelopes are
  marked as raw payloads so consumers can gate or redact adapter-specific data
  conservatively. The runtime store can be configured with JSONL persistence
  for replay, and adapter `run` commands default to
  `.agentswarm/events.jsonl`. Use `agentswarm.events` to replay normalized
  events from that JSONL log by registry alias or raw `agent_*` ID. Alias-shaped
  misses fail with a registration error. Raw fallback payloads require
  `includeRaw: true`; without raw access, RawFallback entries keep only a
  bounded shape summary such as value type, event type, and top-level keys.
  Registry-backed `agentswarm.delegate` and
  `agentswarm.wait` calls append lifecycle events to the MCP event log.
  Append failures are sidecar warnings rather than delegate/wait failures.
  Malformed JSONL records are skipped during replay so one corrupt line does not
  hide valid events. Replay `limit` keeps only the latest matching events while
  scanning the log.
- Long waits should be polled. MCP wait tools default to short waits and cap
  individual waits at 300 seconds.
- Network peer discovery over libp2p/DHT is roadmap work and is not implied by
  MCP local discovery yet.
