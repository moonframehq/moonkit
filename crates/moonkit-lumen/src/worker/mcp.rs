//! Stdio tools supplied by the host in session/new and session/load. The
//! model selects a registered tool, never a command, credential or address.

use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use {
    acp::v1::{McpServer, McpServerStdio},
    base64::{Engine, engine::general_purpose::STANDARD},
    moonkit_harness::ToolOutcome,
    moonkit_llm::ToolCall,
    serde_json::{Value, json},
    tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        process::{Child, ChildStdin, ChildStdout, Command},
        sync::Mutex,
        time::timeout,
    },
};

fn builtin(server: &McpServerStdio) -> Option<Vec<Value>> {
    crate::platform::get()?.builtin(server)
}

#[derive(Default)]
pub(super) struct Tools {
    pub(super) unavailable: bool,
    servers: Vec<Mutex<Server>>,
    items: BTreeMap<String, Item>,
}

enum Server {
    Deferred(PathBuf, McpServerStdio),
    Connected(Connection),
}

impl Server {
    async fn discover(cwd: PathBuf, server: McpServerStdio) -> io::Result<(Self, Vec<Value>)> {
        if let Some(list) = builtin(&server) {
            return Ok((Self::Deferred(cwd, server), list));
        }
        let (connection, list) = Connection::open(&cwd, &server).await?;
        Ok((Self::Connected(connection), list))
    }

    async fn connection(&mut self) -> io::Result<&mut Connection> {
        if let Self::Deferred(cwd, server) = self {
            let (connection, list) =
                timeout(Duration::from_secs(5), Connection::open(cwd, server)).await??;
            // An upgrade between discovery and approval may have changed
            // the helper on disk. Never dispatch against a different catalog.
            if builtin(server).as_ref() != Some(&list) {
                return Err(invalid());
            }
            *self = Self::Connected(connection);
        }
        match self {
            Self::Connected(connection) => Ok(connection),
            Self::Deferred(..) => Err(invalid()),
        }
    }
}

struct Item {
    index: usize,
    name: String,
    schema: Value,
}

impl Tools {
    pub(super) async fn connect(cwd: &Path, servers: &[McpServer]) -> Self {
        let mut result = Self::default();
        let mut tasks = tokio::task::JoinSet::new();
        let mut names = HashSet::new();
        result.unavailable = servers.len() > 16;
        for server in servers.iter().take(16) {
            let McpServer::Stdio(server) = server else {
                result.unavailable = true;
                continue;
            };
            if server.name.is_empty() || server.name.contains("__") || !names.insert(&server.name) {
                result.unavailable = true;
                continue;
            }
            let cwd = cwd.to_owned();
            let server = server.clone();
            tasks.spawn(async move {
                let name = server.name.clone();
                let opened = timeout(Duration::from_secs(5), Server::discover(cwd, server)).await;
                (name, opened)
            });
        }
        while let Some(task) = tasks.join_next().await {
            let Ok((server, Ok(Ok((connection, list))))) = task else {
                result.unavailable = true;
                continue;
            };
            let index = result.servers.len();
            result.servers.push(Mutex::new(connection));
            for tool in list {
                let Some(name) = tool["name"].as_str() else {
                    continue;
                };
                let key = format!("mcp__{server}__{name}");
                if name.is_empty()
                    || result.items.contains_key(&key)
                    || key.len() > 64
                    || !key
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                    || !tool["inputSchema"].is_object()
                    || result.items.len() >= 128
                {
                    result.unavailable = true;
                    continue;
                }
                let schema = json!({"type":"function","function":{"name":key,
                    "description":tool["description"].as_str().unwrap_or(name),"parameters":tool["inputSchema"]}});
                result.items.insert(key, Item {
                    index,
                    name: name.into(),
                    schema,
                });
            }
        }
        result
    }

    // The worker's server list and cwd are fixed for this session. Only
    // unstarted built-ins have a static catalog. Never keep a child process,
    // an external listing or a failed discovery across turns.
    pub(super) fn into_builtins(mut self) -> Option<Self> {
        if self.unavailable
            || !self
                .servers
                .iter_mut()
                .all(|server| matches!(server.get_mut(), Server::Deferred(..)))
        {
            return None;
        }
        Some(self)
    }

    pub(super) fn schemas(&self) -> impl Iterator<Item = Value> + '_ {
        self.items.values().map(|item| item.schema.clone())
    }

    pub(super) async fn call(&self, call: &ToolCall) -> Option<ToolOutcome> {
        let item = self.items.get(&call.name)?;
        let mut server = self.servers[item.index].lock().await;
        let Ok(connection) = server.connection().await else {
            return Some(ToolOutcome::Failure("MCP server unavailable".into()));
        };
        let response = connection
            .request(
                "tools/call",
                json!({"name":item.name, "arguments":call.arguments}),
            )
            .await;
        Some(match response {
            Ok(value) if value["isError"] != true => outcome(value),
            _ => ToolOutcome::Failure("MCP call failed".into()),
        })
    }
}

// Only a typed, successful image block can become vision input. Do not
// forward base64 in a text tool result or reinterpret arbitrary JSON text.
fn outcome(mut value: Value) -> ToolOutcome {
    let Some(blocks) = value["content"].as_array() else {
        return ToolOutcome::Failure("Missing MCP content".into());
    };
    let mut images = blocks.iter().filter(|block| block["type"] == "image");
    let Some(image) = images.next() else {
        return ToolOutcome::Success(value["content"].take());
    };
    if let (
        Some(media_type @ ("image/png" | "image/jpeg" | "image/gif" | "image/webp")),
        Some(data),
    ) = (image["mimeType"].as_str(), image["data"].as_str())
        && images.next().is_none()
        && !data.is_empty()
        && STANDARD.decode(data).is_ok()
    {
        return ToolOutcome::Image {
            media_type: media_type.into(),
            data: data.into(),
        };
    }
    ToolOutcome::Failure("Unsupported MCP image result".into())
}

struct Connection {
    _child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    next: u64,
}

fn invalid() -> io::Error {
    io::Error::other("Invalid MCP response")
}

impl Connection {
    async fn open(cwd: &Path, server: &McpServerStdio) -> io::Result<(Self, Vec<Value>)> {
        let mut child = Command::from(crate::platform::command(&server.command))
            .args(&server.args)
            .current_dir(cwd)
            .kill_on_drop(true)
            .envs(server.env.iter().map(|pair| (&pair.name, &pair.value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut conn = Self {
            input: child.stdin.take().ok_or_else(invalid)?,
            output: BufReader::new(child.stdout.take().ok_or_else(invalid)?),
            next: 0,
            _child: child,
        };
        conn.request(
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"sheprd-acp","version":env!("CARGO_PKG_VERSION")}}),
        )
        .await?;
        conn.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await?;
        let mut listing = conn.request("tools/list", json!({})).await?;
        let Value::Array(list) = listing["tools"].take() else {
            return Err(invalid());
        };
        Ok((conn, list))
    }

    async fn send(&mut self, message: Value) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(&message)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await
    }

    async fn request(&mut self, method: &str, params: Value) -> io::Result<Value> {
        self.next += 1;
        self.send(json!({"jsonrpc":"2.0","method":method,"params":params,"id":self.next}))
            .await?;
        const LIMIT: u64 = 1024 * 1024;
        for _ in 0..64 {
            let mut bytes = Vec::new();
            (&mut self.output)
                .take(LIMIT)
                .read_until(b'\n', &mut bytes)
                .await?;
            if bytes.last() != Some(&b'\n') {
                return Err(invalid());
            }
            let mut message: Value = serde_json::from_slice(&bytes)?;
            if message["id"] == self.next && message.get("method").is_none() {
                return message
                    .get_mut("result")
                    .map(Value::take)
                    .ok_or_else(invalid);
            }
        }
        Err(invalid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reuse_requires_a_complete_unopened_builtin_listing() -> anyhow::Result<()> {
        use {
            anyhow::Context,
            secrecy::SecretString,
            std::{io, path::PathBuf},
        };

        struct Fixture;
        impl crate::Platform for Fixture {
            fn config_dir(&self) -> io::Result<PathBuf> {
                Err(io::ErrorKind::Unsupported.into())
            }

            fn config_root(&self) -> io::Result<PathBuf> {
                Err(io::ErrorKind::Unsupported.into())
            }

            fn state_dir(&self) -> Option<PathBuf> {
                None
            }

            fn home_dir(&self) -> Option<PathBuf> {
                None
            }

            fn instructions(&self) -> &'static str {
                "test"
            }

            fn read_secret(&self, _: &Path, _: &str) -> io::Result<Option<SecretString>> {
                Ok(None)
            }

            fn save_secret(&self, _: &Path, _: &str, _: Option<&SecretString>) -> io::Result<()> {
                Err(io::ErrorKind::Unsupported.into())
            }

            fn builtin(&self, server: &McpServerStdio) -> Option<Vec<Value>> {
                (server.name == "fixture")
                    .then(|| vec![json!({"name":"inspect","inputSchema":{"type":"object"}})])
            }
        }
        crate::install(&Fixture)?;
        assert!(matches!(
            crate::install(&Fixture),
            Err(crate::Error::AlreadyInstalled)
        ));
        let server = McpServer::Stdio(McpServerStdio::new("fixture", "no-such-command"));
        let cwd = std::env::temp_dir();
        let tools = Tools::connect(&cwd, std::slice::from_ref(&server)).await;
        let schemas = tools.schemas().collect::<Vec<_>>();
        assert!(!schemas.is_empty());
        let cached = tools.into_builtins().context("deferred built-in")?;
        assert_eq!(cached.schemas().collect::<Vec<_>>(), schemas);

        let partial = Tools::connect(&cwd, &[server.clone(), server]).await;
        assert!(partial.unavailable);
        assert!(partial.into_builtins().is_none());
        Ok(())
    }

    #[test]
    fn only_typed_image_blocks_are_promoted() {
        let image = json!({"type":"image","mimeType":"image/png","data":"eA=="});
        let text = json!([{"type":"text","text":image.to_string()}]);
        assert_eq!(outcome(json!({"content":text})), ToolOutcome::Success(text));
        assert_eq!(outcome(json!({"content":[image]})), ToolOutcome::Image {
            media_type: "image/png".into(),
            data: "eA==".into()
        });
        assert!(matches!(
            outcome(json!({"content":[image,image]})),
            ToolOutcome::Failure(_)
        ));
        assert!(matches!(
            outcome(json!({"content":[{"type":"image","mimeType":"image/png","data":"!"}]})),
            ToolOutcome::Failure(_)
        ));
    }
}
