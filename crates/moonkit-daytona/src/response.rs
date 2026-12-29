use {
    crate::{Error, Result},
    serde::Deserialize,
    serde_json::Value,
};

/// A named sandbox as returned by list, read or named creation.
/// IDs are provider data. Validate with [`crate::SandboxId::new`] before reuse.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Sandbox {
    /// Provider identifier, distinct from the display name.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Original provider state, empty if omitted.
    #[serde(default)]
    pub state: String,
    /// Provider explanation for a failed sandbox, if supplied.
    #[serde(default)]
    pub error_reason: Option<String>,
}

/// Meaning of a sandbox state for a caller waiting to connect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readiness {
    /// The sandbox is started.
    Ready,
    /// The sandbox can be started again.
    Stopped,
    /// Unknown or transitional state, with underscores replaced by spaces.
    Pending(String),
    /// Nonempty provider explanation or the original failure state.
    Failed(String),
    /// Destruction has begun or completed.
    Deleted,
}

impl Sandbox {
    /// Classify the current state without starting or polling the sandbox.
    #[must_use]
    pub fn readiness(&self) -> Readiness {
        use Readiness::{Deleted, Failed, Pending, Ready, Stopped};
        match self.state.as_str() {
            "started" => Ready,
            "archived" | "paused" | "stopped" => Stopped,
            "destroying" | "destroyed" => Deleted,
            "build_failed" | "error" => Failed(
                self.error_reason
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.state)
                    .to_owned(),
            ),
            state => Pending(state.replace('_', " ")),
        }
    }
}

pub(crate) fn sandboxes(body: &[u8]) -> Result<Vec<Sandbox>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Listing {
        Page { items: Vec<Sandbox> },
        Array(Vec<Sandbox>),
    }
    match serde_json::from_slice(body)? {
        Listing::Array(items) | Listing::Page { items } => Ok(items),
    }
}

/// An image creation receipt. Only a string ID is required.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Created {
    /// Provider identifier. Validate before interpolating into any path.
    pub id: String,
    /// Untrusted proxy hint. The app must check scheme and host before use.
    pub toolbox_proxy_url: Option<String>,
    /// Project directory, then home directory, then `/home/daytona`.
    pub workspace_dir: String,
}

impl Created {
    pub(crate) fn decode(body: &[u8]) -> Result<Self> {
        // Moltis treats *every* non-string hint as missing, even when
        // the entire info object has a different shape.
        let reply: Value = serde_json::from_slice(body)?;
        let id = reply["id"].as_str().ok_or(Error::MissingId)?;
        let info = &reply["info"];
        let workspace = info["projectDir"]
            .as_str()
            .or_else(|| info["homeDir"].as_str())
            .unwrap_or("/home/daytona");
        Ok(Self {
            id: id.to_owned(),
            toolbox_proxy_url: reply["toolboxProxyUrl"].as_str().map(str::to_owned),
            workspace_dir: workspace.to_owned(),
        })
    }
}
