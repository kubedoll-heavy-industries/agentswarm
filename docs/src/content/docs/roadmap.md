---
title: Roadmap Snapshot
---

This is a condensed view of `ROADMAP.md` with practical sequencing.

## Current milestone: Foundation

- Protocol and identity primitives are in place.
- libp2p and harness plumbing is progressing.
- OpenCode and Codex persisted orchestrations are the immediate focus.

## Next priority: Milestone 1 — Runnable Node

1. Finish `agentswarm init` + `agentswarm run` as a first runnable node.
2. Ship stable local configuration and logging bootstrap.
3. Keep key persistence and tool registry loading deterministic.

## Track H: Harness-Orchestration Execution

- Stabilize adapter contracts for spawn/send/wait/terminate.
- Keep OpenCode as the high-fidelity reference adapter.
- Expand Codex/Codex-app orchestration parity with persistent handles.
- Add adapter conformance checks and ignored live smoke flows.

## Milestones 2–5

- Milestone 2: graph execution and checkpointing
- Milestone 3: P2P task delegation with UCAN enforcement
- Milestone 4: HTTP bridge and MCP/A2A interop
- Milestone 5: production observability and hardening

## Execution order

`M1 -> M2 -> M3`, with selected M4 work allowed in parallel after M1.
