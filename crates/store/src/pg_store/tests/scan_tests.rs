use super::*;

// ── Scan exclusions (per watch root) ──────────────────────────────

#[tokio::test]
async fn root_exclusion_prefixes_resolves_relative_entries_against_root() {
    let s = pg_store().await;
    let uniq = uuid::Uuid::new_v4();
    let root = format!("/_test/exroot/{uniq}");
    let id =
        s.add_watch_root(&root, "ex", &serde_json::json!(["Code", "archive/old"])).await.unwrap();
    let mut prefixes = s.root_exclusion_prefixes(&root).await.unwrap();
    prefixes.sort();
    assert_eq!(prefixes, vec![format!("{root}/Code"), format!("{root}/archive/old")]);
    // get_watch_root round-trips the raw relative list.
    let (path, ex) = s.get_watch_root(&id).await.unwrap().unwrap();
    assert_eq!(path, root);
    assert!(ex.contains(&"Code".to_string()));
    s.remove_watch_root(&id).await.ok();
}

#[tokio::test]
async fn prune_under_prefix_deletes_subtree_keeps_siblings() {
    // Exclusion prune: every folder at or under the prefix is deleted; a
    // sibling that only shares the prefix string is kept (boundary-safe).
    let s = pg_store().await;
    let uniq = uuid::Uuid::new_v4();
    let root_path = format!("/_test/prune_prefix/{uniq}");
    let root_id =
        s.add_watch_root(&root_path, "prune_prefix_root", &serde_json::json!([])).await.unwrap();

    let code = format!("{root_path}/Code");
    let inside = format!("{code}/archive/repo");
    let sibling = format!("{root_path}/Coder"); // shares the "Code" prefix string
    let code_fid = s.upsert_repo_kind(&root_id, "git", "Code", &code).await.unwrap();
    s.upsert_repo_kind(&root_id, "git", "repo", &inside).await.unwrap();
    let sib_fid = s.upsert_repo_kind(&root_id, "git", "Coder", &sibling).await.unwrap();

    let deleted = s.prune_under_prefix(&code).await.unwrap();
    assert_eq!(deleted, 2, "the prefix folder and its descendant are deleted");

    for (fid, alive, msg) in [(code_fid, 0, "prefix folder deleted"), (sib_fid, 1, "sibling kept")]
    {
        let (n,): (i64,) =
            sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.folders WHERE id=$1")
                .bind(fid)
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!(n, alive, "{msg}");
    }
    // cleanup
    s.prune_under_prefix(&root_path).await.unwrap();
}

#[tokio::test]
async fn prune_empty_workspaces_grace_protects_fresh() {
    // A just-created empty `discovery` workspace must survive a grace>0 prune —
    // its folder may still be attaching in a concurrent step. (The grace=0
    // path is deliberate/global and unsafe to exercise in the shared test DB,
    // so it's covered by the exclusion handler in production, not here.)
    let s = pg_store().await;
    let fresh = s
        .create_workspace(&format!("_test:grace-{}", uuid::Uuid::new_v4()), None, None)
        .await
        .unwrap();
    s.prune_empty_workspaces(60).await.unwrap();
    let (alive,): (i64,) =
        sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.workspaces WHERE id=$1")
            .bind(fresh)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(alive, 1, "grace protects a fresh empty workspace");
    // Direct cleanup (not a grace=0 global prune, which would hit sibling tests).
    sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id=$1")
        .bind(fresh)
        .execute(s.pool())
        .await
        .unwrap();
}

/// The files a workspace holds under a tag, by their repo-relative path — the
/// workspace's, not those of a folder that happens to share its name (which
/// missed every module folder), and not another workspace's.
#[tokio::test]
async fn files_by_tag_are_the_workspaces() {
    let s = pg_store().await;
    let (mine, theirs) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let (ws, fid) = crate::pg_store::test_support::seed_metrics_workspace_folder(&s, &mine).await;
    let (other, ofid) =
        crate::pg_store::test_support::seed_metrics_workspace_folder(&s, &theirs).await;
    for (folder, path) in [(fid, "app/src/routes/+page.svelte"), (ofid, "src/routes/+page.svelte")]
    {
        crate::pg_store::test_support::seed_file(&s, &folder, path).await.unwrap();
        sqlx_core::query::query("UPDATE sensei.files SET tags = '{route}' WHERE folder_id = $1")
            .bind(folder)
            .execute(s.pool())
            .await
            .unwrap();
    }
    let name = s.get_workspace(&ws).await.unwrap().unwrap()["name"].as_str().unwrap().to_string();
    let (files, total) = s.get_files_by_tag(&name, "route").await.unwrap();
    assert_eq!(total, 1);
    assert_eq!(
        files.iter().map(|f| f["file_path"].as_str().unwrap()).collect::<Vec<_>>(),
        ["app/src/routes/+page.svelte"]
    );
    for (w, f) in [(ws, fid), (other, ofid)] {
        crate::pg_store::test_support::cleanup_metrics_fixture(&s, &w, Some(&f), &[]).await;
    }
}

#[tokio::test]
async fn tag_files_by_framework_kind_aggregates_symbol_kinds() {
    // G5b: a FILE is tagged with the framework kinds of the symbols it holds,
    // and with its role by path (route, middleware), so `get_patterns` returns
    // real files. A file with no framework symbol stays untagged; a re-run
    // changes nothing. Files are `sensei.files` rows — the indexer writes no
    // `kind = 'file'` node, and the tags written to one were never read.
    let s = pg_store().await;
    let uniq = uuid::Uuid::new_v4();
    let root_id = s
        .add_watch_root(&format!("/_test/tag/{uniq}"), "tag_root", &serde_json::json!([]))
        .await
        .unwrap();
    let fid = s
        .upsert_repo_kind(&root_id, "git", "repo", &format!("/_test/tag/{uniq}/repo"))
        .await
        .unwrap();
    let seed = |kind: &'static str, name: &'static str, path: &'static str| {
        let s = &s;
        async move {
            crate::pg_store::test_support::seed_node(
                s, &fid, kind, name, path, None, None, None, None,
            )
            .await
            .unwrap()
        }
    };
    seed("component", "Widget", "src/Widget.svelte").await;
    seed("hook", "effect", "src/Widget.svelte").await;
    seed("function", "helper", "src/util.rs").await;
    for path in [
        "src/routes/blog/+page.svelte",
        "src/routes/api/+server.ts",
        "src/hooks.server.ts",
        "middleware.ts",
    ] {
        crate::pg_store::test_support::seed_file(&s, &fid, path).await.unwrap();
    }

    let changed = s.tag_files_by_framework_kind(&root_id).await.unwrap();
    assert_eq!(changed, 5, "the five framework files are tagged");

    let tags_of = |path: &'static str| {
        let pool = s.pool();
        async move {
            let (t,): (Vec<String>,) = sqlx_core::query_as::query_as(
                "SELECT tags FROM sensei.files WHERE folder_id = $1 AND file_path = $2",
            )
            .bind(fid)
            .bind(path)
            .fetch_one(pool)
            .await
            .unwrap();
            t
        }
    };
    assert_eq!(
        tags_of("src/Widget.svelte").await,
        ["component", "hook"],
        "its symbols' kinds, sorted"
    );
    assert!(tags_of("src/util.rs").await.is_empty(), "no framework symbol, no tag");
    assert_eq!(tags_of("src/routes/blog/+page.svelte").await, ["route"]);
    assert_eq!(tags_of("src/routes/api/+server.ts").await, ["route"]);
    assert_eq!(tags_of("src/hooks.server.ts").await, ["middleware"]);
    assert_eq!(tags_of("middleware.ts").await, ["middleware"]);

    assert_eq!(s.tag_files_by_framework_kind(&root_id).await.unwrap(), 0, "no-op on re-run");

    sqlx_core::query::query("DELETE FROM sensei.nodes WHERE folder_id = $1")
        .bind(fid)
        .execute(s.pool())
        .await
        .unwrap();
    sqlx_core::query::query("DELETE FROM sensei.files WHERE folder_id = $1")
        .bind(fid)
        .execute(s.pool())
        .await
        .unwrap();
}

#[tokio::test]
async fn folder_upsert_and_list() {
    let s = pg_store().await;
    let path = format!("/_test/folder_root_{}", uuid::Uuid::new_v4());
    let rid = s.add_watch_root(&path, "test_root", &serde_json::json!([])).await.unwrap();
    let fid = s
        .upsert_folder(&crate::pg_store::FolderRow {
            root_id: &rid,
            kind: "git",
            name: "myrepo",
            path: "myrepo",
            abs_path: &format!("{}/myrepo", path),
            parent_id: None,
            workspace_root_id: None,
        })
        .await
        .unwrap();
    let folders = s.list_folders_by_root(&rid).await.unwrap();
    assert!(folders.iter().any(|f| f["name"] == "myrepo"));
    s.delete_folder_tree(&fid).await.unwrap();
    s.remove_watch_root(&rid).await.unwrap();
}

#[tokio::test]
async fn list_pending_folders_returns_only_non_terminal_status() {
    let s = pg_store().await;
    let root_path = format!("/_test/pending_resume_{}", uuid::Uuid::new_v4().simple());
    let rid = s.add_watch_root(&root_path, "pending_root", &serde_json::json!([])).await.unwrap();

    // Seed one folder per status. Default is 'discovered'; the rest are
    // forced with an explicit UPDATE because upsert_folder has no status
    // parameter and `mark_folder_indexed` is the only writer of `indexed`.
    for (status, suffix) in [
        ("discovered", "a"),
        ("queued", "b"),
        ("indexing", "c"),
        ("indexed", "d"),
        ("failed", "e"),
        ("archived", "g"),
    ] {
        let name = format!("repo_{}", suffix);
        let abs_path = format!("{}/{}", root_path, name);
        let fid = s
            .upsert_folder(&crate::pg_store::FolderRow {
                root_id: &rid,
                kind: "git",
                name: &name,
                path: &name,
                abs_path: &abs_path,
                parent_id: None,
                workspace_root_id: None,
            })
            .await
            .unwrap();
        s.update_folder_status(&fid, status).await.unwrap();
    }

    let rows = s.list_pending_folders().await.unwrap();
    let ours: Vec<_> = rows
        .iter()
        .filter(|r| r["abs_path"].as_str().unwrap_or("").starts_with(&root_path))
        .collect();

    // Recoverable = non-terminal. `discovered`/`queued` never started;
    // `indexing`/`failed` are a scan interrupted mid-flight or errored —
    // its in-memory task was lost on restart (D6a marks `indexing` at scan
    // start), so resume MUST re-enqueue them. `indexed`/`archived` are
    // terminal and never resumed. (`deferred` was removed: v2 stores no
    // folder it does not index.)
    let statuses: std::collections::BTreeSet<&str> =
        ours.iter().map(|r| r["status"].as_str().unwrap()).collect();
    assert_eq!(
        statuses,
        std::collections::BTreeSet::from(["discovered", "queued", "indexing", "failed"]),
        "expected discovered+queued+indexing+failed, got {:?}",
        statuses
    );

    // Resume needs enough info to enqueue ProcessGitFolder: id, kind, abs_path.
    for r in &ours {
        assert!(r["id"].is_string(), "row missing id: {:?}", r);
        assert!(r["kind"].is_string(), "row missing kind: {:?}", r);
        assert!(r["abs_path"].is_string(), "row missing abs_path: {:?}", r);
    }

    // cleanup — removing the watch root cascades to folders.
    s.remove_watch_root(&rid).await.unwrap();
}

#[tokio::test]
async fn update_folder_status_round_trips() {
    // D6a: the folder-status lifecycle needs a production setter — before
    // this, only `indexed` (mark_folder_indexed) and `archived` were
    // writable, so a scan could never record that it had started.
    let s = pg_store().await;
    let root_path = format!("/_test/status_{}", uuid::Uuid::new_v4().simple());
    let rid = s.add_watch_root(&root_path, "status_root", &serde_json::json!([])).await.unwrap();
    let fid = s
        .upsert_folder(&crate::pg_store::FolderRow {
            root_id: &rid,
            kind: "git",
            name: "r",
            path: "r",
            abs_path: &format!("{root_path}/r"),
            parent_id: None,
            workspace_root_id: None,
        })
        .await
        .unwrap();

    s.update_folder_status(&fid, "indexing").await.unwrap();

    let (status,): (String,) =
        sqlx_core::query_as::query_as("SELECT status::text FROM sensei.folders WHERE id = $1")
            .bind(fid)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(status, "indexing", "update_folder_status writes the enum value");

    s.remove_watch_root(&rid).await.unwrap();
}

#[tokio::test]
async fn get_folder_status_reads_back_status_and_is_none_for_missing() {
    // D6d: the fail-closed barrier reads folder status to decide whether to
    // mark `indexed`. A missing folder must be honest-`None`, never an error
    // or a fabricated status.
    let s = pg_store().await;
    let root_path = format!("/_test/getstatus_{}", uuid::Uuid::new_v4().simple());
    let rid = s.add_watch_root(&root_path, "getstatus_root", &serde_json::json!([])).await.unwrap();
    let fid = s
        .upsert_folder(&crate::pg_store::FolderRow {
            root_id: &rid,
            kind: "git",
            name: "r",
            path: "r",
            abs_path: &format!("{root_path}/r"),
            parent_id: None,
            workspace_root_id: None,
        })
        .await
        .unwrap();

    s.update_folder_status(&fid, "failed").await.unwrap();
    assert_eq!(
        s.get_folder_status(&fid).await.unwrap().as_deref(),
        Some("failed"),
        "reads back the written status"
    );
    assert_eq!(
        s.get_folder_status(&uuid::Uuid::new_v4()).await.unwrap(),
        None,
        "a missing folder is None, not an error"
    );

    s.remove_watch_root(&rid).await.unwrap();
}

// ── Folders to Watch tests ─────────────────────────────────────────

#[tokio::test]
async fn watch_root_add_and_list() {
    let s = pg_store().await;
    let path = format!("/_test/watch_{}", uuid::Uuid::new_v4());
    let id =
        s.add_watch_root(&path, "test_root", &serde_json::json!(["node_modules"])).await.unwrap();
    let roots = s.list_watch_roots().await.unwrap();
    assert!(roots.iter().any(|r| r["path"] == path));
    s.remove_watch_root(&id).await.unwrap();
}

#[tokio::test]
async fn watch_root_update_status() {
    let s = pg_store().await;
    let path = format!("/_test/watch_status_{}", uuid::Uuid::new_v4());
    let id = s.add_watch_root(&path, "test", &serde_json::json!([])).await.unwrap();
    s.update_watch_status(&id, "watching").await.unwrap();
    let roots = s.list_watch_roots().await.unwrap();
    let r = roots.iter().find(|r| r["path"] == path).unwrap();
    assert_eq!(r["status"], "watching");
    s.remove_watch_root(&id).await.unwrap();
}

// ── Scan State tests ─────────────────────────────────────────────

#[tokio::test]
async fn scan_state_upsert_and_stale() {
    let s = pg_store().await;
    let fid = create_test_folder(&s, &format!("scan_{}", uuid::Uuid::new_v4())).await;
    s.upsert_scan_state(&crate::pg_store::FileFingerprint {
        folder_id: &fid,
        file_path: "src/main.rs",
        mtime: 1000,
        content_hash: "hash1",
    })
    .await
    .unwrap();
    // Same mtime = not stale
    let stale = s.get_stale_files(&fid, &[("src/main.rs".into(), 1000)]).await.unwrap();
    assert!(stale.is_empty());
    // Changed mtime = stale
    let stale = s.get_stale_files(&fid, &[("src/main.rs".into(), 2000)]).await.unwrap();
    assert_eq!(stale, vec!["src/main.rs"]);
    // New file = stale
    let stale = s.get_stale_files(&fid, &[("src/new.rs".into(), 1000)]).await.unwrap();
    assert_eq!(stale, vec!["src/new.rs"]);
    s.delete_scan_state(&fid).await.unwrap();
}

/// #64: `nodes.file_id` references `files(id)` ON DELETE RESTRICT, so a
/// folder whose files hold nodes made delete_scan_state fail outright
/// (heal_nested_standalone_roots logged and left stale scan state).
#[tokio::test]
async fn delete_scan_state_succeeds_when_a_node_references_the_file() {
    let s = pg_store().await;
    let fid = create_test_folder(&s, &format!("scanfk_{}", uuid::Uuid::new_v4())).await;
    s.upsert_scan_state(&crate::pg_store::FileFingerprint {
        folder_id: &fid,
        file_path: "src/main.rs",
        mtime: 1000,
        content_hash: "hash1",
    })
    .await
    .unwrap();
    let (file_id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "SELECT id FROM sensei.files WHERE folder_id = $1 AND file_path = 'src/main.rs'",
    )
    .bind(fid)
    .fetch_one(s.pool())
    .await
    .unwrap();
    sqlx_core::query::query(
        "INSERT INTO sensei.nodes (folder_id, fqn, kind, name, language, file_id)
         VALUES ($1, 'm::f', 'function'::sensei.node_kind, 'f', 'rust', $2)",
    )
    .bind(fid)
    .bind(file_id)
    .execute(s.pool())
    .await
    .unwrap();
    s.delete_scan_state(&fid).await.unwrap();
    let (files_left,): (i64,) =
        sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.files WHERE folder_id = $1")
            .bind(fid)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(files_left, 0, "scan state rows are gone");
}

/// #64 sibling: the per-file variant has the same RESTRICT reference — a
/// vanished file that still holds nodes must prune cleanly.
#[tokio::test]
async fn delete_scan_state_file_succeeds_when_a_node_references_the_file() {
    let s = pg_store().await;
    let fid = create_test_folder(&s, &format!("scanfk1_{}", uuid::Uuid::new_v4())).await;
    s.upsert_scan_state(&crate::pg_store::FileFingerprint {
        folder_id: &fid,
        file_path: "src/main.rs",
        mtime: 1000,
        content_hash: "hash1",
    })
    .await
    .unwrap();
    let (file_id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "SELECT id FROM sensei.files WHERE folder_id = $1 AND file_path = 'src/main.rs'",
    )
    .bind(fid)
    .fetch_one(s.pool())
    .await
    .unwrap();
    sqlx_core::query::query(
        "INSERT INTO sensei.nodes (folder_id, fqn, kind, name, language, file_id)
         VALUES ($1, 'm::f', 'function'::sensei.node_kind, 'f', 'rust', $2)",
    )
    .bind(fid)
    .bind(file_id)
    .execute(s.pool())
    .await
    .unwrap();
    s.delete_scan_state_file(&fid, "src/main.rs").await.unwrap();
    let (files_left,): (i64,) =
        sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.files WHERE folder_id = $1")
            .bind(fid)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(files_left, 0, "the vanished file row is gone");
}

/// #87: pruning scan state under one subtree of a folder removes that
/// subtree's files/nodes (nodes first — the #64 RESTRICT reference),
/// leaves siblings (incl. the `generated2` prefix-boundary neighbour) and
/// their community assignments untouched, drops edges that referenced the
/// pruned nodes, reports the files removed, and is idempotent.
#[tokio::test]
async fn delete_scan_state_under_prunes_subtree_keeps_siblings_and_community() {
    let s = pg_store().await;
    let fid = create_test_folder(&s, &format!("scanf87_{}", uuid::Uuid::new_v4())).await;
    let mut node_ids = std::collections::HashMap::new();
    for (path, fqn) in [
        ("src/main.rs", "m::f"),
        ("generated/x.rs", "g::x"),
        ("generated/sub/y.rs", "g::y"),
        ("generated2/z.rs", "g2::z"),
    ] {
        s.upsert_scan_state(&crate::pg_store::FileFingerprint {
            folder_id: &fid,
            file_path: path,
            mtime: 1000,
            content_hash: "h",
        })
        .await
        .unwrap();
        let (file_id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "SELECT id FROM sensei.files WHERE folder_id = $1 AND file_path = $2",
        )
        .bind(fid)
        .bind(path)
        .fetch_one(s.pool())
        .await
        .unwrap();
        let (node_id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.nodes (folder_id, fqn, kind, name, language, file_id)
             VALUES ($1, $2, 'function'::sensei.node_kind, 'n', 'rust', $3) RETURNING id",
        )
        .bind(fid)
        .bind(fqn)
        .bind(file_id)
        .fetch_one(s.pool())
        .await
        .unwrap();
        node_ids.insert(path, node_id);
    }
    // A surviving node's community assignment must not move.
    sqlx_core::query::query("UPDATE sensei.nodes SET community_id = 7 WHERE id = $1")
        .bind(node_ids["src/main.rs"])
        .execute(s.pool())
        .await
        .unwrap();
    // An edge out of a soon-pruned node: gone with it, no orphan left.
    sqlx_core::query::query(
        "INSERT INTO sensei.edges(folder_id, source_id, target_name, kind)
         VALUES ($1, $2, 'nowhere', 'calls'::sensei.edge_kind)",
    )
    .bind(fid)
    .bind(node_ids["generated/x.rs"])
    .execute(s.pool())
    .await
    .unwrap();

    let removed = s.delete_scan_state_under(&fid, "generated").await.unwrap();
    assert_eq!(removed, 2, "generated/x.rs + generated/sub/y.rs file rows removed");

    let (left,): (Vec<String>,) = sqlx_core::query_as::query_as(
        "SELECT coalesce(array_agg(file_path ORDER BY file_path), '{}')
           FROM sensei.files WHERE folder_id = $1",
    )
    .bind(fid)
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert_eq!(left, vec!["generated2/z.rs", "src/main.rs"], "siblings survive, boundary intact");

    let (community,): (Option<i32>,) =
        sqlx_core::query_as::query_as("SELECT community_id FROM sensei.nodes WHERE id = $1")
            .bind(node_ids["src/main.rs"])
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(community, Some(7), "survivor community unchanged");

    let (edges_left,): (i64,) =
        sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.edges WHERE folder_id = $1")
            .bind(fid)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(edges_left, 0, "no orphaned edge references a pruned node");

    // Idempotent, and the report says so (0 removed on the second pass).
    assert_eq!(s.delete_scan_state_under(&fid, "generated").await.unwrap(), 0);
}

/// #87 by absolute path: the daemon resolves an added exclusion to an abs
/// prefix; every folder strictly containing it prunes that subtree. A
/// prefix equal to the folder itself is the whole-folder case owned by
/// prune_repository_root — this helper removes nothing for it.
#[tokio::test]
async fn prune_excluded_subtree_prunes_inside_the_containing_folder_only() {
    let s = pg_store().await;
    let suffix = format!("scanf87b_{}", uuid::Uuid::new_v4());
    let fid = create_test_folder(&s, &suffix).await;
    for path in ["src/main.rs", "generated/x.rs"] {
        s.upsert_scan_state(&crate::pg_store::FileFingerprint {
            folder_id: &fid,
            file_path: path,
            mtime: 1000,
            content_hash: "h",
        })
        .await
        .unwrap();
    }

    let removed = s.prune_excluded_subtree(&format!("/_test/{suffix}/generated")).await.unwrap();
    assert_eq!(removed, 1, "the intra-folder subtree's file row is gone");
    let (left,): (i64,) =
        sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.files WHERE folder_id = $1")
            .bind(fid)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(left, 1, "the surviving tree keeps its scan state (widening stays incremental)");

    // Whole-folder prefix: not this helper's job.
    assert_eq!(s.prune_excluded_subtree(&format!("/_test/{suffix}")).await.unwrap(), 0);
}

/// #87 on Windows-shaped stored paths (#39): backslash folder paths and
/// backslash relative file paths must still prune under a `/`-form prefix
/// — containment goes through canonical_path, never a hand-written `/`.
#[tokio::test]
async fn delete_scan_state_under_prunes_windows_shaped_paths() {
    let s = pg_store().await;
    let fid = create_test_folder(&s, &format!("scanf87w_{}", uuid::Uuid::new_v4())).await;
    sqlx_core::query::query("UPDATE sensei.folders SET abs_path = $1 WHERE id = $2")
        .bind("D:\\t87\\repo")
        .bind(fid)
        .execute(s.pool())
        .await
        .unwrap();
    for path in ["src\\main.rs", "generated\\x.rs"] {
        s.upsert_scan_state(&crate::pg_store::FileFingerprint {
            folder_id: &fid,
            file_path: path,
            mtime: 1000,
            content_hash: "h",
        })
        .await
        .unwrap();
    }
    let removed = s.delete_scan_state_under(&fid, "generated").await.unwrap();
    assert_eq!(removed, 1, "backslash-stored generated\\x.rs is pruned");
    let (left,): (i64,) =
        sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.files WHERE folder_id = $1")
            .bind(fid)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(left, 1, "src\\main.rs survives");

    // And by absolute windows prefix (mixed separators).
    s.upsert_scan_state(&crate::pg_store::FileFingerprint {
        folder_id: &fid,
        file_path: "generated\\y.rs",
        mtime: 1000,
        content_hash: "h",
    })
    .await
    .unwrap();
    let removed = s.prune_excluded_subtree("D:/t87/repo/generated").await.unwrap();
    assert_eq!(removed, 1, "abs-prefix prune sees through separator form");
}

// ── Bug 3: re-absorb a standalone root mis-scoped inside a git repo ────

/// #328: a heal that reaches a nested standalone before its workspace is
/// placed (the scanner upserts the folder, then places it) skips the phantom
/// merge. The folder must still end up in the repo's workspace: re-parenting
/// has to move its repository anchor too, because a folder's workspace is read
/// through `folders.repository_id`, and once re-absorbed it is never a
/// candidate again.
#[tokio::test]
async fn a_nested_standalone_healed_before_its_workspace_lands_follows_the_repo() {
    let s = pg_store().await;
    let uniq = uuid::Uuid::new_v4();
    let root_path = format!("/_test/heal_late/{uniq}");
    let root_id =
        s.add_watch_root(&root_path, "heal_late_root", &serde_json::json!([])).await.unwrap();
    let repo_abs = format!("{root_path}/repo");
    let repo_pid =
        s.create_workspace(&format!("_test:heal_late_repo_{uniq}"), None, None).await.unwrap();
    let repo_fid = s.upsert_repo_kind(&root_id, "git", "repo", &repo_abs).await.unwrap();
    crate::pg_store::test_support::give_folder_a_repository(
        &s,
        &repo_fid,
        &format!("late-repo-{uniq}"),
    )
    .await
    .unwrap();
    s.set_folder_workspace(&repo_fid, &repo_pid, "root", None).await.unwrap();

    // The standalone is upserted with its own repository, but not placed yet.
    let sub_abs = format!("{repo_abs}/crates/sub");
    let sub_fid = s.upsert_repo_kind(&root_id, "standalone", "sub", &sub_abs).await.unwrap();
    let sub_repo = crate::pg_store::test_support::give_folder_a_repository(
        &s,
        &sub_fid,
        &format!("late-sub-{uniq}"),
    )
    .await
    .unwrap();

    s.heal_nested_standalone_roots().await.unwrap();

    // The placement lands after the heal.
    let late_pid =
        s.create_workspace(&format!("_test:heal_late_phantom_{uniq}"), None, None).await.unwrap();
    s.link_workspace_repository(&late_pid, &sub_repo).await.unwrap();

    let (kind, pid): (String, Option<uuid::Uuid>) = sqlx_core::query_as::query_as(
        "SELECT kind::text, sensei.sole_workspace_of(id) FROM sensei.folders WHERE id = $1",
    )
    .bind(sub_fid)
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert_eq!(kind, "folder");
    assert_eq!(
        pid,
        Some(repo_pid),
        "a re-absorbed folder's workspace is the repo's, whatever lands later"
    );
}

#[tokio::test]
async fn heal_nested_standalone_roots_reabsorbs_and_removes_phantom() {
    let s = pg_store().await;
    let uniq = uuid::Uuid::new_v4();
    let root_path = format!("/_test/heal_nested/{uniq}");
    let root_id =
        s.add_watch_root(&root_path, "heal_nested_root", &serde_json::json!([])).await.unwrap();

    // A git repo (like the sensei monorepo) with its own workspace.
    let repo_abs = format!("{root_path}/repo");
    let repo_pid =
        s.create_workspace(&format!("_test:heal_repo_{uniq}"), None, None).await.unwrap();
    let repo_fid = s.upsert_repo_kind(&root_id, "git", "repo", &repo_abs).await.unwrap();
    crate::pg_store::test_support::give_folder_a_repository(
        &s,
        &repo_fid,
        &format!("heal-repo-{uniq}"),
    )
    .await
    .unwrap();
    s.set_folder_workspace(&repo_fid, &repo_pid, "root", None).await.unwrap();

    // A sub-crate INSIDE the repo, mis-scoped as its own standalone workspace
    // (the Bug 3 phantom). Give it a node so we can prove its nodes are dropped.
    let crate_abs = format!("{repo_abs}/crates/dojo-mind");
    let phantom_pid =
        s.create_workspace(&format!("_test:heal_phantom_{uniq}"), None, None).await.unwrap();
    // Built as `git` and turned `standalone` only once its node and `files` rows
    // exist: the heal is database-wide and other tests run it, and a phantom
    // that is heal-eligible mid-setup had its rows dropped under `seed_node`
    // (nodes_file_id_fkey).
    let crate_fid = s.upsert_repo_kind(&root_id, "git", "dojo-mind", &crate_abs).await.unwrap();
    crate::pg_store::test_support::give_folder_a_repository(
        &s,
        &crate_fid,
        &format!("heal-phantom-{uniq}"),
    )
    .await
    .unwrap();
    s.set_folder_workspace(&crate_fid, &phantom_pid, "root", None).await.unwrap();
    let node_id = s
        .seed_node(&crate_fid, "struct", "DojoStore", "src/store.rs", None, None, None, None)
        .await
        .unwrap();
    // Its `files` rows too. The heal dropped nodes and re-classified the folder but
    // left these rows behind, so a folder healed long ago still looked fully
    // indexed by content while holding no content nodes. Measured live:
    // `cluster/server` 1 node against 1,970 stale rows, `cluster/scheduler`
    // 1/1,816, `sensei/marketplace` 1/77 — enough to make a content-based
    // duplicate check report six false positives out of seven.
    s.upsert_scan_state(&crate::pg_store::FileFingerprint {
        folder_id: &crate_fid,
        file_path: "src/store.rs",
        mtime: 1,
        content_hash: &format!("hash-{uniq}"),
    })
    .await
    .unwrap();
    let phantom =
        s.upsert_repo_kind(&root_id, "standalone", "dojo-mind", &crate_abs).await.unwrap();
    assert_eq!(phantom, crate_fid, "the same folder, now mis-scoped as standalone");

    // Heal. The heal is database-wide and two other tests here run it too, so
    // its count is not this test's to assert: a concurrent heal can re-absorb
    // this phantom first and leave this call 0. What this test owns is its own
    // folder's end state, asserted below — and that fails if the heal does
    // nothing.
    s.heal_nested_standalone_roots().await.unwrap();

    // The nested root is now a folder of the repo's workspace, parented to the repo.
    let (kind, pid, parent): (String, Option<uuid::Uuid>, Option<uuid::Uuid>) =
        sqlx_core::query_as::query_as(
            "SELECT kind::text, sensei.sole_workspace_of(id), parent_id FROM sensei.folders WHERE id = $1",
        )
        .bind(crate_fid)
        .fetch_one(s.pool())
        .await
        .unwrap();
    assert_eq!(kind, "folder", "mis-scoped standalone should be re-classified as a folder");
    assert_eq!(pid, Some(repo_pid), "should now belong to the enclosing repo's workspace");
    assert_eq!(parent, Some(repo_fid), "should be parented under the enclosing repo");

    // Its own nodes were dropped (the repo re-indexes the subtree).
    let (node_exists,): (bool,) =
        sqlx_core::query_as::query_as("SELECT EXISTS(SELECT 1 FROM sensei.nodes WHERE id = $1)")
            .bind(node_id)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert!(!node_exists, "the mis-scoped root's own nodes should be pruned");

    // AND its `files` rows, which describe an indexing unit that no longer
    // exists. Leaving it made the folder look fully indexed by content while
    // holding no content nodes — the residue that produced six false positives
    // in the contained-duplicate check.
    let (stale_rows,): (i64,) =
        sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.files WHERE folder_id = $1")
            .bind(crate_fid)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(stale_rows, 0, "the mis-scoped root's `files` rows must go with its nodes");

    // The phantom workspace (lived entirely inside the repo) is gone.
    let (phantom_exists,): (bool,) = sqlx_core::query_as::query_as(
        "SELECT EXISTS(SELECT 1 FROM sensei.workspaces WHERE id = $1)",
    )
    .bind(phantom_pid)
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert!(!phantom_exists, "the phantom workspace should be merged away");

    // Idempotent for THIS test's rows: a second run leaves the phantom merged
    // away. The returned count is GLOBAL — db-gated tests share `sensei_test`
    // and other tests (e.g. the index-audit suite) may seed nested-standalone
    // rows concurrently — so assert on our own row, not the global count.
    s.heal_nested_standalone_roots().await.unwrap();
    let (phantom_gone_after_rerun,): (bool,) = sqlx_core::query_as::query_as(
        "SELECT NOT EXISTS(SELECT 1 FROM sensei.workspaces WHERE id = $1)",
    )
    .bind(phantom_pid)
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert!(phantom_gone_after_rerun, "re-run leaves the phantom merged away (idempotent)");

    // cleanup
    s.delete_folder_tree(&repo_fid).await.ok();
    sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
        .bind(repo_pid)
        .execute(s.pool())
        .await
        .ok();
    s.remove_watch_root(&root_id).await.ok();
}

#[tokio::test]
async fn list_indexed_files_excludes_modules_and_empties() {
    let s = pg_store().await;
    let uniq = uuid::Uuid::new_v4();
    let root_path = format!("/_test/idx_files/{uniq}");
    let root_id =
        s.add_watch_root(&root_path, "idx_files_root", &serde_json::json!([])).await.unwrap();
    let repo_abs = format!("{root_path}/repo");
    let fid = s.upsert_repo_kind(&root_id, "git", "repo", &repo_abs).await.unwrap();

    crate::pg_store::test_support::seed_node(
        &s, &fid, "file", "a.rs", "a.rs", None, None, None, None,
    )
    .await
    .unwrap();
    crate::pg_store::test_support::seed_node(
        &s, &fid, "struct", "B", "b.rs", None, None, None, None,
    )
    .await
    .unwrap();
    // A module node records an ABSOLUTE dir path — must be excluded so it never
    // pollutes the rel-path comparison in prune_vanished. It names a DIRECTORY,
    // which has no `files` row and never will (R13), so it takes the directory
    // writer rather than the file one.
    s.upsert_dir_node(&fid, "module", "src", &format!("{repo_abs}/src")).await.unwrap();

    let mut files = s.list_indexed_files(&fid).await.unwrap();
    files.sort();
    assert_eq!(
        files,
        vec!["a.rs".to_string(), "b.rs".to_string()],
        "only real (rel) file paths, no module"
    );

    s.delete_folder_tree(&fid).await.ok();
    s.remove_watch_root(&root_id).await.ok();
}

// ── Index Errors tests ───────────────────────────────────────────

#[tokio::test]
async fn idx_err_log_and_get() {
    let s = pg_store().await;
    let fid = create_test_folder(&s, "idx_err_log").await;
    s.clear_index_errors(&fid).await.unwrap(); // ensure clean
    s.log_index_error(&crate::pg_store::IndexErrorRow {
        folder_id: &fid,
        file_path: "src/bad.ts",
        error: "SyntaxError",
        adapter: Some("typescript"),
        phase: None,
    })
    .await
    .unwrap();
    s.log_index_error(&crate::pg_store::IndexErrorRow {
        folder_id: &fid,
        file_path: "src/x.py",
        error: "IndentError",
        adapter: Some("python"),
        phase: Some("parse"),
    })
    .await
    .unwrap();
    let errors = s.get_index_errors(Some(&fid)).await.unwrap();
    assert_eq!(errors.len(), 2);
    // History rows carry their identity: the same file can error on two
    // scans, so the UI keys rendered rows by id, not folder+file.
    let ids: Vec<i64> = errors.iter().map(|e| e["id"].as_i64().unwrap()).collect();
    assert_ne!(ids[0], ids[1]);
    s.clear_index_errors(&fid).await.unwrap();
}

#[tokio::test]
async fn idx_err_clear() {
    let s = pg_store().await;
    let fid = create_test_folder(&s, "idx_err_clear").await;
    s.clear_index_errors(&fid).await.unwrap();
    s.log_index_error(&crate::pg_store::IndexErrorRow {
        folder_id: &fid,
        file_path: "a.rs",
        error: "err",
        adapter: Some("rust"),
        phase: None,
    })
    .await
    .unwrap();
    s.clear_index_errors(&fid).await.unwrap();
    assert_eq!(s.get_index_errors(Some(&fid)).await.unwrap().len(), 0);
}

#[tokio::test]
async fn idx_err_empty() {
    let s = pg_store().await;
    let fid = create_test_folder(&s, "idx_err_empty").await;
    s.clear_index_errors(&fid).await.unwrap();
    assert_eq!(s.get_index_errors(Some(&fid)).await.unwrap().len(), 0);
}
