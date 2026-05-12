---
title: Usage Guide
---

This page covers the local operator workflow used by the project.

## 1) Start an agent identity

Create a new local agent config and DID key:

```bash
agentswarm init --name code-reviewer --provider anthropic --model claude-sonnet-4
```

This writes `agent.toml` in the current directory and writes the initial key to
`keys/did.pem` by default.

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

- `agents.*` tools for Codex app-server state and thread workflow
- `opencode.*` tools for OpenCode persisted workers

Legacy compatibility command:

```bash
agentswarm mcp codex-app-server
```

That command is deprecated and should be treated as an alias in transition.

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

## 5) Local conventions

- Keep examples and configs in source control; keep generated local state out of
  git (`.agentswarm/`, local key files unless intentionally committed for tests).
- Prefer explicit config flags over shell aliases when onboarding repeatedly.
