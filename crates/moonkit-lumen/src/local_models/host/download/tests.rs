use super::*;

struct Synthetic;

#[async_trait::async_trait]
impl HubTransport for Synthetic {
    async fn get(&self, url: Url) -> SetupResult<HubResponse> {
        Ok(HubResponse {
            content_length: (url.path() == "/declared").then_some(8),
            chunks: futures_util::stream::iter([Ok(vec![0; 4]), Ok(vec![0; 4])]).boxed(),
        })
    }
}

#[tokio::test]
async fn the_download_limit_spans_all_shards_even_without_content_lengths() -> anyhow::Result<()> {
    let budget = Budget {
        transport: Synthetic,
        left: Arc::new(AtomicU64::new(12)),
    };
    let url = Url::parse("https://fixture.invalid/declared")?;
    let mut first = budget.get(url.clone()).await?;
    assert!(first.chunks.next().await.is_some_and(|chunk| chunk.is_ok()));
    assert!(first.chunks.next().await.is_some_and(|chunk| chunk.is_ok()));
    assert!(
        matches!(budget.get(url.clone()).await, Err(SetupError::Cache(e)) if e.kind() == std::io::ErrorKind::StorageFull)
    );
    let mut next = budget.get(url.join("/unknown")?).await?;
    assert!(next.chunks.next().await.is_some_and(|chunk| chunk.is_ok()));
    assert!(
        matches!(next.chunks.next().await, Some(Err(SetupError::Cache(e))) if e.kind() == std::io::ErrorKind::StorageFull)
    );
    Ok(())
}

#[tokio::test]
async fn coalesced_progress_keeps_start_but_a_cache_hit_has_no_start() -> anyhow::Result<()> {
    use DownloadProgress::{Cached, Complete, Starting, Transferring};
    let update = Transferring {
        downloaded: 4,
        total: Some(8),
    };
    let done = Complete { downloaded: 8 };
    for (events, expected) in [
        (vec![done], vec![Starting, done]),
        (vec![update, done], vec![Starting, update, done]),
        (vec![Starting, done], vec![Starting, done]),
        (vec![Cached], vec![Cached]),
    ] {
        let (mut rx, socket) = tokio::net::UnixStream::pair()?;
        let (_, mut tx) = socket.into_split();
        let mut progress = Progress::new(&mut tx);
        for event in events {
            progress.send(event).await?;
        }
        drop(tx);
        for want in expected {
            assert!(
                matches!(wire::receive::<Reply>(&mut rx).await?, Reply::Progress(actual) if actual == want)
            );
        }
        assert!(wire::receive::<Reply>(&mut rx).await.is_err());
    }
    Ok(())
}
