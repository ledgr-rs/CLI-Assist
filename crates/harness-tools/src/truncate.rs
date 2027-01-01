//! Deterministic, UTF-8-safe truncation helpers and ANSI escape stripping.
//!
//! Every tool output passes through these helpers before it enters model
//! context so caps are enforced identically regardless of caller.

pub const READ_DEFAULT_LIMIT: usize = 200;
pub const READ_MAX_LIMIT: usize = 500;
pub const READ_MAX_LINE_CHARS: usize = 2_000;
pub const READ_MAX_BYTES: usize = 24 * 1024;

pub const EDIT_MAX_DIFF_BYTES: usize = 8 * 1024;

pub const SEARCH_DEFAULT_RESULTS: usize = 50;
pub const SEARCH_MAX_RESULTS: usize = 100;
pub const SEARCH_MAX_LINE_CHARS: usize = 200;
pub const SEARCH_MAX_BYTES: usize = 16 * 1024;

pub const SHELL_DEFAULT_TIMEOUT_SECS: u64 = 60;
pub const SHELL_MAX_TIMEOUT_SECS: u64 = 300;
pub const SHELL_MAX_BYTES: usize = 16 * 1024;
pub const SHELL_HEAD_BYTES: usize = 6 * 1024;
pub const SHELL_TAIL_BYTES: usize = 8 * 1024;

/// Largest UTF-8 char-boundary index that is `<= max_bytes`.
fn floor_char_boundary(input: &str, max_bytes: usize) -> usize {
    if max_bytes >= input.len() {
        return input.len();
    }
    let mut index = max_bytes;
    while index > 0 && !input.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// Smallest UTF-8 char-boundary index that is `>= min_bytes`.
fn ceil_char_boundary(input: &str, min_bytes: usize) -> usize {
    if min_bytes >= input.len() {
        return input.len();
    }
    let mut index = min_bytes;
    while index < input.len() && !input.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// Truncates `input` to at most `max_bytes` bytes on a UTF-8 char boundary.
///
/// Returns `(truncated_text, was_truncated)`.
pub fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }
    let end = floor_char_boundary(input, max_bytes);
    (input[..end].to_string(), true)
}

/// Caps a single line at `max_chars` Unicode scalar values and appends
/// `suffix` when truncated.
pub fn truncate_line_chars(line: &str, max_chars: usize, suffix: &str) -> (String, bool) {
    if line.chars().count() <= max_chars {
        return (line.to_string(), false);
    }
    let mut out = String::new();
    for ch in line.chars().take(max_chars) {
        out.push(ch);
    }
    out.push_str(suffix);
    (out, true)
}

/// Removes ANSI CSI (`ESC [ ...`) and OSC (`ESC ] ... BEL` / `ESC \`) escape
/// sequences without requiring extra crates.
pub fn strip_ansi(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                // CSI: ESC [ <parameter/intermediate bytes> <final byte>
                i += 2;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
                continue;
            }
            if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                // OSC: ESC ] ... terminated by BEL or ST (ESC \)
                i += 2;
                while i < bytes.len() {
                    if bytes[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            // Unknown/unterminated ESC sequence: drop the ESC byte only.
            i += 1;
            continue;
        }

        let ch = input[i..]
            .chars()
            .next()
            .expect("index is always on a UTF-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Keeps a UTF-8-safe head and tail and inserts an omission marker in the
/// middle. The returned string is guaranteed to be at most `max_total_bytes`
/// bytes long.
pub fn truncate_head_tail(
    body: &str,
    head_bytes: usize,
    tail_bytes: usize,
    max_total_bytes: usize,
) -> (String, bool) {
    if body.len() <= max_total_bytes {
        return (body.to_string(), false);
    }
    if max_total_bytes == 0 {
        return (String::new(), true);
    }

    let mut head_cap = head_bytes.min(max_total_bytes);
    let mut tail_cap = tail_bytes.min(max_total_bytes.saturating_sub(head_cap));

    loop {
        let head_end = floor_char_boundary(body, head_cap);
        let tail_start = ceil_char_boundary(body, body.len().saturating_sub(tail_cap));
        let omitted = &body[head_end..tail_start];
        let omitted_bytes = omitted.len();
        let omitted_lines = omitted.lines().count();
        let marker = format!("\n... [{omitted_lines} lines / {omitted_bytes} bytes omitted] ...\n");
        let head = &body[..head_end];
        let tail = &body[tail_start..];
        let total = head.len() + marker.len() + tail.len();

        if total <= max_total_bytes {
            return (format!("{head}{marker}{tail}"), true);
        }

        let excess = total - max_total_bytes;
        if tail_cap >= head_cap && tail_cap > 0 {
            tail_cap = tail_cap.saturating_sub(excess.max(1));
        } else if head_cap > 0 {
            head_cap = head_cap.saturating_sub(excess.max(1));
        } else if tail_cap > 0 {
            tail_cap = tail_cap.saturating_sub(excess.max(1));
        } else {
            // The marker alone does not fit in the requested cap.
            let (prefix, _) = truncate_utf8_bytes(&marker, max_total_bytes);
            return (prefix, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_utf8_bytes_respects_multibyte_boundaries() {
        let input = "a—b✓c🚀d";
        for cap in 0..input.len() {
            let (out, truncated) = truncate_utf8_bytes(input, cap);
            assert!(out.len() <= cap);
            assert!(truncated);
            assert!(input.starts_with(&out));
        }
        let (out, truncated) = truncate_utf8_bytes(input, input.len());
        assert_eq!(out, input);
        assert!(!truncated);
    }

    #[test]
    fn truncate_line_chars_handles_multibyte_and_suffix() {
        let line = "—✓🚀abc";
        let (out, truncated) = truncate_line_chars(line, 3, "... [line truncated]");
        assert!(truncated);
        assert_eq!(out, "—✓🚀... [line truncated]");

        let (out, truncated) = truncate_line_chars(line, 20, "... [line truncated]");
        assert!(!truncated);
        assert_eq!(out, line);
    }

    #[test]
    fn strip_ansi_removes_colors_and_osc_sequences() {
        let colored = "\x1b[31mred\x1b[0m \x1b[38;2;1;2;3mrgb\x1b[0m plain";
        assert_eq!(strip_ansi(colored), "red rgb plain");

        let osc = "before \x1b]0;window title\x07 after \x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\ done";
        assert_eq!(strip_ansi(osc), "before  after link done");
    }

    #[test]
    fn truncate_head_tail_keeps_ends_and_reports_omissions() {
        let body = format!("HEAD\n{}\nTAIL", "middle line\n".repeat(100));
        let (out, truncated) = truncate_head_tail(&body, 16, 16, 256);
        assert!(truncated);
        assert!(out.len() <= 256);
        assert!(out.starts_with("HEAD\n"));
        assert!(out.ends_with("TAIL"));
        assert!(out.contains("lines /"));
        assert!(out.contains("bytes omitted"));
    }

    #[test]
    fn truncate_head_tail_is_utf8_safe_for_tiny_caps() {
        let body = "🚀".repeat(100);
        for max in [1usize, 5, 17, 64] {
            let (out, truncated) = truncate_head_tail(&body, 33, 33, max);
            assert!(truncated);
            assert!(out.len() <= max);
            // String is valid UTF-8 by construction.
            assert!(std::str::from_utf8(out.as_bytes()).is_ok());
        }
    }

    #[test]
    fn truncate_head_tail_returns_small_body_unchanged() {
        let body = "short body";
        let (out, truncated) = truncate_head_tail(body, 6, 6, 1024);
        assert!(!truncated);
        assert_eq!(out, body);
    }
}
