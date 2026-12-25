//! Schedule parser & evaluator mirrored from `./reference/hermes-agent/cron/jobs_time.py`,
//! `cron/jobs.py`, and `cron/occurrences.py`.

use std::str::FromStr;

use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use croner::Cron;
use sha2::{Digest, Sha256};

pub const MIN_GRACE_MINUTES: i64 = 0;
pub const MAX_GRACE_MINUTES: i64 = 24 * 60;
pub const MAX_JITTER_SECONDS: i64 = 3600;
pub const DEFAULT_GRACE_SECONDS: u64 = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleKind {
    /// Fixed interval in seconds (`every 5m`, `every 2h`, `30s`).
    Every { seconds: u64 },
    /// One-shot absolute UTC timestamp (`in 10m` or RFC3339 ISO-8601).
    OneShotAt { at: DateTime<Utc> },
    /// Standard 5-field cron expression (`*/5 * * * *`, `0 9 * * 1-5`).
    CronExpr { expr: String },
}

/// Parse a human duration string such as `30s`, `5m`, `2h`, `1d`, `1h30m` into total seconds.
pub fn parse_duration_seconds(raw: &str) -> Result<u64, String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Err("empty duration".to_string());
    }
    let mut total = 0u64;
    let mut num_buf = String::new();
    let mut parsed_any = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            num_buf.push(ch);
        } else if ch.is_ascii_whitespace() {
            continue;
        } else {
            let n: u64 = num_buf
                .parse()
                .map_err(|_| format!("invalid duration number in '{raw}'"))?;
            num_buf.clear();
            let mult = match ch {
                's' => 1,
                'm' => 60,
                'h' => 3600,
                'd' => 86_400,
                'w' => 604_800,
                other => return Err(format!("unknown duration unit '{other}' in '{raw}'")),
            };
            total = total.saturating_add(n.saturating_mul(mult));
            parsed_any = true;
        }
    }
    if !num_buf.is_empty() {
        return Err(format!("trailing digits without unit in duration '{raw}'"));
    }
    if !parsed_any || total == 0 {
        return Err(format!("duration must be positive: '{raw}'"));
    }
    Ok(total)
}

/// Parse a Hermes cron schedule specification:
/// - `every <dur>` (e.g. `every 5m`, `every 1h30m`)
/// - `in <dur>` (one-shot relative to `now`, e.g. `in 15m`)
/// - ISO-8601 / RFC3339 timestamp (one-shot)
/// - 5-field cron expression (validated with `croner`)
/// - Bare duration shorthand (`30m`, `2h`) treated as `every <dur>`
pub fn parse_schedule(spec: &str, now: DateTime<Utc>) -> Result<ScheduleKind, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("schedule cannot be empty".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("every ") {
        let secs = parse_duration_seconds(rest)?;
        return Ok(ScheduleKind::Every { seconds: secs });
    }
    if let Some(rest) = lower.strip_prefix("in ") {
        let secs = parse_duration_seconds(rest)?;
        return Ok(ScheduleKind::OneShotAt {
            at: now + Duration::seconds(secs as i64),
        });
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(ScheduleKind::OneShotAt {
            at: dt.with_timezone(&Utc),
        });
    }
    // 5-field cron expression
    let field_count = trimmed.split_whitespace().count();
    if field_count == 5 {
        Cron::new(trimmed)
            .parse()
            .map_err(|e| format!("invalid 5-field cron expression '{trimmed}': {e}"))?;
        return Ok(ScheduleKind::CronExpr {
            expr: trimmed.to_string(),
        });
    }
    // Bare duration shorthand (`15m`, `2h`)
    if let Ok(secs) = parse_duration_seconds(trimmed) {
        return Ok(ScheduleKind::Every { seconds: secs });
    }
    Err(format!("unsupported schedule syntax: '{trimmed}'"))
}

/// Validate an optional IANA timezone name (`Asia/Hong_Kong`, `America/New_York`, `UTC`).
pub fn normalize_timezone(tz: Option<&str>) -> Result<Option<Tz>, String> {
    let Some(raw) = tz.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    Tz::from_str(raw)
        .map(Some)
        .map_err(|_| format!("Unknown IANA timezone '{raw}'"))
}

/// Validate `grace_minutes` (`0..=1440`; `0` = never catch up).
pub fn normalize_grace_minutes(minutes: Option<i64>) -> Result<Option<u64>, String> {
    let Some(m) = minutes else {
        return Ok(None);
    };
    if !(MIN_GRACE_MINUTES..=MAX_GRACE_MINUTES).contains(&m) {
        return Err(format!(
            "grace_minutes must be between {MIN_GRACE_MINUTES} and {MAX_GRACE_MINUTES}, got {m}"
        ));
    }
    Ok(Some(m as u64))
}

/// Validate `jitter_seconds` (`0..=3600`; `0` collapses to `None`).
pub fn normalize_jitter_seconds(seconds: Option<i64>) -> Result<Option<u64>, String> {
    let Some(s) = seconds else {
        return Ok(None);
    };
    if !(0..=MAX_JITTER_SECONDS).contains(&s) {
        return Err(format!(
            "jitter_seconds must be between 0 and {MAX_JITTER_SECONDS}, got {s}"
        ));
    }
    if s == 0 { Ok(None) } else { Ok(Some(s as u64)) }
}

/// Compute the next UTC run instant strictly after `after` in the job's optional IANA timezone.
pub fn next_run_after(
    kind: &ScheduleKind,
    after: DateTime<Utc>,
    tz: Option<Tz>,
) -> Result<Option<DateTime<Utc>>, String> {
    match kind {
        ScheduleKind::Every { seconds } => Ok(Some(after + Duration::seconds(*seconds as i64))),
        ScheduleKind::OneShotAt { at } => {
            if *at > after {
                Ok(Some(*at))
            } else {
                Ok(None)
            }
        }
        ScheduleKind::CronExpr { expr } => {
            let cron = Cron::new(expr)
                .parse()
                .map_err(|e| format!("invalid cron expression '{expr}': {e}"))?;
            if let Some(zone) = tz {
                let zoned_after = after.with_timezone(&zone);
                let next = cron
                    .find_next_occurrence(&zoned_after, false)
                    .map_err(|e| format!("failed to compute next cron occurrence: {e}"))?;
                Ok(Some(next.with_timezone(&Utc)))
            } else {
                let next = cron
                    .find_next_occurrence(&after, false)
                    .map_err(|e| format!("failed to compute next cron occurrence: {e}"))?;
                Ok(Some(next))
            }
        }
    }
}

/// Deterministic late-only jitter offset (`cron/occurrences.py::spread_offset_seconds`).
/// Keyed on `(salt, job_id, slot_iso)` so restarts produce the exact same delay,
/// bounded strictly below `grace_secs` when `grace_secs > 1`.
pub fn deterministic_jitter_seconds(
    salt: &str,
    job_id: &str,
    slot_iso: &str,
    max_jitter_secs: u64,
    grace_secs: u64,
) -> u64 {
    if max_jitter_secs == 0 {
        return 0;
    }
    let cap = if grace_secs > 1 {
        max_jitter_secs.min(grace_secs - 1)
    } else {
        max_jitter_secs
    };
    if cap == 0 {
        return 0;
    }
    let mut hasher = Sha256::new();
    hasher.update(salt.as_bytes());
    hasher.update(b":");
    hasher.update(job_id.as_bytes());
    hasher.update(b":");
    hasher.update(slot_iso.as_bytes());
    let digest = hasher.finalize();
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&digest[..8]);
    let val = u64::from_be_bytes(buf);
    val % (cap + 1)
}

/// Returns `true` if a due occurrence at `scheduled_at` is still within its catch-up grace window at `now`.
pub fn is_within_grace(scheduled_at: DateTime<Utc>, now: DateTime<Utc>, grace_secs: u64) -> bool {
    if now < scheduled_at {
        return false;
    }
    let late_secs = (now - scheduled_at).num_seconds().max(0) as u64;
    late_secs <= grace_secs
}
