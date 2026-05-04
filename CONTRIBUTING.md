# Contributing

This project is currently private and incubating. Keep changes small,
source-backed, and aligned with the current harness-control-plane roadmap.

## Before Opening a PR

Run:

```bash
cargo fmt --all --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

For harness work, prefer focused fake-transport tests first. Live OpenCode,
Codex, Pi, or Claude smoke tests should be isolated, clearly documented, and
safe to skip in CI.

## Repository Hygiene

- Do not commit `.agentswarm/`, `.codex`, `.agents`, local harness state, PEM
  keys, session transcripts, sockets, SQLite databases, or generated `target/`
  output.
- Keep protocol types serializable with camelCase JSON where they touch A2A or
  harness APIs.
- Keep durable agent identity separate from harness runtime session IDs.
- Prefer progressive disclosure in tool surfaces: handles first, transcripts
  and traces on request, raw payloads only behind explicit flags.
