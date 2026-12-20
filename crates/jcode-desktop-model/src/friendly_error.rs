//! Short, calm summaries of raw runtime errors.
//!
//! Raw errors from the SDK, bridge and providers name sockets, syscalls and
//! CLI commands. The transcript shows a one-line summary and a Copy button
//! keeps the complete original for bug reports.

/// Longest summary shown inline, in characters.
pub const MAX_SUMMARY_CHARS: usize = 140;

/// A short, human summary of `raw`. Never empty for non-empty input.
pub fn summarize(raw: &str) -> String {
    let message = strip_code_prefix(raw.trim());
    if let Some(upstream) = extract_provider_response(message) {
        let first_line = upstream.lines().next().unwrap_or(&upstream).trim();
        if !first_line.is_empty() {
            return truncate(first_line, MAX_SUMMARY_CHARS);
        }
    }
    if let Some(known) = known_summary(message) {
        return known.to_string();
    }
    truncate(first_sentence(message), MAX_SUMMARY_CHARS)
}

/// Extract the upstream provider error text from multi-line request failures
/// formatted with a `response: ...` line (for example OpenAI-compatible HTTP
/// errors whose JSON payload carries `error.message`).
///
/// The payload after `response:` may be a pretty-printed multi-line JSON
/// object followed by stack-ish noise on later lines, so the whole rest of
/// the message is scanned: the first complete JSON object (brace-depth and
/// string-escape aware) is parsed, and any parse failure falls back to the
/// plain text on the marker line itself.
pub fn extract_provider_response(message: &str) -> Option<String> {
    let (marker_at, marker_len) = ["response:", "Response:"]
        .iter()
        .filter_map(|marker| message.find(marker).map(|at| (at, marker.len())))
        .min_by_key(|(at, _)| *at)?;
    let after_marker = &message[marker_at + marker_len..];
    let trimmed = after_marker.trim_start();
    if let Some(json_text) = first_json_object(trimmed) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(json_text) {
            let extracted = value
                .get("error")
                .and_then(|err| {
                    err.get("message")
                        .and_then(serde_json::Value::as_str)
                        .or_else(|| err.as_str())
                })
                .or_else(|| value.get("message").and_then(serde_json::Value::as_str))
                .or_else(|| value.get("detail").and_then(serde_json::Value::as_str))
                .map(str::trim)
                .filter(|text| !text.is_empty());
            if let Some(extracted) = extracted {
                return Some(extracted.to_owned());
            }
        }
    }
    // Fallback: the non-empty text on the marker line itself.
    let line_rest = after_marker.lines().next().unwrap_or("").trim();
    (!matches!(line_rest, "" | "{" | "{}" | "[]")).then(|| line_rest.to_owned())
}

/// The first complete `{...}` object at the start of `text`, honouring
/// nested braces and backslash escapes inside strings. Returns `None` when
/// `text` does not start with `{` or the object never closes.
fn first_json_object(text: &str) -> Option<&str> {
    if !text.starts_with('{') {
        return None;
    }
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    for (index, ch) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(&text[..index + ch.len_utf8()]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Whether the summary drops information that Copy should preserve.
pub fn summary_hides_details(raw: &str) -> bool {
    summarize(raw).trim_end_matches('.') != raw.trim().trim_end_matches('.')
}

fn known_summary(message: &str) -> Option<&'static str> {
    let lower = message.to_ascii_lowercase();
    let has = |terms: &[&str]| terms.iter().any(|term| lower.contains(term));
    let runtime = has(&[
        "harness",
        "jcode-api",
        "jcode.sock",
        ".sock",
        "runtime",
        "bridge",
    ]);
    if has(&[
        "refuses connections",
        "connection refused",
        "refused the connection",
    ]) && runtime
    {
        Some("Can't reach the Jcode runtime.")
    } else if has(&[
        "no harness api socket",
        "harness is not running",
        "harness not running",
    ]) {
        Some("The Jcode runtime isn't running.")
    } else if runtime && has(&["permission denied"]) {
        Some("Can't access the Jcode runtime. It may belong to another user.")
    } else if has(&[
        "socket closed",
        "connection closed",
        "connection reset",
        "broken pipe",
        "unexpected eof",
    ]) {
        Some("Lost connection to the Jcode runtime.")
    } else if has(&["timed out", "timeout"]) {
        Some("The request timed out.")
    } else {
        None
    }
}

/// Drops a leading machine code such as `connect_failed: `.
fn strip_code_prefix(message: &str) -> &str {
    match message.split_once(": ") {
        Some((code, rest))
            if !code.is_empty()
                && !rest.is_empty()
                && code
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') =>
        {
            rest
        }
        _ => message,
    }
}

fn first_sentence(message: &str) -> &str {
    let bytes = message.as_bytes();
    for (index, char) in message.char_indices() {
        if matches!(char, '.' | '!' | '?')
            && bytes
                .get(index + 1)
                .is_none_or(|next| next.is_ascii_whitespace())
            && index + 1 >= 12
        {
            return &message[..=index];
        }
        if char == '\n' && index > 0 {
            return message[..index].trim_end();
        }
    }
    message
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max - 1).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head);
    format!("{}…", cut.trim_end_matches([',', ';', ':', ' ']))
}

#[cfg(test)]
mod tests {
    use super::*;

    const STALE: &str = "connect_failed: /run/user/1000/jcode-api.sock exists but refuses connections: a previous harness left a stale socket behind. Remove it and start the harness again.";

    #[test]
    fn stale_socket_becomes_one_short_line() {
        assert_eq!(summarize(STALE), "Can't reach the Jcode runtime.");
        assert!(summary_hides_details(STALE));
    }

    #[test]
    fn missing_socket_and_closed_connections_are_named_plainly() {
        assert_eq!(
            summarize(
                "connect_failed: no harness API socket at /x.sock: the jcode harness is not running."
            ),
            "The Jcode runtime isn't running."
        );
        assert_eq!(
            summarize("Socket closed"),
            "Lost connection to the Jcode runtime."
        );
        assert_eq!(
            summarize(
                "connect_failed: harness refused the connection at /run/user/1000/jcode-api.sock. It may be restarting or stopped."
            ),
            "Can't reach the Jcode runtime."
        );
        assert_eq!(
            summarize("connect_failed: harness not running (no socket at /x.sock)."),
            "The Jcode runtime isn't running."
        );
    }

    #[test]
    fn unknown_errors_keep_their_first_sentence() {
        assert_eq!(
            summarize("I/O failure: read only"),
            "I/O failure: read only"
        );
        assert!(!summary_hides_details("I/O failure: read only"));
        assert_eq!(
            summarize("Disk is full. Free some space and try again."),
            "Disk is full."
        );
        assert_eq!(summarize("first line\nsecond line"), "first line");
    }

    #[test]
    fn long_errors_are_truncated_on_a_word() {
        let long = "word ".repeat(80);
        let summary = summarize(&long);
        assert!(summary.chars().count() <= MAX_SUMMARY_CHARS);
        assert!(summary.ends_with("word…"));
    }

    #[test]
    fn version_numbers_and_paths_do_not_end_a_sentence() {
        assert_eq!(
            summarize("Failed to load v1.2.3 config at ~/.jcode/config.toml"),
            "Failed to load v1.2.3 config at ~/.jcode/config.toml"
        );
    }

    #[test]
    fn provider_json_error_message_is_extracted_from_multiline_failure() {
        let raw = concat!(
            "OpenAI-compatible chat request failed\n",
            "  endpoint: http://127.0.0.1:3425/v1/chat/completions\n",
            "  model: openminds/gpt-6.1-sol\n",
            "  auth: inline api_key\n",
            "  status: 400 Bad Request\n",
            "  response: {\"error\":{\"code\":\"invalid_request_error\",\"message\":\"openminds: 今日暂不支持发送图片，请用文字描述后重试。 (HTTP 400, invalid_request_error)\",\"type\":\"invalid_request_error\"}}\n",
            "Local endpoint hint: make sure the server is running, the selected model is loaded."
        );
        assert_eq!(
            summarize(raw),
            "openminds: 今日暂不支持发送图片，请用文字描述后重试。 (HTTP 400, invalid_request_error)"
        );
        assert!(summary_hides_details(raw));
        assert_eq!(
            summarize(
                "OpenAI-compatible chat request failed\n  status: 401 Unauthorized\n  response: {}"
            ),
            "OpenAI-compatible chat request failed"
        );
    }

    #[test]
    fn pretty_printed_multiline_json_error_is_extracted() {
        let raw = concat!(
            "chat request failed\n",
            "  response: {\n",
            "    \"error\": {\n",
            "      \"message\": \"quota exhausted for today\",\n",
            "      \"code\": 429\n",
            "    }\n",
            "  }"
        );
        assert_eq!(
            extract_provider_response(raw).as_deref(),
            Some("quota exhausted for today")
        );
        assert_eq!(summarize(raw), "quota exhausted for today");
    }

    #[test]
    fn nested_braces_and_escaped_quotes_do_not_end_json_early() {
        let raw = "failed\n  Response: {\"error\":{\"message\":\"bad \\\"input\\\" {nested} here\",\"detail\":{\"a\":{\"b\":1}}}} trailing";
        assert_eq!(
            extract_provider_response(raw).as_deref(),
            Some("bad \"input\" {nested} here")
        );
    }

    #[test]
    fn json_followed_by_stack_noise_still_extracts_first_object() {
        let raw = concat!(
            "failed\n",
            "  response: {\"message\":\"early stop\",\"error\":{\"message\":\"the real cause\"}}\n",
            "    at provider::send (provider.rs:42)\n",
            "    at panel::apply (panel.rs:7)"
        );
        assert_eq!(
            extract_provider_response(raw).as_deref(),
            Some("the real cause")
        );
    }

    #[test]
    fn plain_single_line_response_falls_back_without_json() {
        assert_eq!(
            extract_provider_response("failed\n  response: service unavailable, retry later")
                .as_deref(),
            Some("service unavailable, retry later")
        );
        // A malformed JSON body also falls back to its marker line.
        assert_eq!(
            extract_provider_response("failed\n  response: {not json").as_deref(),
            Some("{not json")
        );
        assert_eq!(extract_provider_response("failed\n  response: {}"), None);
        assert_eq!(extract_provider_response("no marker here"), None);
    }
}
