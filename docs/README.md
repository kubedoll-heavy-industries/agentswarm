# AgentSwarm Docs

This is a Starlight docs workspace for Operator and harness docs.

- Start locally:

```bash
cd docs
pnpm install --frozen-lockfile
pnpm run dev
```

- Build static output:

```bash
cd docs
pnpm run build
```

- Preview production output:

```bash
cd docs
pnpm run preview
```

Deployment target is Cloudflare Pages. When incubating is complete, this directory
can be connected to a Cloudflare Pages project and built from the `docs/` output
pipeline (`pnpm run build`).

Dependency installs use pnpm supply-chain guards in `pnpm-workspace.yaml`:

- `minimumReleaseAge: 10080` keeps newly published versions out for seven days.
- `blockExoticSubdeps: true` blocks transitive Git/tarball dependencies.
- `strictDepBuilds: true` and `allowBuilds` keep dependency install scripts explicit.
