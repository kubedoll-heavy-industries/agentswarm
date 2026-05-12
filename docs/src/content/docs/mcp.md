---
title: MCP Entrypoint
---

Use a single shared command for MCP tooling:

```bash
agentswarm mcp serve
```

### Why this command

The command starts one unified MCP server surface for this repo’s current workflows:

- `agents.*` tools for Codex app-server orchestration
- `opencode.*` tools for OpenCode orchestration

That single endpoint avoids per-harness branching at the client level.

### Operational contract

- Keep the server process running for local orchestration.
- Use stable aliases instead of ephemeral runtime identifiers in agent workflows.
- Request details only when needed:
  - compact output by default for normal operator use
  - full/payload detail with the explicit flags available on individual tool calls

### Legacy path

```bash
agentswarm mcp codex-app-server
```

The command still exists for compatibility and forwards to the same implementation
currently.

## Known behavior

- MCP tools are handle-first: operations return or stream durable handles first.
- Transcript/trace/diff are separate inspection calls to keep interactive sessions
  readable.
