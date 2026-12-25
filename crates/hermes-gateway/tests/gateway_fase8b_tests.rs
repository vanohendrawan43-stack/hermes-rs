#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use futures::stream;
use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_gateway::GatewayAgentFactory;
use hermes_gateway::adapter::{PlatformAdapter, SendResult};
use hermes_gateway::bots::{
    BotChainGuard, BotProfile, BotRelayMailbox, BotRoster, DEFAULT_ENVELOPE_TTL_SECONDS, RelayReply,
};
use hermes_gateway::cron::db::{DeliveriesDb, ExecutionsDb, MAX_NOTEPAD_VALUE_BYTES, NotepadDb};
use hermes_gateway::cron::runner::CronRunner;
use hermes_gateway::cron::schedule::{
    ScheduleKind, deterministic_jitter_seconds, is_within_grace, next_run_after,
    normalize_grace_minutes, normalize_jitter_seconds, normalize_timezone, parse_schedule,
};
use hermes_gateway::cron::store::FileCronStore;
use hermes_gateway::session::Platform;
use hermes_gateway::session_rules_automation::{
    FOLDED_COMPLETION_TEXT, GoalContract, GoalState, HeartbeatState, LoopState, admits_identity,
    encode_completion_identity, folded_payload, goal_round_key,
};
use hermes_providers::{CompletionRequest, ProviderResult, ProviderTransport, TransportStream};
use hermes_types::traits::{CronJobRecord, CronStore};
use hermes_types::wire::{ApiMode, FinishReason, Role, StreamEvent};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

struct CountingCronProvider {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ProviderTransport for CountingCronProvider {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        _cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let last_user = request
            .messages
            .iter()
            .rev()
            .find(|m| matches!(m.role, Role::User))
            .and_then(|m| m.content.as_ref())
            .map(|c| c.as_text())
            .unwrap_or_default();
        let reply = format!("Cron AIAgent ran: {last_user}");
        let events: Vec<ProviderResult<StreamEvent>> = vec![
            Ok(StreamEvent::TextDelta { text: reply }),
            Ok(StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: None,
            }),
        ];
        Ok(Box::pin(stream::iter(events)))
    }
}

fn counting_factory(counter: Arc<AtomicUsize>) -> GatewayAgentFactory {
    Arc::new(move |session_id: &str, _model: Option<&str>| {
        let cfg = AgentConfig {
            platform: "cron".to_string(),
            ..Default::default()
        };
        Ok(AIAgent::new(
            cfg,
            Arc::new(CountingCronProvider {
                calls: Arc::clone(&counter),
            }) as Arc<dyn ProviderTransport>,
            None,
        )
        .with_session_id(session_id))
    })
}

struct RecordingAdapter {
    platform: Platform,
    sent: Arc<Mutex<Vec<(String, String)>>>,
}

#[async_trait]
impl PlatformAdapter for RecordingAdapter {
    fn platform(&self) -> Platform {
        self.platform
    }

    async fn connect(&self) -> Result<(), String> {
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), String> {
        Ok(())
    }

    async fn send(
        &self,
        chat_id: &str,
        content: &str,
        _metadata: Option<&Value>,
    ) -> Result<SendResult, String> {
        self.sent
            .lock()
            .push((chat_id.to_string(), content.to_string()));
        Ok(SendResult::ok("rec-msg-1"))
    }
}

#[test]
fn test_cron_schedule_parser_iana_tz_grace_and_deterministic_jitter() {
    let now = Utc.with_ymd_and_hms(2026, 12, 25, 0, 0, 0).unwrap();

    // 1. every / duration / in / ISO-8601 / 5-field cron
    assert_eq!(
        parse_schedule("every 5m", now).unwrap(),
        ScheduleKind::Every { seconds: 300 }
    );
    assert_eq!(
        parse_schedule("in 10m", now).unwrap(),
        ScheduleKind::OneShotAt {
            at: now + chrono::Duration::minutes(10)
        }
    );
    assert!(matches!(
        parse_schedule("2026-12-26T09:00:00Z", now).unwrap(),
        ScheduleKind::OneShotAt { .. }
    ));
    let cron_sched = parse_schedule("0 9 * * *", now).unwrap();

    // 2. IANA timezone: 09:00 Asia/Hong_Kong (UTC+8) = 01:00 UTC!
    let hk_tz = normalize_timezone(Some("Asia/Hong_Kong")).unwrap();
    let next_hk = next_run_after(&cron_sched, now, hk_tz).unwrap().unwrap();
    assert_eq!(
        next_hk,
        Utc.with_ymd_and_hms(2026, 12, 25, 1, 0, 0).unwrap()
    );

    // Invalid IANA timezone rejected
    assert!(normalize_timezone(Some("Mars/Olympus")).is_err());

    // 3. Grace minutes validation (`0` = never catch up)
    assert_eq!(normalize_grace_minutes(Some(0)).unwrap(), Some(0));
    assert!(normalize_grace_minutes(Some(1441)).is_err());
    assert!(is_within_grace(
        now,
        now + chrono::Duration::seconds(60),
        300
    ));
    assert!(!is_within_grace(
        now,
        now + chrono::Duration::seconds(60),
        0
    ));

    // 4. Deterministic jitter bounded strictly below grace window
    assert_eq!(normalize_jitter_seconds(Some(0)).unwrap(), None);
    let j1 = deterministic_jitter_seconds("salt-1", "job-a", "2026-12-25T01:00:00Z", 120, 60);
    let j2 = deterministic_jitter_seconds("salt-1", "job-a", "2026-12-25T01:00:00Z", 120, 60);
    assert_eq!(j1, j2, "jitter must be deterministic across restarts");
    assert!(j1 < 60, "jitter must stay below grace_secs");
}

#[tokio::test]
async fn test_cron_store_and_sqlite_operational_dbs() {
    let tmp = tempfile::tempdir().unwrap();
    let store = FileCronStore::new(tmp.path());

    let job = CronJobRecord {
        id: "j-1".to_string(),
        name: Some("Daily Digest".to_string()),
        schedule: "every 1h".to_string(),
        prompt: "Summarize updates".to_string(),
        enabled: true,
        timezone: Some("UTC".to_string()),
        deliver: Some(json!("local")),
        next_run_at: None,
        extra: BTreeMap::new(),
    };
    store.upsert_job(job.clone()).await.unwrap();
    assert_eq!(store.list_jobs().await.unwrap().len(), 1);
    assert!(store.pause_job("j-1").unwrap());
    assert!(!store.get_job("j-1").await.unwrap().unwrap().enabled);
    assert!(store.resume_job("j-1").unwrap());
    assert!(store.get_job("j-1").await.unwrap().unwrap().enabled);
    assert!(store.delete_job("j-1").await.unwrap());
    assert!(store.list_jobs().await.unwrap().is_empty());

    // executions.db
    let exec_db = ExecutionsDb::open(tmp.path().join("executions.db")).unwrap();
    let eid = exec_db
        .claim_execution("j-1", "ticker", Some("2026-12-25T01:00:00Z"))
        .unwrap();
    exec_db.mark_running(&eid).unwrap();
    exec_db.touch_progress(&eid).unwrap();
    exec_db
        .finish_execution(&eid, "completed", None, Some("delivered"))
        .unwrap();
    let rows = exec_db.list_for_job("j-1").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, "completed");

    // deliveries.db
    let del_db = DeliveriesDb::open(tmp.path().join("deliveries.db")).unwrap();
    del_db
        .enqueue(&eid, "j-1", "telegram:123", "hello")
        .unwrap();
    del_db
        .mark_terminal(&eid, "telegram:123", "delivered", None)
        .unwrap();
    let drows = del_db.list_for_execution(&eid).unwrap();
    assert_eq!(drows.len(), 1);
    assert_eq!(drows[0].status, "delivered");

    // notepad.db + 16 KiB value cap
    let np = NotepadDb::open(tmp.path().join("notepad.db")).unwrap();
    np.set_note("j-1", "cursor", "42").unwrap();
    assert_eq!(np.get_note("j-1", "cursor").unwrap().as_deref(), Some("42"));
    let oversized = "x".repeat(MAX_NOTEPAD_VALUE_BYTES + 1);
    assert!(np.set_note("j-1", "big", &oversized).is_err());
    assert_eq!(np.clear_job("j-1").unwrap(), 1);
}

#[tokio::test]
async fn test_cron_runner_prompt_script_monitor_watchdog_and_multitarget_delivery() {
    let tmp = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let runner =
        Arc::new(CronRunner::new(tmp.path(), counting_factory(Arc::clone(&calls))).unwrap());

    let sent = Arc::new(Mutex::new(Vec::new()));
    runner.register_adapter(Arc::new(RecordingAdapter {
        platform: Platform::Telegram,
        sent: Arc::clone(&sent),
    }));

    // 1. Prompt job with notepad injection + multi-target delivery (`telegram:999` + `local`)
    runner
        .notepad
        .set_note("job-prompt", "cursor", "rev-7")
        .unwrap();
    let prompt_job = CronJobRecord {
        id: "job-prompt".to_string(),
        name: Some("Prompt Job".to_string()),
        schedule: "every 5m".to_string(),
        prompt: "Check status".to_string(),
        enabled: true,
        timezone: None,
        deliver: Some(json!(["telegram:999", "local"])),
        next_run_at: Some((Utc::now() - chrono::Duration::seconds(5)).to_rfc3339()),
        extra: BTreeMap::new(),
    };
    runner.store.upsert_job(prompt_job).await.unwrap();

    let tick_outcomes = runner.run_tick(Utc::now()).await.unwrap();
    assert_eq!(tick_outcomes.len(), 1);
    assert_eq!(tick_outcomes[0].status, "completed");
    assert!(tick_outcomes[0].output.contains("rev-7"));
    assert!(tick_outcomes[0].output.contains("Check status"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(sent.lock().len(), 1);
    assert_eq!(sent.lock()[0].0, "999");
    assert!(
        tmp.path()
            .join("output")
            .join("job-prompt")
            .join("cron_output.md")
            .exists()
    );

    // 2. Script job (native Windows/POSIX shell)
    let mut script_extra = BTreeMap::new();
    script_extra.insert("kind".to_string(), json!("script"));
    script_extra.insert("script".to_string(), json!("echo script-ok-123"));
    let script_job = CronJobRecord {
        id: "job-script".to_string(),
        name: None,
        schedule: "every 1h".to_string(),
        prompt: String::new(),
        enabled: true,
        timezone: None,
        deliver: None,
        next_run_at: None,
        extra: script_extra,
    };
    let s_out = runner
        .execute_job(&script_job, "manual", None)
        .await
        .unwrap();
    assert_eq!(s_out.status, "completed");
    assert!(s_out.output.contains("script-ok-123"));

    // 3. Monitor job: baseline triggers agent, unchanged suppresses agent, change triggers diff!
    let mon_file = tmp.path().join("state.txt");
    std::fs::write(&mon_file, "v1").unwrap();
    #[cfg(windows)]
    let mon_cmd = format!("Get-Content -Raw '{}'", mon_file.display());
    #[cfg(not(windows))]
    let mon_cmd = format!("cat '{}'", mon_file.display());

    let mut mon_extra = BTreeMap::new();
    mon_extra.insert("kind".to_string(), json!("monitor"));
    mon_extra.insert("monitor_script".to_string(), json!(mon_cmd));
    let mon_job = CronJobRecord {
        id: "job-mon".to_string(),
        name: None,
        schedule: "every 5m".to_string(),
        prompt: "Alert on state change".to_string(),
        enabled: true,
        timezone: None,
        deliver: None,
        next_run_at: None,
        extra: mon_extra,
    };

    let m1 = runner.execute_job(&mon_job, "manual", None).await.unwrap();
    assert!(!m1.suppressed);
    assert!(m1.output.contains("Monitor Baseline"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // Unchanged output -> suppressed, zero LLM calls!
    let m2 = runner.execute_job(&mon_job, "manual", None).await.unwrap();
    assert!(m2.suppressed);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // Changed output -> triggers LLM with MONITOR CHANGE DETECTED
    std::fs::write(&mon_file, "v2").unwrap();
    let m3 = runner.execute_job(&mon_job, "manual", None).await.unwrap();
    assert!(!m3.suppressed);
    assert!(m3.output.contains("MONITOR CHANGE DETECTED"));
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    // 4. Inactivity watchdog cancels stuck script job and records `cancelled` in executions.db
    let fast_watchdog_runner =
        CronRunner::new(tmp.path().join("wd"), counting_factory(Arc::clone(&calls)))
            .unwrap()
            .with_inactivity_timeout(Duration::from_millis(250));
    #[cfg(windows)]
    let slow_cmd = "Start-Sleep -Seconds 10";
    #[cfg(not(windows))]
    let slow_cmd = "sleep 10";
    let mut wd_extra = BTreeMap::new();
    wd_extra.insert("kind".to_string(), json!("script"));
    wd_extra.insert("script".to_string(), json!(slow_cmd));
    let wd_job = CronJobRecord {
        id: "job-stuck".to_string(),
        name: None,
        schedule: "every 1h".to_string(),
        prompt: String::new(),
        enabled: true,
        timezone: None,
        deliver: None,
        next_run_at: None,
        extra: wd_extra,
    };
    let wd_out = fast_watchdog_runner
        .execute_job(&wd_job, "manual", None)
        .await
        .unwrap();
    assert_eq!(wd_out.status, "cancelled");
}

#[test]
fn test_bots_roster_dm_chain_anti_loop_and_relay_mailbox() {
    let tmp = tempfile::tempdir().unwrap();
    let now = 1_700_000_000u64;

    // 1. BotRoster lookup (`@handle`, `profile`, `profile@connection`)
    let mut roster = BotRoster::default();
    roster.upsert(
        BotProfile {
            profile: "researcher".to_string(),
            handle: "res".to_string(),
            display_name: "Research Bot".to_string(),
            model: Some("anthropic/claude-sonnet-4".to_string()),
            persona: Some("rigorous".to_string()),
            toolsets: vec!["web".to_string()],
            connection_id: Some("conn-east".to_string()),
            online: true,
        },
        now,
    );
    assert_eq!(roster.resolve("@res").unwrap().profile, "researcher");
    assert_eq!(
        roster.resolve("researcher@conn-east").unwrap().author_id(),
        "bot:conn-east/researcher"
    );

    // 2. BotChainGuard: hop limit, duplicate ask dedup, reply notify-only, carry_chain
    let guard = BotChainGuard::new(true, 2, false);
    guard.on_turn_start("sess-1", Some("bot:alice"), 1, false);

    // Replying to turn author (`bot:alice`) goes notify-only
    let a1 = guard.admit_send("sess-1", &["bot:alice".to_string()], "done!");
    assert_eq!(a1.notify_only, vec!["bot:alice".to_string()]);
    assert_eq!(a1.next_hops, 2);

    // Next hop exceeds max_hops=2 -> refused
    let a2 = guard.admit_send("sess-1", &["bot:bob".to_string()], "another hop");
    assert!(a2.admitted.is_empty());
    assert!(a2.refused.contains_key("bot:bob"));

    // Duplicate ask in same chain refused
    let guard2 = BotChainGuard::new(true, 5, false);
    guard2.on_turn_start("sess-2", None, 0, false);
    assert_eq!(
        guard2
            .admit_send("sess-2", &["bot:bob".to_string()], "same question")
            .admitted
            .len(),
        1
    );
    guard2.carry_chain("sess-2", "sess-2-rotated");
    let dup = guard2.admit_send("sess-2-rotated", &["bot:bob".to_string()], "same question");
    assert!(dup.refused.contains_key("bot:bob"));

    // 3. Cross-connection BotRelayMailbox (`bot_relay/`)
    let mailbox = BotRelayMailbox::new(tmp.path());
    // Stale/missing roster fails fast with runtime_offline
    assert!(
        mailbox
            .enqueue_envelope("bot:local", "researcher@conn-east", "hi", "notify", 1, now)
            .unwrap_err()
            .contains("runtime_offline")
    );

    mailbox.sync_roster(&roster).unwrap();
    let env = mailbox
        .enqueue_envelope(
            "bot:local",
            "researcher@conn-east",
            "audit this",
            "notify",
            1,
            now,
        )
        .unwrap();
    let drained = mailbox.drain_outbox(now + 10).unwrap();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].envelope_id, env.envelope_id);

    mailbox
        .post_reply(&RelayReply {
            envelope_id: env.envelope_id.clone(),
            status: "delivered".to_string(),
            reply_body: Some("audit complete".to_string()),
            error: None,
            replied_at: now + 15,
        })
        .unwrap();
    let reply = mailbox.read_reply(&env.envelope_id).unwrap();
    assert_eq!(reply.reply_body.as_deref(), Some("audit complete"));

    // Expired envelope produces `queued_expired` reply on drain
    let exp_env = mailbox
        .enqueue_envelope(
            "bot:local",
            "researcher@conn-east",
            "late",
            "notify",
            1,
            now,
        )
        .unwrap();
    let drained2 = mailbox
        .drain_outbox(now + DEFAULT_ENVELOPE_TTL_SECONDS + 5)
        .unwrap();
    assert!(drained2.is_empty());
    assert_eq!(
        mailbox.read_reply(&exp_env.envelope_id).unwrap().status,
        "queued_expired"
    );
}

#[test]
fn test_session_rules_automation_codecs_and_folding() {
    let gs = GoalState {
        goal: "Ship Fase 8B".to_string(),
        status: "active".to_string(),
        turns_used: 3,
        max_turns: 50,
        created_at: 1000.0,
        last_turn_at: 1010.0,
        last_verdict: Some("continue".to_string()),
        last_reason: None,
        paused_reason: None,
        consecutive_parse_failures: 0,
        consecutive_transport_failures: 0,
        subgoals: vec!["cron".to_string(), "bots".to_string()],
        waiting_on_pid: None,
        waiting_on_session: None,
        waiting_until: 0.0,
        waiting_on_delegations: 0,
        waiting_reason: None,
        waiting_since: 0.0,
        contract: GoalContract {
            outcome: "All tests pass".to_string(),
            ..Default::default()
        },
        gates: Vec::new(),
        round: 1,
        resumed_at: 0.0,
        edited_round_key: String::new(),
    };
    let gs_roundtrip = GoalState::from_json(&gs.to_json().unwrap()).unwrap();
    assert_eq!(gs, gs_roundtrip);
    assert_eq!(goal_round_key(&gs).len(), 16);

    let hb = HeartbeatState {
        prompt: "ping".to_string(),
        interval_seconds: 60,
        status: "active".to_string(),
        created_at: 100.0,
        last_fired_at: 160.0,
        fire_count: 1,
    };
    assert_eq!(
        HeartbeatState::from_json(&hb.to_json().unwrap()).unwrap(),
        hb
    );

    let lp = LoopState {
        prompt: "watch CI".to_string(),
        status: "active".to_string(),
        mode: "interval".to_string(),
        interval_seconds: 30.0,
        current_delay: 30.0,
        times: 5,
        until: "CI green".to_string(),
        max_ticks: 100,
        ticks_fired: 1,
        created_at: 10.0,
        last_fired_at: 40.0,
        next_due_at: 70.0,
        awaiting_response: false,
        last_response_digest: String::new(),
        paused_reason: None,
        last_stop_reason: None,
        route: BTreeMap::new(),
        queued_turn: String::new(),
        quiet: true,
    };
    assert_eq!(LoopState::from_json(&lp.to_json().unwrap()).unwrap(), lp);

    let cid = encode_completion_identity("proc-1", json!(12345)).unwrap();
    assert_eq!(cid, "[\"completion\",\"proc-1\",12345]");

    let payload = json!({
        "text": "original output",
        "local_automation_v1": {
            "identity": cid,
            "identities": [cid]
        }
    });
    assert!(admits_identity(&payload, &cid));
    let folded = folded_payload(&payload);
    assert_eq!(folded["text"], FOLDED_COMPLETION_TEXT);
    assert!(folded["local_automation_v1"].get("identities").is_none());
}
