//! Commands an agent runs that reach another chat or a shared thing.

use {
    crate::{Access, Address, Kind, Shared, Words},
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
    starts_chat(command) || typed(command).is_some() || shared(command).is_some()
}

/// What `command` did, by what it answered: one that only names such a
/// command, as in a note or a search, did not run it.
pub(crate) fn acts(command: &str, answer: &str) -> Vec<Act> {
    if starts_chat(command) {
        let started = started(answer);
        if !started.is_empty() {
            return started;
        }
    }
    typed(command)
        .or_else(|| shared(command))
        .into_iter()
        .collect()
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

/// `herdr pane run PANE "text"`.
fn typed(command: &str) -> Option<Act> {
    let run = begins(command, "herdr pane run ")?;
    let (pane, text) = run.trim_start().split_once(char::is_whitespace)?;
    let pane = pane.trim_matches(['"', '\'']);
    if pane.starts_with('-') {
        return None;
    }
    Some(Act {
        to: Address::Pane(pane.to_owned()),
        kind: Kind::Typed,
        words: Words::new(only(text).trim_matches(['"', '\''])),
    })
}

fn shared(command: &str) -> Option<Act> {
    const USES: [(&str, Shared, Access); 6] = [
        ("sheprd memory add ", Shared::Memory, Access::Changed),
        ("sheprd memory forget ", Shared::Memory, Access::Changed),
        ("sheprd memory search ", Shared::Memory, Access::Read),
        ("sheprd memory get ", Shared::Memory, Access::Read),
        ("sheprd lock claim ", Shared::Locks, Access::Changed),
        ("sheprd lock release ", Shared::Locks, Access::Changed),
    ];
    USES.into_iter().find_map(|(used, shared, access)| {
        let what = begins(command, used)?;
        Some(Act {
            to: Address::Shared(shared),
            kind: Kind::Shared(access),
            words: Words::new(only(what)),
        })
    })
}

/// What follows `program` where it begins a command, by its name or its whole
/// path, rather than being named in the middle of some text.
fn begins<'a>(command: &'a str, program: &str) -> Option<&'a str> {
    command.match_indices(program).find_map(|(at, _)| {
        let before = &command[..at];
        let word = before
            .rfind(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | '"' | '\''))
            .map_or(0, |at| at + 1);
        let path = &before[word..];
        if !path.is_empty() && !path.ends_with('/') {
            return None;
        }
        let ahead = before[..word].trim_end_matches([' ', '\t']);
        let starts = ahead.is_empty() || ahead.ends_with(['\n', ';', '&', '|', '(']);
        starts.then(|| &command[at + program.len()..])
    })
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
            return text[..at].trim();
        }
    }
    text.trim()
}
