---
title: Role Profiles
draft: false
---

Role profiles define durable repository roles and bind them to one or more harness
sessions. Models and vendors are metadata, not durable identities.

## Canonical role profile template

Use a role name that describes repository responsibility:

- `runtime-implementer`
- `harness-specialist`
- `docs-operator`
- `conformance-reviewer`
- `security-reviewer`
- `release-manager`
- `ops-oncall`

### Profile format

Use this template when creating or refreshing persistent aliases:

```bash
agentswarm agent register \\
  --alias <role-name> \\
  --did <did:p2p:...> \\
  --harness opencode \\
  --model claude/claude-sonnet-4 \\
  --policy-file profiles/<role-name>.json
```

Attach extra harness bindings as the role acquires capabilities:

```bash
agentswarm agent bind <role-name> --harness codex_app_server --model "code-reviewer-v1"
agentswarm agent bind <role-name> --harness claude_sdk --model claude/opus-4
```

## Recommended role-to-workflow map

- `runtime-implementer` — local implementations, code review, and code changes.
- `harness-specialist` — adapter debugging, conformance smoke execution.
- `docs-operator` — documentation quality, onboarding clarity, and release notes.
- `conformance-reviewer` — conformance evidence collection and regression
  triage.
- `security-reviewer` — UCAN/key storage/retry safety and policy exceptions.
- `release-manager` — quarter close package, release checklist execution.
- `ops-oncall` — runbook execution and recovery decisions.

## Persistence and cleanup rules

- Keep aliases stable by role across sessions.
- Keep model/provider changes as binding updates, not alias renames.
- Use `agentswarm agent unregister` only for retired roles.
- Do not recreate retired aliases to force legacy harness migration to resurrect
  state.

## Role profile lifecycle checks

Before any quarter-close runbook, verify each active profile has:

- `agentswarm.list` entry
- at least one healthy binding in `agentswarm.status`
- successful `agentswarm.wait`/`agentswarm.batchStatus` completion signals over
  one short interval
- at least one `agentswarm.artifacts`/`agentswarm.batchArtifacts` replay when the
  role has completed work
