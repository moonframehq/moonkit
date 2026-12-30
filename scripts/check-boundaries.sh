#!/usr/bin/env bash
# These crates serve several apps, so none may depend on an app, on a UI
# toolkit, or, for the ones listed below, on a runtime or a database.
set -euo pipefail

apps_and_ui='gpui|moonframe|moltis|sheprd|herdr|meridian|egui|ratatui|tauri'
# What the apps ship on. Not `all`: WebAssembly-only packages pull in more.
targets=(
  --target aarch64-apple-darwin
  --target aarch64-unknown-linux-gnu
  --target x86_64-apple-darwin
  --target x86_64-pc-windows-msvc
  --target x86_64-unknown-linux-gnu
)
runtime_and_storage='tokio|async-std|smol|rusqlite|libsqlite3-sys|sqlx|reqwest'

check() {
  local crate=$1 banned=$2 tree found
  tree=$(cargo tree --locked --package "$crate" --edges normal,build --all-features "${targets[@]}" --prefix none --format '{p}')
  found=$(grep -E "^($banned)([ _-]|$)" <<<"$tree" || true)
  if [ -n "$found" ]; then
    printf '%s must not depend on:\n%s\n' "$crate" "$found" >&2
    exit 1
  fi
}

for manifest in crates/*/Cargo.toml; do
  check "$(basename "$(dirname "$manifest")")" "$apps_and_ui"
done
for crate in moonkit-agent-talk moonkit-agents moonkit-daytona moonkit-exec moonkit-host moonkit-luau moonkit-machine moonkit-memory moonkit-oauth moonkit-page moonkit-schedule moonkit-time moonkit-tokens moonkit-voice moonkit-workflow; do
  check "$crate" "$runtime_and_storage"
done
echo "Boundaries hold."
