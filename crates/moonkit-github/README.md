# moonkit-github

Keep the last good pull request answer available during outages and rate
limits. Let several readers share one GitHub refresh. Each app supplies its
credentials, GitHub client, trusted peers and transport. The crate has no
runtime, UI or network client.

## Choose storage

| Backend | Use | Feature |
| --- | --- | --- |
| `MemoryStore::default()` | Transient state within one process | Always |
| `JsonStore::open(directory)` | A private `github.json` and sibling lock in a local directory | `json`, default |
| `SqliteStore::open(path)` | A database with one row per PR and a metadata row | `sqlite`, default |
| `SqliteStore::in_memory()` | An isolated transient SQLite database | `sqlite`, default |
| `SqliteStore::new(connection)` | An existing rusqlite 0.41 connection | `sqlite`, default |
| `Store` | An app's own blocking persistence | Always |
| `AsyncStore` | An app's own async database, or the memory adapter | `async` |

The default build includes both durable stores. Sheprd and Moonframe can use
the bundled SQLite binding. Moltis can keep its own SQLx version by setting
`default-features = false, features = ["async"]`. Add `"json"` if needed.
Use one cache per private application profile. Run disk operations on a worker.
`SqliteStore::open` treats its argument as a literal file path, including names
like `:memory:` on systems that support them. Use `in_memory()` for transient data.

## Read a PR

1. Build an `Account` from the GitHub host and a stable, namespaced principal
   such as `user:123` or `installation:456`. Supply a non-secret grant id
   and canonical `owner/repository` to `Scope::new`. Call `scope.pull(number)`.
   Labels are cache keys. The app verifies permissions before reading,
   writing or forwarding. Never use tokens as keys.
2. Inside `Store::transaction`, use `Cache::get` to display the last successful
   snapshot, and `Cache::budget` to show any pause. Request a refresh through
   `Cache::begin` or `Request::route`. Supply the oldest acceptable observation
   time and required fields. An empty field list requests the summary.
3. Only `Refresh::Fetch` starts a GitHub call. Commit the transaction first.
   On success, submit the `Report` to `Cache::finish` with the lease, in a new
   transaction. Use `Cache::release` on failure and `Cache::record_limit` for
   quotas and retry deadlines, including when the last successful request
   exhausted the allowance. Recheck after a peer update or a lease timeout.
4. Call `invalidate` on a webhook or push, even for a PR with no local
   snapshot. Handle `Error::Capacity` by retrying once a slot is free.
   Drop the affected scope on access
   changes and call `forget_account` at sign-out. Reject later traffic for
   revoked grants before it reaches the cache.

The [crate example](src/lib.rs) shows a blocking transaction.
A report preserves the original request start time. A summary-only read
cannot make existing details fresher. An older report for the same head,
base, state and update time can supply details if each is missing or older.
Changing any of those revision fields drops incompatible details. A newer
GitHub update wins even when its request started earlier. GitHub update times
may be up to five minutes ahead of receipt. Request starts cannot be in the
future. At matching request times complete checks win over partial checks,
unless the old checks predate an invalidation. A webhook makes every group
due until that group is read again. Use `begin` or `route` for this decision.
`Snapshot::covers` only checks coverage and timestamps.

Each observation is display data. Independently verify the current head
and authority before taking action.

## Coordinate a fleet

Give `Request::route` the same unique, totally ordered ranks on all computers.
Include only online members authorized for those fields and able to make
the read. The lowest rank handles a miss. On `Route::Forward { owner, request }`,
send the entire `ForwardedRequest` to the owner. `request.read` holds the
original `Request` with a cutoff that excludes observations at or before the
reader's last webhook. Call `ForwardedRequest::route` inside the owner's
transaction. The owner can reuse a result for the same revision or one that
supersedes it, including a newly confirmed merge. An incompatible result
still respects existing leases and pauses. Older wire
requests decode without a revision requirement. Upgrade both ends to enforce it.

If the cutoff is still in the future,
`Refresh::Paused` gives the earliest retry time. On a fetch the owner retains the
lease, fetches once and sends the report to interested recipients. Recipients
check the authenticated sender, expected key and grant before `Cache::observe`.
Share account limits separately. Transport must bound frames before decoding,
preserve observation times and handle clock skew. A changed roster can
select a replacement. Disconnected groups may each refresh once.

## Supply another backend

Implement `Store::transaction` or `AsyncStore::transaction_async` with an
exclusive transaction spanning load, callback and commit. Load with
`Cache::decode` or start with `Cache::default()` for missing data. Invoke the
callback once. Commit `Cache::encode` atomically on success and roll back on
callback error. Distinguish a visible commit whose durability is uncertain.
For example, `JsonStore` returns `Error::Committed` if the directory sync fails
after rename on Unix. Reload before retrying. If the transaction claimed a
refresh, wait for its expiry or a result before trying again.

An unreadable or newer format returns a typed error. Preserve the file
for recovery. Original v1 entries lacking receipt times retain their summaries
and quotas, but need new detail reads because the old writer could carry
approvals and checks across revisions. Impossible claim deadlines, exhausted
generation counters and unrepresentable webhook cutoffs fail validation.
If a webhook is more than five minutes ahead of the supplied time, refresh
returns `Error::Invalid`. Check the clock or discard the affected scope with
`forget_scope` after preserving the data.
[Tests](tests/store.rs) exercise the contract with a custom adapter and the
built-in stores.

Each claim has a random identifier and a generation, both saved across
reopens. A lease cannot complete another store's independent claim. A claim
expires 30 seconds after issue. A reader whose clock is up to five minutes
behind a validated issue time still honors that lease until its expiry.
The cache holds at most 512 PRs, evicting
the oldest observations under pressure, and hides summaries after 24 hours.
When only the byte limit is reached, the entry keeps the update time, state
and request start so a delayed read cannot undo a merge.
The versioned encoding is capped at 32 MiB, including space reserved for
keys, leases and quotas. JSON rewrites the file on change. SQLite writes
only changed slots and reloads after a commit from another connection.

Up to 512 live rate records fit across accounts. A pause or exhausted
quota can displace the soonest-expiring nonblocking counter. If all slots
are blocking, `record_limit` returns `Error::Capacity`. Honor the new pause
in the caller until its deadline and retry recording when a slot expires.
