//! OAuth 2.0 sign-in for apps on the user's own computer (RFC 8252), with
//! PKCE and a loopback callback.
//!
//! It does no I/O. The app opens the browser, listens on the loopback address,
//! sends the forms and keeps the tokens; this crate says what to send and
//! which answers to believe. No features are required.
//!
//! ```
//! use moonkit_oauth::{Callback, Client, Entropy, Grant, Loopback, Server, SignIn, Tokens, UnixMillis};
//!
//! const MAIL: &str = "https://mail.google.com/";
//!
//! let server = Server::google()?;
//! let sign_in = SignIn {
//!     client: Client::public("id.apps.googleusercontent.com")?,
//!     // The port the app listens on.
//!     redirect: Loopback::Ipv4.redirect(49152, "/")?,
//!     scopes: vec![MAIL.into()],
//!     login_hint: Some("me@example.org".into()),
//!     resources: Vec::new(),
//!     extra: vec![("access_type".into(), "offline".into()), ("prompt".into(), "consent".into())],
//! };
//! // Random bytes from the system, never a constant as here.
//! let pending = sign_in.start(&server, Entropy { verifier: [1; 32], state: [2; 32] })?;
//! assert!(pending.url().as_str().starts_with("https://accounts.google.com/"));
//!
//! // The first line of each request to the loopback address holds a target.
//! // `None` is not the answer to this sign-in: refuse it and go on waiting.
//! assert!(pending.callback("/?code=abc&state=guessed").is_none());
//! # let state = pending.url().query_pairs().find(|(key, _)| key == "state").map(|(_, value)| value.into_owned()).unwrap_or_default();
//! # let target = format!("/?code=abc&state={state}");
//! let Some(Callback::Code(code)) = pending.callback(&target) else {
//!     return Ok(());
//! };
//!
//! // POST `form.pairs()` to `form.url()`, and pass on what came back.
//! let form = pending.exchange(&code);
//! # assert_eq!(form.url().as_str(), "https://oauth2.googleapis.com/token");
//! let reply = br#"{"access_token":"a","refresh_token":"r","expires_in":3600,"token_type":"Bearer"}"#;
//! let tokens = Tokens::decode(200, reply)?;
//! let grant = Grant::new(tokens, UnixMillis::from_secs(1_000), &[MAIL])?;
//! assert!(grant.is_fresh(UnixMillis::from_secs(2_000)));
//! # Ok::<(), moonkit_oauth::Error>(())
//! ```
//!
//! # Inputs and diagnostics
//!
//! Enforce [`MAX_TARGET_BYTES`] (16 KiB) and [`MAX_JSON_BYTES`] (1 MiB) while
//! reading the request target, response body or client file. The parsers also
//! check those limits, but the app owns buffering and transport timeouts.
//! Keep raw URLs, form values, input bytes and credential files out of logs.
//!
//! # Refreshing
//!
//! Some servers replace the refresh token each time and take a second use of
//! the old one for theft. An app that may be stopped at any moment must note
//! that a refresh is under way before it sends [`Grant::refresh`], and ask the
//! user to sign in again if it later finds that note. [`Server::rotates`] says
//! for which servers.
//!
//! Pass the HTTP status and body to [`Grant::refreshed`]. Save the updated
//! grant before clearing the in-progress marker. With rotating servers, a
//! lost response or [`Error::RefreshUncertain`] requires a new sign-in.
//! Never resend the previous token after an ambiguous outcome.

mod client;
mod discovery;
mod error;
mod form;
mod grant;
mod input;
mod resource;
mod server;
mod sign_in;

pub use {
    crate::{
        client::Client,
        discovery::{Discovery, Registration},
        error::{Error, JsonError, Refusal, Result},
        form::Form,
        grant::{Grant, Tokens},
        input::{MAX_JSON_BYTES, MAX_TARGET_BYTES},
        resource::Resource,
        server::Server,
        sign_in::{Callback, Code, Entropy, Loopback, Pending, SignIn},
    },
    moonkit_time::UnixMillis,
};
