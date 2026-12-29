# Moonkit

Rust crates shared by [Moonframe](https://github.com/moonframehq/moonframe),
[Moltis](https://github.com/moltis-org/moltis) and
[Sheprd](https://github.com/sheprd-labs/sheprd). They hold state and rules and
draw nothing, so each app puts its own interface on them. You do not need
Moonframe to use them.

| Crate | What it does |
| --- | --- |
| [`moonkit-agent-talk`](crates/moonkit-agent-talk) | What coding agents, their sub-agents and you say to each other, read from Claude Code's and Codex's logs, and a clock to replay it |
| [`moonkit-luau`](crates/moonkit-luau) | The sandboxed Luau state scripts run in: safe libraries, memory and instruction limits, frozen globals |
| [`moonkit-memory`](crates/moonkit-memory) | Finding notes again by word, by meaning or both, and which text is safe to keep and show to an agent |
| [`moonkit-page`](crates/moonkit-page) | A web page a person and an agent share: reading it as numbered elements, acting on them, and notes on it, for any web engine |
| [`moonkit-schedule`](crates/moonkit-schedule) | When jobs run: triggers, next-run times, job states, and blocking and async `Store` traits |
| [`moonkit-time`](crates/moonkit-time) | The time type the other crates share and export again |
| [`moonkit-tokens`](crates/moonkit-tokens) | The tokens agents used and what they would cost at API prices, added up by day, agent, model, project and session |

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
