//! Native interactive `ratatui` + `crossterm` TUI for `hermes --tui`:
//! - All 9 skins + OSC 11 polarity via `skins.rs`
//! - Multiline composer (Enter submit, Shift/Alt+Enter newline, history, `!cmd`/`{!cmd}` shell escape,
//!   live slash-command autocomplete popup from all 87 commands in `slash.rs`)
//! - Streaming transcript viewport + `<think>` preview via `StreamingThinkScrubber`
//! - Tool activity lane + live subagent dock
//! - Interactive modals: Approval, Clarify, Session Resume
//! - Keybindings wired to `InterruptController` (`interrupt`/`steer`/`redirect`).

pub mod render;

use std::cell::Cell;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use hermes_core::agent::{AIAgent, TurnEvent};
use hermes_core::sanitize::StreamingThinkScrubber;
use hermes_sandbox::local::LocalBackend;
use hermes_sandbox::{ExecRequest, TerminalBackend};
use hermes_tools::approval::{ApprovalMode, HermesApprovalGate, InteractivePrompter};
use hermes_types::config::HermesConfig;
use hermes_types::paths::HermesPaths;
use hermes_types::redaction::Redactor;
use hermes_types::traits::ApprovalDecision;
use hermes_types::wire::ReasoningEffort;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::skins::{SkinConfig, TerminalPolarity, resolve_skin};
use crate::slash::{
    SlashOutcome, SlashSessionState, apply_slash_runtime, command_registry, dispatch_slash_command,
};

/// Single entry in the TUI chat transcript.
#[derive(Debug, Clone)]
pub struct TranscriptEntry {
    pub role: String,
    pub text: String,
    pub thinking: Option<String>,
}

/// Live tool execution indicator in the tool activity lane.
#[derive(Debug, Clone)]
pub struct ToolActivityEntry {
    pub tool_name: String,
    pub status: String,
    pub detail: String,
}

/// Live subagent entry in the subagent dock.
#[derive(Debug, Clone)]
pub struct SubagentDockEntry {
    pub task_id: String,
    pub goal: String,
    pub status: String,
}

/// Interactive modal overlays rendered on top of the TUI layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveModal {
    Approval {
        command: String,
        reason: String,
        selected: usize, // 0=Allow Once, 1=Allow Session, 2=Deny
    },
    Clarify {
        question: String,
        choices: Vec<String>,
        selected: usize,
    },
    SessionResume {
        sessions: Vec<(String, String)>, // (session_id, label)
        selected: usize,
    },
}

/// Multiline composer buffer with UTF-8-safe cursor, history, and slash autocomplete.
#[derive(Debug, Clone, Default)]
pub struct ComposerState {
    pub buffer: String,
    /// Byte offset into `buffer`, always maintained on a valid UTF-8 char boundary.
    pub cursor: usize,
    pub history: Vec<String>,
    pub history_index: Option<usize>,
}

impl ComposerState {
    fn clamp_cursor(&mut self) {
        if self.cursor > self.buffer.len() {
            self.cursor = self.buffer.len();
        }
        while self.cursor > 0 && !self.buffer.is_char_boundary(self.cursor) {
            self.cursor -= 1;
        }
    }

    pub fn set_buffer(&mut self, text: impl Into<String>) {
        self.buffer = text.into();
        self.cursor = self.buffer.len();
    }

    pub fn insert_char(&mut self, c: char) {
        self.clamp_cursor();
        self.buffer.insert(self.cursor, c);
        self.cursor += c.len_utf8();
        self.history_index = None;
    }

    pub fn insert_newline(&mut self) {
        self.insert_char('\n');
    }

    pub fn backspace(&mut self) {
        self.clamp_cursor();
        if self.cursor == 0 {
            return;
        }
        let mut prev = self.cursor - 1;
        while prev > 0 && !self.buffer.is_char_boundary(prev) {
            prev -= 1;
        }
        self.buffer.drain(prev..self.cursor);
        self.cursor = prev;
        self.history_index = None;
    }

    pub fn delete(&mut self) {
        self.clamp_cursor();
        if self.cursor >= self.buffer.len() {
            return;
        }
        let mut next = self.cursor + 1;
        while next < self.buffer.len() && !self.buffer.is_char_boundary(next) {
            next += 1;
        }
        self.buffer.drain(self.cursor..next);
        self.history_index = None;
    }

    pub fn move_left(&mut self) {
        self.clamp_cursor();
        if self.cursor == 0 {
            return;
        }
        let mut prev = self.cursor - 1;
        while prev > 0 && !self.buffer.is_char_boundary(prev) {
            prev -= 1;
        }
        self.cursor = prev;
    }

    pub fn move_right(&mut self) {
        self.clamp_cursor();
        if self.cursor >= self.buffer.len() {
            return;
        }
        let mut next = self.cursor + 1;
        while next < self.buffer.len() && !self.buffer.is_char_boundary(next) {
            next += 1;
        }
        self.cursor = next;
    }

    pub fn move_home(&mut self) {
        self.clamp_cursor();
        if let Some(pos) = self.buffer[..self.cursor].rfind('\n') {
            self.cursor = pos + 1;
        } else {
            self.cursor = 0;
        }
    }

    pub fn move_end(&mut self) {
        self.clamp_cursor();
        if let Some(rel) = self.buffer[self.cursor..].find('\n') {
            self.cursor += rel;
        } else {
            self.cursor = self.buffer.len();
        }
    }

    /// Return `(line_index, column_in_chars)` of the cursor for terminal cursor placement.
    pub fn cursor_line_col(&self) -> (u16, u16) {
        let mut idx = self.cursor.min(self.buffer.len());
        while idx > 0 && !self.buffer.is_char_boundary(idx) {
            idx -= 1;
        }
        let prefix = &self.buffer[..idx];
        let row = prefix.matches('\n').count() as u16;
        let last_line = prefix.rsplit('\n').next().unwrap_or("");
        let col = last_line.chars().count() as u16;
        (row, col)
    }

    pub fn submit(&mut self) -> Option<String> {
        let trimmed = self.buffer.trim().to_string();
        if trimmed.is_empty() {
            return None;
        }
        self.history.push(trimmed.clone());
        self.history_index = None;
        self.buffer.clear();
        self.cursor = 0;
        Some(trimmed)
    }

    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let next = match self.history_index {
            None => self.history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_index = Some(next);
        self.buffer = self.history[next].clone();
        self.cursor = self.buffer.len();
    }

    pub fn history_next(&mut self) {
        let Some(idx) = self.history_index else {
            return;
        };
        if idx + 1 >= self.history.len() {
            self.history_index = None;
            self.buffer.clear();
            self.cursor = 0;
        } else {
            let next = idx + 1;
            self.history_index = Some(next);
            self.buffer = self.history[next].clone();
            self.cursor = self.buffer.len();
        }
    }

    /// Parse shell escape syntax (`!cmd` or `{!cmd}`).
    pub fn parse_shell_escape(input: &str) -> Option<String> {
        let t = input.trim();
        if let Some(rest) = t.strip_prefix("{!").and_then(|s| s.strip_suffix('}')) {
            let cmd = rest.trim();
            if !cmd.is_empty() {
                return Some(cmd.to_string());
            }
        }
        if let Some(rest) = t.strip_prefix('!') {
            let cmd = rest.trim();
            if !cmd.is_empty() {
                return Some(cmd.to_string());
            }
        }
        None
    }

    /// Live slash-command autocomplete suggestions when buffer starts with `/`.
    pub fn slash_suggestions(&self) -> Vec<(&'static str, &'static str)> {
        let trimmed = self.buffer.trim_start();
        if !trimmed.starts_with('/') || trimmed.contains(' ') || trimmed.contains('\n') {
            return Vec::new();
        }
        let needle = trimmed[1..].to_ascii_lowercase();
        command_registry()
            .iter()
            .filter(|c| needle.is_empty() || c.name.starts_with(&needle))
            .take(8)
            .map(|c| (c.name, c.description))
            .collect()
    }
}

/// High-level action produced by `TuiApp::handle_key_event`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiAction {
    None,
    SubmitPrompt(String),
    RunShellEscape(String),
    Slash(SlashOutcome),
    Interrupt,
    Redraw,
    ModalDecision { modal: String, choice: String },
    Quit,
}

/// Out-of-band modal request sent from background tool execution (`InteractivePrompter`,
/// `Clarify`, or `/resume`) to the live TUI event loop.
pub enum TuiModalRequest {
    Approval {
        command: String,
        reason: String,
        reply: oneshot::Sender<ApprovalDecision>,
    },
    Clarify {
        question: String,
        choices: Vec<String>,
        reply: oneshot::Sender<String>,
    },
    SessionResume {
        sessions: Vec<(String, String)>,
        reply: oneshot::Sender<Option<String>>,
    },
}

/// `InteractivePrompter` implementation forwarding tool approval prompts to the live TUI modal.
pub struct TuiApprovalPrompter {
    tx: mpsc::UnboundedSender<TuiModalRequest>,
}

impl TuiApprovalPrompter {
    pub fn new(tx: mpsc::UnboundedSender<TuiModalRequest>) -> Self {
        Self { tx }
    }
}

#[async_trait]
impl InteractivePrompter for TuiApprovalPrompter {
    async fn prompt(&self, title: &str, detail: &str) -> ApprovalDecision {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(TuiModalRequest::Approval {
                command: title.to_string(),
                reason: detail.to_string(),
                reply: reply_tx,
            })
            .is_err()
        {
            return ApprovalDecision::Deny {
                reason: "TUI modal channel closed".to_string(),
            };
        }
        reply_rx.await.unwrap_or(ApprovalDecision::Deny {
            reason: "TUI approval cancelled".to_string(),
        })
    }
}

/// Execute a `!cmd` / `{!cmd}` shell escape via `LocalBackend` with automatic secret redaction.
pub async fn run_shell_escape(cmd: &str, cwd: &Path) -> String {
    let backend = LocalBackend::new(cwd);
    let req = ExecRequest {
        command: cmd.to_string(),
        cwd: Some(cwd.to_string_lossy().to_string()),
        timeout: Duration::from_secs(30),
        stdin_data: None,
        env: Default::default(),
        cancel: CancellationToken::new(),
    };
    let redactor = Redactor::new(true);
    match backend.execute(req).await {
        Ok(out) => {
            let safe = redactor.redact_text(out.output.trim_end());
            if out.returncode == 0 {
                format!("$ {cmd}\n{safe}")
            } else {
                format!("$ {cmd} (exit {})\n{safe}", out.returncode)
            }
        }
        Err(e) => format!(
            "$ {cmd}\n[shell error] {}",
            redactor.redact_text(&e.to_string())
        ),
    }
}

/// Complete stateful model of the native Hermes TUI.
pub struct TuiApp {
    pub skin: SkinConfig,
    pub polarity: TerminalPolarity,
    pub slash_state: SlashSessionState,
    pub composer: ComposerState,
    pub transcript: Vec<TranscriptEntry>,
    pub streaming_visible: String,
    pub streaming_thinking: String,
    pub think_scrubber: StreamingThinkScrubber,
    pub tool_lane: Vec<ToolActivityEntry>,
    pub subagent_dock: Vec<SubagentDockEntry>,
    pub modal: Option<ActiveModal>,
    pub pending_approval_reply: Option<oneshot::Sender<ApprovalDecision>>,
    pub pending_clarify_reply: Option<oneshot::Sender<String>>,
    pub pending_resume_reply: Option<oneshot::Sender<Option<String>>>,
    pub turn_in_flight: bool,
    pub status_notice: String,
    /// Lines scrolled UP from the bottom of the transcript (`0` = pinned to bottom).
    pub scroll_offset: u16,
    /// Automatically follow the latest streamed transcript lines until user scrolls up.
    pub auto_follow: bool,
    /// Whether full `[think]` reasoning blocks are expanded (`false` = collapsed, `Ctrl+T` toggles).
    pub show_thinking: bool,
    /// Exact maximum scroll range reported by `ratatui::widgets::Paragraph::line_count` on last render.
    pub last_max_scroll: Cell<u16>,
    pub should_quit: bool,
}

impl TuiApp {
    pub fn new(
        skin_name: Option<&str>,
        polarity: TerminalPolarity,
        slash_state: SlashSessionState,
    ) -> Self {
        let skin = resolve_skin(skin_name, polarity);
        Self {
            skin,
            polarity,
            slash_state,
            composer: ComposerState::default(),
            transcript: Vec::new(),
            streaming_visible: String::new(),
            streaming_thinking: String::new(),
            think_scrubber: StreamingThinkScrubber::new(),
            tool_lane: Vec::new(),
            subagent_dock: Vec::new(),
            modal: None,
            pending_approval_reply: None,
            pending_clarify_reply: None,
            pending_resume_reply: None,
            turn_in_flight: false,
            status_notice:
                "Ready — Enter=send, Shift+Enter=newline, Ctrl+T=toggle think, Scroll/PgUp=scroll"
                    .to_string(),
            scroll_offset: 0,
            auto_follow: true,
            show_thinking: false,
            last_max_scroll: Cell::new(0),
            should_quit: false,
        }
    }

    pub fn scroll_up(&mut self, lines: u16) {
        self.auto_follow = false;
        let max_s = self.last_max_scroll.get();
        let next = self.scroll_offset.saturating_add(lines);
        self.scroll_offset = if max_s > 0 { next.min(max_s) } else { next };
    }

    pub fn scroll_down(&mut self, lines: u16) {
        self.scroll_offset = self.scroll_offset.saturating_sub(lines);
        if self.scroll_offset == 0 {
            self.auto_follow = true;
        }
    }

    pub fn scroll_to_top(&mut self) {
        let max_s = self.last_max_scroll.get();
        self.auto_follow = false;
        self.scroll_offset = if max_s > 0 { max_s } else { u16::MAX / 2 };
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll_offset = 0;
        self.auto_follow = true;
    }

    /// Process a terminal mouse event (`ScrollUp` / `ScrollDown`, Wave 5 Bug #1).
    pub fn handle_mouse_event(&mut self, mouse: MouseEvent) -> TuiAction {
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.scroll_up(3);
            }
            MouseEventKind::ScrollDown => {
                self.scroll_down(3);
            }
            _ => {}
        }
        TuiAction::None
    }

    /// Open an interactive modal from a `TuiModalRequest`.
    pub fn open_modal_request(&mut self, req: TuiModalRequest) {
        match req {
            TuiModalRequest::Approval {
                command,
                reason,
                reply,
            } => {
                self.pending_approval_reply = Some(reply);
                self.modal = Some(ActiveModal::Approval {
                    command,
                    reason,
                    selected: 0,
                });
                self.status_notice =
                    "Approval required (Enter to confirm, Esc to deny)".to_string();
            }
            TuiModalRequest::Clarify {
                question,
                choices,
                reply,
            } => {
                self.pending_clarify_reply = Some(reply);
                self.modal = Some(ActiveModal::Clarify {
                    question,
                    choices,
                    selected: 0,
                });
                self.status_notice = "Clarification required".to_string();
            }
            TuiModalRequest::SessionResume { sessions, reply } => {
                self.pending_resume_reply = Some(reply);
                self.modal = Some(ActiveModal::SessionResume {
                    sessions,
                    selected: 0,
                });
                self.status_notice = "Select session to resume".to_string();
            }
        }
    }

    /// Deliver a user's modal choice back to the waiting `oneshot` channel.
    pub fn resolve_modal_decision(&mut self, modal: &str, choice: &str) {
        match modal {
            "approval" => {
                if let Some(tx) = self.pending_approval_reply.take() {
                    let decision = match choice {
                        "allow_once" => ApprovalDecision::Allow,
                        "allow_session" => ApprovalDecision::AllowSession,
                        _ => ApprovalDecision::Deny {
                            reason: "denied in TUI approval modal".to_string(),
                        },
                    };
                    let _ = tx.send(decision);
                }
                self.status_notice = format!("Approval: {choice}");
            }
            "clarify" => {
                if let Some(tx) = self.pending_clarify_reply.take() {
                    let _ = tx.send(choice.to_string());
                }
                self.status_notice = format!("Clarify answered: {choice}");
            }
            "session_resume" => {
                if let Some(tx) = self.pending_resume_reply.take() {
                    let _ = tx.send(if choice.is_empty() {
                        None
                    } else {
                        Some(choice.to_string())
                    });
                }
                self.status_notice = format!("Resuming session: {choice}");
            }
            _ => {}
        }
    }

    /// Apply a live `TurnEvent` streamed from the background `AIAgent` task.
    pub fn apply_turn_event(&mut self, ev: TurnEvent) {
        match ev {
            TurnEvent::TextDelta(delta) => {
                self.push_stream_chunk(&delta);
            }
            TurnEvent::ThinkingDelta(delta) => {
                self.streaming_thinking.push_str(&delta);
            }
            TurnEvent::ToolStarted {
                call_id: _,
                name,
                args_preview,
            } => {
                self.tool_lane.push(ToolActivityEntry {
                    tool_name: name,
                    status: "running".to_string(),
                    detail: args_preview,
                });
                if self.tool_lane.len() > 8 {
                    self.tool_lane.remove(0);
                }
            }
            TurnEvent::ToolFinished {
                call_id: _,
                name,
                ok,
                latency_ms,
            } => {
                let status = if ok { "ok" } else { "error" }.to_string();
                if let Some(entry) = self
                    .tool_lane
                    .iter_mut()
                    .rev()
                    .find(|e| e.tool_name == name && e.status == "running")
                {
                    entry.status = status;
                    entry.detail = format!("{latency_ms}ms");
                } else {
                    self.tool_lane.push(ToolActivityEntry {
                        tool_name: name,
                        status,
                        detail: format!("{latency_ms}ms"),
                    });
                }
            }
            TurnEvent::SubagentUpdate { id, role, status } => {
                if let Some(existing) = self.subagent_dock.iter_mut().find(|s| s.task_id == id) {
                    existing.status = status;
                } else {
                    self.subagent_dock.push(SubagentDockEntry {
                        task_id: id,
                        goal: role,
                        status,
                    });
                }
            }
            TurnEvent::TurnFinished {
                final_text,
                tokens,
                cost_usd,
            } => {
                if self.streaming_visible.is_empty() && !final_text.is_empty() {
                    self.push_stream_chunk(&final_text);
                }
                self.commit_stream();
                self.turn_in_flight = false;
                self.status_notice = format!("Done ({tokens} tok, ${cost_usd:.4})");
            }
            TurnEvent::TurnError(err) => {
                self.commit_stream();
                self.turn_in_flight = false;
                self.transcript.push(TranscriptEntry {
                    role: "error".to_string(),
                    text: err,
                    thinking: None,
                });
                self.status_notice = "Turn failed / interrupted".to_string();
            }
        }
    }

    /// Switch skin live (e.g. via `/skin ares`).
    pub fn set_skin(&mut self, name: &str) {
        self.skin = resolve_skin(Some(name), self.polarity);
        self.slash_state.skin = self.skin.name.clone();
    }

    /// Push a streaming LLM chunk through `StreamingThinkScrubber` into visible & `<think>` previews.
    pub fn push_stream_chunk(&mut self, chunk: &str) {
        let visible = self.think_scrubber.feed(chunk);
        if !visible.is_empty() {
            self.streaming_visible.push_str(&visible);
        }
        if !self.think_scrubber.last_hidden.is_empty() {
            self.streaming_thinking
                .push_str(&self.think_scrubber.last_hidden);
        }
    }

    /// Finalize the active streaming assistant turn into the transcript.
    pub fn commit_stream(&mut self) {
        let vis_tail = self.think_scrubber.flush();
        self.streaming_visible.push_str(&vis_tail);
        if !self.think_scrubber.last_hidden.is_empty() {
            self.streaming_thinking
                .push_str(&self.think_scrubber.last_hidden);
        }

        let text = std::mem::take(&mut self.streaming_visible);
        let thinking = std::mem::take(&mut self.streaming_thinking);
        if !text.is_empty() || !thinking.is_empty() {
            self.transcript.push(TranscriptEntry {
                role: "assistant".to_string(),
                text,
                thinking: (!thinking.is_empty()).then_some(thinking),
            });
        }
        self.think_scrubber.reset();
    }

    /// Process a single terminal key event, updating composer/modals and returning a `TuiAction`.
    pub fn handle_key_event(&mut self, key: KeyEvent) -> TuiAction {
        // Ignore KeyEventKind::Release on Windows so every keystroke is processed once (Wave 4 Bug #1).
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return TuiAction::None;
        }

        // Ctrl+C always interrupts or quits when idle.
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.status_notice = "Interrupt requested (Ctrl+C)".to_string();
            return TuiAction::Interrupt;
        }
        // Ctrl+L forces a full terminal clear & redraw (Wave 6 Bug #1).
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('l') | KeyCode::Char('L'))
        {
            self.status_notice = "Full redraw requested (Ctrl+L)".to_string();
            return TuiAction::Redraw;
        }
        // Ctrl+T toggles expanded `[think]` reasoning blocks (Wave 5 Bug #2).
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('t') | KeyCode::Char('T'))
        {
            self.show_thinking = !self.show_thinking;
            self.status_notice = format!(
                "Thinking blocks: {}",
                if self.show_thinking {
                    "EXPANDED (Ctrl+T to collapse)"
                } else {
                    "COLLAPSED (Ctrl+T to expand)"
                }
            );
            return TuiAction::None;
        }

        // Modal key handling takes precedence.
        if let Some(modal) = self.modal.take() {
            match key.code {
                KeyCode::Esc => {
                    self.status_notice = "Modal dismissed".to_string();
                    return TuiAction::None;
                }
                KeyCode::Up => {
                    let updated = match modal {
                        ActiveModal::Approval {
                            command,
                            reason,
                            selected,
                        } => ActiveModal::Approval {
                            command,
                            reason,
                            selected: selected.saturating_sub(1),
                        },
                        ActiveModal::Clarify {
                            question,
                            choices,
                            selected,
                        } => ActiveModal::Clarify {
                            question,
                            choices,
                            selected: selected.saturating_sub(1),
                        },
                        ActiveModal::SessionResume { sessions, selected } => {
                            ActiveModal::SessionResume {
                                sessions,
                                selected: selected.saturating_sub(1),
                            }
                        }
                    };
                    self.modal = Some(updated);
                    return TuiAction::None;
                }
                KeyCode::Down => {
                    let updated = match modal {
                        ActiveModal::Approval {
                            command,
                            reason,
                            selected,
                        } => ActiveModal::Approval {
                            command,
                            reason,
                            selected: (selected + 1).min(2),
                        },
                        ActiveModal::Clarify {
                            question,
                            choices,
                            selected,
                        } => {
                            let max = choices.len().saturating_sub(1);
                            ActiveModal::Clarify {
                                question,
                                choices,
                                selected: (selected + 1).min(max),
                            }
                        }
                        ActiveModal::SessionResume { sessions, selected } => {
                            let max = sessions.len().saturating_sub(1);
                            ActiveModal::SessionResume {
                                sessions,
                                selected: (selected + 1).min(max),
                            }
                        }
                    };
                    self.modal = Some(updated);
                    return TuiAction::None;
                }
                KeyCode::Enter => {
                    return match modal {
                        ActiveModal::Approval { selected, .. } => {
                            let choice = match selected {
                                0 => "allow_once",
                                1 => "allow_session",
                                _ => "deny",
                            };
                            TuiAction::ModalDecision {
                                modal: "approval".to_string(),
                                choice: choice.to_string(),
                            }
                        }
                        ActiveModal::Clarify {
                            choices, selected, ..
                        } => {
                            let choice = choices.get(selected).cloned().unwrap_or_default();
                            TuiAction::ModalDecision {
                                modal: "clarify".to_string(),
                                choice,
                            }
                        }
                        ActiveModal::SessionResume { sessions, selected } => {
                            let choice = sessions
                                .get(selected)
                                .map(|(id, _)| id.clone())
                                .unwrap_or_default();
                            TuiAction::ModalDecision {
                                modal: "session_resume".to_string(),
                                choice,
                            }
                        }
                    };
                }
                _ => {
                    self.modal = Some(modal);
                    return TuiAction::None;
                }
            }
        }

        // Standard composer keybindings.
        match key.code {
            KeyCode::Enter => {
                if key.modifiers.contains(KeyModifiers::SHIFT)
                    || key.modifiers.contains(KeyModifiers::ALT)
                {
                    self.composer.insert_newline();
                    return TuiAction::None;
                }
                let Some(submitted) = self.composer.submit() else {
                    return TuiAction::None;
                };
                if let Some(shell_cmd) = ComposerState::parse_shell_escape(&submitted) {
                    self.status_notice = format!("Shell escape: {shell_cmd}");
                    return TuiAction::RunShellEscape(shell_cmd);
                }
                if submitted.eq_ignore_ascii_case("/redraw") {
                    self.status_notice = "Full redraw requested (/redraw)".to_string();
                    return TuiAction::Redraw;
                }
                if submitted.eq_ignore_ascii_case("/think") {
                    self.show_thinking = !self.show_thinking;
                    self.status_notice = format!(
                        "Thinking blocks: {}",
                        if self.show_thinking {
                            "EXPANDED"
                        } else {
                            "COLLAPSED"
                        }
                    );
                    return TuiAction::None;
                }
                if submitted.starts_with('/') {
                    self.slash_state.message_count = self.transcript.len();
                    if let Some(outcome) = dispatch_slash_command(&submitted, &mut self.slash_state)
                    {
                        if let SlashOutcome::Exit = outcome {
                            self.should_quit = true;
                            return TuiAction::Quit;
                        }
                        if self.slash_state.skin != self.skin.name {
                            self.set_skin(&self.slash_state.skin.clone());
                        }
                        return TuiAction::Slash(outcome);
                    }
                }
                self.transcript.push(TranscriptEntry {
                    role: "user".to_string(),
                    text: submitted.clone(),
                    thinking: None,
                });
                self.scroll_offset = 0;
                self.auto_follow = true;
                TuiAction::SubmitPrompt(submitted)
            }
            KeyCode::Tab => {
                let suggestions = self.composer.slash_suggestions();
                if let Some((name, _)) = suggestions.first() {
                    self.composer.set_buffer(format!("/{name} "));
                }
                TuiAction::None
            }
            KeyCode::Backspace => {
                self.composer.backspace();
                TuiAction::None
            }
            KeyCode::Delete => {
                self.composer.delete();
                TuiAction::None
            }
            KeyCode::Left => {
                self.composer.move_left();
                TuiAction::None
            }
            KeyCode::Right => {
                self.composer.move_right();
                TuiAction::None
            }
            KeyCode::Home => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    self.scroll_to_top();
                } else {
                    self.composer.move_home();
                }
                TuiAction::None
            }
            KeyCode::End => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    self.scroll_to_bottom();
                } else {
                    self.composer.move_end();
                }
                TuiAction::None
            }
            KeyCode::Up => {
                if key.modifiers.contains(KeyModifiers::SHIFT) {
                    self.scroll_up(3);
                } else {
                    self.composer.history_prev();
                }
                TuiAction::None
            }
            KeyCode::Down => {
                if key.modifiers.contains(KeyModifiers::SHIFT) {
                    self.scroll_down(3);
                } else {
                    self.composer.history_next();
                }
                TuiAction::None
            }
            KeyCode::PageUp => {
                self.scroll_up(5);
                TuiAction::None
            }
            KeyCode::PageDown => {
                self.scroll_down(5);
                TuiAction::None
            }
            KeyCode::Char(c) => {
                self.composer.insert_char(c);
                TuiAction::None
            }
            _ => TuiAction::None,
        }
    }
}

/// RAII terminal restore guard ensuring raw mode and alternate screen are ALWAYS restored
/// on normal exit, early error return, or panic (Wave 4 Bug #4).
struct TerminalRestoreGuard;

impl Drop for TerminalRestoreGuard {
    fn drop(&mut self) {
        hermes_types::redaction::set_log_file_redirect(None);
        let _ = disable_raw_mode();
        let mut out = io::stdout();
        let _ = execute!(
            out,
            DisableMouseCapture,
            LeaveAlternateScreen,
            crossterm::cursor::Show
        );
    }
}

/// Run the live, fully async, non-blocking `ratatui` + `crossterm` event loop connected to `AIAgent`.
#[allow(clippy::too_many_arguments)]
pub async fn run_interactive_tui(
    agent: AIAgent,
    paths: HermesPaths,
    mut cfg: HermesConfig,
    approval_gate: Arc<HermesApprovalGate>,
    skin_name: Option<&str>,
    slash_state: SlashSessionState,
    mut modal_rx: Option<mpsc::UnboundedReceiver<TuiModalRequest>>,
) -> Result<(), String> {
    // Redirect all `log_stderr` output to `$HERMES_HOME/logs/tui.log` while TUI owns alternate screen (Wave 6).
    hermes_types::redaction::set_log_file_redirect(Some(paths.home().join("logs").join("tui.log")));
    enable_raw_mode().map_err(|e| format!("failed to enable raw mode: {e}"))?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)
        .map_err(|e| format!("failed to enter alternate screen: {e}"))?;
    let _restore_guard = TerminalRestoreGuard;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal =
        Terminal::new(backend).map_err(|e| format!("failed to init ratatui terminal: {e}"))?;

    let mut app = TuiApp::new(skin_name, TerminalPolarity::Dark, slash_state);
    let interrupts = Arc::clone(&agent.interrupts);
    let cwd = agent.config.cwd.clone();

    let (turn_tx, mut turn_rx) = mpsc::unbounded_channel::<TurnEvent>();
    let mut agent = agent;
    agent.set_turn_events(Some(turn_tx));
    let shared_agent = Arc::new(AsyncMutex::new(agent));

    let spawn_prompt = |prompt: String, shared: Arc<AsyncMutex<AIAgent>>, app: &mut TuiApp| {
        app.turn_in_flight = true;
        app.tool_lane.clear();
        app.status_notice = "Streaming... (Ctrl+C to interrupt)".to_string();
        tokio::spawn(async move {
            let mut guard = shared.lock().await;
            if let Err(e) = guard.run_conversation(&prompt).await {
                guard.emit_turn_event(TurnEvent::TurnError(e.to_string()));
            }
        });
    };

    let run_res: Result<(), String> = async {
        while !app.should_quit {
            // 1. Drain all pending TurnEvents without blocking.
            while let Ok(ev) = turn_rx.try_recv() {
                let finished =
                    matches!(ev, TurnEvent::TurnFinished { .. } | TurnEvent::TurnError(_));
                app.apply_turn_event(ev);
                if finished && !app.slash_state.queued_prompts.is_empty() {
                    let next = app.slash_state.queued_prompts.remove(0);
                    app.transcript.push(TranscriptEntry {
                        role: "user".to_string(),
                        text: next.clone(),
                        thinking: None,
                    });
                    spawn_prompt(next, Arc::clone(&shared_agent), &mut app);
                }
            }

            // 2. Drain any pending modal requests (Approval / Clarify / SessionResume).
            if let Some(ref mut rx) = modal_rx
                && app.modal.is_none()
                && let Ok(req) = rx.try_recv()
            {
                app.open_modal_request(req);
            }

            // 3. Draw current frame.
            terminal
                .draw(|f| render::render_tui(f, &app))
                .map_err(|e| format!("TUI render failed: {e}"))?;

            // 4. Non-blocking keyboard & mouse poll (20ms).
            if event::poll(Duration::from_millis(20)).unwrap_or(false)
                && let Ok(ev) = event::read()
            {
                let action = match ev {
                    Event::Mouse(mouse) => app.handle_mouse_event(mouse),
                    Event::Key(key) => {
                        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                            continue;
                        }
                        app.handle_key_event(key)
                    }
                    _ => TuiAction::None,
                };
                match action {
                    TuiAction::Quit => break,
                    TuiAction::Interrupt => {
                        interrupts.interrupt(Some("Ctrl+C"), false).await;
                        app.status_notice = "Interrupt signalled (Ctrl+C)".to_string();
                    }
                    TuiAction::Redraw => {
                        let _ = terminal.clear();
                        app.status_notice = "Screen redrawn (Ctrl+L)".to_string();
                    }
                    TuiAction::ModalDecision { modal, choice } => {
                        app.resolve_modal_decision(&modal, &choice);
                    }
                    TuiAction::RunShellEscape(cmd) => {
                        let output = run_shell_escape(&cmd, &cwd).await;
                        app.transcript.push(TranscriptEntry {
                            role: "system".to_string(),
                            text: output,
                            thinking: None,
                        });
                    }
                    TuiAction::SubmitPrompt(prompt) => {
                        if app.turn_in_flight {
                            app.slash_state.queued_prompts.push(prompt);
                            app.status_notice = format!(
                                "Queued prompt (#{}) — will run after current turn",
                                app.slash_state.queued_prompts.len()
                            );
                        } else {
                            spawn_prompt(prompt, Arc::clone(&shared_agent), &mut app);
                        }
                    }
                    TuiAction::Slash(outcome) => {
                        match outcome {
                            SlashOutcome::Exit => break,
                            SlashOutcome::ClearHistory => {
                                if !app.turn_in_flight {
                                    shared_agent.lock().await.messages.clear();
                                    app.transcript.clear();
                                    app.status_notice = "Started fresh session".to_string();
                                }
                            }
                            SlashOutcome::CompactNow => {
                                if !app.turn_in_flight {
                                    let res = shared_agent.lock().await.compact_now().await;
                                    let msg = match res {
                                        Ok((b, a)) => {
                                            format!("Compacted context: {b} -> {a} messages.")
                                        }
                                        Err(e) => format!("Compaction error: {e}"),
                                    };
                                    app.transcript.push(TranscriptEntry {
                                        role: "system".to_string(),
                                        text: msg,
                                        thinking: None,
                                    });
                                }
                            }
                            SlashOutcome::UndoTurns(n) => {
                                if !app.turn_in_flight {
                                    let mut guard = shared_agent.lock().await;
                                    let drop_count = (n * 2).min(guard.messages.len());
                                    let new_len = guard.messages.len().saturating_sub(drop_count);
                                    guard.messages.truncate(new_len);
                                    app.status_notice = format!("Undid {n} turn(s)");
                                }
                            }
                            SlashOutcome::StopTurn => {
                                interrupts.interrupt(Some("/stop"), false).await;
                                app.status_notice = "Stopped active turn".to_string();
                            }
                            SlashOutcome::Steer(text) => {
                                interrupts.steer(text.clone());
                                app.status_notice = format!("Steered active turn: {text}");
                            }
                            SlashOutcome::ForwardAsPrompt(prompt) => {
                                if app.turn_in_flight {
                                    app.slash_state.queued_prompts.push(prompt);
                                } else {
                                    spawn_prompt(prompt, Arc::clone(&shared_agent), &mut app);
                                }
                            }
                            SlashOutcome::Output(msg) => {
                                // Sync model, reasoning_effort, and yolo (ON and OFF!)
                                if !app.turn_in_flight {
                                    let mut guard = shared_agent.lock().await;
                                    guard.config.model = app.slash_state.model.clone();
                                    guard.config.reasoning_effort = app
                                        .slash_state
                                        .reasoning
                                        .as_deref()
                                        .and_then(ReasoningEffort::parse_str);
                                    // If a rich runtime command was entered, execute it now.
                                    if let Some(last_cmd) = app.composer.history.last().cloned()
                                        && last_cmd.starts_with('/')
                                        && let Some(SlashOutcome::Output(rich)) =
                                            apply_slash_runtime(
                                                &last_cmd,
                                                &mut app.slash_state,
                                                &mut guard,
                                                &paths,
                                                &mut cfg,
                                                &approval_gate,
                                            )
                                            .await
                                    {
                                        app.transcript.push(TranscriptEntry {
                                            role: "system".to_string(),
                                            text: rich,
                                            thinking: None,
                                        });
                                        continue;
                                    }
                                }
                                approval_gate.set_mode(if app.slash_state.yolo {
                                    ApprovalMode::Yolo
                                } else {
                                    ApprovalMode::Manual
                                });
                                app.transcript.push(TranscriptEntry {
                                    role: "system".to_string(),
                                    text: msg,
                                    thinking: None,
                                });
                            }
                        }
                    }
                    TuiAction::None => {}
                }
            }
        }
        Ok(())
    }
    .await;

    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
    let _ = terminal.show_cursor();
    run_res
}
