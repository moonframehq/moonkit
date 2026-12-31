# moonkit-agents

Names, commands, sign-in choices and pinned releases for coding agents. The
crate has no optional features and performs no I/O. Hosts own program lookup,
consent, downloads, verification, extraction, process execution, progress,
credential handling and OAuth.

```rust
use moonkit_agents::{Agent, Catalog, Libc, Recipe, Target};

let entry = Catalog::Sheprd.lookup("codex").unwrap();
assert_eq!(entry.agent(), Agent::Codex);
assert_eq!(entry.candidates().next().unwrap().program, "codex-acp");

let target = Target::from_uname("Linux", "amd64", Libc::Glibc).unwrap();
if let Some(Recipe::Native { binary, .. }) = entry.unix_recipe() {
    let file = binary.download(target).unwrap();
    assert_eq!(file.version, "0.174.0");
    assert!(file.url.ends_with("/codex-x86_64-unknown-linux-musl.tar.gz"));
}
```

## Choosing an agent for a new chat

[select_agent] checks the last explicit choice against agents available on
the current host. Hosts persist that choice and supply their own agent order.
Sheprd uses [Selection::agent] for its standard launcher and applies plan
usage suggestions separately. Moonframe uses [Selection::preferred] to offer
only an available preference to the composer, which has its own default.

```rust
use moonkit_agents::{Selection, select_agent};

let saved = Some("pi");
let away = select_agent(saved, ["codex"]);
assert_eq!(away, Some(Selection::Fallback("codex")));
let home = select_agent(saved, ["codex", "pi"]);
assert_eq!(home, Some(Selection::Preferred("pi")));
```

## Consumer mapping

| Existing consumer | Moonkit API and adoption rule |
| --- | --- |
| Sheprd chat protocol `Agent::ALL`, `NAMES`, parsing and serde | Use [Catalog::Sheprd] with [Catalog::entries] and [Catalog::lookup]. [Agent] alone accepts every canonical ID. Keep the Sheprd catalog restriction when decoding old messages and keep filtering unknown harnesses. |
| Sheprd updater `agent_from_identity` and terminal `AgentKind::lookup` | [Agent::sheprd_identity] accepts labels and updater aliases. [Agent::sheprd_reporter] handles bare terminal stems for the catalog subset. Keep wrapper, path and other terminal kinds in Sheprd. |
| Moonframe ACP `AGENTS` | Iterate [Catalog::Sheprd], using [Agent::name], [Entry::display_name], [Entry::login_hint] and [Entry::candidates]. Hints are rewritten guidance. Keep app copy if exact wording matters. |
| Sheprd ACP `launch`, `installed` | Try [Entry::native_programs] first unless forced to ACP. Move the selected Pi build to the front locally. [Programs::Any] excludes the on-demand npx fallback. The three npx fallbacks use the install recipes’ exact versions and require host consent. |
| Moltis management `AgentId` and gateway registration | Use [Catalog::Moltis] for order, [Agent::moltis_kinds] and [Agent::for_moltis_kind] for wire IDs. Generic ACP has no identity. Keep transport registration, feature gates, arguments specific to native sessions and config overrides in Moltis. [Entry::candidates] gives the named gateway ACP defaults. |
| Moltis `programs`, `version_program`, membership | [Programs::All] requires both CLI and adapter when distinct. Use [Entry::version_program] and [Entry::membership] independently of availability. |
| Both management APIs | Use [Entry::methods] and [Method::id] for ordered options, fixed commands and code expectations. Keep localized descriptions, provider selection and input validation in the host. Gemini uses `--acp` in Sheprd and `--experimental-acp` in Moltis. Only Sheprd advertises interactive Gemini login. Never infer that sending arbitrary input is safe. |
| Both installers | Select [Entry::unix_recipe] or [Entry::windows_recipe] for the target host. Use [Binary::download] only when [Binary::program] is missing. A missing pin prevents that download. An existing program can still satisfy the prerequisite. |

Oh My Pi (`omp`) runs its own `omp acp` server in both catalogs. It requires
an installed `omp` and has no adapter or Pi program fallback. The Moltis
transport ID is `acp-omp`. Run `omp login` on the host to select a provider.

Use [Npm::INSTALL_ARGS] for every npm group. Append the user's local prefix
on Unix. Sheprd can bootstrap Node on Linux for Copilot, Gemini and Pi.
Sheprd's Unix Claude and Codex adapters are best effort with existing npm.
Moltis requires npm before Claude and installs Codex and its adapter together.
Only Sheprd offers Antigravity, which rejects musl when installing, and
Windows recipes, including a separate OpenCode npm release. Both Unix Kimi
recipes reuse or bootstrap uv and select Python 3.12.

## Provenance and parity

Independent Rust implementation from observable behavior and factual package,
URL and checksum data. No application source or shell bodies are embedded.
The reference revisions are Sheprd `2c12a8e985` (Apache-2.0), Moltis
`11d6e5545` (MIT repository license) and Moonframe `36bfab632` (MIT).
Paths below are relative to each repository's `crates/` directory.

- Sheprd uses `sheprd-chat-protocol/src/agents.rs`, `sheprd-acp/src/agents.rs`,
  `sheprd-gpui/src/cli_updater.rs`, `sheprd-client/src/herdr/agent_kind/identify.rs`
  and `sheprd-client/src/agent_manage/{auth,install.rs,update/plan.rs}`.
- Moltis uses `external-agents/src/manage/{catalog,install}.rs`,
  `protocol/src/external_agent.rs` and `gateway/src/external_agents.rs`.
  Moonframe reads Sheprd's table in `moonframe-acp/src/agents.rs`.

Run `cargo test --locked -p moonkit-agents`. The catalog tests cover both
picker orders, named transports, aliases, candidates and login choices.
Install tests cover 8 Sheprd Unix, 5 Sheprd Windows and 7 Moltis Unix offers.
`tests/pins.txt` records the expanded program, OS, architecture, SHA-256 and
URL fields from the Unix scripts. All 12 Moltis rows matched Sheprd's 22-row
set at extraction. Recompare both sources when updating pins. These checks
establish parity with the scripts, without testing upstream availability or
authenticating downloaded bytes.
