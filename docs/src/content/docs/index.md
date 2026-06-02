---
title: AgentSwarm Overview
draft: false
---

AgentSwarm is an incubating Rust workspace for local multi-harness agent
orchestration with durable identities.

## What this project gives you today

- DID-backed identity and runtime bindings separated by layer.
- `agentswarm mcp serve` for the unified tool surface (Codex + OpenCode).
- Persistent harness workflows for Codex app-server and OpenCode adapters.
- A local registry for reusable aliases and bindings across harnesses.
- A staging path toward libp2p/A2A network execution in later milestones.

## Quick start

```bash
agentswarm mcp serve
```

That starts the unified MCP server used by Codex and OpenCode tooling in this repo.

## Documentation sections

- [Usage guide](./usage/)
- [Agent operator guide](./agent-operator-guide/)
- [Key storage](./key-storage/)
- [MCP entrypoint](./mcp/)
- [Role profiles](./role-profiles/)
- [Agent registry](./agent-registry/)
- [Next quarter roadmap](./quarter-roadmap/)
- [Q4 roadmap](./q4-roadmap/)
- [Q4 release evidence](./q4-release-evidence/)
- [Q4 release notes](./q4-release-notes/)
- [Roadmap snapshot](./roadmap/)

## Operational notes

This repository is still incubating. Local runtime state (for example `.agentswarm/`
and key files) is intentionally kept out of git.
