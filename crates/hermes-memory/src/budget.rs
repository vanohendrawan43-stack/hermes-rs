//! Hard budget guardrails & `ext_budget_ledger` SQLite extension table (Fase 10).
//!
//! Zero breaking changes to `state.db` v35: uses an isolated `ext_budget_ledger`
//! table created on demand without modifying any of the 20 core v35 tables.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hermes_types::config::{BudgetConfig, BudgetExceededAction};
use hermes_types::traits::{BudgetChecker, BudgetSnapshot, BudgetVerdict};
use hermes_types::wire::TokenUsage;
use hermes_types::{HermesError, Result as HermesResult};
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::sqlite::SessionDb;

/// Per-model token pricing in USD per 1,000,000 tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModelPricing {
    pub input_per_million: f64,
    pub output_per_million: f64,
    pub cache_read_per_million: f64,
    pub cache_write_per_million: f64,
}

impl ModelPricing {
    pub const fn new(input: f64, output: f64, cache_read: f64, cache_write: f64) -> Self {
        Self {
            input_per_million: input,
            output_per_million: output,
            cache_read_per_million: cache_read,
            cache_write_per_million: cache_write,
        }
    }

    pub const fn free() -> Self {
        Self::new(0.0, 0.0, 0.0, 0.0)
    }

    /// Calculate exact USD cost for `usage` (including cache read/write and reasoning tokens).
    pub fn compute_cost_usd(&self, usage: &TokenUsage) -> f64 {
        let input_cost = (usage.input_tokens as f64 / 1_000_000.0) * self.input_per_million;
        let output_total = usage.output_tokens.saturating_add(usage.reasoning_tokens);
        let output_cost = (output_total as f64 / 1_000_000.0) * self.output_per_million;
        let cache_read_cost =
            (usage.cache_read_tokens as f64 / 1_000_000.0) * self.cache_read_per_million;
        let cache_write_cost =
            (usage.cache_write_tokens as f64 / 1_000_000.0) * self.cache_write_per_million;
        input_cost + output_cost + cache_read_cost + cache_write_cost
    }
}

/// Resolve pricing for `model` (checking `custom_pricing` overrides first, then built-in table).
pub fn resolve_model_pricing(
    model: &str,
    custom_pricing: &BTreeMap<String, [f64; 4]>,
) -> ModelPricing {
    if let Some(&[inp, out, cr, cw]) = custom_pricing.get(model) {
        return ModelPricing::new(inp, out, cr, cw);
    }
    let m = model.trim().to_ascii_lowercase();
    if m.starts_with("ollama/") || m.starts_with("lmstudio/") || m.contains(":free") {
        return ModelPricing::free();
    }
    if m.contains("claude-opus") || m.contains("claude-3-opus") {
        return ModelPricing::new(15.0, 75.0, 1.5, 18.75);
    }
    if m.contains("claude-sonnet")
        || m.contains("claude-3.5-sonnet")
        || m.contains("claude-3-7-sonnet")
    {
        return ModelPricing::new(3.0, 15.0, 0.30, 3.75);
    }
    if m.contains("claude-haiku") {
        return ModelPricing::new(0.80, 4.0, 0.08, 1.0);
    }
    if m.contains("gpt-4o-mini")
        || m.contains("gpt-5-mini")
        || m.contains("o4-mini")
        || m.contains("o3-mini")
    {
        return ModelPricing::new(0.15, 0.60, 0.075, 0.15);
    }
    if m.contains("gpt-4o") || m.contains("gpt-5") || m.contains("o1") || m.contains("o3") {
        return ModelPricing::new(2.50, 10.0, 1.25, 2.50);
    }
    if m.contains("gemini") && m.contains("flash") {
        return ModelPricing::new(0.15, 0.60, 0.0375, 0.15);
    }
    if m.contains("gemini") && m.contains("pro") {
        return ModelPricing::new(1.25, 10.0, 0.3125, 1.25);
    }
    if m.contains("deepseek-r1") || m.contains("deepseek-reasoner") {
        return ModelPricing::new(0.55, 2.19, 0.14, 0.55);
    }
    if m.contains("deepseek") {
        return ModelPricing::new(0.27, 1.10, 0.07, 0.27);
    }
    // Conservative fallback for unknown commercial models.
    ModelPricing::new(1.0, 3.0, 0.25, 1.25)
}

/// Ensure the `ext_budget_ledger` table and its indexes exist on `db` without touching core v35 tables.
pub fn ensure_budget_ledger_schema(db: &SessionDb) -> HermesResult<()> {
    db.with_write_tx(|conn| {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS ext_budget_ledger (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp REAL NOT NULL,
                session_id TEXT NOT NULL,
                profile TEXT NOT NULL,
                model TEXT NOT NULL,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                cache_write_tokens INTEGER NOT NULL DEFAULT 0,
                reasoning_tokens INTEGER NOT NULL DEFAULT 0,
                cost_usd REAL NOT NULL DEFAULT 0.0
            );
            CREATE INDEX IF NOT EXISTS idx_ext_budget_ts
                ON ext_budget_ledger(profile, timestamp);
            CREATE INDEX IF NOT EXISTS idx_ext_budget_sess
                ON ext_budget_ledger(session_id);",
        )?;
        Ok(())
    })
    .map_err(|e| HermesError::Io(std::io::Error::other(e.to_string())))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetLedgerEntry {
    pub id: i64,
    pub timestamp: f64,
    pub session_id: String,
    pub profile: String,
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub reasoning_tokens: i64,
    pub cost_usd: f64,
}

/// Daily aggregated spend & token bucket for the Dashboard SVG chart (Wave 8).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DailyBudgetPoint {
    pub date: String,
    pub calls: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cost_usd: f64,
}

/// Aggregate daily calls, tokens, and USD spend for the last `days` calendar days (UTC),
/// always returning `days` sorted buckets (`YYYY-MM-DD`) zero-filled for idle days.
pub fn daily_series_last_n_days(
    db: &SessionDb,
    profile: &str,
    days: usize,
) -> Vec<DailyBudgetPoint> {
    let n = days.clamp(1, 90);
    let today = chrono::Utc::now().date_naive();
    let start_date = today - chrono::Duration::days((n - 1) as i64);
    let mut buckets: BTreeMap<String, DailyBudgetPoint> = BTreeMap::new();
    for i in 0..n {
        let d = start_date + chrono::Duration::days(i as i64);
        let key = d.format("%Y-%m-%d").to_string();
        buckets.insert(
            key.clone(),
            DailyBudgetPoint {
                date: key,
                calls: 0,
                input_tokens: 0,
                output_tokens: 0,
                cost_usd: 0.0,
            },
        );
    }

    let cutoff_ts = start_date
        .and_hms_opt(0, 0, 0)
        .map(|dt| dt.and_utc().timestamp() as f64)
        .unwrap_or(0.0);

    let _ = ensure_budget_ledger_schema(db);
    let _ = db.with_read(|conn| {
        let sql = if profile.is_empty() || profile == "default" {
            "SELECT strftime('%Y-%m-%d', timestamp, 'unixepoch') AS day,
                    COUNT(*),
                    COALESCE(SUM(input_tokens), 0),
                    COALESCE(SUM(output_tokens), 0),
                    COALESCE(SUM(cost_usd), 0.0)
             FROM ext_budget_ledger
             WHERE timestamp >= ?1
             GROUP BY day"
        } else {
            "SELECT strftime('%Y-%m-%d', timestamp, 'unixepoch') AS day,
                    COUNT(*),
                    COALESCE(SUM(input_tokens), 0),
                    COALESCE(SUM(output_tokens), 0),
                    COALESCE(SUM(cost_usd), 0.0)
             FROM ext_budget_ledger
             WHERE timestamp >= ?1 AND profile = ?2
             GROUP BY day"
        };
        let mut stmt = conn.prepare(sql)?;
        let mut collect_row = |day: Option<String>, calls: i64, inp: i64, out: i64, cost: f64| {
            if let Some(d) = day
                && let Some(bucket) = buckets.get_mut(&d)
            {
                bucket.calls = calls;
                bucket.input_tokens = inp;
                bucket.output_tokens = out;
                bucket.cost_usd = cost;
            }
        };
        if profile.is_empty() || profile == "default" {
            let rows = stmt.query_map(params![cutoff_ts], |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, f64>(4)?,
                ))
            })?;
            for row in rows.flatten() {
                collect_row(row.0, row.1, row.2, row.3, row.4);
            }
        } else {
            let rows = stmt.query_map(params![cutoff_ts, profile], |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, f64>(4)?,
                ))
            })?;
            for row in rows.flatten() {
                collect_row(row.0, row.1, row.2, row.3, row.4);
            }
        }
        Ok(())
    });

    buckets.into_values().collect()
}

fn now_epoch_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Durable SQLite-backed `BudgetGuard` implementing `BudgetChecker`.
pub struct BudgetGuard {
    db: Arc<SessionDb>,
    pub config: BudgetConfig,
}

impl BudgetGuard {
    pub fn new(db: Arc<SessionDb>, config: BudgetConfig) -> HermesResult<Self> {
        ensure_budget_ledger_schema(&db)?;
        Ok(Self { db, config })
    }

    pub fn list_recent(&self, limit: usize) -> HermesResult<Vec<BudgetLedgerEntry>> {
        self.db
            .with_read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, timestamp, session_id, profile, model,
                            input_tokens, output_tokens, cache_read_tokens,
                            cache_write_tokens, reasoning_tokens, cost_usd
                     FROM ext_budget_ledger
                     ORDER BY id DESC LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![limit as i64], |r| {
                    Ok(BudgetLedgerEntry {
                        id: r.get(0)?,
                        timestamp: r.get(1)?,
                        session_id: r.get(2)?,
                        profile: r.get(3)?,
                        model: r.get(4)?,
                        input_tokens: r.get(5)?,
                        output_tokens: r.get(6)?,
                        cache_read_tokens: r.get(7)?,
                        cache_write_tokens: r.get(8)?,
                        reasoning_tokens: r.get(9)?,
                        cost_usd: r.get(10)?,
                    })
                })?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                Ok(out)
            })
            .map_err(|e| HermesError::Io(std::io::Error::other(e.to_string())))
    }

    fn compute_snapshot_at(
        &self,
        session_id: Option<&str>,
        profile: &str,
        now: f64,
    ) -> BudgetSnapshot {
        let day_cutoff = now - 86_400.0;
        let month_cutoff = now - (30.0 * 86_400.0);
        let res = self.db.with_read(|conn| {
            let (daily, monthly, total_calls): (f64, f64, i64) = if profile.is_empty() {
                let d = conn.query_row(
                    "SELECT COALESCE(SUM(cost_usd), 0.0) FROM ext_budget_ledger
                     WHERE timestamp >= ?1",
                    params![day_cutoff],
                    |r| r.get(0),
                )?;
                let m = conn.query_row(
                    "SELECT COALESCE(SUM(cost_usd), 0.0) FROM ext_budget_ledger
                     WHERE timestamp >= ?1",
                    params![month_cutoff],
                    |r| r.get(0),
                )?;
                let c =
                    conn.query_row("SELECT COUNT(*) FROM ext_budget_ledger", [], |r| r.get(0))?;
                (d, m, c)
            } else {
                let d = conn.query_row(
                    "SELECT COALESCE(SUM(cost_usd), 0.0) FROM ext_budget_ledger
                     WHERE profile=?1 AND timestamp >= ?2",
                    params![profile, day_cutoff],
                    |r| r.get(0),
                )?;
                let m = conn.query_row(
                    "SELECT COALESCE(SUM(cost_usd), 0.0) FROM ext_budget_ledger
                     WHERE profile=?1 AND timestamp >= ?2",
                    params![profile, month_cutoff],
                    |r| r.get(0),
                )?;
                let c = conn.query_row(
                    "SELECT COUNT(*) FROM ext_budget_ledger WHERE profile=?1",
                    params![profile],
                    |r| r.get(0),
                )?;
                (d, m, c)
            };
            let session_spend: f64 = if let Some(sid) = session_id {
                conn.query_row(
                    "SELECT COALESCE(SUM(cost_usd), 0.0) FROM ext_budget_ledger
                     WHERE session_id=?1",
                    params![sid],
                    |r| r.get(0),
                )?
            } else {
                0.0
            };
            Ok((daily, monthly, session_spend, total_calls as usize))
        });

        let (daily_spend_usd, monthly_spend_usd, session_spend_usd, total_calls) =
            res.unwrap_or((0.0, 0.0, 0.0, 0));
        BudgetSnapshot {
            daily_spend_usd,
            monthly_spend_usd,
            session_spend_usd,
            daily_limit_usd: self.config.daily_limit_usd,
            monthly_limit_usd: self.config.monthly_limit_usd,
            per_session_limit_usd: self.config.per_session_limit_usd,
            total_calls,
        }
    }
}

impl BudgetChecker for BudgetGuard {
    fn check_budget(&self, session_id: &str, profile: &str, model: &str) -> BudgetVerdict {
        if !self.config.enabled {
            return BudgetVerdict::Allow {
                warning: None,
                utilization_ratio: 0.0,
            };
        }
        // Local/free models never get blocked by USD spend guardrails.
        let pricing = resolve_model_pricing(model, &self.config.custom_pricing);
        if pricing.input_per_million == 0.0 && pricing.output_per_million == 0.0 {
            return BudgetVerdict::Allow {
                warning: None,
                utilization_ratio: 0.0,
            };
        }

        let snap = self.compute_snapshot_at(Some(session_id), profile, now_epoch_secs());

        let checks = [
            ("daily", snap.daily_spend_usd, snap.daily_limit_usd),
            ("monthly", snap.monthly_spend_usd, snap.monthly_limit_usd),
            (
                "per-session",
                snap.session_spend_usd,
                snap.per_session_limit_usd,
            ),
        ];

        let mut max_ratio = 0.0f64;
        for (label, spend, limit_opt) in checks {
            if let Some(limit) = limit_opt
                && limit > 0.0
            {
                let ratio = spend / limit;
                if ratio > max_ratio {
                    max_ratio = ratio;
                }
                if spend >= limit {
                    let reason =
                        format!("{label} budget limit exceeded (${spend:.4} / ${limit:.4})");
                    return match &self.config.on_exceeded {
                        BudgetExceededAction::HardStop => BudgetVerdict::HardStop { reason },
                        BudgetExceededAction::DowngradeToModel { fallback_model } => {
                            BudgetVerdict::DowngradeToModel {
                                fallback_model: fallback_model.clone(),
                                reason,
                            }
                        }
                    };
                }
            }
        }

        let warning = if max_ratio >= self.config.warning_threshold_ratio {
            Some(format!(
                "budget utilization reached {:.0}% of configured limit",
                max_ratio * 100.0
            ))
        } else {
            None
        };

        BudgetVerdict::Allow {
            warning,
            utilization_ratio: max_ratio,
        }
    }

    fn record_usage(
        &self,
        session_id: &str,
        profile: &str,
        model: &str,
        usage: &TokenUsage,
    ) -> HermesResult<f64> {
        let pricing = resolve_model_pricing(model, &self.config.custom_pricing);
        let cost = pricing.compute_cost_usd(usage);
        let ts = now_epoch_secs();
        self.db
            .with_write_tx(|conn| {
                conn.execute(
                    "INSERT INTO ext_budget_ledger
                     (timestamp, session_id, profile, model, input_tokens, output_tokens,
                      cache_read_tokens, cache_write_tokens, reasoning_tokens, cost_usd)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        ts,
                        session_id,
                        profile,
                        model,
                        usage.input_tokens as i64,
                        usage.output_tokens as i64,
                        usage.cache_read_tokens as i64,
                        usage.cache_write_tokens as i64,
                        usage.reasoning_tokens as i64,
                        cost,
                    ],
                )?;
                Ok(())
            })
            .map_err(|e| HermesError::Io(std::io::Error::other(e.to_string())))?;
        Ok(cost)
    }

    fn snapshot(&self, session_id: Option<&str>, profile: &str) -> BudgetSnapshot {
        self.compute_snapshot_at(session_id, profile, now_epoch_secs())
    }
}
