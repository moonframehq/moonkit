//! Boundaries between the app, a discovered provider and the browser.
#![allow(clippy::unwrap_used, clippy::panic)]

use {
    moonkit_oauth::{
        Callback, Client, Discovery, Entropy, Error, Grant, Loopback, Registration, Server, SignIn,
        Tokens, UnixMillis,
    },
    url::Url,
};

const ISSUER: &str = "https://issuer.example";
const METADATA: &str = r#"{
    "issuer":"https://issuer.example",
    "authorization_endpoint":"https://login.example/auth",
    "token_endpoint":"https://api.example/token",
    "revocation_endpoint":"https://api.example/revoke",
    "registration_endpoint":"https://api.example/register"
}"#;

fn request() -> SignIn {
    SignIn {
        client: Client::public("id").unwrap(),
        redirect: Loopback::Ipv4.redirect(43210, "/cb").unwrap(),
        scopes: vec![],
        resources: vec![],
        login_hint: None,
        extra: vec![],
    }
}

fn entropy() -> Entropy {
    Entropy {
        verifier: [3; 32],
        state: [4; 32],
    }
}

#[test]
fn discovery_requires_the_exact_response_issuer_even_without_an_advertised_guarantee() {
    for flag in [
        "",
        r#""authorization_response_iss_parameter_supported":false,"#,
        r#""authorization_response_iss_parameter_supported":true,"#,
    ] {
        let metadata = METADATA.replace('{', &format!("{{{flag}"));
        let found = Discovery::decode(ISSUER, 200, metadata.as_bytes()).unwrap();
        assert!(!found.is_one_origin());
        let pending = request().start(found.server(), entropy()).unwrap();
        let state = pending
            .url()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1;
        let target = format!("/cb?state={state}&code=c");
        assert!(pending.callback(&target).is_none());
        assert!(
            pending
                .callback(&format!("{target}&iss=https://login.example"))
                .is_none()
        );
        assert!(
            pending
                .callback(&format!("{target}&iss={ISSUER}"))
                .is_some()
        );
    }
}

#[test]
fn metadata_cannot_confirm_an_invalid_issuer() {
    for issuer in [
        "http://issuer.example",
        "not a URL",
        "https://issuer.example?x",
        "https://issuer.example#fragment",
        "https://u@issuer.example",
        " https://issuer.example",
    ] {
        assert!(Discovery::url(issuer).is_err());
        assert!(
            Discovery::decode(issuer, 200, METADATA.replace(ISSUER, issuer).as_bytes()).is_err()
        );
    }
}

#[test]
fn endpoint_queries_cannot_override_protocol_fields() {
    for (path, key) in [
        ("auth", "%73tate"),
        ("auth", "resource"),
        ("auth", "redirect_uri"),
        ("token", "resource"),
        ("token", "res%6furce"),
        ("token", "code_verifier"),
        ("token", "refresh_token"),
        ("token", "client_secret"),
        ("revoke", "token"),
        ("register", "redirect_uris"),
    ] {
        let endpoint = format!("/{path}\"");
        let metadata = METADATA.replace(&endpoint, &format!("/{path}?{key}=old\""));
        assert!(
            matches!(
                Discovery::decode(ISSUER, 200, metadata.as_bytes()),
                Err(Error::Parameter)
            ),
            "{path} {key}"
        );
    }
    let metadata = METADATA.replace("/auth\"", "/auth?tenant=one\"");
    let found = Discovery::decode(ISSUER, 200, metadata.as_bytes()).unwrap();
    let pending = request().start(found.server(), entropy()).unwrap();
    assert!(
        pending
            .url()
            .query_pairs()
            .any(|(k, v)| k == "tenant" && v == "one")
    );
    let mut sign_in = request();
    sign_in.extra.push(("tenant".into(), "two".into()));
    assert!(matches!(
        sign_in.start(found.server(), entropy()),
        Err(Error::Parameter)
    ));
}

#[test]
fn registration_and_sign_in_validate_caller_supplied_redirects() {
    for raw in [
        "http://nonlocal.example/cb",
        "http://127.0.0.1:0/cb",
        "http://localhost:123/cb?state=old",
        "file:///cb",
        "http://user@localhost:123/cb",
        "http://localhost:123/cb#frag",
        "https://localhost:123/cb",
        "http://localhost:123//cb",
    ] {
        let mut sign_in = request();
        sign_in.redirect = Url::parse(raw).unwrap();
        let registration = Registration {
            name: "mail",
            redirect: &sign_in.redirect,
            scopes: &[],
        };
        assert!(matches!(registration.body(), Err(Error::Redirect)), "{raw}");
        assert!(
            matches!(
                sign_in.start(&Server::google().unwrap(), entropy()),
                Err(Error::Redirect)
            ),
            "{raw}"
        );
    }
}

#[test]
fn registration_requires_a_string_to_authorize_sending_a_secret() {
    let body = br#"{
        "client_id":"id",
        "client_secret":"s",
        "token_endpoint_auth_method":{"client_secret_post":null}
    }"#;
    assert!(Registration::decode(201, body).is_err());
}

#[test]
fn registration_only_sends_secrets_using_an_explicitly_supported_method() {
    for method in ["none", "client_secret_basic", "private_key_jwt", "unknown"] {
        let body = format!(
            r#"{{"client_id":"id","client_secret":"s","token_endpoint_auth_method":"{method}"}}"#
        );
        assert!(
            Registration::decode(201, body.as_bytes()).is_err(),
            "{method}"
        );
    }
    for body in [
        r#"{"client_id":"id","client_secret":"s"}"#,
        r#"{"client_id":"id","token_endpoint_auth_method":"client_secret_post"}"#,
    ] {
        assert!(Registration::decode(201, body.as_bytes()).is_err());
    }
    let body=br#"{"client_id":"id","client_secret":"s","token_endpoint_auth_method":"client_secret_post"}"#;
    let client = Registration::decode(201, body).unwrap();
    assert!(client.secret().is_some());
}

#[test]
fn a_discovered_grant_can_switch_resources_without_changing_the_token_endpoint() {
    let metadata = METADATA.replace("/token\"", "/token?tenant=one\"").replace(
        '{',
        r#"{"protected_resources":["urn:mail","https://API.example:443/%2fa?x=1"],"#,
    );
    let found = Discovery::decode(ISSUER, 200, metadata.as_bytes()).unwrap();
    let resources = found.resources().unwrap();
    let client = Registration::decode(
        201,
        br#"{"client_id":"id","token_endpoint_auth_method":"none"}"#,
    )
    .unwrap();
    let sign_in = SignIn {
        client: client.clone(),
        resources: resources.to_vec(),
        ..request()
    };
    let pending = sign_in.start(found.server(), entropy()).unwrap();
    let state = pending
        .url()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1;
    let target = format!("/cb?state={state}&code=c&iss={ISSUER}");
    let Some(Callback::Code(code)) = pending.callback(&target) else {
        panic!("expected an authorization code");
    };
    let exchange = pending.exchange_for(&code, &resources[..1]).unwrap();
    let tokens = Tokens::decode(
        200,
        br#"{"access_token":"a","refresh_token":"r","token_type":"Bearer"}"#,
    )
    .unwrap();
    let grant = Grant::new(tokens, UnixMillis(0), &[]).unwrap();
    let refresh = grant.refresh_for(found.server(), &client, &[], &resources[1..]);
    for (form, selected) in [
        (exchange, "urn:mail"),
        (refresh, "https://API.example:443/%2fa?x=1"),
    ] {
        assert_eq!(form.url().as_str(), "https://api.example/token?tenant=one");
        assert!(
            form.pairs()
                .filter(|(key, _)| *key == "resource")
                .eq([("resource", selected)])
        );
        assert!(!form.pairs().any(|(key, _)| key == "client_secret"));
    }
}

#[test]
fn resource_identifiers_are_absolute_fragment_free_and_keep_their_spelling() {
    for invalid in [
        "",
        "mail",
        "/relative",
        "urn:mail#fragment",
        "https://api.example/#",
        "urn:a b",
        "urn:%zz",
    ] {
        assert!(matches!(
            invalid.parse::<moonkit_oauth::Resource>(),
            Err(Error::ResourceUri)
        ));
        let metadata = METADATA.replace('{', &format!(r#"{{"protected_resources":["{invalid}"],"#));
        assert!(Discovery::decode(ISSUER, 200, metadata.as_bytes()).is_err());
    }

    let ids = ["urn:mail", "https://API.example:443/%2fa?x=1"];
    let mut sign_in = request();
    sign_in.resources = ids.map(|s| s.parse().unwrap()).into();
    let pending = sign_in
        .start(&Server::google().unwrap(), entropy())
        .unwrap();
    assert!(
        pending
            .url()
            .query_pairs()
            .filter(|(k, _)| k == "resource")
            .map(|(_, v)| v)
            .eq(ids)
    );
}
