# Q4 Roadmap Execution Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Start Q4 by packaging the Q3 release state and hardening registry semantics for remote delegation work.

**Architecture:** Q4.1 is a documentation, registry, and conformance-hardening slice. Keep release evidence machine-readable through `agentswarm conformance --release`, keep registry state changes behind `agentswarm-registry`, and keep MCP behavior exposed through the unified `agentswarm.*` surface.

**Tech Stack:** Rust workspace, `agentswarm-registry`, `agentswarm-runtime`, unified MCP in `crates/agentswarm/src/main.rs`, Starlight docs under `docs/`, pnpm docs guardrails, cargo tests/clippy.

---

### Task 1: Q3 release packaging

**Files:**
- Modify: `docs/src/content/docs/release-checklist.md`
- Modify: `docs/src/content/docs/q3-release-evidence.md`
- Create: `docs/src/content/docs/q3-release-notes.md`
- Modify: `docs/astro.config.mjs`
- Modify: `docs/scripts/assert-starlight-routes.mjs`

- [ ] **Step 1: Draft release notes from machine-readable evidence**

Create `docs/src/content/docs/q3-release-notes.md` with sections for:

```markdown
---
title: Q3 Release Notes
draft: false
---

## Summary

Q3 stabilizes the local AgentSwarm control plane: unified MCP entrypoint,
persistent role aliases, compact event/artifact replay, abort/steer/retry
recovery, key/UCAN hardening, and bounded node/two-node readiness.

## Capability claims

Capability support is sourced from `agentswarm conformance --release`.

## Stable

- OpenCode lifecycle, wait, events, artifacts, and interrupt support.
- Codex app-server lifecycle, wait, events, and interrupt support.
- Fake harness lifecycle, wait, events, artifacts, interrupt, and live smoke.

## Partial

- Codex app-server artifacts.
- Pi RPC adapter capabilities.
- Claude SDK adapter capabilities.

## Live-only

- Installed external harness smokes for OpenCode, Codex app-server, Pi RPC, and
  Claude SDK.

## Non-goals

- Production multi-hop scheduling.
- Full Codex artifact parity.
- Broad artifact fanout.
- Fully distributed registry replacement.
```

- [ ] **Step 2: Add release notes to sidebar and route assertion**

Modify `docs/astro.config.mjs` Release & Policy sidebar to include:

```js
{ link: "/q3-release-notes/", label: "Q3 release notes" },
```

Modify `docs/scripts/assert-starlight-routes.mjs` to include:

```js
"q3-release-notes/index.html",
```

- [ ] **Step 3: Validate docs**

Run:

```bash
cd docs && pnpm run build:check
```

Expected: build completes and route assertion includes the new page.

### Task 2: Registry durability design

**Files:**
- Create: `docs/src/content/docs/registry-durability.md`
- Modify: `docs/astro.config.mjs`
- Modify: `docs/scripts/assert-starlight-routes.mjs`

- [ ] **Step 1: Define registry durability model**

Create `docs/src/content/docs/registry-durability.md` with:

```markdown
---
title: Registry Durability
draft: false
---

## Current state

The registry stores persistent aliases, identities, policies, runtime bindings,
tombstones, and binding options for local MCP and harness workflows.

## Q4 target

Move toward durable registry semantics that can survive process restarts,
state repair, and remote discovery without requiring local harness JSON files as
the source of truth.

## Invariants

- Alias names identify persistent roles, not model vendors.
- Tombstones prevent automatic legacy migration from resurrecting deleted
  aliases.
- Runtime handles are disposable harness IDs.
- DID identity is the durable agent identity boundary.
- Binding options may contain cursors and liveness metadata, but not secrets.

## Conflict semantics

- Same alias and same DID: update binding metadata if policy allows it.
- Same alias and different DID: fail closed and require explicit operator
  repair.
- Same DID and different alias: allow only when policy marks the alias as a
  role rename or secondary handle.

## Migration boundary

Local sled and JSONL stores remain the current implementation. redb/DHT-backed
registry persistence is Q4 design work and must preserve the invariants above.
```

- [ ] **Step 2: Add docs route**

Add the page under the Operating sidebar and route assertion:

```js
{ link: "/registry-durability/", label: "Registry durability" },
```

```js
"registry-durability/index.html",
```

- [ ] **Step 3: Validate docs**

Run:

```bash
cd docs && pnpm run build:check
```

Expected: build completes and route assertion includes the new page.

### Task 3: Registry conflict tests

**Files:**
- Modify: `crates/agentswarm-registry/src/store.rs`

- [ ] **Step 1: Add tests for alias conflict behavior**

Add tests covering:

```rust
// Register alias "runtime-implementer" with DID A.
// Attempt to register same alias with DID B.
// Expected: fail closed with a conflict-like registry error.
```

- [ ] **Step 2: Add tests for tombstone behavior**

Add tests covering:

```rust
// Register alias.
// Unregister alias.
// Attempt automatic legacy migration for same alias.
// Expected: tombstone prevents silent resurrection.
```

- [ ] **Step 3: Run registry tests**

Run:

```bash
cargo test -p agentswarm-registry
```

Expected: all registry tests pass.

### Task 4: Registry repair command design

**Files:**
- Modify: `crates/agentswarm/src/main.rs`
- Modify: `docs/src/content/docs/agent-registry.md`
- Modify: `docs/src/content/docs/troubleshooting.md`

- [ ] **Step 1: Add failing CLI test for registry repair preview**

Add a test that exercises a non-mutating repair preview path:

```rust
// Given a registry alias with stale binding metadata.
// When repair preview runs.
// Then output lists proposed repair actions without mutating registry state.
```

- [ ] **Step 2: Implement preview-only command**

Add an `agentswarm agent repair --dry-run` command that reports:

```json
{
  "alias": "runtime-implementer",
  "actions": [],
  "mutated": false
}
```

- [ ] **Step 3: Document repair workflow**

Document:

```bash
agentswarm agent repair runtime-implementer --dry-run
```

and state that destructive repair requires explicit future flags.

- [ ] **Step 4: Run focused validation**

Run:

```bash
cargo test -p agentswarm agent_repair
cargo clippy -p agentswarm --all-targets -- -D warnings
cd docs && pnpm run build:check
```

Expected: focused tests, clippy, and docs build pass.

### Task 5: Q4.1 release gate

**Files:**
- Modify: `docs/src/content/docs/q4-roadmap.md`
- Modify: `docs/src/content/docs/release-checklist.md`

- [ ] **Step 1: Add Q4.1 gate checklist**

Add a Q4.1 section requiring:

```markdown
- `agentswarm conformance --release`
- `cargo test -p agentswarm-registry`
- `cargo test -p agentswarm mcp_request_handler_serves_unified_list_tool_without_stdio`
- `cargo test -p agentswarm --test mcp_stdio_smoke`
- `cargo clippy -p agentswarm-registry -p agentswarm --all-targets -- -D warnings`
- `(cd docs && pnpm run build:check)`
- `bash .github/scripts/check-supply-chain-policy.sh`
- `bash .github/scripts/check-rust-supply-chain-policy.sh`
```

- [ ] **Step 2: Run Q4.1 gate**

Run each command from the checklist.

Expected: every command exits 0. Any live-only harness smoke remains optional
unless explicitly in scope for the target environment.

---

## Self-review

- Spec coverage: Q4.1 release packaging, registry durability, registry conflict semantics, repair workflow, and release gates are represented.
- Placeholder scan: no TBD/TODO placeholders remain.
- Type consistency: CLI examples use existing `agentswarm agent` namespace and reserve destructive repair for explicit future flags.

