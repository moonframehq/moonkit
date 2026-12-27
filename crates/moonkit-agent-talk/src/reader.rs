use crate::{App, Event, claude, codex};

/// Reads one log, a line at a time and from its first. The app keeps the log's
/// place, and a reader for each log.
#[derive(Debug)]
pub struct Reader {
    log: Log,
    unread: usize,
}

#[derive(Debug)]
enum Log {
    Claude(Box<claude::Log>),
    Codex(codex::Log),
}

/// A line that is not what its log's format says.
pub(crate) struct NotUnderstood;

impl From<serde_json::Error> for NotUnderstood {
    fn from(_: serde_json::Error) -> Self {
        Self
    }
}

impl Reader {
    pub fn new(app: App) -> Self {
        let log = match app {
            App::Claude => Log::Claude(Box::default()),
            App::Codex => Log::Codex(codex::Log::default()),
        };
        Self { log, unread: 0 }
    }

    /// What the next line says, which for most is nothing. Give whole lines:
    /// half of one is not understood, and the rest of it neither.
    #[must_use]
    pub fn line(&mut self, line: &[u8]) -> Vec<Event> {
        if line.trim_ascii().is_empty() {
            return Vec::new();
        }
        let mut told = Vec::new();
        let read = match &mut self.log {
            Log::Claude(log) => log.line(line, &mut told),
            Log::Codex(log) => log.line(line, &mut told),
        };
        if let Err(NotUnderstood) = read {
            self.unread += 1;
        }
        told
    }

    /// How many lines were not understood. More than a few means the program
    /// changed its format.
    pub fn unread(&self) -> usize {
        self.unread
    }
}
