//! Moltis Responses WebSocket transport. A pool belongs to a configured
//! provider and its clones, so account changes cannot reuse another session.
use {
    super::{
        Channel, Endpoint, Protocol, Provider,
        backend::Backend,
        sse::{MAX_EVENT_BYTES, StreamState},
        transport,
    },
    futures_util::{FutureExt, SinkExt, StreamExt, stream::BoxStream},
    moonkit_llm::{Error, ProviderStreamTransport, Result, StreamEvent},
    reqwest::{Method, StatusCode, Upgraded, Version},
    serde_json::{Value, json},
    std::{
        sync::{Arc, Mutex},
        time::Duration,
    },
    tokio::time::{Instant, timeout},
    tokio_tungstenite::{
        WebSocketStream,
        tungstenite::{
            Message,
            handshake::{client::generate_key, derive_accept_key},
            protocol::{Role, WebSocketConfig},
        },
    },
};

const IDLE: Duration = Duration::from_secs(55);
const LIFETIME: Duration = Duration::from_secs(300);
const IO_TIMEOUT: Duration = Duration::from_secs(120);

struct Connection {
    socket: WebSocketStream<Upgraded>,
    created: Instant,
}

// Sleeping tasks hold only a weak pool reference. Checking out a connection
// or dropping the provider cancels its timer, even before the first poll.
struct Expiry(tokio::task::JoinHandle<()>);
impl Drop for Expiry {
    fn drop(&mut self) {
        self.0.abort();
    }
}
struct Idle {
    connection: Connection,
    deadline: Instant,
    _expiry: Expiry,
}

#[derive(Clone)]
pub(super) struct Pool {
    idle: Arc<Mutex<Vec<Idle>>>,
    transport: ProviderStreamTransport,
}

impl Provider {
    /// Select the Responses streaming transport. Auto can retry setup over
    /// SSE before sending response.create. It never replays inference.
    #[must_use]
    pub fn with_stream_transport(mut self, transport: ProviderStreamTransport) -> Self {
        self.channel = match transport {
            ProviderStreamTransport::Sse => Channel::Sse,
            ProviderStreamTransport::Auto | ProviderStreamTransport::Websocket => {
                Channel::Socket(Pool {
                    idle: Arc::default(),
                    transport,
                })
            },
        };
        self
    }
}

impl Pool {
    fn checkout(&self) -> Option<Connection> {
        loop {
            let idle = self
                .idle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pop()?;
            if idle.deadline <= Instant::now() {
                continue;
            }
            let mut connection = idle.connection;
            // A queued close or unsolicited data belongs to the old turn.
            // Discard it before sending a new request. Never retry a send.
            for _ in 0..8 {
                match connection.socket.next().now_or_never() {
                    None => return Some(connection),
                    Some(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
                    Some(_) => break,
                }
            }
        }
    }

    fn recycle(&self, connection: Connection) {
        let mut pool = self
            .idle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if pool.len() >= 4 || connection.created.elapsed() >= LIFETIME {
            return;
        }
        let deadline = (Instant::now() + IDLE).min(connection.created + LIFETIME);
        let weak = Arc::downgrade(&self.idle);
        let expiry = Expiry(tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            if let Some(pool) = weak.upgrade() {
                let mut idle = pool
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                idle.retain(|entry| entry.deadline > Instant::now());
            }
        }));
        pool.push(Idle {
            connection,
            deadline,
            _expiry: expiry,
        });
    }

    async fn connect(&self, endpoint: &Endpoint) -> Result<Connection> {
        if let Some(connection) = self.checkout() {
            return Ok(connection);
        }
        // Upgrade via the same client. This preserves the host's TLS, proxy,
        // DNS, credential and redirect policy on both transports.
        let key = generate_key();
        let response = endpoint
            .request(Method::GET, "responses")?
            .version(Version::HTTP_11)
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", &key)
            .header("OpenAI-Beta", "responses=v1")
            .send()
            .await
            .map_err(transport::network)?;
        if response.status() != StatusCode::SWITCHING_PROTOCOLS {
            if matches!(response.status().as_u16(), 404 | 501) {
                // These refer to the upgrade route, before a model is selected.
                return Err(Error::Http {
                    status: response.status().as_u16(),
                });
            }
            return Err(transport::failure(response).await);
        }
        let headers = response.headers();
        let valid = |name: &str, value: &str| {
            headers
                .get_all(name)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(','))
                .any(|token| token.trim().eq_ignore_ascii_case(value))
        };
        if !valid("upgrade", "websocket")
            || !valid("connection", "upgrade")
            || headers
                .get("sec-websocket-accept")
                .is_none_or(|v| v.as_bytes() != derive_accept_key(key.as_bytes()).as_bytes())
        {
            return Err(Error::Protocol("invalid WebSocket handshake".into()));
        }
        let upgraded = response.upgrade().await.map_err(transport::network)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_EVENT_BYTES))
            .max_frame_size(Some(MAX_EVENT_BYTES));
        let socket = WebSocketStream::from_raw_socket(upgraded, Role::Client, Some(config)).await;
        let now = Instant::now();
        Ok(Connection {
            socket,
            created: now,
        })
    }

    pub(super) async fn start(
        &self,
        endpoint: &Endpoint,
        protocol: Protocol,
        body: &mut Value,
    ) -> Result<Option<BoxStream<'static, Result<StreamEvent>>>> {
        let auto = self.transport == ProviderStreamTransport::Auto;
        if protocol != Protocol::Responses || !matches!(endpoint.backend, Backend::Compatible) {
            if auto {
                return Ok(None);
            }
            return Err(Error::InvalidRequest(
                "WebSocket requires a compatible Responses endpoint".into(),
            ));
        }
        let mut connection = match self.connect(endpoint).await {
            Ok(connection) => connection,
            Err(
                Error::Http {
                    status: 200..=299 | 400 | 404 | 405 | 426 | 501,
                }
                | Error::Transport(_)
                | Error::Timeout,
            ) if auto => return Ok(None),
            Err(Error::Transport(_) | Error::Timeout | Error::Unavailable) => {
                return Err(Error::NotSent);
            },
            Err(error) => return Err(error),
        };
        // Only change the HTTP payload after the last possible SSE fallback.
        let fields = body
            .as_object_mut()
            .ok_or_else(|| Error::InvalidRequest("expected Responses request".into()))?;
        fields.remove("stream");
        fields.remove("background");
        fields.insert("type".into(), json!("response.create"));
        fields.insert("store".into(), json!(false));
        timeout(
            IO_TIMEOUT,
            connection
                .socket
                .send(Message::Text(body.to_string().into())),
        )
        .await
        .map_err(|_| Error::DeliveryUnknown)?
        .map_err(|_| Error::DeliveryUnknown)?;
        let pool = self.clone();
        Ok(Some(Box::pin(async_stream::try_stream! {
            let mut state = StreamState::new(Protocol::Responses);
            loop {
                let frame = timeout(IO_TIMEOUT, connection.socket.next()).await
                    .map_err(|_| Error::DeliveryUnknown)?.ok_or(Error::DeliveryUnknown)?.map_err(|_| Error::DeliveryUnknown)?;
                let data = match frame {
                    Message::Text(data) => data,
                    Message::Ping(_) | Message::Pong(_) => continue,
                    Message::Close(_) => Err(Error::DeliveryUnknown)?,
                    Message::Binary(_) | Message::Frame(_) => Err(Error::Protocol("invalid WebSocket event".into()))?,
                };
                for event in state.decode(data.as_str(),None)? {
                    if matches!(event,StreamEvent::Done(_)) {
                        pool.recycle(connection);
                        yield event;
                        return;
                    }
                    yield event;
                }
            }
        })))
    }
}
