//! Real 1-command self-update engine (`hermes update`, Wave 7B).
//!
//! - Auto-detects platform target triple & archive format (`.zip` on Windows, `.tar.gz` on Linux/macOS)
//! - Queries GitHub Releases API (or `HERMES_UPDATE_API_BASE` override for local/wiremock testing)
//! - Downloads target archive + `SHA256SUMS.txt` and enforces **fail-closed SHA-256 verification**
//! - Extracts release binaries (`hermes`, `hermes-acp`, `hermes-batch`, `hermes-compress`) safely
//!   (pure-Rust `.tar.gz` via `flate2`+`tar` and pure-Rust `.zip` with Deflate + anti-Zip-Slip)
//! - Performs atomic self-replacement (Windows `.old` rename swap; POSIX `.new` + `0o755` + `rename`)
//! - Never modifies user state (`.env`, `config.yaml`, `state.db`, `memories/`, `skills/`).

use std::io::Read;
use std::path::{Path, PathBuf};

use flate2::read::{DeflateDecoder, GzDecoder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const DEFAULT_UPDATE_REPO: &str = "vanohendrawan43-stack/hermes-rs";
pub const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";
pub const UPDATE_BINARIES: &[&str] = &["hermes", "hermes-acp", "hermes-batch", "hermes-compress"];

#[derive(Debug, Clone)]
pub struct UpdateOptions {
    pub check_only: bool,
    pub version: Option<String>,
    pub repo: String,
    pub api_base: Option<String>,
    pub install_dir: Option<PathBuf>,
    pub target_override: Option<String>,
}

impl Default for UpdateOptions {
    fn default() -> Self {
        Self {
            check_only: false,
            version: None,
            repo: DEFAULT_UPDATE_REPO.to_string(),
            api_base: None,
            install_dir: None,
            target_override: None,
        }
    }
}

impl UpdateOptions {
    pub fn from_cli_args(args: &[String]) -> Self {
        let mut opts = Self::default();
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--check" | "-c" => opts.check_only = true,
                "--version" | "-v" if i + 1 < args.len() => {
                    opts.version = Some(args[i + 1].clone());
                    i += 1;
                }
                "--repo" | "-r" if i + 1 < args.len() => {
                    opts.repo = args[i + 1].clone();
                    i += 1;
                }
                "--install-dir" if i + 1 < args.len() => {
                    opts.install_dir = Some(PathBuf::from(&args[i + 1]));
                    i += 1;
                }
                "--target" if i + 1 < args.len() => {
                    opts.target_override = Some(args[i + 1].clone());
                    i += 1;
                }
                _ => {}
            }
            i += 1;
        }
        opts
    }
}

/// Detect the release target triple and archive extension for the current host OS/arch.
pub fn detect_target_triple() -> (&'static str, &'static str) {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => ("x86_64-pc-windows-msvc", "zip"),
        ("windows", "aarch64") => ("aarch64-pc-windows-msvc", "zip"),
        ("linux", "aarch64") => ("aarch64-unknown-linux-gnu", "tar.gz"),
        ("linux", "x86_64") => ("x86_64-unknown-linux-gnu", "tar.gz"),
        ("macos", "aarch64") => ("aarch64-apple-darwin", "tar.gz"),
        ("macos", "x86_64") => ("x86_64-apple-darwin", "tar.gz"),
        ("windows", _) => ("x86_64-pc-windows-msvc", "zip"),
        ("macos", _) => ("aarch64-apple-darwin", "tar.gz"),
        _ => ("x86_64-unknown-linux-gnu", "tar.gz"),
    }
}

fn build_update_client(base_url: &str) -> reqwest::Client {
    let lower = base_url.to_ascii_lowercase();
    let is_loopback = lower.contains("://127.0.0.1")
        || lower.contains("://localhost")
        || lower.contains("://[::1]");
    let builder = reqwest::Client::builder()
        .user_agent(format!("hermes-rs/{}", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(120));
    let builder = if is_loopback {
        builder.no_proxy()
    } else {
        builder
    };
    builder.build().unwrap_or_else(|_| reqwest::Client::new())
}

/// Parse `SHA256SUMS.txt` and return the expected lowercase hex digest for `asset_name`.
pub fn lookup_sha256_in_sums(sums_text: &str, asset_name: &str) -> Option<String> {
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let hash = parts.next()?.trim();
        let file = parts.next()?.trim().trim_start_matches('*');
        let file_base = Path::new(file)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(file);
        if (file == asset_name || file_base == asset_name)
            && hash.len() == 64
            && hash.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Verify `data` against the expected SHA-256 hex digest (fail-closed).
pub fn verify_sha256(data: &[u8], expected_hex: &str) -> Result<String, String> {
    let actual = hex::encode(Sha256::digest(data));
    if !actual.eq_ignore_ascii_case(expected_hex.trim()) {
        return Err(format!(
            "SHA-256 checksum mismatch: expected {}, got {actual}",
            expected_hex.trim()
        ));
    }
    Ok(actual)
}

fn is_release_binary_name(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    UPDATE_BINARIES.contains(&stem)
}

/// Extract release binaries from a `.tar.gz` archive into `out_dir` (anti-traversal).
pub fn extract_tar_gz_binaries(
    archive_bytes: &[u8],
    out_dir: &Path,
) -> Result<Vec<PathBuf>, String> {
    std::fs::create_dir_all(out_dir).map_err(|e| format!("create temp extract dir: {e}"))?;
    let gz = GzDecoder::new(archive_bytes);
    let mut archive = tar::Archive::new(gz);
    let mut extracted = Vec::new();
    for entry_res in archive
        .entries()
        .map_err(|e| format!("failed to read tar.gz entries: {e}"))?
    {
        let mut entry = entry_res.map_err(|e| format!("tar.gz entry error: {e}"))?;
        let path = entry
            .path()
            .map_err(|e| format!("tar.gz entry path error: {e}"))?
            .into_owned();
        if path.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::RootDir
            )
        }) {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !is_release_binary_name(fname) {
            continue;
        }
        let mut buf = Vec::new();
        entry
            .read_to_end(&mut buf)
            .map_err(|e| format!("read tar.gz binary '{fname}': {e}"))?;
        let dest = out_dir.join(fname);
        std::fs::write(&dest, &buf).map_err(|e| format!("write extracted '{fname}': {e}"))?;
        extracted.push(dest);
    }
    Ok(extracted)
}

/// Pure-Rust ZIP extractor supporting Stored (0) and Deflate (8) entries with anti-Zip-Slip.
pub fn extract_zip_binaries(archive_bytes: &[u8], out_dir: &Path) -> Result<Vec<PathBuf>, String> {
    std::fs::create_dir_all(out_dir).map_err(|e| format!("create temp extract dir: {e}"))?;

    // Locate End of Central Directory (EOCD) signature `PK\x05\x06` scanning backwards.
    let eocd_sig = [0x50u8, 0x4B, 0x05, 0x06];
    let eocd_pos = archive_bytes
        .windows(4)
        .rposition(|w| w == eocd_sig)
        .ok_or_else(|| "invalid zip archive: missing EOCD signature".to_string())?;
    if eocd_pos + 22 > archive_bytes.len() {
        return Err("invalid zip archive: truncated EOCD".to_string());
    }
    let cd_entries =
        u16::from_le_bytes([archive_bytes[eocd_pos + 10], archive_bytes[eocd_pos + 11]]) as usize;
    let cd_offset = u32::from_le_bytes([
        archive_bytes[eocd_pos + 16],
        archive_bytes[eocd_pos + 17],
        archive_bytes[eocd_pos + 18],
        archive_bytes[eocd_pos + 19],
    ]) as usize;

    let mut cursor = cd_offset;
    let mut extracted = Vec::new();

    for _ in 0..cd_entries {
        if cursor + 46 > archive_bytes.len() || &archive_bytes[cursor..cursor + 4] != b"PK\x01\x02"
        {
            return Err("invalid zip archive: corrupt central directory header".to_string());
        }
        let method = u16::from_le_bytes([archive_bytes[cursor + 10], archive_bytes[cursor + 11]]);
        let comp_size = u32::from_le_bytes([
            archive_bytes[cursor + 20],
            archive_bytes[cursor + 21],
            archive_bytes[cursor + 22],
            archive_bytes[cursor + 23],
        ]) as usize;
        let name_len =
            u16::from_le_bytes([archive_bytes[cursor + 28], archive_bytes[cursor + 29]]) as usize;
        let extra_len =
            u16::from_le_bytes([archive_bytes[cursor + 30], archive_bytes[cursor + 31]]) as usize;
        let comment_len =
            u16::from_le_bytes([archive_bytes[cursor + 32], archive_bytes[cursor + 33]]) as usize;
        let local_offset = u32::from_le_bytes([
            archive_bytes[cursor + 42],
            archive_bytes[cursor + 43],
            archive_bytes[cursor + 44],
            archive_bytes[cursor + 45],
        ]) as usize;

        let name_start = cursor + 46;
        let name_end = name_start + name_len;
        if name_end > archive_bytes.len() {
            return Err("invalid zip archive: truncated entry name".to_string());
        }
        let entry_name = String::from_utf8_lossy(&archive_bytes[name_start..name_end]).to_string();
        cursor = name_end + extra_len + comment_len;

        // Anti-Zip-Slip check
        if entry_name.contains("..") || entry_name.starts_with('/') || entry_name.starts_with('\\')
        {
            continue;
        }
        let Some(fname) = Path::new(&entry_name).file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !is_release_binary_name(fname) {
            continue;
        }

        if local_offset + 30 > archive_bytes.len()
            || &archive_bytes[local_offset..local_offset + 4] != b"PK\x03\x04"
        {
            return Err(format!("invalid zip local header for '{fname}'"));
        }
        let lf_name_len = u16::from_le_bytes([
            archive_bytes[local_offset + 26],
            archive_bytes[local_offset + 27],
        ]) as usize;
        let lf_extra_len = u16::from_le_bytes([
            archive_bytes[local_offset + 28],
            archive_bytes[local_offset + 29],
        ]) as usize;
        let data_start = local_offset + 30 + lf_name_len + lf_extra_len;
        let data_end = data_start + comp_size;
        if data_end > archive_bytes.len() {
            return Err(format!("truncated zip payload for '{fname}'"));
        }
        let compressed = &archive_bytes[data_start..data_end];
        let payload = match method {
            0 => compressed.to_vec(),
            8 => {
                let mut dec = DeflateDecoder::new(compressed);
                let mut out = Vec::new();
                dec.read_to_end(&mut out)
                    .map_err(|e| format!("zip deflate error for '{fname}': {e}"))?;
                out
            }
            other => {
                return Err(format!(
                    "unsupported zip compression method {other} for '{fname}'"
                ));
            }
        };

        let dest = out_dir.join(fname);
        std::fs::write(&dest, &payload).map_err(|e| format!("write extracted '{fname}': {e}"))?;
        extracted.push(dest);
    }

    Ok(extracted)
}

/// Atomically replace a binary in `install_dir` from `new_binary_path`.
/// - On Windows: renames existing `<bin>` -> `<bin>.old` first (allowed on running `.exe`),
///   copies the new binary into place, rolls back on copy failure, and best-effort removes `.old`.
/// - On Unix: writes `<bin>.new`, sets `0o755`, then atomically `rename`s over `<bin>`.
pub fn atomic_replace_binary(
    install_dir: &Path,
    new_binary_path: &Path,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(install_dir).map_err(|e| {
        format!(
            "failed to create install dir '{}': {e}",
            install_dir.display()
        )
    })?;
    let fname = new_binary_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "invalid extracted binary filename".to_string())?;
    let dest = install_dir.join(fname);

    if cfg!(windows) {
        let old_path = install_dir.join(format!("{fname}.old"));
        if old_path.exists() {
            let _ = std::fs::remove_file(&old_path);
        }
        let had_existing = dest.exists();
        if had_existing {
            std::fs::rename(&dest, &old_path).map_err(|e| {
                format!(
                    "failed to stage existing binary '{}' -> '{}': {e}",
                    dest.display(),
                    old_path.display()
                )
            })?;
        }
        if let Err(e) = std::fs::copy(new_binary_path, &dest) {
            if had_existing {
                let _ = std::fs::rename(&old_path, &dest);
            }
            return Err(format!(
                "failed to copy new binary '{}': {e}",
                dest.display()
            ));
        }
        // Best-effort cleanup of `.old` (if it's the currently running exe, Windows keeps it until exit).
        let _ = std::fs::remove_file(&old_path);
    } else {
        let staged = install_dir.join(format!("{fname}.new"));
        std::fs::copy(new_binary_path, &staged)
            .map_err(|e| format!("failed to stage '{}': {e}", staged.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(&staged, perms)
                .map_err(|e| format!("failed to chmod 0755 '{}': {e}", staged.display()))?;
        }
        std::fs::rename(&staged, &dest).map_err(|e| {
            let _ = std::fs::remove_file(&staged);
            format!(
                "atomic rename '{}' -> '{}' failed: {e}",
                staged.display(),
                dest.display()
            )
        })?;
    }

    Ok(dest)
}

/// Execute `hermes update` (check-only or full download + SHA-256 verification + atomic replace).
pub async fn run_self_update(opts: &UpdateOptions) -> Result<Value, String> {
    let api_base = opts
        .api_base
        .clone()
        .or_else(|| {
            std::env::var("HERMES_UPDATE_API_BASE")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| DEFAULT_GITHUB_API_BASE.to_string())
        .trim_end_matches('/')
        .to_string();

    let (default_target, default_ext) = detect_target_triple();
    let target = opts.target_override.as_deref().unwrap_or(default_target);
    let ext = if target.contains("windows") {
        "zip"
    } else if opts.target_override.is_some() {
        "tar.gz"
    } else {
        default_ext
    };

    let release_url = if let Some(ref tag) = opts.version {
        format!("{api_base}/repos/{}/releases/tags/{tag}", opts.repo)
    } else {
        format!("{api_base}/repos/{}/releases/latest", opts.repo)
    };

    let client = build_update_client(&api_base);
    let rel_resp = client
        .get(&release_url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("failed to query release API '{release_url}': {e}"))?;
    if !rel_resp.status().is_success() {
        return Err(format!(
            "release API returned HTTP {} for '{}'",
            rel_resp.status(),
            release_url
        ));
    }
    let rel_json: Value = rel_resp
        .json()
        .await
        .map_err(|e| format!("failed to parse release JSON: {e}"))?;

    let tag_name = rel_json
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| "release response missing tag_name".to_string())?
        .to_string();
    let latest_clean = tag_name.trim_start_matches('v').to_string();
    let current = env!("CARGO_PKG_VERSION").to_string();
    let update_available = latest_clean != current;

    let assets = rel_json
        .get("assets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let expected_suffix = format!("{target}.{ext}");
    let target_asset = assets.iter().find(|a| {
        a.get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.ends_with(&expected_suffix))
    });
    let sums_asset = assets.iter().find(|a| {
        a.get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.eq_ignore_ascii_case("SHA256SUMS.txt"))
    });

    let asset_name = target_asset
        .and_then(|a| a.get("name").and_then(Value::as_str))
        .map(str::to_string);
    let asset_url = target_asset
        .and_then(|a| a.get("browser_download_url").and_then(Value::as_str))
        .map(str::to_string);

    if opts.check_only {
        return Ok(json!({
            "current": current,
            "latest": latest_clean,
            "tag": tag_name,
            "update_available": update_available,
            "repo": opts.repo,
            "target": target,
            "asset_name": asset_name,
            "download_url": asset_url,
        }));
    }

    let asset_name = asset_name.ok_or_else(|| {
        format!("no release asset found matching '*{expected_suffix}' in {tag_name}")
    })?;
    let asset_url = asset_url
        .ok_or_else(|| format!("release asset '{asset_name}' missing browser_download_url"))?;
    let sums_url = sums_asset
        .and_then(|a| a.get("browser_download_url").and_then(Value::as_str))
        .ok_or_else(|| {
            format!("release {tag_name} missing mandatory SHA256SUMS.txt (fail-closed)")
        })?;

    // 1. Download SHA256SUMS.txt
    let sums_resp = client
        .get(sums_url)
        .send()
        .await
        .map_err(|e| format!("failed to download SHA256SUMS.txt: {e}"))?;
    if !sums_resp.status().is_success() {
        return Err(format!(
            "SHA256SUMS.txt download returned HTTP {}",
            sums_resp.status()
        ));
    }
    let sums_text = sums_resp
        .text()
        .await
        .map_err(|e| format!("failed to read SHA256SUMS.txt: {e}"))?;
    let expected_hash = lookup_sha256_in_sums(&sums_text, &asset_name).ok_or_else(|| {
        format!("asset '{asset_name}' not listed in SHA256SUMS.txt (fail-closed)")
    })?;

    // 2. Download target archive
    let bin_resp = client
        .get(&asset_url)
        .send()
        .await
        .map_err(|e| format!("failed to download release archive '{asset_name}': {e}"))?;
    if !bin_resp.status().is_success() {
        return Err(format!(
            "release archive download returned HTTP {}",
            bin_resp.status()
        ));
    }
    let archive_bytes = bin_resp
        .bytes()
        .await
        .map_err(|e| format!("failed to read release archive bytes: {e}"))?;

    // 3. Mandatory fail-closed SHA-256 check BEFORE touching any file on disk!
    let verified_sha256 = verify_sha256(&archive_bytes, &expected_hash)?;

    // 4. Extract binaries into isolated temp directory
    let extract_dir =
        std::env::temp_dir().join(format!("hermes_update_{}", uuid::Uuid::new_v4().simple()));
    let extracted = if asset_name.ends_with(".zip") {
        extract_zip_binaries(&archive_bytes, &extract_dir)
    } else {
        extract_tar_gz_binaries(&archive_bytes, &extract_dir)
    }?;
    if extracted.is_empty() {
        let _ = std::fs::remove_dir_all(&extract_dir);
        return Err(format!(
            "release archive '{asset_name}' did not contain any hermes binaries"
        ));
    }

    // 5. Atomically replace binaries in install_dir
    let install_dir = match opts.install_dir.clone() {
        Some(dir) => dir,
        None => std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .ok_or_else(|| "could not determine current executable directory".to_string())?,
    };

    let mut replaced = Vec::new();
    for bin_path in &extracted {
        let final_path = atomic_replace_binary(&install_dir, bin_path)?;
        replaced.push(final_path.display().to_string());
    }
    let _ = std::fs::remove_dir_all(&extract_dir);

    let restart_hint = if cfg!(target_os = "linux") {
        Some(
            "Run `systemctl --user restart hermes-gateway` (or `sudo systemctl restart hermes-gateway`) to load the updated binary.",
        )
    } else {
        None
    };

    Ok(json!({
        "updated": true,
        "current": current,
        "latest": latest_clean,
        "tag": tag_name,
        "asset_name": asset_name,
        "sha256": verified_sha256,
        "install_dir": install_dir,
        "replaced_binaries": replaced,
        "restart_hint": restart_hint,
    }))
}
