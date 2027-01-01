use {
    crate::{Backend, ChatTemplateHint, Error, Result},
    moonkit_llm::{ChatMessage, ContentPart, UserContent},
    moonkit_providers::local::{MLX_MODELS, find_model, format_messages},
    serde_json::json,
    std::path::PathBuf,
};

/// Configuration for a local file (GGUF) or model directory (MLX).
/// Only pass host-approved paths. No executable templates are loaded.
#[derive(Debug, Clone)]
pub struct LocalLlmConfig {
    pub model_id: String,
    pub model_path: PathBuf,
    pub backend: Backend,
    pub context_size: Option<u32>,
    pub gpu_layers: u32,
    pub temperature: f32,
    pub max_tokens: u32,
    pub chat_template: Option<ChatTemplateHint>,
    /// An absolute, trusted Python executable with mlx_lm installed.
    pub mlx_python: Option<PathBuf>,
}

impl LocalLlmConfig {
    #[must_use]
    pub fn new(id: impl Into<String>, path: impl Into<PathBuf>, backend: Backend) -> Self {
        Self {
            model_id: id.into(),
            model_path: path.into(),
            backend,
            context_size: None,
            gpu_layers: 0,
            temperature: 0.7,
            max_tokens: 4096,
            chat_template: None,
            mlx_python: None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.model_id.trim().is_empty()
            || self.model_path.as_os_str().is_empty()
            || self
                .context_size
                .is_some_and(|n| n == 0 || n > i32::MAX as u32)
            || self.max_tokens == 0
            || !self.temperature.is_finite()
            || self.temperature < 0.
            || self.mlx_python.as_ref().is_some_and(|p| !p.is_absolute())
        {
            return Err(Error::InvalidConfig);
        }
        Ok(())
    }

    /// Requested context before enforcing a loaded model's own limit.
    #[must_use]
    pub fn context_window(&self) -> u32 {
        self.context_size
            .or_else(|| find_model(&self.model_id).map(|m| m.context_window))
            .or_else(|| {
                MLX_MODELS
                    .iter()
                    .find(|m| m.id == self.model_id)
                    .map(|m| m.context_window)
            })
            .unwrap_or(8192)
    }

    #[must_use]
    pub fn template(&self) -> ChatTemplateHint {
        self.chat_template
            .or_else(|| find_model(&self.model_id).and_then(|m| m.chat_template))
            .or_else(|| {
                MLX_MODELS
                    .iter()
                    .find(|m| m.id == self.model_id)
                    .map(|m| m.chat_template)
            })
            .unwrap_or_default()
    }

    /// Serialize text for this model, retaining earlier calls in the same
    /// fenced syntax used by the GGUF grammar.
    pub fn prompt(&self, messages: &[ChatMessage]) -> Result<String> {
        self.render(messages, None)
    }

    pub(super) fn render(
        &self,
        messages: &[ChatMessage],
        instruction: Option<String>,
    ) -> Result<String> {
        self.validate()?;
        let template = self.template();
        let mut history = Vec::with_capacity(messages.len() + usize::from(instruction.is_some()));
        for message in messages {
            match message {
                ChatMessage::User {
                    content: UserContent::Multimodal(parts),
                    ..
                } if parts
                    .iter()
                    .any(|part| matches!(part, ContentPart::Image { .. })) =>
                {
                    return Err(Error::ImageUnsupported);
                },
                ChatMessage::System { content } if template == ChatTemplateHint::Mistral => {
                    // Mistral prepends a single system string to the next
                    // instruction. Keep earlier instructions and tool schemas.
                    if let Some(ChatMessage::System { content: previous }) = history.last_mut() {
                        previous.push('\n');
                        previous.push_str(content);
                        continue;
                    }
                    history.push(message.clone());
                },
                ChatMessage::Assistant {
                    content,
                    tool_calls,
                    ..
                } => {
                    let mut text = content.clone().unwrap_or_default();
                    for call in tool_calls {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        // Keep the ID outside the fence. The grammar expects
                        // exactly two fields in this order, regardless of map order.
                        let id = prompt_json(json!(call.id).to_string());
                        let body = prompt_json(format!(
                            r#"{{"tool":{},"arguments":{}}}"#,
                            json!(call.name),
                            call.arguments
                        ));
                        text.push_str(&format!("Tool call {id}\n```tool_call\n{body}\n```"));
                    }
                    history.push(ChatMessage::assistant(text));
                },
                ChatMessage::Tool {
                    tool_call_id,
                    content,
                } => {
                    let result =
                        prompt_json(json!({"call_id":tool_call_id,"output":content}).to_string());
                    let text = format!("Tool result {result}");
                    // Neither of these templates has a tool role. Keep the
                    // labelled result in an instruction, never a system message.
                    history.push(match template {
                        ChatTemplateHint::Mistral | ChatTemplateHint::DeepSeek => {
                            ChatMessage::user(text)
                        },
                        ChatTemplateHint::Auto
                        | ChatTemplateHint::ChatML
                        | ChatTemplateHint::Llama3 => ChatMessage::tool(tool_call_id, text),
                    });
                },
                ChatMessage::User { .. } | ChatMessage::System { .. } => {
                    history.push(message.clone())
                },
            }
        }
        if let Some(instruction) = instruction {
            if let Some(ChatMessage::System { content }) = history.first_mut() {
                content.push('\n');
                content.push_str(&instruction);
            } else {
                history.insert(0, ChatMessage::system(instruction));
            }
        }
        Ok(format_messages(&history, template))
    }
}

// Preserve literal role delimiters and fences in structured data. All of
// these sequences can only occur inside strings in a valid JSON document.
pub(super) fn prompt_json(json: String) -> String {
    if !json.contains(['<', '[', '`']) {
        return json;
    }
    json.replace('<', r"\u003c")
        .replace("[INST]", r"\u005bINST]")
        .replace("[/INST]", r"\u005b/INST]")
        .replace("```", r"\u0060\u0060\u0060")
}
