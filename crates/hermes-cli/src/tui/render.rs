//! `ratatui` widget rendering for `TuiApp` (skin-colored header/status bar,
//! streaming transcript + `<think>` preview, tool activity lane, subagent dock,
//! multiline composer, slash autocomplete popup, and interactive modals).

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};

use crate::tui::{ActiveModal, TuiApp};

/// Parse a `#RRGGBB` hex color string into `ratatui::style::Color::Rgb`.
pub fn parse_hex_color(hex: Option<&str>, fallback: Color) -> Color {
    let Some(raw) = hex else {
        return fallback;
    };
    let s = raw.trim().trim_start_matches('#');
    if s.len() != 6 {
        return fallback;
    }
    let Ok(r) = u8::from_str_radix(&s[0..2], 16) else {
        return fallback;
    };
    let Ok(g) = u8::from_str_radix(&s[2..4], 16) else {
        return fallback;
    };
    let Ok(b) = u8::from_str_radix(&s[4..6], 16) else {
        return fallback;
    };
    Color::Rgb(r, g, b)
}

/// Sanitize a single display line for terminal rendering: strip `\r`, replace `\t` with 4 spaces,
/// and drop non-printable C0/C1 control characters so right-hand borders `|` never shift (Wave 4 Bug #3).
pub fn sanitize_display_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\r' => {}
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn push_multiline_block<'a>(
    lines: &mut Vec<Line<'a>>,
    prefix: String,
    prefix_style: Style,
    text: &str,
    text_style: Style,
) {
    let indent = " ".repeat(prefix.chars().count().min(16));
    let mut parts = text.split('\n');
    let first = sanitize_display_line(parts.next().unwrap_or(""));
    lines.push(Line::from(vec![
        Span::styled(prefix, prefix_style),
        Span::styled(first, text_style),
    ]));
    for cont in parts {
        lines.push(Line::from(vec![
            Span::raw(indent.clone()),
            Span::styled(sanitize_display_line(cont), text_style),
        ]));
    }
}

/// Render the full Hermes TUI frame (works identically on `CrosstermBackend` and `TestBackend`).
pub fn render_tui(frame: &mut Frame<'_>, app: &TuiApp) {
    let accent = parse_hex_color(
        app.skin.resolve_color("ui_accent", app.polarity),
        Color::Yellow,
    );
    let border_col = parse_hex_color(
        app.skin.resolve_color("banner_border", app.polarity),
        Color::DarkGray,
    );
    let status_bg = parse_hex_color(
        app.skin.resolve_color("status_bar_bg", app.polarity),
        Color::DarkGray,
    );
    let status_fg = parse_hex_color(
        app.skin.resolve_color("status_bar_text", app.polarity),
        Color::White,
    );

    let has_tool_lane = !app.tool_lane.is_empty();
    let has_subagents = !app.subagent_dock.is_empty();
    let composer_lines = (app.composer.buffer.lines().count().max(1) + 2).min(8) as u16;

    let show_statusbar = app.slash_state.statusbar;
    let mut constraints = Vec::new();
    if show_statusbar {
        constraints.push(Constraint::Length(1)); // Header / status bar
    }
    constraints.push(Constraint::Min(5)); // Transcript viewport
    if has_tool_lane {
        constraints.push(Constraint::Length((app.tool_lane.len() as u16 + 2).min(6)));
    }
    if has_subagents {
        constraints.push(Constraint::Length(
            (app.subagent_dock.len() as u16 + 2).min(5),
        ));
    }
    constraints.push(Constraint::Length(composer_lines)); // Multiline composer
    constraints.push(Constraint::Length(1)); // Footer notice

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(frame.area());

    let mut idx = 0usize;

    // 1. Header bar (toggled by `/statusbar`).
    if show_statusbar {
        let mut flags = Vec::new();
        if app.slash_state.yolo {
            flags.push("yolo:ON");
        }
        if app.slash_state.paused {
            flags.push("PAUSED");
        }
        if app.slash_state.muted {
            flags.push("MUTED");
        }
        let flag_str = if flags.is_empty() {
            "yolo:OFF".to_string()
        } else {
            flags.join(" ")
        };
        let header_text = format!(
            " {} | model: {} | skin: {} | session: {} | {} ",
            app.skin.agent_name,
            app.slash_state.model,
            app.skin.name,
            app.slash_state.session_id,
            flag_str
        );
        let header = Paragraph::new(header_text).style(
            Style::default()
                .bg(status_bg)
                .fg(status_fg)
                .add_modifier(Modifier::BOLD),
        );
        frame.render_widget(header, chunks[idx]);
        idx += 1;
    }

    // 2. Transcript + streaming + `<think>` preview (respects `/timestamps` & multiline splits).
    let mut lines: Vec<Line<'_>> = Vec::new();
    let ts_prefix = if app.slash_state.timestamps {
        format!("[{}] ", chrono::Local::now().format("%H:%M"))
    } else {
        String::new()
    };
    let think_style = Style::default()
        .fg(Color::DarkGray)
        .add_modifier(Modifier::ITALIC);
    let role_style = Style::default().fg(accent).add_modifier(Modifier::BOLD);
    let plain_style = Style::default();

    for entry in &app.transcript {
        if let Some(ref think) = entry.thinking {
            if app.show_thinking {
                push_multiline_block(
                    &mut lines,
                    format!("{ts_prefix}[think] "),
                    think_style,
                    think,
                    think_style,
                );
            } else {
                let char_count = think.chars().count();
                lines.push(Line::from(Span::styled(
                    format!(
                        "{ts_prefix}[think] (tersembunyi, {char_count} karakter — tekan Ctrl+T untuk buka)"
                    ),
                    think_style,
                )));
            }
        }
        push_multiline_block(
            &mut lines,
            format!("{ts_prefix}[{}] ", entry.role),
            role_style,
            &entry.text,
            plain_style,
        );
    }
    if !app.streaming_thinking.is_empty() {
        if app.show_thinking {
            push_multiline_block(
                &mut lines,
                "[think...] ".to_string(),
                think_style,
                &app.streaming_thinking,
                think_style,
            );
        } else {
            let tail_lines: Vec<&str> = app
                .streaming_thinking
                .split('\n')
                .rev()
                .take(3)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let preview = tail_lines.join("\n");
            push_multiline_block(
                &mut lines,
                "[think...] ".to_string(),
                think_style,
                &preview,
                think_style,
            );
        }
    }
    if !app.streaming_visible.is_empty() {
        push_multiline_block(
            &mut lines,
            "[assistant...] ".to_string(),
            role_style,
            &app.streaming_visible,
            plain_style,
        );
    }

    let viewport_rect = chunks[idx];
    let inner_w = viewport_rect.width.saturating_sub(2).max(1);
    let inner_h = viewport_rect.height.saturating_sub(2) as usize;
    let base_paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    // Exact wrapped line count from ratatui's own word-wrap engine (Wave 5 Bug #1).
    let total_visual = base_paragraph.line_count(inner_w);
    let max_scroll = total_visual.saturating_sub(inner_h) as u16;
    app.last_max_scroll.set(max_scroll);

    let clamped_offset = app.scroll_offset.min(max_scroll);
    let effective_scroll = if app.auto_follow || clamped_offset == 0 {
        max_scroll
    } else {
        max_scroll.saturating_sub(clamped_offset)
    };
    let viewport_title = if !app.auto_follow && clamped_offset > 0 {
        format!(
            " {} [SCROLL +{clamped_offset} lines | End/ScrollDown = bottom] ",
            app.skin.agent_name
        )
    } else {
        format!(" {} ", app.skin.agent_name)
    };

    let viewport = base_paragraph
        .block(
            Block::default()
                .title(viewport_title)
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border_col)),
        )
        .scroll((effective_scroll, 0));
    frame.render_widget(viewport, viewport_rect);
    idx += 1;

    // 3. Tool activity lane (when active).
    if has_tool_lane {
        let items: Vec<ListItem<'_>> = app
            .tool_lane
            .iter()
            .map(|t| {
                ListItem::new(format!(
                    "{} {} [{}] {}",
                    app.skin.tool_prefix, t.tool_name, t.status, t.detail
                ))
            })
            .collect();
        let lane = List::new(items).block(
            Block::default()
                .title(" Tool Activity ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(accent)),
        );
        frame.render_widget(lane, chunks[idx]);
        idx += 1;
    }

    // 4. Live subagent dock (when active).
    if has_subagents {
        let items: Vec<ListItem<'_>> = app
            .subagent_dock
            .iter()
            .map(|s| ListItem::new(format!("• {} [{}] {}", s.task_id, s.status, s.goal)))
            .collect();
        let dock = List::new(items).block(
            Block::default()
                .title(" Subagents ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border_col)),
        );
        frame.render_widget(dock, chunks[idx]);
        idx += 1;
    }

    // 5. Multiline composer with accurate terminal cursor placement (Wave 4 Bug #4).
    let composer_rect = chunks[idx];
    let prompt_prefix = format!("{} ", app.skin.prompt_symbol);
    let prefix_chars = prompt_prefix.chars().count() as u16;
    let mut composer_render_lines: Vec<Line<'_>> = Vec::new();
    let mut buf_parts = app.composer.buffer.split('\n');
    let first_buf = sanitize_display_line(buf_parts.next().unwrap_or(""));
    composer_render_lines.push(Line::from(format!("{prompt_prefix}{first_buf}")));
    let cont_pad = " ".repeat(prefix_chars as usize);
    for cont in buf_parts {
        composer_render_lines.push(Line::from(format!(
            "{cont_pad}{}",
            sanitize_display_line(cont)
        )));
    }
    let composer_widget = Paragraph::new(composer_render_lines)
        .block(
            Block::default()
                .title(" Composer (Enter=send, Shift+Enter=newline, Tab=complete) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(accent)),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(composer_widget, composer_rect);
    if app.modal.is_none() {
        let (cur_row, cur_col) = app.composer.cursor_line_col();
        let max_x = composer_rect.x + composer_rect.width.saturating_sub(2);
        let max_y = composer_rect.y + composer_rect.height.saturating_sub(2);
        let cx = (composer_rect.x + 1 + prefix_chars + cur_col).min(max_x);
        let cy = (composer_rect.y + 1 + cur_row).min(max_y);
        frame.set_cursor_position((cx, cy));
    }
    idx += 1;

    // 6. Footer notice.
    let footer = Paragraph::new(app.status_notice.as_str()).style(Style::default().fg(status_fg));
    frame.render_widget(footer, chunks[idx]);

    // 7. Slash-command autocomplete popup (floating above composer).
    let suggestions = app.composer.slash_suggestions();
    if !suggestions.is_empty() && app.modal.is_none() {
        let popup_h = (suggestions.len() as u16 + 2).min(10);
        let popup_w = viewport_rect.width.min(64);
        let popup_y = viewport_rect
            .y
            .saturating_add(viewport_rect.height.saturating_sub(popup_h));
        let popup_rect = Rect::new(
            viewport_rect.x + 1,
            popup_y,
            popup_w.saturating_sub(2),
            popup_h,
        );
        let items: Vec<ListItem<'_>> = suggestions
            .into_iter()
            .map(|(name, desc)| ListItem::new(format!("/{name:<14} {desc}")))
            .collect();
        frame.render_widget(Clear, popup_rect);
        frame.render_widget(
            List::new(items).block(
                Block::default()
                    .title(" Slash Commands ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(accent)),
            ),
            popup_rect,
        );
    }

    // 8. Interactive modal overlay (Approval / Clarify / SessionResume).
    if let Some(ref modal) = app.modal {
        let area = centered_rect(70, 50, frame.area());
        frame.render_widget(Clear, area);
        match modal {
            ActiveModal::Approval {
                command,
                reason,
                selected,
            } => {
                let choices = ["Allow Once", "Allow Session", "Deny"];
                let mut lines = vec![
                    Line::from(format!("Command: {command}")),
                    Line::from(format!("Reason:  {reason}")),
                    Line::from(""),
                ];
                for (i, label) in choices.iter().enumerate() {
                    let marker = if i == *selected { "▶ " } else { "  " };
                    lines.push(Line::from(format!("{marker}{label}")));
                }
                let p = Paragraph::new(lines)
                    .block(
                        Block::default()
                            .title(" Approval Required ")
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(Color::Red)),
                    )
                    .wrap(Wrap { trim: false });
                frame.render_widget(p, area);
            }
            ActiveModal::Clarify {
                question,
                choices,
                selected,
            } => {
                let mut lines = vec![Line::from(question.clone()), Line::from("")];
                for (i, c) in choices.iter().enumerate() {
                    let marker = if i == *selected { "▶ " } else { "  " };
                    lines.push(Line::from(format!("{marker}{c}")));
                }
                let p = Paragraph::new(lines)
                    .block(
                        Block::default()
                            .title(" Clarification ")
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(accent)),
                    )
                    .wrap(Wrap { trim: false });
                frame.render_widget(p, area);
            }
            ActiveModal::SessionResume { sessions, selected } => {
                let items: Vec<ListItem<'_>> = sessions
                    .iter()
                    .enumerate()
                    .map(|(i, (id, label))| {
                        let marker = if i == *selected { "▶ " } else { "  " };
                        ListItem::new(format!("{marker}{id} — {label}"))
                    })
                    .collect();
                let list = List::new(items).block(
                    Block::default()
                        .title(" Resume Session ")
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(accent)),
                );
                frame.render_widget(list, area);
            }
        }
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let v = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(v[1])[1]
}
