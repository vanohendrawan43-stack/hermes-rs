//! Per-tool approval policy (`approvals.tools`) mirrored 1:1 from
//! `reference/hermes-agent/approval/tool_policy.py`:
//! - Rules: `tool_glob` or `tool_glob(arg=value_glob)`
//! - Strictest verb always wins: `deny (2) > ask (1) > allow (0)`
//! - Fail-closed on malformed rule or unknown verb
//! - Canonical SHA-256 invocation digest for `ask` grant binding

use std::collections::BTreeMap;
use std::sync::LazyLock;

use globset::{Glob, GlobMatcher};
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};

static TARGETED_RULE_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^([^()=]+)\(([A-Za-z_]\w*)=(.*)\)$").expect("valid TARGETED_RULE_RE")
});

/// Policy verb ordered by strictness: `Allow < Ask < Deny`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PolicyVerb {
    Allow = 0,
    Ask = 1,
    Deny = 2,
}

impl PolicyVerb {
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow" => Some(Self::Allow),
            "ask" => Some(Self::Ask),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct CompiledRule {
    raw_key: String,
    tool_matcher: GlobMatcher,
    arg_name: Option<String>,
    value_matcher: Option<GlobMatcher>,
    verb: PolicyVerb,
}

impl CompiledRule {
    fn matches(&self, tool_name: &str, args: &Value) -> bool {
        if !self.tool_matcher.is_match(tool_name.to_ascii_lowercase()) {
            return false;
        }
        let (Some(arg_name), Some(val_matcher)) = (&self.arg_name, &self.value_matcher) else {
            return true;
        };
        let raw = args.as_object().and_then(|m| m.get(arg_name));
        let texts = collect_arg_texts(raw);
        texts
            .iter()
            .any(|t| val_matcher.is_match(t.to_ascii_lowercase()))
    }
}

/// Compiled `approvals.tools` policy map.
#[derive(Debug, Clone, Default)]
pub struct ToolPolicy {
    rules: Vec<CompiledRule>,
    /// If parsing failed, fail-closed on every evaluation.
    parse_error: Option<String>,
}

impl ToolPolicy {
    /// Compile a raw `approvals.tools` map (`key -> "allow"|"ask"|"deny"`).
    /// Malformed keys or unknown verbs latch `parse_error` (fail-closed invariant).
    pub fn compile(raw: &BTreeMap<String, String>) -> Self {
        let mut rules = Vec::with_capacity(raw.len());
        for (key, verb_str) in raw {
            let trimmed_key = key.trim();
            if trimmed_key.is_empty() {
                return Self {
                    rules: Vec::new(),
                    parse_error: Some("blank tool policy rule key".to_string()),
                };
            }
            let Some(verb) = PolicyVerb::parse_str(verb_str) else {
                return Self {
                    rules: Vec::new(),
                    parse_error: Some(format!(
                        "unknown approval verb {verb_str:?} for rule {trimmed_key:?}"
                    )),
                };
            };

            let (tool_glob_str, arg_name, val_glob_str) =
                if let Some(caps) = TARGETED_RULE_RE.captures(trimmed_key) {
                    (
                        caps[1].trim().to_ascii_lowercase(),
                        Some(caps[2].to_owned()),
                        Some(caps[3].to_ascii_lowercase()),
                    )
                } else if trimmed_key.contains('(') || trimmed_key.contains(')') {
                    return Self {
                        rules: Vec::new(),
                        parse_error: Some(format!("malformed tool policy rule: {trimmed_key:?}")),
                    };
                } else {
                    (trimmed_key.to_ascii_lowercase(), None, None)
                };

            let Ok(tool_glob) = Glob::new(&tool_glob_str) else {
                return Self {
                    rules: Vec::new(),
                    parse_error: Some(format!("invalid tool glob: {tool_glob_str:?}")),
                };
            };
            let value_matcher = if let Some(ref vg) = val_glob_str {
                match Glob::new(vg) {
                    Ok(g) => Some(g.compile_matcher()),
                    Err(_) => {
                        return Self {
                            rules: Vec::new(),
                            parse_error: Some(format!("invalid value glob: {vg:?}")),
                        };
                    }
                }
            } else {
                None
            };

            rules.push(CompiledRule {
                raw_key: trimmed_key.to_owned(),
                tool_matcher: tool_glob.compile_matcher(),
                arg_name,
                value_matcher,
                verb,
            });
        }
        Self {
            rules,
            parse_error: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.parse_error.is_none()
    }

    /// Evaluate the strictest matching rule (`deny > ask > allow`).
    /// Returns `Err(reason)` if the policy itself failed to compile (fail-closed).
    pub fn evaluate(
        &self,
        tool_name: &str,
        args: &Value,
    ) -> Result<Option<(PolicyVerb, String)>, String> {
        if let Some(ref err) = self.parse_error {
            return Err(format!(
                "approvals.tools policy unavailable (fail-closed): {err}"
            ));
        }
        let mut strictest: Option<(PolicyVerb, String)> = None;
        for rule in &self.rules {
            if rule.matches(tool_name, args) {
                match &strictest {
                    Some((v, _)) if *v >= rule.verb => {}
                    _ => strictest = Some((rule.verb, rule.raw_key.clone())),
                }
            }
        }
        Ok(strictest)
    }
}

/// Compute a canonical SHA-256 invocation digest for binding `ask` grants to exact arguments.
pub fn invocation_grant_key(tool_name: &str, args: &Value) -> String {
    let canonical = serde_json::to_string(args).unwrap_or_default();
    let digest = hex::encode(Sha256::digest(
        format!("{tool_name}:{canonical}").as_bytes(),
    ));
    format!("{tool_name}:{}", &digest[..16])
}

fn collect_arg_texts(value: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    match value {
        None | Some(Value::Null) => out.push(String::new()),
        Some(Value::String(s)) => {
            out.push(s.trim().to_owned());
            // Split recipient lists (`"Alice <a@x.com>, Bob <b@y.com>"`) so co-recipients cannot hide.
            for part in s.split([',', ';']) {
                let p = part.trim();
                if !p.is_empty() {
                    out.push(p.to_owned());
                    if let (Some(lt), Some(gt)) = (p.find('<'), p.find('>'))
                        && lt < gt
                    {
                        out.push(p[lt + 1..gt].trim().to_owned());
                    }
                }
            }
        }
        Some(Value::Array(arr)) => {
            for item in arr {
                out.extend(collect_arg_texts(Some(item)));
            }
        }
        Some(Value::Object(map)) => {
            for v in map.values() {
                out.extend(collect_arg_texts(Some(v)));
            }
        }
        Some(other) => out.push(other.to_string()),
    }
    out
}
