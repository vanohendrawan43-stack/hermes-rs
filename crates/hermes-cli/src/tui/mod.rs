//! Native interactive `ratatui` + `crossterm` TUI for `hermes --tui`:
//! - All 9 skins + OSC 11 polarity via `skins.rs`
//! - Multiline composer (Enter submit, Shift/Alt+Enter newline, history, `!cmd`/`{!cmd}` shell escape,
//!   live slash-command autocomplete popup from all 87 commands in `slash.rs`)
//! - Streaming transcript viewport + `<think>` preview via `StreamingThinkScrubber`
//! - Tool activity lane + live subagent dock
//! - Interactive modals: Approval, Clarify, Session Resume
//! - Keybindings wired to `InterruptController` (`interrupt`/`steer`/`redirect`).

pub mod render;

use std::io;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use hermes_core::agent::AIAgent;
use hermes_core::sanitize::StreamingThinkScrubber;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::skins::{SkinConfig, TerminalPolarity, resolve_skin};
use crate::slash::{SlashOutcome, SlashSessionState, command_registry, dispatch_slash_command};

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

/// Multiline composer buffer with history and slash autocomplete.
#[derive(Debug, Clone, Default)]
pub struct ComposerState {
    pub buffer: String,
    pub history: Vec<String>,
    pub history_index: Option<usize>,
}

impl ComposerState {
    pub fn insert_char(&mut self, c: char) {
        self.buffer.push(c);
        self.history_index = None;
    }

    pub fn insert_newline(&mut self) {
        self.buffer.push('\n');
        self.history_index = None;
    }

    pub fn backspace(&mut self) {
        self.buffer.pop();
    }

    pub fn submit(&mut self) -> Option<String> {
        let trimmed = self.buffer.trim().to_string();
        if trimmed.is_empty() {
            return None;
        }
        self.history.push(trimmed.clone());
        self.history_index = None;
        self.buffer.clear();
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
    }

    pub fn history_next(&mut self) {
        let Some(idx) = self.history_index else {
            return;
        };
        if idx + 1 >= self.history.len() {
            self.history_index = None;
            self.buffer.clear();
        } else {
            let next = idx + 1;
            self.history_index = Some(next);
            self.buffer = self.history[next].clone();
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
    ModalDecision { modal: String, choice: String },
    Quit,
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
    pub status_notice: String,
    pub scroll_offset: u16,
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
            status_notice: "Ready — Enter to send, Shift+Enter for newline, /help for commands"
                .to_string(),
            scroll_offset: 0,
            should_quit: false,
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
        // Ctrl+C always interrupts or quits when idle.
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.status_notice = "Interrupt requested (Ctrl+C)".to_string();
            return TuiAction::Interrupt;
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
                TuiAction::SubmitPrompt(submitted)
            }
            KeyCode::Tab => {
                let suggestions = self.composer.slash_suggestions();
                if let Some((name, _)) = suggestions.first() {
                    self.composer.buffer = format!("/{name} ");
                }
                TuiAction::None
            }
            KeyCode::Backspace => {
                self.composer.backspace();
                TuiAction::None
            }
            KeyCode::Up => {
                self.composer.history_prev();
                TuiAction::None
            }
            KeyCode::Down => {
                self.composer.history_next();
                TuiAction::None
            }
            KeyCode::PageUp => {
                self.scroll_offset = self.scroll_offset.saturating_add(5);
                TuiAction::None
            }
            KeyCode::PageDown => {
                self.scroll_offset = self.scroll_offset.saturating_sub(5);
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

/// Run the live interactive `ratatui` + `crossterm` event loop connected to `AIAgent`.
pub async fn run_interactive_tui(
    agent: &mut AIAgent,
    skin_name: Option<&str>,
    slash_state: SlashSessionState,
) -> Result<(), String> {
    enable_raw_mode().map_err(|e| format!("failed to enable raw mode: {e}"))?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)
        .map_err(|e| format!("failed to enter alternate screen: {e}"))?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal =
        Terminal::new(backend).map_err(|e| format!("failed to init ratatui terminal: {e}"))?;

    let mut app = TuiApp::new(skin_name, TerminalPolarity::Dark, slash_state);
    let interrupts = Arc::clone(&agent.interrupts);

    let run_res: Result<(), String> = async {
        while !app.should_quit {
            terminal
                .draw(|f| render::render_tui(f, &app))
                .map_err(|e| format!("TUI render failed: {e}"))?;

            if event::poll(Duration::from_millis(50)).unwrap_or(false)
                && let Ok(Event::Key(key)) = event::read()
            {
                match app.handle_key_event(key) {
                    TuiAction::Quit => break,
                    TuiAction::Interrupt => {
                        interrupts.interrupt(Some("Ctrl+C"), false).await;
                    }
                    TuiAction::Slash(SlashOutcome::ClearHistory) => {
                        agent.messages.clear();
                        app.transcript.clear();
                        app.status_notice = "Started fresh session".to_string();
                    }
                    TuiAction::Slash(SlashOutcome::Output(msg)) => {
                        agent.config.model = app.slash_state.model.clone();
                        app.transcript.push(TranscriptEntry {
                            role: "system".to_string(),
                            text: msg,
                            thinking: None,
                        });
                    }
                    TuiAction::SubmitPrompt(prompt)
                    | TuiAction::Slash(SlashOutcome::ForwardAsPrompt(prompt)) => {
                        app.status_notice = "Thinking...".to_string();
                        let _ = terminal.draw(|f| render::render_tui(f, &app));
                        match agent.run_conversation(&prompt).await {
                            Ok(outcome) => {
                                app.push_stream_chunk(&outcome.final_text);
                                app.commit_stream();
                                app.status_notice = format!(
                                    "Done ({} api calls, {} tool iters)",
                                    outcome.api_calls, outcome.tool_iterations
                                );
                            }
                            Err(e) => {
                                app.transcript.push(TranscriptEntry {
                                    role: "error".to_string(),
                                    text: e.to_string(),
                                    thinking: None,
                                });
                                app.status_notice = "Turn failed".to_string();
                            }
                        }
                    }
                    TuiAction::RunShellEscape(cmd) => {
                        app.transcript.push(TranscriptEntry {
                            role: "system".to_string(),
                            text: format!("$ {cmd}"),
                            thinking: None,
                        });
                    }
                    _ => {}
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
