# moonkit-daytona

Build a request once and pass the response status and bytes to its
`decode` method. A request owns its path and optional JSON bytes, so the
same value works across an await or in a blocking call. Append the path
to the API root including its existing prefix. Send a JSON content type
only when `body()` is present. See the [example](src/lib.rs).

## Consumer mapping

Compared with Sheprd `2c12a8e985` in `crates/sheprd-remote/src/daytona/`
and Moltis `11d6e5545` in `crates/tools/src/sandbox/daytona.rs`.
Neither application is changed here.

| Source | Moonkit replacement | What the caller keeps |
| --- | --- | --- |
| Sheprd `api.rs:104–132` | `list()`, `SandboxId::get`, `Named::request` | Choose a name, snapshot and target. List returns the first page (limit 100) or a legacy array. Read maps 404 to `Error::Deleted`. |
| Sheprd `api.rs:46–61,134–144,158–197` | `Sandbox::readiness`, `SandboxId::start`, `delete(Missing::Status404)` | Start once if stopped, poll, cancel, time out and open SSH in the app. A start 404 stays a failure. |
| Sheprd `http.rs:66–132` | `Request::decode` and `Error` | Keep response limits, redirects, authentication and logging in the client. Status messages are single lines of up to 300 characters. |
| Moltis `daytona.rs:210–265,466–495` | `Image::request` and `Created` | Keep the 120-second timeout, session permits, proxy validation and toolbox URL construction. Use the receipt immediately without a readiness loop. |
| Moltis `daytona.rs:406–423,571–588` | `delete(Missing::BodyNotFound)` | Keep session removal and warning on failure in cleanup. Supply the failure text as UTF-8 bytes for the literal, case-sensitive check. |

`Named` always sends the string label `herdr.dev/device=true`.
`Image` sends `code-toolbox-language` only for a configured language.
Neither mode trims values or sends null for an absent option. Moltis
requires a string ID but tolerates missing or non-string hints. The
project directory wins over home, then the fallback is `/home/daytona`.

Both apps retain their API root, headers, credentials and HTTP clients.
Moltis can keep its original HTTP error wording using the status and
text it passes to the decoder. Moonkit does not retain raw failure bodies.
An empty 404 passes only Sheprd's delete rule. A 500 containing
`not found` passes only Moltis's rule. Neither rule decides when to clean up.

**Path compatibility.** Decoding preserves provider IDs as received.
Call `SandboxId::new` before using one in a route, including a toolbox route.
This preserves Sheprd's check in `api.rs:89–101` and tightens Moltis's raw
interpolation. Handle `InvalidId` explicitly for an existing resource.
Never interpret a rejected ID as evidence of deletion.

## Offline comparison

A one-time local test compiled the pure source fragments alongside the
crate, extracting the JSON construction and hint lookups from the async
method without its HTTP calls. All 833 cases agreed.

| Comparison | Cases |
| --- | ---: |
| Named and image request JSON, including empty and escaped strings | 16 + 64 |
| Sheprd segment acceptance with one appended character from U+0000 through U+00FF | 256 |
| Twelve states with four reason values, plus both listing shapes for each | 48 + 96 |
| Seven JSON types or values for each of project, home and proxy hints | 343 |
| Sheprd failure message extraction and truncation | 10 |

The [permanent tests](tests/lifecycle.rs) exercise the public API without
source checkouts, including refusal and deletion cases derived from the
callers' status branches. Run `cargo test --locked -p moonkit-daytona`.
