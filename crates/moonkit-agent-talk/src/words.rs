//! What a person typed, out of all that their agent was sent.

/// What apps put around a person's words, each as `<tag ...>...</tag>`.
const NOTES: [&str; 12] = [
    "sheprd",
    "system-reminder",
    "app-context",
    "app-auto",
    "hc",
    "file",
    "environment_context",
    "user_instructions",
    "local-command-caveat",
    "local-command-stdout",
    "local-command-stderr",
    "command-message",
];

/// `text` without the notes it begins with. Notes after its first own word
/// stay: the person may have pasted them.
pub(crate) fn typed(text: &str) -> &str {
    let mut rest = text.trim();
    // Codex gives a folder's instructions as if they were typed.
    if rest.starts_with("# AGENTS.md instructions") {
        return "";
    }
    while let Some(after) = without_note(rest) {
        rest = after.trim_start();
    }
    rest
}

fn without_note(text: &str) -> Option<&str> {
    let inside = text.strip_prefix('<')?;
    let tag = NOTES.iter().find(|tag| {
        inside
            .strip_prefix(**tag)
            .is_some_and(|after| after.starts_with(['>', ' ', '\n']))
    })?;
    let end = format!("</{tag}>");
    // One that never ends is a note to its end.
    let after = text.find(&end).map_or(text.len(), |at| at + end.len());
    Some(&text[after..])
}

/// The slash command `typed` is, as the person wrote it: Claude Code logs its
/// name and its arguments apart.
pub(crate) fn asked(typed: &str) -> Option<String> {
    if !typed.starts_with("<command-name>") {
        return None;
    }
    let name = tagged(typed, "command-name")?;
    let given = tagged(typed, "command-args").unwrap_or_default();
    Some(format!("{name} {given}").trim_end().to_owned())
}

/// Whether `text` is what a slash command printed without asking the agent.
pub(crate) fn only_local(text: &str) -> bool {
    text.trim_start().starts_with("<local-command-std")
}

/// What is between `<tag>` and `</tag>`.
pub(crate) fn tagged<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let (_, after) = text.split_once(&format!("<{tag}>"))?;
    let (inside, _) = after.split_once(&format!("</{tag}>"))?;
    Some(inside.trim())
}

pub(crate) struct Report<'a> {
    /// The first line of the brief the chat was started with.
    pub(crate) brief: &'a str,
    pub(crate) said: String,
}

/// The reports Sheprd wakes a chat with, each beginning `Worker "..."`, about
/// chats it started. Empty for a prompt that is the person's own.
pub(crate) fn reports(sent: &str) -> Vec<Report<'_>> {
    let mut reports: Vec<Report<'_>> = Vec::new();
    for line in sent.lines() {
        if let Some((brief, how)) = line
            .strip_prefix("Worker \"")
            .and_then(|line| line.rsplit_once('"'))
        {
            let how = how.split_once(')').map_or(how, |(_, how)| how);
            let how = how.split_once('.').map_or(how, |(how, _)| how).trim();
            reports.push(Report {
                brief,
                said: format!("It {how}."),
            });
        } else if let Some(said) = line.strip_prefix("> ")
            && let Some(report) = reports.last_mut()
        {
            report.said.push('\n');
            report.said.push_str(said);
        }
    }
    reports
}
