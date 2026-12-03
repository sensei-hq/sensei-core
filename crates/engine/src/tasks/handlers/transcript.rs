//! Transcript task handlers — the queue side of transcript ingestion (#73).
//!
//! `IngestCaptures` is a dispatcher that enqueues one `IngestCapture` task per
//! changed transcript, then a `FinalizeTranscriptWave` barrier blocked on them
//! all; the watcher sync keeps transcript watches in step with consent. What a
//! transcript IS and how one is ingested lives in `crate::transcript`.

use crate::tasks::executor::TaskContext;
use crate::tasks::queue::TaskQueue;
use crate::tasks::{Task, TaskKind, TaskStatus};
use crate::transcript::{
    adapter_for_source, consent, consented_adapters, ingest_one, repair_sessions,
    transcript_watch_targets,
};
use sensei_transcript::{TranscriptGranularity, transcript_test_root};
use std::path::PathBuf;

/// Whether this daemon watches transcript dirs at all: the real install
/// always may (consent still gates per source); an isolated instance only
/// in transcript test mode, when every root redirects at fixtures.
fn watches_transcripts() -> bool {
    !sensei_foundation::SenseiConfig::from_env().is_isolated_instance()
        || transcript_test_root().is_some()
}

/// Reconcile transcript watches with consent: register watcher entries for
/// consented sources, drop the rest (and everything on an isolated
/// instance outside test mode), restarting the watcher iff the set
/// changed. Called at boot, after every consent change, and on every
/// scheduler tick (so an adapter dir created later is picked up).
pub async fn sync_transcript_watches(
    pg: &sensei_store::pg_store::PgStore,
    queue: &std::sync::Arc<TaskQueue>,
) {
    use crate::watcher::root_watcher::{RootWatcher, WatchKind};
    let desired: std::collections::HashMap<PathBuf, (&'static str, TranscriptGranularity)> =
        if !watches_transcripts() {
            std::collections::HashMap::new()
        } else {
            let consented =
                consent::consented(pg).await.unwrap_or_else(|_| std::collections::HashSet::new());
            transcript_watch_targets(&consented).into_iter().map(|(p, s, g)| (p, (s, g))).collect()
        };
    let mutex = RootWatcher::instance(queue.clone());
    let Ok(mut watcher) = mutex.lock() else {
        tracing::warn!(
            "sync_transcript_watches: watcher mutex poisoned; transcript watches unchanged"
        );
        return;
    };
    let current: Vec<PathBuf> = watcher
        .roots()
        .iter()
        .filter(|(_, r)| matches!(r.kind, WatchKind::Transcript { .. }))
        .map(|(p, _)| p.clone())
        .collect();
    let mut changed = false;
    for path in &current {
        if !desired.contains_key(path) {
            watcher.unregister(path);
            changed = true;
        }
    }
    for (path, (source, granularity)) in &desired {
        if !current.iter().any(|p| p == path) {
            watcher.register_transcript(path.clone(), source, *granularity);
            changed = true;
        }
    }
    if changed {
        // Same restart the roots API performs after membership changes; a
        // transcript-only install starts its thread here too.
        if let Err(e) = watcher.start() {
            tracing::warn!(error = %e, "sync_transcript_watches: watcher restart failed");
        }
    }
}

/// Dispatcher for `TaskKind::IngestCaptures`: enqueue one
/// `IngestCapture` task per changed/new transcript so ingestion
/// interleaves with other work and a single huge/bad file can't block the rest.
/// Skips files unchanged since last ingest (the per-file task re-checks to stay
/// race-safe). Returns the number of files enqueued.
pub async fn run_backfill(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    // Thin wrapper: the task kind exists to schedule the work, not to define it.
    // The task's own id is passed as the parent so every per-file child links back
    // to it in `activity.task_executions` — that link is what lets a caller follow
    // this dispatcher and see the ingestion progress rather than a task that
    // "completed" in milliseconds having done none of the work.
    let out = backfill(&ctx.queue, ctx.pg(), Some(task.id), task.as_of_stamp_ns()).await;
    Ok(out.enqueued)
}

/// What a transcript backfill IS — enqueue every unit, then repair sessions.
///
/// One definition with ONE caller: the `IngestCaptures` task. It was briefly
/// shared by the task and the `/api/transcripts/backfill` endpoint (before that,
/// two drifted copies of the same sequence — the endpoint ran only the
/// events-based repair, so a fix added to the task path silently did not reach
/// the button).
///
/// Sharing the definition fixed the drift but left the endpoint executing a
/// ~2,700-file filesystem sweep on the request thread. The endpoint now ENQUEUES
/// this task instead, so the work has one home: the queue supplies dedup, retry,
/// restart survival, and progress on `/api/tasks/progress` — none of which an
/// HTTP handler running the sweep inline can offer.
///
/// Keep it that way. A call surface that needs this work enqueues the task; it
/// does not call this directly.
/// `parent` is the dispatching task's id, stamped on every child so the
/// execution log forms a tree a follower can aggregate.
pub async fn backfill(
    queue: &TaskQueue,
    pg: &sensei_store::pg_store::PgStore,
    parent: Option<u64>,
    since: Option<i64>,
) -> BackfillOutcome {
    // FAIL CLOSED: a consent that cannot be read is not a yes, so an unreadable
    // config reads nothing rather than everything (#218).
    let consented = consent::consented(pg).await.unwrap_or_else(|e| {
        tracing::error!(error = %e, "transcript backfill: consent unreadable; reading no transcripts");
        std::collections::HashSet::new()
    });
    // Once per rule change: re-read the transcripts ingested under the old rule.
    // A failure retries on the next backfill.
    for &(done, sources, why) in WATERMARK_RESETS {
        match pg.reset_watermarks_once(done, sources).await {
            Ok(true) => {
                tracing::info!(done, why, "transcript backfill: re-reading transcripts once")
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(error = %e, done, "transcript backfill: watermark reset failed")
            }
        }
    }
    let (files_seen, enqueued, child_ids) = dispatch(queue, parent, since, &consented).await;
    let sessions_repaired = repair_sessions(pg).await;
    // The wave states its size (and what it repaired) before the long child
    // tail — the denominator progress needs from the first frame.
    let key = parent.map(|p| p.to_string()).unwrap_or_else(|| "manual".to_string());
    let _ = queue.sender().send(sensei_model::model::task::progress::TaskEvent::WaveTotals {
        wave: "transcript".into(),
        key: key.clone(),
        total: enqueued as u64,
        repaired: Some(sessions_repaired as u64),
    });
    crate::tasks::progress::open_wave(pg, "transcript", &key, parent, enqueued as u64).await;
    // The barrier runs when every child settled and emits the terminal wave
    // event. With no children it runs immediately (an empty wave still ends).
    let mut barrier = Task::new(TaskKind::FinalizeTranscriptWave, "", "");
    if let Some(p) = parent {
        barrier = barrier.with_parent(p);
    }
    if child_ids.is_empty() {
        barrier.status = TaskStatus::Pending;
    } else {
        barrier.status = TaskStatus::Blocked;
        barrier.depends_on = child_ids;
    }
    queue.enqueue(barrier).await;
    BackfillOutcome { files_seen, enqueued, sessions_repaired }
}

/// What one backfill did — the shape both callers report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BackfillOutcome {
    pub files_seen: u32,
    pub enqueued: u32,
    pub sessions_repaired: u32,
}

/// The rule changes that re-read transcripts once: (config key set when done,
/// sources re-read, why).
const WATERMARK_RESETS: &[(&str, &[&str], &str)] = &[
    (
        "transcripts.messages_v1",
        &["claude_code"],
        "each response counted once (session-api-cost C6)",
    ),
    (
        "transcripts.slash_prompts_v1",
        &["claude_code", "cursor"],
        "a slash command is a prompt (decisions 2026-10-28)",
    ),
    (
        "transcripts.turn_origins_v1",
        &["claude_code"],
        "an automated prompt is a turn, labelled with its origin (user, 2026-10-29)",
    ),
];

/// Scan all adapters and enqueue one `IngestCapture` task per
/// transcript. Returns `(files_seen, enqueued)`. Each per-file task does the
/// smart skip (cursor for prose + session-has-events for synthesis), so the
/// dispatcher stays trivial and correct across upgrades. Callable from the
/// dispatcher task or directly from the trigger endpoint (immediate feedback).
///
/// Only CONSENTED sources are walked (#218). Configuring an assistant's hooks is
/// not consent to read its history, and before this every adapter was read
/// every tick whatever the user had chosen.
pub async fn dispatch(
    queue: &TaskQueue,
    parent: Option<u64>,
    since: Option<i64>,
    consented: &std::collections::HashSet<String>,
) -> (u32, u32, Vec<u64>) {
    let mut count = 0u32;
    let mut skipped = 0u32;
    let mut child_ids = Vec::new();
    for ad in consented_adapters(consented) {
        for unit in ad.units() {
            // `since` is what makes a backfill a PARAMETER rather than a separate
            // kind: the same coordinator ingests everything (None) or only units
            // changed after a point (Some). One code path, two requests.
            //
            // Filtering on the unit's cheap change-stamp — no content read — so a
            // catch-up run enqueues only what moved instead of a task per unit
            // across every source (~2,700 here) that then no-ops against its own
            // cursor.
            //
            // Deliberately NOT derived from "the last successful run": a unit
            // modified while a run was in flight would be skipped forever. An
            // explicit caller-supplied bound cannot silently lose data that way,
            // and the default (None) keeps the cursor-guarded full walk.
            if let Some(cutoff) = since
                && unit.stamp < cutoff
            {
                skipped += 1;
                continue;
            }
            // folder_path = capture source, path = unit key (file path or thread id).
            let mut task = Task::for_capture(TaskKind::IngestCapture, ad.source(), &unit.key);
            if let Some(p) = parent {
                task = task.with_parent(p);
            }
            child_ids.push(queue.enqueue(task).await);
            count += 1;
        }
    }
    tracing::info!(count, skipped, "capture ingest: dispatched per-unit tasks");
    (count, count, child_ids)
}

/// Handler for `TaskKind::FinalizeTranscriptWave`: the wave barrier. Enqueued
/// blocked on every dispatched child, so it runs exactly when the wave
/// settles, and emits the terminal wave event. Exact because transcript
/// children are non-retryable: no retry can still be in flight when the
/// barrier's deps release. Idempotent (a re-run re-emits the same terminal
/// event, which applies idempotently by key+done).
pub async fn run_finalize_wave(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    crate::tasks::progress::emit_wave_done(
        ctx.pg(),
        ctx.queue.sender(),
        "transcript",
        task.parent_task_id,
        Some(task.id),
        ctx.queue.session_start(),
    )
    .await
}

/// Handler for `TaskKind::IngestCapture`: ingest one transcript.
/// `task.folder_path` = capture source, `task.path` = transcript file path.
pub async fn run_ingest_capture(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    let Some(adapter) = adapter_for_source(task.capture_source()) else {
        return Err(format!("unknown transcript source '{}'", task.folder_path));
    };
    // Re-checked HERE, not only at dispatch: a task queued before the user
    // withdrew consent must not read the file afterwards (#218). An unreadable
    // consent is an error — the task retries — never a yes.
    let consented = consent::consented(ctx.pg()).await?;
    if !consented.contains(task.capture_source()) {
        tracing::info!(
            source = task.capture_source(),
            "ingest skipped: no consent to read this source"
        );
        return Ok(0);
    }
    let outcome = ingest_one(ctx.pg(), adapter.as_ref(), &task.path).await?;
    // A freshly-synthesized historical session needs enrichment to light up its
    // FTR/churn/correction signals (#75). AnalyzeWorkspace is idempotent + incremental.
    if let Some(workspace_id) = outcome.analyze_workspace {
        ctx.queue
            .enqueue(Task::new(TaskKind::AnalyzeWorkspace, "", &workspace_id.to_string()))
            .await;
    }
    // New turns may name a ticket the tracker hasn't synced yet (tracker spec R11).
    // A failure here costs only latency: the next full sync links it.
    if let Some(sid) = &outcome.session_id
        && let Err(e) =
            crate::tasks::handlers::tracker_discover::after_ingest(ctx.pg(), &ctx.queue, sid).await
    {
        tracing::warn!("ingest: could not queue tracker discovery: {e}");
    }
    Ok(outcome.turns)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::SAMPLE;

    /// Claude Code transcripts read before automated prompts were turns are read once
    /// more, so their scheduled, peer and task-notification turns — and tokens — land.
    #[test]
    fn claude_transcripts_are_re_read_once_for_automated_turns() {
        assert!(
            WATERMARK_RESETS
                .iter()
                .any(|&(done, sources, _)| done == "transcripts.turn_origins_v1"
                    && sources == ["claude_code"]),
            "no once-only re-read for turn origins"
        );
    }

    /// The wave barrier runs after every child settled: it emits the wave's
    /// terminal event (settled/total counts) on the queue channel, which the
    /// framed mapping turns into a done frame — instead of leaving completion
    /// to whoever polls `childSummary` next.
    #[tokio::test]
    async fn finalize_wave_emits_a_terminal_transcript_event() {
        use sensei_model::model::task::progress::TaskEvent;
        let ctx = crate::tasks::test_support::make_ctx().await;
        let mut rx = ctx.queue.sender().subscribe();
        let mut task = Task::new(TaskKind::FinalizeTranscriptWave, "", "");
        task.parent_task_id = Some(9);
        run_finalize_wave(&ctx, &task).await.unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("terminal event")
            .unwrap();
        match event {
            TaskEvent::WaveDone { wave, key, settled: _, total: _ } => {
                assert_eq!(wave, "transcript");
                assert_eq!(key, "9");
            }
            other => panic!("expected WaveDone, got {other:?}"),
        }
    }

    /// A task queued BEFORE consent was withdrawn must not read the file after
    /// it (#218): the per-file handler re-checks, so "off" takes effect on the
    /// next task, not the next dispatch.
    ///
    /// Mutation that must break this: drop the consent check in
    /// `run_ingest_capture`.
    #[tokio::test]
    async fn a_queued_ingest_reads_nothing_once_consent_is_withdrawn() {
        let ctx = crate::tasks::test_support::make_ctx().await;
        let dir = std::env::temp_dir().join(format!("sensei-consent-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("proj")).unwrap();
        let sid = format!("_test-consent-{}", uuid::Uuid::new_v4());
        let file = dir.join("proj").join(format!("{sid}.jsonl"));
        std::fs::write(&file, SAMPLE).unwrap();
        // An attributed session, so only consent decides whether it is read (#125).
        sqlx_core::query::query("INSERT INTO activity.sessions (client_session_id) VALUES ($1)")
            .bind(&sid)
            .execute(ctx.pg().pool())
            .await
            .unwrap();
        let task =
            Task::for_capture(TaskKind::IngestCapture, "claude_code", &file.to_string_lossy());

        consent::set(ctx.pg(), "claude_code", false).await.unwrap();
        assert_eq!(run_ingest_capture(&ctx, &task).await.unwrap(), 0, "no consent, no turns read");

        consent::set(ctx.pg(), "claude_code", true).await.unwrap();
        assert!(
            run_ingest_capture(&ctx, &task).await.unwrap() > 0,
            "with consent, the file is read"
        );

        consent::set(ctx.pg(), "claude_code", false).await.unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }
}
