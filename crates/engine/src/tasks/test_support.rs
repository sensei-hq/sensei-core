//! Shared test-only helpers for the task engine.
//!
//! DRY: `make_ctx` was copy-pasted verbatim across ~8 handler test modules
//! (a qlty duplication finding). One definition lives here; variants that need
//! the event-broadcast receiver (`scan`) or an `Option` return (`publish_run`,
//! `advance_run`) keep their own local builder.
//!
//! The `seed_metrics_*` / `cleanup_metrics_fixture` helpers are the shared metric
//! fixture the per-group compute-handler tests build on (`session_outcomes` and
//! the churn/quality/autonomy/knowledge/tool groups that copy its template),
//! so the groups don't each re-implement workspace/folder/session/turn seeding.

use std::sync::Arc;

use sensei_store::pg_store::PgStore;
use sensei_store::pg_store::test_support::seed_workspace_folder_at;

/// A [`TaskContext`](crate::tasks::executor::TaskContext) backed by a fresh
/// `TaskQueue`, the test `PgStore`, and a noop gateway — the standard fixture for
/// task-handler unit tests.
pub async fn make_ctx() -> Arc<crate::tasks::executor::TaskContext> {
    make_ctx_with_trackers(Default::default()).await
}

/// [`make_ctx`] with a chosen tracker runtime (e.g. an in-memory secret store and
/// fake transports from `tracker::runtime::test_support::fake_runtime`).
pub async fn make_ctx_with_trackers(
    trackers: Arc<crate::tracker::runtime::TrackerRuntime>,
) -> Arc<crate::tasks::executor::TaskContext> {
    let queue = Arc::new(crate::tasks::queue::TaskQueue::new());
    Arc::new(crate::tasks::executor::TaskContext {
        queue,
        store: sensei_store::pg_store::PgStore::connect_test().await.unwrap(),
        gateway: crate::gateway_setup::init::init_gateway_test().await,
        event_tx: {
            let (tx, _) = tokio::sync::broadcast::channel(16);
            tx
        },
        trackers,
        _graph_path: None,
        logger: sensei_logger::Logger::noop(),
        // Silent: a test run must never pop OS notifications. Tests that pin
        // notification content rebuild the context with a recorder.
        notifier: std::sync::Arc::new(crate::notifications::NoopNotifier),
    })
}

// ── Metrics compute fixtures ────────────────────────────────────────────────

/// Create a workspace + a git-kind folder whose `abs_path` is a REAL on-disk git
/// repo (a fresh [`tempfile::TempDir`]), returning
/// `(workspace_id, folder_id, TempDir)`. The git-sourced churn computer resolves the
/// repo via `workspace_root_path`, so churn tests need the folder to point at an
/// actual repo. KEEP the returned `TempDir` bound for the test's duration —
/// dropping it removes the repo. The repo carries a local `user.name`/`user.email`
/// so commits succeed with no ambient git identity (CI).
pub async fn seed_git_workspace_folder(
    pg: &PgStore,
    uniq: &uuid::Uuid,
) -> (uuid::Uuid, uuid::Uuid, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    sensei_model::git::test_support::git_init_repo(dir.path());
    let root = dir.path().to_string_lossy().to_string();
    let (pid, fid) = seed_workspace_folder_at(pg, uniq, &root).await;
    // Anchor an early AI-transcript start (2000-01-01) on the repository. The
    // git-cadence metrics (churn/quality) floor at the repository's first AI
    // transcript day by DEFAULT (spec D17, `metrics.baseline_history = off`), so a
    // git fixture with NO AI activity would compute nothing. This synthetic
    // early session represents "a repo the user has worked on with AI since
    // forever" — placing the floor before every fixture commit-day so the
    // churn-math tests stay floor-inclusive. A floor-behaviour test that needs a
    // LATER `repo_ai_start` deletes this row (`DELETE … WHERE repo_folder_id = fid`)
    // and seeds its own. Orphans harmlessly at cleanup (repo_folder_id → NULL).
    seed_repo_ai_start(pg, &fid, &pid, "2000-01-01T00:00:00Z").await;
    (pid, fid, dir)
}

/// Seed ONE `activity.sessions` row anchored to the repository (`repo_folder_id =
/// fid`) at `started_at_rfc3339` — the earliest captured AI activity, the day
/// [`PgStore::repo_ai_start`] resolves and the git-cadence metrics floor at (spec
/// D17). Carries no turns/outcome; it exists purely as the AI-start anchor.
pub async fn seed_repo_ai_start(
    pg: &PgStore,
    fid: &uuid::Uuid,
    pid: &uuid::Uuid,
    started_at_rfc3339: &str,
) -> uuid::Uuid {
    let started_at: chrono::DateTime<chrono::Utc> = started_at_rfc3339.parse().unwrap();
    let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO activity.sessions (folder_id, repo_folder_id, workspace_id, started_at) \
         VALUES ($1, $1, $2, $3) RETURNING id",
    )
    .bind(fid)
    .bind(pid)
    .bind(started_at)
    .fetch_one(pg.pool())
    .await
    .unwrap();
    id
}

/// Insert one `activity.sessions` row (with `repo_folder_id = fid`, the durable repo
/// anchor `session_outcomes` groups on to resolve the session's repository) and return
/// its id. `outcome`/`ftr` are
/// `Option` so tests can seed an in-flight session (`outcome = NULL`, `ftr = NULL`)
/// alongside measurable ones.
pub async fn seed_metrics_session(
    pg: &PgStore,
    fid: &uuid::Uuid,
    pid: &uuid::Uuid,
    outcome: Option<&str>,
    ftr: Option<bool>,
    corrections: i32,
    started_at: chrono::DateTime<chrono::Utc>,
) -> uuid::Uuid {
    let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO activity.sessions (folder_id, repo_folder_id, workspace_id, outcome, ftr, corrections, started_at) \
         VALUES ($1, $1, $2, $3::sensei.session_outcome, $4, $5, $6) RETURNING id",
    )
    .bind(fid)
    .bind(pid)
    .bind(outcome)
    .bind(ftr)
    .bind(corrections)
    .bind(started_at)
    .fetch_one(pg.pool())
    .await
    .unwrap();
    id
}

/// Attach one turn (carrying `tool_calls`) to a session — tool-calls live on
/// `activity.turns`, so this is how a session gets a measurable tool-call count.
pub async fn seed_metrics_turn(
    pg: &PgStore,
    sid: &uuid::Uuid,
    tool_calls: i32,
    started_at: chrono::DateTime<chrono::Utc>,
) {
    sqlx_core::query::query(
        "INSERT INTO activity.turns (session_id, turn_number, started_at, ended_at, tool_calls) \
         VALUES ($1, 1, $2, $2, $3)",
    )
    .bind(sid)
    .bind(started_at)
    .bind(tool_calls)
    .execute(pg.pool())
    .await
    .unwrap();
}

/// Attach one turn with EXPLICIT timing + correction flag — for latency metrics
/// (`time_to_useful_result`), where `ended_at`, `turn_number`, and `is_correction`
/// all matter. The plain [`seed_metrics_turn`] fixes `ended_at = started_at`,
/// `turn_number = 1`, and `is_correction = false`, so it can't exercise them.
#[allow(clippy::too_many_arguments)]
pub async fn seed_metrics_turn_ex(
    pg: &PgStore,
    sid: &uuid::Uuid,
    turn_number: i32,
    started_at: chrono::DateTime<chrono::Utc>,
    ended_at: chrono::DateTime<chrono::Utc>,
    is_correction: bool,
    tool_calls: i32,
) {
    sqlx_core::query::query(
        "INSERT INTO activity.turns (session_id, turn_number, started_at, ended_at, is_correction, tool_calls) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(sid)
    .bind(turn_number)
    .bind(started_at)
    .bind(ended_at)
    .bind(is_correction)
    .bind(tool_calls)
    .execute(pg.pool())
    .await
    .unwrap();
}

/// Insert one `inference.detected_patterns` row via the production upsert (DRY —
/// reuses [`PgStore::upsert_pattern`] rather than re-implementing the SQL). A
/// rework signal is `name = "rework: <file>"`, `is_anti = true`, `folder_id` = the
/// file's folder locus (what `rework_density` counts). Returns the pattern id.
/// Shared so the churn (5.2) and knowledge (5.3) group tests reuse it.
pub async fn seed_detected_pattern(
    pg: &PgStore,
    workspace_id: &uuid::Uuid,
    folder_id: Option<&uuid::Uuid>,
    name: &str,
    is_anti: bool,
) -> uuid::Uuid {
    pg.upsert_pattern(&sensei_store::pg_store::PatternRow {
        workspace_id,
        folder_id,
        name,
        is_anti,
        confidence: None,
        instances: &serde_json::json!([]),
    })
    .await
    .unwrap()
}

/// Insert one file-kind `sensei.nodes` row — a "workspace file" for the
/// `rework_density` denominator (# workspace files = # `kind = 'file'` nodes in the
/// workspace's folders). `file_path` doubles as the node name and must be unique per
/// folder (governed by `nodes_unique_identity`); re-seeds are idempotent.
///
/// The `files` row comes first (R13/R14): a node's file is a FOREIGN KEY now, and
/// stage 3's barrier is what makes it present before any node write. Seeding it
/// here is that barrier, not a workaround for it.
pub async fn seed_file_node(pg: &PgStore, folder_id: &uuid::Uuid, file_path: &str) {
    use sensei_store::pg_store::graph_seed::SeedGraph;
    pg.seed_node(folder_id, "file", file_path, file_path, None, None, None, None).await.unwrap();
}

/// Insert one `sensei.memories` row for the `memory_promotion` numerator
/// (knowledge, 5.5) and return its id. `created_at` is set EXPLICITLY (not
/// defaulted to `now()`) so a test can place a memory inside or outside the
/// rolling window — memory_promotion windows the numerator on `created_at` (the
/// stable "learned" timestamp, distinct from `modified_at` which moves on every
/// reinforcement). Workspace-attributed via `workspace_id`; `type`/`title`/`content`
/// are the row's only other NOT-NULL-without-default columns. Cascades on the
/// workspace delete, so [`cleanup_metrics_fixture`] clears it.
pub async fn seed_memory(
    pg: &PgStore,
    workspace_id: &uuid::Uuid,
    created_at: chrono::DateTime<chrono::Utc>,
) -> uuid::Uuid {
    let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO sensei.memories (workspace_id, type, title, content, created_at) \
         VALUES ($1, 'decision'::sensei.memory_type, 'test-memory', 'test-content', $2) RETURNING id",
    )
    .bind(workspace_id)
    .bind(created_at)
    .fetch_one(pg.pool())
    .await
    .unwrap();
    id
}

/// Insert one `inference.detected_patterns` row with a CHOSEN `instance_count`
/// (the `memory_promotion` denominator counts patterns whose `instance_count >=
/// 3` as "eligible" for distillation). Reuses the production upsert
/// ([`PgStore::upsert_pattern`], which derives `instance_count` from the
/// `instances` array length) rather than re-implementing the SQL — so this seeds
/// an eligible pattern by handing it `instance_count` synthetic instance objects.
/// Distinct `name`s keep rows apart under `(workspace_id, name, is_anti_pattern)`.
/// Returns the pattern id. Companion to [`seed_detected_pattern`] (which always
/// seeds `instance_count = 0`, i.e. an INELIGIBLE pattern).
pub async fn seed_pattern_with_instances(
    pg: &PgStore,
    workspace_id: &uuid::Uuid,
    folder_id: Option<&uuid::Uuid>,
    name: &str,
    is_anti: bool,
    instance_count: usize,
) -> uuid::Uuid {
    let instances: Vec<serde_json::Value> = (0..instance_count)
        .map(|i| serde_json::json!({ "file": format!("f{i}.rs"), "line": i }))
        .collect();
    pg.upsert_pattern(&sensei_store::pg_store::PatternRow {
        workspace_id,
        folder_id,
        name,
        is_anti,
        confidence: None,
        instances: &serde_json::Value::Array(instances),
    })
    .await
    .unwrap()
}

/// Insert one `inference.corrections` row via the production upsert (DRY —
/// [`PgStore::upsert_correction`]) for the `memory_promotion` denominator. A
/// correction is a GLOBAL recurrence cluster keyed by `signature` (unique) with a
/// `count` recurrence tally and a `workspace_ids` array naming the workspaces it
/// appeared in; it is "eligible" for a workspace when `count >= 3` AND the workspace
/// is a member of `workspace_ids`. `count`/`workspace_ids` are the two the metric
/// reads. Returns the correction id. NOTE: corrections have NO workspace FK
/// (membership is the array), so they never cascade on a workspace delete — clear
/// them with [`purge_corrections`].
pub async fn seed_correction(
    pg: &PgStore,
    signature: &str,
    count: i32,
    workspace_ids: &[uuid::Uuid],
) -> uuid::Uuid {
    let row = sensei_model::corrections::CorrectionRow {
        signature: signature.to_string(),
        text: "test correction".to_string(),
        suggestion: None,
        count,
        workspace_ids: workspace_ids.to_vec(),
        last_seen: chrono::Utc::now(),
        memory_id: None,
        instances: serde_json::json!([]),
    };
    pg.upsert_correction(&row).await.unwrap()
}

/// Delete every `inference.corrections` row for the given `signature`s. That
/// table attributes to workspaces through a `workspace_ids` array (NO FK), so it
/// never cascades on a workspace delete and must be cleared explicitly. Idempotent
/// — safe to call at the START of a test (pre-clean against a prior crashed run
/// that leaked rows) AND at the end. A no-op for an empty slice.
pub async fn purge_corrections(pg: &PgStore, signatures: &[&str]) {
    if signatures.is_empty() {
        return;
    }
    let sigs: Vec<String> = signatures.iter().map(|s| s.to_string()).collect();
    sqlx_core::query::query("DELETE FROM inference.corrections WHERE signature = ANY($1)")
        .bind(&sigs)
        .execute(pg.pool())
        .await
        .unwrap();
}

/// Insert one `activity.sessions` row carrying a `client_session_id` and return its
/// id — the autonomy (5.4) fixture. `assistant_events` are attributed to a workspace
/// via `sessions.client_session_id = assistant_events.session_id`, so an event
/// needs a session with this id set to be countable. Distinct from
/// [`seed_metrics_session`], which leaves `client_session_id` NULL (its outcome/ftr
/// path is what `session_outcomes` measures, not the hook-event stream).
pub async fn seed_metrics_client_session(
    pg: &PgStore,
    fid: &uuid::Uuid,
    pid: &uuid::Uuid,
    client_session_id: &str,
    started_at: chrono::DateTime<chrono::Utc>,
) -> uuid::Uuid {
    let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO activity.sessions (folder_id, workspace_id, repo_folder_id, client_session_id, started_at) \
         VALUES ($1, $2, $1, $3, $4) RETURNING id",
    )
    .bind(fid)
    .bind(pid)
    .bind(client_session_id)
    .bind(started_at)
    .fetch_one(pg.pool())
    .await
    .unwrap();
    id
}

/// Insert one `activity.assistant_events` row — the `interruption_rate` source
/// (autonomy, 5.4). `session_id` is the assistant's own session id string (matches a
/// [`seed_metrics_client_session`] `client_session_id`, NOT a DB uuid);
/// `event_type` is the hook name (`"Stop"` / `"UserPromptSubmit"`). `at` sets BOTH
/// the client-clock `ts` (the true occurrence time the computer day-buckets on) and
/// the server-side insert `created_at`, so a test can place an event on a chosen day.
/// `family` defaults to `claude`, `payload` to `{}`.
pub async fn seed_assistant_event(
    pg: &PgStore,
    session_id: &str,
    event_type: &str,
    at: chrono::DateTime<chrono::Utc>,
) {
    seed_assistant_event_ex(pg, session_id, event_type, at, at).await;
}

/// Insert one `activity.assistant_events` row with the client-clock `ts` and the
/// server-side `created_at` set INDEPENDENTLY. This is how a test reproduces a
/// synthesized/back-dated event — a true occurrence time in the past (`ts`) that was
/// only inserted now (`created_at = now`). The autonomy anchor fix buckets
/// `interruption_rate` on `ts` (the occurrence time), NOT `created_at` (the insert
/// time), so a historical `ts` must file the row on its historical day even when
/// `created_at` is today. [`seed_assistant_event`] is the common case where the two
/// coincide.
pub async fn seed_assistant_event_ex(
    pg: &PgStore,
    session_id: &str,
    event_type: &str,
    ts: chrono::DateTime<chrono::Utc>,
    created_at: chrono::DateTime<chrono::Utc>,
) {
    sqlx_core::query::query(
        "INSERT INTO activity.assistant_events (session_id, event_type, ts, created_at) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(session_id)
    .bind(event_type)
    .bind(ts.timestamp_millis())
    .bind(created_at)
    .execute(pg.pool())
    .await
    .unwrap();
}

/// Insert one `activity.assistant_events` row carrying a `tool_name` at a chosen
/// `ts` — the `incomplete_analysis_rate` (edit-before-read) source. `event_type` is
/// `"PostToolUse"` (a tool call); `session_id` matches a
/// [`seed_metrics_client_session`] `client_session_id`. The compute classifies
/// `tool_name` into edit-like vs read-like by regex, so pass e.g. `"Edit"`/`"Read"`.
pub async fn seed_assistant_event_tool(
    pg: &PgStore,
    session_id: &str,
    tool_name: &str,
    at: chrono::DateTime<chrono::Utc>,
) {
    sqlx_core::query::query(
        "INSERT INTO activity.assistant_events (session_id, event_type, tool_name, ts, created_at) \
         VALUES ($1, 'PostToolUse', $2, $3, $4)",
    )
    .bind(session_id)
    .bind(tool_name)
    .bind(at.timestamp_millis())
    .bind(at)
    .execute(pg.pool())
    .await
    .unwrap();
}

/// Insert one `activity.runs` row — the `run_completion` source (autonomy, 5.4).
/// `status` is a `sensei.run_status` literal (`"done"` = reached completion; any
/// other value counts toward "started" but not "done"). `started_at` fixes the day
/// the computer windows + buckets on. Returns the run id.
pub async fn seed_run(
    pg: &PgStore,
    workspace_id: &uuid::Uuid,
    status: &str,
    started_at: chrono::DateTime<chrono::Utc>,
) -> uuid::Uuid {
    let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO activity.runs (workspace_id, status, started_at) \
         VALUES ($1, $2::sensei.run_status, $3) RETURNING id",
    )
    .bind(workspace_id)
    .bind(status)
    .bind(started_at)
    .fetch_one(pg.pool())
    .await
    .unwrap();
    id
}

/// Delete every `activity.assistant_events` row for the given `session_id`s. That
/// table's `session_id` is a plain text client id with NO FK to `sessions`, so it
/// never cascades on a session/folder/workspace delete and must be cleared explicitly.
/// Idempotent — safe to call at the START of a test (pre-clean against a prior
/// crashed run that leaked rows) AND at the end. A no-op for an empty slice.
pub async fn purge_assistant_events(pg: &PgStore, session_ids: &[&str]) {
    if session_ids.is_empty() {
        return;
    }
    let ids: Vec<String> = session_ids.iter().map(|s| s.to_string()).collect();
    sqlx_core::query::query("DELETE FROM activity.assistant_events WHERE session_id = ANY($1)")
        .bind(&ids)
        .execute(pg.pool())
        .await
        .unwrap();
}

/// Delete every `activity.runs` row for the given `workspace_id`s (cascading their
/// `run_events`). `runs.workspace_id` is `ON DELETE SET NULL`, so a workspace delete
/// ORPHANS its runs rather than removing them — this must therefore run BEFORE
/// [`cleanup_metrics_fixture`] deletes the workspace (afterwards the runs' workspace_id
/// is NULL and no longer matches). Idempotent; a no-op for an empty slice.
pub async fn purge_runs(pg: &PgStore, workspace_ids: &[&uuid::Uuid]) {
    if workspace_ids.is_empty() {
        return;
    }
    let ids: Vec<uuid::Uuid> = workspace_ids.iter().map(|p| **p).collect();
    sqlx_core::query::query("DELETE FROM activity.runs WHERE workspace_id = ANY($1)")
        .bind(&ids)
        .execute(pg.pool())
        .await
        .unwrap();
}

/// Daily local-user metric rows (`scope = 'user'`) for `pid`, keyed by
/// metric `key`: `(key, value, props)` ordered by key. The read-back the six
/// metric compute-handler test modules assert against — was copy-pasted verbatim
/// into each group's `#[cfg(test)]` module (a qlty duplication finding).
pub async fn daily_workspace_metric_rows(
    pg: &PgStore,
    pid: &uuid::Uuid,
) -> Vec<(String, f64, serde_json::Value)> {
    sqlx_core::query_as::query_as(
        "SELECT m.key, pm.value::float8, pm.props \
           FROM sensei.workspace_metrics pm JOIN sensei.metrics m ON m.id = pm.metric_id \
          WHERE pm.workspace_id = $1 AND pm.grain = 'daily' AND pm.scope = 'user' \
          ORDER BY m.key",
    )
    .bind(pid)
    .fetch_all(pg.pool())
    .await
    .unwrap()
}

// `module_metric_rows` (per-module folder_id-set rows) was removed with the repo-grain
// cutover: no computer writes per-module rows anymore (folder_id is not part of the
// `workspace_metrics_identity` key), so the helper had no callers.
