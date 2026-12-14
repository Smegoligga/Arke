#!/usr/bin/env bash
# Merges an upstream Koimsurai/Arke commit into HEAD.
# If the ONLY merge conflict is `Cargo.lock` (common on upstream Dependabot bumps because this fork
# adds `arke-dialog` and `arke-catalog`), takes upstream's `Cargo.lock`, re-attaches workspace
# dependencies via `cargo update --workspace`, verifies `--locked`, and finishes the merge commit.
#
# Exit 0: merge succeeded (either cleanly or after resolving a Cargo.lock-only conflict).
# Exit 1: unresolved conflicts remain in the index for the caller to inspect and abort.
set -euo pipefail

sha="${1:?usage: merge-upstream.sh <commit-sha>}"

if git merge --no-edit --no-ff "$sha"; then
  exit 0
fi

conflicts="$(git diff --name-only --diff-filter=U)"
if [ "$conflicts" = "Cargo.lock" ] && command -v cargo >/dev/null 2>&1; then
  echo "Only Cargo.lock conflicted; taking upstream Cargo.lock and refreshing workspace entries..."
  if git checkout --theirs Cargo.lock \
    && RUSTC_WRAPPER="" cargo update --workspace \
    && RUSTC_WRAPPER="" cargo metadata --locked --format-version 1 >/dev/null \
    && git add Cargo.lock \
    && git commit --no-edit; then
    exit 0
  fi
fi

exit 1
