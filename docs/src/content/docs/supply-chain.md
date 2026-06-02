---
title: Supply-Chain Guardrails
draft: false
---

AgentSwarm treats package installation as a privileged operation. Agents should
not add ad hoc npm, npx, pnpm dlx, or lifecycle-script paths while working in
this repository.

## Required docs dependency flow

Run docs dependency work from `docs/` only:

```bash
pnpm install --lockfile-only --ignore-scripts \
  --config.minimum-release-age=10080 \
  --config.block-exotic-subdeps=true

pnpm install --frozen-lockfile --ignore-scripts \
  --config.minimum-release-age=10080 \
  --config.block-exotic-subdeps=true
```

Build with route verification:

```bash
pnpm \
  --config.minimum-release-age=10080 \
  --config.block-exotic-subdeps=true \
  run build:check
```

The route check is intentional. A Starlight build that exits `0` but emits only
the shell page is not a valid docs build.

## CI policy

The docs workflow enforces:

- no `pull_request_target` workflows
- no workflow use of `npx`, `pnpx`, `pnpm dlx`, or `npm install`
- pinned docs package manager: `pnpm@10.26.0`
- required docs `.npmrc` guardrails:
  `engine-strict`, `package-manager-strict`, `minimumReleaseAge`, and
  `blockExoticSubdeps`
- install with `--frozen-lockfile --ignore-scripts`
- Starlight route verification after build

The Rust supply-chain workflow enforces:

- repo-local `.cargo/audit.toml` and `deny.toml`
- pinned `cargo-audit 0.22.1` installation with `--locked`
- pinned `cargo-deny 0.19.6` installation with `--locked`
- `cargo audit --config .cargo/audit.toml`
- `cargo deny --config deny.toml check advisories bans licenses sources`

Before changing Rust dependencies or release evidence, run:

```bash
bash .github/scripts/check-rust-supply-chain-policy.sh
```

## Socket

Prefer the Socket GitHub app or an organization-managed Socket CI integration
over agent-authored package installs. If the Socket CLI is already installed in
a trusted runner image, scan the docs manifest and lockfile with:

```bash
socket scan create --repo=agentswarm --branch=<branch> docs/package.json docs/pnpm-lock.yaml
```

Do not add `npx socket` or `pnpm dlx socket` to this repository's workflows.

## Aikido Safe Chain

Aikido Safe Chain can add install-time protection for npm, yarn, pnpm, npx,
pnpx, pip, uv, and poetry. Use it from a trusted local or CI image where the
toolchain has been preinstalled or explicitly approved by an operator.

Verify the wrapper before dependency work:

```bash
pnpm safe-chain-verify
```

Do not add an unconditional curl-to-installer bootstrap to pull-request CI.
That would move trust to a live network download during the exact path we are
trying to harden.

## Agent defaults

- Ask before changing dependency manifests.
- Keep lifecycle scripts disabled unless a specific build step is reviewed.
- Treat lockfile churn as security-relevant, not formatting noise.
- Prefer repository-local scripts over downloading executables in CI.
- For docs-only edits, do not install packages. Use the existing lockfile and
  run `pnpm run build:check` from `docs/`.
- If a docs dependency change is actually required, use the required docs
  dependency flow above and run the repository policy check before handing off:

  ```bash
  bash .github/scripts/check-supply-chain-policy.sh
  bash .github/scripts/check-rust-supply-chain-policy.sh
  ```
