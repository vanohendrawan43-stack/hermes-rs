//! `agentskills.io` skill loader, 4-tier search root resolution, progressive
//! disclosure (L0–L3 + repeat-view dedup), atomic `skill_manage`, `.usage.json`,
//! and `.hub/` manifest store mirrored 1:1 from `agent/skill_utils.py`,
//! `tools/skills_tool.py`, `tools/skill_manager_tool.py`, and `tools/skills_hub*.py`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::files::scan_memory_content;
use crate::fs_utils::{FileLockGuard, atomic_write_text};
use crate::{MemoryError, MemoryResult};

pub const MAX_SKILL_NAME_LEN: usize = 64;
pub const MAX_SKILL_DESC_LEN: usize = 1024;
pub const DEFAULT_INDEX_DESC_LIMIT: usize = 60;
pub const MAX_SKILL_MD_CHARS: usize = 100_000;
pub const MAX_SUPPORT_FILE_BYTES: usize = 1024 * 1024; // 1 MiB
pub const ESSENTIAL_SKILLS: &[&str] = &["hermes-agent"];

pub const SKILL_SUPPORT_DIRS: &[&str] = &["references", "templates", "assets", "scripts"];
pub const EXCLUDED_SKILL_DIRS: &[&str] = &[
    ".git",
    ".github",
    ".hub",
    ".archive",
    ".curator_backups",
    ".locks",
    ".hermes-dist",
    ".venv",
    "venv",
    "node_modules",
    "site-packages",
    "__pycache__",
];

static SKILL_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^[a-z0-9][a-z0-9._-]*$").expect("valid static SKILL_NAME_RE")
});

/// Search root precedence tier (lowest tier wins; same-tier collisions are refused).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SkillTier {
    Project = 0,
    Local = 1,
    CreateDir = 2,
    External = 3,
}

#[derive(Debug, Clone)]
pub struct SkillSearchRoot {
    pub tier: SkillTier,
    pub path: PathBuf,
}

/// `metadata.hermes` nested frontmatter block.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HermesSkillMeta {
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub related_skills: Vec<String>,
    #[serde(default)]
    pub fallback_for_toolsets: Vec<String>,
    #[serde(default)]
    pub requires_toolsets: Vec<String>,
    #[serde(default)]
    pub fallback_for_tools: Vec<String>,
    #[serde(default)]
    pub requires_tools: Vec<String>,
    #[serde(default)]
    pub session_platforms: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SkillMetadataContainer {
    #[serde(default)]
    pub hermes: HermesSkillMeta,
}

/// Parsed `agentskills.io` YAML frontmatter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillFrontmatter {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub compatibility: Option<String>,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub environments: Vec<String>,
    #[serde(default)]
    pub requires_apps: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub metadata: SkillMetadataContainer,
}

/// Indexed skill descriptor (Level 0 / Level 1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub category: String,
    pub tags: Vec<String>,
    pub related_skills: Vec<String>,
    pub platforms: Vec<String>,
    pub skill_dir: PathBuf,
    pub skill_md_path: PathBuf,
    pub linked_files: BTreeMap<String, Vec<String>>,
}

/// Full parsed `SKILL.md` document (Level 2).
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedSkill {
    pub frontmatter: SkillFrontmatter,
    pub body: String,
}

/// Validate a skill name against `^[a-z0-9][a-z0-9._-]*$` (max 64 chars).
pub fn validate_skill_name(name: &str) -> MemoryResult<()> {
    if name.is_empty() || name.len() > MAX_SKILL_NAME_LEN || !SKILL_NAME_RE.is_match(name) {
        return Err(MemoryError::Skill(format!(
            "invalid skill name {name:?}: must match ^[a-z0-9][a-z0-9._-]*$ (max {MAX_SKILL_NAME_LEN} chars)"
        )));
    }
    Ok(())
}

/// Parse a `SKILL.md` file with `---` YAML frontmatter + Markdown body.
pub fn parse_skill_md(raw: &str) -> MemoryResult<ParsedSkill> {
    if raw.chars().count() > MAX_SKILL_MD_CHARS {
        return Err(MemoryError::Skill(format!(
            "SKILL.md exceeds max size of {MAX_SKILL_MD_CHARS} chars"
        )));
    }
    let clean = raw
        .strip_prefix('\u{FEFF}')
        .unwrap_or(raw)
        .replace("\r\n", "\n");
    let rest = clean.strip_prefix("---\n").ok_or_else(|| {
        MemoryError::Skill("SKILL.md missing opening '---' frontmatter".to_string())
    })?;

    let end_idx = rest
        .find("\n---\n")
        .or_else(|| rest.strip_suffix("\n---").map(|s| s.len()))
        .ok_or_else(|| {
            MemoryError::Skill("SKILL.md missing closing '---' frontmatter".to_string())
        })?;

    let yaml_part = &rest[..end_idx];
    let body = rest
        .get(end_idx + 5..)
        .unwrap_or("")
        .trim_start_matches('\n')
        .to_owned();

    let fm: SkillFrontmatter = serde_yml::from_str(yaml_part)?;
    validate_skill_name(&fm.name)?;
    if fm.description.trim().is_empty() || fm.description.chars().count() > MAX_SKILL_DESC_LEN {
        return Err(MemoryError::Skill(format!(
            "skill '{}' description must be 1..={MAX_SKILL_DESC_LEN} chars",
            fm.name
        )));
    }

    Ok(ParsedSkill {
        frontmatter: fm,
        body,
    })
}

/// Discover all skills across tiered search roots (`Project > Local > CreateDir > External`).
pub fn discover_skills(roots: &[SkillSearchRoot]) -> MemoryResult<BTreeMap<String, SkillEntry>> {
    let mut by_name: BTreeMap<String, (SkillTier, SkillEntry)> = BTreeMap::new();
    let mut sorted_roots = roots.to_vec();
    sorted_roots.sort_by_key(|r| r.tier);

    for root in sorted_roots {
        if !root.path.exists() {
            continue;
        }
        let mut found = Vec::new();
        scan_skill_dir(&root.path, &root.path, &mut found)?;
        for entry in found {
            if let Some((existing_tier, existing)) = by_name.get(&entry.name) {
                if *existing_tier == root.tier && existing.skill_md_path != entry.skill_md_path {
                    return Err(MemoryError::Skill(format!(
                        "Ambiguous skill name '{}' in same tier ({:?})",
                        entry.name, root.tier
                    )));
                }
                // Higher-priority (lower numeric tier) already claimed this name.
                continue;
            }
            by_name.insert(entry.name.clone(), (root.tier, entry));
        }
    }

    Ok(by_name.into_iter().map(|(k, (_, v))| (k, v)).collect())
}

fn scan_skill_dir(base: &Path, dir: &Path, out: &mut Vec<SkillEntry>) -> MemoryResult<()> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
    };
    for item in entries.flatten() {
        let path = item.path();
        if !path.is_dir() {
            continue;
        }
        let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if EXCLUDED_SKILL_DIRS.contains(&dir_name) || SKILL_SUPPORT_DIRS.contains(&dir_name) {
            continue;
        }
        let skill_md = path.join("SKILL.md");
        if skill_md.is_file() {
            if let Ok(raw) = fs::read_to_string(&skill_md)
                && let Ok(parsed) = parse_skill_md(&raw)
            {
                let fm = parsed.frontmatter;
                let rel_parent = path
                    .parent()
                    .and_then(|p| p.strip_prefix(base).ok())
                    .and_then(|p| p.to_str())
                    .unwrap_or("")
                    .replace('\\', "/");
                let category = fm
                    .category
                    .or(fm.metadata.hermes.category)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        if rel_parent.is_empty() {
                            "general".to_string()
                        } else {
                            rel_parent
                        }
                    });
                let mut tags = fm.tags;
                for t in fm.metadata.hermes.tags {
                    if !tags.contains(&t) {
                        tags.push(t);
                    }
                }
                let linked_files = collect_support_files(&path);
                out.push(SkillEntry {
                    name: fm.name,
                    description: fm.description,
                    category,
                    tags,
                    related_skills: fm.metadata.hermes.related_skills,
                    platforms: fm.platforms,
                    skill_dir: path,
                    skill_md_path: skill_md,
                    linked_files,
                });
            }
        } else {
            scan_skill_dir(base, &path, out)?;
        }
    }
    Ok(())
}

fn collect_support_files(skill_dir: &Path) -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    for sub in SKILL_SUPPORT_DIRS {
        let sub_path = skill_dir.join(sub);
        if !sub_path.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        if let Ok(rd) = fs::read_dir(&sub_path) {
            for e in rd.flatten() {
                if e.path().is_file()
                    && let Some(name) = e.file_name().to_str()
                {
                    files.push(format!("{sub}/{name}"));
                }
            }
        }
        files.sort();
        if !files.is_empty() {
            map.insert((*sub).to_owned(), files);
        }
    }
    map
}

/// Level 0 — Build the `<available_skills>` compact system prompt index.
pub fn build_skills_system_prompt(
    skills: &BTreeMap<String, SkillEntry>,
    index_desc_limit: usize,
) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut by_cat: BTreeMap<&str, Vec<&SkillEntry>> = BTreeMap::new();
    for entry in skills.values() {
        by_cat
            .entry(entry.category.as_str())
            .or_default()
            .push(entry);
    }

    let mut out = String::from("<available_skills>\n");
    for (cat, list) in by_cat {
        out.push_str(&format!("## {cat}\n"));
        for s in list {
            let clipped = clip_description(&s.description, index_desc_limit);
            out.push_str(&format!("- {}: {clipped}\n", s.name));
        }
    }
    out.push_str("Call skill_view(name) to load full instructions before acting on a matching skill.\n</available_skills>");
    out
}

fn clip_description(desc: &str, max_chars: usize) -> String {
    let chars: Vec<char> = desc.trim().chars().collect();
    if chars.len() <= max_chars || max_chars < 2 {
        chars.into_iter().collect()
    } else {
        let mut s: String = chars[..max_chars - 1].iter().collect();
        s.push('…');
        s
    }
}

/// Progressive disclosure session state (Level 1–3 + repeat-view dedup).
#[derive(Debug, Default)]
pub struct SkillViewCache {
    viewed: Mutex<HashSet<String>>,
}

impl SkillViewCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&self) {
        self.viewed.lock().clear();
    }

    /// Level 2 — Load full `SKILL.md` (with repeat-view dedup stub if already viewed).
    pub fn view_skill(&self, entry: &SkillEntry, allow_dedup: bool) -> MemoryResult<Value> {
        let mut viewed = self.viewed.lock();
        if allow_dedup && viewed.contains(&entry.name) {
            return Ok(serde_json::json!({
                "name": entry.name,
                "deduplicated": true,
                "note": format!("Skill '{}' was already loaded earlier in this session and is unchanged.", entry.name),
                "linked_files": entry.linked_files,
            }));
        }
        let raw = fs::read_to_string(&entry.skill_md_path)?;
        viewed.insert(entry.name.clone());
        Ok(serde_json::json!({
            "name": entry.name,
            "category": entry.category,
            "tags": entry.tags,
            "related_skills": entry.related_skills,
            "content": raw,
            "linked_files": entry.linked_files,
        }))
    }

    /// Level 3 — Load an individual linked support file (`references/...`, etc.).
    pub fn view_support_file(&self, entry: &SkillEntry, file_path: &str) -> MemoryResult<String> {
        let normalized = file_path.replace('\\', "/");
        if normalized.contains("..") || normalized.starts_with('/') {
            return Err(MemoryError::Skill(format!(
                "invalid support file path: {file_path}"
            )));
        }
        let allowed_prefix = SKILL_SUPPORT_DIRS
            .iter()
            .any(|d| normalized.starts_with(&format!("{d}/")));
        if !allowed_prefix {
            return Err(MemoryError::Skill(format!(
                "support file must live under one of {SKILL_SUPPORT_DIRS:?}"
            )));
        }
        let full = entry.skill_dir.join(&normalized);
        let meta = fs::metadata(&full)?;
        if meta.len() as usize > MAX_SUPPORT_FILE_BYTES {
            return Err(MemoryError::Skill(format!(
                "support file exceeds {MAX_SUPPORT_FILE_BYTES} bytes"
            )));
        }
        Ok(fs::read_to_string(full)?)
    }
}

/// Atomic `skill_manage` operations (`tools/skill_manager_tool.py`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SkillManageOp {
    Create {
        name: String,
        content: String,
        #[serde(default)]
        category: Option<String>,
    },
    Patch {
        name: String,
        old_string: String,
        new_string: String,
        #[serde(default)]
        replace_all: bool,
    },
    WriteFile {
        name: String,
        file_path: String,
        file_content: String,
    },
    RemoveFile {
        name: String,
        file_path: String,
    },
    Delete {
        name: String,
    },
}

/// Manage skills inside `<skills_root>` with per-skill locking and optional security scan.
pub fn apply_skill_manage(
    skills_root: &Path,
    op: &SkillManageOp,
    enforce_guard: bool,
) -> MemoryResult<PathBuf> {
    let locks_dir = skills_root.join(".locks");
    match op {
        SkillManageOp::Create {
            name,
            content,
            category,
        } => {
            validate_skill_name(name)?;
            parse_skill_md(content)?;
            if enforce_guard && let Some(reason) = scan_memory_content(content) {
                return Err(MemoryError::Skill(format!(
                    "security guard rejected skill: {reason}"
                )));
            }
            let _lock = FileLockGuard::acquire_exclusive(&locks_dir.join(format!("{name}.lock")))?;
            let dir = match category.as_deref().filter(|c| !c.is_empty()) {
                Some(cat) => skills_root.join(cat).join(name),
                None => skills_root.join(name),
            };
            let target = dir.join("SKILL.md");
            if target.exists() {
                return Err(MemoryError::Skill(format!("skill '{name}' already exists")));
            }
            atomic_write_text(&target, content, "skill_")?;
            Ok(target)
        }
        SkillManageOp::Patch {
            name,
            old_string,
            new_string,
            replace_all,
        } => {
            validate_skill_name(name)?;
            let _lock = FileLockGuard::acquire_exclusive(&locks_dir.join(format!("{name}.lock")))?;
            let skill_md = find_skill_md(skills_root, name)?;
            let current = fs::read_to_string(&skill_md)?;
            if !current.contains(old_string.as_str()) {
                return Err(MemoryError::Skill(format!(
                    "old_string not found in skill '{name}'"
                )));
            }
            let updated = if *replace_all {
                current.replace(old_string.as_str(), new_string.as_str())
            } else {
                current.replacen(old_string.as_str(), new_string.as_str(), 1)
            };
            parse_skill_md(&updated)?;
            if enforce_guard && let Some(reason) = scan_memory_content(&updated) {
                return Err(MemoryError::Skill(format!(
                    "security guard rejected patch: {reason}"
                )));
            }
            atomic_write_text(&skill_md, &updated, "skill_")?;
            Ok(skill_md)
        }
        SkillManageOp::WriteFile {
            name,
            file_path,
            file_content,
        } => {
            validate_skill_name(name)?;
            let _lock = FileLockGuard::acquire_exclusive(&locks_dir.join(format!("{name}.lock")))?;
            let skill_md = find_skill_md(skills_root, name)?;
            let dir = skill_md
                .parent()
                .ok_or_else(|| MemoryError::Skill("invalid skill directory".to_string()))?;
            let rel = file_path.replace('\\', "/");
            if rel.contains("..") || rel.starts_with('/') {
                return Err(MemoryError::Skill(format!(
                    "invalid file_path: {file_path}"
                )));
            }
            let target = dir.join(rel);
            atomic_write_text(&target, file_content, "skillfile_")?;
            Ok(target)
        }
        SkillManageOp::RemoveFile { name, file_path } => {
            validate_skill_name(name)?;
            let _lock = FileLockGuard::acquire_exclusive(&locks_dir.join(format!("{name}.lock")))?;
            let skill_md = find_skill_md(skills_root, name)?;
            let dir = skill_md
                .parent()
                .ok_or_else(|| MemoryError::Skill("invalid skill directory".to_string()))?;
            let target = dir.join(file_path.replace('\\', "/"));
            if target.exists() {
                fs::remove_file(&target)?;
            }
            Ok(target)
        }
        SkillManageOp::Delete { name } => {
            validate_skill_name(name)?;
            if ESSENTIAL_SKILLS.contains(&name.as_str()) {
                return Err(MemoryError::Skill(format!(
                    "cannot delete essential skill '{name}'"
                )));
            }
            let _lock = FileLockGuard::acquire_exclusive(&locks_dir.join(format!("{name}.lock")))?;
            let skill_md = find_skill_md(skills_root, name)?;
            let dir = skill_md
                .parent()
                .ok_or_else(|| MemoryError::Skill("invalid skill directory".to_string()))?
                .to_path_buf();
            fs::remove_dir_all(&dir)?;
            Ok(dir)
        }
    }
}

fn find_skill_md(skills_root: &Path, name: &str) -> MemoryResult<PathBuf> {
    let discovered = discover_skills(&[SkillSearchRoot {
        tier: SkillTier::Local,
        path: skills_root.to_path_buf(),
    }])?;
    discovered
        .get(name)
        .map(|e| e.skill_md_path.clone())
        .ok_or_else(|| MemoryError::Skill(format!("skill '{name}' not found")))
}

/// Skill usage telemetry persisted in `<skills_root>/.usage.json` (`tools/skill_usage.py`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SkillUsageRecord {
    pub use_count: u64,
    pub view_count: u64,
    pub patch_count: u64,
    pub last_activity_at: f64,
    #[serde(default = "default_active_state")]
    pub state: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub origin: Option<String>,
}

fn default_active_state() -> String {
    "active".to_string()
}

#[derive(Debug, Clone)]
pub struct SkillUsageStore {
    path: PathBuf,
}

impl SkillUsageStore {
    pub fn new(skills_root: &Path) -> Self {
        Self {
            path: skills_root.join(".usage.json"),
        }
    }

    pub fn load(&self) -> MemoryResult<HashMap<String, SkillUsageRecord>> {
        if !self.path.exists() {
            return Ok(HashMap::new());
        }
        let raw = fs::read_to_string(&self.path)?;
        Ok(serde_json::from_str(&raw).unwrap_or_default())
    }

    pub fn save(&self, records: &HashMap<String, SkillUsageRecord>) -> MemoryResult<()> {
        let json = serde_json::to_string_pretty(records)?;
        atomic_write_text(&self.path, &json, "usage_")
    }

    pub fn record_view(&self, skill_name: &str) -> MemoryResult<()> {
        let mut map = self.load()?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let rec = map.entry(skill_name.to_owned()).or_default();
        rec.view_count += 1;
        rec.use_count += 1;
        rec.last_activity_at = now;
        self.save(&map)
    }
}

/// Skills Hub state (`<skills_root>/.hub/{lock.json,taps.json}`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HubLockFile {
    #[serde(default)]
    pub installed: BTreeMap<String, HubInstalledSkill>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HubInstalledSkill {
    pub source: String,
    pub sha256: String,
    pub installed_at: f64,
}
