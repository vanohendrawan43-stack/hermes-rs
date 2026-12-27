//! Secret redaction engine mirrored 1:1 from `reference/hermes-agent/agent/redact.py`.
//!
//! - Short tokens (< 18 chars) are fully masked to `***`.
//! - Longer tokens (>= 18 chars) preserve the first 6 and last 4 chars (`abcdef...wxyz`).
//! - Non-reusable mode (for file reads) emits `«redacted:{prefix}…»` or `«redacted-secret»`.
//! - JSON walker enforces `REDACT_WALK_MAX_DEPTH = 320` (`[redacted: nesting limit]`).

use std::sync::LazyLock;

use parking_lot::RwLock;
use regex::Regex;
use serde_json::Value;

/// Maximum nesting depth when walking arbitrary JSON payloads.
pub const REDACT_WALK_MAX_DEPTH: usize = 320;
pub const REDACT_WALK_DEPTH_MARKER: &str = "[redacted: nesting limit]";

/// Sensitive URL query parameter names (lowercase).
pub const SENSITIVE_QUERY_PARAMS: &[&str] = &[
    "access_token",
    "refresh_token",
    "id_token",
    "token",
    "api_key",
    "apikey",
    "client_secret",
    "password",
    "auth",
    "jwt",
    "session",
    "secret",
    "key",
    "code",
    "signature",
    "x-amz-signature",
    "x-goog-signature",
    "sig",
    "usertoken",
];

/// Vendor prefix labels (ordered longest-first for non-reusable display).
const VENDOR_PREFIX_LABELS: &[&str] = &[
    "github_pat_",
    "retaindb_",
    "bb_live_",
    "sk_live_",
    "sk_test_",
    "rk_live_",
    "dop_v1_",
    "doo_v1_",
    "glagent-",
    "GOCSPX-",
    "GR1348941",
    "glffct-",
    "glc_eyJ",
    "ctx7sk-",
    "glsoat-",
    "glpat-",
    "gloas-",
    "glrtr-",
    "glcbt-",
    "glptt-",
    "glimt-",
    "pk-lf-",
    "gldt-",
    "glrt-",
    "glft-",
    "glwt-",
    "glsa_",
    "am_org_",
    "pplx-",
    "pypi-",
    "tvly-",
    "mem0_",
    "xapp-",
    "xoxd-",
    "gAAAA",
    "AIza",
    "ya29.",
    "AKIA",
    "1//0",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "fal_",
    "npm_",
    "exa_",
    "gsk_",
    "syt_",
    "hsk-",
    "brv_",
    "xai-",
    "ntn_",
    "fpk_",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxe-",
    "xoxr-",
    "xoxs-",
    "xoxc-",
    "sk-",
    "sk_",
    "fc-",
    "SG.",
    "AQ.",
    "hf_",
    "r8_",
    "am_",
    "fw-",
    "fw_",
];

static PREFIX_REGEXES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let patterns = [
        r"\bsk-[A-Za-z0-9_-](?:\.?[A-Za-z0-9_-]){9,}",
        r"\bctx7sk-[A-Za-z0-9_-]{10,}",
        r"\bghp_[A-Za-z0-9]{10,}",
        r"\bgithub_pat_[A-Za-z0-9_]{10,}",
        r"\bgho_[A-Za-z0-9]{10,}",
        r"\bghu_[A-Za-z0-9]{10,}",
        r"\bghs_[A-Za-z0-9]{10,}",
        r"\bghr_[A-Za-z0-9]{10,}",
        r"\bxapp-\d+-[A-Za-z0-9-]{10,}",
        r"\bxoxd-[A-Za-z0-9%+/=-]{10,}",
        r"\bxox[a-eprs]-[A-Za-z0-9-]{10,}",
        r"\bAIza[A-Za-z0-9_-]{30,}",
        r"\bGOCSPX-[A-Za-z0-9_-]{8,}",
        r"\bya29\.(?:[a-z]\.)?[A-Za-z0-9_-]{20,}",
        r"\bAQ\.[A-Za-z0-9_-]{40,}",
        r"1//0[A-Za-z0-9_-]{20,}",
        r"\bpplx-[A-Za-z0-9]{10,}",
        r"\bfal_[A-Za-z0-9_-]{10,}",
        r"\bfc-[A-Za-z0-9]{10,}",
        r"\bbb_live_[A-Za-z0-9_-]{10,}",
        r"\bgAAAA[A-Za-z0-9_=-]{20,}",
        r"\bAKIA[A-Z0-9]{16}\b",
        r"\bsk_live_[A-Za-z0-9]{10,}",
        r"\bsk_test_[A-Za-z0-9]{10,}",
        r"\brk_live_[A-Za-z0-9]{10,}",
        r"\bSG\.[A-Za-z0-9_-]{22,}\.[A-Za-z0-9_-]{10,}",
        r"\bhf_[A-Za-z0-9]{10,}",
        r"\br8_[A-Za-z0-9]{10,}",
        r"\bnpm_[A-Za-z0-9]{10,}",
        r"\bpypi-[A-Za-z0-9_-]{10,}",
        r"\bdop_v1_[A-Za-z0-9]{10,}",
        r"\bdoo_v1_[A-Za-z0-9]{10,}",
        r"\bam_(?:org_)?[A-Za-z0-9]{20,}",
        r"\bsk_[A-Za-z0-9_]{10,}",
        r"\btvly-(?:[A-Za-z0-9]{1,8}-){0,3}[A-Za-z0-9]{10,}",
        r"\bexa_[A-Za-z0-9]{10,}",
        r"\bgsk_[A-Za-z0-9]{10,}",
        r"\bsyt_[A-Za-z0-9]{10,}",
        r"\bretaindb_[A-Za-z0-9]{10,}",
        r"\bhsk-[A-Za-z0-9]{10,}",
        r"\bmem0_[A-Za-z0-9]{10,}",
        r"\bbrv_[A-Za-z0-9]{10,}",
        r"\bxai-[A-Za-z0-9]{30,}",
        r"\bntn_[A-Za-z0-9]{10,}",
        r"\bfw-[A-Za-z0-9]{30,}",
        r"\bfw_[A-Za-z0-9]{30,}",
        r"\bfpk_[A-Za-z0-9]{30,}",
        r"\bglpat-[A-Za-z0-9_\-]{10,}",
        r"\bgloas-[A-Za-z0-9_\-]{10,}",
        r"\bgldt-[A-Za-z0-9_\-]{10,}",
        r"\bglrt-[A-Za-z0-9_.\-]{10,}",
        r"\bglrtr-[A-Za-z0-9_.\-]{10,}",
        r"\bglcbt-[A-Za-z0-9_\-]{10,}",
        r"\bglptt-[A-Za-z0-9_\-]{10,}",
        r"\bglft-[A-Za-z0-9_\-]{10,}",
        r"\bglimt-[A-Za-z0-9_\-]{10,}",
        r"\bglagent-[A-Za-z0-9_\-]{10,}",
        r"\bglsoat-[A-Za-z0-9_\-]{10,}",
        r"\bglffct-[A-Za-z0-9_\-]{10,}",
        r"\bglwt-[A-Za-z0-9_\-]{10,}",
        r"\bGR1348941[A-Za-z0-9_\-]{10,}",
        r"\bglsa_[A-Za-z0-9]{10,}(?:_[A-Fa-f0-9]{8})?",
        r"\bglc_eyJ[A-Za-z0-9+/]{29,}={0,3}",
        r"\bpk-lf-[A-Za-z0-9\-]{8,}",
    ];
    #[allow(clippy::expect_used)]
    patterns
        .into_iter()
        .map(|p| Regex::new(p).expect("valid static secret prefix regex"))
        .collect()
});

static PEM_PRIVATE_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
        .expect("valid static PEM regex")
});

static ENV_ASSIGN_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(
        r"\b([A-Z0-9_]*(?:API_?KEY|TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL)[A-Z0-9_]*)\s*=\s*([^\s'&;]+)",
    )
    .expect("valid static ENV assignment regex")
});

static QUERY_PARAM_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"(?i)([?&])(access_token|refresh_token|id_token|token|api_key|apikey|client_secret|password|auth|jwt|session|secret|key|code|signature|x-amz-signature|x-goog-signature|sig|usertoken)=([^&#\s]+)")
        .expect("valid static query param regex")
});

static BEARER_HEADER_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"(?i)(Authorization\s*:\s*Bearer\s+)(\S+)").expect("valid static bearer regex")
});

static TELEGRAM_BOT_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"(/bot)([^/\s?]+)(/)").expect("valid static telegram bot url regex")
});

/// Mask a secret token for logs:
/// - `< 18` chars → `***`
/// - `>= 18` chars → `<first 6>...<last 4>`
///
/// Mirrors `agent/redact.py::_mask_token`.
pub fn mask_token(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    if chars.len() < 18 {
        return "***".to_string();
    }
    let head: String = chars[..6].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}...{tail}")
}

/// Non-reusable sentinel mask (used for file reads so agents cannot write back a
/// dead truncated-looking key).
///
/// Mirrors `agent/redact.py::_mask_token_nonreusable`.
pub fn mask_token_nonreusable(token: &str) -> String {
    if let Some(label) = VENDOR_PREFIX_LABELS
        .iter()
        .find(|prefix| token.starts_with(**prefix))
    {
        format!("«redacted:{label}…»")
    } else {
        "«redacted-secret»".to_string()
    }
}

/// Masking mode for `Redactor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedactMode {
    /// Debuggable log mask (`abcdef...wxyz` for >= 18 chars, else `***`).
    Standard,
    /// Non-reusable sentinel (`«redacted:sk-…»` / `«redacted-secret»`).
    NonReusable,
}

/// Thread-safe secret redactor supporting regex patterns + registered exact secret values.
#[derive(Debug, Default)]
pub struct Redactor {
    exact_values: RwLock<Vec<String>>,
    enabled: bool,
}

impl Redactor {
    pub fn new(enabled: bool) -> Self {
        Self {
            exact_values: RwLock::new(Vec::new()),
            enabled,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Register an exact secret value (e.g. from vault or `.env`) so it is always
    /// redacted even if it has no known vendor prefix.
    pub fn register_secret(&self, value: &str) {
        let trimmed = value.trim();
        if trimmed.len() < 6 {
            return;
        }
        let mut guard = self.exact_values.write();
        if !guard.iter().any(|s| s == trimmed) {
            guard.push(trimmed.to_owned());
            // Longest-first so substrings do not split longer secrets.
            guard.sort_by_key(|s| std::cmp::Reverse(s.len()));
        }
    }

    pub fn clear_registered_secrets(&self) {
        self.exact_values.write().clear();
    }

    /// Redact sensitive text using `RedactMode::Standard`.
    pub fn redact_text(&self, input: &str) -> String {
        self.redact_text_with_mode(input, RedactMode::Standard)
    }

    /// Redact sensitive text using the specified mode.
    pub fn redact_text_with_mode(&self, input: &str, mode: RedactMode) -> String {
        if !self.enabled || input.is_empty() {
            return input.to_owned();
        }
        let mask_fn: fn(&str) -> String = match mode {
            RedactMode::Standard => mask_token,
            RedactMode::NonReusable => mask_token_nonreusable,
        };

        let mut out = input.to_owned();

        // 1. Registered exact secret values
        {
            let guard = self.exact_values.read();
            for secret in guard.iter() {
                if out.contains(secret.as_str()) {
                    out = out.replace(secret.as_str(), &mask_fn(secret));
                }
            }
        }

        // 2. PEM private key blocks
        out = PEM_PRIVATE_KEY_RE
            .replace_all(&out, "[REDACTED PRIVATE KEY]")
            .into_owned();

        // 3. Authorization: Bearer <token>
        out = BEARER_HEADER_RE
            .replace_all(&out, |caps: &regex::Captures<'_>| {
                let prefix = &caps[1];
                let token = &caps[2];
                if is_redaction_marker(token) {
                    caps[0].to_owned()
                } else {
                    format!("{prefix}{}", mask_fn(token))
                }
            })
            .into_owned();

        // 4. Sensitive URL query parameters
        out = QUERY_PARAM_RE
            .replace_all(&out, |caps: &regex::Captures<'_>| {
                let sep = &caps[1];
                let key = &caps[2];
                let val = &caps[3];
                if is_redaction_marker(val) {
                    caps[0].to_owned()
                } else {
                    format!("{sep}{key}={}", mask_fn(val))
                }
            })
            .into_owned();

        // 5. Known vendor API key prefixes
        for re in PREFIX_REGEXES.iter() {
            out = re
                .replace_all(&out, |caps: &regex::Captures<'_>| {
                    let matched = &caps[0];
                    if is_redaction_marker(matched) {
                        matched.to_owned()
                    } else {
                        mask_fn(matched)
                    }
                })
                .into_owned();
        }

        // 6. ENV_NAME=value assignments
        out = ENV_ASSIGN_RE
            .replace_all(&out, |caps: &regex::Captures<'_>| {
                let key = &caps[1];
                let val = &caps[2];
                if is_redaction_marker(val) {
                    caps[0].to_owned()
                } else {
                    format!("{key}={}", mask_fn(val))
                }
            })
            .into_owned();

        out = TELEGRAM_BOT_URL_RE
            .replace_all(&out, |caps: &regex::Captures<'_>| {
                format!("{}{}{}", &caps[1], mask_fn(&caps[2]), &caps[3])
            })
            .into_owned();

        out
    }

    /// Recursively redact a JSON value, capping nesting depth at `REDACT_WALK_MAX_DEPTH`.
    pub fn redact_json(&self, value: &Value, mode: RedactMode) -> Value {
        if !self.enabled {
            return value.clone();
        }
        self.redact_json_inner(value, mode, 0, false)
    }

    /// Recursively redact a JSON value AND mask any object fields whose keys look like secrets
    /// (`api_key`, `access_token`, `refresh_token`, `bearer_token`, `password`, `secret`,
    /// `authorization`, `client_key`, or entries under `env`/`default_headers`/`extra_headers`).
    pub fn redact_json_secrets(&self, value: &Value) -> Value {
        if !self.enabled {
            return value.clone();
        }
        self.redact_json_inner(value, RedactMode::Standard, 0, true)
    }

    fn redact_json_inner(
        &self,
        value: &Value,
        mode: RedactMode,
        depth: usize,
        key_aware: bool,
    ) -> Value {
        if depth >= REDACT_WALK_MAX_DEPTH {
            return Value::String(REDACT_WALK_DEPTH_MARKER.to_string());
        }
        match value {
            Value::String(s) => Value::String(self.redact_text_with_mode(s, mode)),
            Value::Array(arr) => Value::Array(
                arr.iter()
                    .map(|v| self.redact_json_inner(v, mode, depth + 1, key_aware))
                    .collect(),
            ),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| {
                        let next_val = if key_aware && is_secret_json_key(k) {
                            redact_secret_subtree(v, depth + 1)
                        } else {
                            self.redact_json_inner(v, mode, depth + 1, key_aware)
                        };
                        (k.clone(), next_val)
                    })
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

fn is_secret_json_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "api_key"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "bearer_token"
            | "client_secret"
            | "client_key"
            | "password"
            | "passwd"
            | "secret"
            | "token"
            | "authorization"
            | "x-api-key"
            | "xi-api-key"
            | "env"
            | "default_headers"
            | "extra_headers"
            | "headers"
    ) || lower.ends_with("_api_key")
        || lower.ends_with("_token")
        || lower.ends_with("_secret")
        || lower.ends_with("_password")
}

fn redact_secret_subtree(value: &Value, depth: usize) -> Value {
    if depth >= REDACT_WALK_MAX_DEPTH {
        return Value::String(REDACT_WALK_DEPTH_MARKER.to_string());
    }
    match value {
        Value::String(s) if !s.trim().is_empty() && !is_redaction_marker(s) => {
            Value::String(mask_token(s))
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), redact_secret_subtree(v, depth + 1)))
                .collect(),
        ),
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| redact_secret_subtree(v, depth + 1))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Sanitize any error/URL string by redacting bot tokens, query passwords, and vendor keys.
pub fn sanitize_error_text(text: &str) -> String {
    Redactor::new(true).redact_text(text)
}

static LOG_FILE_REDIRECT: LazyLock<RwLock<Option<std::path::PathBuf>>> =
    LazyLock::new(|| RwLock::new(None));

/// Redirect `log_stderr` output to a file (used while `hermes --tui` owns the alternate screen
/// so raw `stderr` never corrupts the TUI frame) or pass `None` to restore `stderr` (Wave 6).
pub fn set_log_file_redirect(path: Option<std::path::PathBuf>) {
    *LOG_FILE_REDIRECT.write() = path;
}

/// Inspect the current `log_stderr` redirect file path, if any.
pub fn log_file_redirect() -> Option<std::path::PathBuf> {
    LOG_FILE_REDIRECT.read().clone()
}

/// Emit a structured, automatically secret-redacted diagnostic line to `stderr` (`journalctl`-ready)
/// or to the active TUI log file when `set_log_file_redirect(Some(...))` is set.
pub fn log_stderr(level: &str, component: &str, message: &str) {
    let safe = Redactor::new(true).redact_text(message);
    let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let line = format!("[{ts} {level} {component}] {safe}");
    if let Some(path) = LOG_FILE_REDIRECT.read().clone() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            use std::io::Write;
            let _ = writeln!(file, "{line}");
        }
        return;
    }
    eprintln!("{line}");
}

fn is_redaction_marker(val: &str) -> bool {
    val == "***"
        || val == "[REDACTED]"
        || val == "[REDACTED PRIVATE KEY]"
        || (val.starts_with("«redacted") && val.ends_with('»'))
}
