//! Markdown-aware message chunking mirrored 1:1 from
//! `./reference/hermes-agent/gateway/platforms/base_chunking.py` and `helpers.py`.
//!
//! - Supports custom length units (`char_len` or `utf16_len` for Telegram)
//! - Closes and reopens fenced code blocks with the same language tag
//! - Retreats splits out of inline code spans (unpaired backticks) and open Markdown links
//! - Keeps pipe tables whole when they fit, or splits between rows repeating header + separator
//! - Appends ` (1/N)` indicators on multi-chunk outputs

/// Count Unicode scalar values (default length unit).
pub fn char_len(s: &str) -> usize {
    s.chars().count()
}

/// Count UTF-16 code units (Telegram's message length unit).
pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Convert a custom unit budget (`len_fn`) into the largest valid UTF-8 byte boundary in `s`
/// whose measured length is `<= budget`.
fn unit_budget_to_byte_offset(s: &str, budget: usize, len_fn: fn(&str) -> usize) -> usize {
    let mut last_ok = 0usize;
    for (idx, ch) in s.char_indices() {
        let end = idx + ch.len_utf8();
        if len_fn(&s[..end]) > budget {
            break;
        }
        last_ok = end;
    }
    last_ok
}

/// Walk `text` tracking fenced code block state (` ```lang `).
pub fn fence_state_after(text: &str, mut in_code: bool, initial_lang: &str) -> (bool, String) {
    let mut lang = initial_lang.to_string();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(after) = trimmed.strip_prefix("```") {
            if !in_code {
                in_code = true;
                lang = after.trim().to_string();
            } else if after.trim().is_empty() {
                in_code = false;
                lang.clear();
            }
        }
    }
    (in_code, lang)
}

/// True if `line` looks like a GFM pipe table row (`| a | b |`).
pub fn is_table_row(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('|') && t.ends_with('|') && t.len() >= 3
}

/// True if `line` is a GFM table separator row (`|---|---|`).
pub fn is_table_separator(line: &str) -> bool {
    if !is_table_row(line) {
        return false;
    }
    let inner = line.trim().trim_matches('|');
    !inner.is_empty()
        && inner.split('|').all(|cell| {
            let c = cell.trim();
            !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':') && c.contains('-')
        })
}

/// Byte offset of `[` opening an unclosed Markdown link at the end of `text`, else `None`.
pub fn open_link_bracket(text: &str) -> Option<usize> {
    if !text.contains('[') {
        return None;
    }
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut open_at: Option<usize> = None;
    let mut in_dest = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 2;
            continue;
        }
        if in_dest {
            if b == b')' {
                in_dest = false;
                open_at = None;
            }
        } else if b == b'[' {
            if open_at.is_none() {
                open_at = Some(i);
            }
        } else if b == b']' {
            if open_at.is_some() && bytes.get(i + 1) == Some(&b'(') {
                in_dest = true;
                i += 1;
            } else {
                open_at = None;
            }
        }
        i += 1;
    }
    open_at
}

fn count_unescaped_backticks(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut count = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            count += 1;
        }
        i += 1;
    }
    count
}

fn last_unescaped_backtick(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        if bytes[i] == b'`' {
            let mut bs = 0usize;
            let mut j = i;
            while j > 0 && bytes[j - 1] == b'\\' {
                bs += 1;
                j -= 1;
            }
            if bs.is_multiple_of(2) {
                return Some(i);
            }
        }
    }
    None
}

/// If `split_at` lands in the middle of a pipe table row, back up to the start of that row.
fn table_row_start(text: &str, split_at: usize) -> usize {
    let before = &text[..split_at];
    let line_start = before.rfind('\n').map(|p| p + 1).unwrap_or(0);
    let rest_end = text[line_start..]
        .find('\n')
        .map(|off| line_start + off)
        .unwrap_or(text.len());
    let full_line = &text[line_start..rest_end];
    if is_table_row(full_line) && line_start > 0 && line_start < split_at {
        line_start
    } else {
        split_at
    }
}

/// If a pipe table starts before `split_at` and continues after it, roll back to before the table
/// header if the entire table fits in a fresh chunk.
fn table_rollback_point(text: &str, split_at: usize, fits_chunk: impl Fn(&str) -> bool) -> usize {
    let before = &text[..split_at];
    let after = &text[split_at..];
    let next_line = after.lines().next().unwrap_or("");
    if !is_table_row(next_line) {
        return split_at;
    }
    // Find start of contiguous table block ending at `split_at`.
    let mut table_start = split_at;
    let mut cursor = split_at;
    for line in before.rsplit('\n') {
        let line_len = line.len();
        if line.is_empty() && cursor == split_at {
            cursor = cursor.saturating_sub(1);
            continue;
        }
        if is_table_row(line) {
            table_start = cursor.saturating_sub(line_len);
            cursor = table_start.saturating_sub(1);
        } else {
            break;
        }
    }
    if table_start == 0 || table_start >= split_at {
        return split_at;
    }
    // Find end of table in `text`.
    let mut table_end = split_at;
    for line in after.split_inclusive('\n') {
        if is_table_row(line.trim_end_matches(&['\r', '\n'][..])) {
            table_end += line.len();
        } else {
            break;
        }
    }
    let whole_table = &text[table_start..table_end];
    if fits_chunk(whole_table) {
        table_start
    } else {
        split_at
    }
}

/// Extract `header\nseparator` to repeat on the next chunk when a pipe table splits across chunks.
fn table_header_to_repeat(
    chunk: &str,
    remaining: &str,
    header_limit: usize,
    len_fn: fn(&str) -> usize,
) -> Option<String> {
    let next_line = remaining.lines().next().unwrap_or("");
    if !is_table_row(next_line) {
        return None;
    }
    let lines: Vec<&str> = chunk.lines().collect();
    if lines.len() < 2 {
        return None;
    }
    // Walk backward through contiguous table rows at the end of `chunk` to find the header+sep pair.
    let mut i = lines.len();
    while i > 0 && is_table_row(lines[i - 1]) {
        i -= 1;
    }
    if i + 1 < lines.len() && is_table_row(lines[i]) && is_table_separator(lines[i + 1]) {
        let header = format!("{}\n{}", lines[i], lines[i + 1]);
        if len_fn(&header) <= header_limit {
            return Some(header);
        }
    }
    None
}

/// Split `content` into Markdown-safe chunks of at most `max_length` units measured by `len_fn`.
pub fn chunk_markdown_message(
    content: &str,
    max_length: usize,
    len_fn: fn(&str) -> usize,
) -> Vec<String> {
    if len_fn(content) <= max_length {
        return vec![content.to_string()];
    }

    const INDICATOR_RESERVE: usize = 12;
    const FENCE_CLOSE: &str = "\n```";

    let mut chunks: Vec<String> = Vec::new();
    let mut remaining = content;
    let mut carry_lang: Option<String> = None;
    let mut carry_header: Option<String> = None;

    while !remaining.is_empty() {
        let prefix = if let Some(ref lang) = carry_lang {
            format!("```{lang}\n")
        } else if let Some(ref hdr) = carry_header {
            format!("{hdr}\n")
        } else {
            String::new()
        };

        let overhead = INDICATOR_RESERVE + len_fn(&prefix) + len_fn(FENCE_CLOSE);
        let headroom = if max_length > overhead {
            max_length - overhead
        } else {
            (max_length / 2).max(1)
        };

        if len_fn(&prefix) + len_fn(remaining) <= max_length.saturating_sub(INDICATOR_RESERVE) {
            let mut final_chunk = format!("{prefix}{remaining}");
            if let Some(ref lang) = carry_lang
                && fence_state_after(remaining, true, lang).0
            {
                final_chunk.push_str(FENCE_CLOSE);
            }
            chunks.push(final_chunk);
            break;
        }

        let byte_limit = unit_budget_to_byte_offset(remaining, headroom, len_fn);
        let byte_limit = if byte_limit == 0 {
            remaining
                .chars()
                .next()
                .map(char::len_utf8)
                .unwrap_or(remaining.len())
        } else {
            byte_limit
        };

        let region = &remaining[..byte_limit];
        let mut split_at = region.rfind('\n').unwrap_or(0);
        if split_at < byte_limit / 2 {
            split_at = region.rfind(' ').unwrap_or(0);
        }
        if split_at < 1 {
            split_at = byte_limit;
        }

        // Fixed-point retreat out of inline code spans and open Markdown links.
        loop {
            let candidate = &remaining[..split_at];
            let mut moved = false;

            if count_unescaped_backticks(candidate) % 2 == 1
                && let Some(last_bt) = last_unescaped_backtick(candidate)
                && last_bt > 0
            {
                let before_bt = &candidate[..last_bt];
                let safe = before_bt
                    .rfind(' ')
                    .into_iter()
                    .chain(before_bt.rfind('\n'))
                    .max()
                    .unwrap_or(0);
                if safe > byte_limit / 4 {
                    split_at = safe;
                    moved = true;
                }
            }

            let candidate2 = &remaining[..split_at];
            if let Some(lb) = open_link_bracket(candidate2)
                && lb > 0
            {
                let before_lb = &candidate2[..lb];
                let safe = before_lb
                    .rfind(' ')
                    .into_iter()
                    .chain(before_lb.rfind('\n'))
                    .max()
                    .unwrap_or(0);
                if safe > byte_limit / 4 {
                    split_at = safe;
                    moved = true;
                }
            }

            if !moved {
                break;
            }
        }

        // Pipe table guard (only outside fenced code blocks).
        let in_fence_now = fence_state_after(
            &remaining[..split_at],
            carry_lang.is_some(),
            carry_lang.as_deref().unwrap_or(""),
        )
        .0;
        if !in_fence_now {
            split_at = table_row_start(remaining, split_at);
            let fit_budget = max_length.saturating_sub(INDICATOR_RESERVE);
            split_at = table_rollback_point(remaining, split_at, |t| len_fn(t) <= fit_budget);
            if split_at == 0 {
                split_at = byte_limit;
            }
        }

        let chunk_body = &remaining[..split_at];
        let rest = &remaining[split_at..];
        let next_remaining = rest.trim_start();
        let full_chunk = format!("{prefix}{chunk_body}");

        let (still_in_code, lang) = fence_state_after(
            chunk_body,
            carry_lang.is_some(),
            carry_lang.as_deref().unwrap_or(""),
        );
        carry_lang = if still_in_code { Some(lang) } else { None };

        let boundary = &rest[..rest.len() - next_remaining.len()];
        let breaks = boundary.matches('\n').count() + usize::from(chunk_body.ends_with('\n'));
        carry_header = if still_in_code || breaks > 1 {
            None
        } else {
            table_header_to_repeat(
                &full_chunk,
                next_remaining,
                (max_length / 4).max(32),
                len_fn,
            )
        };

        if still_in_code {
            chunks.push(format!("{full_chunk}{FENCE_CLOSE}"));
        } else {
            chunks.push(full_chunk);
        }

        remaining = next_remaining;
    }

    if chunks.len() > 1 {
        let total = chunks.len();
        chunks = chunks
            .into_iter()
            .enumerate()
            .map(|(i, c)| format!("{c} ({}/{total})", i + 1))
            .collect();
    }
    chunks
}
