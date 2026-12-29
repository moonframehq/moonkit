# Where Moonframe, Sheprd and Moltis do the same work

Audit of three committed trees, 2026-12-29. Simple is part of Moonframe.
The [roadmap](PLAN.md) tracks the moves. This report records the evidence
behind them and the cases where sharing a crate would buy little.

**Start with program discovery.** The same search runs in all three apps
and already gives different answers. For a larger extraction, move the
speech code and its tests. For the most immediate reduction outside Rust,
have Sheprd consume MoonKotlin and share the iOS release tools between
Sheprd and Moltis.

## What matched

| Snapshot | Regular files | Source files scanned | Retained lines |
| --- | ---: | ---: | ---: |
| [Moonframe](https://github.com/moonframehq/moonframe/tree/b7ae09432) | 13,157 | 6,189 | 1,030,527 |
| [Sheprd](https://github.com/sheprd-labs/sheprd/tree/2c12a8e985) | 15,053 | 12,040 | 1,685,582 |
| [Moltis](https://github.com/moltis-org/moltis/tree/11d6e5545) | 3,490 | 2,388 | 548,551 |
| Total | 31,700 | 20,617 | 3,264,660 |

| Repositories | Identical contents exclusive to this group | File pairs with matching blocks | Blocks |
| --- | ---: | ---: | ---: |
| Moonframe and Sheprd | 251 | 244 | 486 |
| Sheprd and Moltis | 3 | 39 | 76 |
| Moonframe and Moltis | 3 | 1 | 3 |
| All three | 3 | — | — |
| Total | 260 | 284 | 565 |

Identical contents count once even when many paths contain them. The
three-way matches are a formatter configuration, license text and an empty
file. No whole Rust file matches across repositories. Block counts include
identical files and overlapping matches. They measure leads to review,
not lines anyone can delete.

Two sources account for **221 of 260** identical contents. Moonframe's
Swift package and Sheprd's Android build carry 131 matching files under
Moonframe's `CLuau/` tree. Another 90 are English Fluent messages copied
by Moonframe's `scripts/update-usage-messages.py` from the pinned Sheprd
version. Both have an upstream source already. The other 39 include 21
MoonKotlin files, three iOS release scripts, tests, build settings, assets
and fixtures.

## Where a common implementation would help

Paths below are relative to the named repository. Rust paths starting with
a crate name are under `crates/`, except MoonMail under `apps/moonmail/crates/`.
Line numbers refer to the snapshots above.

### 1. Finding, installing and signing in to agents

- **Search path.** Compare Moonframe `moonframe-providers/src/program.rs:13`,
  Sheprd `sheprd-client/src/agent_manage/mod.rs:26` and
  `sheprd-acp/src/agents.rs:17`, and Moltis
  `external-agents/src/manage/paths.rs:12`. Moonframe adds Claude's local
  installation and Nix paths. The Sheprd client and Moltis include asdf
  shims. The path assembly in Moonframe and the Sheprd client matches
  despite those different lists. Move ordered path construction and
  executable checks to `moonkit-host`. Preserve caller precedence and test
  two installations of the same binary, an absent home and non-executable
  files before changing defaults.
- **Install recipes.** Sheprd `sheprd-client/src/agent_manage/install.rs:112`
  and Moltis `external-agents/src/manage/install.rs:74` share 26 consecutive
  retained lines for the Claude download, architecture selection and
  checksums. Four other blocks match in the same pair. Put version, platform,
  checksum and adapter metadata in `moonkit-agents`. Keep progress text,
  process launch and installation consent in each app. Moonframe already
  reads Sheprd agent definitions.
- **Sign-in output.** Compare Sheprd
  `sheprd-client/src/agent_manage/auth/credentials.rs:356` and Moltis
  `external-agents/src/manage/output.rs:8`. The ANSI cleanup and URL
  extraction are close. Their Claude domain lists at lines 393 and 45
  differ over `claude.com`. Share the parser and test both policies.
  Combining the lists silently would change what each app accepts.
- **Private writes.** Both credential modules have a `write_private_file`
  at line 170. Also compare Sheprd `sheprd-client/src/private_file.rs`,
  Moonframe `moonframe-providers/src/mcp/pass.rs:51` and Moltis
  `node-host/src/identity.rs:186`. Separate create-only identity files
  from atomic replacement. Preserve ownership, permission, error and
  platform behavior. Keep keyring, account selection and vault policy apart.

### 2. Speech, output and storage

| Finding | Evidence | Recommendation |
| --- | --- | --- |
| Speech requests and text | Moonframe `moonframe-voice-core/src/tts/gemini.rs:15` and Sheprd `sheprd-gpui/src/voice/gemini.rs:12` match for 30 retained lines. Chunk tests match for 32. Moltis `voice/src/{stt,tts}` has its own service clients | Move request construction, response parsing, speech text and chunk boundaries into `moonkit-voice`. Compare service options before adopting in Moltis |
| Speech detection | Moonframe `moonframe-speech/src/capture/vad.rs:80` and Sheprd `sheprd-gpui/src/voice/listen.rs:429` both use 15 speech frames, 65 quiet frames and a two-minute cap | Share the detector and resampler separately from microphone access. Feed the same PCM to both and compare utterance boundaries |
| SQLite startup | Five `enable_wal` definitions in Moonframe (activity, notes, store, MoonMail search and store), seven in Sheprd (automate, daemon, library, memory, orchestrator, push relay and traces) | Compare retry, busy timeout and checkpoint rules. Consolidate first within each app. Both workspaces specify rusqlite 0.41, Moltis locks 0.37. Keep any database adapter optional |
| Writer lifecycle | MoonMail `moonmail-store/src/writer.rs:132` and Sheprd `sheprd-traces/src/writer.rs:166` match for 41 retained lines. Moonframe `moonframe-notes/src/writer.rs:169` has similar shutdown logic | Compare queue limits, flush guarantees and behavior on shutdown before sharing. A fast exit can mean different data loss policies |
| Luau values and workers | Moonframe `moonframe-core/src/data.rs:134` and Sheprd `sheprd-mods/src/data.rs:32` convert values similarly. Compare `moonframe-core/src/luau_mount/worker.rs:84` with `sheprd-gpui/src/chat/widgets/luau/worker.rs:66` | Adopt existing `moonkit-luau` for sandbox setup first. Compare value conversion on gaps, nulls and nested data. Keep event dispatch in each app |
| Text display | Moonframe `moonframe-chat-view/src/text.rs:209` and Sheprd `sheprd-chat-protocol/src/display.rs:7` both format durations. Suggestion parsing also overlaps at `moonframe-chat-view/src/suggest.rs:37` and `sheprd-gpui/src/chat/next_steps.rs:203` | Reuse protocol parsers where semantics match. Avoid a new crate for formatting |

### 3. Same feature, different implementations

These findings come from inspecting modules and dependencies. A shared
feature alone does not establish that two functions are interchangeable.

| Area | Implementations and existing reuse | Boundary to test |
| --- | --- | --- |
| Chat history and metrics | Moonframe `moonframe-past`, `moonframe-transcripts`, runs and agent map, Sheprd `sheprd-traces/src/parse`, Moltis sessions and external agents | Extend existing `moonkit-agent-talk` readers before writing another decoder. Separate log events from replay, pricing, redaction and repository indexing. Moltis's Claude and Codex import crates also import configuration |
| Memory and search | Moonframe `moonframe-memories/src/words.rs`, Sheprd `sheprd-memory/src/store`, Moltis `memory/src/search.rs` and `store_sqlite.rs` | Compare punctuation, FTS queries, ranking and refused text with existing `moonkit-memory`. Leave stores and write permissions local |
| Automation | Moonframe scheduler and Moltis cron already use `moonkit-schedule`. Sheprd automation has different weekday numbering and day matching | Preserve trigger semantics in saved jobs. Share workflow state separately from app-specific triggers and job execution |
| ACP and MCP | Moonframe `moonframe-acp/src/run.rs`, Sheprd `sheprd-acp/src/rpc.rs`, Moltis `external-agents/src/transport.rs`. Moonframe MCP servers already depend on Sheprd MCP. Moltis has its own `mcp/src/client.rs` | Compare client events, tool results and cancellation. Moltis `acp` also implements the server side. Keep provider permissions and runtime ownership explicit |
| OAuth | Sheprd `sheprd-mcp/src/client/oauth` and `sheprd-remote/src/server_deploy/oauth.rs`, Moltis `oauth/src/{discovery,pkce}.rs` | Share discovery and request types with successful and refused examples. Keep browser callback ownership and token storage local |
| Browser | Moonframe shared page already uses `moonkit-page`. Compare Sheprd browser annotation and Moltis `browser/src/snapshot.rs` | Reuse scripts and element references while preserving each engine's navigation and input events |
| Network policy | Moonframe `moonframe-notes/src/provider/enhance/fetch.rs:126`, Moltis `common/src/ssrf.rs:89`, Sheprd `sheprd-relay/src/endpoint.rs` and SSH route selection | Share address classification only after comparing semantics. Local routing and public fetching have different goals. Moltis `tools/src/ssrf.rs` already delegates to common |
| Git, credentials and usage | Moonframe's Git, forge and usage manifests already import Sheprd crates. Moltis has a separate vault and session model | Move shared data types to remove dependency cycles. Do not count wrappers or the English message snapshot as duplicate provider implementations |
| VM and node commands | Moltis already consumes Sheprd's VM guest protocol in `protocol/src/guest.rs`. Its `protocol/src/node_exec.rs` and `node-host/src/runner.rs` implement another command contract | Preserve both wire formats. Simple Worker is a proposed second node consumer. Test lost replies, limits and cancellation before sharing process supervision |
| Cloud and containers | Sheprd `sheprd-remote/src/daytona/api.rs` and Moltis `tools/src/sandbox/daytona.rs` overlap on create and delete. Compare Sheprd `container/engine.rs` with Moltis `sandbox/docker.rs` | Share request and result types. SSH access, toolbox transfers, persistence, mounts and cleanup ownership differ |
| Connectivity | Moonframe reach already uses Sheprd's SSH client. Moltis `scripts/relay-smoke/build_host.py` packages Sheprd relay and tunnel code in a helper | Test a common client pin before extracting a transport. Keep pairing grants, routing, relays, application services and UI separate |

The [remote work plan](PLAN.md#remote-work) covers migration and compatibility
checks for files, ports, worker identity, remote chats and parallel jobs.

## Outside Moonkit's Rust crates

- **Android runtime.** Moonframe `runtimes/moonkotlin` and Sheprd
  `android/core-luau` share five production Kotlin files, four Kotlin tests
  and three native bridge files byte for byte. The other nine exact contents
  are six fixture files and three Gradle wrapper files. Compare
  `Node.kt` before replacing Sheprd's build with MoonKotlin. Sheprd has a
  nullable `shell` field at line 162 that MoonKotlin lacks. Check round trips
  and tap handling with both old and new fixtures. Keep rendering in Sheprd.
- **iOS distribution.** Sheprd `ios/tools` and Moltis `apps/ios/tools`
  share `app_store_connect.py`, `next-build.py` and
  `testflight_distribution.py` exactly. Signing, release notes and tests
  match in parts. Give the three scripts one versioned source and run both
  test suites against it. Keep bundle IDs, entitlements and signing choices
  in each app.
- **DigitalOcean.** Sheprd `ios/SheprdRemoteCore/Sources/SheprdRemoteCore/ServerDeploy`
  and Moltis `apps/ios/Sources/CloudDeploy` each implement client registration,
  callback parsing, token exchange, region and size discovery, and droplet
  lifecycle. Compare `DigitalOceanOAuth.swift:135` and `:122` respectively.
  Consider one Swift package. Keep the two deployment payloads separate.
- **Desktop and mobile UI.** Browser key routing, window opening, slow motion,
  theme conversion, split trees, Swift edge indexing and pull request examples
  overlap. In particular compare Moonframe `crates/moonframe/src/browser/keys.rs:150`
  with Sheprd `crates/sheprd-gpui/src/browser/page_keys.rs:225`. Share UI in
  Moonframe or its platform runtime. Many short GPUI matches are framework
  boilerplate.
- **Repository tooling.** Moonframe and Sheprd have 86 retained lines in
  common in `scripts/check-sorted.py` and an identical test file. Compare
  commit-message checks, file-size checks, symbolication and signing helpers
  alongside it. Reuse through release tooling, with repository rules as inputs.
- **Do not extract.** The three Moonframe–Moltis block matches are all in
  MoonMail `moonmail-network/src/certificate_trust.rs` and Moltis
  `client/src/tls.rs`. They include standard rustls signature delegation.
  They give no reason to combine trust policies. Likewise, identical Luau
  JS/Wasm builds, icons and standard licenses need provenance, not a crate.

## Reproduce the inventory

Run from Moonkit with the three source checkouts at the revisions above.

```sh
uv run --no-project --no-config python scripts/compare-repos.py \
  ../moonframe ../herdr-gpui ../moltis > matches.json
```

The [scanner](scripts/compare-repos.py) reads each committed HEAD once by
ID. It compares Git blob IDs for regular files across repositories, excluding
symlinks and submodules. For the source extensions listed in the script it
skips directories named `vendor`, `third_party` and `node_modules`, trims
outer whitespace, removes lines starting with common comment markers or
`#`, and retains lines with ASCII letters or digits. Eight consecutive
retained lines totaling at least 160 bytes seed a match. The scanner indexes
each distinct seed once per file and compares only files from different
repositories. It checks the actual bytes and reports each maximal match
with the repository, path and inclusive original line range on both sides.
For Git paths with invalid UTF-8, recover the original bytes from the parsed
JSON string in Python with `path.encode("utf-8", "surrogateescape")`.

The filter is deliberately simple. It can discard attributes, retain text
inside strings and include generated or bundled code. The JSON includes
those hits for inspection. A separate exploratory comparison of same-named
Rust and Swift functions by adjacent tokens and manual inspection found
additional candidates such as SQLite and DigitalOcean. Those observations
are outside the block counts. Renamed functions and implementations in
different languages can escape both searches. No app behavior was tested
or changed by this audit.
