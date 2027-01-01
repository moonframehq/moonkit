# Shared infrastructure for Moonframe, Moltis and Sheprd

Simple is a Moonframe app. It can use the same worker, VM and cloud
protocols as the other two apps without bringing a desktop, a cloud SDK or
a model account onto every computer.

Start with two independent moves. Extract **VM guest messages** from Sheprd
for Moltis, and **remote command requests** from Moltis for Simple. Neither
needs the other. Follow with the parts of **Daytona** both Sheprd and Moltis
already implement. The [remote work plan](#remote-work) gives the adoption
order and the tests for each move.

This inventory was checked on 2026-12-29 against Moonkit `a8bb064`,
[Moonframe](https://github.com/moonframehq/moonframe/tree/b7ae09432)
(`b7ae09432`), [Moltis](https://github.com/moltis-org/moltis/tree/11d6e5545)
(`11d6e5545`) and [Sheprd](https://github.com/sheprd-labs/sheprd/tree/2c12a8e985)
(`2c12a8e985`). Recheck each consumer before starting a move.

A move meets the [adoption criteria](README.md#what-belongs-here) when at
least two apps use the crate and their own copies are gone.

The [cross-repository audit](DUPLICATION.md) records matching files, code
that has drifted and the source locations to compare. Start shared host
work with program discovery. Review SQLite startup and speech detection
alongside the proposed extractions. Android runtime and iOS release tooling
have separate owners outside these Rust crates.

## Why now

- **Moonframe and Sheprd depend on each other.** Moonframe pins nine Sheprd
  crates directly, and Sheprd pins Moonframe, so changing shared code can take
  a round of pins in both.
- **Moltis's desktop app locks three different Sheprd commits**, and a fourth
  under the repository's old name.
- **Fixes do not travel.** Four copies of the code that finds a program on
  `PATH` already search different folders.

## What has landed

The middle column records direct users in the checked workspaces. The last
column describes work still to do.

| Crate | Current users | Next adoption |
| --- | --- | --- |
| [`moonkit-agent-talk`](crates/moonkit-agent-talk) | Moonframe's runs and agent map | Compare Sheprd's trace readers before adding another transcript parser |
| [`moonkit-luau`](crates/moonkit-luau) | No app yet | Compare Moonframe and Sheprd sandbox limits, text-only loading and frozen globals. Each app supplies its own globals |
| [`moonkit-memory`](crates/moonkit-memory) | No app yet | Replace the three search and safety implementations below |
| [`moonkit-page`](crates/moonkit-page) | Moonframe | Sheprd annotations and Moltis browser snapshots |
| [`moonkit-schedule`](crates/moonkit-schedule) | Moonframe and Moltis | Preserve Sheprd's distinct cron semantics |
| [`moonkit-time`](crates/moonkit-time) | Agent talk, schedule and tokens inside Moonkit | Reuse their exported time type |
| [`moonkit-tokens`](crates/moonkit-tokens) | No app yet | Sheprd traces, then Simple metrics |

[Workflow proposal #7](https://github.com/moonframehq/moonkit/pull/7)
covers checking a workflow and deciding what runs next. Keep scheduling,
workflow progress and individual command outcomes distinct. A resumed
workflow needs evidence of completion before advancing past a remote step.

## Extraction order

The numbered sequence reduces the dependencies between the apps. Remote
execution and cloud work can proceed alongside it. The last column names
intended consumers, including those that have yet to adopt a crate.

| # | Crate | What it holds | Comes from | Intended users |
| --- | --- | --- | --- | --- |
| 1 | `moonkit-machine` | The virtual machine protocol | `sheprd-machine-protocol` | Sheprd, Moltis |
| 2 | `moonkit-voice` | Speech services as data: requests to send, answers to read | `moonframe-voice-core` | all three |
| 3 | `moonkit-host` | Finding programs, starting them, private files, home folders | `sheprd-client`, and a copy in each app | all three |
| 4 | `moonkit-agents` | The coding agents: names, start commands, sign-in | `sheprd-chat-protocol`, Moltis `external-agents` | all three |
| 5 | `moonkit-transcripts` | Reading the sessions agents leave on disk | `moonframe-past`, `sheprd-traces` | all three |
| 6 | `moonkit-mcp` | MCP messages and a connection's lifecycle, without I/O | `sheprd-mcp` | all three |
| here, not adopted | `moonkit-oauth` | PKCE, the loopback callback, discovery and token requests, without I/O | Moonmail, then `sheprd-mcp` and `moltis-oauth` | all three |
| 8 | `moonkit-credentials` | Secrets in the system's keyring | `sheprd-credentials` | Sheprd, Moonframe |
| 9 | `moonkit-usage` | What agents' plans have left, and what they cost | `sheprd-usage` | Sheprd, Moonframe |
| 10 | `moonkit-git` | Git status, diffs and checkpoints | `sheprd-vcs` | Sheprd, Moonframe |
| 11 | `moonkit-chat` | Chat messages, directives and the transcript model | `sheprd-chat-protocol` | All three, Moltis for directives |
| A | `moonkit-exec` | Structured remote commands | Moltis node protocol | Moltis, Simple |
| B | `moonkit-daytona` | Sandbox requests and responses | Sheprd and Moltis | Sheprd, Moltis, then Simple |
| C | Relay and tunnel clients | Existing shared client code, pending a compatibility review | `sheprd-relay`, `sheprd-tunnel` | Sheprd and the Moltis helper, potentially Simple |

1 and 2 need nothing else and prove the path from each repository. 3 comes
before 8 to 11 because it is what ties Sheprd's crates to `sheprd-client`.
Steps 8 to 11 cover most of what Moonframe takes from Sheprd. The open
questions cover the rest.

## Adoption notes

### Extend `moonkit-schedule` to Sheprd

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

- Moonframe uses it in `moonframe-shared-page` for Simple's browser.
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
reading a line into a typed event. First compare the events already read by
`moonkit-agent-talk`. Decode each format once and keep replay in agent talk.
Each app owns indexing, search and redaction. OpenCode keeps its sessions in
SQLite, so it needs a crate of its own or a connection passed in by the app.

### 6 and 7. `moonkit-mcp` and `moonkit-oauth`

Share the messages, the session states and the sign-in rules. Transports stay
in the apps, blocking or async. OAuth checks are security code: move each with
its tests, and compare refusals as well as successes.

### 8 to 11. What Moonframe borrows from Sheprd

Moving these reduces the circular dependency. Start with the parts
Moonframe uses.

- `sheprd-credentials`: the keyring, not the vault or the fleet's sync.
- `sheprd-usage`: about 39,000 lines. Split the model from the providers.
- `sheprd-vcs`: it depends on Sheprd's GitHub, session and usage crates. Cut
  those first.
- `sheprd-chat-protocol` comes last because phones and older hosts speak it
  too. Moltis desktop already reads buttons, components, directives and next
  steps in `apps/desktop/chat/src/rich_reply.rs`. Move those parsers with
  their tests. Keep the original Markdown and let each app render it.

## Remote work

A person opens Simple on a laptop, starts a chat on a Mac mini and runs
tests in a Linux sandbox. Closing the laptop should leave the mini in charge.
The same design also works when all three roles share one computer.

| Role | Owns | Needs from Moonkit |
| --- | --- | --- |
| Desktop | Machine picker, displayed chat, approval prompts and previews | Machine capabilities and operation state |
| Chat host | Conversation, model access, jobs, permissions and the connection to the worker | Agent descriptions, messages, execution requests and results |
| Worker | Running an allowed operation under a local account | A small request parser and validation rules |

A full install can offer all three roles. A standalone worker should compile
without the UI, cloud clients, provider credentials or a chat database.
Start it over a local pipe or SSH. A host must be able to reach the worker
without the desktop before offering unattended work. An app that cannot
restrict an agent's built-in file and shell tools must decline remote-only
execution for that agent.

### A. VM guests and paired nodes

Keep the two installed protocols compatible independently. The same program
can run over either, but the replies carry different information.

| | `moonkit-machine` (step 1) | `moonkit-exec` (proposed) |
| --- | --- | --- |
| First users | Sheprd and Moltis | Moltis and Simple |
| Source | Sheprd `crates/sheprd-machine-protocol`, Moltis `crates/protocol/src/guest.rs` | Moltis `crates/protocol/src/node_exec.rs` and validation in `crates/node-host/src/runner.rs` |
| Request | VM `Exec` with `argv`, directory and timeout | `system.exec.v1` with program, separate arguments, directory, restricted environment and timeout |
| Outcome | Optional exit status, output, truncation and timeout flags | Exit code and output on success, timeout reported as an error |
| Compatibility test | Read and write existing guest messages, including the Swift agent's replies | Compare accepted and rejected requests with Moltis, including empty arguments, unknown fields, NULs and forbidden environment keys |

Move the VM protocol with its tests, switch Sheprd and then Moltis, and keep
old guests working throughout. For nodes, first let Moltis expose its existing
API through the shared crate. Keep its gateway handshake, WebSocket loop,
program allowlist, directory policy and process supervision in Moltis.
Then launch a real Simple worker over pipes and SSH using that same request.
Only add a shared process runner when a second caller needs the same behavior.

Test separate stdout and stderr limits, nonzero exit, timeout and cancellation
with child processes. Compare which end of long output each client keeps.
Preserve the distinction between a transport failure and a command failure.
After a lost reply, report an unknown outcome unless the host can recover
a result for that exact request. Never repeat a write on reconnect or run it
on the desktop as a fallback.

### B. Cloud machines and sandboxes

Start with one provider. Compare Sheprd's
`crates/sheprd-remote/src/daytona/api.rs` and Moltis's
`crates/tools/src/sandbox/daytona.rs`. Both create and delete sandboxes.
A proposed `moonkit-daytona` can build the common requests and decode
responses without doing I/O. Preserve Sheprd's snapshot and ownership labels
and Moltis's image and language options. Let each caller send the request
with its own credentials and blocking or async HTTP client.

1. Compare both implementations on successful and refused requests,
   missing resources, escaped IDs and deletion of an already absent sandbox.
   Keep any differences in policy explicit. Adopt in Sheprd and Moltis
   before adding Simple as a third consumer.
2. In Simple, try an existing saved device first. Check whether Sheprd's
   `cloud::with_command` can carry a bidirectional worker stream for the
   selected provider. One-shot `cloud exec` accepts no input and limits
   output. Moltis's toolbox file transfers and Sheprd's SSH setup stay
   separate.
3. Add creation and cleanup after attachment works. Bind a machine to
   provider, account and stable resource ID. Renaming a label cannot grant
   access to another machine. Record which job owns a temporary resource.
   Test cancellation during creation, restart during cleanup and loss of a
   delete reply. A saved machine survives job cleanup. Forgetting a local
   entry does not establish that the provider stopped billing.

Compare Docker and Podman next, starting with Sheprd's `container/engine.rs`
and Moltis's `sandbox/docker.rs`. Check image selection, resource limits,
mounts and exit handling. Extract only rules that match. Keep host mounts,
network policy, idle shutdown, image caches and cost approvals in each app.

Sheprd already has Azure, Boat, boxd, Coder, OpenSandbox, Railway and Sprites.
Moltis also has Vercel and Firecracker. Keep each provider with its current
owner until a second client needs it. For a new provider such as Proxmox,
prove the required operations in one app before designing a common registry.

### C. Relay and tunnel clients

Sheprd and Moltis already share code here. Moltis's
`scripts/relay-smoke/build_host.py` takes `sheprd-relay` and `sheprd-tunnel`
from a pinned Sheprd checkout to build the optional `moltis-relay` helper.
The helper owns the transport keys and streams. Moltis's
`crates/httpd/src/server/sheprd.rs` owns grants and revocation. This path
is separate from the node gateway used for command execution.

Compare the client APIs used by `scripts/relay-smoke/host.rs` with the
current Sheprd client before moving code. First check whether both can
consume the same pinned client directly. If the Sheprd build still forces
Moltis to assemble a separate workspace, isolate the shared client messages
and tunnel interface in Moonkit. Keep runtime features optional and preserve
the existing protocol and key formats. Check licensing and Rust 1.91 support
before committing to that move.

Run the existing relay interoperability tests with both old and new clients,
including reconnects, refused peers and revoked access. Retire the checkout
assembly step only when the standalone helper works with the shared crates.
The relay service, device enrollment, key storage and approval UI remain
with their owners. Simple can evaluate the same client after SSH works.

### Further candidates

These are candidates for comparison. Start a crate only when two consumers
can name the code they will replace. Reuse an existing service directly when
a second implementation would add nothing.

| Area | Compare first | Evidence needed before extraction |
| --- | --- | --- |
| Machine discovery and routing | Moonframe `moonframe-reach`, Sheprd `sheprd-client` and cloud catalog, Moltis node identities | Two callers agree on stable identities, disabled hosts and capability changes. App settings and credentials stay local |
| Files and projects | Moonframe remote chat files, Moltis sandbox filesystem, Sheprd Teleport | Shared path and transfer rules pass traversal, symlink, size and partial-write tests. Git checkout ownership stays explicit |
| Long-running chats | Moonframe `moonframe-chat/src/remote` and Sheprd chat multiplexing | A second desktop resumes at the right cursor without a duplicate prompt or approval. Preserve older clients when doing step 11 |
| Port forwarding | Sheprd `sheprd-client/src/forward.rs` and Simple browser previews | Report listening only after binding the loopback port. Test collisions and teardown. Treat reverse forwarding as a separate permission |
| Parallel agents | Sheprd work fan-out, Simple sub-agents and workflow progress | Two apps agree on job ownership, cancellation and recovery. Closing a viewer must not cancel work or release another job's machine |

Run the end-to-end test with distinct desktop, host and worker processes.
Disconnect the desktop during a write, reconnect from a second desktop and
verify a single change on the worker and no change to the same path on the
host. Repeat with the worker disconnected to exercise the unknown outcome.

## Shared model harness

Sheprd and Moonframe Simple plan to run the same built-in agent through
Sheprd's ACP worker. Extract the model API from
[Moltis](https://github.com/moltis-org/moltis/tree/81e2eba28661a55541b0d40347fa0e8a05a15a70/crates)
in stages. Keep coding agent identity in `moonkit-agents`. A model choice
belongs to a provider instance within the selected host profile.

1. Keep messages, usage, model settings, attempts and pull-based streams in
   `moonkit-llm`. Neither it nor `moonkit-harness` requires an async runtime.
2. Put wire formats, catalogs and discovery in `moonkit-providers`. Keep
   setup and sign-in in `moonkit-provider-setup`. Enable network access
   explicitly with `http` and `network` respectively.
3. Pass resolved models to `moonkit-harness`. Hosts enforce tool permissions
   and provide the runtime, account storage, network policy and history.
   Carry private continuation metadata across turns and session reloads.
4. Compare against Moltis with offline fixtures before retiring existing
   paths. Verify the first visible delta while the server withholds the
   rest, with and without tools. Exercise cancellation, partial streams,
   retries and usage in each consumer before enabling the agent by default.

## What stays in the apps

- **Where memories are kept.** Sheprd keeps notes per repository, Moonframe
  per person, and Moltis indexes documents. Their search and safety rules are
  in `moonkit-memory`; their databases and approval rules stay.
- **Projects, skills and accounts.** Each is shaped by its own app.
- **Transports and services.** Each app owns its connections, runtime,
  installation and update policy. Sheprd runs its relay service. Moltis
  runs its node gateway. Simple would own its headless chat host and worker
  binary.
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
6. For wire changes, run old and new peers in both directions and keep
   refusal behavior covered. For headless crates, check the dependency tree
   with default features disabled. Record worker binary size and startup time
   on the same target before and after adoption.

## Open questions

- What Moonframe still takes from Sheprd after 11: starting its core, the MCP
  gateway, posting pull requests, and SSH helpers. Until these move or go
  behind a protocol, the circular dependency is smaller but not gone.
- Whether `moonkit-git` should also serve Moltis.
- Whether Sheprd's translations (`sheprd-i18n`) are worth moving. Moonframe
  uses one type from it.
