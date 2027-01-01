//! Pace all Mistral models sharing an endpoint. Independent accounts and
//! arbitrary compatible servers never consume one another's slots.
use {
    super::transport,
    moonkit_llm::{Error, Result},
    reqwest::{RequestBuilder, Response},
    std::time::Duration,
    tokio::{
        sync::Mutex,
        time::{Instant, sleep, sleep_until},
    },
};

const INTERVAL: Duration = Duration::from_millis(1250);

#[derive(Default)]
pub(super) struct Pacing {
    last: Mutex<Option<Instant>>,
}

impl Pacing {
    async fn acquire(&self) {
        let mut last = self.last.lock().await;
        if let Some(previous) = *last {
            sleep_until(previous + INTERVAL).await;
        }
        *last = Some(Instant::now());
    }

    pub(super) async fn send(
        &self,
        request: impl Fn() -> Result<RequestBuilder>,
    ) -> Result<Response> {
        let mut backoff = [Duration::from_secs(1), Duration::from_secs(2)].into_iter();
        loop {
            self.acquire().await;
            match transport::inference(request()?).await {
                Err(Error::RateLimited { retry_after }) => {
                    let Some(fallback) = backoff.next() else {
                        return Err(Error::RateLimited { retry_after });
                    };
                    let delay = retry_after.unwrap_or(fallback);
                    if delay > Duration::from_secs(30) {
                        return Err(Error::RateLimited { retry_after });
                    }
                    sleep(delay).await;
                },
                result => return result,
            }
        }
    }
}

#[cfg(test)]
mod tests;
