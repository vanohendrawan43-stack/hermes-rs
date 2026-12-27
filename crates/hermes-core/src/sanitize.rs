//! Reasoning/thinking block scrubber, leaked XML stripper, and malformed
//! tool-call JSON repair mirrored 1:1 from `agent/think_scrubber.py` and
//! `agent/message_sanitization.py`.

use std::sync::LazyLock;

use regex::Regex;

/// Canonical reasoning tag names (`agent/think_scrubber.py::THINK_TAG_NAMES`).
pub const THINK_TAG_NAMES: &[&str] = &[
    "think",
    "thinking",
    "reasoning",
    "thought",
    "reasoning_scratchpad",
    "思考",
    "反思",
    "推理",
    "推敲",
    "mm:think",
];

static THINK_BLOCK_RE: LazyLock<Regex> = LazyLock::new(|| {
    let alts = THINK_TAG_NAMES
        .iter()
        .map(|n| regex::escape(n))
        .collect::<Vec<_>>()
        .join("|");
    // Note: Rust regex doesn't support backreferences, so we build per-tag alternatives.
    let pairs = THINK_TAG_NAMES
        .iter()
        .map(|n| {
            let esc = regex::escape(n);
            format!(r"<{esc}>[\s\S]*?</{esc}>")
        })
        .collect::<Vec<_>>()
        .join("|");
    let pattern = format!(r"(?i)(?:{pairs})|(?:</(?:{alts})>[ \t\r\n]*)");
    #[allow(clippy::expect_used)]
    Regex::new(&pattern).expect("valid THINK_BLOCK_RE")
});

static LEAKED_XML_TOOL_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(
        r"(?is)<(?:tool_call|function_calls|invoke)>[\s\S]*?</(?:tool_call|function_calls|invoke)>",
    )
    .expect("valid LEAKED_XML_TOOL_RE")
});

/// Strip all closed `<think>`/`<thinking>`/`<reasoning>`/CJK reasoning blocks and
/// orphan close tags from a complete assistant string.
pub fn strip_think_blocks(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    THINK_BLOCK_RE.replace_all(text, "").into_owned()
}

/// Strip leaked XML tool-call blocks (`<tool_call>`, `<function_calls>`, `<invoke>`).
pub fn strip_leaked_xml_tools(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    LEAKED_XML_TOOL_RE.replace_all(text, "").into_owned()
}

/// Stateful streaming scrubber holding partial tags across delta boundaries.
/// Mirrors `agent/think_scrubber.py::StreamingThinkScrubber`.
#[derive(Debug, Clone)]
pub struct StreamingThinkScrubber {
    in_block: bool,
    buf: String,
    last_emitted_ended_newline: bool,
    open_tags: Vec<String>,
    close_tags: Vec<String>,
    all_tags: Vec<String>,
    pub last_hidden: String,
}

impl Default for StreamingThinkScrubber {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamingThinkScrubber {
    pub fn new() -> Self {
        let open_tags: Vec<String> = THINK_TAG_NAMES.iter().map(|n| format!("<{n}>")).collect();
        let close_tags: Vec<String> = THINK_TAG_NAMES.iter().map(|n| format!("</{n}>")).collect();
        let mut all_tags = open_tags.clone();
        all_tags.extend(close_tags.clone());
        Self {
            in_block: false,
            buf: String::new(),
            last_emitted_ended_newline: true,
            open_tags,
            close_tags,
            all_tags,
            last_hidden: String::new(),
        }
    }

    pub fn reset(&mut self) {
        self.in_block = false;
        self.buf.clear();
        self.last_emitted_ended_newline = true;
        self.last_hidden.clear();
    }

    /// Feed one streamed delta and return the visible scrubbed prose.
    pub fn feed(&mut self, delta: &str) -> String {
        self.last_hidden.clear();
        if delta.is_empty() {
            return String::new();
        }
        let mut buf = std::mem::take(&mut self.buf);
        buf.push_str(delta);

        let mut out = String::new();
        let mut hidden = String::new();

        while !buf.is_empty() {
            if self.in_block {
                if let Some((idx, len)) = find_first_tag(&buf, &self.close_tags) {
                    hidden.push_str(&buf[..idx]);
                    buf = buf[idx + len..].to_owned();
                    self.in_block = false;
                    continue;
                } else {
                    let held = max_partial_suffix(&buf, &self.close_tags);
                    let split = buf.len() - held;
                    hidden.push_str(&buf[..split]);
                    self.buf = buf[split..].to_owned();
                    break;
                }
            }

            // Priority 1: closed <tag>...</tag> pair anywhere
            let pair = find_earliest_closed_pair(&buf, &self.open_tags, &self.close_tags);
            // Priority 2: open tag at a block boundary
            let open_at_boundary =
                find_open_at_boundary(&buf, &self.open_tags, &out, self.last_emitted_ended_newline);

            if let Some((p_start, p_end, inner_start, inner_end)) = pair
                && open_at_boundary.is_none_or(|(o_idx, _)| p_start <= o_idx)
            {
                self.emit(&mut out, &buf[..p_start]);
                hidden.push_str(&buf[inner_start..inner_end]);
                buf = buf[p_end..].to_owned();
                continue;
            }
            if let Some((o_idx, o_len)) = open_at_boundary {
                self.emit(&mut out, &buf[..o_idx]);
                self.in_block = true;
                buf = buf[o_idx + o_len..].to_owned();
                continue;
            }

            let held = max_partial_suffix(&buf, &self.all_tags);
            let split = buf.len() - held;
            self.emit(&mut out, &buf[..split]);
            self.buf = buf[split..].to_owned();
            break;
        }

        self.last_hidden = hidden;
        out
    }

    /// End-of-stream flush: discards held-back text if inside an unterminated thinking block.
    pub fn flush(&mut self) -> String {
        let tail = if self.in_block {
            String::new()
        } else {
            std::mem::take(&mut self.buf)
        };
        self.buf.clear();
        self.in_block = false;
        self.last_emitted_ended_newline = true;
        if tail.is_empty() {
            String::new()
        } else {
            strip_think_blocks(&tail)
        }
    }

    fn emit(&mut self, out: &mut String, text: &str) {
        if !text.is_empty() {
            out.push_str(text);
            self.last_emitted_ended_newline = text.ends_with('\n');
        }
    }
}

fn find_first_tag(buf: &str, tags: &[String]) -> Option<(usize, usize)> {
    // Use `to_ascii_lowercase` so byte lengths & UTF-8 char boundaries stay 1:1 identical with `buf`.
    let lower = buf.to_ascii_lowercase();
    tags.iter()
        .filter_map(|tag| lower.find(tag.as_str()).map(|idx| (idx, tag.len())))
        .min_by_key(|(idx, _)| *idx)
}

fn find_earliest_closed_pair(
    buf: &str,
    open_tags: &[String],
    close_tags: &[String],
) -> Option<(usize, usize, usize, usize)> {
    let lower = buf.to_ascii_lowercase();
    let mut best: Option<(usize, usize, usize, usize)> = None;
    for (open, close) in open_tags.iter().zip(close_tags.iter()) {
        if let Some(o_idx) = lower.find(open.as_str()) {
            let after_open = o_idx + open.len();
            if let Some(rel_c) = lower[after_open..].find(close.as_str()) {
                let c_idx = after_open + rel_c;
                let end = c_idx + close.len();
                if best.is_none_or(|(b_start, _, _, _)| o_idx < b_start) {
                    best = Some((o_idx, end, after_open, c_idx));
                }
            }
        }
    }
    best
}

fn find_open_at_boundary(
    buf: &str,
    open_tags: &[String],
    out_so_far: &str,
    last_emitted_ended_newline: bool,
) -> Option<(usize, usize)> {
    let (idx, len) = find_first_tag(buf, open_tags)?;
    let prefix = &buf[..idx];
    let at_boundary = if prefix.contains('\n') {
        prefix
            .rsplit_once('\n')
            .is_some_and(|(_, tail)| tail.trim().is_empty())
    } else if !out_so_far.is_empty() {
        out_so_far.ends_with('\n') && prefix.trim().is_empty()
    } else {
        last_emitted_ended_newline && prefix.trim().is_empty()
    };
    if at_boundary { Some((idx, len)) } else { None }
}

fn max_partial_suffix(buf: &str, tags: &[String]) -> usize {
    let lower = buf.to_ascii_lowercase();
    let mut max_held = 0usize;
    for tag in tags {
        let max_k = tag.len().saturating_sub(1).min(lower.len());
        for k in (1..=max_k).rev() {
            if lower.is_char_boundary(lower.len() - k)
                && tag.is_char_boundary(k)
                && lower.ends_with(&tag[..k])
            {
                max_held = max_held.max(k);
                break;
            }
        }
    }
    max_held
}

/// Repair common malformed JSON tool-call argument strings emitted by LLMs
/// (trailing commas, missing closing braces, empty string -> `{}`).
pub fn repair_tool_call_arguments(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "{}".to_string();
    }
    if serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
        return trimmed.to_owned();
    }

    // Strip trailing commas before `}` or `]`
    #[allow(clippy::expect_used)]
    static TRAILING_COMMA_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r",(\s*[}\]])").expect("valid trailing comma regex"));
    let mut candidate = TRAILING_COMMA_RE.replace_all(trimmed, "$1").into_owned();

    // Balance missing closing `}` / `]`
    let mut open_braces = 0i32;
    let mut open_brackets = 0i32;
    let mut in_str = false;
    let mut escaped = false;
    for ch in candidate.chars() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
        } else {
            match ch {
                '"' => in_str = true,
                '{' => open_braces += 1,
                '}' => open_braces -= 1,
                '[' => open_brackets += 1,
                ']' => open_brackets -= 1,
                _ => {}
            }
        }
    }
    if in_str {
        candidate.push('"');
    }
    for _ in 0..open_brackets.max(0) {
        candidate.push(']');
    }
    for _ in 0..open_braces.max(0) {
        candidate.push('}');
    }

    if serde_json::from_str::<serde_json::Value>(&candidate).is_ok() {
        candidate
    } else {
        trimmed.to_owned()
    }
}
