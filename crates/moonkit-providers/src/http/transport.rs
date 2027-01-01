use {
    futures_util::{Stream, StreamExt},
    moonkit_llm::{Error, EventStream, Result, StreamEvent},
    reqwest::{RequestBuilder, Response},
    serde_json::Value,
    std::{sync::Arc, time::Duration},
};

/// Callers may stop polling after the terminal event. Drop the generator
/// (including its response and parser buffers) before handing that event out.
pub(super) fn events<'a>(
    stream: impl Stream<Item = Result<StreamEvent>> + Send + 'a,
) -> EventStream<'a> {
    Box::pin(async_stream::stream! {
        let terminal = {
            let mut source = std::pin::pin!(stream);
            loop {
                match source.next().await {
                    Some(Ok(event @ (StreamEvent::Done(_) | StreamEvent::Error(_)))) => break event,
                    Some(Ok(event)) => yield event,
                    Some(Err(error)) => break StreamEvent::Error(error),
                    None => break StreamEvent::Error(Error::DeliveryUnknown),
                }
            }
        };
        yield terminal;
    })
}

pub(super) fn network(error: reqwest::Error) -> Error {
    if error.is_timeout() {
        return Error::Timeout;
    }
    Error::Transport(Arc::new(error.without_url()))
}

/// A failed connect is the only network error that proves the POST never
/// reached the server. A failed write may have flushed some or all bytes.
pub(super) fn dispatch_error(error: reqwest::Error) -> Error {
    if error.is_connect() {
        return Error::NotSent;
    }
    if error.is_builder() {
        return Error::InvalidRequest("invalid inference request".into());
    }
    Error::DeliveryUnknown
}

/// A 2xx response or a sent WebSocket frame crosses the retry boundary.
/// A rate-limit or context error inside a stream cannot establish that
/// generation never started. Keep local protocol diagnostics terminal.
pub(super) fn after_acceptance(error: Error) -> Error {
    if matches!(
        error,
        Error::ContextLengthExceeded | Error::ContextLengthInterrupted
    ) {
        return Error::ContextLengthInterrupted;
    }
    if matches!(
        error,
        Error::Protocol(_) | Error::Cancelled | Error::UnsupportedTools { .. }
    ) {
        return error;
    }
    Error::DeliveryUnknown
}

pub(super) async fn inference(req: RequestBuilder) -> Result<Response> {
    let response = req.send().await.map_err(dispatch_error)?;
    if response.status().is_success() {
        return Ok(response);
    }
    Err(inference_failure(response).await)
}

pub(super) async fn inference_failure(response: Response) -> Error {
    let status = response.status();
    let error = failure(response).await;
    rejected(status, error)
}

/// A gateway failure can hide a completed generation even if its body
/// carries a code that normally signals a retryable rejection.
fn rejected(status: reqwest::StatusCode, error: Error) -> Error {
    if status.is_server_error()
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
        || matches!(error, Error::Unavailable | Error::Timeout)
    {
        return Error::DeliveryUnknown;
    }
    error
}

pub(super) async fn send(req: RequestBuilder) -> Result<Response> {
    let response = req.send().await.map_err(network)?;
    if response.status().is_success() {
        return Ok(response);
    }
    Err(failure(response).await)
}

pub(super) async fn failure(response: Response) -> Error {
    let status = response.status();
    if matches!(status.as_u16(), 400 | 403 | 422 | 429) {
        let headers = response.headers().clone();
        let body = read_json(response, 64 * 1024).await.ok();
        return classify(status, &headers, body.as_ref());
    }
    classify(status, response.headers(), None)
}

pub(super) fn classify(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: Option<&Value>,
) -> Error {
    let delay = |name: &str| headers.get(name)?.to_str().ok()?.parse::<u64>().ok();
    let retry_after = delay("retry-after-ms")
        .map(Duration::from_millis)
        .or_else(|| delay("retry-after").map(Duration::from_secs));
    let fallback = match status.as_u16() {
        401 => Error::Authentication,
        402 => Error::QuotaExceeded,
        403 => Error::PermissionDenied,
        404 => Error::ModelNotFound,
        408 | 504 => Error::Timeout,
        413 => Error::ContextLengthExceeded,
        429 => Error::RateLimited { retry_after },
        500..=599 => Error::Unavailable,
        status => Error::Http { status },
    };

    // Inspect only structured codes. A remote error message can echo
    // credentials, tool arguments or an entire conversation.
    match body.and_then(remote_error) {
        Some(Error::RateLimited { .. }) => Error::RateLimited { retry_after },
        Some(error) => error,
        None => fallback,
    }
}

/// Incomplete Responses report a stop reason separately from API errors.
/// This is evidence of an interrupted generation, never a safe rejection.
pub(super) fn interrupted(body: &Value) -> Option<Error> {
    if [body, &body["response"]].iter().any(|item| {
        matches!(
            item["incomplete_details"]["reason"].as_str(),
            Some("context_length_exceeded" | "model_context_window_exceeded")
        )
    }) {
        return Some(Error::ContextLengthInterrupted);
    }
    remote_error(body)
}

pub(crate) fn remote_error(body: &Value) -> Option<Error> {
    let error = body
        .get("error")
        .filter(|error| !error.is_null())
        .or_else(|| {
            body.pointer("/response/error")
                .filter(|error| !error.is_null())
        })
        .unwrap_or(body);
    for code in [&error["code"], &error["type"]] {
        let failure = match code.as_str() {
            Some("insufficient_quota" | "billing_hard_limit_reached" | "quota_exceeded") => {
                Error::QuotaExceeded
            },
            Some("rate_limit_exceeded" | "rate_limit_error" | "rate_limit_reached") => {
                Error::RateLimited { retry_after: None }
            },
            Some("context_length_exceeded" | "prompt_too_long") => Error::ContextLengthExceeded,
            Some("invalid_api_key" | "authentication_error") => Error::Authentication,
            Some("permission_error") => Error::PermissionDenied,
            Some("model_not_found" | "not_found_error") => Error::ModelNotFound,
            Some("overloaded_error" | "server_error" | "api_error") => Error::Unavailable,
            _ => continue,
        };
        return Some(failure);
    }
    None
}

pub(super) async fn json(response: Response) -> Result<Value> {
    let body = read_json(response, 16 * 1024 * 1024).await?;
    if body.get("error").is_some_and(|e| !e.is_null()) {
        return Err(remote_error(&body)
            .unwrap_or_else(|| Error::Protocol("provider rejected request".into())));
    }
    Ok(body)
}

pub(super) async fn read_json(mut response: Response, limit: usize) -> Result<Value> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if chunk.len() > limit - bytes.len() {
            return Err(Error::Protocol("response too large".into()));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|error| {
        if error.is_eof() {
            Error::UnexpectedEof
        } else {
            Error::Protocol("invalid JSON".into())
        }
    })
}

#[cfg(feature = "provider-genai")]
pub(super) fn inference_status(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: &str,
) -> Error {
    let payload = match status.as_u16() {
        400 | 403 | 422 | 429 => serde_json::from_str(body).ok(),
        _ => None,
    };
    let error = classify(status, headers, payload.as_ref());
    rejected(status, error)
}
