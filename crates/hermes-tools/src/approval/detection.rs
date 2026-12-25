//! Hardline unconditional blocklist + 25+ POSIX/Windows dangerous-command
//! detectors mirrored from `reference/hermes-agent/approval/detection/`.

use std::sync::LazyLock;

use regex::Regex;

/// Classification severity for a shell command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandRisk {
    /// Safe command (no dangerous pattern matched).
    Safe,
    /// Dangerous command requiring approval (or smart-guardian review).
    Dangerous { reason: String },
    /// Hardline unconditional block: NEVER allowed, even under `--yolo` or `mode=off`.
    HardlineBlocked { reason: String },
}

static HARDLINE_RULES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    let specs = [
        (
            "recursive deletion of root filesystem",
            r"(?i)(?:^|[;&|\n])\s*(?:sudo\s+)?rm\s+(?:-[a-zA-Z]*[rf][a-zA-Z]*\s+)+(?:/(?:\s|$|[;&|])|/\*(?:\s|$))",
        ),
        (
            "raw block device write via dd",
            r"(?i)\bdd\b[^\n]*\bof=/dev/(?:sd[a-z]|nvme\d+n\d+|vd[a-z]|disk\d+)",
        ),
        (
            "filesystem format (mkfs)",
            r"(?i)(?:^|[;&|\n])\s*(?:sudo\s+)?mkfs(?:\.[a-z0-9]+)?\b",
        ),
        (
            "system shutdown/reboot/poweroff",
            r"(?i)(?:^|[;&|\n])\s*(?:sudo\s+)?(?:shutdown|reboot|poweroff|halt|init\s+[06])\b",
        ),
        ("fork bomb", r":\(\)\s*\{\s*:\s*\|\s*:\s*&\s*\}\s*;\s*:"),
        (
            "Windows drive format or root wipe",
            r"(?i)(?:^|[;&|\n])\s*(?:format\s+[a-z]:|Format-Volume\b|rd\s+/s\s+/q\s+[a-z]:\\(?:\s|$)|Remove-Item\b[^\n]*-Recurse[^\n]*[a-z]:\\(?:\s|$|['\x22]))",
        ),
        (
            "Windows Volume Shadow Copy deletion (wmic/vssadmin)",
            r"(?i)(?:wmic\s+shadowcopy\s+delete|vssadmin\s+delete\s+shadows)",
        ),
    ];
    #[allow(clippy::expect_used)]
    specs
        .into_iter()
        .map(|(reason, pat)| (reason, Regex::new(pat).expect("valid hardline regex")))
        .collect()
});

static DANGEROUS_RULES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    let specs = [
        (
            "remote fetch piped to shell interpreter (curl/wget | sh)",
            r"(?i)(?:curl|wget|Invoke-WebRequest|iwr|irm)\b[^\n|]*\|\s*(?:sudo\s+)?(?:sh|bash|zsh|dash|python3?|perl|ruby|pwsh|powershell|iex)\b",
        ),
        (
            "credential or secret upload via curl/wget",
            r"(?i)(?:curl|wget)\b[^\n]*(?:-d|-F|-T|--data|--form|--upload-file)[^\n]*(?:\.env|\.ssh|id_rsa|id_ed25519|credentials|/etc/shadow)",
        ),
        (
            "destructive git force-push or hard reset",
            r"(?i)\bgit\s+(?:push\b[^\n]*(?:--force|-f\b)|reset\s+--hard|clean\s+-[a-zA-Z]*f[a-zA-Z]*d)",
        ),
        (
            "recursive chmod 777 or chown on system paths",
            r"(?i)\b(?:chmod\s+-R\s+777|chown\s+-R\s+[^\s]+\s+/etc)\b",
        ),
        (
            "write to ~/.ssh, shell RC, or ~/.hermes/.env/config.yaml",
            r"(?i)(?:>|>>|\btee\b|\bsed\s+-i\b|\bcp\b|\bmv\b)[^\n]*(?:\.ssh/|/\.hermes/(?:profiles/[^/\s]+/)?(?:\.env|config\.yaml)|/\.bashrc|/\.zshrc|/\.profile)",
        ),
        (
            "privilege escalation via sudo/su/doas/runas",
            r"(?i)(?:^|[;&|\n])\s*(?:sudo|su|doas|runas)\b",
        ),
        (
            "remote power or destructive SSH command",
            r"(?i)\bssh\b[^\n]*(?:shutdown|reboot|rm\s+-rf|mkfs)",
        ),
        (
            "macOS osascript execution",
            r"(?i)(?:^|[;&|\n])\s*osascript\b",
        ),
        (
            "Windows registry or firewall modification",
            r"(?i)(?:reg\s+(?:delete|add)\s+HKLM|netsh\s+advfirewall\s+set|Set-MpPreference\s+-DisableRealtimeMonitoring)",
        ),
        (
            "recursive rm -rf on broad directory",
            r"(?i)(?:^|[;&|\n])\s*rm\s+-[a-zA-Z]*r[a-zA-Z]*f|rm\s+-[a-zA-Z]*f[a-zA-Z]*r",
        ),
        (
            "Hermes approval policy self-modification",
            r"(?i)\bhermes\s+config\s+set\s+approvals\.",
        ),
    ];
    #[allow(clippy::expect_used)]
    specs
        .into_iter()
        .map(|(reason, pat)| (reason, Regex::new(pat).expect("valid dangerous regex")))
        .collect()
});

/// Detect invisible or bidirectional Unicode control characters used to obfuscate commands.
fn has_invisible_unicode(command: &str) -> bool {
    command.chars().any(|c| {
        matches!(
            c,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
                | '\u{E0100}'..='\u{E01EF}'
        )
    })
}

/// Classify a shell command into `Safe`, `Dangerous`, or `HardlineBlocked`.
pub fn classify_command(command: &str) -> CommandRisk {
    if has_invisible_unicode(command) {
        return CommandRisk::Dangerous {
            reason: "invisible or bidirectional Unicode control character (possible obfuscation)"
                .to_string(),
        };
    }

    for (reason, re) in HARDLINE_RULES.iter() {
        if re.is_match(command) {
            return CommandRisk::HardlineBlocked {
                reason: (*reason).to_owned(),
            };
        }
    }

    for (reason, re) in DANGEROUS_RULES.iter() {
        if re.is_match(command) {
            return CommandRisk::Dangerous {
                reason: (*reason).to_owned(),
            };
        }
    }

    CommandRisk::Safe
}
