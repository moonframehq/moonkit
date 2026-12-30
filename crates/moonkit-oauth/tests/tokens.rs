//! The server's half: tokens, refusals and what it says of itself.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use {
    moonkit_oauth::{
        Client, Discovery, Error, Grant, Loopback, Refusal, Registration, Server, Tokens,
        UnixMillis,
    },
    secrecy::ExposeSecret as _,
};

const NOW: UnixMillis = UnixMillis(1_000_000);

fn tokens(json: &str) -> Tokens {
    Tokens::decode(200, json.as_bytes()).unwrap()
}

fn first() -> Grant {
    let reply = r#"{"access_token":"a1","refresh_token":"r1","expires_in":3600,"token_type":"Bearer","scope":"mail other"}"#;
    Grant::new(tokens(reply), NOW, &["mail"]).unwrap()
}

#[test]
fn a_grant_keeps_its_refresh_token_until_another_comes() {
    let grant = first();
    assert_eq!(grant.expires_at(), UnixMillis(NOW.0 + 3_600_000));
    let server = Server::microsoft().unwrap();
    let kept = r#"{"access_token":"a2","expires_in":10,"token_type":"bearer"}"#;
    let grant = grant
        .refreshed(&server, 200, kept.as_bytes(), NOW, &["mail"])
        .unwrap();
    assert_eq!(grant.access().expose_secret(), "a2");
    assert_eq!(grant.refresh_token().expose_secret(), "r1");
    let rotated = r#"{"access_token":"a4","refresh_token":"r2","token_type":"bearer"}"#;
    let grant = grant
        .refreshed(&server, 200, rotated.as_bytes(), NOW, &[])
        .unwrap();
    assert_eq!(grant.refresh_token().expose_secret(), "r2");
}

#[test]
fn a_token_is_renewed_before_it_ends() {
    let grant = first();
    assert!(grant.is_fresh(NOW));
    assert!(grant.is_fresh(UnixMillis(NOW.0 + 3_600_000 - 90_001)));
    assert!(!grant.is_fresh(UnixMillis(NOW.0 + 3_600_000 - 90_000)));
    // Neither a clock nor a server that is far off overflows.
    let far = format!(
        r#"{{"access_token":"a","refresh_token":"r","expires_in":{},"token_type":"bearer"}}"#,
        u64::MAX
    );
    let grant = Grant::new(tokens(&far), UnixMillis(i64::MAX), &[]).unwrap();
    assert!(!grant.is_fresh(UnixMillis(i64::MAX)));
}

#[test]
fn a_sign_in_that_falls_short_is_refused() {
    let reply = |rest: &str| {
        tokens(&format!(
            r#"{{"access_token":"a","token_type":"bearer","expires_in":9{rest}}}"#
        ))
    };
    let lasting = r#","refresh_token":"r""#;
    let less = Grant::new(reply(&format!(r#"{lasting},"scope":"mailbox""#)), NOW, &[
        "mail",
    ]);
    assert!(matches!(less, Err(Error::Scope)));
    // Not said is as asked.
    assert!(Grant::new(reply(lasting), NOW, &["mail"]).is_ok());
    assert!(matches!(
        Grant::new(reply(""), NOW, &[]),
        Err(Error::NotLasting)
    ));
}

#[test]
fn a_reply_without_a_usable_token_is_refused() {
    for bad in [
        r#"{"access_token":"","token_type":"bearer"}"#,
        r#"{"access_token":"a","token_type":"mac"}"#,
        r#"{"access_token":"a","token_type":"bearer","expires_in":0}"#,
    ] {
        assert!(matches!(
            Tokens::decode(200, bad.as_bytes()),
            Err(Error::Token)
        ));
    }
    assert!(matches!(
        Tokens::decode(200, b"<html>"),
        Err(Error::Reply(_))
    ));
}

#[test]
fn only_a_grant_that_is_gone_needs_the_user() {
    let refused = |status, body: &str| Tokens::decode(status, body.as_bytes()).unwrap_err();
    let gone = refused(400, r#"{"error":"invalid_grant","error_description":"x"}"#);
    assert!(gone.needs_sign_in());
    for (status, body, why) in [
        (401, r#"{"error":"invalid_client"}"#, Refusal::InvalidClient),
        (
            503,
            r#"{"error":"temporarily_unavailable"}"#,
            Refusal::Unavailable,
        ),
        (502, "<html>invalid_grant</html>", Refusal::Unknown),
        // A redirect is no reply.
        (302, "", Refusal::Unknown),
    ] {
        let error = refused(status, body);
        assert!(!error.needs_sign_in(), "{error}");
        assert!(
            matches!(error, Error::Refused { status: at, refusal } if at == status && refusal == why)
        );
    }
}

#[test]
fn a_refresh_and_a_revocation_name_the_app() {
    let google = Server::google().unwrap();
    let client = Client::with_secret("id", "synthetic-secret".into()).unwrap();
    let form = first().refresh(&google, &client, &[]);
    let pairs: Vec<_> = form.pairs().collect();
    assert_eq!(pairs, [
        ("client_id", "id"),
        ("grant_type", "refresh_token"),
        ("refresh_token", "r1"),
        ("client_secret", "synthetic-secret"),
    ]);
    let form = first().refresh(&google, &client, &["mail", "other"]);
    assert!(form.pairs().any(|pair| pair == ("scope", "mail other")));

    let form = google.revoke(&client, first().refresh_token()).unwrap();
    assert_eq!(form.url().as_str(), "https://oauth2.googleapis.com/revoke");
    assert!(form.pairs().any(|pair| pair == ("token", "r1")));
    let microsoft = Server::microsoft().unwrap();
    assert!(microsoft.revoke(&client, first().refresh_token()).is_none());
    assert!(microsoft.rotates() && !google.rotates());
}

#[test]
fn a_refresh_names_each_service_separately_from_scope() {
    let server = Server::google().unwrap();
    let client = Client::public("id").unwrap();
    let resources =
        ["https://imap.example.org", "https://smtp.example.org"].map(|s| s.parse().unwrap());
    let form = first().refresh_for(&server, &client, &["mail", "other"], &resources);
    assert_eq!(form.pairs().collect::<Vec<_>>(), [
        ("client_id", "id"),
        ("grant_type", "refresh_token"),
        ("refresh_token", "r1"),
        ("scope", "mail other"),
        ("resource", resources[0].as_ref()),
        ("resource", resources[1].as_ref()),
    ]);
}

const ISSUER: &str = "https://api.example.org";

fn metadata(change: impl Fn(&str) -> String) -> Result<Discovery, Error> {
    let json = r#"{"issuer":"https://api.example.org",
        "authorization_endpoint":"https://api.example.org/authorize",
        "token_endpoint":"https://api.example.org/token",
        "revocation_endpoint":"https://api.example.org/revoke",
        "registration_endpoint":"https://api.example.org/register",
        "authorization_response_iss_parameter_supported":true}"#;
    Discovery::decode(ISSUER, 200, change(json).as_bytes())
}

#[test]
fn a_server_is_found_by_its_issuer() {
    let url = |issuer| Discovery::url(issuer).unwrap().to_string();
    assert_eq!(
        url(ISSUER),
        "https://api.example.org/.well-known/oauth-authorization-server"
    );
    assert_eq!(
        url("https://example.org/tenant"),
        "https://example.org/.well-known/oauth-authorization-server/tenant"
    );
    assert!(Discovery::url("http://example.org").is_err());

    let found = metadata(str::to_owned).unwrap();
    assert!(found.is_one_origin() && found.server().rotates());
    assert!(found.registration().is_some() && found.resources().is_none());
}

#[test]
fn a_server_that_is_not_what_it_says_is_refused() {
    let other =
        metadata(|json| json.replace(r#""issuer":"https://api"#, r#""issuer":"https://evil"#));
    assert!(matches!(other, Err(Error::Issuer)));
    for (from, to) in [
        (
            "https://api.example.org/token",
            "http://api.example.org/token",
        ),
        ("https://api.example.org/authorize", "file:///etc/passwd"),
        (
            "https://api.example.org/revoke",
            "https://me:pw@api.example.org/revoke",
        ),
        ("https://api.example.org/register", "nowhere"),
    ] {
        assert!(matches!(
            metadata(|json| json.replace(from, to)),
            Err(Error::Address)
        ));
    }
    let elsewhere = metadata(|json| {
        json.replace(
            "https://api.example.org/token",
            "https://evil.example/token",
        )
    });
    assert!(!elsewhere.unwrap().is_one_origin());
}

#[test]
fn an_app_registers_the_callback_it_will_use() {
    let redirect = Loopback::Ipv4.redirect(43210, "/done").unwrap();
    let registration = Registration {
        name: "Moonmail",
        redirect: &redirect,
        scopes: &["mail", "offline_access"],
    };
    let body: serde_json::Value = serde_json::from_slice(&registration.body().unwrap()).unwrap();
    assert_eq!(body["redirect_uris"][0], "http://127.0.0.1:43210/done");
    assert_eq!(body["scope"], "mail offline_access");
    assert_eq!(body["token_endpoint_auth_method"], "none");
    let client = Registration::decode(
        201,
        br#"{"client_id":"new","token_endpoint_auth_method":"none"}"#,
    )
    .unwrap();
    assert!(client.id() == "new" && client.secret().is_none());
    assert!(Registration::decode(400, b"{}").is_err());
}

#[test]
fn no_token_is_shown_in_a_log() {
    let reply =
        r#"{"access_token":"synthetic-a","refresh_token":"synthetic-r","token_type":"bearer"}"#;
    let grant = Grant::new(tokens(reply), NOW, &[]).unwrap();
    let client = Client::with_secret("id", "synthetic-secret".into()).unwrap();
    let form = grant.refresh(&Server::google().unwrap(), &client, &[]);
    let logged = format!("{:?} {grant:?} {client:?} {form:?}", tokens(reply));
    assert!(!logged.contains("synthetic-"), "{logged}");
}

#[test]
fn token_replies_reject_unusable_credentials() {
    for access in [" ", "two words", "line\r\nbreak", "a=b", "==", "a:", "é"] {
        let body = serde_json::json!({"access_token":access, "token_type":"Bearer"});
        assert!(matches!(
            Tokens::decode(200, body.to_string().as_bytes()),
            Err(Error::Token)
        ));
    }
    for refresh in ["", " ", "a b", "a\r\nb", "é"] {
        let body =
            serde_json::json!({"access_token":"a", "refresh_token":refresh,"token_type":"Bearer"});
        assert!(matches!(
            Tokens::decode(200, body.to_string().as_bytes()),
            Err(Error::Token)
        ));
    }
    let valid =
        tokens(r#"{"access_token":"a0-._~+/==","refresh_token":"r:1&=","token_type":"bearer"}"#);
    assert!(Grant::new(valid, NOW, &[]).is_ok());
}

#[test]
fn saved_grants_require_two_usable_tokens() {
    for (access, refresh) in [
        ("", "r"),
        ("a", ""),
        ("a b", "r"),
        ("a", "r\r\n"),
        ("a=b", "r"),
    ] {
        assert!(matches!(
            Grant::saved(access.into(), refresh.into(), NOW),
            Err(Error::Token)
        ));
    }
    assert!(Grant::saved("a==".into(), "r:1".into(), NOW).is_ok());
}

#[test]
fn an_uncertain_rotation_cannot_be_retried_with_the_saved_token() {
    let rotating = Server::microsoft().unwrap();
    let stable = Server::google().unwrap();
    let grant = first();
    for (status, body) in [
        (
            200,
            r#"{"access_token":"a b","refresh_token":"new","token_type":"bearer"}"#,
        ),
        (
            200,
            r#"{"access_token":"a","refresh_token":"new","expires_in":"bad","token_type":"bearer"}"#,
        ),
        (
            200,
            r#"{"access_token":"a","refresh_token":null,"token_type":"bearer"}"#,
        ),
        (
            200,
            r#"{"access_token":"a","refresh_token":"","token_type":"bearer"}"#,
        ),
        (502, "<html>"),
    ] {
        let error = grant
            .refreshed(&rotating, status, body.as_bytes(), NOW, &[])
            .unwrap_err();
        assert!(matches!(error, Error::RefreshUncertain(_)) && error.needs_sign_in());
        let error = grant
            .refreshed(&stable, status, body.as_bytes(), NOW, &[])
            .unwrap_err();
        assert!(!error.needs_sign_in());
    }
    let refusal = grant
        .refreshed(&rotating, 400, br#"{"error":"invalid_grant"}"#, NOW, &[])
        .unwrap_err();
    assert!(matches!(refusal, Error::Refused { .. }) && refusal.needs_sign_in());
    let temporary = grant
        .refreshed(
            &rotating,
            503,
            br#"{"error":"temporarily_unavailable"}"#,
            NOW,
            &[],
        )
        .unwrap_err();
    assert!(matches!(temporary, Error::Refused { .. }) && !temporary.needs_sign_in());
}
