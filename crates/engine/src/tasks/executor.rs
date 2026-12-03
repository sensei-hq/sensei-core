//! Task executor — worker loop that pulls tasks from the queue and dispatches to handlers.

use super::handlers;
use super::queue::TaskQueue;
use super::{Task, TaskKind};
use sensei_model::model::task::WATCHDOG_ABANDONED;
use std::sync::Arc;

/// What a task handler works with: the queue, the store, the gateway, the
/// event channel and the tracker runtime — the same instances the API routes
/// hold, handed over one by one rather than as the API's whole state.
#[derive(Clone)]
pub struct TaskContext {
    pub queue: Arc<TaskQueue>,
    /// The store; handlers reach it through [`TaskContext::pg`].
    pub store: sensei_store::pg_store::PgStore,
    pub gateway: Arc<gateway::Gateway>,
    pub event_tx: tokio::sync::broadcast::Sender<sensei_model::model::events::StateEvent>,
    pub trackers: Arc<crate::tracker::runtime::TrackerRuntime>,
    pub _graph_path: Option<std::path::PathBuf>,
    pub logger: sensei_logger::Logger,
    /// Proactive desktop notify for terminal failures. Production wires
    /// [`DesktopNotifier`](crate::notifications::DesktopNotifier); tests wire
    /// the no-op or a recorder — a test run must never pop OS notifications.
    pub notifier: Arc<dyn crate::notifications::Notifier>,
}

impl TaskContext {
    /// Access the PostgreSQL store (no mutex — PgPool is thread-safe).
    pub fn pg(&self) -> &sensei_store::pg_store::PgStore {
        &self.store
    }
}

/// The error recorded for a task the watchdog abandoned.
pub fn watchdog_message(kind: &TaskKind, id: u64, cap: std::time::Duration) -> String {
    format!(
        "{WATCHDOG_ABANDONED} {kind} task #{id} exceeded {}s and was abandoned (worker freed; retry/backfill)",
        cap.as_secs()
    )
}

/// Spawn N worker threads that process tasks from the queue.
pub fn spawn_workers(ctx: Arc<TaskContext>, n: usize) {
    for worker_id in 0..n {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            tracing::info!("[task-worker-{}] started", worker_id);
            loop {
                let task = ctx.queue.next_task().await;
                tracing::debug!(
                    "[task-worker-{}] running {} for {} ({})",
                    worker_id,
                    task.kind,
                    task.folder_path,
                    task.path
                );
                // The retry handle is detached: the bounded retry (if any) runs
                // on its own timer; the worker moves straight to the next task.
                let _ = run_task(&ctx, worker_id, task).await;
            }
        });
    }
}

/// The proactive notification for a terminal task failure: Warn with the
/// kind, the path, and the reason. A retryable kind that ran out of attempts
/// says so — "after N attempts" reads differently from "failed", and the
/// fix differs too (the work is poison, not the attempt unlucky).
///
/// Pure so the wording is pinned without a queue or a desktop.
pub fn terminal_failure_note(
    task: &Task,
    error: &str,
) -> (crate::notifications::NotifyLevel, String, String) {
    let exhausted = task.kind.is_retryable() && task.retry_number >= super::retry::MAX_RETRIES;
    let title = format!("task failed: {}", task.kind);
    let mut body = format!("{}: {}", task.path, error);
    if exhausted {
        body = format!("{body} after {} attempts", task.retry_number + 1);
    }
    // The way back: a desktop notification cannot deep-link, so it names the
    // screen that can (the overnight-failure scenario).
    body = format!("{body} See Operations → Failures.");
    (crate::notifications::NotifyLevel::Warn, title, body)
}

/// Handle one dequeued task: dispatch it, record completion/failure, and on
/// failure schedule a bounded retry (D6c). Returns the spawned retry handle
/// when one was scheduled — `None` on success or a terminal failure. The worker
/// loop ignores the handle (the retry runs detached); tests inspect it to prove
/// the failure→retry wiring without waiting out the real backoff.
async fn run_task(
    ctx: &Arc<TaskContext>,
    worker_id: usize,
    task: Task,
) -> Option<tokio::task::JoinHandle<Option<u64>>> {
    match sensei_indexer::phases::scope(execute_task(ctx, &task)).await {
        Ok(_items) => {
            ctx.queue.complete(task.id).await;
            tracing::debug!("[task-worker-{}] completed {} #{}", worker_id, task.kind, task.id);
            None
        }
        Err(e) => {
            ctx.queue.fail(task.id, e.clone()).await;
            tracing::warn!("[task-worker-{}] failed {} #{}: {}", worker_id, task.kind, task.id, e);
            // D6c: schedule a bounded, backed-off retry for a failed
            // graph-pipeline task. A no-op for non-retryable kinds and once
            // MAX_RETRIES is reached (terminal failure). The retry runs detached;
            // enqueue_unique keeps it single-writer safe.
            super::retry::schedule_if_retryable(ctx.queue.clone(), &task)
        }
    }
}

async fn execute_task(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    let start = std::time::Instant::now();
    let task_logger =
        ctx.logger.with_method(&task.kind.to_string()).with_context(serde_json::json!({
            "task_id": task.id,
            "folder": &task.folder_path,
            "path": &task.path,
        }));

    // Record execution start in task_executions (fire-and-forget on failure)
    let exec_id = match ctx
        .pg()
        .start_task_execution(&sensei_store::pg_store::TaskExecutionStart {
            task_id: task.id as i64,
            parent_task_id: task.parent_task_id.map(|id| id as i64),
            task_kind: &task.kind.to_string(),
            folder_path: &task.folder_path,
            path: &task.path,
            retry_number: task.retry_number as i32,
            retried_from: task.retried_from,
        })
        .await
    {
        Ok(id) => Some(id),
        Err(e) => {
            tracing::warn!(error = %e, task_id = task.id, kind = %task.kind, "failed to record task_execution start");
            None
        }
    };

    // #339: no `task_started` public.logs row — `task_executions` (above)
    // already records every execution start; the row duplicated it.

    // Dispatch to the handler under a watchdog: a wedged handler (e.g. a stalled
    // network/DB call that never returns) would otherwise hold its worker
    // forever, keep its task in `running`, and leave the folder's resolve
    // barrier blocked — freezing the whole pool. The timeout cancels the handler
    // future and the task is failed (which unblocks dependents and frees the
    // worker). Abandoned work is retried/backfilled. Note: this preempts async
    // waits (the realistic hangs); a purely CPU-bound sync loop would not yield.
    let dispatch = async {
        match task.kind {
            TaskKind::ScanRoot => handlers::scan_root(ctx, task).await,
            TaskKind::ProcessGitFolder => handlers::process_git_folder(ctx, task).await,
            TaskKind::ProcessFolder => handlers::process_folder(ctx, task).await,
            TaskKind::ProcessFile => handlers::process_file(ctx, task).await,
            TaskKind::ProcessManifest => handlers::process_manifest(ctx, task).await,
            TaskKind::ProcessRepoFiles => handlers::process_repo_files(ctx, task).await,
            TaskKind::DeleteFile => handlers::delete_file(ctx, task).await,
            TaskKind::DeleteFolder => handlers::delete_folder(ctx, task).await,
            TaskKind::ResolveLibs => handlers::resolve_libs(ctx, task).await,
            TaskKind::ImportLib => handlers::import_lib(ctx, task).await,
            TaskKind::BranchSwitch => handlers::branch_switch(ctx, task).await,
            TaskKind::EmbedNodes => handlers::embed_nodes(ctx, task).await,
            TaskKind::IndexLibrary => handlers::index_library(ctx, task).await,
            TaskKind::IndexLibraryPage => handlers::index_library_page(ctx, task).await,
            TaskKind::DetectCommunities => handlers::detect_communities(ctx, task).await,
            TaskKind::ImportDbdSchema => handlers::import_dbd_schema(ctx, task).await,
            TaskKind::CompileProjects => handlers::compile_projects(ctx, task).await,
            TaskKind::BuildCore => handlers::repo_scan::build_core(ctx, task).await,
            TaskKind::DeriveOrmSchema => handlers::derive_orm_schema(ctx, task).await,
            TaskKind::ExtractDeps => handlers::extract_deps(ctx, task).await,
            TaskKind::MeasureVerdicts => handlers::measure_verdicts(ctx, task).await,
            TaskKind::ReconcileRepoMetadata => handlers::reconcile_repo_metadata(ctx, task).await,
            TaskKind::AnalyzeWorkspace => handlers::analyze_workspace(ctx, task).await,
            TaskKind::AnalyzeSessionProcess => handlers::analyze_session_process(ctx, task).await,
            TaskKind::ScanDocDrift => handlers::scan_doc_drift(ctx, task).await,
            TaskKind::AggregateCorrections => handlers::aggregate_corrections(ctx, task).await,
            TaskKind::ClassifyTurnIntent => {
                handlers::turn_intent::classify_turn_intent(ctx, task).await
            }
            TaskKind::AggregateToolInsights => handlers::aggregate_tool_insights(ctx, task).await,
            TaskKind::ClassifyPendingVerdicts => {
                handlers::classify_pending_verdicts(ctx, task).await
            }
            TaskKind::ConsolidateGovernance => handlers::consolidate_governance(ctx, task).await,
            TaskKind::WarmInsightCopy => handlers::warm_narration_cache(ctx, task).await,
            TaskKind::LearnPlaybooks => handlers::learn_playbooks(ctx, task).await,
            TaskKind::PublishRelaySegments => handlers::publish_relay_segments(ctx, task).await,
            TaskKind::AdvanceRun => handlers::advance_run(ctx, task).await,
            TaskKind::PublishRun => handlers::publish_run(ctx, task).await,
            TaskKind::ComputeWorkspaceMetrics => {
                handlers::metrics::compute_workspace(ctx, task).await
            }
            TaskKind::ComputeGroupMetrics => handlers::metrics::compute_group(ctx, task).await,
            TaskKind::ComputeHealth => handlers::metrics::compute_health(ctx, task).await,
            TaskKind::ScanGitHistory => handlers::git_history::scan_git_history(ctx, task).await,
            TaskKind::IngestCaptures => {
                crate::tasks::handlers::transcript::run_backfill(ctx, task).await
            }
            TaskKind::IngestCapture => {
                crate::tasks::handlers::transcript::run_ingest_capture(ctx, task).await
            }
            TaskKind::FinalizeTranscriptWave => {
                crate::tasks::handlers::transcript::run_finalize_wave(ctx, task).await
            }
            TaskKind::BackfillCoverage => {
                handlers::metrics::coverage::run_backfill(ctx, task).await
            }
            TaskKind::TrackerDiscover => {
                crate::tasks::handlers::tracker_discover::run_task(ctx, task).await
            }
            TaskKind::DiscoverLibrary => handlers::discover_library(ctx, task).await,
            TaskKind::MeasureComplexity => {
                handlers::complexity::measure_complexity(ctx, task).await
            }
        }
    };
    let cap = task.kind.watchdog_timeout();
    let result = match tokio::time::timeout(cap, dispatch).await {
        Ok(r) => r,
        Err(_) => Err(watchdog_message(&task.kind, task.id, cap)),
    };

    let duration_ms = start.elapsed().as_millis() as i32;

    // Update task_executions. Only terminal failures log to public.logs (#194).
    match &result {
        Ok(items) => {
            let phases = sensei_indexer::phases::PhaseSplits::take_json();
            if let Some(eid) = &exec_id
                && let Err(e) = ctx
                    .pg()
                    .complete_task_execution(eid, *items as i32, duration_ms, phases.as_ref())
                    .await
            {
                tracing::warn!(error = %e, task_id = task.id, kind = %task.kind, "failed to record task_execution completion");
            }
            // #339: no `task_completed` public.logs row — `complete_task_execution`
            // (above) already records duration + items; the row duplicated it.
        }
        Err(e) => {
            if let Some(eid) = &exec_id
                && let Err(db_err) = ctx.pg().fail_task_execution(eid, duration_ms, e).await
            {
                tracing::warn!(error = %db_err, task_id = task.id, kind = %task.kind, "failed to record task_execution failure");
            }
            // Only the LAST failure is logged to public.logs (#194).
            // `task_executions` already records every attempt — kind, path, error,
            // retry_number — so logging each retryable attempt at error duplicated
            // it, and a poison pill produced 17.6M identical rows in ten days. A
            // failure that will be retried goes to the daemon's file log only.
            if super::retry::failure_is_terminal(task) {
                task_logger
                    .error(
                        "task_failed",
                        Some(serde_json::json!({
                            "duration_ms": duration_ms,
                            "retry_number": task.retry_number,
                        })),
                        Some(serde_json::json!({"message": e})),
                    )
                    .await;
                // Proactive notify for the same last failure only — a desktop
                // notification per attempt would bury the one that matters, the
                // #194 lesson applied to the notify channel.
                let (level, title, body) = terminal_failure_note(task, e);
                ctx.notifier.notify(level, &title, &body);
            } else {
                tracing::warn!(
                    task_id = task.id, kind = %task.kind, retry_number = task.retry_number,
                    error = %e, "task failed; will retry"
                );
            }
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use sensei_store::pg_store::HookEventRow;

    /// Build a TaskContext backed by PgStore and a fresh TaskQueue.
    use crate::tasks::test_support::make_ctx;

    #[tokio::test]
    async fn execute_task_dispatches_scan_root() {
        let ctx = make_ctx().await;
        let task = Task::new(TaskKind::ScanRoot, "", "/nonexistent/path");
        let result = execute_task(&ctx, &task).await;
        // ScanRoot with a nonexistent path should fail with a clear error
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("does not exist"));
    }

    #[tokio::test]
    async fn execute_task_dispatches_process_git_folder() {
        let ctx = make_ctx().await;
        let task = Task::new(TaskKind::ProcessGitFolder, "repo", "/nonexistent/repo");
        let result = execute_task(&ctx, &task).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("does not exist"));
    }

    #[tokio::test]
    async fn execute_task_dispatches_delete_file() {
        let ctx = make_ctx().await;
        // DeleteFile on an empty graph should succeed (no-op)
        let task = Task::new(TaskKind::DeleteFile, "repo", "/some/file.rs");
        let result = execute_task(&ctx, &task).await;
        assert!(result.is_ok());
    }

    /// [`make_ctx`] with the production DB logger instead of the noop: the
    /// #339 pins must observe `public.logs` rows.
    async fn ctx_with_db_logger() -> Arc<TaskContext> {
        let base = make_ctx().await;
        Arc::new(TaskContext {
            logger: sensei_logger::Logger::new(
                sensei_logger::LogWriter::pg(base.pg().pool().clone()),
                sensei_logger::LogLevel::Info,
                "daemon",
                "tasks",
            ),
            ..(*base).clone()
        })
    }

    /// Count `public.logs` rows for one message predicate.
    async fn log_count(ctx: &TaskContext, pred: &str) -> i64 {
        sqlx_core::query_scalar::query_scalar(&format!(
            "select count(*) from public.logs where {pred}"
        ))
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap()
    }

    /// The DB logger is fire-and-forget (`tokio::spawn` per write), so a
    /// count taken the instant `execute_task` returns can miss in-flight
    /// rows. Presence assertions poll; absence assertions settle first.
    async fn settle() {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }

    #[tokio::test]
    async fn execute_task_writes_no_start_or_completed_rows_339() {
        // #339: `task_executions` already records every execution — the
        // `task_started`/`task_completed` public.logs rows duplicated it
        // (~31.7M rows/month). A succeeding execution writes neither; the
        // breadcrumb goes to the file log at debug if anywhere.
        let ctx = ctx_with_db_logger().await;
        let task = Task::new(TaskKind::DeleteFile, "repo", "/some/file.rs");
        let result = execute_task(&ctx, &task).await;
        assert!(result.is_ok());
        settle().await;
        assert_eq!(log_count(&ctx, "message in ('task_started', 'task_completed')").await, 0);
    }

    #[tokio::test]
    async fn execute_task_terminal_failure_still_logs_task_failed_339() {
        // #339 guard: removing the duplicates must not touch the #194 rule —
        // a terminal failure still logs `task_failed` to public.logs.
        let ctx = ctx_with_db_logger().await;
        let mut task = Task::new(TaskKind::ScanRoot, "", "/nonexistent/path");
        task.retry_number = 999;
        let result = execute_task(&ctx, &task).await;
        assert!(result.is_err());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while log_count(&ctx, "message = 'task_failed'").await != 1 {
            assert!(std::time::Instant::now() < deadline, "task_failed row never landed");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        settle().await;
        assert_eq!(log_count(&ctx, "message in ('task_started', 'task_completed')").await, 0);
    }

    #[tokio::test]
    async fn execute_task_dispatches_delete_folder() {
        let ctx = make_ctx().await;
        {
            let root_id =
                ctx.pg().add_watch_root("/tmp/repo", "test", &serde_json::json!([])).await.unwrap();
            sensei_store::pg_store::test_support::seed_repo_folder(
                ctx.pg(),
                &root_id,
                "repo",
                "/tmp/repo",
            )
            .await
            .unwrap();
        }
        let task = Task::new(TaskKind::DeleteFolder, "repo", "/tmp/repo/src");
        let result = execute_task(&ctx, &task).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn execute_task_dispatches_resolve_libs() {
        let ctx = make_ctx().await;
        {
            let root_id =
                ctx.pg().add_watch_root("/tmp/repo", "test", &serde_json::json!([])).await.unwrap();
            sensei_store::pg_store::test_support::seed_repo_folder(
                ctx.pg(),
                &root_id,
                "repo",
                "/tmp/repo",
            )
            .await
            .unwrap();
        }
        let task = Task::new(TaskKind::ResolveLibs, "repo", "");
        let result = execute_task(&ctx, &task).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn execute_task_dispatches_import_lib_without_url() {
        let ctx = make_ctx().await;
        // ImportLib without a URL should fail
        let task = Task::new(TaskKind::ImportLib, "repo", "react");
        let result = execute_task(&ctx, &task).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("requires a URL"));
    }

    #[tokio::test]
    async fn execute_task_dispatches_branch_switch_without_branch() {
        let ctx = make_ctx().await;
        // BranchSwitch without branch field should fail
        let task = Task::new(TaskKind::BranchSwitch, "repo", "");
        let result = execute_task(&ctx, &task).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("branch"));
    }

    #[tokio::test]
    async fn execute_task_dispatches_scan_doc_drift() {
        let ctx = make_ctx().await;
        // A bad workspace-id payload reaches the doc-drift handler's parse guard —
        // proving the executor routes ScanDocDrift to scan_doc_drift.
        let task = Task::new(TaskKind::ScanDocDrift, "", "not-a-uuid");
        let result = execute_task(&ctx, &task).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("expected a workspace id"));
    }

    #[tokio::test]
    async fn execute_task_dispatches_classify_pending_verdicts() {
        let ctx = make_ctx().await;
        // Seed a classifiable, unclassified in-window session, then dispatch the
        // global task. If the executor routes to classify_pending_verdicts, the
        // handler classifies the session and it drops out of the pending set.
        let sid = format!("_test-exec-classify-{}", uuid::Uuid::new_v4());
        let now = chrono::Utc::now().timestamp_millis();
        ctx.pg()
            .insert_hook_event(&HookEventRow {
                session_id: &sid,
                assistant_family: "claude",
                event_type: "PostToolUse",
                tool_name: Some("Read"),
                cwd: None,
                ts: now,
                success: Some(true),
                payload: &serde_json::json!({
                    "tool_input": {"file_path": "crates/senseid/src/db/pg_store.rs"},
                    "tool_response": "see crates/senseid/src/db/pg_store.rs:3421",
                }),
            })
            .await
            .unwrap();
        ctx.pg().insert_hook_event(&HookEventRow {
            session_id: &sid,
            assistant_family: "claude",
            event_type: "PreToolUse",
            tool_name: Some("Edit"),
            cwd: None,
            ts: now + 1,
            success: None,
            payload: &serde_json::json!({"tool_input": {"file_path": "crates/senseid/src/db/pg_store.rs"}}),
        }).await.unwrap();

        let window = crate::tasks::handlers::tool_insights::HEALTH_VERDICT_WINDOW_DAYS;
        assert!(ctx.pg().unclassified_verdict_sessions(window).await.unwrap().contains(&sid));

        let task = Task::new(TaskKind::ClassifyPendingVerdicts, "", "");
        let result = execute_task(&ctx, &task).await;
        assert!(result.is_ok(), "classify pass should succeed: {result:?}");
        assert!(
            !ctx.pg().unclassified_verdict_sessions(window).await.unwrap().contains(&sid),
            "dispatched handler classified the fixture session",
        );
    }

    #[tokio::test]
    async fn execute_task_dispatches_metrics_graph() {
        // The executor must route the metrics graph by IDENTITY:
        //   ComputeWorkspaceMetrics → handlers::metrics::compute_workspace (the parent),
        //   ComputeGroupMetrics   → handlers::metrics::compute_group   (the child),
        //   ComputeHealth         → handlers::metrics::compute_health  (the barrier).
        // The handlers can honestly return Ok(0) on an empty fixture, so `.is_ok()`
        // alone can't tell the arms apart (swapping them would stay green). Assert
        // by IDENTITY via the test-only routing probe so a crossed match arm fails
        // here, not silently downstream.
        use crate::tasks::handlers::metrics::probe;
        let ctx = make_ctx().await;
        let pid = uuid::Uuid::new_v4().to_string();

        // ComputeGroupMetrics (known group) → compute_group (the per-group child).
        probe::reset();
        let group = Task::new(TaskKind::ComputeGroupMetrics, &pid, "session_outcomes");
        assert!(
            execute_task(&ctx, &group).await.is_ok(),
            "ComputeGroupMetrics routes to the metrics group-compute handler"
        );
        assert_eq!(
            probe::take(),
            Some("compute_group"),
            "ComputeGroupMetrics must dispatch to compute_group, not compute_health"
        );

        // ComputeGroupMetrics (unknown group) → still compute_group (routed),
        // logged no-op — the dispatch never panics on an unrecognised task_name.
        probe::reset();
        let unknown = Task::new(TaskKind::ComputeGroupMetrics, &pid, "no_such_group");
        assert!(
            execute_task(&ctx, &unknown).await.is_ok(),
            "an unknown metrics task_name is a logged no-op, not a queue error"
        );
        assert_eq!(
            probe::take(),
            Some("compute_group"),
            "an unknown group still routes through compute_group"
        );

        // ComputeHealth → compute_health (the barrier).
        probe::reset();
        let health = Task::new(TaskKind::ComputeHealth, &pid, "");
        assert!(
            execute_task(&ctx, &health).await.is_ok(),
            "ComputeHealth routes to the metrics health handler"
        );
        assert_eq!(
            probe::take(),
            Some("compute_health"),
            "ComputeHealth must dispatch to compute_health, not compute_group"
        );

        // ComputeWorkspaceMetrics → compute_workspace (the per-workspace parent), NOT a
        // child group-compute or the health barrier.
        probe::reset();
        let workspace = Task::new(TaskKind::ComputeWorkspaceMetrics, &pid, "");
        assert!(
            execute_task(&ctx, &workspace).await.is_ok(),
            "ComputeWorkspaceMetrics routes to the metrics workspace-parent handler"
        );
        assert_eq!(
            probe::take(),
            Some("compute_workspace"),
            "ComputeWorkspaceMetrics must dispatch to compute_workspace"
        );
    }

    #[tokio::test]
    async fn execute_task_dispatches_process_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();

        let ctx = make_ctx().await;
        {
            let repo_path = tmp.path().to_string_lossy().to_string();
            let root_id =
                ctx.pg().add_watch_root(&repo_path, "test", &serde_json::json!([])).await.unwrap();
            sensei_store::pg_store::test_support::seed_repo_folder(
                ctx.pg(),
                &root_id,
                "repo",
                &repo_path,
            )
            .await
            .unwrap();
        }

        let mut task = Task::new(TaskKind::ProcessFolder, "repo", &src_dir.to_string_lossy());
        task.module_id = Some("pkg:repo:(root)".into());
        let result = execute_task(&ctx, &task).await;
        assert!(result.is_ok());

        // TODO: verify module node once module writes are implemented
    }

    #[tokio::test]
    async fn run_task_schedules_bounded_retry_on_failed_retryable_kind() {
        // D6c wiring: a failed graph-pipeline task is re-driven. ProcessGitFolder
        // on a nonexistent path fails (proven by execute_task_dispatches_*), and
        // ProcessGitFolder is retryable → run_task returns a scheduled retry.
        let ctx = make_ctx().await;
        let task = Task::new(TaskKind::ProcessGitFolder, "/nonexistent/repo", "/nonexistent/repo");
        let handle = run_task(&ctx, 0, task)
            .await
            .expect("a failed retryable task schedules a bounded retry");
        handle.abort(); // don't wait out the real backoff
    }

    #[tokio::test]
    async fn run_task_does_not_retry_a_non_retryable_failure() {
        // ScanRoot on a nonexistent path fails, but ScanRoot is NOT a retryable
        // kind (a deleted root is permanent) → terminal, no retry scheduled.
        let ctx = make_ctx().await;
        let task = Task::new(TaskKind::ScanRoot, "", "/nonexistent/path");
        assert!(
            run_task(&ctx, 0, task).await.is_none(),
            "a non-retryable kind's failure is terminal"
        );
    }

    #[tokio::test]
    async fn run_task_schedules_no_retry_on_success() {
        // A succeeding task (DeleteFile on an empty graph is a no-op) never
        // schedules a retry.
        let ctx = make_ctx().await;
        let task = Task::new(TaskKind::DeleteFile, "repo", "/some/file.rs");
        assert!(run_task(&ctx, 0, task).await.is_none(), "a successful task schedules no retry");
    }

    /// [`make_ctx`] with a recording notifier instead of the silent default:
    /// terminal-failure notification pins observe this.
    async fn ctx_with_recorder(
        rec: std::sync::Arc<crate::notifications::test_support::Recorder>,
    ) -> Arc<TaskContext> {
        let base = make_ctx().await;
        Arc::new(TaskContext { notifier: rec, ..(*base).clone() })
    }

    #[tokio::test]
    async fn terminal_failure_notifies_once_with_kind_path_and_reason() {
        let rec = crate::notifications::test_support::recorder();
        let ctx = ctx_with_recorder(rec.clone()).await;
        let task = Task::new(TaskKind::ScanRoot, "", "/nonexistent/path");
        assert!(run_task(&ctx, 0, task).await.is_none(), "ScanRoot is terminal");
        let notes = rec.notes();
        assert_eq!(notes.len(), 1, "one terminal failure, one notification");
        assert_eq!(notes[0].0, crate::notifications::NotifyLevel::Warn);
        assert!(notes[0].1.contains("scan_root"), "title names the kind: {}", notes[0].1);
        assert!(notes[0].2.contains("/nonexistent/path"), "body names the path: {}", notes[0].2);
    }

    #[tokio::test]
    async fn exhausted_retry_notifies_with_the_attempt_count() {
        let rec = crate::notifications::test_support::recorder();
        let ctx = ctx_with_recorder(rec.clone()).await;
        let mut task =
            Task::new(TaskKind::ProcessGitFolder, "/nonexistent/repo", "/nonexistent/repo");
        task.retry_number = super::super::retry::MAX_RETRIES;
        assert!(run_task(&ctx, 0, task).await.is_none(), "exhausted means terminal");
        let notes = rec.notes();
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0].2.contains("after") && notes[0].2.contains("attempt"),
            "the body says the retries ran out: {}",
            notes[0].2
        );
    }

    #[tokio::test]
    async fn retryable_failure_notifies_nothing_yet() {
        // A failure that will be retried is not news — the terminal one is.
        // (The poison-pill lesson from #194 applies to notifications too: a
        // notification per attempt would bury the one that matters.)
        let rec = crate::notifications::test_support::recorder();
        let ctx = ctx_with_recorder(rec.clone()).await;
        let task = Task::new(TaskKind::ProcessGitFolder, "/nonexistent/repo", "/nonexistent/repo");
        let handle = run_task(&ctx, 0, task).await.expect("a retry is scheduled");
        handle.abort();
        assert!(rec.notes().is_empty(), "no notification before the terminal failure");
    }

    #[test]
    fn terminal_note_levels_and_names_exhaustion() {
        let task = Task::new(TaskKind::ProcessFile, "/r", "/r/a.ts");
        let (level, title, body) = super::terminal_failure_note(&task, "parse blew up");
        assert_eq!(level, crate::notifications::NotifyLevel::Warn);
        assert!(title.contains("process_file"));
        assert!(body.contains("/r/a.ts") && body.contains("parse blew up"));
        let mut exhausted = task;
        exhausted.retry_number = super::super::retry::MAX_RETRIES;
        let (_, _, exhausted_body) = super::terminal_failure_note(&exhausted, "still broken");
        assert!(exhausted_body.contains("attempt"), "exhaustion is named: {exhausted_body}");
    }

    #[tokio::test]
    async fn run_task_stops_retrying_once_exhausted() {
        // A retryable kind that has already hit MAX_RETRIES is terminal — the
        // bounded cap holds at the worker boundary, not just in the policy.
        let ctx = make_ctx().await;
        let mut task =
            Task::new(TaskKind::ProcessGitFolder, "/nonexistent/repo", "/nonexistent/repo");
        task.retry_number = super::super::retry::MAX_RETRIES;
        assert!(run_task(&ctx, 0, task).await.is_none(), "an exhausted retryable task is terminal");
    }

    #[tokio::test]
    async fn task_context_provides_pg() {
        let ctx = make_ctx().await;
        let unique = format!("test-ctx-{}", std::process::id());
        let path = format!("/tmp/{}", unique);
        {
            let root_id =
                ctx.pg().add_watch_root(&path, &unique, &serde_json::json!([])).await.unwrap();
            sensei_store::pg_store::test_support::seed_repo_folder(
                ctx.pg(),
                &root_id,
                &unique,
                &path,
            )
            .await
            .unwrap();
            let p = ctx.pg().get_repo_by_name(&unique).await.unwrap();
            assert!(p.is_some());
        }
    }
}
