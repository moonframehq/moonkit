//! Inputs to the protocol can include credentials, even on error.
#![allow(clippy::unwrap_used)]

use {
    moonkit_oauth::{
        Client, Discovery, Entropy, Error, Grant, Loopback, Registration, SignIn, Tokens,
        UnixMillis,
    },
    std::error::Error as _,
};

const ISSUER: &str = "https://issuer.example";
const SECRET: &str = "synthetic-private";

#[test]
fn a_json_type_mismatch_never_echoes_the_input_in_diagnostics() {
    let bad = br#""synthetic-private""#;
    for error in [
        Client::from_google_file(bad).unwrap_err(),
        Tokens::decode(200, bad).unwrap_err(),
        Discovery::decode(ISSUER, 200, bad).unwrap_err(),
        Registration::decode(201, bad).unwrap_err(),
        Tokens::decode(
            200,
            br#"{"access_token":"abc","token_type":"bearer","expires_in":"synthetic-private"}"#,
        )
        .unwrap_err(),
    ] {
        let source = error.source().unwrap();
        assert!(!format!("{error} {error:?} {source} {source:?}").contains(SECRET));
        assert!(source.source().is_none());
    }
}

#[test]
fn debug_omits_urls_login_hints_and_extra_values_throughout_sign_in() {
    let body = br#"{"issuer":"https://issuer.example",
        "authorization_endpoint":"https://issuer.example/auth?tenant=synthetic-private",
        "registration_endpoint":"https://issuer.example/register?tenant=synthetic-private",
        "token_endpoint":"https://issuer.example/token?tenant=synthetic-private"}"#;
    let found = Discovery::decode(ISSUER, 200, body).unwrap();
    let server = found.server();
    let request = SignIn {
        client: Client::public("id").unwrap(),
        redirect: Loopback::Ipv4
            .redirect(4567, "/cb/synthetic-private")
            .unwrap(),
        scopes: vec![],
        resources: vec![],
        login_hint: Some(SECRET.into()),
        extra: vec![("custom".into(), SECRET.into())],
    };
    let tokens = Tokens::decode(
        200,
        br#"{"access_token":"a","refresh_token":"r","token_type":"bearer"}"#,
    )
    .unwrap();
    let grant = Grant::new(tokens, UnixMillis(0), &[]).unwrap();
    let form = grant.refresh(server, &request.client, &[]);
    assert!(form.url().as_str().contains(SECRET));
    assert!(!format!("{found:?} {server:?} {request:?} {form:?}").contains(SECRET));
    let pending = request
        .start(server, Entropy {
            verifier: [1; 32],
            state: [2; 32],
        })
        .unwrap();
    assert!(!format!("{pending:?} {pending:#?}").contains(SECRET));
}

#[test]
fn oversized_inputs_are_rejected_before_json_decoding() {
    let oversized = vec![b' '; 1024 * 1024 + 1];
    for error in [
        Client::from_google_file(&oversized).unwrap_err(),
        Tokens::decode(200, &oversized).unwrap_err(),
        Discovery::decode(ISSUER, 200, &oversized).unwrap_err(),
        Registration::decode(201, &oversized).unwrap_err(),
    ] {
        assert!(matches!(error, Error::TooLarge));
    }
}
