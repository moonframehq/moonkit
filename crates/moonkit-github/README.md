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
A changed head removes old checks.
Each observation is display data. Independently verify the current head
and authority before taking action.

## Coordinate a fleet

Give `Request::route` the same unique, totally ordered ranks on all computers.
Include only online members authorized for those fields and able to make
the read. The lowest rank handles a miss. Forward the request to that member,
which runs the same decision inside its store transaction. It retains the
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
error. An unreadable or newer format returns a typed error. Preserve the file
for recovery. [Tests](tests/store.rs) exercise the contract with a custom
adapter and the built-in stores.

A claim expires in 30 seconds. The cache holds at most 512 PRs, evicting
the oldest observations under pressure, and hides summaries after 24 hours.
The versioned encoding is capped at 32 MiB, including space reserved for
keys, leases and quotas. JSON rewrites the file on change. SQLite writes
only changed slots and reloads after a commit from another connection.
