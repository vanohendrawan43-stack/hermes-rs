//! Self-improving loop: per-turn background memory/skill review signals
//! (`agent/review_signals.py`) and 7-day inactivity archive-only skill curator
//! with pre-run `tar.gz` backup (`agent/curator.py`, `agent/curator_backup.py`).

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::Compression;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use tar::Builder;

use crate::MemoryResult;
use crate::fs_utils::atomic_write_text;
use crate::skills::{EXCLUDED_SKILL_DIRS, SkillUsageStore};

/// Per-turn counters triggering background memory & skill reviews (`agent/review_signals.py`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewSignals {
    pub memory_nudge_interval: usize,
    pub skill_nudge_interval: usize,
    turns_since_memory: usize,
    iters_since_skill: usize,
}

impl ReviewSignals {
    pub fn new(memory_nudge_interval: usize, skill_nudge_interval: usize) -> Self {
        Self {
            memory_nudge_interval,
            skill_nudge_interval,
            turns_since_memory: 0,
            iters_since_skill: 0,
        }
    }

    pub fn record_user_turn(&mut self) {
        self.turns_since_memory += 1;
    }

    pub fn record_tool_iteration(&mut self) {
        self.iters_since_skill += 1;
    }

    pub fn reset_memory_counter(&mut self) {
        self.turns_since_memory = 0;
    }

    pub fn reset_skill_counter(&mut self) {
        self.iters_since_skill = 0;
    }

    pub fn should_review_memory(&self) -> bool {
        self.memory_nudge_interval > 0 && self.turns_since_memory >= self.memory_nudge_interval
    }

    pub fn should_review_skill(&self) -> bool {
        self.skill_nudge_interval > 0 && self.iters_since_skill >= self.skill_nudge_interval
    }
}

/// Configuration for `SkillCurator` matching `agent/curator.py` defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct CuratorConfig {
    pub enabled: bool,
    pub interval_hours: f64,
    pub min_idle_hours: f64,
    pub stale_after_days: f64,
    pub archive_after_days: f64,
}

impl Default for CuratorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_hours: 168.0, // 7 days
            min_idle_hours: 2.0,
            stale_after_days: 14.0,
            archive_after_days: 30.0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CuratorReport {
    pub backup_path: Option<PathBuf>,
    pub marked_stale: Vec<String>,
    pub archived: Vec<String>,
}

/// Archive-only inactivity skill curator (never deletes; always backs up to `tar.gz` first).
pub struct SkillCurator {
    skills_root: PathBuf,
    config: CuratorConfig,
}

impl SkillCurator {
    pub fn new(skills_root: impl Into<PathBuf>, config: CuratorConfig) -> Self {
        Self {
            skills_root: skills_root.into(),
            config,
        }
    }

    /// Create a pre-run `.tar.gz` backup of `<skills_root>` inside `.curator_backups/`.
    pub fn create_backup(&self) -> MemoryResult<PathBuf> {
        let backups_dir = self.skills_root.join(".curator_backups");
        fs::create_dir_all(&backups_dir)?;
        let ts = unix_now() as u64;
        let archive_path = backups_dir.join(format!("skills_backup_{ts}.tar.gz"));

        let file = File::create(&archive_path)?;
        let enc = GzEncoder::new(file, Compression::default());
        let mut tar = Builder::new(enc);

        if let Ok(rd) = fs::read_dir(&self.skills_root) {
            for entry in rd.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if EXCLUDED_SKILL_DIRS.contains(&name) || name.starts_with('.') {
                    continue;
                }
                if path.is_dir() {
                    tar.append_dir_all(name, &path)?;
                } else if path.is_file() {
                    tar.append_path_with_name(&path, name)?;
                }
            }
        }
        let enc = tar.into_inner()?;
        enc.finish()?;
        Ok(archive_path)
    }

    /// Run a curator pass at timestamp `now_secs` (never deletes; only moves eligible
    /// unpinned agent-created skills into `.archive/`).
    pub fn run_pass(&self, now_secs: f64) -> MemoryResult<CuratorReport> {
        if !self.config.enabled || !self.skills_root.exists() {
            return Ok(CuratorReport::default());
        }

        let usage_store = SkillUsageStore::new(&self.skills_root);
        let mut usage = usage_store.load()?;
        let mut report = CuratorReport::default();

        let stale_cutoff = now_secs - self.config.stale_after_days * 86_400.0;
        let archive_cutoff = now_secs - self.config.archive_after_days * 86_400.0;

        let mut to_archive = Vec::new();
        for (name, rec) in &mut usage {
            // Protect pinned and bundled/hub skills.
            if rec.pinned || matches!(rec.origin.as_deref(), Some("bundled" | "hub")) {
                continue;
            }
            if rec.last_activity_at <= archive_cutoff && rec.state != "archived" {
                to_archive.push(name.clone());
            } else if rec.last_activity_at <= stale_cutoff && rec.state == "active" {
                rec.state = "stale".to_string();
                report.marked_stale.push(name.clone());
            }
        }

        if !to_archive.is_empty() {
            report.backup_path = Some(self.create_backup()?);
            let archive_dir = self.skills_root.join(".archive");
            fs::create_dir_all(&archive_dir)?;

            for name in to_archive {
                let src = self.skills_root.join(&name);
                if src.is_dir() {
                    let dst = archive_dir.join(&name);
                    if dst.exists() {
                        let _ = fs::remove_dir_all(&dst);
                    }
                    fs::rename(&src, &dst)?;
                    if let Some(rec) = usage.get_mut(&name) {
                        rec.state = "archived".to_string();
                    }
                    report.archived.push(name);
                }
            }
        }

        usage_store.save(&usage)?;
        let state_path = self.skills_root.join(".curator_state");
        atomic_write_text(&state_path, &format!("{now_secs:.0}\n"), "curator_")?;
        Ok(report)
    }

    pub fn skills_root(&self) -> &Path {
        &self.skills_root
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}
