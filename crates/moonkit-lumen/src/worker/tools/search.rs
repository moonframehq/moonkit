use std::{io, path::Path};

use {
    cap_std::fs::Dir,
    globset::{Glob, GlobSet, GlobSetBuilder},
    ignore::types::TypesBuilder,
    regex::{Regex, RegexBuilder},
    serde::Deserialize,
    serde_json::{Value, json},
};

use super::{LIMIT, files, invalid, number, walk};

pub(super) const ROWS: usize = 1000;
pub(super) const CONTEXT: usize = 20;
const CONTENT_BYTES: usize = 32 * 1024 * 1024;
const MAX_PATTERN: usize = 2048;

fn pattern(raw: &str) -> io::Result<&str> {
    if raw.is_empty() || raw.len() > MAX_PATTERN {
        return Err(invalid());
    }
    Ok(raw)
}

fn globset(raw: &str) -> io::Result<GlobSet> {
    GlobSetBuilder::new()
        .add(Glob::new(pattern(raw)?).map_err(io::Error::other)?)
        .build()
        .map_err(io::Error::other)
}

fn relative<'a>(path: &'a Path, base: &Path) -> &'a Path {
    let base = base.strip_prefix(".").unwrap_or(base);
    path.strip_prefix(base)
        .ok()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(path)
}

struct Page {
    offset: usize,
    limit: usize,
    remaining: usize,
    rows: Vec<Value>,
    truncated: bool,
}

impl Page {
    fn new(args: &Value) -> io::Result<Self> {
        Ok(Self {
            offset: number(&args["offset"], 0, 0..=100_000)?,
            limit: number(&args["head_limit"], ROWS, 1..=ROWS)?,
            remaining: LIMIT - 128,
            rows: Vec::new(),
            truncated: false,
        })
    }

    fn push(&mut self, row: impl FnOnce() -> Value) -> bool {
        if self.offset > 0 {
            self.offset -= 1;
            return true;
        }
        if self.rows.len() == self.limit {
            self.truncated = true;
            return false;
        }
        let row = row();
        self.truncated |= row.get("truncated").is_some_and(|v| v == true);
        let size = row.to_string().len() + 1;
        if size > self.remaining {
            self.truncated = true;
            return false;
        }
        self.remaining -= size;
        self.rows.push(row);
        true
    }
}

pub(super) fn glob(root: &Dir, path: &Path, args: &Value) -> io::Result<Value> {
    let filter = globset(args["pattern"].as_str().ok_or_else(invalid)?)?;
    let mut page = Page::new(args)?;
    let candidates = walk::collect(root, path, true)?;
    page.remaining -= json!(path).to_string().len();
    page.truncated = candidates.truncated;
    for (file, _) in candidates.files {
        if filter.is_match(relative(&file, path)) && !page.push(|| json!(file)) {
            break;
        }
    }
    Ok(json!({"root":path,"paths":page.rows,"truncated":page.truncated}))
}

#[derive(Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    FilesWithMatches,
    Count,
    Content,
}

#[derive(Deserialize)]
struct Options<'a> {
    pattern: &'a str,
    glob: Option<&'a str>,
    #[serde(rename = "type")]
    file_type: Option<&'a str>,
    output_mode: Option<Mode>,
    #[serde(rename = "-i")]
    insensitive: Option<bool>,
    #[serde(rename = "-n")]
    numbers: Option<bool>,
    multiline: Option<bool>,
}

struct Grep {
    regex: Regex,
    mode: Mode,
    before: usize,
    after: usize,
    numbers: bool,
    multiline: bool,
}

impl Grep {
    fn new(args: &Value, options: Options<'_>) -> io::Result<Self> {
        let multiline = options.multiline.unwrap_or(false);
        let context = number(&args["context"], 0, 0..=CONTEXT)?;
        let both = number(&args["-C"], context, 0..=CONTEXT)?;
        let regex = RegexBuilder::new(pattern(options.pattern)?)
            .size_limit(512 * 1024)
            .dfa_size_limit(1024 * 1024)
            .case_insensitive(options.insensitive.unwrap_or(false))
            .multi_line(multiline)
            .dot_matches_new_line(multiline)
            .build()
            .map_err(io::Error::other)?;
        Ok(Self {
            regex,
            mode: options.output_mode.unwrap_or_default(),
            before: number(&args["-B"], both, 0..=CONTEXT)?,
            after: number(&args["-A"], both, 0..=CONTEXT)?,
            numbers: options.numbers.unwrap_or(false),
            multiline,
        })
    }

    fn row(&self, path: &Path, data: &str, start: usize, index: usize, column: usize) -> Value {
        let line = data[start..].lines().next().unwrap_or_default();
        let previous = data[..start]
            .lines()
            .rev()
            .take(self.before)
            .collect::<Vec<_>>();
        let first = index + 1 - previous.len();
        // Reserve room for the actual hit even if its leading context or
        // the prefix of the matching line spans several megabytes.
        let mut clipped = false;
        let excerpt = |text: &str, center: usize, limit: usize| {
            let from = center
                .saturating_sub(limit / 2)
                .min(text.len().saturating_sub(limit));
            text.floor_char_boundary(from)..text.floor_char_boundary((from + limit).min(text.len()))
        };
        let hit = &line[excerpt(line, column, 2048)];
        let block: Vec<_> = previous
            .into_iter()
            .rev()
            .chain(data[start..].lines().take(self.after + 1))
            .enumerate()
            .map(|(n, text)| {
                let number = first + n;
                let slice = if number == index + 1 {
                    hit
                } else {
                    &text[excerpt(text, 0, 1024)]
                };
                clipped |= slice.len() != text.len();
                if self.numbers {
                    format!("{number}:{slice}")
                } else {
                    slice.to_owned()
                }
            })
            .collect();
        let mut row = json!({"path":path,"line":index + 1,"match":hit,"block":block});
        if clipped {
            row["truncated"] = Value::Bool(true);
        }
        row
    }

    fn scan(&self, path: &Path, data: &str, page: &mut Page, budget: &mut usize) -> bool {
        if self.mode == Mode::FilesWithMatches {
            let matched = if self.multiline {
                self.regex.is_match(data)
            } else {
                data.lines().any(|line| self.regex.is_match(line))
            };
            return !matched || page.push(|| json!(path));
        }
        let mut count = 0;
        let mut start = 0;
        let mut index = 0;
        let mut last = None;
        for line in data.split_inclusive('\n') {
            let subject = if self.multiline {
                data
            } else {
                line.lines().next().unwrap_or_default()
            };
            let mut matches = self.regex.find_iter(subject);
            let mut scanned = 0;
            loop {
                // Iterated regex searches can repeatedly examine the same
                // suffix. Bound the total worst-case work, even in count mode.
                let Some(left) = budget.checked_sub(subject.len() - scanned) else {
                    page.truncated = true;
                    return false;
                };
                *budget = left;
                let Some(hit) = matches.next() else {
                    break;
                };
                scanned = hit.end();
                count += 1;
                if self.mode == Mode::Count {
                    continue;
                }
                if self.multiline {
                    while start < hit.start() {
                        let Some(next) = data[start..hit.start()].find('\n') else {
                            break;
                        };
                        index += 1;
                        start += next + 1;
                    }
                }
                if last != Some(index) {
                    let column = if self.multiline {
                        hit.start() - start
                    } else {
                        hit.start()
                    };
                    if !page.push(|| self.row(path, data, start, index, column)) {
                        return false;
                    }
                    last = Some(index);
                }
                if !self.multiline {
                    break;
                }
            }
            if self.multiline {
                break;
            }
            start += line.len();
            index += 1;
        }
        self.mode != Mode::Count || count == 0 || page.push(|| json!({"path":path,"count":count}))
    }
}

pub(super) fn grep(root: &Dir, path: &Path, args: &Value) -> io::Result<Value> {
    let options = Options::deserialize(args).map_err(|_| invalid())?;
    let filter = options.glob.map(globset).transpose()?;
    let types = options
        .file_type
        .map(|name| {
            TypesBuilder::new()
                .add_defaults()
                .select(name)
                .build()
                .map_err(io::Error::other)
        })
        .transpose()?;
    let grep = Grep::new(args, options)?;
    let mut page = Page::new(args)?;
    let mut budget = CONTENT_BYTES * 4;
    let incomplete = scan_files(
        root,
        path,
        |file| {
            filter
                .as_ref()
                .is_none_or(|set| set.is_match(relative(file, path)))
                && types
                    .as_ref()
                    .is_none_or(|types| types.matched(file, false).is_whitelist())
        },
        |file, data| grep.scan(file, data, &mut page, &mut budget),
    )?;
    let (mode, key) = match grep.mode {
        Mode::FilesWithMatches => ("files_with_matches", "files"),
        Mode::Count => ("count", "counts"),
        Mode::Content => ("content", "matches"),
    };
    Ok(json!({"mode":mode,(key):page.rows,"truncated":page.truncated || incomplete}))
}

fn scan_files(
    root: &Dir,
    path: &Path,
    accept: impl Fn(&Path) -> bool,
    mut visit: impl FnMut(&Path, &str) -> bool,
) -> io::Result<bool> {
    let candidates = walk::collect(root, path, false)?;
    let mut truncated = candidates.truncated;
    let mut remaining = CONTENT_BYTES;
    for (file, _) in candidates.files {
        if !accept(&file) {
            continue;
        }
        let result = files::parent(root, &file, false)
            .and_then(|(dir, name)| files::open(&dir, name, false))
            .and_then(|handle| {
                let size = handle.metadata()?.len() as usize;
                if size <= files::MAX_FILE && size <= remaining {
                    remaining -= size;
                    files::text(&handle, size)
                } else {
                    Err(io::ErrorKind::FileTooLarge.into())
                }
            });
        match result {
            Ok(data) if !visit(&file, &data) => break,
            Err(error) if error.kind() != io::ErrorKind::InvalidData => truncated = true,
            _ => {},
        }
    }
    Ok(truncated)
}

pub(super) fn literal(root: &Dir, path: &Path, args: &Value) -> io::Result<Value> {
    let query = args["query"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)?;
    let mut result = String::new();
    let mut clipped = false;
    let incomplete = scan_files(
        root,
        path,
        |_| true,
        |file, data| {
            for (index, line) in data
                .lines()
                .enumerate()
                .filter(|(_, line)| line.contains(query))
            {
                result.push_str(&format!("{}:{}:", file.display(), index + 1));
                let room = LIMIT.saturating_sub(result.len());
                result.push_str(&line[..line.floor_char_boundary(room.min(line.len()))]);
                result.push('\n');
                if result.len() > LIMIT {
                    clipped = true;
                    return false;
                }
            }
            true
        },
    )?;
    if incomplete || clipped {
        let marker = "[search limit reached]";
        result.truncate(result.floor_char_boundary((LIMIT - marker.len()).min(result.len())));
        result.push_str(marker);
    }
    Ok(Value::from(result))
}
