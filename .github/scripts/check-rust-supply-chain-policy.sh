#!/usr/bin/env bash
set -euo pipefail

test -f .cargo/audit.toml
test -f deny.toml

grep -q 'cargo-audit --version 0.22.1 --locked' .github/workflows/ci.yml
grep -q 'cargo-deny --version 0.19.6 --locked' .github/workflows/ci.yml
grep -q 'cargo audit --config .cargo/audit.toml' .github/workflows/ci.yml
grep -q 'cargo deny --config deny.toml check advisories bans licenses sources' .github/workflows/ci.yml

if grep -R -E 'cargo install (cargo-audit|cargo-deny)([[:space:]]|$)' .github/workflows \
  | grep -v -- '--version ' \
  | grep -v -- '--locked'; then
  echo "Rust supply-chain tools must be installed with pinned --version and --locked flags."
  exit 1
fi

echo "Rust supply-chain policy checks passed."
