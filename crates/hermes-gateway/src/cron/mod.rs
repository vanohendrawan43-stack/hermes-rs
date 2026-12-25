//! Cron scheduler subsystem mirrored 1:1 from `./reference/hermes-agent/cron/`:
//! - `store`: locked atomic `jobs.json` implementing `hermes_types::traits::CronStore`
//! - `db`: SQLite operational ledgers (`executions.db`, `deliveries.db`, `notepad.db`)
//! - `schedule`: `every`, one-shot `in <dur>` / ISO-8601, 5-field cron (`croner`), IANA tz (`chrono-tz`), grace & deterministic jitter
//! - `runner`: `prompt` (live `AIAgent`), `script`, `monitor` (hash-suppressed diff), 60s ticker, inactivity watchdog & multi-target delivery

pub mod db;
pub mod runner;
pub mod schedule;
pub mod store;
