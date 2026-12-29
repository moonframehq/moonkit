# Which crates to move here

What Moonframe, Moltis and Sheprd each keep their own copy of, or borrow from
one another, and the order to move it in. It comes from reading each app's
`main` on 2026-12-25 (Moonframe `d7daf33f5`, Moltis `11d6e5545`, Sheprd
`6d6b9f47b`). Check the code again before starting a crate.

A crate is done when it meets "What belongs here" in the [README](README.md):
at least two apps use it and their own copies are gone.

## Why now

- **Moonframe and Sheprd depend on each other.** Moonframe pins nine Sheprd
  crates directly, and Sheprd pins Moonframe, so changing shared code can take
  a round of pins in both.
- **Moltis's desktop app locks three different Sheprd commits**, and a fourth
  under the repository's old name.
- **Fixes do not travel.** Four copies of the code that finds a program on
  `PATH` already search different folders.

## Order

| # | Crate | What it holds | Comes from | Used by |
| --- | --- | --- | --- | --- |
| done | `moonkit-schedule` | When jobs run | Moonframe, Moltis | Moonframe, Moltis |
| here, not adopted | `moonkit-tokens` | Tokens used, their price and totals | `sheprd-traces` | Sheprd, Simple |
| here, not adopted | `moonkit-memory` | Searching notes, and which text is safe to keep | `sheprd-memory`, `moonframe-memories`, `moltis-memory` | all three |
| started | `moonkit-page` | Reading a page, acting on it, and notes on it | Sheprd's annotations, Moltis's `browser` | all three |
| 1 | `moonkit-machine` | The virtual machine protocol | `sheprd-machine-protocol` | Sheprd, Moltis |
| 2 | `moonkit-voice` | Speech services as data: requests to send, answers to read | `moonframe-voice-core` | all three |
| 3 | `moonkit-host` | Finding programs, starting them, private files, home folders | `sheprd-client`, and a copy in each app | all three |
| 4 | `moonkit-agents` | The coding agents: names, start commands, sign-in | `sheprd-chat-protocol`, Moltis `external-agents` | all three |
| 5 | `moonkit-transcripts` | Reading the sessions agents leave on disk | `moonframe-past`, `sheprd-traces` | all three |
| 6 | `moonkit-mcp` | MCP messages and a connection's lifecycle, without I/O | `sheprd-mcp` | all three |
| 7 | `moonkit-oauth` | PKCE, discovery and token requests, without I/O | `sheprd-mcp`, `moltis-oauth` | all three |
| 8 | `moonkit-credentials` | Secrets in the system's keyring | `sheprd-credentials` | Sheprd, Moonframe |
| 9 | `moonkit-usage` | What agents' plans have left, and what they cost | `sheprd-usage` | Sheprd, Moonframe |
| 10 | `moonkit-git` | Git status, diffs and checkpoints | `sheprd-vcs` | Sheprd, Moonframe |
| 11 | `moonkit-chat` | The chat protocol and transcript model | `sheprd-chat-protocol` | Sheprd, Moonframe |

1 and 2 need nothing else and prove the path from each repository. 3 comes
before 8 to 11 because it is what ties Sheprd's crates to `sheprd-client`.
8 to 11 are
most of what Moonframe takes from Sheprd; see the open questions for the rest.

## Each crate

### 0. Finish `moonkit-schedule`

Sheprd still has its own schedules in `sheprd-automation`. Its cron is not the
one here: it counts weekdays from 0 for Sunday and fires when either day field
matches, while ours counts from 1 and needs both. Add it as its own trigger,
so no saved automation moves to another day. Its commit and pull request
triggers stay in Sheprd.

### Adopt `moonkit-tokens`

It comes from the usage half of `sheprd-traces`, which one author wrote. Sheprd
adopts it first and deletes its copy, then Simple, an app on Moonframe, uses it
for its Metrics page. Reading the counts from an agent's log is not in it: that
belongs to `moonkit-transcripts`. What a plan has left belongs to
`moonkit-usage`.

### Adopt `moonkit-memory`

Only the rules that were written three times: FTS5 queries, the keywords of a
prompt, joining rankings, the nearest embeddings, and what text to refuse.
Databases, schemas and who may write stay in each app, which differ.

- Sheprd deletes `safety.rs`, `recall.rs` and `words` in `store.rs`.
- Moonframe deletes most of `words.rs`. `hidden` in `moonframe-packages` has
  other uses and stays for now.
- Moltis replaces `sanitize_fts5_query`, which drops the punctuation inside a
  word and so misses `cargo-nextest`; `merge_rrf`, but not its merge by score;
  and the scan that reads every embedding from SQLite for each search.

`moonkit-page` has a list of hidden characters of its own. Give both one list
once an app uses both.

### `moonkit-page`

The scripts that run in a page and the types that read their answers. The
picker and the notes come from Sheprd, and the numbered elements from Moltis.
Each app keeps its own pages: Moltis drives Chromium over CDP and runs the
scripts itself, while Sheprd and Moonframe implement the `Page` trait for each
platform's web view.

- Moonframe starts with it, for the browser in Simple.
- Sheprd then deletes `browser/annotate.rs` and `annotate.js`. Its wording and
  its panel stay.
- Moltis then deletes most of `browser/src/snapshot.rs`. Its references are
  plain numbers today, so its tool's arguments change with it.

### 1. `moonkit-machine`

About 420 lines with no dependency on another Sheprd crate, already pinned by
Moltis. Sheprd's Swift machine agent speaks the same protocol, so the wire
format must not change.

### 2. `moonkit-voice`

`moonframe-voice-core` describes a request and reads the answer, and leaves
sending it to the app. That suits Moltis's async client and the blocking ones
in Moonframe and Sheprd. Moltis has the longest list of services; Sheprd has
its own copy inside its interface crate. Speech engines that run on the
computer (Whisper, Piper, sherpa-onnx) stay in Moltis.

### 3. `moonkit-host`

Sheprd's version, history, usage, MCP, memory and GitHub crates all depend on
`sheprd-client`, mostly for a few helpers: start a process, quote for a shell,
find the home and state folders, replace a private file. Those move; SSH, WSL
and Herdr's protocol stay. The app passes in its own folder names. Merge the
lists of install folders, which differ today.

### 4. `moonkit-agents`

One table of agents. Moonframe already reads Sheprd's. Moltis has its own, with
sign-in commands and install recipes the other lacks. Running an agent stays in
each app: Moltis is async, and each has its own permission rules.

### 5. `moonkit-transcripts`

Claude Code and Codex sessions are read separately in all three apps, and in
more than one crate in Moonframe and Sheprd. Share finding the files and
reading a line into a typed event. Indexing, search and redaction stay in
Sheprd. OpenCode keeps its sessions in SQLite, so it needs a crate of its own
or a connection passed in by the app.

### 6 and 7. `moonkit-mcp` and `moonkit-oauth`

Share the messages, the session states and the sign-in rules. Transports stay
in the apps, blocking or async. OAuth checks are security code: move each with
its tests, and compare refusals as well as successes.

### 8 to 11. What Moonframe borrows from Sheprd

These have one owner today, so nothing is duplicated; moving them shrinks the
circular dependency. Start with the part Moonframe uses:

- `sheprd-credentials`: the keyring, not the vault or the fleet's sync.
- `sheprd-usage`: about 39,000 lines. Split the model from the providers.
- `sheprd-vcs`: it depends on Sheprd's GitHub, session and usage crates. Cut
  those first.
- `sheprd-chat-protocol`: last, because phones and older hosts speak it too.

## Not moving

- **Where memories are kept.** Sheprd keeps notes per repository, Moonframe
  per person, and Moltis indexes documents. Their search and safety rules are
  in `moonkit-memory`; their databases and approval rules stay.
- **Projects, skills and accounts.** Each is shaped by its own app.
- **Moltis's model providers.** Only Moltis runs models itself.
- **Sheprd's relay, tunnel and remote control.** One app uses them.
- **Anything that draws.** Shared interface belongs in Moonframe.

## Rules for each move

1. Agree on the public types in a pull request here before moving an app.
2. Compare old and new code over many inputs, and give the result in the app's
   pull request.
3. Move one app at a time, and delete its copy in the same pull request.
4. Build with Rust 1.91. Moonframe and Sheprd declare 1.100, so their code may
   use something newer.
5. Check the license. Sheprd is Apache-2.0 and Moonkit is MIT, so code others
   wrote there needs their agreement, or has to be written again. The
   machine, credentials and MCP crates have one author; the agent table and the
   chat, version control, usage and traces crates have more.

## Open questions

- What Moonframe still takes from Sheprd after 11: starting its core, the MCP
  gateway, posting pull requests, and SSH helpers. Until these move or go
  behind a protocol, the circular dependency is smaller but not gone.
- Whether `moonkit-git` should also serve Moltis.
- Whether Sheprd's translations (`sheprd-i18n`) are worth moving. Moonframe
  uses one type from it.
