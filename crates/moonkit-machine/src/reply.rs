use {
    crate::{Error, Refusal, Result},
    serde::{Deserialize, Serialize, de::DeserializeOwned},
    serde_json::Value,
};

/// Read a JSON body, checking the envelope before requiring any payload fields.
/// Duplicate envelope or payload fields remain detectable on this path.
pub fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    // Serde can also deserialize a struct from a positional array.
    if body.trim_ascii_start().first() != Some(&b'{') {
        return Err(Error::InvalidEnvelope);
    }
    serde_json::from_slice::<Outcome>(body)?.require_success()?;
    Ok(serde_json::from_slice(body)?)
}

/// Check the gateway's object by reference, then transfer its strings into T.
pub fn parse_value<T: DeserializeOwned>(body: Value) -> Result<T> {
    let Value::Object(_) = &body else {
        return Err(Error::InvalidEnvelope);
    };
    Outcome::deserialize(&body)?.require_success()?;
    Ok(serde_json::from_value(body)?)
}

#[derive(Deserialize)]
struct Outcome {
    ok: bool,
    error: Option<Refusal>,
    message: Option<String>,
}

impl Outcome {
    fn require_success(self) -> Result<()> {
        match self.ok {
            true => Ok(()),
            false => Err(Error::Refused {
                refusal: self.error.unwrap_or(Refusal::Failed),
                message: self.message.unwrap_or_default(),
            }),
        }
    }
}

/// Acknowledgment for input operations. Use [parse] or [parse_value] to check success.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Done {}

/// Display geometry and the original permission signals from the guest.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Hello {
    pub version: u32,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    #[serde(default)]
    pub accessibility: bool,
    #[serde(default)]
    pub screen_recording: bool,
    pub capabilities: Option<AgentCapabilities>,
}

/// Explicit support and desktop availability. All six fields are required together.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct AgentCapabilities {
    pub exec: bool,
    pub screenshot: bool,
    pub pointer: bool,
    pub keyboard: bool,
    pub text: bool,
    pub desktop_ready: bool,
}

impl AgentCapabilities {
    /// Legacy Macs always support execution and report input as one grant.
    #[must_use]
    pub const fn from_macos_permissions(accessibility: bool, screen_recording: bool) -> Self {
        Self {
            desktop_ready: true,
            exec: true,
            keyboard: accessibility,
            pointer: accessibility,
            text: accessibility,
            screenshot: screen_recording,
        }
    }
}

impl Hello {
    /// Use the entire advertised set if present, even if it disagrees with macOS flags.
    #[must_use]
    pub fn effective_capabilities(&self) -> AgentCapabilities {
        match self.capabilities {
            Some(advertised) => advertised,
            None => {
                AgentCapabilities::from_macos_permissions(self.accessibility, self.screen_recording)
            },
        }
    }

    /// General input and capture readiness, in that order. Native grants still
    /// count on mixed replies. Use the original fields for Mac-only policy.
    #[must_use]
    pub fn permissions(&self) -> (bool, bool) {
        let native = (self.accessibility, self.screen_recording);
        let Some(caps) = self.capabilities.filter(|c| c.desktop_ready) else {
            return native;
        };
        (
            native.0 || (caps.pointer && caps.keyboard && caps.text),
            native.1 || caps.screenshot,
        )
    }
}

/// A completed execution, including nonzero exits and timeouts.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct Exec {
    /// Signalled processes can omit the exit status.
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
}

impl Exec {
    /// Keep each stream's longest UTF-8 suffix within its own byte budget.
    /// Truncation by the guest or a previous limit is permanent.
    pub fn limit_output(&mut self, stdout_bytes: usize, stderr_bytes: usize) {
        for (output, budget) in [
            (&mut self.stdout, stdout_bytes),
            (&mut self.stderr, stderr_bytes),
        ] {
            if output.len() > budget {
                let start = output.ceil_char_boundary(output.len() - budget);
                output.drain(..start);
                self.truncated = true;
            }
        }
    }
}

/// Full display size and a scaled preview. An unchanged hash can omit the JPEG.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct FrameReply {
    pub hash: String,
    pub width: u32,
    pub height: u32,
    pub jpeg: Option<String>,
}

/// The last JSON message before binary frames. Older replies omit the flag.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize)]
pub struct StreamReply {
    #[serde(default)]
    pub stream: bool,
    pub width: u32,
    pub height: u32,
}
