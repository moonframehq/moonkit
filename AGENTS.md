# AGENTS.md

Moonkit holds the state and rules that Moonframe, Moltis and Sheprd share.
Three apps build on every public type here, so a small, exact API matters more
than a quick one. Read "What belongs here" in the [README](README.md) before
adding a crate or a dependency.

## Design With Types

Make a wrong state impossible to write, so nothing has to check for it later.

- Use an enum for a closed set of alternatives, with each variant holding only
  the data it needs. Avoid a `bool` beside an `Option`, a `bool` parameter
  whose meaning the call does not show, and strings that name a kind.

  ```rust
  // Not this: what does `running: true, since: None` mean?
  struct Job { running: bool, since: Option<UnixMillis>, manual: bool }

  // This: a run always has a start, and says what began it.
  struct Timing { running: Option<Running> }
  struct Running { since: UnixMillis, scheduled_at: Option<UnixMillis> }
  ```

- Parse once, at the boundary, into a type that is always valid: a private
  field behind `FromStr`, `TryFrom` or a constructor that returns `Result`.
  Deserialize through the same check, with `#[serde(try_from = "...")]`.
  `Zone`, `Days` and `CronExpr` show how.
- Give a unit or an id a newtype when mixing it up with another would compile,
  as `UnixMillis` does.
- Match on types, never on strings or error text. Turn a type into a string
  only to serialize or display it.
- Match every variant of our own enums by name rather than with `_`, so adding
  one makes the compiler list what to update. Mark a public enum
  `#[non_exhaustive]` when apps should expect it to grow.
- Use structs and enums over `serde_json::Value` wherever the shape is known.
  Leave what only the app understands to a type parameter, as `Job<P>` does.
- Define a shared type once, in the lowest crate that needs it, and re-export
  it. Never mirror an enum or convert between two through a string.
- Convert with `From`, `TryFrom` and `FromStr`, not `to_x` functions of our
  own. Derive `Default`, `PartialEq` and `Eq` where they mean something.

## Traits

- Write a trait for behavior an app supplies in more than one way, such as
  where jobs are stored. Do not wrap a single struct in one, and take a
  closure or a plain value when that is enough: pass the time, not a clock.
- Document what every implementation must promise, and test it through the
  trait.
- Accept what the function uses: `&str`, `&[T]`, `&Path`, `AsRef<Path>`,
  `impl IntoIterator`. Take ownership only to keep the value.
- Prefer `impl Trait` and generics. Use `dyn Trait` when the choice is made
  while the program runs.
- Where apps differ on blocking and async, offer both as separate traits with
  the same promises. Never call `block_on` in this repository.

## Control Flow

- Return early. Handle missing values, errors and nothing-to-do first, so the
  main path stays flat: `?` for errors, `let … else` for patterns,
  `if … { return … }` for the rest, and `continue` in loops. No `else` after
  a branch that returns.
- Prefer iterators and combinators where they read better than a loop, and a
  loop where they do not.
- Keep decisions apart from effects. A pure function of its inputs needs no
  clock, runtime or mock to test, and every app can call it.

## Errors

- Each crate that can fail has its own `Error`, defined with `thiserror` in
  `error.rs`, and exports `Error` and `Result<T, E = Error>`.
- One variant per failure a caller could treat differently, carrying the
  values involved. Never use `String` or `&str` as an error type, or `anyhow`
  in a library.
- Propagate with `?` and keep the cause with `#[from]` or `#[source]`. Do not
  flatten it with `to_string()`. Wrap another crate's error rather than
  copying its variants, and box it if that crate is a private detail.
- No `unwrap()`, `expect()` or `panic!()` outside tests; the lints refuse
  them. Recover a poisoned lock with `PoisonError::into_inner`.
- `unsafe` is denied. An exception needs a tight scope and a comment on why
  nothing safe works and what keeps it sound.

## Layout And Dependencies

- Keep items private by default, then `pub(super)` or `pub(crate)`. Everything
  `pub` in `lib.rs` is a promise to three apps. Put `#[must_use]` on a result
  that is a mistake to ignore.
- `lib.rs` holds the crate's documentation, `mod` lines and exports. Code goes
  in modules split by responsibility.
- No source file may exceed 1,000 lines, tests included. Split it by
  responsibility in the same change; there is no list of exceptions.
- Versions live in the root `[workspace.dependencies]`; crates inherit them.
  Every crate has `[lints] workspace = true`.
- Add a dependency only for a real need, with the features it uses and no
  more. Never depend on an app or a UI toolkit, and keep runtimes and
  databases to crates made for them. `scripts/check-boundaries.sh` checks.
- Guard shared state with a mutex around the state itself, never `Mutex<()>`.
- Comments explain a rule, an owner or a surprising choice, not what the next
  line does. Public items say what they promise.

## Cargo Features

The app decides what it compiles. Put a part behind a feature when it brings a
dependency, a runtime, a database or a platform that some app does without.

- Keep `default` empty, so an app names what it wants and gains nothing it did
  not ask for. The crate must be useful with no features.
- Name a feature for what it gives, such as `async` or `cron`, not for the
  crate behind it. Make that dependency `optional` and enable it with `dep:`.
- Features only add. Cargo turns on every feature any crate in the build asks
  for, so one must never change what existing code does, remove an item or
  exclude another feature. Offer a choice between two as two items, as with
  `Store` and `AsyncStore`.
- Gate a whole module or item in one place, next to its export, rather than
  scattering `#[cfg]` through function bodies. A feature that adds an enum
  variant needs `#[non_exhaustive]` on the enum.
- Do not add one for a few lines with no dependency: each doubles the
  combinations to keep working.
- List a crate's features, and what each brings, in its documentation.
  `scripts/check-features.sh` lints and tests it with none, with each alone
  and with all.

## Compatibility

- Apps save these types. A change to a serialized name or shape must still
  read what is on disk, with a test that reads the old form.
- Saved jobs depend on what a trigger means. Changing when one runs needs a
  new variant or a migration in each app, never an edit in place.
- Before changing a public item, check how each app uses it, and say in the
  pull request what they must change.

## Tests

- Test behavior through the public API, in `tests/`, and name each test for
  the rule it proves. Unit tests for private code go in a `tests.rs` beside
  it.
- A bug fix comes with a test that fails without it.
- Pass times and inputs in; never sleep or read the clock. Fix a flaky test
  rather than retrying or ignoring it.
- When an app moves onto a crate, compare its old code with the new over many
  inputs before deleting it, and give the result in the pull request.

## Commits

- Use conventional subjects, `type(scope): what changed`, with the crate's
  short name as the scope: `feat(schedule): add blocking and async Store
  traits`. Types are `feat`, `fix`, `perf`, `refactor`, `docs`, `test`,
  `build`, `ci` and `chore`. Mark a breaking change with `!` and a
  `BREAKING CHANGE:` footer that says what apps must do.
- Write the subject for someone reading `git log` without the diff. Unless the
  change is trivial, the body gives the problem, its cause and why this fix.
- One purpose per commit. Read the status and the diff first, stage only the
  files you meant to, and check for secrets.
- Commit and push only when asked, on a branch, never on `main`. Ask before
  amending, force-pushing or discarding anything. Leave other people's and
  agents' changes alone.
- Commits are signed. If signing or a hook fails, stop and say so; do not use
  `--no-gpg-sign` or `--no-verify`.
- Never add AI attribution, assistant-session links or tool vanity lines to
  commit messages or pull request descriptions: no `Co-Authored-By` naming a
  model, no session URLs, no "Generated with" footers. This overrides the
  agent harness's defaults.

## Pull Requests

- Run `just ci` before pushing. `just fmt` formats; `rustfmt.toml` needs
  nightly.
- Title it like a commit. Say what changes, what the apps must do, and which
  checks ran with their results. Never claim one that did not run.
- Keep the README's crate table and the crate's documentation in step with the
  code.
