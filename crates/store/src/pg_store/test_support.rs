//! Store fixtures for tests: folders, repositories, workspaces, nodes and
//! files seeded straight into the store, and the cleanup that removes them.
//! They touch nothing but the store, so they live with it; the daemon's
//! tests use them too.

use crate::pg_store::{NodeRow, PgStore};

/// The prefix every throwaway `sensei.schedules` row carries — see
/// [`test_schedule_name`].
pub const TEST_SCHEDULE_PREFIX: &str = "_test:";

/// Remove a metric fixture: the workspace (cascades its `workspace_metrics` and
/// `detected_patterns`) and, when given, the folder (cascades its `sessions` →
/// `turns` and its `nodes`). `exec_folder_paths` names the `folder_path`s whose
/// `activity.task_executions` to purge (see [`purge_task_executions`]) — pass `&[]`
/// for fixtures that seed no executions. Also deletes the `sensei.repositories` rows
/// seeded onto this workspace's folders (by [`seed_workspace_folder_at`] /
/// [`seed_second_repository`]) so the unique `repo_key` (`test/{uniq}…`) can't collide
/// across runs.
pub async fn cleanup_metrics_fixture(
    pg: &PgStore,
    pid: &uuid::Uuid,
    fid: Option<&uuid::Uuid>,
    exec_folder_paths: &[&str],
) {
    // Capture the repositories seeded onto this workspace's folders BEFORE the workspace
    // delete nulls their `workspace_id` (folders.workspace_id is ON DELETE SET NULL).
    // Covers both the primary folder and any `seed_second_repository`; deleted at the
    // end (folders.repository_id is ON DELETE SET NULL, so the ordering is safe).
    let repo_ids: Vec<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
        "SELECT DISTINCT f.repository_id FROM sensei.folders f \
           JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id \
          WHERE fp.workspace_id = $1 AND f.repository_id IS NOT NULL",
    )
    .bind(pid)
    .fetch_all(pg.pool())
    .await
    .unwrap();
    sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
        .bind(pid)
        .execute(pg.pool())
        .await
        .unwrap();
    if let Some(fid) = fid {
        sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = $1")
            .bind(fid)
            .execute(pg.pool())
            .await
            .unwrap();
    }
    let rids: Vec<uuid::Uuid> = repo_ids.into_iter().map(|(r,)| r).collect();
    if !rids.is_empty() {
        sqlx_core::query::query("DELETE FROM sensei.repositories WHERE id = ANY($1)")
            .bind(&rids)
            .execute(pg.pool())
            .await
            .unwrap();
    }
    purge_task_executions(pg, exec_folder_paths).await;
}

/// Ensure the fixed `/_test` watch root exists (idempotent) — the root every
/// metric-fixture folder hangs off (the same root-id convention the pg_store
/// tests use). Extracted so the synthetic- and git-path folder seeders share it.
pub async fn ensure_test_watch_root(pg: &PgStore) {
    pg.execute_raw(
        "INSERT INTO sensei.folders_to_watch(id, path, name, status) \
         VALUES('00000000-0000-0000-0000-000000000001', '/_test', '_test', 'watching'::sensei.watch_status) \
         ON CONFLICT DO NOTHING",
    )
    .await
    .unwrap();
}

/// Give a repo-root folder its `repositories` row and link it, as a scan does.
///
/// `upsert_folder`/`upsert_repo` alone write a `git` folder with
/// `repository_id = NULL`, which is a state production never produces —
/// `write_one_repo` creates the repository and links it on every scan.
///
/// The difference did not matter while `folders.workspace_id` existed, because a
/// folder carried its workspace directly. Since #211 the workspace is the
/// REPOSITORY's (`folders.repository_id` → `repositories_in_workspaces` →
/// `workspaces`), so a folder with no repository can hold no workspace at all:
/// `set_folder_workspace` records the props and nothing else, and every scoping
/// read comes back empty.
///
/// Keyless (`remote = None`) on purpose. `upsert_repository` keys on the
/// normalised REMOTE and nulls are distinct, so each fixture gets its own row
/// instead of colliding with every other keyless one.
pub async fn give_folder_a_repository(
    pg: &crate::pg_store::PgStore,
    folder_id: &uuid::Uuid,
    name: &str,
) -> Result<uuid::Uuid, String> {
    let repository_id = pg.upsert_repository(name, None).await?;
    pg.link_folder_to_repository(folder_id, &repository_id).await?;
    Ok(repository_id)
}

/// Seed a SECOND repository into an existing workspace: a git-kind checkout folder at a
/// distinct `abs_path` (`/_test/metrics-{uniq}-b`) with its own `sensei.repositories`
/// row (repo_key `test/{uniq}-b`), wired to `workspace_id`. The multi-repo pooling test
/// uses this so a workspace spans two repositories and the `workspace_metric_daily` view
/// pools their repo-grain rows (Σnum/Σden). Returns `(folder_id2, repository_id2)`.
/// [`cleanup_metrics_fixture`] deletes the repo row (it walks every folder in the
/// workspace); pass `folder_id2` as a fixture `fid` to also clear the folder.
/// Attach an already-created test repository to a workspace via a folder.
///
/// `sensei.workspace_metrics` derives `workspace_id` by looking up the repository's
/// folder, so a repository with none yields NULL and every workspace-filtered read
/// silently returns nothing — the rows exist but are invisible. Tests that create
/// a repository inline (rather than through [`seed_bare_repository`]) need this
/// to be readable by workspace.
pub async fn link_repository_to_workspace(
    pg: &PgStore,
    repository_id: &uuid::Uuid,
    workspace_id: &uuid::Uuid,
    name: &str,
) {
    ensure_test_watch_root(pg).await;
    let abs = format!("/_test/link-{name}-{repository_id}");
    sqlx_core::query::query(
        "INSERT INTO sensei.folders(root_id, kind, name, path, abs_path, repository_id) \
         VALUES('00000000-0000-0000-0000-000000000001', 'git'::sensei.folder_kind, $1, $1, $2, $3) \
         ON CONFLICT(abs_path) DO UPDATE SET repository_id = EXCLUDED.repository_id",
    )
    .bind(name)
    .bind(&abs)
    .bind(repository_id)
    .execute(pg.pool())
    .await
    .unwrap();
    // AND THE JUNCTION, through the production primitive — see
    // `seed_workspace_folder_at`. `folder_workspaces` reads only
    // `repositories_in_workspaces`, so setting `folders.workspace_id` alone leaves the
    // view under test with nothing to find.
    pg.link_workspace_repository(workspace_id, repository_id).await.unwrap();
}

/// Put a repo-root folder in a workspace — the whole chain, in the order a scan
/// writes it.
///
/// This is what a fixture used to express by passing `Some(&workspace_id)` to
/// `upsert_folder`. That parameter is gone with the column, and the three facts
/// it used to stand for are now distinct: the folder exists, the folder has a
/// repository, and the repository belongs to a workspace. Only the last of those
/// is membership, and `link_workspace_repository` is its only writer.
pub async fn place_folder_in_workspace(
    pg: &crate::pg_store::PgStore,
    folder_id: &uuid::Uuid,
    workspace_id: &uuid::Uuid,
    name: &str,
) -> Result<(), String> {
    let repository_id = give_folder_a_repository(pg, folder_id, name).await?;
    pg.link_workspace_repository(workspace_id, &repository_id).await
}

/// Delete every `activity.task_executions` row under the given `folder_path`s. That
/// table is path-keyed with NO FK to the workspace/folder, so it never cascades and
/// must be cleared explicitly. Idempotent — safe to call at the START of a test
/// (pre-clean against a prior crashed run that leaked rows) AND at the end. A no-op
/// for an empty slice.
pub async fn purge_task_executions(pg: &PgStore, folder_paths: &[&str]) {
    if folder_paths.is_empty() {
        return;
    }
    let paths: Vec<String> = folder_paths.iter().map(|s| s.to_string()).collect();
    sqlx_core::query::query("DELETE FROM activity.task_executions WHERE folder_path = ANY($1)")
        .bind(&paths)
        .execute(pg.pool())
        .await
        .unwrap();
}

/// Read a folder's resolved `repository_id` — the repo-grain key the fixture seeded
/// onto it. Panics if the folder has none: a fixture folder always carries one after
/// [`seed_workspace_folder_at`] / [`seed_second_repository`], so a NULL means the
/// fixture is broken and should fail loud rather than silently mis-key a metric row.
/// Tests use it to pass the right `repository_id` to
/// [`PgStore::upsert_workspace_metric_repo`] when seeding rows to read back under `_v2`.
pub async fn repository_for_folder(pg: &PgStore, folder_id: &uuid::Uuid) -> uuid::Uuid {
    let (rid,): (uuid::Uuid,) =
        sqlx_core::query_as::query_as("SELECT repository_id FROM sensei.folders WHERE id = $1")
            .bind(folder_id)
            .fetch_one(pg.pool())
            .await
            .unwrap();
    rid
}

/// Put a seeded schedule row back exactly as `staging.schedules` holds it,
/// `modified_at` included.
///
/// A test that edits a seeded worker must not leave it looking like a USER edit:
/// `staging.import_schedules` refuses to overwrite a row whose `modified_at` is
/// newer than the datafile's, so a leftover test cadence would survive every
/// future `dbd deploy` with nobody able to explain why.
pub async fn restore_seeded_schedule(pg: &PgStore, name: &str) {
    sqlx_core::query::query(
        "UPDATE sensei.schedules s \
            SET enabled = g.enabled, interval_secs = g.interval_secs \
              , window_start = g.window_start, window_end = g.window_end \
              , days = g.days, modified_at = g.modified_at \
           FROM staging.schedules g \
          WHERE s.name = g.name AND s.name = $1",
    )
    .bind(name)
    .execute(pg.pool())
    .await
    .expect("a seeded schedule row must be restorable from staging");
}

/// A repository for tests that need a valid `repository_id` to hang metric rows
/// on, LINKED to `workspace_id` through a folder.
///
/// Two constraints make the link mandatory rather than optional:
///   * `repository_metrics.repository_id` is NOT NULL with an FK, so a test can
///     no longer pass a workspace id (or `None`) where a repository belongs.
///     Several did before the rename; the FK now rejects it.
///   * `sensei.workspace_metrics` derives `workspace_id` by looking up the
///     repository's folder. A repository with NO folder yields a NULL workspace_id,
///     so any read filtered by workspace finds nothing — the row exists but is
///     invisible, which is the most confusing possible test failure.
///
/// Keyed on `uniq` so parallel tests cannot collide on `repo_key`/`abs_path`, and
/// upserting so a re-run is idempotent.
pub async fn seed_bare_repository(
    pg: &PgStore,
    workspace_id: &uuid::Uuid,
    uniq: &uuid::Uuid,
) -> uuid::Uuid {
    ensure_test_watch_root(pg).await;
    let (rid,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO sensei.repositories(repo_key, name) VALUES($1, $2) \
         ON CONFLICT(repo_key) DO UPDATE SET name = EXCLUDED.name RETURNING id",
    )
    .bind(format!("test/bare-{uniq}"))
    .bind(format!("bare-{uniq}"))
    .fetch_one(pg.pool())
    .await
    .unwrap();
    sqlx_core::query::query(
        "INSERT INTO sensei.folders(root_id, kind, name, path, abs_path, repository_id) \
         VALUES('00000000-0000-0000-0000-000000000001', 'git'::sensei.folder_kind, $1, $1, $2, $3) \
         ON CONFLICT(abs_path) DO UPDATE SET repository_id = EXCLUDED.repository_id",
    )
    .bind(format!("bare-{uniq}"))
    .bind(format!("/_test/bare-{uniq}"))
    .bind(rid)
    .execute(pg.pool())
    .await
    .unwrap();
    // AND THE JUNCTION, through the production primitive — see
    // `seed_workspace_folder_at`. `folder_workspaces` reads only
    // `repositories_in_workspaces`, so setting `folders.workspace_id` alone leaves the
    // view under test with nothing to find.
    pg.link_workspace_repository(workspace_id, &rid).await.unwrap();
    rid
}

/// The barrier half on its own, for fixtures that write nodes by raw SQL.
///
/// Resolves against the folder the caller names. A path that belongs to a
/// DESCENDANT folder is recorded against the caller's folder here, which is
/// fine for a fixture: `file_id_for` anchors on the absolute path, so the node
/// finds it either way.
pub async fn seed_file(
    pg: &crate::pg_store::PgStore,
    folder_id: &uuid::Uuid,
    file_path: &str,
) -> Result<uuid::Uuid, String> {
    pg.upsert_file_row(
        &crate::pg_store::FileFingerprint { folder_id, file_path, mtime: 1, content_hash: "seed" },
        None,
    )
    .await
}

/// Create a workspace + a folder wired to it under the fixed `/_test` watch root
/// (the same root-id convention the pg_store tests use). Returns
/// `(workspace_id, folder_id)`. `uniq` keeps `abs_path` collision-free across tests.
pub async fn seed_metrics_workspace_folder(
    pg: &PgStore,
    uniq: &uuid::Uuid,
) -> (uuid::Uuid, uuid::Uuid) {
    seed_workspace_folder_at(pg, uniq, &format!("/_test/metrics-{uniq}")).await
}

/// Write a node the way production does: the FILE ROW FIRST, then the node.
///
/// Stage 3's barrier creates every `files` row before any parse task exists
/// (R14), so in production a node always names a file that is already tracked
/// and `upsert_node` can FAIL CLOSED on a miss (R13, 06 S6). A fixture that
/// writes a node without its file is not modelling production — it is
/// modelling the state R13 exists to make impossible.
///
/// This exists so ~90 fixtures model the barrier in one place rather than each
/// remembering to. `upsert_file_row` is idempotent, so repeated calls for the
/// same path are free.
// Mirrors `upsert_node`'s column list on purpose, so a fixture reads the same
// as the call it stands in for. 161 call sites; the arguments are the columns.
#[allow(clippy::too_many_arguments)]
pub async fn seed_node(
    pg: &crate::pg_store::PgStore,
    folder_id: &uuid::Uuid,
    kind: &str,
    name: &str,
    file_path: &str,
    parent_id: Option<&uuid::Uuid>,
    signature: Option<&str>,
    line_start: Option<i32>,
    line_end: Option<i32>,
) -> Result<uuid::Uuid, String> {
    seed_file(pg, folder_id, file_path).await?;
    pg.upsert_node(&NodeRow {
        folder_id,
        kind,
        name,
        file_path,
        parent_id,
        signature,
        line_start,
        line_end,
        is_exported: false,
    })
    .await
}

/// Register a repo-root folder the way a SCAN does: the folder, its
/// `repositories` row, and the link between them.
///
/// Same shape, and same reason, as [`seed_node`]'s file barrier: ~30 fixtures
/// were each forgetting the same prerequisite, so it lives in one place.
pub async fn seed_repo_folder(
    pg: &crate::pg_store::PgStore,
    root_id: &uuid::Uuid,
    name: &str,
    abs_path: &str,
) -> Result<uuid::Uuid, String> {
    let folder_id = pg.upsert_repo(root_id, name, abs_path).await?;
    give_folder_a_repository(pg, &folder_id, name).await?;
    Ok(folder_id)
}

pub async fn seed_second_repository(
    pg: &PgStore,
    workspace_id: &uuid::Uuid,
    uniq: &uuid::Uuid,
) -> (uuid::Uuid, uuid::Uuid) {
    ensure_test_watch_root(pg).await;
    let name = format!("metrics-{uniq}-b");
    let abs_path = format!("/_test/metrics-{uniq}-b");
    let (fid,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO sensei.folders(root_id, kind, name, path, abs_path) \
         VALUES('00000000-0000-0000-0000-000000000001', 'git'::sensei.folder_kind, $1, $1, $2) \
         ON CONFLICT(abs_path) DO UPDATE SET name = EXCLUDED.name RETURNING id",
    )
    .bind(&name)
    .bind(&abs_path)
    .fetch_one(pg.pool())
    .await
    .unwrap();
    let (rid,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO sensei.repositories(repo_key, name) VALUES($1, $2) \
         ON CONFLICT(repo_key) DO UPDATE SET name = EXCLUDED.name RETURNING id",
    )
    .bind(format!("test/{uniq}-b"))
    .bind(&name)
    .fetch_one(pg.pool())
    .await
    .unwrap();
    sqlx_core::query::query("UPDATE sensei.folders SET repository_id = $2 WHERE id = $1")
        .bind(fid)
        .bind(rid)
        .execute(pg.pool())
        .await
        .unwrap();
    // AND THE JUNCTION, through the production primitive. Since #210 membership
    // lives in `sensei.repositories_in_workspaces`, and `folder_workspaces` — which
    // every migrated view resolves through — reads ONLY that. A fixture that
    // sets `folders.workspace_id` alone models a state production can no longer
    // produce, so the view under test reads nothing and the test asserts
    // against an empty set it mistakes for a real one.
    pg.link_workspace_repository(workspace_id, &rid).await.unwrap();
    (fid, rid)
}

/// Create a workspace + a git-kind folder wired to it at an EXPLICIT `abs_path`
/// under the fixed `/_test` watch root. The generalized core of
/// [`seed_metrics_workspace_folder`] (which passes the synthetic `/_test/metrics-*`
/// path): churn's git tests pass a REAL temp-repo path so `workspace_root_path`
/// (the git churn source resolves the repo through it) points at an on-disk repo.
/// Also seeds a canonical `sensei.repositories` row (repo_key `test/{uniq}`) and
/// points `folders.repository_id` at it — every metric-fixture folder resolves to a
/// repository, the repo-grain metric key. Returns `(workspace_id, folder_id)`.
pub async fn seed_workspace_folder_at(
    pg: &PgStore,
    uniq: &uuid::Uuid,
    abs_path: &str,
) -> (uuid::Uuid, uuid::Uuid) {
    let pid = pg.create_workspace(&format!("_test:metrics:{uniq}"), None, None).await.unwrap();
    ensure_test_watch_root(pg).await;
    let name = format!("metrics-{uniq}");
    let (fid,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO sensei.folders(root_id, kind, name, path, abs_path) \
         VALUES('00000000-0000-0000-0000-000000000001', 'git'::sensei.folder_kind, $1, $1, $2) \
         ON CONFLICT(abs_path) DO UPDATE SET name = EXCLUDED.name RETURNING id",
    )
    .bind(&name)
    .bind(abs_path)
    .fetch_one(pg.pool())
    .await
    .unwrap();
    // Repo-grain: resolve the fixture folder to a canonical repository (the metric
    // grain under `_v2`). Seed a local-only repo keyed on the collision-free
    // `test/{uniq}` and point `folders.repository_id` at it, so compute writes carry a
    // real `repository_id` (I-A) and read-backs pool per repository.
    // `cleanup_metrics_fixture` deletes these rows so the unique `repo_key` can't
    // collide across runs.
    let (rid,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO sensei.repositories(repo_key, name) VALUES($1, $2) \
         ON CONFLICT(repo_key) DO UPDATE SET name = EXCLUDED.name RETURNING id",
    )
    .bind(format!("test/{uniq}"))
    .bind(&name)
    .fetch_one(pg.pool())
    .await
    .unwrap();
    sqlx_core::query::query("UPDATE sensei.folders SET repository_id = $2 WHERE id = $1")
        .bind(fid)
        .bind(rid)
        .execute(pg.pool())
        .await
        .unwrap();
    // AND THE JUNCTION, through the production primitive. Since #210 membership
    // lives in `sensei.repositories_in_workspaces`, and `folder_workspaces` — which
    // every migrated view resolves through — reads ONLY that. A fixture that
    // sets `folders.workspace_id` alone models a state production can no longer
    // produce, so the view under test reads nothing and the test asserts
    // against an empty set it mistakes for a real one.
    pg.link_workspace_repository(&pid, &rid).await.unwrap();
    (pid, fid)
}

/// A throwaway `sensei.schedules` name for a test that needs a row of its own
/// rather than an edit to a seeded worker.
///
/// The prefix is load-bearing. `every_schedule_row_names_a_real_worker` scans
/// the whole table and asserts every name is a worker in `SCHEDULABLE`, so a row
/// belonging to a concurrently-running test fails it — permanently, if that test
/// panicked before its cleanup. The prefix is how the scan tells "another test
/// is mid-flight" from "a row that schedules nobody"; no worker may use it,
/// which that test asserts.
pub fn test_schedule_name() -> String {
    format!("{TEST_SCHEDULE_PREFIX}sched:{}", uuid::Uuid::new_v4())
}

/// A tracker row for these tests (the shape `pg_store::trackers` tests insert).
pub async fn test_tracker(pg: &PgStore) -> uuid::Uuid {
    let w = pg
        .create_workspace(&format!("_test:history:{}", uuid::Uuid::new_v4()), None, None)
        .await
        .unwrap();
    let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO sensei.trackers (workspace_id, kind, base_url, account, external_scope, board_ref, secret_service)
         VALUES ($1, 'jira', $2, 'dev@example.com', 'AUTH', '42', $3) RETURNING id",
    )
    .bind(w)
    .bind(format!("https://h{}.atlassian.net", uuid::Uuid::new_v4().simple()))
    .bind(format!("svc-{}", uuid::Uuid::new_v4()))
    .fetch_one(pg.pool())
    .await
    .unwrap();
    id
}

/// Sprint 100 (closed): A committed and done, B added and carried into 101.
/// Sprint 101 (closed): C and D committed, C done; B added, not done.
/// Sprint 102 is in the future. Points: A 3, C 5, B and D none.
pub async fn seed_sprint_replay(pg: &PgStore) -> uuid::Uuid {
    let t = test_tracker(pg).await;
    for sql in [
        "UPDATE sensei.trackers SET estimation_field = 'customfield_10016',
                points_field = 'customfield_10016', terms_at = now() WHERE id = $1",
        "INSERT INTO sensei.tracker_statuses (tracker_id, status_id, name, category)
         VALUES ($1, '1', 'To Do', 'new'), ($1, '3', 'Done', 'done')",
        "INSERT INTO sensei.sprints (tracker_id, external_id, seq, name, state, start_at, end_at, complete_at)
         VALUES ($1, '100', 100, 'S100', 'closed', '2026-09-01Z', '2026-09-15Z', '2026-09-15Z'),
                ($1, '101', 101, 'S101', 'closed', '2026-09-15Z', '2026-09-29Z', '2026-09-29Z'),
                ($1, '102', 102, 'S102', 'future', NULL, NULL, NULL)",
        "INSERT INTO sensei.tracker_tasks (tracker_id, external_id, key, issue_created_at, status_category, points)
         VALUES ($1, '1', 'A', '2026-08-01Z', 'done', 3), ($1, '2', 'B', '2026-08-01Z', 'new', NULL),
                ($1, '3', 'C', '2026-08-01Z', 'done', 5), ($1, '4', 'D', '2026-08-01Z', 'new', NULL)",
        "UPDATE sensei.tracker_tasks SET issue_updated_at = '2026-10-01Z', history_through = '2026-10-01Z'
          WHERE tracker_id = $1",
        "INSERT INTO sensei.tracker_task_sprints (task_id, sprint_id)
         SELECT t.id, s.id FROM sensei.tracker_tasks t JOIN sensei.sprints s ON s.tracker_id = t.tracker_id
          WHERE t.tracker_id = $1 AND (t.key, s.external_id) IN
                (('A', '100'), ('B', '100'), ('B', '101'), ('C', '101'), ('D', '101'))",
        "INSERT INTO sensei.tracker_task_changes (task_id, change_id, field, at, from_value, to_value)
         SELECT t.id, c.id, c.field::sensei.tracked_change_field, c.at::timestamptz, c.f, c.v
           FROM sensei.tracker_tasks t JOIN (VALUES
                ('A', 'a1', 'status', '2026-09-10Z', '1', '3'),
                ('B', 'b1', 'sprint', '2026-09-05Z', NULL, '100'),
                ('B', 'b2', 'sprint', '2026-09-15T12:00Z', '100', '100,101'),
                ('C', 'c1', 'status', '2026-09-20Z', '1', '3')) c(key, id, field, at, f, v)
             ON c.key = t.key
          WHERE t.tracker_id = $1",
    ] {
        exec(pg, sql, t).await;
    }
    t
}

/// Run `sql` with `id` bound as its one parameter, or fail the test naming it.
pub async fn exec(pg: &PgStore, sql: &str, id: uuid::Uuid) {
    sqlx_core::query::query(sql)
        .bind(id)
        .execute(pg.pool())
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// Generate a unique key prefix for test isolation.
pub fn tkey(test: &str, key: &str) -> String {
    format!("_test:{}:{}", test, key)
}

/// Create a unique test folder for FK tests. Uses suffix for isolation.
///
/// CARRIES A REPOSITORY, because every folder does. Since da504332 a folder
/// inherits `repository_id` from its anchor at write time — measured 13,722 of
/// 13,722 on the live DB — so a folder without one is a state production can no
/// longer produce. Modelling it here is not a harmless simplification: it is
/// what let `version_conflicts_view_flags_multi_version_pins_and_excludes_local`
/// keep asserting on a view that, resolved through `folder_workspaces`, could
/// never have matched its fixture.
///
/// The repository is keyed on `suffix`, so the same suffix returns the same
/// repository exactly as it returns the same folder.
pub async fn create_test_folder(s: &PgStore, suffix: &str) -> uuid::Uuid {
    use sqlx_core::query_as::query_as;
    s.execute_raw(
            "INSERT INTO sensei.folders_to_watch(id, path, name, status) VALUES('00000000-0000-0000-0000-000000000001', '/_test', '_test', 'watching'::sensei.watch_status) ON CONFLICT DO NOTHING"
        ).await.unwrap();
    let abs_path = format!("/_test/{}", suffix);
    let (rid,): (uuid::Uuid,) = query_as(
        "INSERT INTO sensei.repositories(repo_key, name) VALUES($1, $2) \
         ON CONFLICT(repo_key) DO UPDATE SET name = EXCLUDED.name RETURNING id",
    )
    .bind(format!("test/{suffix}"))
    .bind(suffix)
    .fetch_one(s.pool())
    .await
    .unwrap();
    let row: (uuid::Uuid,) = query_as(
            "INSERT INTO sensei.folders(root_id, kind, name, path, abs_path, repository_id) VALUES('00000000-0000-0000-0000-000000000001', 'git'::sensei.folder_kind, $1, $1, $2, $3) ON CONFLICT(abs_path) DO UPDATE SET name = EXCLUDED.name, repository_id = EXCLUDED.repository_id RETURNING id"
        ).bind(suffix).bind(&abs_path).bind(rid).fetch_one(s.pool()).await.unwrap();
    row.0
}

/// A folder with NO repository — the state [`create_test_folder`] deliberately
/// cannot produce.
///
/// `folders.repository_id` is NULLABLE and the production writer guards for it
/// (`WHERE f.repository_id IS NOT NULL`): a folder whose anchor has no
/// repository inherits none. So the unattributed bucket stays representable
/// even though it is currently empty on the live DB, and the views' honest-NULL
/// behaviour over it is a real property that needs a fixture to assert on.
///
/// Use this ONLY to test that behaviour. Everything else wants the default,
/// which carries a repository exactly as every live folder does.
pub async fn create_test_folder_unattributed(s: &PgStore, suffix: &str) -> uuid::Uuid {
    use sqlx_core::query_as::query_as;
    s.execute_raw(
            "INSERT INTO sensei.folders_to_watch(id, path, name, status) VALUES('00000000-0000-0000-0000-000000000001', '/_test', '_test', 'watching'::sensei.watch_status) ON CONFLICT DO NOTHING"
        ).await.unwrap();
    let abs_path = format!("/_test/{}", suffix);
    let row: (uuid::Uuid,) = query_as(
            "INSERT INTO sensei.folders(root_id, kind, name, path, abs_path) VALUES('00000000-0000-0000-0000-000000000001', 'git'::sensei.folder_kind, $1, $1, $2) ON CONFLICT(abs_path) DO UPDATE SET name = EXCLUDED.name, repository_id = NULL RETURNING id"
        ).bind(suffix).bind(&abs_path).fetch_one(s.pool()).await.unwrap();
    row.0
}

/// A repo folder with explicit identity — the merged-workspace fixture shape
/// [`create_test_folder`] cannot produce (it derives name, path AND repository
/// from one suffix, so two folders can neither share a name nor a repository).
/// Returns (folder_id, repository_id). `kind` is a `folder_kind` value.
pub async fn create_test_repo_folder(
    s: &PgStore,
    name: &str,
    abs_path: &str,
    repo_key: &str,
    kind: &str,
) -> (uuid::Uuid, uuid::Uuid) {
    use sqlx_core::query_as::query_as;
    s.execute_raw(
            "INSERT INTO sensei.folders_to_watch(id, path, name, status) VALUES('00000000-0000-0000-0000-000000000001', '/_test', '_test', 'watching'::sensei.watch_status) ON CONFLICT DO NOTHING"
        ).await.unwrap();
    let (rid,): (uuid::Uuid,) = query_as(
        "INSERT INTO sensei.repositories(repo_key, name) VALUES($1, $2) \
         ON CONFLICT(repo_key) DO UPDATE SET name = EXCLUDED.name RETURNING id",
    )
    .bind(repo_key)
    .bind(name)
    .fetch_one(s.pool())
    .await
    .unwrap();
    let rel = abs_path.strip_prefix("/_test/").unwrap_or(abs_path);
    let (fid,): (uuid::Uuid,) = query_as(
            "INSERT INTO sensei.folders(root_id, kind, name, path, abs_path, repository_id) VALUES('00000000-0000-0000-0000-000000000001', $1::sensei.folder_kind, $2, $3, $4, $5) ON CONFLICT(abs_path) DO UPDATE SET name = EXCLUDED.name, repository_id = EXCLUDED.repository_id RETURNING id"
        ).bind(kind).bind(name).bind(rel).bind(abs_path).bind(rid).fetch_one(s.pool()).await.unwrap();
    (fid, rid)
}

/// Create a unique (workspace, folder) pair for FK tests that need both,
/// wiring the folder to the workspace. Used by the pattern tests since
/// detected_patterns is workspace-scoped (#82) and needs a non-null
/// workspace_id, while `list_patterns_by_folder` still keys on folder.
///
/// Goes through `set_folder_workspace`, the production API, so the membership
/// reaches `repositories_in_workspaces` as well as `folders.workspace_id`. A raw
/// `UPDATE … SET workspace_id` writes only the half that `folder_workspaces` does
/// not read.
pub async fn create_test_workspace_and_folder(
    s: &PgStore,
    suffix: &str,
) -> (uuid::Uuid, uuid::Uuid) {
    let pid = s.create_workspace(&format!("_test:{}", suffix), None, None).await.unwrap();
    let fid = create_test_folder(s, suffix).await;
    s.set_folder_workspace(&fid, &pid, "root", None).await.unwrap();
    (pid, fid)
}

/// The S5 board (sprints 100, 101 closed, 102 future; tickets A-D, B in 100 and 101),
/// connected and synced, with sprint 99 removed and ticket E removed.
pub async fn board(pg: &PgStore) -> uuid::Uuid {
    let t = crate::pg_store::test_support::seed_sprint_replay(pg).await;
    for sql in [
        "UPDATE sensei.trackers SET last_success_at = now(), params = '{\"board_name\": \"AUTH Scrum\"}' WHERE id = $1",
        "INSERT INTO sensei.sprints (tracker_id, external_id, seq, name, state, removed_at)
         VALUES ($1, '99', 99, 'S99', 'closed', now())",
        "INSERT INTO sensei.tracker_tasks (tracker_id, external_id, key, summary, removed_at)
         VALUES ($1, '5', 'E', 'gone', now())",
        "UPDATE sensei.tracker_tasks SET summary = 'Login' WHERE tracker_id = $1 AND key = 'A'",
    ] {
        exec(pg, sql, t).await;
    }
    t
}

pub static LINEAGE_TEST_ID: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(2_000_000_000);

pub async fn insert_tracker(
    pg: &PgStore,
    workspace_id: uuid::Uuid,
    base_url: &str,
    board_ref: &str,
    secret_service: &str,
) -> Result<uuid::Uuid, String> {
    sqlx_core::query_as::query_as::<_, (uuid::Uuid,)>(
        "INSERT INTO sensei.trackers
             (workspace_id, kind, base_url, account, external_scope, board_ref, secret_service)
         VALUES ($1, 'jira', $2, 'dev@example.com', 'AUTH', $3, $4)
         RETURNING id",
    )
    .bind(workspace_id)
    .bind(base_url)
    .bind(board_ref)
    .bind(secret_service)
    .fetch_one(pg.pool())
    .await
    .map(|(id,)| id)
    .map_err(|e| e.to_string())
}
