//! Doc-drift scan — populate `inference.drift_items` from the analyzer.
//!
//! Reuses [`PgStore::scan_workspace_doc_drift`](sensei_store::pg_store::PgStore::scan_workspace_doc_drift)
//! — the same writer the manual `POST /api/workspaces/{id}/drift/scan` endpoint
//! calls — so drift populates on its own as workspaces become due, instead of
//! only when a user clicks scan. `task.path` carries the workspace id (UUID
//! string), exactly like `AnalyzeWorkspace`.

use super::super::Task;
use super::super::executor::TaskContext;

/// Handler for `TaskKind::ScanDocDrift`: scan the workspace's doc nodes for
/// backtick identifier mentions that no longer resolve to a live code node,
/// writing `broken` rows and resolving any that the code caught up to. The
/// scan itself (dedup + resolve-in-place) lives in `scan_workspace_doc_drift`;
/// this handler is the thin task-side wrapper. Returns the count of
/// newly-broken references.
pub async fn scan_doc_drift(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    let workspace_id = task.workspace_id()?;
    let summary = ctx
        .pg()
        .scan_workspace_doc_drift(&workspace_id)
        .await
        .map_err(|e| format!("scan_workspace_doc_drift failed: {e}"))?;
    let field = |k: &str| summary.get(k).and_then(serde_json::Value::as_i64).unwrap_or(0);
    let (scanned, new_broken, resolved) =
        (field("scannedDocs"), field("newBroken"), field("resolved"));
    tracing::info!(
        workspace = %workspace_id, scanned_docs = scanned, new_broken, resolved,
        "scan_doc_drift: {workspace_id} — scanned {scanned} docs, {new_broken} new broken, {resolved} resolved"
    );
    Ok(new_broken as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::tasks::TaskKind;

    use crate::tasks::test_support::make_ctx;

    #[tokio::test]
    async fn rejects_bad_workspace_id_payload() {
        let ctx = make_ctx().await;
        // A non-UUID payload is a bug, not empty work — fail loudly (parse guard).
        let bad = Task::new(TaskKind::ScanDocDrift, "", "not-a-uuid");
        let err = scan_doc_drift(&ctx, &bad).await.unwrap_err();
        assert!(err.contains("expected a workspace id"), "got: {err}");
        // An empty payload is likewise rejected rather than scanning nothing.
        let empty = Task::new(TaskKind::ScanDocDrift, "", "");
        assert!(scan_doc_drift(&ctx, &empty).await.is_err());
    }

    #[tokio::test]
    async fn flags_broken_only_after_a_real_symbol_is_removed_then_resolves() {
        // Symbol-history semantics: a doc mention is drift ONLY when it names
        // something that WAS a real symbol and is now gone — not merely "absent
        // from the graph" (that over-fired on enum variants / camelCase fields /
        // tool strings). So: resolvable → not drift; removed → drift; re-added →
        // resolved. The scan reads the doc off disk via the folder abs_path.
        let ctx = make_ctx().await;
        let pg = ctx.pg();

        let sym = format!("drift_probe_{}", uuid::Uuid::new_v4().simple());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            format!("The `{sym}` helper is the entry point."),
        )
        .unwrap();
        let abs = dir.path().to_string_lossy().to_string();

        let pid = pg
            .create_workspace(&format!("_test:drift-{}", uuid::Uuid::new_v4()), None, None)
            .await
            .unwrap();
        let root = pg
            .add_watch_root(
                &format!("/_test/drift-root-{}", uuid::Uuid::new_v4()),
                "t",
                &serde_json::json!([]),
            )
            .await
            .unwrap();
        let fid =
            sensei_store::pg_store::test_support::seed_repo_folder(pg, &root, "drift-repo", &abs)
                .await
                .unwrap();
        pg.set_folder_workspace(&fid, &pid, "primary", None).await.unwrap();
        // Stage 3's barrier (R14) first: `nodes.file_id` is a foreign key into
        // `sensei.files` (R13), so the file a doc node names has to be tracked
        // before the node can be written. The scan does this; a fixture calling
        // the writer directly has to do it too.
        {
            use sensei_store::pg_store::graph_seed::SeedGraph;
            for f in ["README.md", "src/events.rs"] {
                pg.seed_only_file(&fid, f).await.unwrap();
            }
        }
        pg.merge_doc(&fid, "README", "README.md").await.unwrap();

        let task = Task::new(TaskKind::ScanDocDrift, "", &pid.to_string());
        let broken = |pid| async move {
            let n: (i64,) = sqlx_core::query_as::query_as(
                "SELECT count(*) FROM inference.drift_items di
                   JOIN sensei.folder_workspaces fp ON fp.folder_id = di.folder_id
                  WHERE fp.workspace_id = $1 AND di.status = 'broken' AND di.resolved_at IS NULL",
            )
            .bind(pid)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            n.0
        };

        // 1. The symbol EXISTS as code ⇒ the mention resolves ⇒ not drift. This
        //    scan also records `sym` into the symbol-name history.
        pg.upsert_node(&sensei_store::pg_store::NodeRow {
            folder_id: &fid,
            kind: "function",
            name: &sym,
            file_path: "src/events.rs",
            parent_id: None,
            signature: Some("fn process_event()"),
            line_start: Some(1),
            line_end: Some(9),
            is_exported: false,
        })
        .await
        .unwrap();
        assert_eq!(
            scan_doc_drift(&ctx, &task).await.unwrap(),
            0,
            "a resolvable mention is not drift"
        );
        assert_eq!(broken(pid).await, 0);

        // 2. Remove the symbol ⇒ the doc now references something that WAS real
        //    and is gone ⇒ one broken row.
        sqlx_core::query::query(
            "DELETE FROM sensei.nodes WHERE folder_id = $1 AND kind = 'function' AND name = $2",
        )
        .bind(fid)
        .bind(&sym)
        .execute(pg.pool())
        .await
        .unwrap();
        assert_eq!(
            scan_doc_drift(&ctx, &task).await.unwrap(),
            1,
            "removed-symbol mention ⇒ one broken row"
        );
        assert_eq!(broken(pid).await, 1);

        // 3. Idempotent: re-scan adds no duplicate.
        assert_eq!(scan_doc_drift(&ctx, &task).await.unwrap(), 0, "no new broken on re-scan");
        let total: (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM inference.drift_items di
               JOIN sensei.folder_workspaces fp ON fp.folder_id = di.folder_id
              WHERE fp.workspace_id = $1",
        )
        .bind(pid)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(total.0, 1, "dedup — still a single row");

        // 4. Add the code back ⇒ the mention resolves in place.
        pg.upsert_node(&sensei_store::pg_store::NodeRow {
            folder_id: &fid,
            kind: "function",
            name: &sym,
            file_path: "src/events.rs",
            parent_id: None,
            signature: Some("fn process_event()"),
            line_start: Some(1),
            line_end: Some(9),
            is_exported: false,
        })
        .await
        .unwrap();
        assert_eq!(scan_doc_drift(&ctx, &task).await.unwrap(), 0, "nothing newly broken");
        assert_eq!(broken(pid).await, 0, "the previously-broken row is no longer open");
        let resolved: (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM inference.drift_items di
               JOIN sensei.folder_workspaces fp ON fp.folder_id = di.folder_id
              WHERE fp.workspace_id = $1 AND di.status = 'current' AND di.resolved_at IS NOT NULL",
        )
        .bind(pid)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(resolved.0, 1, "the drift row resolved once the code node exists again");

        // cleanup — drift_items FK doc/code nodes, so delete them before nodes.
        let pool = pg.pool();
        sqlx_core::query::query("DELETE FROM inference.drift_items WHERE folder_id = $1")
            .bind(fid)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM sensei.nodes WHERE folder_id = $1")
            .bind(fid)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM sensei.symbol_names WHERE name = $1")
            .bind(&sym)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM sensei.folders WHERE root_id = $1")
            .bind(root)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM sensei.folders_to_watch WHERE id = $1")
            .bind(root)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
            .bind(pid)
            .execute(pool)
            .await
            .ok();
    }
    #[tokio::test]
    async fn section_level_drift_attributes_to_the_section_node() {
        // M4 (sensei-core#102): drift is scanned at section granularity —
        // a broken mention inside "## Setup" lands on the SECTION node,
        // carrying expected (section identity) and actual (mention)
        // signatures, and no duplicate file-level row for the same mention.
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        use sensei_store::pg_store::graph_seed::SeedGraph;
        let sym = format!("section_probe_{}", uuid::Uuid::new_v4().simple());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("GUIDE.md"),
            format!("# Guide\n\nIntro mentions `{sym}` here.\n\n## Setup\n\nThen run `{sym}` to begin.\n"),
        )
        .unwrap();
        let abs = dir.path().to_string_lossy().to_string();
        let pid = pg
            .create_workspace(&format!("_test:drift-sec-{}", uuid::Uuid::new_v4()), None, None)
            .await
            .unwrap();
        let root = pg
            .add_watch_root(
                &format!("/_test/drift-sec-root-{}", uuid::Uuid::new_v4()),
                "t",
                &serde_json::json!([]),
            )
            .await
            .unwrap();
        let fid = sensei_store::pg_store::test_support::seed_repo_folder(
            pg,
            &root,
            "drift-sec-repo",
            &abs,
        )
        .await
        .unwrap();
        pg.set_folder_workspace(&fid, &pid, "primary", None).await.unwrap();
        pg.seed_only_file(&fid, "GUIDE.md").await.unwrap();
        pg.seed_only_file(&fid, "src/lib.rs").await.unwrap();
        pg.merge_doc(&fid, "Guide", "GUIDE.md").await.unwrap();
        // Seed symbol history (was real) but no live code node ⇒ broken.
        pg.upsert_node(&sensei_store::pg_store::NodeRow {
            folder_id: &fid,
            kind: "function",
            name: &sym,
            file_path: "src/lib.rs",
            parent_id: None,
            signature: Some("fn section_probe()"),
            line_start: Some(1),
            line_end: Some(3),
            is_exported: false,
        })
        .await
        .unwrap();
        // The section node for "## Setup" (line 5, slug name) — as the
        // markdown indexer mints it.
        let section_id = pg
            .upsert_node(&sensei_store::pg_store::NodeRow {
                folder_id: &fid,
                kind: "section",
                name: "setup",
                file_path: "GUIDE.md",
                parent_id: None,
                signature: Some("Guide > Setup"),
                line_start: Some(5),
                line_end: Some(7),
                is_exported: false,
            })
            .await
            .unwrap();
        let task = Task::new(TaskKind::ScanDocDrift, "", &pid.to_string());
        // First scan with the symbol live: records it into symbol history
        // (and finds nothing broken).
        assert_eq!(scan_doc_drift(&ctx, &task).await.unwrap(), 0);
        sqlx_core::query::query(
            "DELETE FROM sensei.nodes WHERE folder_id = $1 AND kind = 'function'",
        )
        .bind(fid)
        .execute(pg.pool())
        .await
        .unwrap();

        let newly = scan_doc_drift(&ctx, &task).await.unwrap();
        assert!(newly >= 1, "the section mention is broken");

        let rows: Vec<(uuid::Uuid, Option<String>, Option<String>)> =
            sqlx_core::query_as::query_as(
                "SELECT di.doc_node_id, di.expected_signature, di.actual_signature
               FROM inference.drift_items di
              WHERE di.folder_id = $1 AND di.status = 'broken' AND di.resolved_at IS NULL",
            )
            .bind(fid)
            .fetch_all(pg.pool())
            .await
            .unwrap();
        assert!(
            rows.iter().any(|(doc, exp, act)| *doc == section_id
                && exp.as_deref().is_some_and(|s| s.contains("Setup"))
                && act.as_deref() == Some(sym.as_str())),
            "section-attributed row with expected+actual signatures: {rows:?}"
        );
        assert_eq!(
            rows.iter().filter(|(doc, _, _)| *doc != section_id).count(),
            1,
            "exactly one file-level row (the intro mention), no duplicate for the section mention: {rows:?}"
        );

        // Cleanup.
        let pool = pg.pool();
        for q in [
            "DELETE FROM inference.drift_items WHERE folder_id = $1",
            "DELETE FROM sensei.nodes WHERE folder_id = $1",
            "DELETE FROM sensei.symbol_names WHERE name = $1",
            "DELETE FROM sensei.folders WHERE root_id = $1",
            "DELETE FROM sensei.folders_to_watch WHERE id = $1",
            "DELETE FROM sensei.workspaces WHERE id = $1",
        ] {
            let mut query = sqlx_core::query::query(q).bind(fid);
            if q.contains("symbol_names") {
                query = sqlx_core::query::query(q).bind(&sym);
            } else if q.contains("root_id") || q.contains("folders_to_watch") {
                query = sqlx_core::query::query(q).bind(root);
            } else if q.contains("workspaces") {
                query = sqlx_core::query::query(q).bind(pid);
            }
            let _ = query.execute(pool).await;
        }
    }
}
