#!/usr/bin/env bash
# Lints and tests each crate with no features, with each alone and with all,
# since an app may ask for any of them.
set -euo pipefail

check() {
  echo "== $*"
  cargo clippy --locked --quiet --all-targets "$@" -- -D warnings
  cargo test --locked --quiet "$@"
}

metadata=$(cargo metadata --locked --no-deps --format-version 1)

for crate in $(jq -r '.packages[].name' <<<"$metadata"); do
  features=$(jq -r --arg crate "$crate" \
    '.packages[] | select(.name == $crate) | .features | keys[] | select(. != "default")' \
    <<<"$metadata")
  check --package "$crate" --no-default-features
  for feature in $features; do
    check --package "$crate" --no-default-features --features "$feature"
  done
  if [ "$(wc -w <<<"$features")" -gt 1 ]; then
    check --package "$crate" --all-features
  fi
done
