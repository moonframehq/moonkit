//! Image generation through an authenticated Codex Responses endpoint.
use {
    super::{Endpoint, Protocol, backend::Backend, sse::Records, transport},
    moonkit_llm::{Error, Result},
    reqwest::Method,
    serde_json::Value,
};

const CODEX_IMAGE_RESPONSES_MODEL: &str = "gpt-5.4";
const DEFAULT_IMAGE_MODEL: &str = "gpt-image-2";
const DEFAULT_SIZE: &str = "1024x1024";
const DEFAULT_QUALITY: &str = "medium";
const DEFAULT_OUTPUT_FORMAT: &str = "png";
const DEFAULT_BACKGROUND: &str = "opaque";
const MAX_IMAGE_SSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_IMAGE_SSE_EVENTS: usize = 512;
const MAX_IMAGE_BASE64_CHARS: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ImageGenerationRequest {
    pub prompt: String,
    pub model: String,
    pub size: String,
    pub quality: String,
    pub output_format: String,
    pub background: String,
}

impl ImageGenerationRequest {
    #[must_use]
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            model: DEFAULT_IMAGE_MODEL.to_string(),
            size: DEFAULT_SIZE.to_string(),
            quality: DEFAULT_QUALITY.to_string(),
            output_format: DEFAULT_OUTPUT_FORMAT.to_string(),
            background: DEFAULT_BACKGROUND.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedImage {
    pub media_type: String,
    pub data: String,
}

impl GeneratedImage {
    #[must_use]
    pub fn data_uri(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.data)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageGenerationResult {
    pub model: String,
    pub images: Vec<GeneratedImage>,
}

fn build_codex_image_request_body(request: &ImageGenerationRequest) -> Value {
    serde_json::json!({
        "model": CODEX_IMAGE_RESPONSES_MODEL,
        "store": false,
        "stream": true,
        "instructions": "You are an image generation assistant.",
        "input": [{
            "role": "user",
            "content": [{"type": "input_text", "text": request.prompt.trim()}],
        }],
        "tools": [{
            "type": "image_generation",
            "model": request.model,
            "size": request.size,
            "quality": request.quality,
            "output_format": request.output_format,
            "background": request.background,
        }],
        "tool_choice": {"type": "image_generation"},
    })
}

fn media_type_for_output_format(output_format: &str) -> &'static str {
    match output_format.trim().to_ascii_lowercase().as_str() {
        "jpeg" | "jpg" => "image/jpeg",
        "webp" => "image/webp",
        _ => "image/png",
    }
}

// Keep the wire representation. Validate the alphabet, padding, and unused
// low bits without allocating a second decoded copy of a large image.
fn valid_base64(data: &str) -> bool {
    if data.is_empty() || data.len() > MAX_IMAGE_BASE64_CHARS || !data.len().is_multiple_of(4) {
        return false;
    }
    let payload = data.trim_end_matches('=');
    let Some(last) = payload.as_bytes().last() else {
        return false;
    };
    if !payload
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
    {
        return false;
    }
    match data.len() - payload.len() {
        0 => true,
        1 => b"AEIMQUYcgkosw048".contains(last),
        2 => b"AQgw".contains(last),
        _ => false,
    }
}

fn append_image(item: &mut Value, format: &str, images: &mut Vec<GeneratedImage>) -> Result<()> {
    if item["type"] != "image_generation_call" {
        return Ok(());
    }
    if (!item["status"].is_null() && item["status"] != "completed")
        || !item["error"].is_null()
        || !item["incomplete_details"].is_null()
    {
        return Err(Error::Protocol("unfinished image generation".into()));
    }
    let Some(Value::String(data)) = item.get_mut("result") else {
        return Err(Error::Protocol("missing image data".into()));
    };
    if !valid_base64(data) {
        return Err(Error::Protocol("invalid image data".into()));
    }
    images.push(GeneratedImage {
        media_type: media_type_for_output_format(format).into(),
        data: std::mem::take(data),
    });
    Ok(())
}

impl Endpoint {
    /// Run the image_generation tool with the supplied Codex token and
    /// account. Publish images only after a terminal success event.
    pub async fn generate_image(
        &self,
        request: ImageGenerationRequest,
    ) -> Result<ImageGenerationResult> {
        if !matches!(self.backend, Backend::Codex(Some(_)))
            || self.key.is_none()
            || self.protocol != Protocol::Responses
        {
            return Err(Error::Authentication);
        }
        if request.prompt.trim().is_empty() {
            return Err(Error::InvalidRequest("image prompt is required".into()));
        }
        let req = self
            .request(Method::POST, "responses")?
            .header("accept", "text/event-stream")
            .json(&build_codex_image_request_body(&request));
        let response = transport::inference(req).await?;
        Self::read_images(response, request)
            .await
            .map_err(transport::after_acceptance)
    }

    async fn read_images(
        mut response: reqwest::Response,
        request: ImageGenerationRequest,
    ) -> Result<ImageGenerationResult> {
        let mut remaining = MAX_IMAGE_SSE_BYTES;
        let mut events = 0;
        let mut records = Records::<MAX_IMAGE_SSE_BYTES>::default();
        let mut images = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport::network)? {
            remaining = remaining
                .checked_sub(chunk.len())
                .ok_or_else(|| Error::Protocol("image response too large".into()))?;
            for &byte in &chunk {
                let Some(data) = records.push(byte)? else {
                    continue;
                };
                if data.trim().is_empty() {
                    continue;
                }
                if data.trim() == "[DONE]" {
                    return Err(Error::UnexpectedEof);
                }
                events += 1;
                if events > MAX_IMAGE_SSE_EVENTS {
                    return Err(Error::Protocol("too many image events".into()));
                }
                let mut event: Value = serde_json::from_str(&data)
                    .map_err(|_| Error::Protocol("invalid image event".into()))?;
                if !event["error"].is_null() || !event["incomplete_details"].is_null() {
                    return Err(transport::remote_error(&event)
                        .unwrap_or_else(|| Error::Protocol("image request failed".into())));
                }
                match event["type"].as_str() {
                    Some("response.output_item.done") => {
                        append_image(&mut event["item"], &request.output_format, &mut images)?;
                    },
                    Some("response.completed") => {
                        let snapshot = if event.get("response").is_some() {
                            &mut event["response"]
                        } else {
                            &mut event
                        };
                        super::sse::validate_completed(snapshot)?;
                        if let Some(output) =
                            snapshot.get_mut("output").and_then(Value::as_array_mut)
                        {
                            images.clear();
                            for item in output {
                                append_image(item, &request.output_format, &mut images)?;
                            }
                        }
                        if images.is_empty() {
                            return Err(Error::EmptyStream);
                        }
                        return Ok(ImageGenerationResult {
                            model: request.model,
                            images,
                        });
                    },
                    Some(
                        "error" | "response.failed" | "response.incomplete" | "response.cancelled",
                    ) => {
                        return Err(transport::remote_error(&event)
                            .unwrap_or_else(|| Error::Protocol("image request failed".into())));
                    },
                    _ => {},
                }
            }
        }
        Err(Error::UnexpectedEof)
    }
}
