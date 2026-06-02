---
title: Cloudflare Deployment
draft: false
---

AgentSwarm docs are a static Astro/Starlight site and can deploy to Cloudflare
Pages without adding runtime dependencies to the repository.

## Recommended Pages settings

Use Cloudflare Pages Git integration first. It avoids adding `wrangler` to the
docs dependency graph during incubation.

- Root directory: `docs`
- Build command: `pnpm run build:check`
- Build output directory: `dist`
- Node version: use the version provisioned by the Pages build image unless a
  repository-level runtime pin is added later.

The Astro site URL is configured as:

```text
https://agentswarm.pages.dev
```

If the production hostname changes, update `site` in `docs/astro.config.mjs`
before release so canonical URLs and sitemap output match the deployed site.

## Required preflight checks

Run from the repository root:

```bash
(cd docs && pnpm run build:check)
bash .github/scripts/check-supply-chain-policy.sh
```

The docs build must emit:

- static output mode
- `dist/` as the output directory
- `sitemap-index.xml`
- all asserted Starlight routes

## Supply-chain rules

Do not use these shortcuts in CI or deployment docs:

- `npm install`
- `npx wrangler`
- `pnpm dlx wrangler`
- curl-to-shell installers
- unpinned third-party GitHub Actions

If a future deploy workflow needs Wrangler, add it deliberately:

```bash
cd docs
pnpm add -D wrangler --lockfile-only --ignore-scripts
```

Then review the lockfile, keep `minimumReleaseAge` and `blockExoticSubdeps`
enabled, and only run a full install after the lockfile diff is understood.

## Deployment evidence

Attach or cite these artifacts with release notes:

- `agentswarm conformance --release`
- `(cd docs && pnpm run build:check)`
- `bash .github/scripts/check-supply-chain-policy.sh`
- Cloudflare Pages build URL or deployment ID
- deployed docs URL

The Pages build should be treated as documentation release evidence, not as a
replacement for Rust, MCP, node, or two-node smoke gates.
