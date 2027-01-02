//! Provider choices and private continuation state. The chat transcript
//! cannot reconstruct opaque tool metadata or original multimodal blocks.

mod checkpoint;
mod log;

pub(super) use log::Append;

use {
    crate::protocol::ModelStatus,
    std::{
        fs::File,
        io::Read,
        path::{Path, PathBuf},
        sync::Arc,
    },
};

use {
    crate::{platform as local_path, private_file, protocol::Snapshot},
    acp::v1 as wire,
    moonkit_llm::{ChatMessage, ContentPart, ToolMode, UserContent},
    serde::{Deserialize, Serialize},
    serde_json::{Value, json},
    uuid::Uuid,
};

use super::{Host, Outbox, ReasoningEffort, Response, out, providers};

const REFRESH: &str = "refresh_models";
fn instructions() -> &'static str {
    crate::platform::get().map_or("", |app| app.instructions())
}
const MAX_HISTORY: u64 = 64 * 1024 * 1024;

fn profile() -> Result<&'static str, wire::Error> {
    match std::env::var("SHEPRD_PROVIDER_PROFILE") {
        Err(std::env::VarError::NotPresent) => Ok("sheprd"),
        Ok(name) if name == "simple" => Ok("simple"),
        Ok(name) if name == "sheprd" => Ok("sheprd"),
        _ => Err(out::failure("Unknown provider profile")),
    }
}

const TOOLS: &[(ToolMode, &str, &str)] = &[
    (ToolMode::Auto, "auto", "Ask before use"),
    (ToolMode::Off, "off", "Off"),
    (ToolMode::Native, "native", "Native calls · ask before use"),
    (ToolMode::Text, "text", "Text calls · ask before use"),
];

fn choices(
    snapshot: &Snapshot,
    current: Option<&str>,
    effort: Option<ReasoningEffort>,
    mode: ToolMode,
) -> Vec<wire::SessionConfigOption> {
    let mut models: Vec<_> = snapshot
        .providers
        .iter()
        .filter(|p| p.enabled && p.ready)
        .flat_map(|p| {
            p.models
                .iter()
                .filter(|m| m.enabled && m.status != ModelStatus::Unsupported)
                .map(move |m| (p, m))
        })
        .collect();
    models.sort_by_key(|(_, m)| !m.favorite);
    if models.is_empty() {
        return Vec::new();
    }
    // Match routing even when removing a default leaves other models available.
    let selected = current
        .or(snapshot.default_choice.as_deref())
        .and_then(|choice| models.iter().position(|(_, m)| m.choice == choice));
    let current = selected.map_or("", |i| models[i].1.choice.as_str());
    let disabled = selected.is_some_and(|i| models[i].1.tuning.tool_mode == Some(ToolMode::Off));
    let mode = if disabled {
        ToolMode::Off
    } else {
        mode
    };
    let mut counts = std::collections::HashMap::new();
    for (provider, model) in &models {
        *counts.entry((&provider.alias, &model.id)).or_insert(0usize) += 1;
    }
    if let Some(index) = selected
        && index >= 256
    {
        models.swap(0, index);
    }
    let choices = models.into_iter().take(256).map(|(p, m)| {
        let mut name = format!("{} · {}", p.alias, m.id);
        if counts[&(&p.alias, &m.id)] > 1 {
            name.push_str(&format!(" · {}", p.endpoint));
        }
        (m.choice.clone(), name, Some(p.endpoint.clone()))
    });
    let efforts = std::iter::once(("default".into(), "Default".into(), None)).chain(
        ReasoningEffort::ALL
            .iter()
            .map(|e| (e.as_str().into(), e.label().into(), None)),
    );
    vec![
        out::select(
            "model",
            "Model",
            wire::SessionConfigOptionCategory::Model,
            current,
            choices,
        ),
        out::select(
            "reasoning",
            "Reasoning",
            wire::SessionConfigOptionCategory::ThoughtLevel,
            effort.map_or("default", |e| e.as_str()),
            efforts,
        ),
        out::select(
            "tools",
            "Tools",
            wire::SessionConfigOptionCategory::Other("_tools".into()),
            TOOLS
                .iter()
                .find(|(m, ..)| *m == mode)
                .map_or("off", |(_, key, _)| key),
            TOOLS
                .iter()
                .filter(|(mode, ..)| !disabled || *mode == ToolMode::Off)
                .map(|(_, key, name)| (key.to_string(), name.to_string(), None)),
        ),
    ]
}

/// Read the ACP configuration options for the current profile without starting a session.
pub fn inventory() -> Value {
    let snapshot = profile()
        .ok()
        .and_then(|name| providers::snapshot(name).ok())
        .unwrap_or_default();
    json!(choices(&snapshot, None, None, ToolMode::Auto))
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct State {
    version: u8,
    pub(super) cwd: PathBuf,
    pub(super) choice: Option<String>,
    // The ordered grant includes the primary. An old session has no grant.
    #[serde(default)]
    pub(super) route: Vec<super::routing::Destination>,
    // Only this choice may receive opaque continuation data from history.
    #[serde(default)]
    pub(super) history_choice: Option<String>,
    #[serde(default)]
    pub(super) history_origin: Option<super::routing::Destination>,
    #[serde(default)]
    pub(super) history_scope: Option<String>,
    #[serde(default)]
    pub(super) interrupted: bool,
    // A journal from before a completed step must never replay on top of it.
    #[serde(default)]
    pub(super) checkpoint: Option<String>,
    pub(super) effort: Option<ReasoningEffort>,
    #[serde(default)]
    pub(super) mode: ToolMode,
    #[serde(default)]
    pub(super) title: Option<String>,
    #[serde(skip)]
    encoded: checkpoint::Prefix,
    #[serde(skip)]
    cursor: log::Cursor,
    pub(super) history: Arc<Vec<ChatMessage>>,
}

impl State {
    pub(super) fn publish(
        &mut self,
        path: &Path,
        file: tempfile::NamedTempFile,
        candidate: Self,
    ) -> Result<(), wire::Error> {
        file.persist(path).map_err(storage_error)?;
        *self = candidate;
        Ok(())
    }

    // A legacy or compacted record can hold just one message. Only the
    // built-in startup instructions are safe to send without a grant.
    pub(super) fn has_history(&self) -> bool {
        !self.history.is_empty()
            && !matches!(self.history.as_slice(),[ChatMessage::System{content}] if content==instructions())
    }
}

pub(super) struct Session {
    pub(super) resumed: bool,
    pub(super) sync_after_reply: bool,
    pub(super) id: String,
    pub(super) profile: &'static str,
    pub(super) servers: Vec<wire::McpServer>,
    pub(super) builtins: Option<super::mcp::Tools>,
    pub(super) state: State,
    pub(super) jobs: Option<super::jobs::Jobs>,
    pub(super) circuits: moonkit_harness::CircuitBreakers,
    pub(super) circuit_revision: Option<providers::Policy>,
    pub(super) path: PathBuf,
    pub(super) effects: Arc<super::effects::Effects>,
}

fn storage_error<T>(_: T) -> wire::Error {
    out::failure("Could not open or save the private Lumen session")
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum OpenMode {
    New,
    Resume,
}

impl Session {
    pub(super) async fn open(
        params: Value,
        mode: OpenMode,
        output: &Outbox,
    ) -> Result<(Self, Value), wire::Error> {
        let outbox = output.clone();
        let (mut session, result, recovered) = tokio::task::spawn_blocking(move || {
            let (session, result) = Self::prepare(params, mode, &outbox)?;
            let recovered = match mode {
                OpenMode::Resume => Some(super::journal::load(&session)),
                OpenMode::New => None,
            };
            Ok::<_, wire::Error>((session, result, recovered))
        })
        .await
        .map_err(storage_error)??;
        match recovered {
            Some(journal) => session.replay(output, journal).await?,
            None => session.save(session.state.clone()).await?,
        }
        Ok((session, result))
    }

    fn prepare(
        params: Value,
        mode: OpenMode,
        output: &Outbox,
    ) -> Result<(Self, Value), wire::Error> {
        let load = mode == OpenMode::Resume;
        let profile = profile()?;
        let id = if load {
            let raw = params["sessionId"]
                .as_str()
                .ok_or_else(wire::Error::invalid_params)?;
            Uuid::parse_str(raw).map_err(|_| wire::Error::invalid_params())?
        } else {
            Uuid::new_v4()
        }
        .to_string();
        let request: wire::NewSessionRequest =
            serde_json::from_value(params).map_err(|_| wire::Error::invalid_params())?;
        if !request.cwd.is_absolute() {
            return Err(wire::Error::invalid_params());
        }
        let cwd = request.cwd.canonicalize().map_err(storage_error)?;
        let dir = local_path::state_dir()
            .ok_or_else(|| storage_error(()))?
            .join("moltis")
            .join(profile);
        let path = dir.join(format!("{id}.json"));
        let lock_path = dir.join(format!("{id}.lock"));
        private_file::prepare(&lock_path).map_err(storage_error)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .open(lock_path)
            .map_err(storage_error)?;
        lock.try_lock()
            .map_err(|_| out::failure("This Lumen session is already open"))?;
        let lock = Arc::new(lock);
        let effects = Arc::new(super::effects::Effects::open(&path, lock.clone(), mode)?);
        let state = if load {
            let saved_path = effects.current_path();
            if !private_file::check_existing(saved_path).map_err(storage_error)? {
                return Err(storage_error(()));
            }
            let file = File::open(saved_path).map_err(storage_error)?;
            let length = file.metadata().map_err(storage_error)?.len();
            if length > MAX_HISTORY {
                return Err(storage_error(()));
            }
            // Read exactly the advertised size with room to detect a change
            // without doubling a full history buffer at EOF.
            let mut bytes = Vec::with_capacity((length + 1) as usize);
            file.take(length + 1)
                .read_to_end(&mut bytes)
                .map_err(storage_error)?;
            if bytes.len() as u64 != length {
                return Err(storage_error(()));
            }
            let mut state = State::read_log(saved_path, &bytes, &cwd).map_err(storage_error)?;
            effects.remove_stale();
            super::routing::restore_origin(&mut state);
            state
        } else {
            let snapshot = providers::snapshot(profile).map_err(storage_error)?;
            State {
                version: 1,
                cwd,
                choice: snapshot.default_choice,
                route: Vec::new(),
                history_choice: None,
                history_origin: None,
                history_scope: None,
                interrupted: false,
                checkpoint: Some(Uuid::new_v4().to_string()),
                effort: None,
                mode: ToolMode::Auto,
                title: None,
                encoded: Default::default(),
                cursor: Default::default(),
                history: Arc::new(vec![ChatMessage::system(instructions())]),
            }
        };
        let jobs = match super::jobs::Jobs::open(
            dir.join(format!("{id}.jobs.json")),
            &id,
            output,
            lock.clone(),
        ) {
            Ok((jobs, interrupted)) => {
                if interrupted != 0 {
                    let message = format!(
                        "The previous worker exited with {interrupted} unfinished background task(s). No tasks were restarted."
                    );
                    Host::new(&id, &state.cwd, output).notice(message);
                }
                Some(jobs)
            },
            Err(_) => {
                Host::new(&id, &state.cwd, output)
                    .notice("Background tasks disabled. Could not verify private task state.");
                None
            },
        };
        let session = Self {
            resumed: load,
            sync_after_reply: false,
            jobs,
            id,
            state,
            servers: request.mcp_servers,
            builtins: None,
            circuits: Default::default(),
            circuit_revision: None,
            profile,
            path,
            effects,
        };
        let snapshot = providers::snapshot(session.profile).map_err(storage_error)?;
        let result = out::opened(&session.id, None, &session.options(&snapshot))?;
        Ok((session, result))
    }

    pub(super) async fn save(&mut self, mut candidate: State) -> Result<(), wire::Error> {
        let path = self.effects.current_path().to_owned();
        let (file, candidate, path) = tokio::task::spawn_blocking(move || {
            (Self::stage(&path, &mut candidate), candidate, path)
        })
        .await
        .map_err(storage_error)?;
        // Cancellation can only abandon a staging file. After rename the
        // session owns the new state even if syncing the directory fails.
        self.state.publish(&path, file?, candidate)?;
        self.effects.durability.sync(&path).map_err(storage_error)
    }

    pub(super) fn stage(
        path: &Path,
        state: &mut State,
    ) -> Result<tempfile::NamedTempFile, wire::Error> {
        let dir = path.parent().ok_or_else(|| storage_error(()))?;
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(storage_error)?;
        state
            .write_checkpoint(file.as_file_mut())
            .map_err(storage_error)?;
        let size = file.as_file().metadata().map_err(storage_error)?.len();
        if size > MAX_HISTORY {
            return Err(out::failure(
                "Lumen session exceeds its private history limit",
            ));
        }
        file.as_file().sync_all().map_err(storage_error)?;
        state.cursor = log::Cursor::snapshot(size);
        Ok(file)
    }

    pub(super) fn options(&self, snapshot: &Snapshot) -> Vec<wire::SessionConfigOption> {
        let mut options = choices(
            snapshot,
            self.state.choice.as_deref(),
            self.state.effort,
            self.state.mode,
        );
        // An action, never a saved preference. Also present before setup.
        options.push(wire::SessionConfigOption::boolean(
            REFRESH,
            "Refresh models",
            false,
        ));
        options
    }

    pub(super) async fn choose(&mut self, params: Value, legacy: bool) -> Response {
        let profile = self.profile;
        let snapshot = tokio::task::spawn_blocking(move || providers::snapshot(profile))
            .await
            .map_err(storage_error)?
            .map_err(storage_error)?;
        if !legacy && params["configId"] == REFRESH {
            let request: wire::SetSessionConfigOptionRequest =
                serde_json::from_value(params).map_err(|_| wire::Error::invalid_params())?;
            if !matches!(
                request.value,
                wire::SessionConfigOptionValue::Boolean { .. }
            ) {
                return Err(wire::Error::invalid_params());
            }
            return Ok(json!({"configOptions":self.options(&snapshot)}));
        }
        let (key, value) = if legacy {
            (
                "model".to_owned(),
                params["modelId"]
                    .as_str()
                    .ok_or_else(wire::Error::invalid_params)?
                    .to_owned(),
            )
        } else {
            out::chosen(params).ok_or_else(wire::Error::invalid_params)?
        };
        let mut candidate = self.state.clone();
        match key.as_str() {
            "model" => {
                if !snapshot
                    .providers
                    .iter()
                    .filter(|p| p.ready && p.enabled)
                    .any(|p| {
                        p.models.iter().any(|m| {
                            m.enabled && m.status != ModelStatus::Unsupported && m.choice == value
                        })
                    })
                {
                    return Err(out::failure("The selected model is unavailable"));
                }
                if candidate.choice.as_ref() != Some(&value) {
                    candidate.route.clear();
                    candidate.choice = Some(value);
                    candidate.effort = None;
                }
            },
            "tools" => {
                candidate.mode = TOOLS
                    .iter()
                    .find(|(_, key, _)| *key == value)
                    .map(|(mode, ..)| *mode)
                    .ok_or_else(wire::Error::invalid_params)?
            },
            "reasoning" if value == "default" => candidate.effort = None,
            "reasoning" => {
                candidate.effort = Some(
                    ReasoningEffort::try_from(value.as_str())
                        .map_err(|_| wire::Error::invalid_params())?,
                )
            },
            _ => return Err(wire::Error::invalid_params()),
        }
        self.save(candidate).await?;
        Ok(json!({"configOptions":self.options(&snapshot)}))
    }

    async fn replay(
        &self,
        output: &Outbox,
        recovered: std::io::Result<Option<super::journal::Recovered>>,
    ) -> Result<(), wire::Error> {
        let host = Host::new(&self.id, &self.state.cwd, output);
        let suffix = recovered.as_ref().ok().and_then(Option::as_ref);
        let prompt = suffix.and_then(|r| r.prompt.as_ref());
        for message in self.state.history.iter().chain(prompt) {
            output.replay_room().await?;
            match message {
                ChatMessage::System { .. } => {},
                ChatMessage::User { content, .. } => {
                    let send = |block| {
                        host.emit(out::update(
                            &self.id,
                            wire::SessionUpdate::UserMessageChunk(wire::ContentChunk::new(block)),
                        ))
                    };
                    match content {
                        UserContent::Text(text) => {
                            send(wire::ContentBlock::Text(wire::TextContent::new(text)))
                        },
                        UserContent::Multimodal(parts) => {
                            for part in parts {
                                output.replay_room().await?;
                                send(match part {
                                    ContentPart::Text(text) => {
                                        wire::ContentBlock::Text(wire::TextContent::new(text))
                                    },
                                    ContentPart::Image { media_type, data } => {
                                        wire::ContentBlock::Image(wire::ImageContent::new(
                                            data, media_type,
                                        ))
                                    },
                                });
                            }
                        },
                    }
                },
                ChatMessage::Assistant {
                    content,
                    tool_calls,
                    ..
                } => {
                    if let Some(text) = content {
                        host.emit(out::chunk(&self.id, false, text, None));
                    }
                    for call in tool_calls {
                        output.replay_room().await?;
                        host.start(&call.id, &call.name, &call.arguments);
                    }
                },
                ChatMessage::Tool {
                    tool_call_id,
                    content,
                } => {
                    let result = serde_json::from_str::<Value>(content).ok();
                    let error = result.as_ref().and_then(|value| value["error"].as_str());
                    host.end(tool_call_id, error.is_none(), error.unwrap_or(content));
                },
            }
        }
        if let Some(suffix) = suffix {
            // Bound replay frames too, including heavily escaped text.
            let mut text = suffix.text.as_str();
            while !text.is_empty() {
                let n = text.floor_char_boundary(16 * 1024);
                let (chunk, tail) = text.split_at(n);
                output.replay_room().await?;
                host.emit(out::chunk(&self.id, false, chunk, None));
                text = tail;
            }
            host.warning(super::journal::INTERRUPTED);
        } else if recovered.is_err() {
            host.warning(super::journal::UNREADABLE);
        }
        if self.state.interrupted && !self.effects.pending() {
            host.notice(super::continuity::INTERRUPTED);
        }
        Ok(())
    }
}

#[allow(
    clippy::wildcard_enum_match_arm,
    reason = "Reject all unsupported and future ACP media types"
)]
pub(super) fn message(blocks: Vec<wire::ContentBlock>) -> Result<ChatMessage, wire::Error> {
    let mut parts = Vec::new();
    let mut images = false;
    for block in blocks {
        parts.push(match block {
            wire::ContentBlock::Text(text) => ContentPart::Text(text.text),
            wire::ContentBlock::ResourceLink(link) => {
                ContentPart::Text(format!("@{}", out::file_path(&link.uri)))
            },
            wire::ContentBlock::Resource(resource) => {
                let wire::EmbeddedResourceResource::TextResourceContents(file) = resource.resource
                else {
                    return Err(out::failure("Unsupported embedded file type"));
                };
                ContentPart::Text(out::embedded_file(&file.uri, &file.text))
            },
            wire::ContentBlock::Image(image) => {
                images = true;
                ContentPart::Image {
                    media_type: image.mime_type,
                    data: image.data,
                }
            },
            _ => return Err(out::failure("Unsupported attachment type")),
        });
    }
    if images {
        return Ok(ChatMessage::user_multimodal(parts));
    }
    let text = parts
        .into_iter()
        .filter_map(|part| match part {
            ContentPart::Text(text) => Some(text),
            ContentPart::Image { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    if text.trim().is_empty() {
        return Err(wire::Error::invalid_params());
    }
    Ok(ChatMessage::user(text))
}

#[cfg(test)]
mod tests;
