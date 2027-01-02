//! Metrics scheduler (Phase 4, repo-grain watermark engine).
//!
//! A long-lived tokio task (mirroring [`crate::tasks::analyzer_scheduler`] /
//! [`crate::tasks::reconcile_scheduler`]) that wakes on an interval and enqueues
//! ONE [`TaskKind::ComputeWorkspaceMetrics`] per workspace (workspace id in
//! `task.folder_path`) plus ONE [`TaskKind::MaterializePersonProfile`] per
//! workspace (id in `task.path`, #46 B4/B5) on the same wave cadence.
//!
//! The per-workspace parent ([`crate::tasks::handlers::metrics::compute_workspace`])
//! then owns the whole compute graph — it freezes a single `as_of`, enqueues one
//! [`TaskKind::ComputeGroupMetrics`] child per active base group, and enqueues the
//! [`TaskKind::ComputeHealth`] barrier `blocked_by` those children. Each group
//! child schedules + seals its own days against the per-(repo × group)
//! `sensei.metric_watermarks` cursor (day-keyed groups backfill unsealed days +
//! reopen the trailing window; snapshot groups compute today-only). So a run is
//! "enqueue the workspace wave → each group computes today + any gap → seal".
//!
//! The active base `task_name`s from the registry ([`PgStore::active_task_names`])
//! — with the health barrier's own name ([`HEALTH_TASK_NAME`]) filtered out — gate
//! the pass: an empty base set means there is nothing to plan (honest-empty). This
//! filter lives in [`base_task_names`] so the scheduler doesn't enqueue a wave when
//! the only "active" metric is the health barrier itself; the parent re-derives the
//! same base set to decide its children.
//!
//! Cadence + honesty:
//! - **No global clock** — coverage is now the per-(repo × group)
//!   `sensei.metric_watermarks` cursor (spec §5), NOT a daemon-wide `last_run`
//!   timestamp. The tick simply enqueues the `ComputeWorkspaceMetrics` wave every
//!   interval (overlap-guarded so it never stacks); because the watermark seals
//!   settled days, a re-tick recomputes only today + any gap. There is nothing to
//!   persist across a restart: a rebooted daemon re-derives its work from the
//!   watermark rows, so it never recomputes the whole history and never skips a
//!   day either.
//! - **Overlap-guarded** — a tick enqueues nothing while a `ComputeWorkspaceMetrics`
//!   wave (a prior tick or the boot/on-demand backfill) is still in flight
//!   (`has_pending_kind`), so waves never stack.
//! - **Fail-closed** — a DB read failure (`active_task_names` / workspace list)
//!   propagates out of the tick; `run` logs it and retries next tick. A failure is
//!   never turned into an empty "success" that would look like "no metrics to
//!   compute". Per-day/per-group compute failures are held by the group child's own
//!   watermark (it does not advance on error), never here.
//! - **Honest-empty** — no active base metrics, or no workspaces, enqueues nothing.

use std::sync::Arc;

use crate::tasks::handlers::metrics::HEALTH_TASK_NAME;
use crate::tasks::queue::TaskQueue;
use crate::tasks::ticker;
use crate::tasks::{Task, TaskKind};
use sensei_store::pg_store::PgStore;

/// The rolling window (days) the per-group computers measure over, and the
/// trailing window the day-keyed groups reopen for late data. Read here for
/// observability (and reused by the per-group computers / planner via the same key
/// + parser). Configurable via `metrics.window_days`.
const DEFAULT_WINDOW_DAYS: u32 = 14;

const WINDOW_DAYS_KEY: &str = "metrics.window_days";

/// Resolve the compute window (days) from config, falling back to the default for
/// missing / unparseable / zero values.
fn parse_window_days(cfg: Option<String>) -> u32 {
    cfg.and_then(|v| v.trim().parse::<u32>().ok()).filter(|n| *n > 0).unwrap_or(DEFAULT_WINDOW_DAYS)
}

/// The base metric groups whose presence gates a pass: the ACTIVE registry's
/// `task_name`s minus the health barrier's own name (`health` is computed by the
/// separate `ComputeHealth` kind, enqueued by the per-workspace parent — never as a
/// base group). Kept pure so the filter is unit-testable.
fn base_task_names(active: Vec<String>) -> Vec<String> {
    active.into_iter().filter(|t| t != HEALTH_TASK_NAME).collect()
}

/// Enqueue the metrics pass: exactly ONE [`TaskKind::ComputeWorkspaceMetrics`] per
/// workspace (workspace id in `folder_path`, empty `path`). The per-workspace parent
/// ([`crate::tasks::handlers::metrics::compute_workspace`]) then owns the whole graph
/// — it freezes one `as_of`, fans out one `ComputeGroupMetrics` child per active
/// base group, and enqueues the `ComputeHealth` barrier. Returns the number of
/// tasks enqueued.
///
/// Extracted (like [`crate::tasks::analyzer_scheduler`]'s `enqueue_due_workspace`) so
/// the enqueue contract is unit-testable against a real queue without driving
/// `run`. Honest-empty: an empty `task_names` (no active base metrics) or empty
/// `workspace_ids` enqueues nothing — there is nothing to plan.
///
/// Overlap-guarded via [`TaskQueue::has_pending_kind`] (like [`enqueue_backfill_all`]):
/// if a `ComputeWorkspaceMetrics` wave is already in flight — e.g. a
/// first-install/boot backfill — the tick enqueues nothing rather than stacking a
/// second per-workspace wave on top of it.
async fn enqueue_metrics_pass(
    queue: &TaskQueue,
    workspace_ids: &[uuid::Uuid],
    task_names: &[String],
) -> u32 {
    if task_names.is_empty() {
        return 0; // no active base metrics → nothing to plan for anyone
    }
    if queue.has_pending_kind(TaskKind::ComputeWorkspaceMetrics).await {
        // A wave (boot backfill or a prior tick) is still pending/blocked/running
        // — don't stack a second. The in-flight wave already covers every workspace.
        return 0;
    }
    enqueue_workspace_wave(queue, workspace_ids).await
}

/// Enqueue one [`TaskKind::ComputeWorkspaceMetrics`] per workspace (workspace id in
/// `folder_path`, empty `path`). The shared enqueue core of the interval pass and
/// the backfill wave (so the "one workspace-parent per workspace" shape lives in ONE
/// place). Returns the number enqueued.
async fn enqueue_workspace_wave(queue: &TaskQueue, workspace_ids: &[uuid::Uuid]) -> u32 {
    let mut enqueued = 0u32;
    for pid in workspace_ids {
        queue.enqueue(Task::new(TaskKind::ComputeWorkspaceMetrics, &pid.to_string(), "")).await;
        enqueued += 1;
        // B4/B5 (#46): materialise the subject's derived skill profile
        // (+ gap-guideline proposals) on the same wave cadence.
        queue.enqueue(Task::new(TaskKind::MaterializePersonProfile, "", &pid.to_string())).await;
        enqueued += 1;
    }
    enqueued
}

/// Enqueue a one-time full wave — one [`TaskKind::ComputeWorkspaceMetrics`] per
/// workspace — for first-install / boot and the manual `POST /api/metrics/backfill`
/// re-plan. Overlap-guarded via [`TaskQueue::has_pending_kind`] so it never stacks a
/// second wave while one is still in flight. Returns the number enqueued (`0` when a
/// wave is already pending, or there are no workspaces). Reads the workspace set via
/// [`PgStore::list_workspaces`] and propagates a read failure as `Err` — never a masked
/// empty success that would read as "no workspaces to backfill".
///
/// A backfill is just a normal wave: the per-(repo × group) watermarks decide what
/// actually recomputes. An unset watermark fills the full history (min_date fill); a
/// sealed one recomputes only today + the trailing window. A "reset the watermark"
/// re-plan (out-of-window backdated data) is a separate concern handled by the
/// group children / the manual re-plan path, not by this scheduler.
pub async fn enqueue_backfill_all(queue: &TaskQueue, pg: &PgStore) -> Result<u32, String> {
    if queue.has_pending_kind(TaskKind::ComputeWorkspaceMetrics).await {
        // A wave is already pending/blocked/running — don't stack a second.
        return Ok(0);
    }
    let workspace_ids: Vec<uuid::Uuid> = pg
        .list_workspaces()
        .await?
        .iter()
        .filter_map(|p| sensei_model::util::json_uuid(&p["id"]))
        .collect();
    let enqueued = enqueue_workspace_wave(queue, &workspace_ids).await;
    tracing::info!(
        workspaces = workspace_ids.len(),
        enqueued,
        "metrics backfill: ComputeWorkspaceMetrics enqueued for all workspaces",
    );
    Ok(enqueued)
}

/// One metrics tick: read the active base `task_name`s + the workspace set, then
/// enqueue the workspace wave. DB reads propagate `Err` (never masked into a fake
/// empty success). Returns the number of tasks enqueued (0 = honest-empty).
async fn metrics_tick(queue: &TaskQueue, pg: &PgStore) -> Result<u32, String> {
    let task_names = base_task_names(pg.active_task_names().await?);
    if task_names.is_empty() {
        tracing::debug!("metrics_scheduler: no active base metrics — nothing to compute");
        return Ok(0);
    }

    let workspace_ids: Vec<uuid::Uuid> = pg
        .list_workspaces()
        .await?
        .iter()
        .filter_map(|p| sensei_model::util::json_uuid(&p["id"]))
        .collect();

    // Read for observability (and to establish the config key + default). The
    // per-group computers read the same key via [`parse_window_days`].
    let window = window_days(pg).await;

    let enqueued = enqueue_metrics_pass(queue, &workspace_ids, &task_names).await;
    tracing::info!(
        workspaces = workspace_ids.len(),
        groups = task_names.len(),
        window_days = window,
        enqueued,
        "metrics_scheduler: compute wave enqueued",
    );
    Ok(enqueued)
}

/// Resolve the compute window (days) from config — the shared read the scheduler
/// AND the per-group computers use (e.g.
/// [`crate::tasks::handlers::metrics::session_outcomes`]), so the config key +
/// parser + default live in exactly one place. Config-read failure isn't fatal:
/// fall back to the default and log, like the analyzer scheduler's `interval_secs`.
pub async fn window_days(pg: &PgStore) -> u32 {
    let raw = match pg.get_config(WINDOW_DAYS_KEY).await {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!(error = %e, "metrics_scheduler: window_days config read failed — using default");
            None
        }
    };
    parse_window_days(raw)
}

/// `sensei.config` key for the pre-AI baseline policy of the git-cadence groups.
const BASELINE_HISTORY_KEY: &str = "metrics.baseline_history";

/// How far BEFORE a repository's first AI transcript the git-cadence groups
/// (`churn`/`quality`) compute. These metrics measure the user+AI interaction, so by
/// DEFAULT they start at the first-transcript day — NOT the repo's whole git history
/// (which spans years of pre-AI, all-authors commits). Pre-AI history is opt-in for a
/// before/after baseline. Configured via `metrics.baseline_history`:
/// - `off` / absent → [`Self::Off`]: floor at the first-transcript day (default).
/// - `full`         → [`Self::Full`]: the repository's entire git history.
/// - `<N>`          → [`Self::Commits`]: the N commits before the first AI commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaselineHistory {
    /// Default: no pre-AI history — floor at the first-transcript day.
    Off,
    /// Opt-in: the repository's entire git history.
    Full,
    /// Opt-in: N committer-days' worth of commits before the first AI commit.
    Commits(u32),
}

/// Parse [`BaselineHistory`] from config — `off`/empty/unparseable → `Off`, `full` →
/// `Full`, a positive integer → `Commits(N)` (a `0` is `Off`). Pure — testable.
fn parse_baseline_history(cfg: Option<String>) -> BaselineHistory {
    match cfg.map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if v == "full" => BaselineHistory::Full,
        Some(v) if !v.is_empty() && v != "off" => v
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
            .map(BaselineHistory::Commits)
            .unwrap_or(BaselineHistory::Off),
        _ => BaselineHistory::Off,
    }
}

/// The pre-AI baseline policy for the git-cadence groups — read once per compute.
/// Config-read failure falls back to the safe default (`Off`) + logs, mirroring
/// [`window_days`].
pub async fn baseline_history(pg: &PgStore) -> BaselineHistory {
    let raw = match pg.get_config(BASELINE_HISTORY_KEY).await {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!(error = %e, "metrics_scheduler: baseline_history config read failed — using default (off)");
            None
        }
    };
    parse_baseline_history(raw)
}

/// Spawn the metrics scheduler for the daemon's lifetime.
pub fn spawn(queue: Arc<TaskQueue>, pg: Arc<PgStore>) {
    tokio::spawn(run(queue, pg));
}

async fn run(queue: Arc<TaskQueue>, pg: Arc<PgStore>) {
    // Cadence lives in `sensei.schedules` (name `metrics`).
    let store = pg.clone();
    ticker::run_scheduled(
        pg,
        "metrics",
        std::sync::Arc::new(crate::notifications::DesktopNotifier),
        move || {
            let (queue, pg) = (queue.clone(), store.clone());
            async move { metrics_pass(&queue, &pg).await }
        },
    )
    .await;
}

/// One metrics pass: enqueue the wave, then resolve identities to personas.
///
/// A freshly booted daemon enqueues immediately; the per-(repo x group)
/// watermarks then decide what actually recomputes (full history on an unset
/// cursor, today + gap on a sealed one). Every pass is overlap-guarded, so a
/// still-in-flight wave never stacks a second.
async fn metrics_pass(queue: &TaskQueue, pg: &PgStore) -> Result<(), String> {
    // Fail-closed: a DB read failure is reported, never turned into an empty
    // "success" that would read as "no metrics to compute". The schedule row
    // records it and the next pass retries.
    let enqueued = metrics_tick(queue, pg).await.map_err(|e| e.to_string());

    // Resolve `identity` -> persona for whatever the wave just wrote.
    //
    // A derivation, not part of the write: doing it here (rather than in the
    // upsert) keeps the store write free of a per-row lookup, and makes a persona
    // correction take effect on the next pass without recomputing a single
    // metric. The UPDATE only touches rows whose resolution actually changed.
    //
    // Non-fatal: an unresolved persona means metrics read per-email instead of
    // per-identity, which is the previous behaviour — never a reason to fail the
    // wave. So it runs even when the wave failed, and does not mask that failure.
    match pg.resolve_persona_ids().await {
        Ok(n) if n > 0 => {
            tracing::info!(rows = n, "metrics_scheduler: resolved identities to personas")
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "metrics_scheduler: persona resolution failed"),
    }

    enqueued.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_window_days_falls_back_on_missing_invalid_or_zero() {
        // Pin the DOCUMENTED default to the literal 14 (not just the constant) so
        // changing DEFAULT_WINDOW_DAYS to another value fails this test instead of
        // silently violating the "default 14" contract.
        assert_eq!(DEFAULT_WINDOW_DAYS, 14, "the documented metrics window default is 14 days");
        assert_eq!(parse_window_days(None), 14);
        assert_eq!(parse_window_days(Some("nope".into())), 14);
        assert_eq!(parse_window_days(Some("0".into())), 14);
        assert_eq!(parse_window_days(Some("30".into())), 30);
        assert_eq!(parse_window_days(Some("  7 ".into())), 7);
    }

    #[test]
    fn parse_baseline_history_defaults_off_and_reads_full_or_n_commits() {
        // Default (absent / off / empty / unparseable / 0) → Off: no pre-AI history.
        assert_eq!(parse_baseline_history(None), BaselineHistory::Off);
        assert_eq!(parse_baseline_history(Some("off".into())), BaselineHistory::Off);
        assert_eq!(parse_baseline_history(Some("  ".into())), BaselineHistory::Off);
        assert_eq!(parse_baseline_history(Some("nope".into())), BaselineHistory::Off);
        assert_eq!(parse_baseline_history(Some("0".into())), BaselineHistory::Off);
        // `full` → the whole git history; `<N>` → N commits before the first AI commit.
        assert_eq!(parse_baseline_history(Some("FULL".into())), BaselineHistory::Full);
        assert_eq!(parse_baseline_history(Some("50".into())), BaselineHistory::Commits(50));
        assert_eq!(parse_baseline_history(Some(" 7 ".into())), BaselineHistory::Commits(7));
    }

    #[test]
    fn base_task_names_drops_the_health_barrier_name() {
        // `health` is the ComputeHealth kind's name, not a base group — the
        // scheduler must not gate/enqueue a compute for it.
        let active =
            vec!["session_outcomes".to_string(), "churn".to_string(), HEALTH_TASK_NAME.to_string()];
        let base = base_task_names(active);
        assert_eq!(base, vec!["session_outcomes".to_string(), "churn".to_string()]);
        assert!(!base.iter().any(|t| t == HEALTH_TASK_NAME));
    }

    #[tokio::test]
    async fn metrics_scheduler_enqueues_one_compute_workspace_metrics_per_workspace() {
        // Given 2 workspaces and a non-empty active base registry, one pass enqueues
        // EXACTLY one ComputeWorkspaceMetrics per workspace (workspace id in `folder_path`,
        // empty `path`) plus one MaterializePersonProfile per workspace (id in `path`,
        // #46 B4/B5) and nothing else — the per-workspace parent owns the rest of
        // the graph (frozen as_of, per-group children, the health barrier).
        let queue = TaskQueue::with_max_repos(64);
        let p1 = uuid::Uuid::new_v4();
        let p2 = uuid::Uuid::new_v4();
        let task_names = vec!["session_outcomes".to_string(), "churn".to_string()];

        let enqueued = enqueue_metrics_pass(&queue, &[p1, p2], &task_names).await;
        assert_eq!(
            enqueued, 4,
            "one ComputeWorkspaceMetrics + one MaterializePersonProfile per workspace"
        );

        // All wave tasks are immediately runnable (no cross-workspace blocking).
        let status = queue.status().await;
        assert_eq!(
            status.pending, 4,
            "2 metrics + 2 profile tasks pending (one of each per workspace)"
        );
        assert_eq!(status.blocked, 0, "the scheduler enqueues no barriers itself");

        // Per workspace: exactly one ComputeWorkspaceMetrics, and no
        // ComputeGroupMetrics/ComputeHealth (those are the parent's job now).
        let snap = queue.snapshot().await;
        for pid in [p1, p2] {
            let owner = pid.to_string();
            let parents = snap
                .iter()
                .filter(|(k, f, p)| {
                    *k == TaskKind::ComputeWorkspaceMetrics && *f == owner && p.is_empty()
                })
                .count();
            assert_eq!(parents, 1, "exactly one ComputeWorkspaceMetrics per workspace");
            let profiles = snap
                .iter()
                .filter(|(k, f, p)| {
                    *k == TaskKind::MaterializePersonProfile && p == &owner && f.is_empty()
                })
                .count();
            assert_eq!(profiles, 1, "exactly one MaterializePersonProfile per workspace");
        }
        assert!(
            !snap.iter().any(|(k, _, _)| {
                *k == TaskKind::ComputeGroupMetrics || *k == TaskKind::ComputeHealth
            }),
            "the scheduler enqueues ONLY the wave parents — group computes + the health barrier are the parent's",
        );
    }

    #[tokio::test]
    async fn metrics_pass_is_guarded_against_a_second_wave() {
        // The pass is overlap-guarded like the backfill wave — a
        // ComputeWorkspaceMetrics already in flight means the pass enqueues nothing,
        // so a first-install/boot backfill and a scheduler tick can't double-enqueue
        // the per-workspace parents.
        let queue = TaskQueue::with_max_repos(64);
        let p1 = uuid::Uuid::new_v4();
        // A wave is already pending (e.g. the boot backfill).
        queue
            .enqueue(Task::new(
                TaskKind::ComputeWorkspaceMetrics,
                &uuid::Uuid::new_v4().to_string(),
                "",
            ))
            .await;
        let task_names = vec!["session_outcomes".to_string()];

        let enqueued = enqueue_metrics_pass(&queue, &[p1], &task_names).await;
        assert_eq!(
            enqueued, 0,
            "a pending ComputeWorkspaceMetrics guards the pass against a second wave"
        );
        assert_eq!(
            queue.status().await.pending,
            1,
            "still just the one pre-existing wave — none stacked"
        );
    }

    #[tokio::test]
    async fn empty_active_registry_enqueues_nothing() {
        // Honest-empty: no active base metrics → nothing to plan for any workspace.
        let queue = TaskQueue::with_max_repos(64);
        let p1 = uuid::Uuid::new_v4();
        let enqueued = enqueue_metrics_pass(&queue, &[p1], &[]).await;
        assert_eq!(enqueued, 0);
        let status = queue.status().await;
        assert_eq!(status.pending, 0);
        assert_eq!(status.blocked, 0);
    }

    #[tokio::test]
    async fn backfill_enqueues_one_parent_per_workspace() {
        // The boot / on-demand backfill enqueues one ComputeWorkspaceMetrics per
        // workspace (empty path) and nothing else — the same per-workspace shape as the
        // interval pass.
        let ctx = crate::tasks::test_support::make_ctx().await;
        let enqueued = enqueue_backfill_all(&ctx.queue, ctx.pg()).await.unwrap();
        let snap = ctx.queue.snapshot().await;
        let parents =
            snap.iter().filter(|(k, _, _)| *k == TaskKind::ComputeWorkspaceMetrics).count() as u32;
        assert_eq!(
            parents, enqueued,
            "every enqueued task is a ComputeWorkspaceMetrics (one per workspace)"
        );
        assert!(
            snap.iter().all(|(k, _, p)| *k == TaskKind::ComputeWorkspaceMetrics && p.is_empty()),
            "backfill enqueues ONLY ComputeWorkspaceMetrics with an empty path",
        );
    }

    #[tokio::test]
    async fn backfill_is_guarded_against_a_second_wave() {
        // Dedupe guard: a ComputeWorkspaceMetrics already in flight means the backfill
        // enqueues nothing (never stacks a second wave). Deterministic regardless of
        // the shared test DB's workspace count.
        let ctx = crate::tasks::test_support::make_ctx().await;
        ctx.queue
            .enqueue(Task::new(
                TaskKind::ComputeWorkspaceMetrics,
                &uuid::Uuid::new_v4().to_string(),
                "",
            ))
            .await;
        let enqueued = enqueue_backfill_all(&ctx.queue, ctx.pg()).await.unwrap();
        assert_eq!(
            enqueued, 0,
            "a pending ComputeWorkspaceMetrics guards against a second backfill wave"
        );
    }
}
