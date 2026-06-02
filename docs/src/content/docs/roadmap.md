---
title: Roadmap Snapshot
draft: false
---

This is a condensed view of `ROADMAP.md` with practical sequencing.

## Current milestone: Distributed reliability

- Q3 closed the local MCP/registry control plane.
- Persistent role aliases, compact event/artifact replay, abort/steer/retry,
  and bounded node/two-node smokes are in place.
- Q4 closeout focuses on registry durability, remote delegation semantics,
  harness parity boundaries, and operator/agent UX evidence before moving to the
  next major P2P and workflow execution milestones.

## Next priority: Q4 closeout review and Q5 planning

1. Confirm Q4 closeout evidence records are complete and archived.
2. Capture quarter handoff notes and Q5 milestone criteria (graph execution
   + distributed observability).

## Track H: Harness-Orchestration Execution

- Stabilize adapter contracts for spawn/send/wait/terminate.
- Keep OpenCode as the high-fidelity reference adapter.
- Expand Codex/Codex-app orchestration parity with persistent handles.
- Add adapter conformance checks and ignored live smoke flows.

## Harness capability matrix

The runtime exposes a machine-readable capability report via
`agentswarm_runtime::conformance::harness_capability_matrix()`. Operators can
print the same report with:

```bash
agentswarm conformance
```

Treat this as the source of truth for release notes until live conformance
reports are generated.

| Harness | Lifecycle | Wait | Events | Artifacts | Interrupt | Live smoke |
| --- | --- | --- | --- | --- | --- | --- |
| Fake | stable | stable | stable | stable | stable | stable |
| OpenCode | stable | stable | stable | stable | stable | live-only |
| Codex app-server | stable | stable | stable | partial | stable | live-only |
| Pi RPC | partial | partial | partial | partial | partial | live-only |
| Claude SDK | partial | partial | partial | partial | partial | live-only |

`partial` means the adapter implements the contract but still needs stronger
fixture/live coverage before release notes should call it fully supported.
`live-only` means the capability requires an installed external harness.
`unsupported` means callers should expect an explicit unsupported capability
boundary rather than a silent success path. The current matrix has no
unsupported artifact rows: Pi and Claude SDK expose adapter-specific artifacts,
but they remain `partial` until stronger fixture/live coverage exists.

## Milestones 2–5

- Milestone 2: graph execution and checkpointing
- Milestone 3: P2P task delegation with UCAN enforcement
- Milestone 4: HTTP bridge and MCP/A2A interop
- Milestone 5: production observability and hardening

## Execution order

Q4 prioritizes distributed reliability while keeping capability claims tied to
current evidence:

`Q3 release packaging -> registry durability -> remote delegation MVP -> harness parity -> operator/agent UX`

See [Q4 roadmap](./q4-roadmap/) for the current execution plan. The
[Q3 roadmap archive](./quarter-roadmap/) records the completed local
control-plane hardening program. Use the [release checklist](./release-checklist/)
for release-readiness reviews and handoffs.
