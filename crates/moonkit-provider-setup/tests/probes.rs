#![cfg(feature = "network")]
#![allow(clippy::unwrap_used)]
mod support;

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use {
    async_trait::async_trait,
    futures_util::StreamExt,
    moonkit_llm::{
        ChatMessage, CompletionResponse, Error as Failure, EventStream, LlmProvider, ProviderEntry,
        StreamEvent,
    },
    moonkit_provider_setup::*,
    moonkit_providers::Endpoint,
    tokio::sync::Semaphore,
};

#[tokio::test]
async fn custom_discovery_and_billable_probe_hit_different_endpoints() {
    let (root, requests) = support::fixture(vec![
        (200,r#"{"data":[{"id":"fixture-chat"}]}"#),
        (200,r#"{"choices":[{"message":{"content":"ok"}}]}"#),
        (200,"data: {\"choices\":[{\"delta\":{\"content\":\"pong\"},\"index\":0}]}\n\ndata: [DONE]\n\n"),
    ]).await;
    let endpoint = Endpoint::new("work", &format!("{root}/v1"), Some("fixture-key")).unwrap();
    let cancel = CancellationToken::new();
    let models = discover_models(&endpoint, "custom", &ProviderEntry::default(), &cancel)
        .await
        .unwrap();
    let model = endpoint.model(&models[0].id);
    assert_eq!(
        probe_model(&model, &cancel).await.unwrap(),
        ProbeStatus::Supported
    );
    let mut events = model.stream(vec![ChatMessage::user("hello")]);
    assert!(matches!(events.next().await,Some(StreamEvent::Delta(text)) if text=="pong"));
    let seen = requests.await.unwrap();
    assert!(seen[0].starts_with("GET /v1/models "));
    assert!(seen[1].starts_with("POST /v1/chat/completions "));
    let body: serde_json::Value =
        serde_json::from_str(seen[1].split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["stream"], false);
    assert_eq!(body["max_tokens"], 1);
    let chat: serde_json::Value =
        serde_json::from_str(seen[2].split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(chat["stream"], true);
    assert_eq!(body["model"], "fixture-chat");
    assert!(seen.iter().all(|r| {
        r.to_ascii_lowercase()
            .contains("authorization: bearer fixture-key")
    }));
}

struct TestModel {
    count: AtomicUsize,
    gate: Semaphore,
    failure: Option<Failure>,
}

impl TestModel {
    fn new(failure: Option<Failure>) -> Arc<Self> {
        Arc::new(Self {
            count: AtomicUsize::default(),
            gate: Semaphore::new(0),
            failure,
        })
    }

    fn target(self: &Arc<Self>, instance: &str) -> ProbeTarget {
        ProbeTarget {
            instance: instance.into(),
            model: "same".into(),
            provider: self.clone(),
        }
    }
}

#[async_trait]
impl LlmProvider for TestModel {
    fn name(&self) -> &str {
        "test"
    }

    fn id(&self) -> &str {
        "same"
    }

    fn stream(&self, _: Vec<ChatMessage>) -> EventStream<'_> {
        Box::pin(futures_util::stream::pending())
    }

    async fn complete(
        &self,
        _: &[ChatMessage],
        _: &[serde_json::Value],
    ) -> moonkit_llm::Result<CompletionResponse> {
        Err(Failure::Unavailable)
    }

    async fn probe(&self) -> moonkit_llm::Result<()> {
        self.count.fetch_add(1, Ordering::SeqCst);
        if let Some(e) = &self.failure {
            return Err(e.clone());
        }
        let _permit = self.gate.acquire().await.unwrap();
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn cooldown_is_scoped_and_retry_after_is_respected() {
    let runner = ProbeRunner::default();
    let limited = TestModel::new(Some(Failure::RateLimited {
        retry_after: Some(Duration::from_secs(5)),
    }));
    let other = TestModel::new(Some(Failure::ModelNotFound));
    let cancel = CancellationToken::new();
    let mut progress = Vec::new();
    let outcomes = runner
        .run(
            vec![limited.target("a"), limited.target("a"), other.target("b")],
            &cancel,
            |p| progress.push(p.completed),
        )
        .await
        .unwrap();
    assert_eq!(progress, (1..=outcomes.len()).collect::<Vec<_>>());
    assert!(outcomes.iter().any(|o| o.status
        == ProbeStatus::Unsupported {
            reason: ProbeFailure::ModelNotFound
        }));
    assert_eq!(limited.count.load(Ordering::SeqCst), 1);
    for (wait, calls) in [(4, 1), (1, 2)] {
        tokio::time::advance(Duration::from_secs(wait)).await;
        let results = runner
            .run(vec![limited.target("a")], &cancel, |_| {})
            .await
            .unwrap();
        assert_eq!(results[0].status, ProbeStatus::Limited);
        assert_eq!(limited.count.load(Ordering::SeqCst), calls);
    }
}

#[tokio::test(start_paused = true)]
async fn both_limits_hold_and_cancelling_drops_all_work_without_progress() {
    let runner = ProbeRunner::new(2, 1);
    let a = TestModel::new(None);
    let b = TestModel::new(None);
    let c = TestModel::new(None);
    let cancel = CancellationToken::new();
    let mut progress = Vec::new();
    let result = runner.run(
        vec![a.target("a"), a.target("a"), b.target("b"), c.target("c")],
        &cancel,
        |p| progress.push(p),
    );
    let abort = async {
        tokio::task::yield_now().await;
        assert_eq!(a.count.load(Ordering::SeqCst), 1);
        assert_eq!(b.count.load(Ordering::SeqCst), 1);
        assert_eq!(c.count.load(Ordering::SeqCst), 0);
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(result, abort);
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(progress.is_empty());
    a.gate.add_permits(1);
    let done = runner
        .run(vec![a.target("a")], &CancellationToken::new(), |_| {})
        .await
        .unwrap();
    assert_eq!(done[0].status, ProbeStatus::Supported);
}

#[tokio::test(start_paused = true)]
async fn timeout_and_auth_do_not_mean_unsupported() {
    for (failure, reason) in [
        (None, ProbeFailure::Timeout),
        (Some(Failure::Authentication), ProbeFailure::Authentication),
    ] {
        let provider = TestModel::new(failure);
        let status = probe_model(provider.as_ref(), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(status, ProbeStatus::Unavailable { reason });
    }
}

#[tokio::test]
async fn cancelling_while_the_http_peer_withholds_a_reply_closes_discovery_and_probe() {
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, BufReader},
        net::TcpListener,
        time::timeout,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint::new(
        "instance",
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        None,
    )
    .unwrap();
    for method in ["GET", "POST"] {
        let cancel = CancellationToken::new();
        let client = async {
            if method == "GET" {
                return discover_models(&endpoint, "custom", &ProviderEntry::default(), &cancel)
                    .await
                    .map(|_| ());
            }
            probe_model(&endpoint.model("test"), &cancel)
                .await
                .map(|_| ())
        };
        let server = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert!(line.starts_with(method));
            cancel.cancel();
            // No response. Dropping the operation must also close the socket.
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).await.unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(client, server)
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(Error::Cancelled)));
    }
}

#[tokio::test]
async fn a_rejected_key_never_silently_uses_the_static_catalog() {
    let (root, requests) = support::fixture(vec![(401, "untrusted")]).await;
    let endpoint = Endpoint::new("custom", &root, Some("fixture-only")).unwrap();
    let result = discover_models(
        &endpoint,
        "openai",
        &ProviderEntry::default(),
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(
        result,
        Err(Error::Discovery(moonkit_providers::Error::Request(
            Failure::Authentication
        )))
    ));
    assert!(requests.await.unwrap()[0].starts_with("GET /models "));
}

#[tokio::test(start_paused = true)]
async fn typed_http_failures_match_native_errors_without_echoing_remote_text() {
    for (status, expected) in [
        (401, ProbeStatus::Unavailable {
            reason: ProbeFailure::Authentication,
        }),
        (402, ProbeStatus::Limited),
        (403, ProbeStatus::Unsupported {
            reason: ProbeFailure::PermissionDenied,
        }),
        (404, ProbeStatus::Unsupported {
            reason: ProbeFailure::ModelNotFound,
        }),
        (408, ProbeStatus::Unavailable {
            reason: ProbeFailure::Timeout,
        }),
        (429, ProbeStatus::Limited),
        (504, ProbeStatus::Unavailable {
            reason: ProbeFailure::Timeout,
        }),
    ] {
        let model = TestModel::new(Some(Failure::Http { status }));
        assert_eq!(
            probe_model(model.as_ref(), &CancellationToken::new())
                .await
                .unwrap(),
            expected
        );
    }
    let model = TestModel::new(Some(Failure::Protocol("private response".into())));
    let result = probe_model(model.as_ref(), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result, ProbeStatus::Unavailable {
        reason: ProbeFailure::RequestFailed
    });
}

#[tokio::test(start_paused = true)]
async fn a_global_queue_that_outlives_backoff_cannot_resume_billing_a_stopped_instance() {
    let runner = ProbeRunner::new(1, 1);
    let limited = TestModel::new(Some(Failure::RateLimited { retry_after: None }));
    let busy = TestModel::new(None);
    let cancel = CancellationToken::new();
    let batch = runner.run(
        vec![
            limited.target("first"),
            busy.target("second"),
            limited.target("first"),
        ],
        &cancel,
        |_| {},
    );
    let advance = async {
        tokio::task::yield_now().await;
        assert_eq!(busy.count.load(Ordering::SeqCst), 1);
        tokio::time::advance(Duration::from_secs(2)).await;
        busy.gate.add_permits(1);
    };
    let (results, ()) = tokio::join!(batch, advance);
    assert!(
        results
            .unwrap()
            .iter()
            .any(|r| r.instance == "second" && r.status == ProbeStatus::Supported)
    );
    assert_eq!(limited.count.load(Ordering::SeqCst), 1);
    let _ = runner
        .run(vec![limited.target("first")], &cancel, |_| {})
        .await
        .unwrap();
    assert_eq!(limited.count.load(Ordering::SeqCst), 2);
}
