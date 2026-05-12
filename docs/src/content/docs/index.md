---
title: AgentSwarm Overview
---

AgentSwarm is an incubating Rust workspace for local multi-harness agent
orchestration with durable identities.

## What this project gives you today

- DID-backed identity and runtime bindings separated by layer.
- `agentswarm mcp serve` for the unified tool surface (Codex + OpenCode).
- Persistent harness workflows for both `agent` and `opencode` adapters.
- A local registry for reusable aliases and bindings across harnesses.
- A staging path toward libp2p/A2A network execution in later milestones.

## Quick start

```bash
agentswarm mcp serve
```

That starts the unified MCP server used by Codex and OpenCode tooling in this repo.

## Documentation sections

- [Usage guide](./usage/)
- [Key storage](./key-storage/)
- [MCP entrypoint](./mcp/)
- [Agent registry](./agent-registry/)
- [Roadmap snapshot](./roadmap/)

## Operational notes

This repository is still incubating. Local runtime state (for example `.agentswarm/`
and key files) is intentionally kept out of git.
