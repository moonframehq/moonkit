//! Text-based tool call parsing for models without native tool calling.
//!
//! Extracts structured `ToolCall` values from free-form LLM text output.
//! Supports multiple formats:
//!
//! 1. **Fenced blocks**: `` ```tool_call\n{...}\n``` ``
//! 2. **XML function calls**: `<function=name><parameter=key>value</parameter></function>`
//! 3. **XML invoke calls**: `<invoke name="..."><arg name="...">value</arg></invoke>`
//! 4. **Zhipu (Z.AI) XML**: `<tool_call>name<arg_key>k</arg_key><arg_value>v</arg_value></tool_call>`
//! 5. **Bare JSON**: `{"tool": "name", "arguments": {...}}`

use std::sync::atomic::{AtomicU64, Ordering};

use {
    crate::streaming::MAX_TOOL_CALLS,
    moonkit_llm::{ToolCall, decode_tool_call_arguments_from_str},
};

/// Maximum length for synthetic tool call IDs (OpenAI compatibility).
const SYNTHETIC_TOOL_CALL_ID_MAX_LEN: usize = 40;

/// Generate a synthetic tool-call ID that is OpenAI-compatible (max 40 chars).
pub(crate) fn new_synthetic_tool_call_id(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let mut id = format!("{prefix}_{}", NEXT.fetch_add(1, Ordering::Relaxed));
    if id.len() <= SYNTHETIC_TOOL_CALL_ID_MAX_LEN {
        return id;
    }
    id.truncate(SYNTHETIC_TOOL_CALL_ID_MAX_LEN);
    id
}

/// Result of parsing a single tool call block from text.
struct ParsedBlock {
    tool_call: ToolCall,
    /// Byte range of the block in the source text.
    start: usize,
    end: usize,
}

fn is_valid_tool_name(tool_name: &str) -> bool {
    !tool_name.is_empty()
        && tool_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn new_text_tool_call(
    name: &str,
    arguments: serde_json::Map<String, serde_json::Value>,
) -> ToolCall {
    ToolCall {
        id: new_synthetic_tool_call_id("text"),
        name: name.to_string(),
        arguments: serde_json::Value::Object(arguments),
        argument_diagnostic: None,
        metadata: None,
    }
}

/// Parse ALL tool call blocks from model text output.
///
/// Returns a list of parsed `ToolCall` values and any remaining text that was
/// not part of a tool call block (interstitial commentary, reasoning, etc.).
///
/// Tries parsers in priority order: fenced, XML function, bare JSON.
pub fn parse_tool_calls_from_text(text: &str) -> (Vec<ToolCall>, Option<String>) {
    let mut blocks: Vec<ParsedBlock> = Vec::new();

    // 1. Find all fenced ```tool_call blocks.
    collect_fenced_blocks(text, &mut blocks);

    // 2. Find all XML <function=...> blocks.
    collect_function_blocks(text, &mut blocks);

    // 3. Find XML <invoke name="..."><arg name="...">value</arg></invoke> blocks.
    collect_invoke_blocks(text, &mut blocks);

    // 4. Find Zhipu (Z.AI) <tool_call>name<arg_key>...</arg_key><arg_value>...</arg_value></tool_call> blocks.
    collect_zhipu_blocks(text, &mut blocks);

    // 5. Find bare JSON {"tool": ...} blocks.
    collect_bare_json_blocks(text, &mut blocks);

    // Preserve the overflow sentinel for the runner. Never execute a prefix.
    if blocks.len() > MAX_TOOL_CALLS {
        return (
            blocks.into_iter().map(|block| block.tool_call).collect(),
            None,
        );
    }
    if blocks.is_empty() {
        return (vec![], Some(text.to_string()));
    }

    // Sort by start position and de-overlap (keep first occurrence).
    blocks.sort_by_key(|b| b.start);
    let mut merged: Vec<ParsedBlock> = Vec::with_capacity(blocks.len());
    for block in blocks {
        if let Some(last) = merged.last()
            && block.start < last.end
        {
            continue; // overlapping — skip
        }
        merged.push(block);
    }

    // Collect remaining text fragments.
    let mut remaining_parts: Vec<&str> = Vec::new();
    let mut cursor = 0;
    for block in &merged {
        let before = trim_tool_call_wrappers(text[cursor..block.start].trim());
        if !before.is_empty() {
            remaining_parts.push(before);
        }
        cursor = block.end;
    }
    let after = trim_tool_call_wrappers(text[cursor..].trim());
    if !after.is_empty() {
        remaining_parts.push(after);
    }

    let tool_calls: Vec<ToolCall> = merged.into_iter().map(|b| b.tool_call).collect();
    let remaining = if remaining_parts.is_empty() {
        None
    } else {
        Some(remaining_parts.join("\n"))
    };

    (tool_calls, remaining)
}

/// Backward-compatible single tool call parser.
///
/// Wraps [`parse_tool_calls_from_text`] and returns only the first match.
pub fn parse_tool_call_from_text(text: &str) -> Option<(ToolCall, Option<String>)> {
    let (calls, remaining) = parse_tool_calls_from_text(text);
    let first = calls.into_iter().next()?;
    Some((first, remaining))
}

/// Heuristic: does the text look like it was *trying* to make a tool call but
/// failed to produce valid output?
pub fn looks_like_failed_tool_call(text: &Option<String>) -> bool {
    let Some(t) = text.as_deref() else {
        return false;
    };
    let lower = t.to_ascii_lowercase();
    (lower.contains("\"tool\"")
        || lower.contains("tool_call")
        || lower.contains("<function=")
        || lower.contains("<invoke")
        || lower.contains("<arg_key>")
        || lower.contains("<arg_value>"))
        && parse_tool_call_from_text(t).is_none()
}

// ── Fenced block parser ─────────────────────────────────────────────────────

fn collect_fenced_blocks(text: &str, blocks: &mut Vec<ParsedBlock>) {
    let start_marker = "```tool_call";
    let mut search_from = 0;

    while blocks.len() <= MAX_TOOL_CALLS
        && let Some(start) = text[search_from..].find(start_marker)
    {
        let abs_start = search_from + start;
        let after_marker = abs_start + start_marker.len();
        let rest = &text[after_marker..];
        let Some(end_rel) = rest.find("```") else {
            break;
        };
        let json_str = rest[..end_rel].trim();
        let abs_end = after_marker + end_rel + 3; // skip closing ```

        if let Some(parsed) = try_parse_tool_json(json_str) {
            blocks.push(ParsedBlock {
                tool_call: parsed,
                start: abs_start,
                end: abs_end,
            });
        }
        search_from = abs_end;
    }
}

// ── XML function parser ─────────────────────────────────────────────────────

fn collect_function_blocks(text: &str, blocks: &mut Vec<ParsedBlock>) {
    let start_marker = "<function=";
    let mut search_from = 0;

    while blocks.len() <= MAX_TOOL_CALLS
        && let Some(start_rel) = text[search_from..].find(start_marker)
    {
        let abs_start = search_from + start_rel;
        let after_marker = abs_start + start_marker.len();
        let rest = &text[after_marker..];

        let Some(open_end_rel) = rest.find('>') else {
            break;
        };
        let tool_name = rest[..open_end_rel].trim();
        if !is_valid_tool_name(tool_name) {
            search_from = after_marker + open_end_rel + 1;
            continue;
        }

        let body_start = after_marker + open_end_rel + 1;
        let Some(after_open) = text.get(body_start..) else {
            break;
        };
        let Some(body_end_rel) = after_open.find("</function>") else {
            break;
        };
        let body = &after_open[..body_end_rel];
        let abs_end = body_start + body_end_rel + "</function>".len();

        // Extend past any trailing </tool_call>.
        let mut final_end = abs_end;
        let trailing = text.get(abs_end..).unwrap_or("").trim_start();
        if let Some(rest) = trailing.strip_prefix("</tool_call>") {
            final_end = text.len() - rest.len();
        }

        let mut args = serde_json::Map::new();
        let mut found = false;
        let mut cursor = 0usize;
        while let Some(param_rel) = body[cursor..].find("<parameter=") {
            let param_start = cursor + param_rel;
            let after_param_marker = param_start + "<parameter=".len();
            let Some(param_rest) = body.get(after_param_marker..) else {
                break;
            };
            let Some(param_name_end) = param_rest.find('>') else {
                break;
            };
            let param_name = param_rest[..param_name_end].trim();
            if param_name.is_empty()
                || !param_name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                cursor = after_param_marker + param_name_end + 1;
                continue;
            }

            let value_start = after_param_marker + param_name_end + 1;
            let Some(value_rest) = body.get(value_start..) else {
                break;
            };
            let Some(value_end_rel) = value_rest.find("</parameter>") else {
                break;
            };
            let value_raw = body
                .get(value_start..value_start + value_end_rel)
                .unwrap_or("")
                .trim();

            args.insert(param_name.to_string(), parse_param_value(value_raw));
            found = true;
            cursor = value_start + value_end_rel + "</parameter>".len();
        }

        if found {
            blocks.push(ParsedBlock {
                tool_call: new_text_tool_call(tool_name, args),
                start: abs_start,
                end: final_end,
            });
        }
        search_from = final_end;
    }
}

// ── XML <invoke> parser ─────────────────────────────────────────────────────

/// Extract the value of a named attribute from an XML attribute string.
/// E.g. `extract_xml_attr(r#"name="exec" id="1""#, "name")` → `Some("exec")`.
fn extract_xml_attr<'a>(attr_str: &'a str, attr_name: &str) -> Option<&'a str> {
    let needle = format!("{attr_name}=\"");
    let start = attr_str.find(&needle)?;
    let value_start = start + needle.len();
    let rest = attr_str.get(value_start..)?;
    let end = rest.find('"')?;
    Some(&rest[..end])
}

/// Collect `<invoke name="tool"><arg name="key">value</arg></invoke>` blocks.
fn collect_invoke_blocks(text: &str, blocks: &mut Vec<ParsedBlock>) {
    let start_marker = "<invoke";
    let mut search_from = 0;

    while blocks.len() <= MAX_TOOL_CALLS
        && let Some(start_rel) = text[search_from..].find(start_marker)
    {
        let abs_start = search_from + start_rel;
        let after_marker = abs_start + start_marker.len();
        let rest = &text[after_marker..];

        // Find the closing `>` of the opening `<invoke ...>` tag.
        let Some(open_end_rel) = rest.find('>') else {
            break;
        };

        let attr_str = &rest[..open_end_rel];
        let Some(tool_name) = extract_xml_attr(attr_str, "name") else {
            search_from = after_marker + open_end_rel + 1;
            continue;
        };
        if !is_valid_tool_name(tool_name) {
            search_from = after_marker + open_end_rel + 1;
            continue;
        }

        let body_start = after_marker + open_end_rel + 1;
        let Some(after_open) = text.get(body_start..) else {
            break;
        };
        let Some(body_end_rel) = after_open.find("</invoke>") else {
            break;
        };
        let body = &after_open[..body_end_rel];
        let abs_end = body_start + body_end_rel + "</invoke>".len();

        // Parse <arg name="key">value</arg> pairs.
        let mut args = serde_json::Map::new();
        let mut found = false;
        let mut cursor = 0usize;
        while let Some(arg_rel) = body[cursor..].find("<arg") {
            let arg_start = cursor + arg_rel;
            let after_arg_tag = arg_start + "<arg".len();
            let Some(arg_rest) = body.get(after_arg_tag..) else {
                break;
            };
            let Some(arg_gt) = arg_rest.find('>') else {
                break;
            };
            let arg_attrs = &arg_rest[..arg_gt];
            let Some(param_name) = extract_xml_attr(arg_attrs, "name") else {
                cursor = after_arg_tag + arg_gt + 1;
                continue;
            };
            if param_name.is_empty() {
                cursor = after_arg_tag + arg_gt + 1;
                continue;
            }

            let value_start = after_arg_tag + arg_gt + 1;
            let Some(value_rest) = body.get(value_start..) else {
                break;
            };
            let Some(value_end_rel) = value_rest.find("</arg>") else {
                break;
            };
            let value_raw = body
                .get(value_start..value_start + value_end_rel)
                .unwrap_or("")
                .trim();

            args.insert(param_name.to_string(), parse_param_value(value_raw));
            found = true;
            cursor = value_start + value_end_rel + "</arg>".len();
        }

        if found {
            blocks.push(ParsedBlock {
                tool_call: new_text_tool_call(tool_name, args),
                start: abs_start,
                end: abs_end,
            });
        }
        search_from = abs_end;
    }
}

// ── Zhipu (Z.AI) XML parser ─────────────────────────────────────────────────

/// Collect Zhipu/Z.AI proprietary tool-call blocks.
///
/// Shape (as emitted by Zhipu's `tool_mode = "text"`):
///
/// ```xml
/// <tool_call>exec<arg_key>command</arg_key><arg_value>ls -la</arg_value>
/// <arg_key>timeout</arg_key><arg_value>10</arg_value></tool_call>
/// ```
///
/// The tool name is the plain-text prefix between `<tool_call>` and the first
/// `<arg_key>`; arguments are interleaved `<arg_key>`/`<arg_value>` pairs.
///
/// Skipped when:
/// - the body begins with `{` — that's a JSON-wrapped `<tool_call>{...}</tool_call>`
///   handled by `response_sanitizer::recover_tool_calls_from_content` or the
///   bare-JSON parser (and the merge step de-overlaps so we don't double-count);
/// - the extracted tool name is empty or contains non-identifier characters —
///   prevents stray prose like "<tool_call>maybe</tool_call>" from matching;
/// - a `<tool_call>` has no closing `</tool_call>` — stop parsing because no
///   later complete block can be recovered from the remaining suffix.
fn collect_zhipu_blocks(text: &str, blocks: &mut Vec<ParsedBlock>) {
    let open = "<tool_call>";
    let close = "</tool_call>";
    let mut cursor = 0;

    while blocks.len() <= MAX_TOOL_CALLS
        && let Some(rel_start) = text[cursor..].find(open)
    {
        let abs_start = cursor + rel_start;
        let content_start = abs_start + open.len();
        let Some(rel_end) = text[content_start..].find(close) else {
            break;
        };
        let abs_end = content_start + rel_end + close.len();
        let inner = &text[content_start..content_start + rel_end];

        // Defer to the JSON-wrapper recovery path for `<tool_call>{...}</tool_call>`.
        if inner.trim_start().starts_with('{') {
            cursor = abs_end;
            continue;
        }

        // Tool name is everything before the first `<arg_key>` (or the whole
        // inner body if there are no args at all).
        let name_end = inner.find("<arg_key>").unwrap_or(inner.len());
        let tool_name = inner[..name_end].trim();
        if !is_valid_tool_name(tool_name) {
            cursor = abs_end;
            continue;
        }

        // A block with no <arg_key>/<arg_value> pairs is ambiguous — let other
        // parsers (e.g. the `<function=...>` collector inside the wrapper) own
        // it rather than producing a zero-argument call.
        if name_end == inner.len() {
            cursor = abs_end;
            continue;
        }

        let mut args = serde_json::Map::new();
        let mut arg_cursor = name_end;
        let mut parsed_any = false;
        while let Some(key_rel) = inner[arg_cursor..].find("<arg_key>") {
            let key_content_start = arg_cursor + key_rel + "<arg_key>".len();
            let Some(key_end) = inner[key_content_start..].find("</arg_key>") else {
                break;
            };
            let key = inner[key_content_start..key_content_start + key_end].trim();

            let after_key = key_content_start + key_end + "</arg_key>".len();
            let Some(val_rel) = inner[after_key..].find("<arg_value>") else {
                break;
            };
            let val_content_start = after_key + val_rel + "<arg_value>".len();
            let Some(val_end) = inner[val_content_start..].find("</arg_value>") else {
                break;
            };
            let val = &inner[val_content_start..val_content_start + val_end];

            if !key.is_empty() {
                args.insert(key.to_string(), parse_param_value(val));
                parsed_any = true;
            }
            arg_cursor = val_content_start + val_end + "</arg_value>".len();
        }

        if parsed_any {
            blocks.push(ParsedBlock {
                tool_call: new_text_tool_call(tool_name, args),
                start: abs_start,
                end: abs_end,
            });
        }
        cursor = abs_end;
    }
}

// ── Bare JSON parser ────────────────────────────────────────────────────────

fn collect_bare_json_blocks(text: &str, blocks: &mut Vec<ParsedBlock>) {
    let mut covered: Vec<_> = blocks.iter().map(|b| (b.start, b.end)).collect();
    covered.sort_unstable();
    covered.push((text.len(), text.len()));
    let mut cursor = 0;
    for (start, end) in covered {
        if cursor < start {
            for range in bare_candidates(&text[cursor..start]) {
                if blocks.len() > MAX_TOOL_CALLS {
                    return;
                }
                let start = cursor + range.start;
                let end = cursor + range.end;
                if let Some(tool_call) = try_parse_tool_json(&text[start..end]) {
                    blocks.push(ParsedBlock {
                        tool_call,
                        start,
                        end,
                    });
                }
            }
        }
        cursor = cursor.max(end);
    }
}

// Each candidate owns a disjoint span, including malformed JSON. A second
// "tool" inside the same object must not trigger another scan or repair.
fn bare_candidates(text: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let needle = r#""tool""#;
    let mut cursor = 0;
    std::iter::from_fn(move || {
        loop {
            let hit = cursor + text[cursor..].find(needle)?;
            let Some(start) = text[cursor..hit].rfind('{') else {
                cursor = hit + needle.len();
                continue;
            };
            let obj_start = cursor + start;
            let mut depth = 0i32;
            let mut in_str = false;
            let mut escape = false;
            let mut obj_end = None;
            for (i, ch) in text[obj_start..].char_indices() {
                if in_str {
                    if escape {
                        escape = false;
                    } else if ch == '\\' {
                        escape = true;
                    } else if ch == '"' {
                        in_str = false;
                    }
                    continue;
                }
                match ch {
                    '"' => in_str = true,
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            obj_end = Some(obj_start + i + 1);
                            break;
                        }
                    },
                    _ => {},
                }
            }

            cursor = obj_end.unwrap_or(text.len());
            return Some(obj_start..cursor);
        }
    })
}

// ── Helpers ─────────────────────────────────────────────────────────────────

/// Try to parse a JSON string as a tool call object (`{"tool": ..., "arguments": ...}`).
/// Keep the repair diagnostic so host policy can reject repaired calls.
fn try_parse_tool_json(json_str: &str) -> Option<ToolCall> {
    let decoded = decode_tool_call_arguments_from_str(json_str);
    if decoded.diagnostic.is_some()
        && serde_json::from_str::<serde_json::Value>(json_str).is_err_and(|e| e.is_eof())
    {
        return None;
    }
    let mut parsed = decoded.arguments;

    let tool_name = parsed["tool"].as_str()?.to_string();
    let arguments = parsed
        .get_mut("arguments")
        .map(serde_json::Value::take)
        .unwrap_or_else(|| serde_json::json!({}));

    Some(ToolCall {
        id: new_synthetic_tool_call_id("text"),
        name: tool_name,
        arguments,
        argument_diagnostic: decoded.diagnostic,
        metadata: None,
    })
}

fn parse_param_value(value_raw: &str) -> serde_json::Value {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(value_raw) {
        return v;
    }
    serde_json::Value::String(value_raw.to_string())
}

fn trim_tool_call_wrappers(text: &str) -> &str {
    let mut value = text.trim();
    loop {
        let stripped = value
            .strip_prefix("<tool_call>")
            .or_else(|| value.strip_prefix("</tool_call>"));
        match stripped {
            Some(s) => value = s.trim(),
            None => break,
        }
    }
    loop {
        let stripped = value
            .strip_suffix("<tool_call>")
            .or_else(|| value.strip_suffix("</tool_call>"));
        match stripped {
            Some(s) => value = s.trim(),
            None => break,
        }
    }
    value
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[allow(clippy::unwrap_used, clippy::expect_used)]
#[cfg(test)]
mod tests;
