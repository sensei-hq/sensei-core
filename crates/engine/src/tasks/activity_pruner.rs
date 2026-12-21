//! Activity-data pruner (#74).
//!
//! A long-lived tokio task (mirroring [`crate::tasks::log_pruner`]) that
//! periodically deletes captured activity older than a retention window,
//! after the analyzer has extracted its value. Both the interval and the
//! Cadence lives in `sensei.schedules` (name `activity_prune`). Retention stays
//! config-driven (
//! `activity.retention_days`) with sensible defaults, floored by
//! `transcripts.retain_days` (default/floor 45, #54) so transcript
//! history can never be pruned under the analysis horizon.
//!
//! What gets pruned:
//!   - `activity.sessions` where `analyzed_at IS NOT NULL AND started_at < cutoff`
//!   - `activity.turns` — cascades on session delete
//!   - `activity.transcript_turns` — by client_session_id (text, no FK)
//!   - `activity.assistant_events` — by client_session_id AND session-less
//!     orphans by ts
//!   - `activity.transcript_raw` — by `last_seen_at`, on its own
//!     `activity.transcript_raw_retention_days` (default 90)
//!
//! What is NOT pruned:
//!   - `inference.detected_patterns` / `recommendations` / `reasoning_traces`
//!   - `sensei.memories`
//!
//! The analyzer already distilled those; they survive the raw-event window.

use std::sync::Arc;

use crate::tasks::retention::setting;
use crate::tasks::ticker;
use sensei_store::pg_store::PgStore;

/// Prune daily by default.
/// Keep raw activity for 90 days by default (raw sessions/events/turns; the
/// distilled metric snapshots in `sensei.workspace_metrics` are the long-term store).
const DEFAULT_RETENTION_DAYS: i32 = 90;
/// Hard backstop floor: never let a session linger longer than this even when
/// its day never got captured into `sensei.workspace_metrics`.
const BACKSTOP_FLOOR_DAYS: i32 = 90;

/// Keep raw task-execution rows for two weeks, then roll them into
/// `activity.task_execution_daily`. Much shorter than activity retention (90d)
/// because a successful job receipt has no individual value once its day is
/// counted — and the volume is the problem: 4.8M rows / 1.5 GB accumulated in
/// 69 days with nothing pruning them, 83% of it per-file index churn.
const DEFAULT_EXECUTION_RETENTION_DAYS: i32 = 14;

/// Keep FAILED task executions far longer than successful ones. Their
/// `error_message`, `path` and `retry_number` are the reason to keep a log, and
/// they are rare enough to be free (32,664 of 4.8M — 0.7%).
const DEFAULT_EXECUTION_FAILED_RETENTION_DAYS: i32 = 90;

/// Keep a rotated transcript's raw bytes for 90 days past its last sighting —
/// the same window as the activity it guards, on its own knob so the two can
/// move independently.
const DEFAULT_TRANSCRIPT_RAW_RETENTION_DAYS: i32 = 90;

/// Positive-integer config with a default — shared by the two execution-retention
/// knobs so neither can drift from the other's parsing rules.
fn parse_positive(cfg: Option<String>, default: i32) -> i32 {
    sensei_foundation::config::positive_or(cfg, default)
}

fn parse_retention(cfg: Option<String>) -> i32 {
    parse_positive(cfg, DEFAULT_RETENTION_DAYS)
}

fn parse_raw_retention(cfg: Option<String>) -> i32 {
    parse_positive(cfg, DEFAULT_TRANSCRIPT_RAW_RETENTION_DAYS)
}

/// The transcript-retention floor (#54): `transcripts.retain_days`
/// (default/floor 45, foundation-owned so ACP writers share it) —
/// applied as a lower bound on both activity and raw-transcript
/// retentions below, so no knob can prune transcript history under
/// the analysis windows' horizon.
fn parse_transcript_floor(cfg: Option<String>) -> i32 {
    sensei_foundation::config::transcripts_retain_days(cfg)
}

/// The capture-before-reclaim backstop: a session older than this is reclaimed
/// even when its day was never captured, so nothing lingers forever. Explicit
/// `activity.capture_backstop_days` wins; otherwise the default is
/// `max(BACKSTOP_FLOOR_DAYS, 2 × retention)` — always comfortably beyond the
/// retention window so the capture path (not the backstop) is the normal gate.
fn parse_backstop(cfg: Option<String>, retention_days: i32) -> i32 {
    cfg.and_then(|v| v.trim().parse::<i32>().ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(|| BACKSTOP_FLOOR_DAYS.max(retention_days.saturating_mul(2)))
}

/// Spawn the activity pruner for the daemon's lifetime.
pub fn spawn(pg: Arc<PgStore>) {
    tokio::spawn(run(pg));
}

async fn run(pg: Arc<PgStore>) {
    // Cadence lives in `sensei.schedules` (name `activity_prune`).
    //
    // DEFERRED on purpose: do NOT prune the instant the daemon starts. On boot
    // the history synthesizer → analyzer → metric planner are re-capturing
    // backfilled history into durable snapshots, and pruning immediately would
    // reclaim sessions older than the capture backstop BEFORE their
    // session-anchored metrics (ftr/throughput) are captured. Waiting one
    // interval lets capture win the race; the backstop still bounds anything
    // never captured, and one interval's delay retains at most one extra window.
    let store = pg.clone();
    ticker::run_scheduled_deferred(
        pg,
        "activity_prune",
        std::sync::Arc::new(crate::notifications::DesktopNotifier),
        move || {
            let pg = store.clone();
            async move { prune_once(&pg).await }
        },
    )
    .await;
}

/// One prune pass. Extracted from the old loop unchanged so the schedule owns
/// only WHEN it happens.
///
/// Every config value is re-read per pass, so a retention change takes effect
/// without a restart. A setting that cannot be read stops the pass before it
/// deletes anything (D83 batch A). After that, a task-execution rollup failure
/// is logged and swallowed — it must not stop the activity prune that follows
/// it — and the pass reports Err only if the main prune failed, which is what
/// the schedule row records.
async fn prune_once(pg: &PgStore) -> Result<(), String> {
    let transcript_floor =
        setting(pg.get_config("transcripts.retain_days").await, parse_transcript_floor)?;
    let days = setting(pg.get_config("activity.retention_days").await, parse_retention)?
        .max(transcript_floor);
    let backstop = setting(pg.get_config("activity.capture_backstop_days").await, |v| {
        parse_backstop(v, days)
    })?;

    // Task-execution history rides the same pass rather than getting its own
    // pruner: it is the same concern (reclaim captured activity) on the same
    // schedule, and a second loop would be a second thing to keep in sync.
    //
    // Its retention is SEPARATE from `activity.retention_days` and much shorter,
    // because the two answer different questions. Raw activity is the evidence
    // metrics are derived from; a task-execution row is a job receipt whose value
    // collapses into a daily count once it succeeds. Failures keep their own,
    // longer window — the error message is the whole point of the log, and they
    // are ~0.7% of rows.
    let exec_days = setting(pg.get_config("tasks.execution_retention_days").await, |v| {
        parse_positive(v, DEFAULT_EXECUTION_RETENTION_DAYS)
    })?;
    let exec_failed_days =
        setting(pg.get_config("tasks.execution_failed_retention_days").await, |v| {
            parse_positive(v, DEFAULT_EXECUTION_FAILED_RETENTION_DAYS)
        })?;
    match pg.rollup_and_prune_task_executions(exec_days, exec_failed_days).await {
        Ok((rolled, pruned)) if pruned > 0 => tracing::info!(
            rolled,
            pruned,
            "activity_pruner: rolled up + reclaimed task_executions older than {exec_days}d \
             (failures kept {exec_failed_days}d)",
        ),
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "activity_pruner: task_execution rollup failed"),
    }

    // Raw transcript backups ride the same pass on their own retention: the same
    // concern (reclaim captured activity) on the same schedule, a separate
    // window. A failure is logged and swallowed like the rollup's — it must
    // not stop the activity prune that follows it.
    let raw_days = setting(
        pg.get_config("activity.transcript_raw_retention_days").await,
        parse_raw_retention,
    )?
    .max(transcript_floor);
    match pg.prune_transcript_raw(raw_days).await {
        Ok(n) if n > 0 => tracing::info!(
            pruned = n,
            "activity_pruner: reclaimed raw transcript backups older than {raw_days}d",
        ),
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "activity_pruner: transcript_raw prune failed"),
    }

    // The capture-before-reclaim guard (I20) is scoped inside prune_activity to
    // metrics with `capture_source = 'session'` — the registry's own record of
    // which metrics are session-derived delivery signals, so a git/snapshot row
    // can never mark a session's day "captured".
    match pg.prune_activity(days, backstop).await {
        Ok(c) => {
            let total = c.sessions + c.turns + c.transcript_turns + c.assistant_events;
            if total > 0 {
                tracing::info!(
                    sessions = c.sessions,
                    turns = c.turns,
                    transcript_turns = c.transcript_turns,
                    assistant_events = c.assistant_events,
                    "activity_pruner: pruned {total} rows older than {days}d",
                );
            }
            // Reclaim dead tuples + refresh planner stats once per pass, after the
            // prune. Best-effort: a VACUUM failure is logged, never fatal.
            if let Err(e) = pg.vacuum_activity().await {
                tracing::warn!(error = %e, "activity_pruner: VACUUM (ANALYZE) failed");
            }
            Ok(())
        }
        Err(e) => {
            tracing::warn!(error = %e, days, "activity_pruner: prune failed");
            Err(e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D83 batch A, rows 148-151 (review F4): a retention setting that cannot be
    /// read stops the pass, and a session past every window stays. The second
    /// half proves the session is in the pass's reach once the read works.
    #[tokio::test]
    async fn a_failed_retention_read_stops_the_pass_and_deletes_nothing() {
        let pg = PgStore::test_store().await;
        let uniq = uuid::Uuid::new_v4();
        let (pid, fid) =
            sensei_store::pg_store::test_support::seed_metrics_workspace_folder(&pg, &uniq).await;
        let sid =
            crate::tasks::test_support::seed_repo_ai_start(&pg, &fid, &pid, "2000-01-01T00:00:00Z")
                .await;
        // Analyzed and in its folder, past every window: the pass's to delete.
        sqlx_core::query::query(
            "UPDATE activity.sessions SET analyzed_at = now(), folder_id = $2, client_session_id = coalesce(client_session_id, id::text) WHERE id = $1",
        )
        .bind(sid)
        .bind(fid)
        .execute(pg.pool())
        .await
        .unwrap();
        let rename = |sql: &'static str| sqlx_core::query::query(sql);
        let kept = |pg: &PgStore| {
            let pool = pg.pool().clone();
            async move {
                let (n,): (i64,) = sqlx_core::query_as::query_as(
                    "SELECT count(*) FROM activity.sessions WHERE id = $1",
                )
                .bind(sid)
                .fetch_one(&pool)
                .await
                .unwrap();
                n
            }
        };

        rename("ALTER TABLE sensei.config RENAME TO config_unreadable")
            .execute(pg.pool())
            .await
            .unwrap();
        let failed = prune_once(&pg).await;
        let after_failed = kept(&pg).await;
        rename("ALTER TABLE sensei.config_unreadable RENAME TO config")
            .execute(pg.pool())
            .await
            .unwrap();
        prune_once(&pg).await.unwrap();
        let after_ok = kept(&pg).await;

        assert!(failed.is_err(), "a failed read is the pass's error: {failed:?}");
        assert_eq!((after_failed, after_ok), (1, 0), "kept on a failed read; pruned once it reads");
    }

    #[test]
    fn parse_retention_falls_back_on_missing_invalid_or_nonpositive() {
        // Pin the documented default to the literal 90 so changing the const trips
        // this test instead of silently altering the retention window.
        assert_eq!(
            DEFAULT_RETENTION_DAYS, 90,
            "documented raw-activity retention default is 90 days"
        );
        assert_eq!(parse_retention(None), DEFAULT_RETENTION_DAYS);
        assert_eq!(parse_retention(Some("x".into())), DEFAULT_RETENTION_DAYS);
        assert_eq!(parse_retention(Some("0".into())), DEFAULT_RETENTION_DAYS);
        assert_eq!(parse_retention(Some("-5".into())), DEFAULT_RETENTION_DAYS);
        assert_eq!(parse_retention(Some("14".into())), 14);
        assert_eq!(parse_retention(Some("90".into())), 90);
    }

    #[test]
    fn parse_transcript_floor_defaults_and_clamps_at_45() {
        assert_eq!(parse_transcript_floor(None), 45);
        assert_eq!(parse_transcript_floor(Some("30".into())), 45, "below floor clamps up");
        assert_eq!(parse_transcript_floor(Some("0".into())), 45);
        assert_eq!(parse_transcript_floor(Some("90".into())), 90, "above floor honoured");
    }

    // NOTE: the capture-before-reclaim scope (I20) is no longer a Rust function —
    // it lives in the `metrics.capture_source` registry column ('session' authorizes
    // reclaim; 'git'/'snapshot' never do), read directly by `prune_activity`'s guard.
    // It is verified end-to-end by the DB-backed `prune_activity_captures_before_reclaim`
    // (case c: a day covered only by a git-derived `duplication_ratio` is KEPT) and by
    // the P-A.2 registry-mapping check.

    #[test]
    fn parse_backstop_defaults_to_max_floor_or_twice_retention() {
        // Default at the 90-day retention → max(90, 180) = 180 (2× beats the floor).
        assert_eq!(parse_backstop(None, DEFAULT_RETENTION_DAYS), 180);
        // The floor still wins at short retentions.
        assert_eq!(parse_backstop(None, 30), BACKSTOP_FLOOR_DAYS);
        // With a long retention 2× beats the floor.
        assert_eq!(parse_backstop(None, 60), 120);
        assert_eq!(parse_backstop(None, 45), 90);
        // Invalid / non-positive config falls back to the derived default.
        assert_eq!(parse_backstop(Some("nope".into()), 30), 90);
        assert_eq!(parse_backstop(Some("0".into()), 30), 90);
        assert_eq!(parse_backstop(Some("-5".into()), 30), 90);
        // A valid explicit override wins outright.
        assert_eq!(parse_backstop(Some("200".into()), 30), 200);
        assert_eq!(parse_backstop(Some(" 45 ".into()), 30), 45);
    }

    #[test]
    fn parse_raw_retention_defaults_to_90_days() {
        assert_eq!(
            DEFAULT_TRANSCRIPT_RAW_RETENTION_DAYS, 90,
            "raw transcript backups keep the 90-day activity window unless configured"
        );
        assert_eq!(parse_raw_retention(None), 90);
        assert_eq!(parse_raw_retention(Some("x".into())), 90);
        assert_eq!(parse_raw_retention(Some("0".into())), 90);
        assert_eq!(parse_raw_retention(Some("30".into())), 30);
    }
}
