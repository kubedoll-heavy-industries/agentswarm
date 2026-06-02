#!/usr/bin/env bash
set -euo pipefail

if grep -R "pull_request_target:" .github/workflows; then
  echo "pull_request_target is not allowed for this repository."
  exit 1
fi

if grep -R -E "(^|[^[:alnum:]_-])(npx|pnpx)([[:space:]]|$)|(^|[^[:alnum:]_-])npm[[:space:]]+install([[:space:]]|$)|(^|[^[:alnum:]_-])pnpm[[:space:]]+dlx([[:space:]]|$)" .github/workflows; then
  echo "Workflow uses an unapproved npm execution/install path."
  exit 1
fi

test "$(grep -c '^engine-strict=true$' docs/.npmrc)" -eq 1
test "$(grep -c '^package-manager-strict=true$' docs/.npmrc)" -eq 1
test "$(grep -c '^minimumReleaseAge=10080$' docs/.npmrc)" -eq 1
test "$(grep -c '^blockExoticSubdeps=true$' docs/.npmrc)" -eq 1

node -e '
  const pkg = require("./docs/package.json");
  if (pkg.packageManager !== "pnpm@10.26.0") {
    throw new Error(`docs/package.json must pin packageManager to pnpm@10.26.0, got ${pkg.packageManager}`);
  }
'

echo "Supply-chain policy checks passed."
