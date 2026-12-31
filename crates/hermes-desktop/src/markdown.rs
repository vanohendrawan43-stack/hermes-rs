//! Pure-Rust Markdown block & inline parser (headless-safe) + native `egui` renderer
//! with selectable text, tables, and fenced code blocks with one-click Copy.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineSpan {
    Plain(String),
    Bold(String),
    Italic(String),
    Code(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownBlock {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph(Vec<InlineSpan>),
    BulletList(Vec<Vec<InlineSpan>>),
    NumberedList(Vec<Vec<InlineSpan>>),
    CodeBlock {
        lang: String,
        code: String,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
}

/// Parse inline bold (`**...**`), italic (`*...*`), and inline code (`` `...` ``).
pub fn parse_inline(line: &str) -> Vec<InlineSpan> {
    let mut spans = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0usize;
    let mut buf = String::new();

    let flush_buf = |buf: &mut String, spans: &mut Vec<InlineSpan>| {
        if !buf.is_empty() {
            spans.push(InlineSpan::Plain(std::mem::take(buf)));
        }
    };

    while i < chars.len() {
        // Inline code: `...`
        if chars[i] == '`'
            && let Some(end) = chars[i + 1..].iter().position(|&c| c == '`')
        {
            flush_buf(&mut buf, &mut spans);
            let inner: String = chars[i + 1..i + 1 + end].iter().collect();
            spans.push(InlineSpan::Code(inner));
            i += end + 2;
            continue;
        }
        // Bold: **...**
        if i + 1 < chars.len()
            && chars[i] == '*'
            && chars[i + 1] == '*'
            && let Some(end) = (i + 2..chars.len().saturating_sub(1))
                .find(|&k| chars[k] == '*' && chars[k + 1] == '*')
        {
            flush_buf(&mut buf, &mut spans);
            let inner: String = chars[i + 2..end].iter().collect();
            spans.push(InlineSpan::Bold(inner));
            i = end + 2;
            continue;
        }
        // Italic: *...*
        if chars[i] == '*'
            && (i + 1 < chars.len() && chars[i + 1] != ' ')
            && let Some(end) = chars[i + 1..].iter().position(|&c| c == '*')
        {
            flush_buf(&mut buf, &mut spans);
            let inner: String = chars[i + 1..i + 1 + end].iter().collect();
            spans.push(InlineSpan::Italic(inner));
            i += end + 2;
            continue;
        }
        buf.push(chars[i]);
        i += 1;
    }
    flush_buf(&mut buf, &mut spans);
    if spans.is_empty() {
        spans.push(InlineSpan::Plain(String::new()));
    }
    spans
}

fn is_table_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('|') && t.ends_with('|') && t.len() >= 3
}

fn split_table_cells(line: &str) -> Vec<String> {
    let t = line.trim();
    let inner = t.strip_prefix('|').unwrap_or(t);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    inner.split('|').map(|c| c.trim().to_string()).collect()
}

fn is_table_separator(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|c| {
            let trimmed = c.trim();
            !trimmed.is_empty() && trimmed.chars().all(|ch| matches!(ch, '-' | ':' | ' '))
        })
}

/// Parse a Markdown document into structured blocks (panic-free on arbitrary UTF-8).
pub fn parse_markdown(raw: &str) -> Vec<MarkdownBlock> {
    let mut blocks = Vec::new();
    let lines: Vec<&str> = raw.lines().collect();
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block ```lang ... ```
        if let Some(rest) = trimmed.strip_prefix("```") {
            let lang = rest.trim().to_string();
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() {
                if lines[i].trim().starts_with("```") {
                    i += 1;
                    break;
                }
                code_lines.push(lines[i]);
                i += 1;
            }
            blocks.push(MarkdownBlock::CodeBlock {
                lang: if lang.is_empty() {
                    "text".to_string()
                } else {
                    lang
                },
                code: code_lines.join("\n"),
            });
            continue;
        }

        // Headings ### / ## / #
        if let Some(h3) = trimmed.strip_prefix("### ") {
            blocks.push(MarkdownBlock::Heading {
                level: 3,
                text: h3.trim().to_string(),
            });
            i += 1;
            continue;
        }
        if let Some(h2) = trimmed.strip_prefix("## ") {
            blocks.push(MarkdownBlock::Heading {
                level: 2,
                text: h2.trim().to_string(),
            });
            i += 1;
            continue;
        }
        if let Some(h1) = trimmed.strip_prefix("# ") {
            blocks.push(MarkdownBlock::Heading {
                level: 1,
                text: h1.trim().to_string(),
            });
            i += 1;
            continue;
        }

        // Markdown Table
        if is_table_line(trimmed) {
            let headers = split_table_cells(trimmed);
            i += 1;
            let mut rows = Vec::new();
            while i < lines.len() && is_table_line(lines[i]) {
                let cells = split_table_cells(lines[i]);
                if !is_table_separator(&cells) {
                    rows.push(cells);
                }
                i += 1;
            }
            blocks.push(MarkdownBlock::Table { headers, rows });
            continue;
        }

        // Bullet list
        if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
            let mut items = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
                    items.push(parse_inline(item));
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MarkdownBlock::BulletList(items));
            continue;
        }

        // Numbered list (e.g. `1. foo`)
        if is_numbered_item(trimmed).is_some() {
            let mut items = Vec::new();
            while i < lines.len() {
                if let Some(item) = is_numbered_item(lines[i].trim()) {
                    items.push(parse_inline(item));
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MarkdownBlock::NumberedList(items));
            continue;
        }

        // Regular paragraph (merge consecutive plain lines)
        let mut para = Vec::new();
        while i < lines.len() {
            let t = lines[i].trim();
            if t.is_empty()
                || t.starts_with("```")
                || t.starts_with("# ")
                || t.starts_with("## ")
                || t.starts_with("### ")
                || t.starts_with("- ")
                || t.starts_with("* ")
                || is_table_line(t)
                || is_numbered_item(t).is_some()
            {
                break;
            }
            para.push(t);
            i += 1;
        }
        blocks.push(MarkdownBlock::Paragraph(parse_inline(&para.join(" "))));
    }

    blocks
}

fn is_numbered_item(trimmed: &str) -> Option<&str> {
    let dot_pos = trimmed.find(". ")?;
    if dot_pos == 0 || dot_pos > 4 {
        return None;
    }
    if trimmed[..dot_pos].chars().all(|c| c.is_ascii_digit()) {
        Some(&trimmed[dot_pos + 2..])
    } else {
        None
    }
}

/// Headless-safe helper that wraps long lines/URLs to a bounded character width without panicking.
pub fn wrap_plain_text_lines(text: &str, max_cols: usize) -> Vec<String> {
    let limit = max_cols.max(8);
    let mut out = Vec::new();
    for raw_line in text.lines() {
        if raw_line.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut current_len = 0usize;
        for word in raw_line.split_whitespace() {
            let wlen = word.chars().count();
            if current_len == 0 {
                if wlen <= limit {
                    current.push_str(word);
                    current_len = wlen;
                } else {
                    // Long URL/token: split cleanly on char boundaries.
                    let mut chunk = String::new();
                    let mut clen = 0usize;
                    for ch in word.chars() {
                        chunk.push(ch);
                        clen += 1;
                        if clen >= limit {
                            out.push(std::mem::take(&mut chunk));
                            clen = 0;
                        }
                    }
                    if !chunk.is_empty() {
                        current = chunk;
                        current_len = clen;
                    }
                }
            } else if current_len + 1 + wlen <= limit {
                current.push(' ');
                current.push_str(word);
                current_len += 1 + wlen;
            } else {
                out.push(std::mem::take(&mut current));
                current_len = 0;
                if wlen <= limit {
                    current.push_str(word);
                    current_len = wlen;
                } else {
                    let mut chunk = String::new();
                    let mut clen = 0usize;
                    for ch in word.chars() {
                        chunk.push(ch);
                        clen += 1;
                        if clen >= limit {
                            out.push(std::mem::take(&mut chunk));
                            clen = 0;
                        }
                    }
                    if !chunk.is_empty() {
                        current = chunk;
                        current_len = clen;
                    }
                }
            }
        }
        if !current.is_empty() {
            out.push(current);
        }
    }
    out
}

/// Computes proportional column widths for Markdown tables so short columns (e.g. Date/Status)
/// keep a clean minimum (`72px`) while text/description columns receive proportional space
/// filling `avail_w` without collapsing into single-word fragments.
pub fn compute_table_column_widths(
    headers: &[String],
    rows: &[Vec<String>],
    avail_w: f32,
) -> Vec<f32> {
    let col_count = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if col_count == 0 {
        return Vec::new();
    }
    let min_col_w = 72.0_f32;
    let spacing = 12.0_f32 * col_count.saturating_sub(1) as f32;
    let usable_w = (avail_w.max(240.0) - spacing).max(min_col_w * col_count as f32);

    let mut weights = vec![4.0_f32; col_count];
    for (i, h) in headers.iter().enumerate() {
        weights[i] = weights[i].max((h.chars().count() as f32).clamp(4.0, 48.0));
    }
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(col_count) {
            weights[i] = weights[i].max((cell.chars().count() as f32).clamp(4.0, 60.0));
        }
    }

    let base_total = min_col_w * col_count as f32;
    let extra = (usable_w - base_total).max(0.0);
    let weight_sum: f32 = weights.iter().sum::<f32>().max(1.0);
    weights
        .into_iter()
        .map(|w| min_col_w + extra * (w / weight_sum))
        .collect()
}

#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]
pub fn render_markdown(ui: &mut egui::Ui, raw: &str, pal: &crate::theme::ThemePalette) {
    use egui::text::LayoutJob;
    use egui::{Color32, FontFamily, FontId, Frame, Label, Margin, RichText, Stroke, TextFormat};

    let blocks = parse_markdown(raw);
    let build_job_sized = |spans: &[InlineSpan], wrap_width: f32, font_size: f32| -> LayoutJob {
        let mut job = LayoutJob::default();
        job.wrap.max_width = wrap_width.max(120.0);
        job.wrap.break_anywhere = false;
        let code_size = (font_size - 1.5).max(11.5);
        for sp in spans {
            match sp {
                InlineSpan::Plain(s) => {
                    job.append(
                        s,
                        0.0,
                        TextFormat {
                            font_id: FontId::new(font_size, FontFamily::Proportional),
                            color: pal.text,
                            ..Default::default()
                        },
                    );
                }
                InlineSpan::Bold(s) => {
                    job.append(
                        s,
                        0.0,
                        TextFormat {
                            font_id: FontId::new(font_size, FontFamily::Proportional),
                            color: pal.text,
                            extra_letter_spacing: 0.25,
                            ..Default::default()
                        },
                    );
                }
                InlineSpan::Italic(s) => {
                    job.append(
                        s,
                        0.0,
                        TextFormat {
                            font_id: FontId::new(font_size, FontFamily::Proportional),
                            color: pal.muted,
                            italics: true,
                            ..Default::default()
                        },
                    );
                }
                InlineSpan::Code(s) => {
                    job.append(
                        &format!(" {s} "),
                        0.0,
                        TextFormat {
                            font_id: FontId::new(code_size, FontFamily::Monospace),
                            color: pal.accent,
                            background: pal.code_bg,
                            ..Default::default()
                        },
                    );
                }
            }
        }
        job
    };
    let build_job = |spans: &[InlineSpan], wrap_width: f32| -> LayoutJob {
        build_job_sized(spans, wrap_width, 14.5)
    };

    let base_wrap_w = ui.available_width().max(120.0);

    for (idx, block) in blocks.iter().enumerate() {
        match block {
            MarkdownBlock::Heading { level, text } => {
                let size = match level {
                    1 => 19.0,
                    2 => 16.5,
                    _ => 15.0,
                };
                ui.add_space(4.0);
                let heading_spans = parse_inline(text);
                let job = build_job_sized(&heading_spans, base_wrap_w, size);
                ui.add(Label::new(job).wrap().selectable(true));
                ui.add_space(2.0);
            }
            MarkdownBlock::Paragraph(spans) => {
                let job = build_job(spans, base_wrap_w);
                ui.add(Label::new(job).wrap().selectable(true));
                ui.add_space(4.0);
            }
            MarkdownBlock::BulletList(items) => {
                let item_w = (ui.available_width() - 24.0).max(120.0);
                for item in items {
                    ui.horizontal_top(|ui| {
                        ui.label(RichText::new("•").color(pal.accent).strong());
                        let job = build_job(item, item_w);
                        ui.add(Label::new(job).wrap().selectable(true));
                    });
                }
                ui.add_space(4.0);
            }
            MarkdownBlock::NumberedList(items) => {
                let item_w = (ui.available_width() - 24.0).max(120.0);
                for (n, item) in items.iter().enumerate() {
                    ui.horizontal_top(|ui| {
                        ui.label(
                            RichText::new(format!("{}.", n + 1))
                                .color(pal.accent)
                                .strong(),
                        );
                        let job = build_job(item, item_w);
                        ui.add(Label::new(job).wrap().selectable(true));
                    });
                }
                ui.add_space(4.0);
            }
            MarkdownBlock::CodeBlock { lang, code } => {
                Frame::new()
                    .fill(pal.code_bg)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(10.0)
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_max_width(base_wrap_w);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(lang).size(11.5).monospace().color(pal.muted));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .small_button("Copy")
                                        .on_hover_text("Copy code to clipboard")
                                        .clicked()
                                    {
                                        ui.ctx().copy_text(code.clone());
                                    }
                                },
                            );
                        });
                        ui.separator();
                        egui::ScrollArea::horizontal()
                            .id_salt(("md_code", idx, code.len()))
                            .show(ui, |ui| {
                                ui.add(
                                    Label::new(
                                        RichText::new(code).monospace().size(12.5).color(pal.text),
                                    )
                                    .selectable(true),
                                );
                            });
                    });
                ui.add_space(6.0);
            }
            MarkdownBlock::Table { headers, rows } => {
                let avail_w = (ui.available_width() - 24.0).max(240.0);
                let col_widths = compute_table_column_widths(headers, rows, avail_w);
                Frame::new()
                    .fill(pal.card)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(10.0)
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_max_width(base_wrap_w);
                        egui::ScrollArea::horizontal()
                            .id_salt(("md_tbl_scroll", idx, headers.len()))
                            .show(ui, |ui| {
                                egui::Grid::new(("md_tbl", idx, headers.len()))
                                    .striped(true)
                                    .spacing([12.0, 6.0])
                                    .show(ui, |ui| {
                                        for (c_idx, h) in headers.iter().enumerate() {
                                            let col_w =
                                                col_widths.get(c_idx).copied().unwrap_or(100.0);
                                            ui.vertical(|ui| {
                                                ui.set_min_width(col_w);
                                                ui.set_max_width(col_w);
                                                ui.add(
                                                    Label::new(
                                                        RichText::new(h).strong().color(pal.text),
                                                    )
                                                    .wrap()
                                                    .selectable(true),
                                                );
                                            });
                                        }
                                        ui.end_row();
                                        for row in rows {
                                            for (c_idx, cell) in row.iter().enumerate() {
                                                let col_w =
                                                    col_widths.get(c_idx).copied().unwrap_or(100.0);
                                                ui.vertical(|ui| {
                                                    ui.set_min_width(col_w);
                                                    ui.set_max_width(col_w);
                                                    ui.add(
                                                        Label::new(RichText::new(cell).color(
                                                            Color32::from_rgb(
                                                                pal.text.r(),
                                                                pal.text.g(),
                                                                pal.text.b(),
                                                            ),
                                                        ))
                                                        .wrap()
                                                        .selectable(true),
                                                    );
                                                });
                                            }
                                            ui.end_row();
                                        }
                                    });
                            });
                    });
                ui.add_space(6.0);
            }
        }
    }
}
