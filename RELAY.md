# Moltis relay helper compatibility

**Use the existing clients directly.** At Moltis `11d6e554542af0870f9e43b8ed0c98b73bb12320`,
Cargo resolved both packages from one Sheprd Git revision without the archive
and path substitution in `scripts/relay-smoke/build_host.py:18–43`. Both
packages say 0.1.0 at both revisions. Pin by commit.

| Sheprd revision | Standalone Unix helper | Rust 1.91.1 |
| --- | --- | --- |
| Moltis pin `137fec72cbeac8459009d87b2e22e0b7b372b632` | Unmodified host built on 1.99.0 | Both crates require 1.99 |
| Sheprd HEAD tested `dce6736ab1dd5df3233f9ee2c37eb63567f972a8` | Unmodified host failed with E0061 on 1.100.1. Two call edits passed | Both require 1.100, also rejected on 1.99.0 |

## What to change in Moltis

- Keep the optional helper in its own Cargo workspace with a checked-in manifest
  and lock. Use `git = "https://github.com/sheprd-labs/sheprd"` and the same
  full `rev` for both dependencies. Keep relay defaults off with `client-ws`
  and `testing` as in the smoke manifest, and tunnel `tokio`. The tunnel inherits
  `publish = false`. The old lock gained just two Git source IDs. The newer
  pin also enables upstream zeroization and pulls in `zeroize_derive 1.5.0`.
- To adopt current Sheprd, raise the helper compiler and drop the second
  argument from both `stream::accept` calls in `host.rs:86,135`. The responder
  borrows the keys. Keep both authorization closures and deadlines. Compare
  Sheprd `crates/sheprd-remote-control/src/relay/serve.rs:78–90`. The relay
  listener API needed no edits. In `fixture.rs:81` use `stream::TunnelIo`.
- Keep the shared daemon wire module, 128-byte identity file and grant authority
  in Moltis. Keep the relay service and Apache-2.0 clients upstream. Include
  Sheprd's license and applicable NOTICE attribution when distributing.
  No Moonkit dependency, cryptographic change or node gateway migration is needed.

## Offline evidence

[The check](scripts/check-relay.py) built the helper and test peer in debug
mode on Apple Silicon. All four host and peer combinations passed, including
both mixed-version directions. The peer runs a real loopback relay and the
fixture calls `host::run` with that endpoint. The production binary has a
hosted endpoint and is compiled only.

The check strengthens temporary copies of Moltis's `test_host.py` and
`fixture.rs`. Each case uses new keys, a private home and a real gateway.
Once the gateway reports `Confirm` and rejects a stale approval, the controller
asks the peer to dial with its permanent key. The controller waits for the peer
to verify `Offline` before approving. After approval, the peer requires HTTP
403 for an authenticated `GET /api/sheprd-relay/status` and 401 for anonymous
GraphQL. The check also covers cancellation, transcript and grant receipts,
scoped GraphQL, gateway restart with the saved identity, chat, a 2 MiB + 1
upload, live revocation and refused redial.

This covers the helper path. The separate `run.py --pairing-only` probe needs
additional work before changing its pin. Besides the same accept and stream
type edits in `probe.rs` and `pairing.rs`, `pairing.rs:142–146` joins both
handshakes before sending data. Current `sheprd-tunnel/src/stream.rs:118–143`
waits for authenticated application bytes. Run acceptance concurrently with
the first dialer write, as the independent fixture does. Keep the existing wire
payload. Hosted service, release packaging and that separate probe were not tested.

## Reproduce on macOS

The check requires macOS with `/usr/bin/sandbox-exec`. It restricts the driver
and its children to loopback connections and exits before building on unsupported
systems.

Use the Moltis revision above, Python 3.12+, installed Rust toolchains
`1.91`, `1.99.0`, `1.100.1` and cached Cargo sources including both Git pins.
Supply a trusted gateway built from that Moltis revision. In a disposable copy
of Moltis I used its pinned `nightly-2026-06-20` with
`CARGO_PROFILE_DEV_STRIP=none CARGO_PROFILE_DEV_DEBUG=0 cargo build --frozen -p moltis --no-default-features --features graphql,agent,tls --bin moltis`.
The driver passes `--no-tls`, which requires compiling the TLS flag.

Set `MOLTIS` and `DAEMON` to the checkout and executable, then run from Moonkit.

```sh
uv run --offline --no-project --no-config python -B scripts/check-relay.py "$MOLTIS" "$DAEMON"
```

If the Git pins exist only in a full local Sheprd checkout, this is how I
seeded a disposable Cargo home on APFS before the command above. Set `SHEPRD`
to the checkout. The cache directory name is specific to Cargo and the URL
above. Cargo creates its own checkouts offline. No app source is vendored.

```sh
cache=$(mktemp -d)
db="$cache/git/db/sheprd-24f6d61734982084"
mkdir -p "$db" "$cache/registry"
cp -cR "$HOME/.cargo/registry/index" "$cache/registry/"
ln -s "$HOME/.cargo/registry/cache" "$cache/registry/cache"
cp -cR "$SHEPRD"/.git/{objects,refs,HEAD,packed-refs} "$db/"
export CARGO_HOME="$cache"
```
