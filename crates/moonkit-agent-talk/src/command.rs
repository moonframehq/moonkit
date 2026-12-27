//! Commands an agent runs that reach another chat or a shared thing.

use {
    crate::{Access, Address, Kind, Shared, Words},
    serde::Deserialize,
    serde_json::Value,
};

/// What a command did.
pub(crate) struct Act {
    pub(crate) to: Address,
    pub(crate) kind: Kind,
    pub(crate) words: Words,
}

/// Whether `command` may be one of these, before it has answered.
pub(crate) fn matters(command: &str) -> bool {
    starts_chat(command) || !runs(command).is_empty()
}

/// What `command` did, by what it answered: one that only names such a
/// command, as in a note or a search, did not run it.
pub(crate) fn acts(command: &str, answer: &str) -> Vec<Act> {
    let mut acts = Vec::new();
    if starts_chat(command) {
        acts = started(answer);
    }
    acts.extend(runs(command));
    acts
}

/// What a command of Codex printed, without what Codex says of the run: its
/// exit code, on a line before the output or beside it in JSON. `None` when it
/// failed, or when each of the commands a script ran did.
pub(crate) fn output(answer: &str) -> Option<String> {
    let (about, printed) = answer.split_once("\nOutput:\n").unwrap_or((answer, answer));
    let code = about.lines().find_map(|line| {
        let code = line
            .strip_prefix("Process exited with code ")
            .or(line.strip_prefix("Exit code: "))?;
        code.trim().parse::<i64>().ok()
    });
    if let Some(code) = code {
        return (code == 0).then(|| printed.to_owned());
    }
    let ran: Vec<Ran> = answer
        .lines()
        .filter(|line| line.starts_with('{'))
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    if ran.is_empty() {
        return Some(answer.to_owned());
    }
    let done = ran.into_iter().filter(|ran| ran.code() == 0);
    let printed: Vec<String> = done.map(|ran| ran.output).collect();
    (!printed.is_empty()).then(|| printed.join("\n"))
}

/// One run, as Codex gives it in JSON: the code was once in `metadata`.
#[derive(Deserialize)]
struct Ran {
    output: String,
    #[serde(flatten)]
    exit: Exit,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Exit {
    Beside { exit_code: i64 },
    Within { metadata: Code },
}

#[derive(Deserialize)]
struct Code {
    exit_code: i64,
}

impl Ran {
    fn code(&self) -> i64 {
        match &self.exit {
            Exit::Beside { exit_code } => *exit_code,
            Exit::Within { metadata } => metadata.exit_code,
        }
    }
}

fn starts_chat(command: &str) -> bool {
    command.contains(" chat new")
        || (command.contains(" worktree create") && command.contains("--agent"))
}

/// The chats a `--json` answer says were started, wherever it is in the
/// output.
fn started(answer: &str) -> Vec<Act> {
    let start = |to| Act {
        to,
        kind: Kind::Start,
        words: Words::Silent,
    };
    let mut acts = Vec::new();
    for line in answer.lines().filter(|line| line.starts_with('{')) {
        let Ok(made) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let trees = made["worktrees"].as_array().into_iter().flatten();
        let folders = trees.filter_map(|tree| tree["path"].as_str());
        acts.extend(folders.map(|path| start(Address::Folder(path.to_owned()))));
        if let Some(pane) = made["pane"].as_str() {
            acts.push(start(Address::Pane(pane.to_owned())));
        }
    }
    acts
}

/// The programs that reach another chat or a shared thing.
#[derive(Clone, Copy)]
enum Program {
    /// `herdr pane run PANE "text"`.
    Types,
    Memory(Access),
    Locks,
}

const PROGRAMS: [(&str, Program); 7] = [
    ("herdr pane run ", Program::Types),
    ("sheprd memory add ", Program::Memory(Access::Changed)),
    ("sheprd memory forget ", Program::Memory(Access::Changed)),
    ("sheprd memory search ", Program::Memory(Access::Read)),
    ("sheprd memory get ", Program::Memory(Access::Read)),
    ("sheprd lock claim ", Program::Locks),
    ("sheprd lock release ", Program::Locks),
];

/// Each run of one of them in `command`, in order.
fn runs(command: &str) -> Vec<Act> {
    let mut named: Vec<(usize, usize, Program)> = Vec::new();
    for (name, program) in PROGRAMS {
        let places = command.match_indices(name);
        named.extend(places.map(|(at, _)| (at, at + name.len(), program)));
    }
    named.sort_unstable_by_key(|(at, ..)| *at);

    let (mut acts, mut read) = (Vec::new(), 0);
    for (at, given, program) in named {
        // One within what another was given is text.
        if at < read || !begins(&command[..at]) {
            continue;
        }
        let what = only(&command[given..]);
        read = given + what.len();
        acts.extend(program.act(what));
    }
    acts
}

impl Program {
    fn act(self, given: &str) -> Option<Act> {
        let (shared, access) = match self {
            Self::Types => return typed(given),
            Self::Memory(access) => (Shared::Memory, access),
            Self::Locks => (Shared::Locks, Access::Changed),
        };
        Some(Act {
            to: Address::Shared(shared),
            kind: Kind::Shared(access),
            words: Words::new(given),
        })
    }
}

fn typed(given: &str) -> Option<Act> {
    let (pane, text) = given.trim_start().split_once(char::is_whitespace)?;
    let pane = pane.trim_matches(['"', '\'']);
    if pane.starts_with('-') {
        return None;
    }
    Some(Act {
        to: Address::Pane(pane.to_owned()),
        kind: Kind::Typed,
        words: Words::new(text.trim().trim_matches(['"', '\''])),
    })
}

/// Whether a program after `before` begins a command, by its name or its whole
/// path, rather than being named in the middle of some text.
fn begins(before: &str) -> bool {
    let word = before
        .rfind(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | '"' | '\''))
        .map_or(0, |at| at + 1);
    let path = &before[word..];
    if !path.is_empty() && !path.ends_with('/') {
        return false;
    }
    let ahead = before[..word].trim_end_matches([' ', '\t']);
    ahead.is_empty() || ahead.ends_with(['\n', ';', '&', '|', '('])
}

/// `text` up to the end of its command: the first line end, `;`, `|`, `&` or
/// closing bracket outside quotes.
fn only(text: &str) -> &str {
    let (mut quote, mut escaped) = (None, false);
    for (at, c) in text.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if quote.is_some() {
            quote = quote.filter(|quote| *quote != c);
        } else if matches!(c, '"' | '\'') {
            quote = Some(c);
        } else if matches!(c, '\n' | ';' | '|' | '&' | ')') {
            return &text[..at];
        }
    }
    text
}
