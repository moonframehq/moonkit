#![allow(clippy::unwrap_used)]
#[path = "../../tests/support/mod.rs"]
mod support;

use {crate::oauth::*, support::fixture, tokio::time::advance};

// A blocking task inhibits Tokio's automatic time jumps while the OS
// delivers loopback traffic. Dropping the sender releases it, even on panic.
fn hold_time() -> tokio::sync::oneshot::Sender<()> {
    let (release, wait) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || wait.blocking_recv());
    release
}

#[tokio::test(start_paused = true)]
async fn copilot_exchanges_the_github_grant_privately_and_validates_the_api_origin() {
    let _clock = hold_time();
    let (base, requests) = fixture(vec![
        (200,r#"{"device_code":"private","user_code":"TEST","verification_uri":"https://github.com/login/device","interval":1}"#),
        (200,r#"{"access_token":"github-test"}"#),
        (200,r#"{"token":"copilot-test","expires_at":55,"endpoints":{"api":"https://api.enterprise.githubcopilot.com/"}}"#),
        (200,r#"{"token":"wrong","expires_at":600,"endpoints":{"api":"https://githubcopilot.com.evil.invalid"},"proxy-ep":"user@githubcopilot.com"}"#),
        (200,r#"{"token":"moved","expires_at":600,"endpoints":{"api":"https://api.individual.githubcopilot.com"}}"#),
        (200,r#"{"token":"new-test","expires_at":600,"endpoints":{"api":"https://api.enterprise.githubcopilot.com"}}"#),
    ]).await;
    let mut config = OAuthClient::defaults("github-copilot").unwrap();
    config.auth_url = format!("{base}/auth");
    config.token_url = format!("{base}/token");
    let mut client =
        OAuthClient::with_config("github-copilot", None, config, Client::builder().no_proxy())
            .unwrap();
    client.copilot_url = format!("{base}/exchange");
    client.now = || 0;
    let cancel = CancellationToken::new();
    let grant = client
        .login_with_wait(
            &cancel,
            |prompt| assert_eq!(prompt.code.as_deref(), Some("TEST")),
            advance,
        )
        .await
        .unwrap();
    assert_eq!(grant.access_token(), "copilot-test");
    assert_eq!(
        grant.api_base_url(),
        Some("https://api.enterprise.githubcopilot.com")
    );
    let restored = OAuthTokens::decode_secret(&grant.encode_secret().unwrap()).unwrap();
    for _ in 0..2 {
        assert!(matches!(
            client.refresh_if_needed(&restored, &cancel).await,
            Err(Error::WrongDestination)
        ));
    }
    let fresh = client
        .refresh_if_needed(&restored, &cancel)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fresh.access_token(), "new-test");
    assert_eq!(
        fresh.api_base_url(),
        Some("https://api.enterprise.githubcopilot.com")
    );
    for request in &requests.await.unwrap()[2..] {
        assert!(request.starts_with("GET /exchange "));
        assert!(
            request
                .to_lowercase()
                .contains("authorization: token github-test")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn cancelled_device_logins_do_not_consume_the_next_grant() {
    let _clock = hold_time();
    for kind in ["github-copilot", "kimi-code"] {
        let page = if kind == "github-copilot" {
            "https://github.com/login/device"
        } else {
            "https://auth.kimi.com/start"
        };
        let code = if kind == "github-copilot" {
            r#"{"device_code":"device-private","user_code":"TEST-1234","verification_uri":"https://github.com/login/device","interval":1}"#
        } else {
            r#"{"device_code":"device-private","user_code":"TEST-1234","verification_uri":"https://auth.kimi.com/start","interval":1}"#
        };
        let mut replies = vec![
            (200, code),
            (200, code),
            (
                400,
                r#"{"error":"access_denied","error_description":"private"}"#,
            ),
            (200, code),
            (400, r#"{"error":"expired_token"}"#),
            (200, code),
            (400, r#"{"error":"authorization_pending"}"#),
            (
                200,
                r#"{"access_token":"issuer-private","expires_in":3600}"#,
            ),
        ];
        if kind == "github-copilot" {
            replies.push((200, r#"{"token":"api-private","expires_at":3600}"#));
        }
        let (base, requests) = fixture(replies).await;
        let mut config = OAuthClient::defaults(kind).unwrap();
        config.auth_url = format!("{base}/auth");
        config.token_url = format!("{base}/token");
        let mut client = OAuthClient::with_config(
            kind,
            Some("test-device"),
            config,
            Client::builder().no_proxy(),
        )
        .unwrap();
        client.copilot_url = format!("{base}/exchange");
        client.now = || 0;
        let prompt = |prompt: LoginPrompt| {
            assert!(prompt.url.starts_with(page));
            assert!(!prompt.url.contains("private"));
            assert_eq!(prompt.code.as_deref(), Some("TEST-1234"));
        };
        let stop = CancellationToken::new();
        let other = CancellationToken::new();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (cancelled, denied) = tokio::join!(
            client.login(&stop, |p| {
                prompt(p);
                started.send(()).unwrap();
            }),
            async {
                ready.await.unwrap();
                client
                    .login_with_wait(
                        &other,
                        |p| {
                            prompt(p);
                            stop.cancel();
                        },
                        advance,
                    )
                    .await
            }
        );
        assert!(matches!(cancelled, Err(Error::Cancelled)));
        assert!(matches!(denied, Err(Error::AccessDenied)));
        assert!(matches!(
            client.login_with_wait(&other, prompt, advance).await,
            Err(Error::Expired)
        ));
        let recovered = client
            .login_with_wait(&other, prompt, advance)
            .await
            .unwrap();
        let expected = if kind == "github-copilot" {
            "api-private"
        } else {
            "issuer-private"
        };
        assert_eq!(recovered.access_token(), expected);
        let requests = requests.await.unwrap();
        for request in requests {
            if request.starts_with("POST /token ") {
                assert!(request.contains("device_code=device-private"));
                assert!(!request.contains("TEST-1234"));
            } else if request.starts_with("GET /exchange ") {
                assert!(
                    request
                        .to_lowercase()
                        .contains("authorization: token issuer-private")
                );
                assert!(!request.contains("device-private"));
            } else {
                assert!(request.starts_with("POST /auth "));
                assert!(!request.contains("private"));
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn kimi_polls_pending_and_slow_down_and_refreshes_with_device_headers() {
    let _clock = hold_time();
    const DEVICE: &str = r#"{"device_code":"private","user_code":"A+B","verification_uri":"https://auth.kimi.com/start","interval":1,"expires_in":600}"#;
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
    let mut config = OAuthClient::defaults("kimi-code").unwrap();
    config.auth_url = format!("{base}/auth");
    config.token_url = format!("{base}/token");
    let mut api = OAuthClient::with_config(
        "kimi-code",
        Some("test-device"),
        config,
        Client::builder().no_proxy(),
    )
    .unwrap();
    api.now = || 0;
    let mut delays = Vec::new();
    let cancel = CancellationToken::new();
    let tokens = api
        .login_with_wait(
            &cancel,
            |prompt| {
                assert_eq!(prompt.code.as_deref(), Some("A+B"));
                assert_eq!(prompt.expires_in, 600);
                assert!(
                    Url::parse(&prompt.url)
                        .unwrap()
                        .query_pairs()
                        .any(|(key, value)| key == "user_code" && value == "A+B")
                );
                assert!(!prompt.url.contains("private"));
            },
            |delay| {
                delays.push(delay.as_secs());
                advance(delay)
            },
        )
        .await
        .unwrap();
    assert_eq!(delays, [1, 1, 6]);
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
