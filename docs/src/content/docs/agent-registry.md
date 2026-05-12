---
title: Agent Registry
---

The registry persists stable agent identities and per-harness bindings.

## Core commands

- `agentswarm agent list` — list aliases currently registered in the local registry
- `agentswarm agent show <alias>` — print identity plus bindings
- `agentswarm agent register ...` — create an alias and first binding
- `agentswarm agent bind ...` — add an additional harness binding
- `agentswarm agent unbind ...` — remove one binding
- `agentswarm agent unregister ...` — remove alias and all bindings

## Recommended operating pattern

1. Register an alias first so all tooling can target the same logical identity.
2. Bind each harness session model (`codex`, `opencode`, etc.) as separate runtime bindings.
3. Reuse aliases for recurring workflows.

## Cleanup

Agents are not auto-pruned. Remove entries explicitly when a workflow is retired.
