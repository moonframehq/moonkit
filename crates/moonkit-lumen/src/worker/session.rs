//! Provider choices and private continuation state. The chat transcript
//! cannot reconstruct opaque tool metadata or original multimodal blocks.

mod checkpoint;

use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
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
                .filter(|m| m.enabled && m.status != "unsupported")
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
    let disabled = selected.is_some_and(|i| models[i].1.tuning.tool_mode.as_deref() == Some("off"));
    let mode = if disabled {
        ToolMode::Off
    } else {
        mode
    };
    let mut counts = std::collections::HashMap::new();
    for (provider, model) in &models {
        *counts.entry((&provider.alias, &model.id)).or_insert(0usize) += 1;
    }
    let mut choices: Vec<_> = models
        .into_iter()
        .map(|(p, m)| {
            let mut name = format!("{} · {}", p.alias, m.id);
            if counts[&(&p.alias, &m.id)] > 1 {
                name.push_str(&format!(" · {}", p.endpoint));
            }
            (m.choice.clone(), name, Some(p.endpoint.clone()))
        })
        .collect();
    if let Some(index) = selected
        && index >= 256
    {
        choices.swap(0, index);
    }
    choices.truncate(256);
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
    pub(super) history: Vec<ChatMessage>,
}

impl State {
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
    pub(super) circuit_revision: Option<u64>,
    pub(super) path: PathBuf,
    pub(super) effects: Arc<super::effects::Effects>,
}

fn storage_error<T>(_: T) -> wire::Error {
    out::failure("Could not open or save the private Lumen session")
}

impl Session {
    pub(super) async fn open(
        params: Value,
        load: bool,
        output: &Outbox,
    ) -> Result<(Self, Value), wire::Error> {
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
        let effects = Arc::new(super::effects::Effects::open(&path, lock.clone(), load)?);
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
            let mut state: State = serde_json::from_slice(&bytes).map_err(storage_error)?;
            if state.cwd != cwd || state.version != 1 {
                return Err(storage_error(()));
            }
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
                history: vec![ChatMessage::system(instructions())],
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
        let mut session = Self {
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
        let result = out::opened(&session.id, None, &session.options()?)?;
        if load {
            session.replay(output).await?;
        } else {
            session.save()?;
        }
        Ok((session, result))
    }

    pub(super) fn save(&mut self) -> Result<(), wire::Error> {
        let path = self.effects.current_path();
        let staged = Self::stage(path, &mut self.state)?;
        Self::publish(path, staged, false)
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
        if file.as_file().metadata().map_err(storage_error)?.len() > MAX_HISTORY {
            return Err(out::failure(
                "Lumen session exceeds its private history limit",
            ));
        }
        file.as_file().sync_all().map_err(storage_error)?;
        Ok(file)
    }

    pub(super) fn publish(
        path: &Path,
        file: tempfile::NamedTempFile,
        sync_after_reply: bool,
    ) -> Result<(), wire::Error> {
        file.persist(path).map_err(storage_error)?;
        if !sync_after_reply {
            super::journal::sync_parent(path).map_err(storage_error)?;
        }
        Ok(())
    }

    pub(super) fn options(&self) -> Result<Vec<wire::SessionConfigOption>, wire::Error> {
        let mut options = choices(
            &providers::snapshot(self.profile).map_err(storage_error)?,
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
        Ok(options)
    }

    pub(super) fn choose(&mut self, params: Value, legacy: bool) -> Response {
        if !legacy && params["configId"] == REFRESH {
            let request: wire::SetSessionConfigOptionRequest =
                serde_json::from_value(params).map_err(|_| wire::Error::invalid_params())?;
            if !matches!(
                request.value,
                wire::SessionConfigOptionValue::Boolean { .. }
            ) {
                return Err(wire::Error::invalid_params());
            }
            return Ok(json!({"configOptions":self.options()?}));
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
        let old = (
            self.state.choice.clone(),
            self.state.route.clone(),
            self.state.effort,
            self.state.mode,
        );
        match key.as_str() {
            "model" => {
                let snapshot = providers::snapshot(self.profile).map_err(storage_error)?;
                if !snapshot
                    .providers
                    .iter()
                    .filter(|p| p.ready && p.enabled)
                    .any(|p| {
                        p.models
                            .iter()
                            .any(|m| m.enabled && m.status != "unsupported" && m.choice == value)
                    })
                {
                    return Err(out::failure("The selected model is unavailable"));
                }
                if self.state.choice.as_ref() != Some(&value) {
                    self.state.route.clear();
                    self.state.choice = Some(value);
                    self.state.effort = None;
                }
            },
            "tools" => {
                self.state.mode = TOOLS
                    .iter()
                    .find(|(_, key, _)| *key == value)
                    .map(|(mode, ..)| *mode)
                    .ok_or_else(wire::Error::invalid_params)?
            },
            "reasoning" if value == "default" => self.state.effort = None,
            "reasoning" => {
                self.state.effort = Some(
                    ReasoningEffort::try_from(value.as_str())
                        .map_err(|_| wire::Error::invalid_params())?,
                )
            },
            _ => return Err(wire::Error::invalid_params()),
        }
        if let Err(error) = self.save() {
            (
                self.state.choice,
                self.state.route,
                self.state.effort,
                self.state.mode,
            ) = old;
            return Err(error);
        }
        Ok(json!({"configOptions":self.options()?}))
    }

    async fn replay(&self, output: &Outbox) -> Result<(), wire::Error> {
        let host = Host::new(&self.id, &self.state.cwd, output);
        let recovered = super::journal::load(self);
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
mod tests {
    use {
        super::*,
        crate::protocol::{Model, Provider},
    };

    #[test]
    fn mixed_prompt_preserves_block_order_and_rejects_unknown_media() -> anyhow::Result<()> {
        let input = serde_json::from_value(json!([
            {"type":"text","text":"Before"},
            {"type":"image","mimeType":"image/png","data":"eA=="},
            {"type":"resource","resource":{"text":"After","uri":"file:///example.txt"}}
        ]))?;
        let actual = message(input).map_err(|_| anyhow::anyhow!("invalid prompt"))?;
        assert_eq!(
            actual,
            ChatMessage::user_multimodal(vec![
                ContentPart::Text("Before".into()),
                ContentPart::Image {
                    media_type: "image/png".into(),
                    data: "eA==".into()
                },
                ContentPart::Text(out::embedded_file("file:///example.txt", "After")),
            ])
        );
        let audio =
            serde_json::from_value(json!([{"type":"audio","mimeType":"audio/wav","data":"eA=="}]))?;
        assert!(message(audio).is_err());
        Ok(())
    }

    #[test]
    fn choices_distinguish_provider_instances_and_exclude_disabled_models() {
        let provider = |alias: &str, enabled: bool| Provider {
            alias: alias.into(),
            ready: true,
            enabled,
            models: vec![
                Model {
                    id: "same".into(),
                    choice: alias.into(),
                    enabled: true,
                    ..Model::default()
                },
                Model {
                    id: "disabled".into(),
                    enabled: false,
                    ..Model::default()
                },
                Model {
                    id: "unsupported".into(),
                    status: "unsupported".into(),
                    enabled: true,
                    ..Model::default()
                },
            ],
            ..Provider::default()
        };
        let mut snapshot = Snapshot {
            default_choice: Some("b".into()),
            providers: vec![
                provider("a", true),
                provider("b", true),
                provider("c", false),
            ],
            ..Snapshot::default()
        };
        let value = json!(choices(&snapshot, None, None, ToolMode::Auto));
        assert_eq!(value[0]["currentValue"], "b");
        let find = |value: &Value, id: &str| {
            value[0]["options"]
                .as_array()
                .and_then(|options| options.iter().find(|o| o["value"] == id))
                .cloned()
        };
        for id in ["a", "b"] {
            assert!(find(&value, id).is_some());
        }
        for omitted in ["c", "disabled", "unsupported"] {
            assert!(find(&value, omitted).is_none());
        }

        snapshot.default_choice = None;
        let unselected = json!(choices(&snapshot, None, None, ToolMode::Auto));
        assert_eq!(unselected[0]["currentValue"], "");
        assert!(find(&unselected, "a").is_some());
        let explicit = json!(choices(&snapshot, Some("a"), None, ToolMode::Auto));
        assert_eq!(explicit[0]["currentValue"], "a");
        snapshot.default_choice = Some("b".into());

        for provider in &mut snapshot.providers {
            provider.endpoint = format!("https://{}.invalid", provider.alias);
            provider.alias = "Identical".to_owned();
        }
        let value = json!(choices(&snapshot, Some("gone"), None, ToolMode::Auto));
        assert_eq!(value[0]["currentValue"], "");

        for id in ["a", "b"] {
            let endpoint = format!("https://{id}.invalid");
            assert!(find(&value, id).is_some_and(|choice| {
                choice["name"]
                    .as_str()
                    .is_some_and(|name| name.contains(&endpoint))
                    && choice["description"] == endpoint
            }));
        }
    }
}
