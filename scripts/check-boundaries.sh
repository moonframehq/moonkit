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
  shift 2
  tree=$(cargo tree --locked --package "$crate" --edges normal,build "$@" "${targets[@]}" --prefix none --format '{p}')
  found=$(grep -E "^($banned)([ _-]|$)" <<<"$tree" || true)
  if [ -n "$found" ]; then
    printf '%s must not depend on:\n%s\n' "$crate" "$found" >&2
    exit 1
  fi
}

# Pass package names to check just those boundaries during development.
if (( $# == 0 )); then
  for manifest in crates/*/Cargo.toml; do
    set -- "$@" "$(basename "$(dirname "$manifest")")"
  done
fi
for crate in "$@"; do
  banned=$apps_and_ui
  case $crate in
    moonkit-llm|moonkit-harness)
      banned+="|$runtime_and_storage|hyper|ureq|moonkit-providers|moonkit-provider-setup"
      ;;
    moonkit-lumen)
      check "$crate" "$runtime_and_storage|hyper|ureq|llama-cpp-2|llama-cpp-sys-2|sysinfo"
      check "$crate" "llama-cpp-2|llama-cpp-sys-2|sysinfo" --features worker
      # Apps link different SQLite versions, which cannot share one program.
      # moonkit-lumen-durable depends on this crate, never the reverse.
      banned+='|rusqlite|libsqlite3-sys|moonkit-lumen-durable'
      ;;
    moonkit-local)
      check "$crate" "$runtime_and_storage|hyper|ureq|llama-cpp-2|llama-cpp-sys-2|sysinfo"
      ;;
    moonkit-providers)
      check "$crate" "$runtime_and_storage|hyper|ureq|async-openai|genai"
      check "$crate" 'async-openai|genai' --features websocket
      check "$crate" 'async-openai' --features provider-genai
      check "$crate" 'genai' --features provider-async-openai
      # Only async-openai wire types are needed. Its API feature would
      # reintroduce internal POST retries and a reconnecting SSE client.
      banned+='|backoff|reqwest-eventsource'
      ;;
    moonkit-provider-setup)
      check "$crate" "$runtime_and_storage|hyper|ureq"
      ;;
    moonkit-agent-talk|moonkit-agents|moonkit-daytona|moonkit-exec|moonkit-host|moonkit-luau|moonkit-machine|moonkit-memory|moonkit-oauth|moonkit-page|moonkit-schedule|moonkit-time|moonkit-tokens|moonkit-voice|moonkit-workflow)
      banned+="|$runtime_and_storage"
      ;;
  esac
  check "$crate" "$banned" --all-features
done
echo "Boundaries hold."
