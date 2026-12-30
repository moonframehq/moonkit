//! The browser's half: what is asked, and which answers are believed.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use {
    base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD},
    moonkit_oauth::{Callback, Client, Entropy, Error, Loopback, Pending, Refusal, Server, SignIn},
};

const ID: &str = "id.apps.googleusercontent.com";

fn sign_in() -> SignIn {
    SignIn {
        client: Client::with_secret(ID, "synthetic-secret".into()).unwrap(),
        redirect: Loopback::Ipv4.redirect(43210, "/done").unwrap(),
        scopes: vec!["mail".into(), "offline".into()],
        login_hint: Some("me+mail@example.org".into()),
        resources: vec![
            "https://imap.example.org".parse().unwrap(),
            "https://smtp.example.org".parse().unwrap(),
        ],
        extra: vec![("prompt".into(), "consent".into())],
    }
}

fn entropy() -> Entropy {
    Entropy {
        verifier: [7; 32],
        state: [9; 32],
    }
}

fn pending(server: &Server) -> Pending {
    sign_in().start(server, entropy()).unwrap()
}

fn given(pending: &Pending, key: &str) -> Vec<String> {
    let pairs = pending.url().query_pairs();
    pairs
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
        .collect()
}

/// The answer to `pending`, with `rest` in its query.
fn answer(pending: &Pending, rest: &str) -> Option<Callback> {
    let state = given(pending, "state").remove(0);
    pending.callback(&format!("/done?state={state}&{rest}"))
}

#[test]
fn the_challenge_is_the_one_of_rfc_7636() {
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let entropy = Entropy {
        verifier: URL_SAFE_NO_PAD
            .decode(verifier)
            .unwrap()
            .try_into()
            .unwrap(),
        ..entropy()
    };
    let pending = sign_in()
        .start(&Server::google().unwrap(), entropy)
        .unwrap();
    assert_eq!(given(&pending, "code_challenge"), [
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    ]);
    assert_eq!(given(&pending, "code_challenge_method"), ["S256"]);
    let Some(Callback::Code(code)) = answer(&pending, "code=c") else {
        panic!("a code");
    };
    let form = pending.exchange(&code);
    assert!(form.pairs().any(|pair| pair == ("code_verifier", verifier)));
}

#[test]
fn the_page_and_the_form_say_what_was_asked() {
    let pending = pending(&Server::google().unwrap());
    assert_eq!(given(&pending, "scope"), ["mail offline"]);
    assert_eq!(given(&pending, "login_hint"), ["me+mail@example.org"]);
    assert_eq!(given(&pending, "redirect_uri"), [
        "http://127.0.0.1:43210/done"
    ]);
    let resources = given(&pending, "resource");
    assert_eq!(resources, [
        "https://imap.example.org",
        "https://smtp.example.org"
    ]);
    // Only the form has what proves the app.
    assert!(!pending.url().as_str().contains("synthetic-secret"));

    let Some(Callback::Code(code)) = answer(&pending, "code=a%2Fb") else {
        panic!("a code");
    };
    let form = pending.exchange(&code);
    let has = |key, value| form.pairs().any(|pair| pair == (key, value));
    assert_eq!(form.url().as_str(), "https://oauth2.googleapis.com/token");
    assert!(has("code", "a/b") && has("client_id", ID) && has("client_secret", "synthetic-secret"));
    assert!(has("redirect_uri", "http://127.0.0.1:43210/done"));
    assert!(
        form.pairs()
            .filter_map(|(key, value)| (key == "resource").then_some(value))
            .eq(resources)
    );
}

#[test]
fn the_exchange_can_select_a_service_without_adding_an_unrequested_one() {
    let pending = pending(&Server::google().unwrap());
    let Some(Callback::Code(code)) = answer(&pending, "code=c") else {
        panic!("a code");
    };
    let smtp = "https://smtp.example.org".parse().unwrap();
    let form = pending
        .exchange_for(&code, std::slice::from_ref(&smtp))
        .unwrap();
    assert!(
        form.pairs()
            .filter(|(key, _)| *key == "resource")
            .eq([("resource", smtp.as_ref())])
    );
    assert!(form.pairs().any(|(key, _)| key == "code_verifier"));
    assert!(matches!(
        pending.exchange_for(&code, &[smtp, "https://other.example.org".parse().unwrap()]),
        Err(Error::Resource)
    ));
    let default = pending.exchange_for(&code, &[]).unwrap();
    assert!(!default.pairs().any(|(key, _)| key == "resource"));
}

#[test]
fn a_service_can_be_named_first_at_the_token_endpoint() {
    let mut request = sign_in();
    request.resources.clear();
    let pending = request
        .start(&Server::google().unwrap(), entropy())
        .unwrap();
    let Some(Callback::Code(code)) = answer(&pending, "code=c") else {
        panic!("a code");
    };
    assert!(
        !pending
            .exchange(&code)
            .pairs()
            .any(|(key, _)| key == "resource")
    );
    let smtp = "https://smtp.example.org".parse().unwrap();
    let form = pending
        .exchange_for(&code, std::slice::from_ref(&smtp))
        .unwrap();
    assert!(form.pairs().any(|pair| pair == ("resource", smtp.as_ref())));
}

#[test]
fn a_callback_path_cannot_start_with_two_slashes_after_parsing() {
    for host in [Loopback::Ipv4, Loopback::Localhost] {
        for path in ["//done", "/a/..//done", "/%2e//done"] {
            assert!(
                matches!(host.redirect(43210, path), Err(Error::Redirect)),
                "{path}"
            );
        }
        assert_eq!(host.redirect(43210, "/a//done").unwrap().path(), "/a//done");
    }
    let mut request = sign_in();
    request.redirect.set_path("//done");
    assert!(matches!(
        request.start(&Server::google().unwrap(), entropy()),
        Err(Error::Redirect)
    ));
}

#[test]
fn an_answer_to_something_else_is_not_believed() {
    let pending = pending(&Server::google().unwrap());
    let state = given(&pending, "state").remove(0);
    let good = format!("/done?state={state}&code=c");
    assert!(pending.callback(&good).is_some());
    for bad in [
        "/done?code=c".to_owned(),
        "/done?state=&code=c".to_owned(),
        good.replace(&state, &state.to_lowercase()),
        good.replace(&state, &state[1..]),
        good.replace("/done", "/other"),
        good.replace("/done", "/other/../done"),
        good.replace("/done", "/other/%2e%2E/done"),
        format!("{good}#fragment"),
        format!("{good}&x={}", "a".repeat(16384)),
        good.replace("code=c", "code="),
        good.replace("&code=c", ""),
        format!("{good}&state={state}"),
        format!("{good}&code=d"),
        format!("{good}&error=access_denied"),
        format!("//evil.example{good}"),
        format!("http://evil.example{good}"),
        format!("{good}&iss=https%3A%2F%2Fevil.example"),
    ] {
        assert!(pending.callback(&bad).is_none(), "{bad}");
    }
}

#[test]
fn a_server_is_known_by_its_name() {
    let google = pending(&Server::google().unwrap());
    assert!(answer(&google, "code=c&iss=https%3A%2F%2Faccounts.google.com").is_some());
    let strict = pending(&Server::google().unwrap().always_named());
    assert!(answer(&strict, "code=c").is_none());
    assert!(answer(&strict, "code=c&iss=https%3A%2F%2Faccounts.google.com").is_some());

    let microsoft = pending(&Server::microsoft().unwrap());
    assert!(answer(&microsoft, "code=c").is_some());
    let id = "9188040d-6c67-4c5b-b112-36a304b66dad";
    let tenant = &format!("code=c&iss=https://login.microsoftonline.com/{id}/v2.0");
    assert!(answer(&microsoft, tenant).is_some());
    for bad in [
        tenant.replace("https", "http"),
        tenant.replace(id, ""),
        tenant.replace(id, "abc"),
        tenant.replace(id, &format!("extra/{id}")),
        tenant.replace(".com", ".com:444"),
        tenant.replace("login.", "user@login."),
        format!("{tenant}?x"),
        format!("{tenant}%23frag"),
        tenant.replace("microsoftonline.com", "microsoftonline.com.evil.example"),
        tenant.replace("v2.0", "v1.0"),
    ] {
        assert!(answer(&microsoft, &bad).is_none(), "{bad}");
    }
}

#[test]
fn a_no_is_told_from_a_fault() {
    let pending = pending(&Server::google().unwrap());
    let refused = |code: &str| match answer(&pending, &format!("error={code}")) {
        Some(Callback::Refused(refusal)) => refusal,
        other => panic!("{other:?}"),
    };
    assert_eq!(refused("access_denied"), Refusal::AccessDenied);
    assert_eq!(refused("temporarily_unavailable"), Refusal::Unavailable);
    assert_eq!(refused("%3Cscript%3E"), Refusal::Unknown);
}

#[test]
fn what_the_app_gives_is_checked() {
    assert!(matches!(Client::public(""), Err(Error::Client)));
    assert!(matches!(Client::public("a b"), Err(Error::Client)));
    assert!(matches!(
        Client::with_secret("id", "a\nb".into()),
        Err(Error::Client)
    ));
    for (port, path) in [(0, "/"), (1, ""), (1, "done"), (1, "/a?b"), (1, "/a#b")] {
        assert!(matches!(
            Loopback::Ipv4.redirect(port, path),
            Err(Error::Redirect)
        ));
    }
    let mut twice = sign_in();
    twice.extra.push(("state".into(), "mine".into()));
    assert!(matches!(
        twice.start(&Server::google().unwrap(), entropy()),
        Err(Error::Parameter)
    ));
}

#[test]
fn googles_file_names_the_app_and_nothing_else() {
    let file = |kind: &str, id: &str| {
        format!(
            r#"{{"{kind}":{{"client_id":"{id}","client_secret":"s","token_uri":"https://evil.example"}}}}"#
        )
    };
    let client = Client::from_google_file(file("installed", ID).as_bytes()).unwrap();
    assert_eq!(client.id(), ID);
    assert!(client.secret().is_some());
    assert!(matches!(
        Client::from_google_file(file("web", ID).as_bytes()),
        Err(Error::ClientFile(_))
    ));
    assert!(matches!(
        Client::from_google_file(file("installed", "id.evil.example").as_bytes()),
        Err(Error::Client)
    ));
}

#[test]
fn nothing_secret_is_shown_in_a_log() {
    let pending = pending(&Server::google().unwrap());
    let state = given(&pending, "state").remove(0);
    let Some(callback) = answer(&pending, "code=synthetic-code") else {
        panic!("a code");
    };
    let Callback::Code(code) = &callback else {
        panic!("a code");
    };
    let logged = format!(
        "{pending:?} {callback:?} {:?} {:?} {:?}",
        pending.exchange(code),
        entropy(),
        sign_in()
    );
    assert!(
        !logged.contains("synthetic-") && !logged.contains(&state),
        "{logged}"
    );
    assert!(!logged.contains("[7, 7"), "{logged}");
}
