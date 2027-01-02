# Moonkit

Rust crates shared by [Moonframe](https://github.com/moonframehq/moonframe),
[Moltis](https://github.com/moltis-org/moltis) and
[Sheprd](https://github.com/sheprd-labs/sheprd). They hold state and rules and
draw nothing, so each app puts its own interface on them. You do not need
Moonframe to use them.

| Crate | What it does |
| --- | --- |
| [`moonkit-agent-talk`](crates/moonkit-agent-talk) | What coding agents, their sub-agents and you say to each other, read from Claude Code's and Codex's logs, and a clock to replay it |
| [`moonkit-agents`](crates/moonkit-agents) | Coding agent selection, names, aliases, launch and sign-in commands, and pinned install recipes for each platform |
| [`moonkit-daytona`](crates/moonkit-daytona) | Daytona sandbox requests, replies and readiness for blocking and async clients |
| [`moonkit-exec`](crates/moonkit-exec) | Remote commands for paired nodes and Simple Worker, with argument, environment and timeout checks and replies |
| [`moonkit-github`](crates/moonkit-github) | Pull request status, checks, reviews, descriptions, refresh claims and rate limits, with memory, JSON and SQLite stores |
| [`moonkit-harness`](crates/moonkit-harness) | Streaming turns, with tool execution, permissions and cancellation supplied by the host |
| [`moonkit-host`](crates/moonkit-host) | Finding installed programs for desktop apps, services and SSH sessions using each caller's search order |
| [`moonkit-llm`](crates/moonkit-llm) | Runtime-free model requests, incremental replies, tool calls, token accounting and provider settings |
| [`moonkit-local`](crates/moonkit-local) | Local prompt formatting, with optional GGUF and Apple Silicon MLX inference and shared model lifecycle |
| [`moonkit-luau`](crates/moonkit-luau) | The sandboxed Luau state scripts run in: safe libraries, memory and instruction limits, frozen globals |
| [`moonkit-lumen`](crates/moonkit-lumen) | Lumen provider control protocol, with optional ACP worker and on-device inference |
| [`moonkit-lumen-durable`](crates/moonkit-lumen-durable) | Lumen sessions that survive a crash, kept in private SQLite databases, with hard reset detection and a journal of approved actions |
| [`moonkit-machine`](crates/moonkit-machine) | Talking to a virtual machine's guest agent, from checking permissions to running commands and sharing its screen |
| [`moonkit-memory`](crates/moonkit-memory) | Finding notes again by word, by meaning or both, and which text is safe to keep and show to an agent |
| [`moonkit-oauth`](crates/moonkit-oauth) | Signing in through the user's browser: PKCE, the loopback callback, server discovery, and token requests and replies |
| [`moonkit-page`](crates/moonkit-page) | A web page a person and an agent share: reading it as numbered elements, acting on them, and notes on it, for any web engine |
| [`moonkit-provider-setup`](crates/moonkit-provider-setup) | Provider catalog and settings, with optional network access for sign-in and model checks |
| [`moonkit-providers`](crates/moonkit-providers) | Model catalogs and capabilities, with optional HTTP clients for model discovery and inference |
| [`moonkit-schedule`](crates/moonkit-schedule) | When jobs run: triggers, next-run times, job states, and blocking and async `Store` traits |
| [`moonkit-sqlite`](crates/moonkit-sqlite) | Retry timing and checkpoint results for SQLite write-ahead logs, with optional WAL setup and checkpoint operations |
| [`moonkit-time`](crates/moonkit-time) | The time type the other crates share and export again |
| [`moonkit-tokens`](crates/moonkit-tokens) | The tokens agents used and what they would cost at API prices, added up by day, agent, model, project and session |
| [`moonkit-voice`](crates/moonkit-voice) | Preparing text to read aloud, resampling PCM, detecting utterances and reading and writing WAV audio |
| [`moonkit-workflow`](crates/moonkit-workflow) | Workflows of steps and links, checked before they run; where a run stands and what to do next; and a sandbox for the code steps agents write |

[PLAN.md](PLAN.md) lists the crates to move here next, and in what order.

Each crate starts small, and an app turns on the features it wants. Moltis, for
example, needs cron triggers and an async store:

```toml
moonkit-schedule = { features = ["async", "cron"], git = "https://github.com/moonframehq/moonkit", rev = "..." }
```

To work on a crate beside an app, patch it to a checkout in the app's
`Cargo.toml`:

```toml
[patch."https://github.com/moonframehq/moonkit"]
moonkit-schedule = { path = "../moonkit/crates/moonkit-schedule" }
```

## What belongs here

- At least two apps use it, and their own copies go away when they adopt it.
- It depends on no app and no UI toolkit. `scripts/check-boundaries.sh` checks
  this in CI.
- It leaves storage, threads and the async runtime to the app where it can.
  Moltis and Moonframe link different SQLite versions, which cannot share one
  program, so a crate that stores in SQLite must be separate and optional.
- It builds with Rust 1.91, the oldest version these apps declare.

Nothing is frozen yet: pin a commit.

`just ci` runs what CI does. It needs the nightly toolchain, for `rustfmt`,
and Rust 1.91.
