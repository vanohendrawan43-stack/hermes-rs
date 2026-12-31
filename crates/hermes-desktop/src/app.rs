//! Top-level `eframe::App` state and main layout shell for `hermes-desktop`.

#![cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]

use std::collections::BTreeMap;
use std::path::PathBuf;

use hermes_core::agent::TurnEvent;
use hermes_dashboard::approvals::PendingApproval;
use hermes_dashboard::telemetry::TelemetryEvent;
use hermes_types::config::RouterConfig;
use hermes_types::paths::HermesPaths;
use hermes_types::traits::CronJobRecord;

use crate::backend::{
    BackendBridge, BackendEvent, BudgetDashboardData, McpServerRow, PendingChatAttachment,
    ProfileInfo, SessionSummary, SettingsData, SkillItem, UiCommand, spawn_backend_worker,
};
use crate::files_core::{FileContentKind, ReadWorkspaceFile, WorkspaceEntry};
use crate::kanban_core::KanbanTask;
use crate::prefs::{DesktopPrefs, ThemeMode};
use crate::theme::{ThemePalette, apply_theme, install_system_fonts};
use crate::toast::ToastManager;
use crate::views;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    Chat,
    Kanban,
    Files,
    Memory,
    Skills,
    CostRouter,
    CronApprovals,
    Mcp,
    Telemetry,
    Settings,
}

#[derive(Debug, Clone)]
pub struct ToolPillUi {
    pub call_id: String,
    pub name: String,
    pub status: String,
    pub latency_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ChatMessageUi {
    pub role: String,
    pub content: String,
    pub reasoning: String,
    pub tools: Vec<ToolPillUi>,
}

#[derive(Debug, Clone, Default)]
pub struct NewProfileModal {
    pub open: bool,
    pub name: String,
    pub model: String,
    pub soul_md: String,
}

#[derive(Debug, Clone)]
pub struct NewTaskModal {
    pub open: bool,
    pub title: String,
    pub description: String,
    pub status: String,
    pub priority: String,
    pub labels: String,
}

impl Default for NewTaskModal {
    fn default() -> Self {
        Self {
            open: false,
            title: String::new(),
            description: String::new(),
            status: "todo".to_string(),
            priority: "medium".to_string(),
            labels: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct TaskDetailModal {
    pub task_id: Option<String>,
    pub title: String,
    pub description: String,
    pub status: String,
    pub priority: String,
    pub labels: String,
    pub comment_draft: String,
}

#[derive(Debug, Clone, Default)]
pub struct NewFileModal {
    pub open: bool,
    pub rel_path: String,
    pub content: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemorySubTab {
    Soul,
    Memory,
    User,
}

#[derive(Debug, Clone, Default)]
pub struct McpFormState {
    pub name: String,
    pub transport: String,
    pub command: String,
    pub args: String,
    pub url: String,
    pub bearer_token: String,
    pub enabled: bool,
    pub deferred: bool,
}

pub struct HermesDesktopApp {
    pub root_paths: HermesPaths,
    pub prefs: DesktopPrefs,
    pub palette: ThemePalette,
    pub bridge: BackendBridge,
    pub toasts: ToastManager,
    pub active_tab: ActiveTab,

    // Workspace & profile state
    pub active_profile: String,
    pub profiles: Vec<ProfileInfo>,
    pub active_model: String,
    pub workspace_dir: PathBuf,
    pub mcp_count: usize,
    pub router_enabled: bool,

    // Chat state
    pub sessions: Vec<SessionSummary>,
    pub active_session_id: String,
    pub messages: Vec<ChatMessageUi>,
    pub chat_input: String,
    pub pending_attachments: Vec<PendingChatAttachment>,
    pub is_streaming: bool,
    pub scroll_chat_to_bottom: bool,

    // Kanban state
    pub kanban_tasks: Vec<KanbanTask>,
    pub new_task_modal: NewTaskModal,
    pub task_detail_modal: TaskDetailModal,

    // Files state
    pub files_rel_dir: String,
    pub files_entries: Vec<WorkspaceEntry>,
    pub opened_file: Option<ReadWorkspaceFile>,
    pub file_editor_buf: String,
    pub file_md_preview: bool,
    pub file_csv_table_mode: bool,
    pub new_file_modal: NewFileModal,

    // Memory & Skills state
    pub memory_subtab: MemorySubTab,
    pub soul_buf: String,
    pub memory_buf: String,
    pub user_buf: String,
    pub memory_new_entry: String,
    pub skills: Vec<SkillItem>,
    pub selected_skill: Option<String>,
    pub skill_editor_name: String,
    pub skill_editor_buf: String,

    // Cost & Router state
    pub budget_data: BudgetDashboardData,
    pub router_cfg: RouterConfig,
    pub router_fast_buf: String,
    pub router_balanced_buf: String,
    pub router_frontier_buf: String,

    // Cron & Approvals state
    pub cron_jobs: Vec<CronJobRecord>,
    pub pending_approvals: Vec<PendingApproval>,
    pub cron_name_buf: String,
    pub cron_schedule_buf: String,
    pub cron_prompt_buf: String,

    // MCP state
    pub mcp_servers: Vec<McpServerRow>,
    pub mcp_form: McpFormState,
    pub mcp_test_results: BTreeMap<String, (bool, Vec<String>, Option<String>)>,

    // Telemetry state
    pub telemetry_events: Vec<TelemetryEvent>,

    // Settings state
    pub settings: SettingsData,
    pub env_key_buf: String,
    pub env_val_buf: String,

    // Modals
    pub new_profile_modal: NewProfileModal,
}

impl HermesDesktopApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        root_paths: HermesPaths,
        profile_override: Option<String>,
        workspace_override: Option<PathBuf>,
        model_override: Option<String>,
    ) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        install_system_fonts(&cc.egui_ctx);
        let prefs = DesktopPrefs::load(root_paths.home());
        let palette = apply_theme(&cc.egui_ctx, prefs.theme);
        let initial_profile = profile_override.unwrap_or_else(|| prefs.last_profile.clone());

        let bridge = spawn_backend_worker(
            cc.egui_ctx.clone(),
            root_paths.clone(),
            initial_profile.clone(),
            workspace_override,
            model_override,
        );

        Self {
            root_paths,
            prefs,
            palette,
            bridge,
            toasts: ToastManager::default(),
            active_tab: ActiveTab::Chat,
            active_profile: initial_profile,
            profiles: Vec::new(),
            active_model: String::new(),
            workspace_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            mcp_count: 0,
            router_enabled: false,
            sessions: Vec::new(),
            active_session_id: String::new(),
            messages: Vec::new(),
            chat_input: String::new(),
            pending_attachments: Vec::new(),
            is_streaming: false,
            scroll_chat_to_bottom: false,
            kanban_tasks: Vec::new(),
            new_task_modal: NewTaskModal::default(),
            task_detail_modal: TaskDetailModal::default(),
            files_rel_dir: String::new(),
            files_entries: Vec::new(),
            opened_file: None,
            file_editor_buf: String::new(),
            file_md_preview: true,
            file_csv_table_mode: true,
            new_file_modal: NewFileModal::default(),
            memory_subtab: MemorySubTab::Soul,
            soul_buf: String::new(),
            memory_buf: String::new(),
            user_buf: String::new(),
            memory_new_entry: String::new(),
            skills: Vec::new(),
            selected_skill: None,
            skill_editor_name: String::new(),
            skill_editor_buf: String::new(),
            budget_data: BudgetDashboardData::default(),
            router_cfg: RouterConfig::default(),
            router_fast_buf: String::new(),
            router_balanced_buf: String::new(),
            router_frontier_buf: String::new(),
            cron_jobs: Vec::new(),
            pending_approvals: Vec::new(),
            cron_name_buf: String::new(),
            cron_schedule_buf: "0 9 * * *".to_string(),
            cron_prompt_buf: String::new(),
            mcp_servers: Vec::new(),
            mcp_form: McpFormState {
                transport: "stdio".to_string(),
                enabled: true,
                ..Default::default()
            },
            mcp_test_results: BTreeMap::new(),
            telemetry_events: Vec::new(),
            settings: SettingsData {
                model_default: String::new(),
                model_provider: String::new(),
                max_spawn_depth: 2,
                max_concurrent_children: 3,
                semantic_enabled: false,
                os_sandbox_enabled: false,
                budget_enabled: false,
                daily_limit: String::new(),
                monthly_limit: String::new(),
                session_limit: String::new(),
                env_entries: Vec::new(),
            },
            env_key_buf: String::new(),
            env_val_buf: String::new(),
            new_profile_modal: NewProfileModal::default(),
        }
    }

    pub fn send_cmd(&self, cmd: UiCommand) {
        let _ = self.bridge.cmd_tx.send(cmd);
    }

    pub fn toggle_theme(&mut self, ctx: &egui::Context) {
        self.prefs.theme = match self.prefs.theme {
            ThemeMode::Light => ThemeMode::Dark,
            ThemeMode::Dark => ThemeMode::Light,
        };
        self.palette = apply_theme(ctx, self.prefs.theme);
        if let Err(err) = self.prefs.save(self.root_paths.home()) {
            self.toasts.push(format!("Theme save failed: {err}"), true);
        }
    }

    pub fn switch_tab(&mut self, tab: ActiveTab) {
        self.active_tab = tab;
        match tab {
            ActiveTab::Chat => {}
            ActiveTab::Kanban => self.send_cmd(UiCommand::RefreshKanban),
            ActiveTab::Files => self.send_cmd(UiCommand::ListFiles(self.files_rel_dir.clone())),
            ActiveTab::Memory => self.send_cmd(UiCommand::LoadMemory),
            ActiveTab::Skills => self.send_cmd(UiCommand::LoadSkills),
            ActiveTab::CostRouter => self.send_cmd(UiCommand::LoadBudgetAndRouter),
            ActiveTab::CronApprovals => self.send_cmd(UiCommand::LoadCronAndApprovals),
            ActiveTab::Mcp => self.send_cmd(UiCommand::LoadMcp),
            ActiveTab::Telemetry => {}
            ActiveTab::Settings => self.send_cmd(UiCommand::LoadSettings),
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.bridge.ev_rx.try_recv() {
            match ev {
                BackendEvent::Toast { message, is_error } => {
                    self.toasts.push(message, is_error);
                }
                BackendEvent::ProfilesLoaded {
                    active_profile,
                    profiles,
                    active_model,
                    workspace_dir,
                    mcp_count,
                    router_enabled,
                } => {
                    self.active_profile = active_profile.clone();
                    self.profiles = profiles;
                    self.active_model = active_model;
                    self.workspace_dir = workspace_dir;
                    self.mcp_count = mcp_count;
                    self.router_enabled = router_enabled;
                    if self.prefs.last_profile != active_profile {
                        self.prefs.last_profile = active_profile;
                        let _ = self.prefs.save(self.root_paths.home());
                    }
                }
                BackendEvent::SessionsLoaded(sessions) => {
                    self.sessions = sessions;
                }
                BackendEvent::SessionSelected {
                    session_id,
                    messages,
                } => {
                    self.active_session_id = session_id;
                    self.messages = messages
                        .into_iter()
                        .map(|m| ChatMessageUi {
                            role: m.role,
                            content: m.content,
                            reasoning: m.reasoning,
                            tools: Vec::new(),
                        })
                        .collect();
                    self.scroll_chat_to_bottom = true;
                }
                BackendEvent::TurnEvent(te) => {
                    self.apply_turn_event(te);
                }
                BackendEvent::TurnCompleted => {
                    self.is_streaming = false;
                }
                BackendEvent::KanbanLoaded(tasks) => {
                    self.kanban_tasks = tasks;
                }
                BackendEvent::FilesListed {
                    rel_dir,
                    entries,
                    workspace_root,
                } => {
                    self.files_rel_dir = rel_dir;
                    self.files_entries = entries;
                    self.workspace_dir = workspace_root;
                }
                BackendEvent::FileRead(file) => {
                    self.file_editor_buf = match &file.kind {
                        FileContentKind::Text(text) => text.clone(),
                        _ => String::new(),
                    };
                    self.opened_file = Some(file);
                }
                BackendEvent::MemoryLoaded { soul, memory, user } => {
                    self.soul_buf = soul;
                    self.memory_buf = memory;
                    self.user_buf = user;
                }
                BackendEvent::SkillsLoaded(skills) => {
                    self.skills = skills;
                    if self.selected_skill.is_none()
                        && let Some(first) = self.skills.first()
                    {
                        self.selected_skill = Some(first.name.clone());
                        self.skill_editor_name = first.name.clone();
                        self.skill_editor_buf = first.content.clone();
                    }
                }
                BackendEvent::BudgetAndRouterLoaded { budget, router } => {
                    self.budget_data = budget;
                    self.router_enabled = router.enabled;
                    self.router_fast_buf = router
                        .fast
                        .as_ref()
                        .map(|t| t.model.clone())
                        .unwrap_or_default();
                    self.router_balanced_buf = router
                        .balanced
                        .as_ref()
                        .map(|t| t.model.clone())
                        .unwrap_or_default();
                    self.router_frontier_buf = router
                        .frontier
                        .as_ref()
                        .map(|t| t.model.clone())
                        .unwrap_or_default();
                    self.router_cfg = router;
                }
                BackendEvent::CronAndApprovalsLoaded { jobs, approvals } => {
                    self.cron_jobs = jobs;
                    self.pending_approvals = approvals;
                }
                BackendEvent::McpLoaded(rows) => {
                    self.mcp_count = rows.iter().filter(|r| r.enabled).count();
                    self.mcp_servers = rows;
                }
                BackendEvent::McpTestResult {
                    name,
                    ok,
                    tools,
                    error,
                } => {
                    self.mcp_test_results.insert(name, (ok, tools, error));
                }
                BackendEvent::SettingsLoaded(s) => {
                    self.settings = s;
                }
                BackendEvent::TelemetryEvent(ev) => {
                    self.telemetry_events.push(ev);
                    if self.telemetry_events.len() > 200 {
                        let excess = self.telemetry_events.len() - 200;
                        self.telemetry_events.drain(0..excess);
                    }
                }
            }
        }
    }

    fn ensure_streaming_assistant_msg(&mut self) -> &mut ChatMessageUi {
        let needs_new = self
            .messages
            .last()
            .map(|m| m.role != "assistant")
            .unwrap_or(true);
        if needs_new {
            self.messages.push(ChatMessageUi {
                role: "assistant".to_string(),
                content: String::new(),
                reasoning: String::new(),
                tools: Vec::new(),
            });
        }
        // Safe because we just pushed when empty.
        let idx = self.messages.len().saturating_sub(1);
        &mut self.messages[idx]
    }

    fn apply_turn_event(&mut self, ev: TurnEvent) {
        match ev {
            TurnEvent::ThinkingDelta(delta) => {
                let msg = self.ensure_streaming_assistant_msg();
                msg.reasoning.push_str(&delta);
                self.scroll_chat_to_bottom = true;
            }
            TurnEvent::TextDelta(delta) => {
                let msg = self.ensure_streaming_assistant_msg();
                msg.content.push_str(&delta);
                self.scroll_chat_to_bottom = true;
            }
            TurnEvent::ToolStarted { call_id, name, .. } => {
                let msg = self.ensure_streaming_assistant_msg();
                if !msg.content.is_empty() && !msg.content.ends_with('\n') {
                    msg.content.push_str("\n\n");
                }
                msg.tools.push(ToolPillUi {
                    call_id,
                    name,
                    status: "running".to_string(),
                    latency_ms: None,
                });
                self.scroll_chat_to_bottom = true;
            }
            TurnEvent::ToolFinished {
                call_id,
                name,
                ok,
                latency_ms,
            } => {
                let msg = self.ensure_streaming_assistant_msg();
                if let Some(pill) = msg.tools.iter_mut().find(|p| p.call_id == call_id) {
                    pill.status = if ok {
                        "ok".to_string()
                    } else {
                        "err".to_string()
                    };
                    pill.latency_ms = Some(latency_ms);
                } else {
                    msg.tools.push(ToolPillUi {
                        call_id,
                        name,
                        status: if ok {
                            "ok".to_string()
                        } else {
                            "err".to_string()
                        },
                        latency_ms: Some(latency_ms),
                    });
                }
                self.scroll_chat_to_bottom = true;
            }
            TurnEvent::TurnFinished { final_text, .. } => {
                let msg = self.ensure_streaming_assistant_msg();
                if !final_text.trim().is_empty() {
                    msg.content = final_text;
                }
                self.is_streaming = false;
                self.scroll_chat_to_bottom = true;
            }
            TurnEvent::TurnError(err) => {
                self.is_streaming = false;
                self.toasts.push(format!("Agent error: {err}"), true);
            }
            TurnEvent::SubagentUpdate { .. } => {}
        }
    }

    fn render_new_profile_modal(&mut self, ctx: &egui::Context) {
        if !self.new_profile_modal.open {
            return;
        }
        let mut open = self.new_profile_modal.open;
        egui::Window::new("Create Agent Profile")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .fixed_size(egui::vec2(420.0, 300.0))
            .show(ctx, |ui| {
                ui.label("Profile Name (e.g. coding, research)");
                ui.text_edit_singleline(&mut self.new_profile_modal.name);
                ui.add_space(6.0);
                ui.label("Default Model (optional)");
                ui.text_edit_singleline(&mut self.new_profile_modal.model);
                ui.add_space(6.0);
                ui.label("SOUL.md Persona (optional)");
                ui.add(
                    egui::TextEdit::multiline(&mut self.new_profile_modal.soul_md)
                        .desired_rows(5)
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        self.new_profile_modal.open = false;
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("Create Profile")
                                    .color(self.palette.accent_text),
                            )
                            .fill(self.palette.accent),
                        )
                        .clicked()
                    {
                        let name = self.new_profile_modal.name.trim().to_string();
                        if !name.is_empty() {
                            self.send_cmd(UiCommand::CreateProfile {
                                name,
                                model: self.new_profile_modal.model.trim().to_string(),
                                soul_md: self.new_profile_modal.soul_md.clone(),
                            });
                            self.new_profile_modal = NewProfileModal::default();
                        }
                    }
                });
            });
        if !open {
            self.new_profile_modal.open = false;
        }
    }
}

impl eframe::App for HermesDesktopApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events();

        views::sidebar::render_sidebar(self, ctx);

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(self.palette.bg).inner_margin(16))
            .show(ctx, |ui| match self.active_tab {
                ActiveTab::Chat => views::chat::render_chat(self, ui),
                ActiveTab::Kanban => views::kanban::render_kanban(self, ui),
                ActiveTab::Files => views::files::render_files(self, ui),
                ActiveTab::Memory => views::memory_skills::render_memory(self, ui),
                ActiveTab::Skills => views::memory_skills::render_skills(self, ui),
                ActiveTab::CostRouter => views::ops::render_cost_router(self, ui),
                ActiveTab::CronApprovals => views::ops::render_cron_approvals(self, ui),
                ActiveTab::Mcp => views::ops::render_mcp(self, ui),
                ActiveTab::Telemetry => views::ops::render_telemetry(self, ui),
                ActiveTab::Settings => views::ops::render_settings(self, ui),
            });

        self.render_new_profile_modal(ctx);
        views::kanban::render_kanban_modals(self, ctx);
        views::files::render_new_file_modal(self, ctx);
        self.toasts.render(ctx, &self.palette);
    }
}
