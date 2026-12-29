# Moonkit machine

The v1 JSON contract spoken by Sheprd's macOS and Linux VM agents. No
optional features. This is an independent implementation of the wire
behavior in Sheprd's Apache-2.0 `sheprd-machine-protocol` (dce6736ab1)
and its Swift agent, including the older revision pinned by MIT-licensed
Moltis (Sheprd 6b6d0d3984, Moltis 11d6e5545, `protocol/src/guest.rs`).

Use one connected stream per request. Both messages carry a four-byte
big-endian length followed by UTF-8 JSON. [exchange] and [exchange_with_auth]
reject JSON bodies over 1 MiB, including any auth token, before writing
the length. The host bounds replies at 64 MiB. The app chooses
the endpoint, sets deadlines and handles binary frames after [StreamReply].
A lost reply leaves the outcome unknown. Never replay a write automatically.

```rust
use moonkit_machine::{Hello, Request, Result, exchange, parse};
use std::io::{Read, Write};

fn inspect(connection: impl Read + Write) -> Result<Hello> {
    let reply = exchange(connection, &Request::Hello)?;
    parse(&reply)
}
```

Gateways must bound the body before buffering it. Use [parse_value] for an
owned object or [parse] for raw JSON. Both require an object with `ok: true`
before decoding a payload. Serializing a payload alone omits the envelope.
Moltis keeps its outer `input` object, input allowlist and `preview` flag.
Its Mac readiness check requires version 1, positive width, height and
scale, and both native grants. [Hello::permissions] also accepts generic
capabilities, so it cannot replace that check. Preview requires explicit
support and native capture permission but can work without input access.

## Screenshot adapter

Replace `picture.decode_png()` in the host with the following adapter using
the host's existing strict standard base64 decoder. Keep decode failures
distinct from [Error::NotPng]. Validate before saving or forwarding.
[Picture::validate_png] checks the PNG header and declared dimensions only.

Pass `|s| STANDARD.decode(s)` with the caller's `base64::Engine` trait
and `base64::engine::general_purpose::STANDARD` in scope.

```rust
use moonkit_machine::{Error, Picture, Result};

fn decode_png<E>(picture: &Picture, decode: impl FnOnce(&str) -> Result<Vec<u8>, E>)
    -> Result<Vec<u8>>
where
    E: std::error::Error + Send + Sync + 'static,
{
    let bytes = decode(&picture.png)
        .map_err(|cause| Error::Picture(Box::new(cause)))?;
    picture.validate_png(&bytes)?;
    Ok(bytes)
}
```

Moltis's protocol crate currently gets the decoder transitively. Supply
it from a caller that already depends on base64 or opt into the app's
workspace dependency alongside its guest feature. Map a failed
[parse_value] to `Unavailable`. Before decoding,
reject `picture.png.len() > encoded_limit` or
`u64::from(picture.width) * u64::from(picture.height) > 16_777_216` as
`TooLarge`. Map either adapter failure to `Invalid`. Keep the original
encoded string alongside the checked bytes.
