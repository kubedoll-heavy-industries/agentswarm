---
title: Registry Durability
draft: false
---

The registry is the source of truth for persistent AgentSwarm role aliases,
agent identities, policies, runtime bindings, tombstones, and binding options.
Harness JSON files are compatibility state; they should not be treated as the
durable operator model.

## Current state

The local registry stores:

- stable aliases for persistent repository roles
- DID-backed `AgentIdentity` records
- zero or more runtime bindings per alias
- tombstones for explicitly unregistered aliases
- binding options such as cursors and liveness metadata

The current implementation uses a sled-backed store under `.agentswarm/`.
Event and artifact history use bounded JSONL-backed stores. Q4 keeps these
interfaces stable while designing the redb/DHT-backed registry migration.

## Q4 target

Move toward durable registry semantics that survive process restarts, state
repair, and remote discovery without requiring local harness JSON files as the
source of truth.

## Invariants

- Alias names identify persistent roles, not model vendors.
- Tombstones prevent automatic legacy migration from resurrecting deleted
  aliases.
- Runtime handles are disposable harness IDs.
- DID identity is the durable agent identity boundary.
- Binding options may contain cursors and liveness metadata, but not secrets.
- A binding's `agentId` and `agentDid` should match the owning registry record.

## Conflict semantics

- Same alias and same DID: update binding metadata only when the policy and
  command path explicitly allow it.
- Same alias and different DID: fail closed and require explicit operator
  repair.
- Same DID and different alias: fail closed unless a future role-rename command
  records that transition.
- Tombstoned alias from legacy state: skip migration instead of silently
  recreating the alias.

## Repair workflow

Use preview mode first:

```bash
agentswarm agent repair runtime-implementer --dry-run
```

Dry-run repair reports proposed actions and does not mutate registry state. Q4.1
keeps destructive repair behind future explicit flags so operators can inspect
the plan before any state change.

## Migration boundary

Local sled and JSONL stores remain the current implementation. redb/DHT-backed
registry persistence is Q4 design work and must preserve the invariants above.

