//! Strip large blobs and truncate tool results at UTF-8 boundaries.

use std::fmt::Write;

/// Tag that starts a base64 data URI.
const BASE64_TAG: &str = "data:";
/// Marker between MIME type and base64 payload.
const BASE64_MARKER: &str = ";base64,";
/// Minimum length of a blob payload (base64 or hex) to be worth stripping.
const BLOB_MIN_LEN: usize = 200;

fn is_base64_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'='
}

/// Strip base64 data-URI blobs (e.g. `data:image/png;base64,AAAA...`) and
/// replace them with a short placeholder. Only targets payloads >= 200 chars.
fn strip_base64_blobs(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find(BASE64_TAG) {
        result.push_str(&rest[..start]);
        let after_tag = &rest[start + BASE64_TAG.len()..];

        // If the entire suffix has no marker, searching after every later
        // "data:" would rescan the same input quadratically.
        let Some(marker_pos) = after_tag.find(BASE64_MARKER) else {
            result.push_str(&rest[start..]);
            return result;
        };
        let mime_part = &after_tag[..marker_pos];
        let payload_start = marker_pos + BASE64_MARKER.len();
        let payload = &after_tag[payload_start..];
        let payload_len = payload.bytes().take_while(|b| is_base64_byte(*b)).count();

        if payload_len >= BLOB_MIN_LEN {
            let total_uri_len = BASE64_TAG.len() + payload_start + payload_len;
            // Provide a descriptive message based on MIME type
            if mime_part.starts_with("image/") {
                result.push_str("[screenshot captured and displayed in UI]");
            } else {
                let _ = write!(result, "[{mime_part} data removed — {total_uri_len} bytes]");
            }
            rest = &rest[start + total_uri_len..];
            continue;
        }

        // All labels before this marker share the same short payload.
        // Advance past the marker once, preserving the original bytes.
        result.push_str(&rest[start..start + BASE64_TAG.len() + payload_start]);
        rest = payload;
    }
    result.push_str(rest);
    result
}

/// Strip long hex sequences (>= 200 hex chars) that look like binary dumps.
fn strip_hex_blobs(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();

    while let Some(&(start, ch)) = chars.peek() {
        if ch.is_ascii_hexdigit() {
            let mut end = start;
            while let Some(&(i, c)) = chars.peek() {
                if c.is_ascii_hexdigit() {
                    end = i + c.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            let run = end - start;
            if run >= BLOB_MIN_LEN {
                let _ = write!(result, "[hex data removed — {run} chars]");
            } else {
                result.push_str(&input[start..end]);
            }
        } else {
            result.push(ch);
            chars.next();
        }
    }
    result
}

/// Sanitize a tool result string before feeding it to the LLM.
///
/// 1. Strips base64 data URIs (>= 200 char payloads).
/// 2. Strips long hex sequences (>= 200 hex chars).
/// 3. Truncates the result to `max_bytes` (at a char boundary), appending a
///    truncation marker.
#[must_use]
pub fn sanitize_tool_result(input: &str, max_bytes: usize) -> String {
    let mut result = strip_base64_blobs(input);
    result = strip_hex_blobs(&result);

    if result.len() <= max_bytes {
        return result;
    }

    let original_len = result.len();
    let mut end = max_bytes;
    while end > 0 && !result.is_char_boundary(end) {
        end -= 1;
    }
    result.truncate(end);
    let _ = write!(result, "\n\n[truncated — {original_len} bytes total]");
    result
}
