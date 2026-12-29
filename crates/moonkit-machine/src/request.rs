use {
    serde::{Deserialize, Serialize},
    std::time::Duration,
};

/// The guest accepts this many characters per typing request.
pub const MAX_MACHINE_TYPE_CHARS: usize = 4096;
/// Maximum magnitude in notches on each scroll axis.
pub const MAX_MACHINE_SCROLL_DELTA: i32 = 100;
/// Time budget per Unicode scalar typed.
pub const MACHINE_TYPE_GAP_MS: u64 = 8;
/// Allow a preceding full typing request to finish, rounded up to seconds.
pub const MACHINE_TYPE_SECONDS: u64 =
    (MACHINE_TYPE_GAP_MS * MAX_MACHINE_TYPE_CHARS as u64).div_ceil(1000);

/// One operation. Coordinates are pixels from the top left of the full display.
/// These are wire values. Input limits and authorization belong at the caller.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", tag = "op")]
pub enum Request {
    /// Query version, display and permissions.
    Hello,
    /// Run argv directly. Its first entry names the program.
    Exec {
        argv: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        timeout_ms: u64,
    },
    /// Capture the full display as PNG.
    Screenshot,
    /// Request a scaled JPEG unless the last hash still matches.
    Frame {
        width: u32,
        quality: u8,
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<String>,
    },
    /// Negotiate a continuous stream on this connection.
    Stream {
        width: u32,
        quality: u8,
        max_fps: u8,
    },
    /// Press and release a button one or more times.
    Click {
        x: u32,
        y: u32,
        button: MachineButton,
        count: u8,
    },
    /// Scroll in signed notches at a point.
    Scroll {
        x: u32,
        y: u32,
        delta_x: i32,
        delta_y: i32,
    },
    /// Move between two points while holding a button.
    Drag {
        from_x: u32,
        from_y: u32,
        to_x: u32,
        to_y: u32,
        button: MachineButton,
    },
    /// Position the pointer without clicking.
    Move { x: u32, y: u32 },
    /// Post literal text.
    Type { text: String },
    /// Send a single key combination.
    Key {
        key: String,
        modifiers: Vec<MachineModifier>,
    },
}

impl Request {
    /// The watcher allowlist excludes stream negotiation.
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        match self {
            Self::Hello | Self::Frame { .. } | Self::Screenshot => true,
            Self::Click { .. }
            | Self::Drag { .. }
            | Self::Exec { .. }
            | Self::Key { .. }
            | Self::Move { .. }
            | Self::Scroll { .. }
            | Self::Stream { .. }
            | Self::Type { .. } => false,
        }
    }

    /// Queue allowance plus typing time. Command execution has its own timeout.
    #[must_use]
    pub fn posting_time(&self) -> Duration {
        let queue = Duration::from_secs(MACHINE_TYPE_SECONDS);
        let Self::Type { text } = self else {
            return queue;
        };
        let count = u32::try_from(text.chars().count()).unwrap_or(u32::MAX);
        queue + Duration::from_millis(u64::from(count) * MACHINE_TYPE_GAP_MS)
    }
}

/// Button used for clicks and drags.
#[derive(Default, Debug, Copy, Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineButton {
    #[default]
    Left,
    Right,
}

/// Modifier names on the wire use the short, lowercase spellings.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineModifier {
    Cmd,
    Control,
    Fn,
    Option,
    Shift,
}

impl MachineModifier {
    /// Accept command-line aliases without widening the JSON vocabulary.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "command" | "cmd" => Some(Self::Cmd),
            "ctrl" | "control" => Some(Self::Control),
            "fn" => Some(Self::Fn),
            "alt" | "opt" | "option" => Some(Self::Option),
            "shift" => Some(Self::Shift),
            _ => None,
        }
    }
}
