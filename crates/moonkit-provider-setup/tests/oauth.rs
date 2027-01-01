#![cfg(feature = "network")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;
use {
    base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD},
    moonkit_provider_setup::{CancellationToken, Error, OAuthClient, OAuthTokens},
    sha2::{Digest, Sha256},
    std::{collections::HashMap, time::Duration},
    support::fixture,
    url::{Url, form_urlencoded},
};

fn client(kind: &str, base: &str) -> OAuthClient {
    let mut config = OAuthClient::defaults(kind).unwrap();
    config.auth_url = format!("{base}/auth");
    config.token_url = format!("{base}/token");
    OAuthClient::with_config(
        kind,
        Some("test-device"),
        config,
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
}

fn query(url: &str) -> HashMap<String, String> {
    Url::parse(url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

#[tokio::test]
async fn codex_pkce_exchange_rotation_and_registration_binding() {
    let (base, requests) = fixture(vec![
        (200,r#"{"access_token":"first","expires_in":1,"refresh_token":"version1","account_id":"test-account"}"#),
        (200,r#"{"access_token":"second","expires_in":1,"refresh_token":"version2"}"#),
        (200,r#"{"access_token":"third","expires_in":1}"#),
        (200,r#"{"access_token":"fourth","expires_in":3600}"#),
    ]).await;
    let api = client("openai-codex", &base);
    let cancel = CancellationToken::new();
    let flow = api.begin_browser().unwrap();
    let auth = query(&flow.prompt().url);
    assert_eq!(auth["code_challenge_method"], "S256");
    assert_eq!(auth["redirect_uri"], "http://localhost:1455/auth/callback");
    let input = format!("{}?code=test&state={}", auth["redirect_uri"], auth["state"]);
    let tokens = flow.finish(&input, &cancel).await.unwrap();
    let mut tokens = OAuthTokens::decode_secret(&tokens.encode_secret().unwrap()).unwrap();
    assert_eq!(tokens.access_token(), "first");
    assert!(matches!(
        OAuthClient::new("openai-codex", None)
            .unwrap()
            .check_binding(&tokens),
        Err(Error::WrongDestination)
    ));
    for value in ["second", "third", "fourth"] {
        tokens = api
            .refresh_if_needed(&tokens, &cancel)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tokens.access_token(), value);
        assert_eq!(tokens.account_id(), Some("test-account"));
    }
    assert!(
        api.refresh_if_needed(&tokens, &cancel)
            .await
            .unwrap()
            .is_none()
    );
    let requests = requests.await.unwrap();
    let body = requests[0].split_once("\r\n\r\n").unwrap().1;
    let form: HashMap<String, String> = form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    assert_eq!(
        auth["code_challenge"],
        URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes()))
    );
    assert_eq!(form["code"], "test");
    assert!(requests[1].contains("refresh_token=version1"));
    assert!(requests[2].contains("refresh_token=version2"));
    assert!(requests[3].contains("refresh_token=version2"));
}

#[tokio::test(start_paused = true)]
async fn browser_rejects_forged_or_expired_callbacks_before_exchange() {
    let api = client("openai-codex", "http://127.0.0.1:1");
    let cancel = CancellationToken::new();
    for input in [
        "abc#wrong",
        "code=abc",
        "https://other.example/?code=a&state=STATE",
        "https://?broken&code=a&state=STATE",
        "code=a&state=STATE&state=STATE",
        "code=a&code=b&state=STATE",
        "code=a%0Ab&state=STATE",
        "http://localhost:1455/auth/callback?code=a&state=STATE#error=access_denied",
        "http://localhost:1455/auth/callback?code=a&state=STA\nTE",
        "code=x&state=wrong#STATE",
    ] {
        let flow = api.begin_browser().unwrap();
        let state = query(&flow.prompt().url)["state"].clone();
        assert!(matches!(
            flow.finish(&input.replace("STATE", &state), &cancel).await,
            Err(Error::InvalidCallback)
        ));
    }
    let flow = api.begin_browser().unwrap();
    let state = query(&flow.prompt().url)["state"].clone();
    let oversized = format!("code=abc&state={state}&other={}", "x".repeat(64 * 1024));
    assert!(matches!(
        flow.finish(&oversized, &cancel).await,
        Err(Error::InvalidCallback)
    ));
    let flow = api.begin_browser().unwrap();
    tokio::time::advance(Duration::from_secs(601)).await;
    assert!(matches!(
        flow.finish("x", &cancel).await,
        Err(Error::Expired)
    ));
}

#[tokio::test]
async fn loopback_listener_ignores_forgery_and_closes_after_the_valid_code() {
    let (base, requests) = fixture(vec![(200, r#"{"access_token":"test"}"#)]).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut config = OAuthClient::defaults("openai-codex").unwrap();
    config.redirect_uri = format!("https://{addr}/auth/callback");
    config.token_url = format!("{base}/token");
    drop(listener);
    let api = OAuthClient::with_config(
        "openai-codex",
        None,
        config,
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap();
    let (send, recv) = tokio::sync::oneshot::channel();
    let cancel = CancellationToken::new();
    let login = api.login(&cancel, |prompt| {
        let _ = send.send(prompt.url);
    });
    let browser = async {
        let args = query(&recv.await.unwrap());
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        assert_eq!(args["redirect_uri"], format!("http://{addr}/auth/callback"));
        let wrong_host = http
            .get(format!(
                "{}?error=access_denied&state={}",
                args["redirect_uri"], args["state"]
            ))
            .header("Host", "wrong.invalid")
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_host.status(), 400);
        for (state, status) in [("bad", 400), (&args["state"], 200)] {
            let url = format!("{}?code=fixture&state={state}", args["redirect_uri"]);
            let reply = http.get(url).send().await.unwrap();
            assert_eq!(reply.status().as_u16(), status);
            assert_eq!(reply.headers()["cache-control"], "no-store");
            assert_eq!(reply.headers()["referrer-policy"], "no-referrer");
            let body = reply.text().await.unwrap();
            assert!(!body.contains("fixture"));
            assert!(!body.contains(&args["state"]));
        }
    };
    let (result, ()) = tokio::join!(login, browser);
    assert_eq!(result.unwrap().access_token(), "test");
    assert!(requests.await.unwrap()[0].contains("code=fixture"));
    assert!(tokio::net::TcpStream::connect(addr).await.is_err());
}

const DEVICE: &str = r#"{"device_code":"private","user_code":"A+B","verification_uri":"https://auth.kimi.com/start","interval":1,"expires_in":600}"#;

#[tokio::test]
async fn kimi_polls_pending_and_slow_down_and_refreshes_with_device_headers() {
    let (base, requests) = fixture(vec![
        (200, DEVICE),
        (400, r#"{"error":"authorization_pending"}"#),
        (200, r#"{"error":"slow_down"}"#),
        (
            200,
            r#"{"access_token":"kimi","refresh_token":"refresh","expires_in":1}"#,
        ),
        (200, r#"{"access_token":"renewed","expires_in":3600}"#),
    ])
    .await;
    let api = client("kimi-code", &base);
    let cancel = CancellationToken::new();
    let tokens = api
        .login(&cancel, |prompt| {
            assert_eq!(prompt.code.as_deref(), Some("A+B"));
            assert_eq!(prompt.expires_in, 600);
            assert_eq!(query(&prompt.url)["user_code"], "A+B");
            assert!(!prompt.url.contains("private"));
        })
        .await
        .unwrap();
    assert_eq!(tokens.access_token(), "kimi");
    let renewed = api
        .refresh_if_needed(&tokens, &cancel)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(renewed.access_token(), "renewed");
    for request in requests.await.unwrap() {
        assert!(
            request
                .to_lowercase()
                .contains("x-msh-device-id: test-device")
        );
    }
}

#[tokio::test]
async fn cancellation_drops_pending_device_login_and_expiry_stops_polling() {
    let (base, requests) = fixture(vec![
        (200, DEVICE),
        (200, r#"{"device_code":"boundary","user_code":"TEST","verification_uri":"https://auth.kimi.com/","interval":1,"expires_in":1}"#),
        (200, DEVICE),
    ]).await;
    let api = client("kimi-code", &base);
    let cancel = CancellationToken::new();
    assert!(matches!(
        api.login(&cancel, |_| cancel.cancel()).await,
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        api.login(&CancellationToken::new(), |_| {}).await,
        Err(Error::Expired)
    ));
    // The next attempt owns the third response. No poll may be sent
    // when the initial interval lands exactly on the grant deadline.
    let retry = CancellationToken::new();
    assert!(matches!(
        api.login(&retry, |_| retry.cancel()).await,
        Err(Error::Cancelled)
    ));
    assert!(
        requests
            .await
            .unwrap()
            .iter()
            .all(|r| r.starts_with("POST /auth "))
    );
}

#[test]
fn imports_codex_only_from_supplied_material_and_reads_account_hint() {
    let payload = URL_SAFE_NO_PAD
        .encode(br#"{"https://api.openai.com/auth":{"chatgpt_account_id":"account"},"exp":15}"#);
    let data = format!(r#"{{"tokens":{{"access_token":"h.{payload}.s"}}}}"#);
    let grant = OAuthTokens::import_codex(&data).unwrap();
    assert_eq!(grant.account_id(), Some("account"));
    assert_eq!(grant.expires_at(), Some(15));
    assert!(OAuthTokens::import_codex(r#"{"tokens":{"access_token":" "}}"#).is_err());
    assert!(OAuthClient::new("kimi-code", None).is_err());
}

#[tokio::test]
async fn authorization_denial_requires_the_matching_state() {
    let api = client("openai-codex", "http://127.0.0.1:1");
    let cancel = CancellationToken::new();
    let pending = api.begin_browser().unwrap();
    assert!(matches!(
        pending
            .finish("error=access_denied&state=bad", &cancel)
            .await,
        Err(Error::InvalidCallback)
    ));
    let pending = api.begin_browser().unwrap();
    let state = query(&pending.prompt().url)["state"].clone();
    assert!(matches!(
        pending
            .finish(&format!("error=access_denied&state={state}"), &cancel)
            .await,
        Err(Error::AccessDenied)
    ));
}

#[tokio::test]
async fn token_endpoint_failures_never_echo_remote_error_bodies() {
    let (root, requests) = fixture(vec![
        (400, r#"{"error":"private-error-body"}"#),
        (403, "private-error-body"),
    ])
    .await;
    let api = client("openai-codex", &root);
    for _ in 0..2 {
        let pending = api.begin_browser().unwrap();
        let state = query(&pending.prompt().url)["state"].clone();
        let err = pending
            .finish(&format!("abc#{state}"), &CancellationToken::new())
            .await
            .err()
            .unwrap();
        assert!(!format!("{err:?} {err}").contains("private-error-body"));
    }
    assert!(
        requests
            .await
            .unwrap()
            .iter()
            .all(|request| request.starts_with("POST /token "))
    );
}

fn expired(base: &str) -> OAuthTokens {
    let stored = serde_json::json!({
        "provider": "openai-codex",
        "token_url": format!("{base}/token"),
        "client_id": OAuthClient::defaults("openai-codex").unwrap().client_id,
        "access_token": "old-access",
        "refresh_token": "old-refresh",
        "account_id": "pinned-account",
        "expires_at": 1
    });
    OAuthTokens::decode_secret(&stored.to_string()).unwrap()
}

#[tokio::test]
async fn invalid_rotation_never_changes_the_grant_or_retries_implicitly() {
    let (base, requests) = fixture(vec![
        (
            400,
            r#"{"error":"invalid_grant","error_description":"private"}"#,
        ),
        (
            200,
            r#"{"access_token":"wrong","account_id":"someone-else"}"#,
        ),
        (200, r#"{"access_token":"bad\nheader"}"#),
        (200, r#"{"access_token":"malformed","refresh_token":" "}"#),
        (200, r#"{"access_token":"expired","expires_in":0}"#),
        (200, r#"{"access_token":"valid","expires_in":3600}"#),
    ])
    .await;
    let api = client("openai-codex", &base);
    let tokens = expired(&base);
    let cancel = CancellationToken::new();
    for expected in [
        Error::LoginRequired,
        Error::WrongDestination,
        Error::InvalidResponse,
        Error::InvalidResponse,
        Error::Expired,
    ] {
        let result = api.refresh_if_needed(&tokens, &cancel).await.err().unwrap();
        assert_eq!(
            std::mem::discriminant(&result),
            std::mem::discriminant(&expected)
        );
        assert!(!format!("{result:?}").contains("private"));
        assert_eq!(tokens.access_token(), "old-access");
    }
    let rotated = api
        .refresh_if_needed(&tokens, &cancel)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rotated.account_id(), Some("pinned-account"));
    assert_eq!(rotated.access_token(), "valid");
    assert!(
        requests
            .await
            .unwrap()
            .iter()
            .all(|request| request.contains("refresh_token=old-refresh"))
    );
}

#[tokio::test(start_paused = true)]
async fn stalled_refresh_has_a_deadline_and_can_be_revoked() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let api = client("openai-codex", &base);
    let tokens = expired(&base);
    for revoke in [true, false] {
        let cancel = CancellationToken::new();
        // Keep virtual time frozen until the OS has delivered the request.
        // Otherwise Tokio may advance to the client deadline before accept.
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let guard = tokio::task::spawn_blocking(move || wait.blocking_recv());
        let stalled = async {
            let (socket, _) = listener.accept().await.unwrap();
            socket.readable().await.unwrap();
            if revoke {
                cancel.cancel();
            }
            release.send(()).unwrap();
            guard.await.unwrap().unwrap();
            std::future::pending::<()>().await;
        };
        let outcome = tokio::select! {
            result = api.refresh_if_needed(&tokens, &cancel) => result,
            () = stalled => unreachable!(),
            () = tokio::time::sleep(Duration::from_secs(60)) => panic!("missing request deadline"),
        };
        if revoke {
            assert!(matches!(outcome, Err(Error::Cancelled)));
        } else {
            assert!(matches!(outcome, Err(Error::Network(err)) if err.is_timeout()));
        }
        assert_eq!(tokens.access_token(), "old-access");
    }
}

#[tokio::test(start_paused = true)]
async fn automatic_callback_timeout_releases_the_port_and_does_not_consume_manual_state() {
    let address = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let mut config = OAuthClient::defaults("openai-codex").unwrap();
    config.redirect_uri = format!("http://{address}/auth/callback");
    config.token_url = "http://127.0.0.1:1/token".into();
    let client = OAuthClient::with_config(
        "openai-codex",
        None,
        config,
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap();
    let cancel = CancellationToken::new();
    let mut expired_state = String::new();
    let result = client
        .login(&cancel, |prompt| {
            expired_state = query(&prompt.url)["state"].clone()
        })
        .await;
    assert!(matches!(result, Err(Error::Expired)));
    let pending = client.begin_browser().unwrap();
    let next = query(&pending.prompt().url);
    assert_ne!(expired_state, next["state"]);
    assert!(matches!(
        pending
            .finish(
                &format!("error=access_denied&state={expired_state}"),
                &cancel
            )
            .await,
        Err(Error::InvalidCallback)
    ));
    let result = client.login(&cancel, |_| cancel.cancel()).await;
    assert!(matches!(result, Err(Error::Cancelled)));
    let _released = tokio::net::TcpListener::bind(address).await.unwrap();
}

#[tokio::test]
async fn manual_callback_accepts_the_moltis_paste_formats_with_a_fresh_state_each_time() {
    let callbacks = [
        "?code=test&state=STATE&iss=https://issuer.invalid",
        "#code=test&state=STATE",
        "http://localhost:1455/auth/callback#code=test&state=STATE",
        "test # STATE",
    ];
    let (base, requests) = fixture(vec![
        (200, r#"{"access_token":"approved"}"#);
        callbacks.len()
    ])
    .await;
    let client = client("openai-codex", &base);
    let cancel = CancellationToken::new();
    for callback in callbacks {
        let login = client.begin_browser().unwrap();
        let state = query(&login.prompt().url)["state"].clone();
        let token = login
            .finish(&callback.replace("STATE", &state), &cancel)
            .await
            .unwrap();
        assert_eq!(token.access_token(), "approved");
    }
    for post in requests.await.unwrap() {
        assert!(post.starts_with("POST /token "));
        assert!(post.contains("code=test&"));
        assert!(!post.contains("issuer.invalid"));
    }
}
