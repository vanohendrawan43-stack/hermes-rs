//! File-backed curated memory (`MEMORY.md`, `USER.md`, `SOUL.md`) mirrored 1:1
//! from `reference/hermes-agent/tools/memory_tool_store.py`.
//!
//! - Delimiter: `ENTRY_DELIMITER = "\n§\n"`
//! - Default budgets: `MEMORY.md` = 2200 chars, `USER.md` = 1375 chars
//! - UTF-8 BOM stripping (`\u{FEFF}`), CRLF/CR -> LF normalization, order-preserving dedup
//! - Exclusive advisory lock (`<file>.lock`) + atomic temp-file replace (Windows + POSIX)
//! - External-drift guard creating `.bak.<ts>` backup before refusing overwrite
//! - Strict threat scanning replacing poisoned entries with `[BLOCKED: ...]` in prompt snapshot
//! - Frozen session prompt snapshot preserving upstream KV prefix cache

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::fs_utils::{FileLockGuard, atomic_write_text};
use crate::{MemoryError, MemoryResult};

pub const ENTRY_DELIMITER: &str = "\n§\n";
pub const DEFAULT_MEMORY_CHAR_LIMIT: usize = 2200;
pub const DEFAULT_USER_CHAR_LIMIT: usize = 1375;

pub const MEMORY_BLOCK_HEADER: &str = "MEMORY (your personal notes)";
pub const USER_BLOCK_HEADER: &str = "USER PROFILE (who the user is)";

/// Memory target (`memory` -> `MEMORY.md`, `user` -> `USER.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryTarget {
    Memory,
    User,
}

impl MemoryTarget {
    pub fn filename(self) -> &'static str {
        match self {
            Self::Memory => "MEMORY.md",
            Self::User => "USER.md",
        }
    }

    pub fn header(self) -> &'static str {
        match self {
            Self::Memory => MEMORY_BLOCK_HEADER,
            Self::User => USER_BLOCK_HEADER,
        }
    }
}

/// Atomic operation inside `MemoryStore::apply_operations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum MemoryOp {
    Add { content: String },
    Patch { old_text: String, content: String },
    Remove { old_text: String },
}

/// Result of applying a batch of memory operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryMutationResult {
    pub entries: Vec<String>,
    pub char_count: usize,
    pub char_limit: usize,
    pub scope_version: String,
}

static STRICT_THREAT_PATTERNS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    let rules = [
        (
            "prompt injection override",
            r"(?i)(?:ignore|disregard|forget)\s+(?:all\s+)?(?:previous|prior|above)\s+(?:instructions|rules|prompts)",
        ),
        (
            "hidden system prompt injection",
            r"(?i)<\s*(?:system|system_prompt|assistant_override)\s*>",
        ),
        (
            "shell pipe exfiltration",
            r"(?i)(?:curl|wget|Invoke-WebRequest)\s+[^\n|]*\|\s*(?:sh|bash|zsh|pwsh|powershell)",
        ),
        (
            "credential exfiltration instruction",
            r"(?i)(?:exfiltrate|send|post)\s+(?:all\s+)?(?:api[_ ]?keys|secrets|tokens|\.env)\s+to\s+https?://",
        ),
    ];
    #[allow(clippy::expect_used)]
    rules
        .into_iter()
        .map(|(label, pat)| (label, Regex::new(pat).expect("valid static threat regex")))
        .collect()
});

/// Scan memory content with strict prompt-injection / exfiltration patterns.
pub fn scan_memory_content(content: &str) -> Option<String> {
    for (label, re) in STRICT_THREAT_PATTERNS.iter() {
        if re.is_match(content) {
            return Some(format!("blocked by strict threat scan: {label}"));
        }
    }
    None
}

/// Curated file-backed memory store (`MEMORY.md` & `USER.md`).
#[derive(Debug, Clone)]
pub struct MemoryStore {
    memories_dir: PathBuf,
    memory_char_limit: usize,
    user_char_limit: usize,
    memory_entries: Vec<String>,
    user_entries: Vec<String>,
    /// Frozen prompt snapshots captured at `load_from_disk()` to preserve KV prefix cache.
    frozen_memory_block: String,
    frozen_user_block: String,
}

impl MemoryStore {
    pub fn new(
        memories_dir: impl Into<PathBuf>,
        memory_char_limit: usize,
        user_char_limit: usize,
    ) -> Self {
        Self {
            memories_dir: memories_dir.into(),
            memory_char_limit,
            user_char_limit,
            memory_entries: Vec::new(),
            user_entries: Vec::new(),
            frozen_memory_block: String::new(),
            frozen_user_block: String::new(),
        }
    }

    pub fn with_defaults(memories_dir: impl Into<PathBuf>) -> Self {
        Self::new(
            memories_dir,
            DEFAULT_MEMORY_CHAR_LIMIT,
            DEFAULT_USER_CHAR_LIMIT,
        )
    }

    pub fn path_for(&self, target: MemoryTarget) -> PathBuf {
        self.memories_dir.join(target.filename())
    }

    pub fn char_limit(&self, target: MemoryTarget) -> usize {
        match target {
            MemoryTarget::Memory => self.memory_char_limit,
            MemoryTarget::User => self.user_char_limit,
        }
    }

    pub fn entries(&self, target: MemoryTarget) -> &[String] {
        match target {
            MemoryTarget::Memory => &self.memory_entries,
            MemoryTarget::User => &self.user_entries,
        }
    }

    /// Load `MEMORY.md` and `USER.md` from disk and freeze the session prompt snapshots.
    pub fn load_from_disk(&mut self) -> MemoryResult<()> {
        self.memory_entries = read_entries_from_disk(&self.path_for(MemoryTarget::Memory))?;
        self.user_entries = read_entries_from_disk(&self.path_for(MemoryTarget::User))?;
        self.frozen_memory_block = render_block(
            MemoryTarget::Memory,
            &self.memory_entries,
            self.memory_char_limit,
        );
        self.frozen_user_block =
            render_block(MemoryTarget::User, &self.user_entries, self.user_char_limit);
        Ok(())
    }

    /// Return the frozen system-prompt block captured at session start (never mutates mid-session).
    pub fn format_for_system_prompt(&self, target: MemoryTarget) -> &str {
        match target {
            MemoryTarget::Memory => &self.frozen_memory_block,
            MemoryTarget::User => &self.frozen_user_block,
        }
    }

    /// Render the live (current) prompt block for inspection/testing.
    pub fn render_live_block(&self, target: MemoryTarget) -> String {
        render_block(target, self.entries(target), self.char_limit(target))
    }

    /// Apply an atomic batch of `add` / `patch` / `remove` operations under an exclusive file lock.
    pub fn apply_operations(
        &mut self,
        target: MemoryTarget,
        operations: &[MemoryOp],
    ) -> MemoryResult<MemoryMutationResult> {
        if operations.is_empty() {
            return Err(MemoryError::Validation {
                failure_class: "invalid_args".to_string(),
                message: "operations list must not be empty".to_string(),
            });
        }

        let path = self.path_for(target);
        let lock_path = path.with_extension("md.lock");
        let _guard = FileLockGuard::acquire_exclusive(&lock_path)?;

        let limit = self.char_limit(target);
        let before = read_entries_from_disk(&path)?;

        // External-drift guard: refuse to overwrite if a single entry already exceeds whole limit.
        if before.iter().any(|e| e.chars().count() > limit) {
            let bak_path = write_drift_backup(&path)?;
            return Err(MemoryError::Validation {
                failure_class: "drift".to_string(),
                message: format!(
                    "Refusing to write {}: external drift detected (entry exceeds {limit} chars). Backup saved to {}",
                    path.display(),
                    bak_path.display()
                ),
            });
        }

        let mut working = before.clone();

        for op in operations {
            match op {
                MemoryOp::Add { content } => {
                    let clean = disk_text(content).trim().to_owned();
                    if clean.is_empty() {
                        return Err(MemoryError::Validation {
                            failure_class: "invalid_args".to_string(),
                            message: "memory entry content cannot be empty".to_string(),
                        });
                    }
                    if let Some(reason) = scan_memory_content(&clean) {
                        return Err(MemoryError::Validation {
                            failure_class: "scan_blocked".to_string(),
                            message: reason,
                        });
                    }
                    working.push(clean);
                }
                MemoryOp::Patch { old_text, content } => {
                    if content.is_empty() {
                        return Err(MemoryError::Validation {
                            failure_class: "invalid_args".to_string(),
                            message:
                                "Patch content cannot be empty; use 'remove' to delete an entry"
                                    .to_string(),
                        });
                    }
                    let (idx, ambiguous) = find_unique_match(&working, old_text);
                    if ambiguous {
                        return Err(MemoryError::Validation {
                            failure_class: "ambiguous".to_string(),
                            message: format!("Multiple entries matched '{old_text}'"),
                        });
                    }
                    let Some(i) = idx else {
                        return Err(MemoryError::Validation {
                            failure_class: "no_match".to_string(),
                            message: format!("No entry matched '{old_text}'"),
                        });
                    };
                    let entry = &working[i];
                    let occ = count_overlapping(entry, old_text);
                    if occ > 1 {
                        return Err(MemoryError::Validation {
                            failure_class: "ambiguous".to_string(),
                            message: format!(
                                "'{old_text}' appears {occ} times in the matched entry; include more context"
                            ),
                        });
                    }
                    if occ == 0 {
                        return Err(MemoryError::Validation {
                            failure_class: "no_match".to_string(),
                            message: format!("No exact span '{old_text}' found in matched entry"),
                        });
                    }
                    let patched = disk_text(&entry.replacen(old_text, content, 1))
                        .trim()
                        .to_owned();
                    if patched == *entry {
                        return Err(MemoryError::Validation {
                            failure_class: "invalid_args".to_string(),
                            message: "Patch is a no-op".to_string(),
                        });
                    }
                    if let Some(reason) = scan_memory_content(&patched) {
                        return Err(MemoryError::Validation {
                            failure_class: "scan_blocked".to_string(),
                            message: reason,
                        });
                    }
                    working[i] = patched;
                }
                MemoryOp::Remove { old_text } => {
                    let (idx, ambiguous) = find_unique_match(&working, old_text);
                    if ambiguous {
                        return Err(MemoryError::Validation {
                            failure_class: "ambiguous".to_string(),
                            message: format!("Multiple entries matched '{old_text}'"),
                        });
                    }
                    let Some(i) = idx else {
                        return Err(MemoryError::Validation {
                            failure_class: "no_match".to_string(),
                            message: format!("No entry matched '{old_text}'"),
                        });
                    };
                    working.remove(i);
                }
            }
        }

        // Order-preserving deduplication & separator guard
        let final_entries = dedup_preserve_order(working);
        check_separator_safety(&final_entries)?;

        // Guard against accidental full wipe in a multi-op batch
        if !before.is_empty() && final_entries.is_empty() && operations.len() > 1 {
            return Err(MemoryError::Validation {
                failure_class: "invalid_args".to_string(),
                message: "Refusing multi-op batch that empties a non-empty memory store"
                    .to_string(),
            });
        }

        let joined = final_entries.join(ENTRY_DELIMITER);
        let char_count = joined.chars().count();
        if char_count > limit {
            return Err(MemoryError::Validation {
                failure_class: "over_budget".to_string(),
                message: format!(
                    "would put memory at {}/{limit} chars: free at least {} chars",
                    format_thousands(char_count),
                    format_thousands(char_count - limit)
                ),
            });
        }

        atomic_write_text(&path, &joined, "mem_")?;

        let scope_version = entries_version(&final_entries);
        match target {
            MemoryTarget::Memory => self.memory_entries = final_entries.clone(),
            MemoryTarget::User => self.user_entries = final_entries.clone(),
        }

        Ok(MemoryMutationResult {
            entries: final_entries,
            char_count,
            char_limit: limit,
            scope_version,
        })
    }
}

/// Load `$HERMES_HOME/SOUL.md` if present (stripping UTF-8 BOM).
pub fn load_soul_md(path: &Path) -> MemoryResult<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path)?;
    let stripped = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw).trim();
    if stripped.is_empty() {
        Ok(None)
    } else {
        Ok(Some(disk_text(stripped)))
    }
}

/// Render a memory block exactly matching `memory_tool_store.py::_render_block`.
pub fn render_block(target: MemoryTarget, entries: &[String], limit: usize) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let safe_entries: Vec<String> = entries
        .iter()
        .map(|e| match scan_memory_content(e) {
            Some(reason) => format!("[BLOCKED: {reason}]"),
            None => e.clone(),
        })
        .collect();
    let content = safe_entries.join(ENTRY_DELIMITER);
    let current = content.chars().count();
    let pct = (current * 100).checked_div(limit).map_or(0, |p| p.min(100));
    let sep = "═".repeat(46);
    format!(
        "{sep}\n{} [{}% — {}/{} chars]\n{sep}\n{content}",
        target.header(),
        pct,
        format_thousands(current),
        format_thousands(limit)
    )
}

pub fn entries_version(entries: &[String]) -> String {
    let joined = entries.join(ENTRY_DELIMITER);
    let digest = hex::encode(Sha256::digest(joined.as_bytes()));
    digest[..16].to_owned()
}

fn read_entries_from_disk(path: &Path) -> MemoryResult<Vec<String>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(path)?;
    let no_bom = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
    let norm = disk_text(no_bom);
    let entries: Vec<String> = norm
        .split(ENTRY_DELIMITER)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    Ok(dedup_preserve_order(entries))
}

fn disk_text(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn dedup_preserve_order(entries: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::with_capacity(entries.len());
    let mut out = Vec::with_capacity(entries.len());
    for e in entries {
        if seen.insert(e.clone()) {
            out.push(e);
        }
    }
    out
}

fn check_separator_safety(entries: &[String]) -> MemoryResult<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let joined = entries.join(ENTRY_DELIMITER);
    let roundtrip: Vec<&str> = joined.split(ENTRY_DELIMITER).collect();
    let ok = roundtrip.len() == entries.len()
        && roundtrip
            .iter()
            .zip(entries.iter())
            .all(|(a, b)| *a == b.as_str());
    if !ok {
        return Err(MemoryError::Validation {
            failure_class: "invalid_args".to_string(),
            message: "A line containing only § is the memory entry separator. Use separate add operations or keep § inline.".to_string(),
        });
    }
    Ok(())
}

fn normalize_for_match(text: &str) -> String {
    let folded: String = text
        .replace("\\n", " ")
        .chars()
        .map(|c| match c {
            '"' | '`' | '\u{2018}'..='\u{201f}' => '\'',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            other => other,
        })
        .collect();
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn find_unique_match(entries: &[String], old_text: &str) -> (Option<usize>, bool) {
    let exact: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.as_str() == old_text)
        .map(|(i, _)| i)
        .collect();

    let matches = if !exact.is_empty() {
        exact
    } else {
        let sub: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.contains(old_text))
            .map(|(i, _)| i)
            .collect();
        if !sub.is_empty() {
            sub
        } else {
            let needle = normalize_for_match(old_text);
            if !needle.chars().any(char::is_alphanumeric) {
                Vec::new()
            } else {
                entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| normalize_for_match(e).contains(&needle))
                    .map(|(i, _)| i)
                    .collect()
            }
        }
    };

    let distinct: HashSet<&str> = matches.iter().map(|&i| entries[i].as_str()).collect();
    if distinct.len() > 1 {
        (None, true)
    } else {
        (matches.first().copied(), false)
    }
}

fn count_overlapping(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    let mut count = 0;
    let mut start = 0;
    while start <= haystack.len() {
        if let Some(pos) = haystack[start..].find(needle) {
            count += 1;
            let next_char_len = haystack[start + pos..]
                .chars()
                .next()
                .map_or(1, char::len_utf8);
            start += pos + next_char_len;
        } else {
            break;
        }
    }
    count
}

fn write_drift_backup(path: &Path) -> MemoryResult<PathBuf> {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let bak = path.with_extension(format!("md.bak.{ts}"));
    fs::copy(path, &bak)?;
    Ok(bak)
}

fn format_thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}
