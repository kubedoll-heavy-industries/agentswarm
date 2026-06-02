---
title: Agent Registry
draft: false
---

The registry persists stable agent identities and per-harness bindings.

## Core commands

- `agentswarm agent list` — list aliases currently registered in the local registry
- `agentswarm agent show <alias>` — print identity plus bindings
- `agentswarm agent register ...` — create an alias and first binding
- `agentswarm agent bind ...` — add an additional harness binding
- `agentswarm agent unbind ...` — remove one binding
- `agentswarm agent unregister ...` — remove alias and all bindings
- `agentswarm agent repair <alias> --dry-run` — preview binding repair actions
  without mutating registry state

## Recommended operating pattern

1. Register an alias first so all tooling can target the same logical identity.
2. Bind each harness session model (`codex`, `opencode`, etc.) as separate runtime bindings.
3. Reuse aliases for recurring workflows.

MCP-created OpenCode delegates and Codex app-server workers write their resulting
bindings back to the registry when possible. The harness JSON files remain local
compatibility state; the registry is the discovery surface operators should use
for durable profiles.

Agent DIDs are unique in the registry. Reusing a DID under a second alias is a
configuration error unless a future explicit override is added.

## Cleanup

Agents are not auto-pruned. Remove entries explicitly when a workflow is retired.

Unregistering an alias writes a tombstone. Automatic legacy migration skips
tombstoned aliases so stale harness JSON cannot silently recreate a retired
role. Re-register the alias intentionally only when the role should return.

## Repair previews

Use repair preview before editing registry state:

```bash
agentswarm agent repair runtime-implementer --dry-run
```

The preview reports proposed actions and `mutated: false`. Q4.1 only supports
non-mutating previews; destructive repair requires future explicit flags.
