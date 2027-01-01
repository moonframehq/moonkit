//! Workspace files are opened relative to a directory capability after ACP approval.

mod edit;
mod files;
mod search;
mod shell;
#[cfg(test)]
mod tests;
mod walk;

use std::{io, ops::RangeInclusive, path::Path, sync::Arc};

use {
    acp::v1::{self as wire, ToolKind},
    cap_std::fs::Dir,
    moonkit_llm::ToolCall,
    serde_json::{Value, json},
};

const LIMIT: usize = 48 * 1024;

/// Publication succeeded, but a crash could still undo the directory change.
#[derive(Debug, thiserror::Error)]
#[error("The file changed but could not be synced. Check the workspace before retrying.")]
pub(super) struct Uncertain(#[source] io::Error);

fn schema(name: &str, description: &str, required: &[&str], properties: Value) -> Value {
    json!({"type":"function","function":{"name":name,"description":description,
        "parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}})
}

pub(super) fn schemas() -> Vec<Value> {
    let string = json!({"type":"string"});
    let boolean = json!({"type":"boolean"});
    let positive = |max: usize| json!({"type":"integer","minimum":1,"maximum":max});
    let context = json!({"type":"integer","minimum":0,"maximum":search::CONTEXT});
    let offset = json!({"type":"integer","minimum":0,"maximum":100_000});
    vec![
        schema(
            "read_file",
            "Read workspace UTF-8 text up to 48 KiB. For files up to 5 MiB, set a 1-based line offset and/or line limit to get content and truncation status.",
            &["path"],
            json!({"path":string,"offset":positive(files::MAX_FILE+1),"limit":positive(files::MAX_LINES)}),
        ),
        schema(
            "write_file",
            "Create a new workspace file. Cannot overwrite.",
            &["path", "content"],
            json!({"path":string,"content":string}),
        ),
        schema(
            "edit_file",
            "Replace one unique, exact match in a workspace file.",
            &["path", "old", "new"],
            json!({"path":string,"old":string,"new":string}),
        ),
        schema(
            "multi_edit",
            "Apply ordered exact replacements to one workspace file atomically. Each old must match once unless replace_all is true. Later edits see earlier changes.",
            &["path", "edits"],
            json!({"path":string,"edits":{"type":"array","minItems":1,"maxItems":edit::MAX_EDITS,"items":{
                "type":"object","additionalProperties":false,"required":["old","new"],
                "properties":{"old":string,"new":string,"replace_all":boolean}
            }}}),
        ),
        schema(
            "list_files",
            "List one workspace directory. Use . for the root.",
            &["path"],
            json!({"path":string}),
        ),
        schema(
            "search",
            "Search workspace text files for a literal string.",
            &["path", "query"],
            json!({"path":string,"query":string}),
        ),
        schema(
            "glob",
            "Match files by glob relative to a workspace directory (default .), newest first. Respects .gitignore and .ignore.",
            &["pattern"],
            json!({"pattern":string,"path":string,"head_limit":positive(search::ROWS),"offset":offset}),
        ),
        schema(
            "grep",
            "Search workspace text with a Rust regex. Path defaults to . and accepts a file or directory. Default output lists files. Use content for matching lines, -i for case-insensitive and -n for numbered context.",
            &["pattern"],
            json!({"pattern":string,"path":string,"glob":string,"type":string,
                "output_mode":{"type":"string","enum":["files_with_matches","content","count"]},
                "-i":boolean,"-n":boolean,"-A":context,"-B":context,"-C":context,"context":context,
                "multiline":boolean,"head_limit":positive(search::ROWS),"offset":offset}),
        ),
        schema(
            "run_command",
            shell::description(),
            &["command"],
            json!({"command":string}),
        ),
    ]
}

pub(super) fn path_arg<'a>(name: &str, args: &'a Value) -> Option<&'a str> {
    match (name, args.get("path"), args.get("file_path")) {
        ("multi_edit", Some(_), Some(_)) => None,
        ("multi_edit", None, Some(path)) => path.as_str(),
        ("glob" | "grep", None | Some(Value::Null), _) => Some("."),
        (_, Some(path), _) => path.as_str(),
        _ => None,
    }
}

pub(super) fn describe(name: &str, args: &Value) -> (String, ToolKind) {
    let kind = match name {
        super::children::SPAWN => return (super::children::task(args).to_owned(), ToolKind::Other),
        "read_file" | "list_files" => ToolKind::Read,
        "write_file" | "edit_file" | "multi_edit" => ToolKind::Edit,
        "search" | "grep" | "glob" => ToolKind::Search,
        "run_command" => {
            return (
                format!("{}: {}", shell::description(), args["command"]),
                ToolKind::Execute,
            );
        },
        _ => ToolKind::Other,
    };
    let title = match (kind, path_arg(name, args)) {
        (ToolKind::Edit, Some(path)) if name == "multi_edit" => {
            let count = args["edits"].as_array().map_or(0, Vec::len);
            format!("multi_edit {path} ({count} ordered edits)")
        },
        (ToolKind::Read, _) if !args["offset"].is_null() || !args["limit"].is_null() => {
            format!("{name} {args}")
        },
        (ToolKind::Read | ToolKind::Edit, Some(path)) => format!("{name} {path}"),
        _ => format!("{name} {args}"),
    };
    (title, kind)
}

pub(super) fn diff(name: &str, args: &Value) -> Option<wire::ToolCallContent> {
    let path = path_arg(name, args)?.to_owned();
    let diff = match name {
        "multi_edit" => edit::preview(&path, args)?,
        "write_file" => wire::Diff::new(path, args["content"].as_str()?.to_owned()),
        "edit_file" => wire::Diff::new(path, args["new"].as_str()?.to_owned())
            .old_text(Some(args["old"].as_str()?.to_owned())),
        _ => return None,
    };
    Some(wire::ToolCallContent::Diff(diff))
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "Invalid workspace tool or arguments",
    )
}

pub(super) async fn execute(
    root: &Path,
    call: &ToolCall,
    lease: Option<Arc<super::effects::Lease>>,
) -> io::Result<Value> {
    if call.name == "run_command" {
        let command = call.arguments["command"].as_str().ok_or_else(invalid)?;
        return shell::execute(root, command).await;
    }
    let root = root.to_owned();
    let call = call.clone();
    // Dropping the future detaches spawn_blocking. Recheck liveness at the
    // point of publication so a cancelled, queued task cannot commit later.
    let active = Arc::new(());
    let watch = Arc::downgrade(&active);
    tokio::task::spawn_blocking(move || {
        let _lease = lease;
        let check = || {
            if watch.strong_count() == 0 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        };
        check()?;
        let dir = files::open_root(&root)?;
        dispatch(&dir, &call.name, &call.arguments, check)
    })
    .await
    .map_err(io::Error::other)?
}

fn number(value: &Value, default: usize, range: RangeInclusive<usize>) -> io::Result<usize> {
    if value.is_null() {
        return Ok(default);
    }
    value
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| range.contains(n))
        .ok_or_else(invalid)
}

fn dispatch(
    dir: &Dir,
    name: &str,
    args: &Value,
    check: impl FnOnce() -> io::Result<()>,
) -> io::Result<Value> {
    let path = Path::new(path_arg(name, args).ok_or_else(invalid)?);
    match name {
        "list_files" => files::list(dir, path),
        "search" => search::literal(dir, path, args),
        "grep" => search::grep(dir, path, args),
        "glob" => search::glob(dir, path, args),
        "read_file" => files::read(dir, path, args),
        "write_file" => edit::create(dir, path, args, check),
        "edit_file" => edit::apply(dir, path, args, edit::EditKind::Single, check),
        "multi_edit" => edit::apply(dir, path, args, edit::EditKind::Multiple, check),
        _ => Err(invalid()),
    }
}
