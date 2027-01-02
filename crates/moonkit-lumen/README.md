# moonkit-lumen

Lumen runs a coding agent behind a private ACP stdio connection. Sheprd and
Simple use separate provider profiles and keep their own credentials. The
crate has no application or UI dependencies.

| Build | Capabilities |
| --- | --- |
| Default | Versioned provider requests, responses and events using runtime-free `moonkit-llm` settings |
| `worker` | ACP worker, workspace tools, subagents, recovery and provider management |
| `local` | Worker plus a shared inference process on Unix, with GGUF and Apple Silicon MLX support |
| `store-tests` | Worker plus `durable::conformance`, the suite every durable store must pass |

Use the enums re-exported by `protocol` for model status, reasoning effort,
tuning options and auxiliary roles. Their serialized names match version 1
of the private protocol. Unknown choices are rejected when decoding.

## Integrate a helper

Implement `Platform` and call `install` once in the dedicated helper process.
Supply private directories, the initial system message, credential storage and
the application's child process policy. Only advertise a built-in MCP catalog
after checking the entire command, arguments and environment. Omit the override
to discover tools through their servers.

The embedding executable creates its Tokio runtime and picks one entry point.

- `inventory` reads the profile's ACP options without opening a session.
- `run` serves one ACP session. Shut down the runtime before calling
  `Shutdown::finish` so background tasks release their writer handles.
- `run_providers` accepts one private control request. Login callbacks and
  credentials must stay off the ACP channel, logs and shared preferences.
- On Unix, dispatch the private `moltis-local-host` argument to `run_local`
  when building with `local`. The worker launches the current executable
  with this argument and passes the profile on stdin.

Existing clients use `SHEPRD_PROVIDER_PROFILE` (`sheprd` or `simple`),
`moltis` session directories and the original ACP metadata names. Keep these
stable across upgrades. The parent owns permissions, the transcript and process
lifetime. A prepared receipt is only a hint until the final response arrives.

## Durable runs

`durable` (with `worker`) is the model of a run that outlives its worker. The
existing worker does not use it yet. This crate holds the rules, the store
traits and a store in memory. `moonkit-lumen-durable` keeps them in SQLite.

A run changes only through a `Transition`. A store commits each one whole,
after asking the pure function `decide`. A `Rejection` or `JournalFull` wrote
nothing. After any other failed commit the outcome is unknown and the writer
is closed, so open the session again and read what was saved.

Hold sessions through the async `Sessions`, `WriteSession` and `ReadSession`.
The store traits block. Put `WriteSession::generation` in every `Commit` and
approval challenge. Answers carry the generation of their challenge, so those
for an earlier worker are refused.

### Drive a run

`Driver` takes one admitted run as far as it goes, over any store. It has no
part in ACP, UI or credentials, and the session driver is meant to call it.

1. Implement `RunHost`, a `moonkit_harness::Host` that also supplies the turn
   and says what each tool call is and whether it may run twice.
2. Open the session, `submit` the frozen prompt and create a `Driver` for the
   run. Skip it if `submit` answers with a settled receipt.
3. Call `drive`, for a new run and after every restart alike. It returns the
   outcome, or what has to be answered first.
4. Answer each `Review` with its own call, then `drive` again.

| `Review` | What it means | Answered by |
| --- | --- | --- |
| `Held` | The session may have lost records, or history changed under a run | `release`, before the others |
| `Unconfirmed` | This run was active before a reset | `confirm_run` or `stop` |
| `Attempt` | A model request may have been billed | `ask_again` or `stop` |
| `Effect` | An action may have run, perhaps one of another run | `resolve`, with what was found out |

Dropping the future of `drive` leaves the run as a crash would, to continue
later. `stop` ends it for good: the request in flight is dropped, a tool that
is running may end, and the rest never starts. `Host::cancelled` also stops the
run, but drops running tools, which leaves their actions uncertain. Use
`WriteSession::abandon` before opening the same session again in one process.

A run stopped during its first request leaves nothing in the conversation, not
even its prompt. Once it got a response it stays there, even if no call ran:
the next request holds the stopped prompt, the response and a result for every
call.

A run whose time is up ends at once, even if a request or an action is then
uncertain. Time spent on a request whose answer was lost counts too, unless the
worker died with it. Ending a run needs no provider and no time, so `stop` also ends one
whose account was removed.

The log says for every message which provider, model, history scope and account
it was for. Its hidden parts go to that one alone, in this run and in later
ones. The driver puts the account into the scope, because two keys of one
endpoint look the same otherwise. `RunHost::account` names it. If that returns
`None`, no later run gets the hidden parts, and a run that already got a
response can only be stopped after a restart or a review. `Host::strip_notes`
removes what the application itself hid in prompts.

An attempt covers one call to a provider. If its client can retry or route by
itself, those requests share the attempt. A summary for compaction is an
attempt of its own, but its text is never saved: only the provider it was made
for may see it. If the worker dies before the run is done with it, the next one
makes it again without asking. That costs a request and changes nothing else.
`Run::usage` counts both. Requests of a child agent belong to the tool call that
started it. The memory pass before compaction is off in a driven run.

### What is saved

A conversation is one log that only grows. Each commit adds what is new to it,
and writes the runner's state over the last one, with no message but a response
whose calls are open. So a
round costs the same late in a run as early, and so does a prompt late in a
conversation.

| Record | Key | Written |
| --- | --- | --- |
| `Entry`, one `TranscriptRecord` | conversation, head | Once, and never changed |
| `ConversationState::Live`, with `head` and `log` | conversation | With every addition. `log` is the name of the whole log, a `Transcript` |
| `Checkpoint`, a `RunState::to_step` | run | With every step. Needs the entries up to its head |
| `Kept`, a result or an old intent | run, task | When its call settles. Deleted in the commit that ends the batch |
| `Effect` | effect | When its call is dispatched and when it settles. Every commit reads the open ones |
| `EffectEvidence` | effect | Once. Deleted when its effect settles |
| `Run` | run | With every step. Ids and states only |

`Entry`, `Checkpoint` and `Kept` are a header and a payload. Save the header
with serde, and the version and bytes of the payload as they are. Evidence is
only a payload.

An `Addition` carries the new entries together with the log's new name, and
commits with the step that counts on them. The next run continues from that
name. A hard reset takes all of them back to the same commit. If it did not,
the runner would refuse the log, because its name covers every byte.

`MemoryStore::bytes_written` counts what commits write, to notice growth.

### What the driver does at each step

`Driver` does this between `moonkit-harness` and the store. Nothing is sent or
run until the commit before it returned.

| When | Commit | Notes |
| --- | --- | --- |
| A prompt arrives | `Admit` | Store its attachments first with `store_content`. On `Settled` or `AnswerExpired`, answer without a model. The runner has no state before its first response, so save a payload that says so, and after a crash start again from the log and the prompt. |
| Before each provider request, retries and fallbacks included | `BeginAttempt` | Do this in the `LlmProvider` given to the runner. Send only the attempt it numbers. |
| A request certainly was not accepted | `RecordAttempt` with `NotAccepted` | Without a state the last saved one stays. |
| A request ended in any other failure | `RecordAttempt` with `Uncertain` | It may be billed. The run waits for `ResolveAttempt`. |
| `RunRecorder::record` with `NextStep::RunTools` | `RecordAttempt` with `Responded`, the state and its records | No tool may run before this. The first one adds the prompt to the log. |
| `RunRecorder::tool_intended` | `IntendTool` | Its evidence is the `ToolIntent`, which holds the private arguments. Dispatch follows at once, so check for Stop here. |
| `RunRecorder::tool_settled` after an intent | `RecordTool` | Its result is the `SettledTool`. A timeout or a lost reply is `Uncertain`, whatever the model is told. For a call that may run twice the model goes on and nothing stays open. |
| A worker was dropped during a call, and its session goes on | `DropRead` for a read, `RecordTool` with `Uncertain` for the rest | A read then runs again. After a restart `IntendTool` alone is enough. |
| `RunRecorder::tool_settled` without an intent | `RefuseTool` | Refused, or a search of the tool catalog. Neither acts on anything. |
| `RunRecorder::record` with `NextStep::CallModel` | `Advance` with the state and its records | After a response without tools, `RecordAttempt` takes both instead and `Advance` nothing. An unsettled call refuses this. Return an error to end the turn, and leave the run for review. |
| The runner returns its answer | `RecordAttempt`, then `Finish` with `Completed` | The first carries the answer and the records of `RunRecorder::finished`, so a crash between them asks for nothing again. Acknowledge only after the second. |
| Waiting for a person or a signal | `Park`, later `Wake` | No worker is needed between them. |
| Stop | `Stop`, drain, `Finish` with `Cancelled` | Acknowledge after the first. Keep recording what was running. Check for Stop and dispatch in one place, so no dispatch slips in after it. |
| The turn failed | `Finish` with `Failed` | |

### Ending a run with unfinished calls

The log has what led to a batch, but not the batch. So `Finish` of a stopped or
failed run is refused with `HistoryMissing` until an addition closes its last
batch, whether or not any call ran. `Advance` and `Completed` follow the same
rule, as they delete the results too. `RunState::close_recorded` makes it from the
checkpoint, without a provider, tool or time left: the response, and one result
for every call in the model's order. Settle every certain result first, from
its `Kept` record. `Task::told` says which those are. Give it the effects loaded
with the run.

| Call | Result to write |
| --- | --- |
| Has a certain outcome | Its own, from its `Kept` record |
| Never dispatched | `Told::notice`: it did not run |
| May have run | `Told::notice`: the outcome is unknown. Never the timeout or error its host reported. |

Its effect stays open and blocks the session until someone resolves it. History
is not rewritten then, so tell the next run what was found.

If the checkpoint, the log or a kept result cannot be read, perhaps because
another version wrote it, nothing can close the batch. Finish with `Unreadable`.
It frees the conversation and holds the session with `Records`, because no later
run learns that the calls may have run. Show the person what they were.

If something else changed the conversation under the run, nothing can follow
it. `Finish` then works without an addition. Commit `Hold`, and show the person which
calls ran.

### Opening a session again

Opening never starts work. Read `conversations` for active runs, then:

- `Cancelling`: drain, then finish.
- `Requesting` under another generation: review it before asking again.
- `Responded`: resume from the checkpoint. Give every settled call back with
  `RunState::settle`, so only the others run. Pass interrupted reads to
  `RunState::retry` if both policies allow. Each other interrupted call is
  resolved by itself. One found not to have happened keeps its old intent as a
  `Kept` record. Pass that to `RunState::retry` as well, or the time and
  children it used are forgotten. For a call whose intent a reset lost,
  `RunState::found` makes the result.
- `Ready`: resume from the checkpoint.

Read the log up to the checkpoint's head and pass both to
`RunState::from_step`. Without a state yet, `Past::from_log` and `run_after`
start the run. Count `Run::lost_ms` last, with `spend`.

After a hard reset the session is held. The log may have lost its last
records, which leaves no trace of them: a run in `Ready` may already have sent
its next request and been billed, a read may have run, and a Stop may be gone.
Actions in the journal are still listed.

A session held with `DatabaseLost` may only have had its database moved. Before
offering `Release`, tell the person that the next open afterwards removes the
old attachments, so a moved database has to be put back first.

`Release` is the person's answer about the session. It continues no run that
was active before the reset. Every step that takes such a run further is
refused with `RunUnconfirmed` until `ConfirmRun` records the person's choice
for that run. The choice counts until the next reset. Stopping or failing the
run and resolving its requests and effects need no choice. Runs admitted after
the release do not either, and a crash without a reset asks for nothing.

Commit `ConfirmRun` only for a choice the person made for that run, after
showing:

- its prompt, its last saved step and when the reset was noticed
- that its next model request may have been sent and billed already, and that
  continuing sends it again
- that a Stop may have been lost, with a choice to stop it now

`ConfirmRun` settles no request or effect that is known to be uncertain. A
parked run refuses `Wake` until it is confirmed, so keep the signal, or check
what it waits for again afterwards.

## Session recovery

A worker can resume existing v1 JSON snapshots. It saves the first answer
as a snapshot. For ordinary follow-ups it appends only the new messages and
a pair of checkpoint IDs to the same private file, then syncs the file before
reporting success. The session lock covers the write even if the client exits.
The separate `.turn` journal remains display-only.

Each appended JSON record starts with a record separator (0x1e) and ends
with a newline. Resume checks the chain of checkpoint IDs and discards only
an incomplete final record. The next save after 128 appends replaces the
file with an atomic snapshot. Tool checkpoints, changed history, provider
changes and large records also use snapshots. The file still has a 64 MiB
limit.

Deploy a compatible worker everywhere a profile can be resumed. Older
workers reject files with appended records. Keep the whole file together
during backup or migration, including the suffix after the first JSON value.

The implementation was extracted from Sheprd under the [Apache License 2.0](SHEPRD-LICENSE).
