use super::*;

// ── Workspace merge tests (#41) ──────────────────────────────────────

#[tokio::test]
async fn merge_workspaces_moves_folders_sessions_memories_and_deletes_source() {
    let s = pg_store().await;
    let suffix = format!("merge_{}", uuid::Uuid::new_v4());
    let (src, src_folder) = create_test_workspace_and_folder(&s, &format!("{}_src", suffix)).await;
    let (tgt, _tgt_folder) = create_test_workspace_and_folder(&s, &format!("{}_tgt", suffix)).await;

    // Seed a memory attributed to the source workspace so we can prove it
    // survives the merge (only its workspace_id shifts).
    let mem_id: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.memories(workspace_id, scope, type, title, content, origin)
             VALUES($1, 'workspace'::sensei.memory_scope, 'convention'::sensei.memory_type, $2, 'body', 'user')
             RETURNING id"
        ).bind(src).bind(format!("_test:merge_memory_{}", uuid::Uuid::new_v4()))
            .fetch_one(s.pool()).await.unwrap();

    s.merge_workspaces(&src, &tgt).await.unwrap();

    // Source workspace row is gone.
    let src_exists: (bool,) = sqlx_core::query_as::query_as(
        "SELECT EXISTS(SELECT 1 FROM sensei.workspaces WHERE id = $1)",
    )
    .bind(src)
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert!(!src_exists.0, "source workspace should be deleted after merge");

    // The source's folder now lives under the target workspace.
    let (folder_workspace,): (Option<uuid::Uuid>,) = sqlx_core::query_as::query_as(
        "SELECT sensei.sole_workspace_of(id) FROM sensei.folders WHERE id = $1",
    )
    .bind(src_folder)
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert_eq!(folder_workspace, Some(tgt), "folder should be reassigned to target");

    // The memory survived and points at the target.
    let (mem_workspace,): (Option<uuid::Uuid>,) =
        sqlx_core::query_as::query_as("SELECT workspace_id FROM sensei.memories WHERE id = $1")
            .bind(mem_id.0)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(mem_workspace, Some(tgt), "user-authored memory should follow to target");

    // cleanup
    sqlx_core::query::query("DELETE FROM sensei.memories WHERE id = $1")
        .bind(mem_id.0)
        .execute(s.pool())
        .await
        .ok();
    sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
        .bind(tgt)
        .execute(s.pool())
        .await
        .ok();
}

#[tokio::test]
async fn merge_workspaces_rejects_self_merge() {
    let s = pg_store().await;
    let (pid, _fid) =
        create_test_workspace_and_folder(&s, &format!("selfmerge_{}", uuid::Uuid::new_v4())).await;
    let err = s.merge_workspaces(&pid, &pid).await.unwrap_err();
    assert!(err.contains("must differ"), "got: {err}");
    sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
        .bind(pid)
        .execute(s.pool())
        .await
        .ok();
}

#[tokio::test]
async fn merge_workspaces_errors_on_missing_ids() {
    let s = pg_store().await;
    let ghost = uuid::Uuid::new_v4();
    let (real, _fid) =
        create_test_workspace_and_folder(&s, &format!("mergemiss_{}", uuid::Uuid::new_v4())).await;
    let err = s.merge_workspaces(&ghost, &real).await.unwrap_err();
    assert!(err.contains("expected source + target to exist"), "got: {err}");
    // The real workspace is untouched.
    let exists: (bool,) = sqlx_core::query_as::query_as(
        "SELECT EXISTS(SELECT 1 FROM sensei.workspaces WHERE id = $1)",
    )
    .bind(real)
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert!(exists.0);
    sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
        .bind(real)
        .execute(s.pool())
        .await
        .ok();
}

// ── Workspaces tests ────────────────────────────────────────────────

#[tokio::test]
async fn workspace_create_and_get() {
    let s = pg_store().await;
    let id = s.create_workspace("_test:proj:create", Some("desc"), Some("client")).await.unwrap();
    let p = s.get_workspace(&id).await.unwrap().unwrap();
    assert_eq!(p["name"], "_test:proj:create");
    assert_eq!(p["description"], "desc");
    assert_eq!(p["client"], "client");
    assert_eq!(p["maturity"], "discovery"); // default
    s.delete_workspace(&id).await.unwrap();
}

#[tokio::test]
async fn workspace_list() {
    let s = pg_store().await;
    let id1 = s.create_workspace("_test:proj:list_a", None, None).await.unwrap();
    let id2 = s.create_workspace("_test:proj:list_b", None, None).await.unwrap();
    let all = s.list_workspaces().await.unwrap();
    let names: Vec<&str> = all.iter().filter_map(|p| p["name"].as_str()).collect();
    assert!(names.contains(&"_test:proj:list_a"));
    assert!(names.contains(&"_test:proj:list_b"));
    s.delete_workspace(&id1).await.unwrap();
    s.delete_workspace(&id2).await.unwrap();
}

/// The Workspaces list's counts (user, 2026-10-28: loading it was slow — four
/// subqueries per workspace, the repo count through the `folder_workspaces`
/// view). Pinned before the query was rewritten to aggregate once, and held
/// after: repos are git/standalone folders only, libraries count every
/// enablement row, sessions7d is the last seven days, last_session_at the latest.
#[tokio::test]
async fn the_workspace_list_counts_repos_libraries_and_sessions() {
    let s = pg_store().await;
    let short = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    let base = format!("/tmp/_test-wlc-{short}");
    let root =
        s.add_watch_root(&base, &format!("wlc-{short}"), &serde_json::json!([])).await.unwrap();
    let ws = s.ensure_test_workspace(&format!("wlc-{short}")).await.unwrap();
    for (kind, name) in [("git", "a"), ("standalone", "b"), ("folder", "c")] {
        let f = s
            .upsert_folder(&crate::pg_store::FolderRow {
                root_id: &root,
                kind,
                name,
                path: name,
                abs_path: &format!("{base}/{name}"),
                parent_id: None,
                workspace_root_id: None,
            })
            .await
            .unwrap();
        crate::pg_store::test_support::place_folder_in_workspace(
            &s,
            &f,
            &ws,
            &format!("wlc-{name}-{short}"),
        )
        .await
        .unwrap();
    }
    for (i, enabled) in [true, false].iter().enumerate() {
        let name = format!("_testlib_wlc_{short}_{i}");
        let lid = s
            .upsert_library(&crate::pg_store::LibraryRow {
                name: &name,
                ecosystem: "npm",
                version: None,
                description: None,
                source_type: None,
                base_url: None,
            })
            .await
            .unwrap();
        s.execute_raw(&format!(
            "INSERT INTO sensei.library_enablement(library_id, workspace_id, enabled) VALUES('{lid}','{ws}',{enabled})"
        ))
        .await
        .unwrap();
    }
    for days_ago in [1, 2, 10] {
        s.execute_raw(&format!(
            "INSERT INTO activity.sessions(workspace_id, task, started_at) VALUES('{ws}', 'wlc', now() - interval '{days_ago} days')"
        ))
        .await
        .unwrap();
    }

    let all = s.list_workspaces_under(None).await.unwrap();
    let row = all
        .iter()
        .find(|w| w["id"].as_str() == Some(&ws.to_string()))
        .expect("the workspace is listed");
    assert_eq!(row["repos_count"], 2, "git and standalone folders, not the plain one");
    assert_eq!(row["libs_count"], 2, "every enablement row, enabled or not");
    assert_eq!(row["sessions7d"], 2, "the 10-day-old session is outside the window");
    let last = row["last_session_at"].as_str().expect("a last session");
    let last = chrono::DateTime::parse_from_rfc3339(last).unwrap();
    let age = chrono::Utc::now().signed_duration_since(last.with_timezone(&chrono::Utc));
    assert!(age.num_hours() >= 23 && age.num_hours() <= 25, "the latest session, a day ago: {age}");
}

#[tokio::test]
async fn list_workspaces_under_filters_by_folder_path_boundary() {
    // find_workspaces (MCP) needs a folder-scoped view: only workspaces whose
    // folders live under a given path. This pins the SQL boundary rule —
    // exact match + child match, but never a sibling that merely shares the
    // textual prefix (`/x` must not catch `/x-other`).
    let s = pg_store().await;
    let short = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    let base = format!("/tmp/_test-fpu-{short}");
    let under = format!("{base}/x");
    let root =
        s.add_watch_root(&base, &format!("fpu-{short}"), &serde_json::json!([])).await.unwrap();

    // A: folder strictly beneath `under`.
    let a = s.ensure_test_workspace(&format!("fpu-a-{short}")).await.unwrap();
    let fa = s
        .upsert_folder(&crate::pg_store::FolderRow {
            root_id: &root,
            kind: "git",
            name: "a",
            path: "x/a",
            abs_path: &format!("{under}/a"),
            parent_id: None,
            workspace_root_id: None,
        })
        .await
        .unwrap();
    crate::pg_store::test_support::place_folder_in_workspace(&s, &fa, &a, "fpu-a").await.unwrap();
    // B: folder exactly equal to `under` (boundary: abs_path == under).
    let b = s.ensure_test_workspace(&format!("fpu-b-{short}")).await.unwrap();
    let fb = s
        .upsert_folder(&crate::pg_store::FolderRow {
            root_id: &root,
            kind: "git",
            name: "b",
            path: "x",
            abs_path: &under,
            parent_id: None,
            workspace_root_id: None,
        })
        .await
        .unwrap();
    crate::pg_store::test_support::place_folder_in_workspace(&s, &fb, &b, "fpu-b").await.unwrap();
    // C: folder elsewhere under base but outside `under`.
    let c = s.ensure_test_workspace(&format!("fpu-c-{short}")).await.unwrap();
    let fc = s
        .upsert_folder(&crate::pg_store::FolderRow {
            root_id: &root,
            kind: "git",
            name: "c",
            path: "elsewhere",
            abs_path: &format!("{base}/elsewhere"),
            parent_id: None,
            workspace_root_id: None,
        })
        .await
        .unwrap();
    crate::pg_store::test_support::place_folder_in_workspace(&s, &fc, &c, "fpu-c").await.unwrap();
    // D: sibling sharing the `under` prefix textually but across a path boundary.
    let d = s.ensure_test_workspace(&format!("fpu-d-{short}")).await.unwrap();
    let fd = s
        .upsert_folder(&crate::pg_store::FolderRow {
            root_id: &root,
            kind: "git",
            name: "d",
            path: "x-other",
            abs_path: &format!("{under}-other/z"),
            parent_id: None,
            workspace_root_id: None,
        })
        .await
        .unwrap();
    crate::pg_store::test_support::place_folder_in_workspace(&s, &fd, &d, "fpu-d").await.unwrap();

    let scoped: Vec<String> = s
        .list_workspaces_under(Some(&under))
        .await
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str().map(str::to_string))
        .collect();
    let has = |id: &uuid::Uuid| scoped.contains(&id.to_string());
    assert!(has(&a), "folder strictly under `under` must match");
    assert!(has(&b), "folder equal to `under` must match (boundary)");
    assert!(!has(&c), "folder outside `under` must NOT match");
    assert!(!has(&d), "sibling `{under}-other` must NOT match (path boundary, not raw prefix)");

    // No-filter returns everything — all four present.
    let all: Vec<String> = s
        .list_workspaces_under(None)
        .await
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str().map(str::to_string))
        .collect();
    for id in [&a, &b, &c, &d] {
        assert!(all.contains(&id.to_string()), "no-filter list must include every workspace");
    }
    // list_workspaces() (public no-arg) is equivalent to the None filter.
    let plain: Vec<String> = s
        .list_workspaces()
        .await
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str().map(str::to_string))
        .collect();
    assert!(
        plain.contains(&a.to_string()) && plain.contains(&c.to_string()),
        "list_workspaces() must stay unfiltered"
    );

    for id in [a, b, c, d] {
        s.delete_workspace(&id).await.unwrap();
    }
}

#[tokio::test]
async fn list_root_folders_excludes_nested_folder_descendants() {
    // find_workspaces (`?under=`) must return the COMPACT folder set — repo
    // roots only. The hundreds of nested `kind:'folder'` descendants are the
    // MCP token-cap bloat; list_root_folders_by_workspace drops them while
    // list_folders_by_workspace (app path) keeps the whole tree.
    let s = pg_store().await;
    let short = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    let base = format!("/tmp/_test-rootf-{short}");
    let root =
        s.add_watch_root(&base, &format!("rootf-{short}"), &serde_json::json!([])).await.unwrap();
    let p = s.ensure_test_workspace(&format!("rootf-{short}")).await.unwrap();

    // One git repo root …
    // Each ROOT gets its own repository, and both are put in `p`. The 30
    // descendants below need none: they inherit the repo anchor's repository,
    // which is where the workspace lives.
    let f_repo = s
        .upsert_folder(&crate::pg_store::FolderRow {
            root_id: &root,
            kind: "git",
            name: "repo",
            path: "repo",
            abs_path: &format!("{base}/repo"),
            parent_id: None,
            workspace_root_id: None,
        })
        .await
        .unwrap();
    crate::pg_store::test_support::place_folder_in_workspace(&s, &f_repo, &p, "rootf-repo")
        .await
        .unwrap();
    // Scan hydrate (#120): the repo folder is indexed with 42 discovered files.
    s.set_folder_expected_files(&f_repo, 42).await.unwrap();
    sqlx_core::query::query(
        "UPDATE sensei.folders SET status = 'indexed'::sensei.folder_status WHERE id = $1",
    )
    .bind(&f_repo)
    .execute(s.pool())
    .await
    .unwrap();
    // … plus one standalone root …
    let f_lib = s
        .upsert_folder(&crate::pg_store::FolderRow {
            root_id: &root,
            kind: "standalone",
            name: "lib",
            path: "lib",
            abs_path: &format!("{base}/lib"),
            parent_id: None,
            workspace_root_id: None,
        })
        .await
        .unwrap();
    crate::pg_store::test_support::place_folder_in_workspace(&s, &f_lib, &p, "rootf-lib")
        .await
        .unwrap();
    // … plus many nested `kind:'folder'` descendants (the bloat).
    for i in 0..30 {
        s.upsert_folder(&crate::pg_store::FolderRow {
            root_id: &root,
            kind: "folder",
            name: &format!("d{i}"),
            path: &format!("repo/src/d{i}"),
            abs_path: &format!("{base}/repo/src/d{i}"),
            parent_id: None,
            workspace_root_id: None,
        })
        .await
        .unwrap();
    }

    let all = s.list_folders_by_workspace(&p).await.unwrap();
    assert_eq!(all.len(), 32, "full list keeps roots + all descendants");
    // #120: status + discovered totals ride along so scan hydrate can show
    // real counts; a folder with no discovered total reads 0.
    let repo = all
        .iter()
        .find(|f| f["id"] == f_repo.to_string())
        .expect("repo folder listed");
    assert_eq!(repo["status"], "indexed", "list_folders carries folder status");
    assert_eq!(repo["expected_files"], 42, "list_folders carries discovered totals");
    let lib = all
        .iter()
        .find(|f| f["id"] == f_lib.to_string())
        .expect("lib folder listed");
    assert_eq!(lib["expected_files"], 0, "no discovered total yet reads 0, not absent");

    let roots = s.list_root_folders_by_workspace(&p).await.unwrap();
    assert_eq!(roots.len(), 2, "root list is repo roots only");
    assert!(
        roots.iter().all(|f| matches!(f["kind"].as_str(), Some("git") | Some("standalone"))),
        "root list must contain no `kind:'folder'` descendants",
    );
    // The repo root's abs_path (what cwd→workspace resolution needs) survives.
    assert!(roots.iter().any(|f| f["abs_path"] == format!("{base}/repo")));

    s.delete_workspace(&p).await.unwrap();
}

#[tokio::test]
async fn workspace_update() {
    let s = pg_store().await;
    let id = s.create_workspace("_test:proj:update", None, None).await.unwrap();
    s.update_workspace(
        &id,
        &WorkspacePatch { name: Some("renamed"), maturity: Some("active"), ..Default::default() },
    )
    .await
    .unwrap();
    let p = s.get_workspace(&id).await.unwrap().unwrap();
    assert_eq!(p["name"], "renamed");
    assert_eq!(p["maturity"], "active");
    s.delete_workspace(&id).await.unwrap();
}

#[tokio::test]
async fn workspace_update_persists_widened_identity_fields() {
    // The About-edit form PUTs goal/icon/stack/links/client/preferred_acp
    // alongside name/maturity; all must round-trip through update_workspace.
    let s = pg_store().await;
    let id = s.create_workspace("_test:proj:widen", None, None).await.unwrap();
    let icon =
        serde_json::json!({"kind":"kanji","value":"識","bg":"var(--shu-soft)","fg":"var(--shu)"});
    let stack = serde_json::json!({"languages":["rust"],"frameworks":["axum"]});
    let links =
        serde_json::json!([{"id":"1","kind":"docs","label":"Docs","url":"https://example.com"}]);
    s.update_workspace(
        &id,
        &WorkspacePatch {
            goal: Some("teach sensei"),
            client: Some("acme"),
            preferred_acp: Some("zed"),
            maturity: Some("active"),
            icon: Some(&icon),
            stack: Some(&stack),
            links: Some(&links),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let p = s.get_workspace(&id).await.unwrap().unwrap();
    assert_eq!(p["goal"], "teach sensei");
    assert_eq!(p["client"], "acme");
    assert_eq!(p["maturity"], "active");
    assert_eq!(p["icon"], icon, "icon jsonb must persist verbatim");
    assert_eq!(p["stack"], stack, "stack jsonb must persist verbatim");
    assert_eq!(p["links"], links, "links jsonb must persist verbatim");

    // preferred_acp isn't in get_workspace's projection — read it directly.
    let (acp,): (Option<String>,) =
        query_as("SELECT preferred_acp FROM sensei.workspaces WHERE id = $1")
            .bind(id)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(acp.as_deref(), Some("zed"), "preferred_acp text must persist");

    s.delete_workspace(&id).await.unwrap();
}

#[tokio::test]
async fn set_workspace_icon_round_trips() {
    // The inferred-icon write path persists the jsonb verbatim, overwriting
    // the '{}' default the row was created with.
    let s = pg_store().await;
    let id = s.create_workspace("_test:proj:icon", None, None).await.unwrap();
    let icon = serde_json::json!({"kind":"kanji","value":"鉄","source":"kanji_map"});
    s.set_workspace_icon(&id, &icon).await.unwrap();
    let p = s.get_workspace(&id).await.unwrap().unwrap();
    assert_eq!(p["icon"], icon, "inferred icon jsonb must persist verbatim");
    s.delete_workspace(&id).await.unwrap();
}

#[tokio::test]
async fn workspace_update_rejects_unknown_maturity() {
    // maturity is the sensei.workspace_maturity enum — an unknown value must
    // be rejected (Err → 400 at the HTTP layer), never a raw cast 500, and
    // the row must be left untouched.
    let s = pg_store().await;
    let id = s.create_workspace("_test:proj:badmaturity", None, None).await.unwrap();
    let res = s
        .update_workspace(&id, &WorkspacePatch { maturity: Some("spike"), ..Default::default() })
        .await;
    assert!(res.is_err(), "unknown maturity must be rejected");
    let p = s.get_workspace(&id).await.unwrap().unwrap();
    assert_eq!(p["maturity"], "discovery", "rejected update must not mutate the row");
    s.delete_workspace(&id).await.unwrap();
}

#[tokio::test]
async fn workspace_update_omitted_fields_unchanged() {
    // Partial-update (COALESCE) semantics: a patch that only sets `name`
    // must leave goal/client/description/maturity exactly as they were.
    let s = pg_store().await;
    let id = s
        .create_workspace("_test:proj:partial", Some("orig desc"), Some("orig client"))
        .await
        .unwrap();
    s.update_workspace(
        &id,
        &WorkspacePatch { goal: Some("g1"), maturity: Some("active"), ..Default::default() },
    )
    .await
    .unwrap();
    s.update_workspace(&id, &WorkspacePatch { name: Some("renamed2"), ..Default::default() })
        .await
        .unwrap();

    let p = s.get_workspace(&id).await.unwrap().unwrap();
    assert_eq!(p["name"], "renamed2");
    assert_eq!(p["goal"], "g1", "omitted goal must be unchanged");
    assert_eq!(p["client"], "orig client", "omitted client must be unchanged");
    assert_eq!(p["description"], "orig desc", "omitted description must be unchanged");
    assert_eq!(p["maturity"], "active", "omitted maturity must be unchanged");
    s.delete_workspace(&id).await.unwrap();
}

#[tokio::test]
async fn workspace_delete() {
    let s = pg_store().await;
    let id = s.create_workspace("_test:proj:delete", None, None).await.unwrap();
    s.delete_workspace(&id).await.unwrap();
    assert!(s.get_workspace(&id).await.unwrap().is_none());
}

#[tokio::test]
async fn workspace_get_nonexistent() {
    let s = pg_store().await;
    let fake = uuid::Uuid::new_v4();
    assert!(s.get_workspace(&fake).await.unwrap().is_none());
}

// ── Name-duplicate phantom-workspace guard (creation + heal) ─────────

/// Guard A: the scan-time creation path is get-or-adopt, not
/// select-then-insert — a repeat call for the same name ADOPTS the existing
/// row instead of minting a second (the mechanism that produced the 0-folder
/// phantom).
#[tokio::test]
async fn get_or_create_workspace_by_name_is_idempotent() {
    let s = PgStore::test_store().await;
    let name = format!("_test:dupname:{}", uuid::Uuid::new_v4());

    let (id1, created1) = s.get_or_create_workspace_by_name(&name).await.unwrap();
    assert!(created1, "first call should mint the workspace");
    let (id2, created2) = s.get_or_create_workspace_by_name(&name).await.unwrap();
    assert!(!created2, "second call should adopt, not create");
    assert_eq!(id1, id2, "same name must resolve to the same workspace id");

    let (count,): (i64,) =
        sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.workspaces WHERE name = $1")
            .bind(&name)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(count, 1, "exactly one workspace row for the name");

    s.delete_workspace(&id1).await.ok();
}

/// Guard A: when a folder-bearing workspace of the name already exists, the
/// creation path adopts THAT one (not a fresh row) — no second "sensei".
#[tokio::test]
async fn get_or_create_adopts_folder_bearing_workspace_no_duplicate() {
    let s = PgStore::test_store().await;
    let name = format!("_test:dupname:{}", uuid::Uuid::new_v4());

    let keep = s.create_workspace(&name, None, None).await.unwrap();
    let fid = create_test_folder(&s, &format!("dupname-{}", uuid::Uuid::new_v4())).await;
    s.set_folder_workspace(&fid, &keep, "root", None).await.unwrap();

    let (resolved, created) = s.get_or_create_workspace_by_name(&name).await.unwrap();
    assert!(!created, "should adopt the existing folder-bearing workspace");
    assert_eq!(resolved, keep, "must resolve to the folder-bearing workspace");

    let (count,): (i64,) =
        sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.workspaces WHERE name = $1")
            .bind(&name)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(count, 1, "exactly one workspace row for the name");

    sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = $1")
        .bind(fid)
        .execute(s.pool())
        .await
        .ok();
    s.delete_workspace(&keep).await.ok();
}

/// Guard B: a 0-folder discovery phantom sharing its name with a
/// folder-bearing workspace is pruned (merged into the survivor); its FK rows
/// (here a session) are reassigned, never orphaned; a re-run is a no-op.
#[tokio::test]
async fn heal_duplicate_name_workspaces_prunes_empty_dupe_idempotently() {
    let s = PgStore::test_store().await;
    let name = format!("_test:dupheal:{}", uuid::Uuid::new_v4());

    // Survivor: folder-bearing workspace.
    let keep = s.create_workspace(&name, None, None).await.unwrap();
    let fid = create_test_folder(&s, &format!("dupheal-{}", uuid::Uuid::new_v4())).await;
    s.set_folder_workspace(&fid, &keep, "root", None).await.unwrap();

    // Phantom: second same-name workspace, 0 folders, maturity=discovery (default),
    // carrying a session so we can prove the heal reassigns FK rows.
    let phantom = s.create_workspace(&name, None, None).await.unwrap();
    let (sess,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO activity.sessions(folder_id, workspace_id, task) VALUES($1, $2, $3) RETURNING id"
        ).bind(fid).bind(phantom).bind("_test:dupheal-session").fetch_one(s.pool()).await.unwrap();

    s.heal_duplicate_name_workspaces().await.unwrap();

    // Phantom gone, survivor stays.
    let (phantom_exists,): (bool,) = sqlx_core::query_as::query_as(
        "SELECT EXISTS(SELECT 1 FROM sensei.workspaces WHERE id = $1)",
    )
    .bind(phantom)
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert!(!phantom_exists, "empty phantom should be pruned");
    assert!(s.get_workspace(&keep).await.unwrap().is_some(), "folder-bearing survivor must remain");

    // Survivor still owns its folder; the phantom's session followed it.
    let (folder_workspace,): (Option<uuid::Uuid>,) = sqlx_core::query_as::query_as(
        "SELECT sensei.sole_workspace_of(id) FROM sensei.folders WHERE id = $1",
    )
    .bind(fid)
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert_eq!(folder_workspace, Some(keep), "survivor keeps its folder");
    let (sess_workspace,): (Option<uuid::Uuid>,) =
        sqlx_core::query_as::query_as("SELECT workspace_id FROM activity.sessions WHERE id = $1")
            .bind(sess)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(
        sess_workspace,
        Some(keep),
        "phantom's session must be reassigned to the survivor, not orphaned"
    );

    // Idempotent: after the heal exactly one workspace remains for the name and
    // a re-run leaves it untouched.
    s.heal_duplicate_name_workspaces().await.unwrap();
    let (count,): (i64,) =
        sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.workspaces WHERE name = $1")
            .bind(&name)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(count, 1, "exactly one workspace remains for the name; re-run is a no-op");

    sqlx_core::query::query("DELETE FROM activity.sessions WHERE id = $1")
        .bind(sess)
        .execute(s.pool())
        .await
        .ok();
    sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = $1")
        .bind(fid)
        .execute(s.pool())
        .await
        .ok();
    s.delete_workspace(&keep).await.ok();
}

/// Guard B negative: two DIFFERENT repos (different paths) that share a name
/// are BOTH folder-bearing — legitimately distinct workspaces (identity =
/// path, not name) — and must NOT be merged.
#[tokio::test]
async fn heal_leaves_two_folder_bearing_same_name_workspaces() {
    let s = PgStore::test_store().await;
    let name = format!("_test:dupneg:{}", uuid::Uuid::new_v4());

    let a = s.create_workspace(&name, None, None).await.unwrap();
    let fa = create_test_folder(&s, &format!("dupneg-a-{}", uuid::Uuid::new_v4())).await;
    s.set_folder_workspace(&fa, &a, "root", None).await.unwrap();

    let b = s.create_workspace(&name, None, None).await.unwrap();
    let fb = create_test_folder(&s, &format!("dupneg-b-{}", uuid::Uuid::new_v4())).await;
    s.set_folder_workspace(&fb, &b, "root", None).await.unwrap();

    s.heal_duplicate_name_workspaces().await.unwrap();

    assert!(
        s.get_workspace(&a).await.unwrap().is_some(),
        "first folder-bearing workspace must survive"
    );
    assert!(
        s.get_workspace(&b).await.unwrap().is_some(),
        "second folder-bearing workspace must survive"
    );
    let (count,): (i64,) =
        sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.workspaces WHERE name = $1")
            .bind(&name)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(count, 2, "two folder-bearing same-name workspaces must both survive");

    for (p, f) in [(a, fa), (b, fb)] {
        sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = $1")
            .bind(f)
            .execute(s.pool())
            .await
            .ok();
        s.delete_workspace(&p).await.ok();
    }
}

// ── scope_folder_ids tests (#60) ─────────────────────────────────

/// Build an isolated workspace + root folder + child subfolder for scope tests.
async fn setup_scope_test(s: &PgStore, suffix: &str) -> (uuid::Uuid, uuid::Uuid, uuid::Uuid) {
    let proj_name = format!("_test:scope:{}", suffix);
    let proj_id = s.create_workspace(&proj_name, None, None).await.unwrap();

    // Root folder: upsert into folders_to_watch first (foreign-key for root_id).
    let watch_path = format!("/_test/scope_{}", suffix);
    let watch_id = s
        .add_watch_root(&watch_path, &format!("scope_root_{}", suffix), &serde_json::json!([]))
        .await
        .unwrap();

    // Root repo folder (kind='git', owns root_id = watch_id).
    let root_abs = format!("/_test/scope_{}/root", suffix);
    let root_name = format!("scope_root_{}", suffix);
    // Through the scan-shaped helper: the workspace is the REPOSITORY's since
    // #211, so a folder with no `repositories` row can hold no workspace and
    // every scoping read below would come back empty.
    let root_id =
        crate::pg_store::test_support::seed_repo_folder(s, &watch_id, &root_name, &root_abs)
            .await
            .unwrap();
    s.set_folder_workspace(&root_id, &proj_id, "main", None).await.unwrap();

    // Child subfolder (kind='folder', parent = root, workspace = proj_id).
    let child_abs = format!("/_test/scope_{}/root/child", suffix);
    let child_name = format!("scope_child_{}", suffix);
    let child_id = s
        .upsert_subfolder(&crate::pg_store::SubfolderRow {
            root_id: &watch_id,
            kind: "folder",
            name: &child_name,
            path: &child_name,
            abs_path: &child_abs,
            parent_id: Some(&root_id),
        })
        .await
        .unwrap();

    (proj_id, root_id, child_id)
}

#[tokio::test]
async fn scope_folder_ids_by_workspace_name_returns_all_folders() {
    let s = pg_store().await;
    let uid = uuid::Uuid::new_v4().to_string().replace('-', "")[..8].to_string();
    let (proj_id, root_id, child_id) = setup_scope_test(&s, &uid).await;
    let proj_name = format!("_test:scope:{}", uid);

    let ids = s.scope_folder_ids(&proj_name).await.unwrap();
    assert!(ids.contains(&root_id), "root folder must be in scope ids; got {:?}", ids);
    assert!(ids.contains(&child_id), "child folder must be in scope ids; got {:?}", ids);

    // Also test by UUID string.
    let by_uuid = s.scope_folder_ids(&proj_id.to_string()).await.unwrap();
    assert!(by_uuid.contains(&child_id), "UUID lookup must find child; got {:?}", by_uuid);

    // Nonexistent ident returns empty.
    let empty = s.scope_folder_ids("nonexistent-xyz-scope-test-noop").await.unwrap();
    assert!(empty.is_empty(), "nonexistent must be empty; got {:?}", empty);

    // Cleanup.
    s.delete_nodes_by_folder(&root_id).await.unwrap();
    s.delete_nodes_by_folder(&child_id).await.unwrap();
    sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = ANY($1::uuid[])")
        .bind(vec![child_id, root_id])
        .execute(s.pool())
        .await
        .unwrap();
    s.delete_workspace(&proj_id).await.unwrap();
}

// ── workspace-scoped query variants tests (#60) ─────────────────────

#[tokio::test]
async fn scoped_search_and_count_across_child_folder() {
    let s = pg_store().await;
    let uid = uuid::Uuid::new_v4().to_string().replace('-', "")[..8].to_string();
    let (proj_id, root_id, child_id) = setup_scope_test(&s, &uid).await;
    let proj_name = format!("_test:scope:{}", uid);

    // Insert a function node in the CHILD folder.
    let fn_id = s
        .seed_node(
            &child_id,
            "function",
            "widget_builder",
            "src/widget.rs",
            None,
            Some("fn widget_builder()"),
            Some(1),
            Some(10),
        )
        .await
        .unwrap();
    // Insert a callee node (target) in child folder.
    let tgt_id = s
        .seed_node(
            &child_id,
            "function",
            "render_widget",
            "src/widget.rs",
            None,
            Some("fn render_widget()"),
            Some(12),
            Some(20),
        )
        .await
        .unwrap();
    // Insert resolved edge: widget_builder calls render_widget.
    s.insert_edge(
        &child_id,
        &fn_id,
        crate::pg_store::EdgeTarget::from_parts(Some(&tgt_id), Some("render_widget"), None),
        "calls",
    )
    .await
    .unwrap();

    // Resolve scope.
    let ids = s.scope_folder_ids(&proj_name).await.unwrap();
    assert!(!ids.is_empty());

    // search_functions_scoped must find widget_builder.
    let fns = s.search_functions_scoped(&ids, "widget_builder").await.unwrap();
    assert!(
        fns.iter().any(|f| f["name"] == "widget_builder"),
        "expected widget_builder in {:?}",
        fns
    );

    // count_nodes_by_kind_scoped must report at least 2 functions.
    let counts = s.count_nodes_by_kind_scoped(&ids).await.unwrap();
    let fn_count = counts.get("function").copied().unwrap_or(0);
    assert!(fn_count >= 2, "expected >=2 function nodes, got {:?}", counts);

    // get_nodes_scoped must include child nodes.
    let nodes = s.get_nodes_scoped(&ids).await.unwrap();
    assert!(
        nodes.iter().any(|n| n["name"] == "widget_builder"),
        "nodes_scoped missing widget_builder"
    );

    // get_edges_scoped must return the calls edge.
    let edges = s.get_edges_scoped(&ids, "calls").await.unwrap();
    assert!(!edges.is_empty(), "expected >=1 calls edge in scoped result");

    // get_callers_by_name with workspace name: render_widget is called by widget_builder.
    let callers = s.get_callers_by_name(&proj_name, "render_widget").await.unwrap();
    assert!(
        callers.iter().any(|c| c["name"] == "widget_builder"),
        "expected widget_builder as caller of render_widget; got {:?}",
        callers
    );

    // get_callees_by_name with workspace name: widget_builder calls render_widget.
    let callees = s.get_callees_by_name(&proj_name, "widget_builder").await.unwrap();
    assert!(
        callees.iter().any(|c| c["name"] == "render_widget"),
        "expected render_widget as callee of widget_builder; got {:?}",
        callees
    );

    // Cleanup.
    s.delete_nodes_by_folder(&child_id).await.unwrap(); // cascades edges
    s.delete_nodes_by_folder(&root_id).await.unwrap();
    sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = ANY($1::uuid[])")
        .bind(vec![child_id, root_id])
        .execute(s.pool())
        .await
        .unwrap();
    s.delete_workspace(&proj_id).await.unwrap();
    let _ = (fn_id, tgt_id);
}

// ── One repository per checkout (#271) ─────────────────────────────────────
//
// A checkout with no remote used to mint a NEW keyless repository on every
// rescan (nulls never collide), and the reconcile rescans every ~300s: 13,346
// keyless rows for 2 indexed checkouts, 5,618 of them still linked into workspaces,
// which Settings → Workspaces listed as that workspace's repositories.

async fn drop_folder(s: &PgStore, id: &uuid::Uuid) {
    sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = $1")
        .bind(id)
        .execute(s.pool())
        .await
        .unwrap();
}

async fn drop_repository(s: &PgStore, id: &uuid::Uuid) {
    sqlx_core::query::query("DELETE FROM sensei.repositories WHERE id = $1")
        .bind(id)
        .execute(s.pool())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_remote_less_checkout_keeps_one_repository_across_rescans() {
    let s = pg_store().await;
    let fid =
        create_test_folder_unattributed(&s, &format!("keyless-{}", uuid::Uuid::new_v4())).await;

    let first = s.repository_for_checkout(&fid, "keyless", None).await.unwrap();
    s.link_folder_to_repository(&fid, &first).await.unwrap();
    let second = s.repository_for_checkout(&fid, "keyless", None).await.unwrap();

    drop_folder(&s, &fid).await;
    drop_repository(&s, &first).await;
    if second != first {
        drop_repository(&s, &second).await;
    }
    assert_eq!(second, first, "a rescan reuses the checkout's own keyless repository");
}

#[tokio::test]
async fn a_keyed_checkout_resolves_by_its_remote_from_any_folder() {
    let s = pg_store().await;
    let u = uuid::Uuid::new_v4();
    let remote = format!("git@github.com:test/keyed-{u}.git");
    let a = create_test_folder_unattributed(&s, &format!("keyed-a-{u}")).await;
    let b = create_test_folder_unattributed(&s, &format!("keyed-b-{u}")).await;

    let ra = s.repository_for_checkout(&a, "keyed", Some(&remote)).await.unwrap();
    let rb = s.repository_for_checkout(&b, "keyed", Some(&remote)).await.unwrap();

    drop_folder(&s, &a).await;
    drop_folder(&s, &b).await;
    drop_repository(&s, &ra).await;
    assert_eq!(ra, rb, "two clones of one remote are one repository");
}

#[tokio::test]
async fn prune_orphan_keyless_repositories_removes_only_old_unreferenced_keyless_rows() {
    let s = pg_store().await;
    let u = uuid::Uuid::new_v4();
    let mk = |key: Option<String>, name: String| {
        let s = s.clone();
        async move {
            let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
                "INSERT INTO sensei.repositories(repo_key, name) VALUES($1, $2) RETURNING id",
            )
            .bind(key)
            .bind(name)
            .fetch_one(s.pool())
            .await
            .unwrap();
            id
        }
    };
    let orphan = mk(None, format!("orphan-{u}")).await;
    let referenced = mk(None, format!("referenced-{u}")).await;
    let keyed = mk(Some(format!("github.com/test/keyed-orphan-{u}")), format!("keyed-{u}")).await;
    let fresh = mk(None, format!("fresh-{u}")).await;
    let fid = create_test_folder_unattributed(&s, &format!("prune-ref-{u}")).await;
    s.link_folder_to_repository(&fid, &referenced).await.unwrap();
    sqlx_core::query::query(
        "UPDATE sensei.repositories SET created_at = now() - interval '10 minutes' WHERE id = ANY($1)",
    )
    .bind(vec![orphan, referenced, keyed])
    .execute(s.pool())
    .await
    .unwrap();

    s.prune_orphan_keyless_repositories(60).await.unwrap();
    let left: Vec<uuid::Uuid> = sqlx_core::query_as::query_as::<_, (uuid::Uuid,)>(
        "SELECT id FROM sensei.repositories WHERE id = ANY($1)",
    )
    .bind(vec![orphan, referenced, keyed, fresh])
    .fetch_all(s.pool())
    .await
    .unwrap()
    .into_iter()
    .map(|(id,)| id)
    .collect();

    drop_folder(&s, &fid).await;
    for id in [orphan, referenced, keyed, fresh] {
        drop_repository(&s, &id).await;
    }
    assert!(!left.contains(&orphan), "an old keyless repository no folder references is pruned");
    assert!(left.contains(&referenced), "a keyless repository a folder references is kept");
    assert!(left.contains(&keyed), "a keyed repository is kept: it carries identity and history");
    assert!(left.contains(&fresh), "a keyless repository inside the grace may be mid-link");
}

/// A repository whose parsed code is entirely tests is a Quality repository
/// (#269, #271 item 3). Only when no role is set: a chosen role is never
/// overridden, and a repository with no code is not "all tests".
#[tokio::test]
async fn a_repository_whose_code_is_all_tests_is_tagged_quality() {
    let s = pg_store().await;
    let u = uuid::Uuid::new_v4();
    let only_tests = create_test_folder_unattributed(&s, &format!("q-tests-{u}")).await;
    let mixed = create_test_folder_unattributed(&s, &format!("q-mixed-{u}")).await;
    let chosen = create_test_folder_unattributed(&s, &format!("q-chosen-{u}")).await;
    let empty = create_test_folder_unattributed(&s, &format!("q-empty-{u}")).await;
    for (fid, test_only) in [(only_tests, true), (mixed, false), (chosen, true)] {
        let t = s
            .seed_node(&fid, "function", "it_works", "tests/a.spec.ts", None, None, None, None)
            .await
            .unwrap();
        sqlx_core::query::query("UPDATE sensei.nodes SET is_test = true WHERE id = $1")
            .bind(t)
            .execute(s.pool())
            .await
            .unwrap();
        if !test_only {
            s.seed_node(&fid, "function", "real", "src/a.ts", None, None, None, None)
                .await
                .unwrap();
        }
    }
    s.update_folder_role(&chosen, Some("library")).await.unwrap();

    let assigned = s.assign_quality_roles(&[only_tests, mixed, chosen, empty]).await.unwrap();
    let roles: Vec<(uuid::Uuid, Option<String>)> = sqlx_core::query_as::query_as(
        "SELECT id, role::text FROM sensei.folders WHERE id = ANY($1)",
    )
    .bind(vec![only_tests, mixed, chosen, empty])
    .fetch_all(s.pool())
    .await
    .unwrap();
    let role = |id: uuid::Uuid| roles.iter().find(|(f, _)| *f == id).and_then(|(_, r)| r.clone());

    for fid in [only_tests, mixed, chosen, empty] {
        drop_folder(&s, &fid).await;
    }
    assert_eq!(assigned, 1);
    assert_eq!(role(only_tests).as_deref(), Some("quality"), "all tests, no role → quality");
    assert_eq!(role(mixed), None, "real code beside tests is not a quality repository");
    assert_eq!(role(chosen).as_deref(), Some("library"), "a chosen role is never overridden");
    assert_eq!(role(empty), None, "no code is not 'all tests'");
}

/// #541 fix 2: the rules resolver must see only TOP-LEVEL anchors — a nested
/// subtree is not a second repo, and structural `folder` rows never are. Each
/// row carries its repository so the resolver can count distinct repos.
#[tokio::test]
async fn get_workspace_top_level_repos_excludes_nested_anchors() {
    let s = PgStore::test_store().await;
    let uniq = uuid::Uuid::new_v4().to_string();
    let ws = s.create_workspace(&format!("_test:toplevel:{uniq}"), None, None).await.unwrap();
    let root = format!("/_test/toplevel-{uniq}");
    let (one, _) = create_test_repo_folder(
        &s,
        "one",
        &format!("{root}/one"),
        &format!("test/tl-{uniq}/one"),
        "git",
    )
    .await;
    let (nested, _) = create_test_repo_folder(
        &s,
        "nested",
        &format!("{root}/one/nested"),
        &format!("test/tl-{uniq}/nested"),
        "subtree",
    )
    .await;
    let (two, _) = create_test_repo_folder(
        &s,
        "two",
        &format!("{root}/two"),
        &format!("test/tl-{uniq}/two"),
        "git",
    )
    .await;
    let (docs, _) = create_test_repo_folder(
        &s,
        "docs",
        &format!("{root}/one/docs"),
        &format!("test/tl-{uniq}/one"),
        "folder",
    )
    .await;
    for fid in [&one, &nested, &two, &docs] {
        s.set_folder_workspace(fid, &ws, "root", None).await.unwrap();
    }

    let tops = s.get_workspace_top_level_repos(&ws).await.unwrap();
    let names: Vec<String> =
        tops.iter().filter_map(|r| r["name"].as_str().map(str::to_string)).collect();
    assert_eq!(
        names,
        vec!["one".to_string(), "two".to_string()],
        "nested subtree + structural folder excluded"
    );
    assert!(
        tops.iter().all(|r| r.get("repository_id").and_then(|v| v.as_str()).is_some()),
        "each top-level row carries its repository"
    );
    assert_ne!(
        tops[0]["repository_id"], tops[1]["repository_id"],
        "the two tops are distinct repositories"
    );

    for fid in [&one, &nested, &two, &docs] {
        drop_folder(&s, fid).await;
    }
    s.delete_workspace(&ws).await.ok();
}

/// #541 fix 3: same-name repos at non-nested paths must NOT reuse one
/// workspace — mint a distinct row (identity is the path). Reuse happens only
/// when the new path nests with (either direction, incl. equality) an
/// existing anchor of a same-name workspace.
#[tokio::test]
async fn get_or_create_workspace_for_repo_splits_non_nested_same_name_repos() {
    let s = PgStore::test_store().await;
    let uniq = uuid::Uuid::new_v4().to_string();
    let name = format!("_test:split:{uniq}");
    let root_a = format!("/_test/split-{uniq}/a/dup");
    let root_b = format!("/_test/split-{uniq}/b/dup");

    // First repo mints.
    let (w1, created1) = s.get_or_create_workspace_for_repo(&name, &root_a).await.unwrap();
    assert!(created1, "first repo mints its workspace");
    let (fa, _) =
        create_test_repo_folder(&s, "dup", &root_a, &format!("test/split-{uniq}/a"), "git").await;
    s.set_folder_workspace(&fa, &w1, "root", None).await.unwrap();

    // A non-nested same-name repo mints a DISTINCT workspace.
    let (w2, created2) = s.get_or_create_workspace_for_repo(&name, &root_b).await.unwrap();
    assert!(created2, "non-nested same-name repo must not reuse");
    assert_ne!(w1, w2, "distinct rows for distinct paths");
    let (fb, _) =
        create_test_repo_folder(&s, "dup", &root_b, &format!("test/split-{uniq}/b"), "git").await;
    s.set_folder_workspace(&fb, &w2, "root", None).await.unwrap();

    // Re-scan (equal path) reuses its own workspace — never the other's.
    let (again_a, created3) = s.get_or_create_workspace_for_repo(&name, &root_a).await.unwrap();
    assert_eq!((again_a, created3), (w1, false));
    let (again_b, created4) = s.get_or_create_workspace_for_repo(&name, &root_b).await.unwrap();
    assert_eq!((again_b, created4), (w2, false));
    // Nested-under reuses the enclosing workspace ...
    let (nested, created5) =
        s.get_or_create_workspace_for_repo(&name, &format!("{root_a}/sub")).await.unwrap();
    assert_eq!((nested, created5), (w1, false), "nested-under reuses the enclosing workspace");
    // ... and an enclosing path reuses the nested one.
    let enclosing = format!("/_test/split-{uniq}/a");
    let (outer, created6) = s.get_or_create_workspace_for_repo(&name, &enclosing).await.unwrap();
    assert_eq!((outer, created6), (w1, false), "enclosing path reuses the nested workspace");

    // Each workspace holds exactly its own repo.
    let repos1 = s.get_workspace_repos(&w1).await.unwrap();
    assert_eq!(repos1.len(), 1);
    assert_eq!(repos1[0]["path"], root_a);
    let repos2 = s.get_workspace_repos(&w2).await.unwrap();
    assert_eq!(repos2.len(), 1);
    assert_eq!(repos2[0]["path"], root_b);

    drop_folder(&s, &fa).await;
    drop_folder(&s, &fb).await;
    s.delete_workspace(&w1).await.ok();
    s.delete_workspace(&w2).await.ok();
}

/// #541 fix 4: merged = >1 distinct top-level repository AND the same-name
/// collision signature (>1 top-level anchor sharing the workspace's name).
/// Opt-in multi-repo grouping and one-repo checkouts are NOT merged.
#[tokio::test]
async fn detect_merged_workspaces_finds_same_name_collision_only() {
    let s = PgStore::test_store().await;
    let uniq = uuid::Uuid::new_v4().to_string();

    // Merged: two same-name anchors, distinct repos, one workspace — the
    // workspace carries the colliding folder name (as `website` does live).
    let mname = format!("mgsite-{uniq}");
    let mw = s.create_workspace(&mname, None, None).await.unwrap();
    let (ma, _) = create_test_repo_folder(
        &s,
        &mname,
        &format!("/_test/mg-{uniq}/a/site"),
        &format!("test/mg-{uniq}/a"),
        "git",
    )
    .await;
    let (mb, _) = create_test_repo_folder(
        &s,
        &mname,
        &format!("/_test/mg-{uniq}/b/site"),
        &format!("test/mg-{uniq}/b"),
        "git",
    )
    .await;
    s.set_folder_workspace(&ma, &mw, "root", None).await.unwrap();
    s.set_folder_workspace(&mb, &mw, "root", None).await.unwrap();

    // Opt-in grouping: two DIFFERENT-name anchors, distinct repos — untouched.
    let gname = format!("_test:grouped:{uniq}");
    let gw = s.create_workspace(&gname, None, None).await.unwrap();
    let (ga, _) = create_test_repo_folder(
        &s,
        "frontend",
        &format!("/_test/mg-{uniq}/fe"),
        &format!("test/mg-{uniq}/fe"),
        "git",
    )
    .await;
    let (gb, _) = create_test_repo_folder(
        &s,
        "backend",
        &format!("/_test/mg-{uniq}/be"),
        &format!("test/mg-{uniq}/be"),
        "git",
    )
    .await;
    s.set_folder_workspace(&ga, &gw, "root", None).await.unwrap();
    s.set_folder_workspace(&gb, &gw, "root", None).await.unwrap();

    // One repo, two checkouts — untouched.
    let cname = format!("_test:checkout:{uniq}");
    let cw = s.create_workspace(&cname, None, None).await.unwrap();
    let crepo = format!("test/mg-{uniq}/co");
    let (ca, _) =
        create_test_repo_folder(&s, "co", &format!("/_test/mg-{uniq}/c1/co"), &crepo, "git").await;
    let (cb, _) =
        create_test_repo_folder(&s, "co", &format!("/_test/mg-{uniq}/c2/co"), &crepo, "git").await;
    s.set_folder_workspace(&ca, &cw, "root", None).await.unwrap();
    s.set_folder_workspace(&cb, &cw, "root", None).await.unwrap();

    // Contains-style: detection is global and the clone may hold other
    // tests' rows; scope every assertion to this test's unique names.
    let merged = s.detect_merged_workspaces().await.unwrap();
    let names: Vec<String> =
        merged.iter().filter_map(|m| m["name"].as_str().map(str::to_string)).collect();
    assert!(names.contains(&mname), "the same-name collision is merged: {names:?}");
    assert!(!names.contains(&gname), "opt-in grouping is not merged: {names:?}");
    assert!(!names.contains(&cname), "one-repo checkouts are not merged: {names:?}");
    let mine = merged.iter().find(|m| m["name"] == mname).unwrap();
    assert_eq!(mine["id"], serde_json::json!(mw.to_string()));
    assert_eq!(mine["repos"], 2);

    for fid in [&ma, &mb, &ga, &gb, &ca, &cb] {
        drop_folder(&s, fid).await;
    }
    for w in [&mw, &gw, &cw] {
        s.delete_workspace(w).await.ok();
    }
}

/// #541 fix 4: the heal splits a merged workspace one-per-top-level-repo.
/// Nested anchors follow their enclosing root, sessions follow their folder's
/// repo, memories stay with the survivor. Idempotent.
#[tokio::test]
async fn heal_merged_workspaces_splits_one_per_repo_nested_follows() {
    let s = PgStore::test_store().await;
    let uniq = uuid::Uuid::new_v4().to_string();
    // The workspace carries the colliding folder name (as `website` does live).
    let name = format!("healsite-{uniq}");
    let ws = s.create_workspace(&name, None, None).await.unwrap();
    let root_a = format!("/_test/heal-{uniq}/a/site");
    let root_b = format!("/_test/heal-{uniq}/b/site");
    let repo_a = format!("test/heal-{uniq}/a");
    let repo_b = format!("test/heal-{uniq}/b");
    let repo_sub = format!("test/heal-{uniq}/sub");
    // Repo A: root + nested own-repo subtree + structural docs.
    let (fa, _) = create_test_repo_folder(&s, &name, &root_a, &repo_a, "git").await;
    let (fsub, _) =
        create_test_repo_folder(&s, "sub", &format!("{root_a}/sub"), &repo_sub, "subtree").await;
    let (fdocs, _) =
        create_test_repo_folder(&s, "docs", &format!("{root_a}/docs"), &repo_a, "folder").await;
    // Repo B: root.
    let (fb, _) = create_test_repo_folder(&s, &name, &root_b, &repo_b, "git").await;
    for fid in [&fa, &fsub, &fdocs, &fb] {
        s.set_folder_workspace(fid, &ws, "root", None).await.unwrap();
    }
    // One session per repo + one workspace memory.
    let (sess_a,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO activity.sessions(folder_id, workspace_id, task) VALUES($1, $2, $3) RETURNING id",
    )
    .bind(fa)
    .bind(ws)
    .bind(format!("_test:heal-sess-a:{uniq}"))
    .fetch_one(s.pool())
    .await
    .unwrap();
    let (sess_b,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO activity.sessions(folder_id, workspace_id, task) VALUES($1, $2, $3) RETURNING id",
    )
    .bind(fb)
    .bind(ws)
    .bind(format!("_test:heal-sess-b:{uniq}"))
    .fetch_one(s.pool())
    .await
    .unwrap();
    let mem = s
        .insert_memory(&crate::pg_store::InsertMemory {
            workspace_id: Some(ws),
            scope: "workspace".to_string(),
            scope_filter: None,
            mtype: "convention".to_string(),
            title: format!("_test:heal-mem:{uniq}"),
            content: "always foo".to_string(),
            impact: None,
            tags: Vec::new(),
            triage_signal: None,
            status: "active".to_string(),
            namespace_id: None,
            enforcement: None,
            origin: Some("learned".to_string()),
            source_id: None,
            spine_slot: None,
            feature: None,
        })
        .await
        .unwrap();

    async fn sole(s: &PgStore, fid: &uuid::Uuid) -> uuid::Uuid {
        let (w,): (Option<uuid::Uuid>,) = sqlx_core::query_as::query_as(
            "SELECT sensei.sole_workspace_of(id) FROM sensei.folders WHERE id = $1",
        )
        .bind(fid)
        .fetch_one(s.pool())
        .await
        .unwrap();
        w.unwrap()
    }

    let n = s.heal_merged_workspaces().await.unwrap();
    assert!(n >= 1, "our merged workspace was split");
    let ids: Vec<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
        "SELECT id FROM sensei.workspaces WHERE name = $1 ORDER BY id",
    )
    .bind(&name)
    .fetch_all(s.pool())
    .await
    .unwrap();
    assert_eq!(ids.len(), 2, "one workspace per top-level repo");
    async fn ws_of(s: &PgStore, sess: &uuid::Uuid) -> uuid::Uuid {
        let (w,): (Option<uuid::Uuid>,) = sqlx_core::query_as::query_as(
            "SELECT workspace_id FROM activity.sessions WHERE id = $1",
        )
        .bind(sess)
        .fetch_one(s.pool())
        .await
        .unwrap();
        w.unwrap()
    }
    // The repos parted: A (root + subtree + docs) in one, B in the other.
    let wa = sole(&s, &fa).await;
    let wb = sole(&s, &fb).await;
    assert_ne!(wa, wb, "the two repos no longer share a workspace");
    assert!(wa == ws || wb == ws, "the survivor keeps the original id");
    assert_eq!(sole(&s, &fsub).await, wa, "nested subtree follows its root");
    assert_eq!(sole(&s, &fdocs).await, wa, "structural docs follow their repo");
    // Sessions follow their folder's repo; the memory stays with the survivor.
    assert_eq!(ws_of(&s, &sess_a).await, wa);
    assert_eq!(ws_of(&s, &sess_b).await, wb);
    let (mem_ws,): (Option<uuid::Uuid>,) =
        sqlx_core::query_as::query_as("SELECT workspace_id FROM sensei.memories WHERE id = $1")
            .bind(mem)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(mem_ws, Some(ws), "memories stay with the survivor");

    // Idempotent: a second run splits nothing of ours.
    s.heal_merged_workspaces().await.unwrap();
    let (count,): (i64,) =
        sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.workspaces WHERE name = $1")
            .bind(&name)
            .fetch_one(s.pool())
            .await
            .unwrap();
    assert_eq!(count, 2, "re-run is a no-op for our rows");

    for sess in [&sess_a, &sess_b] {
        sqlx_core::query::query("DELETE FROM activity.sessions WHERE id = $1")
            .bind(sess)
            .execute(s.pool())
            .await
            .unwrap();
    }
    sqlx_core::query::query("DELETE FROM sensei.memories WHERE id = $1")
        .bind(mem)
        .execute(s.pool())
        .await
        .unwrap();
    for fid in [&fa, &fsub, &fdocs, &fb] {
        drop_folder(&s, fid).await;
    }
    for (wid,) in &ids {
        s.delete_workspace(wid).await.ok();
    }
}

/// The daily community refresh runs once per checkout, not once per directory.
/// Files and nodes hang off the checkout row only; a subfolder row owns none,
/// so a task for it is a no-op that still costs a prune over `sensei.nodes`.
/// Live 2026-11-30: 14,569 such tasks queued ahead of a lane's manifests, which
/// waited 52 minutes (26,917 indexed subfolder rows, none owning a file).
///
/// Breaking mutation: drop the `kind` filter — every subfolder is queued again.
#[tokio::test]
async fn the_community_refresh_lists_checkouts_not_their_subfolders() {
    let s = pg_store().await;
    let uid = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    let (ws, checkout) = create_test_workspace_and_folder(&s, &format!("crf_{uid}")).await;
    let checkout_abs = format!("/_test/crf_{uid}");
    let (sub, _) = create_test_repo_folder(
        &s,
        &format!("crf_{uid}"),
        &format!("{checkout_abs}/src"),
        &format!("test/crf_{uid}"),
        "folder",
    )
    .await;
    for f in [&checkout, &sub] {
        s.update_folder_status(f, "indexed").await.unwrap();
    }

    let paths = s.checkouts_due_for_community_refresh(&ws).await.unwrap();
    assert_eq!(paths, vec![checkout_abs], "only the checkout is detected");

    for f in [&sub, &checkout] {
        drop_folder(&s, f).await;
    }
    s.delete_workspace(&ws).await.ok();
}

/// The daily refresh skips a checkout whose graph has not changed since its
/// last detection: no file parsed after it, no community member removed. Live
/// 2026-11-30: every indexed checkout was re-detected daily with no freshness
/// check, each pass pruning stubs over `sensei.nodes` and re-running label
/// propagation on an unchanged graph.
///
/// Breaking mutations: drop the parse check (an edited checkout keeps stale
/// communities); drop the member count (a deleted file's nodes leave the
/// communities counting members that are gone).
#[tokio::test]
async fn the_community_refresh_skips_a_checkout_unchanged_since_its_last_detection() {
    let s = pg_store().await;
    let uid = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    let (ws, checkout) = create_test_workspace_and_folder(&s, &format!("crs_{uid}")).await;
    let abs = format!("/_test/crs_{uid}");
    s.update_folder_status(&checkout, "indexed").await.unwrap();
    let mut nodes = vec![];
    for f in ["src/a.rs", "src/b.rs"] {
        let n = crate::pg_store::test_support::seed_node(
            &s,
            &checkout,
            "function",
            f,
            f,
            None,
            None,
            Some(1),
            Some(2),
        )
        .await
        .unwrap();
        s.mark_file_parsed(&checkout, f).await.unwrap();
        nodes.push(n);
    }
    let due = || async { s.checkouts_due_for_community_refresh(&ws).await.unwrap() };
    assert_eq!(due().await, vec![abs.clone()], "never detected");

    let detect = || async {
        s.replace_communities_for_folder(
            &checkout,
            &[crate::pg_store::CommunityAssignment {
                community_id: 1,
                label: "c".into(),
                member_node_ids: nodes.clone(),
                god_node_ids: vec![nodes[0]],
            }],
        )
        .await
        .unwrap();
    };
    detect().await;
    assert!(due().await.is_empty(), "unchanged since detection");

    s.mark_file_parsed(&checkout, "src/a.rs").await.unwrap();
    assert_eq!(due().await, vec![abs.clone()], "a file parsed after detection");

    detect().await;
    assert!(due().await.is_empty(), "detected again");
    s.delete_nodes_by_file(&checkout, "src/b.rs").await.unwrap();
    assert_eq!(due().await, vec![abs.clone()], "a member's node was removed");

    drop_folder(&s, &checkout).await;
    s.delete_workspace(&ws).await.ok();
}

// ── Membership provenance + scan reconciliation (#14) ─────────────────────

/// Memberships of one repository as (workspace_id, source) pairs.
async fn memberships_of(s: &PgStore, repo: &uuid::Uuid) -> Vec<(uuid::Uuid, String)> {
    sqlx_core::query_as::query_as(
        "SELECT workspace_id, source FROM sensei.repositories_in_workspaces \
         WHERE repository_id = $1 ORDER BY workspace_id",
    )
    .bind(repo)
    .fetch_all(s.pool())
    .await
    .unwrap()
}

/// Two bare workspaces + one repository-bearing folder, linked to NOTHING.
/// `create_test_workspace_and_folder` is deliberately not used: it
/// pre-links via `set_folder_workspace` (a manual row), which would poison
/// the provenance assertions below.
async fn membership_fixtures(
    s: &PgStore,
    tag: &str,
) -> (uuid::Uuid, uuid::Uuid, uuid::Uuid, uuid::Uuid) {
    let a = s.create_workspace(&format!("memb-{tag}-a"), None, None).await.unwrap();
    let b = s.create_workspace(&format!("memb-{tag}-b"), None, None).await.unwrap();
    let (folder, repo) = create_test_repo_folder(
        s,
        &format!("memb{tag}"),
        &format!("/_test/memb-{tag}/repo"),
        &format!("test/memb-{tag}"),
        "git",
    )
    .await;
    (a, b, folder, repo)
}

async fn drop_membership_fixtures(s: &PgStore, folder: &uuid::Uuid, workspaces: &[uuid::Uuid]) {
    drop_folder(s, folder).await;
    for w in workspaces {
        s.delete_workspace(w).await.ok();
    }
}

#[tokio::test]
async fn scan_reconcile_flip_leaves_only_the_new_workspace() {
    let s = pg_store().await;
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let (a, b, folder, repo) = membership_fixtures(&s, &tag).await;

    let removed = s.reconcile_scan_membership_for_repository(&repo, &a).await.unwrap();
    assert!(removed.is_empty(), "first scan removes nothing: {removed:?}");
    assert_eq!(memberships_of(&s, &repo).await, vec![(a, "scan".to_string())]);

    // The flip A → B: A is taken away, B remains, and the caller is told.
    let removed = s.reconcile_scan_membership_for_repository(&repo, &b).await.unwrap();
    assert_eq!(removed, vec![a], "flip reports the workspace it removed the repo from");
    assert_eq!(memberships_of(&s, &repo).await, vec![(b, "scan".to_string())]);
    assert_eq!(s.workspace_membership_count(&a).await.unwrap(), 0);
    assert_eq!(s.workspace_membership_count(&b).await.unwrap(), 1);

    // The folder form (repo_scan path) reconciles identically.
    let removed = s.reconcile_scan_membership_for_folder(&folder, &a).await.unwrap();
    assert_eq!(removed, vec![b]);
    assert_eq!(memberships_of(&s, &repo).await, vec![(a, "scan".to_string())]);

    drop_membership_fixtures(&s, &folder, &[a, b]).await;
}

#[tokio::test]
async fn manual_membership_survives_scan_flip() {
    let s = pg_store().await;
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let (a, b, folder, repo) = membership_fixtures(&s, &tag).await;

    s.link_workspace_repository(&a, &repo).await.unwrap(); // manual
    let removed = s.reconcile_scan_membership_for_repository(&repo, &b).await.unwrap();
    assert!(removed.is_empty(), "a manual membership is never reconciled away");

    let mut expected = vec![(a, "manual".to_string()), (b, "scan".to_string())];
    expected.sort();
    assert_eq!(memberships_of(&s, &repo).await, expected);

    drop_membership_fixtures(&s, &folder, &[a, b]).await;
}

#[tokio::test]
async fn manual_link_upgrades_scan_row_so_it_survives_flip() {
    let s = pg_store().await;
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let (a, b, folder, repo) = membership_fixtures(&s, &tag).await;

    s.reconcile_scan_membership_for_repository(&repo, &a).await.unwrap(); // scan row
    s.link_workspace_repository(&a, &repo).await.unwrap(); // manual upgrade

    let removed = s.reconcile_scan_membership_for_repository(&repo, &b).await.unwrap();
    assert!(removed.is_empty(), "the upgraded row must not flip away: {removed:?}");

    let mut expected = vec![(a, "manual".to_string()), (b, "scan".to_string())];
    expected.sort();
    assert_eq!(memberships_of(&s, &repo).await, expected);

    drop_membership_fixtures(&s, &folder, &[a, b]).await;
}

#[tokio::test]
async fn scan_link_never_downgrades_manual_row() {
    let s = pg_store().await;
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let (a, b, folder, repo) = membership_fixtures(&s, &tag).await;

    s.link_workspace_repository(&a, &repo).await.unwrap(); // manual
    s.link_workspace_repository_with_source(&a, &repo, WorkspaceMembershipSource::Scan)
        .await
        .unwrap(); // must NOT downgrade

    let removed = s.reconcile_scan_membership_for_repository(&repo, &b).await.unwrap();
    assert!(removed.is_empty(), "downgraded-to-scan row would have flipped: {removed:?}");

    let mut expected = vec![(a, "manual".to_string()), (b, "scan".to_string())];
    expected.sort();
    assert_eq!(memberships_of(&s, &repo).await, expected);

    drop_membership_fixtures(&s, &folder, &[a, b]).await;
}

#[tokio::test]
async fn unlink_workspace_repository_reports_what_it_removed() {
    let s = pg_store().await;
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let (a, b, folder, repo) = membership_fixtures(&s, &tag).await;

    s.link_workspace_repository(&a, &repo).await.unwrap();
    assert!(s.unlink_workspace_repository(&a, &repo).await.unwrap(), "first unlink removes");
    assert!(memberships_of(&s, &repo).await.is_empty(), "row is gone");
    assert!(
        !s.unlink_workspace_repository(&a, &repo).await.unwrap(),
        "second unlink finds nothing and says so"
    );

    drop_membership_fixtures(&s, &folder, &[a, b]).await;
}

#[tokio::test]
async fn unlink_for_folder_resolves_and_misses_cleanly() {
    let s = pg_store().await;
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let (a, b, folder, repo) = membership_fixtures(&s, &tag).await;

    s.link_workspace_repository_for_folder(&folder, &a).await.unwrap();
    assert_eq!(memberships_of(&s, &repo).await, vec![(a, "manual".to_string())]);
    assert!(s.unlink_workspace_repository_for_folder(&folder, &a).await.unwrap());
    assert!(memberships_of(&s, &repo).await.is_empty());
    assert!(!s.unlink_workspace_repository_for_folder(&folder, &a).await.unwrap());

    // A folder carrying no repository unlinks nothing — false, not an error.
    let stray = create_test_folder_unattributed(&s, &format!("memb-{tag}-stray")).await;
    assert!(!s.unlink_workspace_repository_for_folder(&stray, &a).await.unwrap());
    drop_folder(&s, &stray).await;

    drop_membership_fixtures(&s, &folder, &[a, b]).await;
}

#[tokio::test]
async fn merge_and_split_carry_membership_source() {
    let s = pg_store().await;
    let uniq = uuid::Uuid::new_v4().simple().to_string();

    // ── Merge half: carried rows keep source; a pair on both sides with
    // either side manual resolves to manual.
    let src = s.create_workspace(&format!("memb-{uniq}-src"), None, None).await.unwrap();
    let tgt = s.create_workspace(&format!("memb-{uniq}-tgt"), None, None).await.unwrap();
    let (f1, r1) = create_test_repo_folder(
        &s,
        &format!("memb{uniq}one"),
        &format!("/_test/memb-{uniq}/one"),
        &format!("test/memb-{uniq}/one"),
        "git",
    )
    .await;
    let (f2, r2) = create_test_repo_folder(
        &s,
        &format!("memb{uniq}two"),
        &format!("/_test/memb-{uniq}/two"),
        &format!("test/memb-{uniq}/two"),
        "git",
    )
    .await;
    // r1: manual in src, scan in tgt (conflict → manual must win).
    s.link_workspace_repository(&src, &r1).await.unwrap();
    s.link_workspace_repository_with_source(&tgt, &r1, WorkspaceMembershipSource::Scan)
        .await
        .unwrap();
    // r2: scan in src only (carries across as scan).
    s.link_workspace_repository_with_source(&src, &r2, WorkspaceMembershipSource::Scan)
        .await
        .unwrap();

    s.merge_workspaces(&src, &tgt).await.unwrap();

    let mut got = memberships_of(&s, &r1).await;
    got.retain(|(w, _)| *w == tgt);
    assert_eq!(got, vec![(tgt, "manual".to_string())], "merge conflict: manual wins");
    assert_eq!(
        memberships_of(&s, &r2).await,
        vec![(tgt, "scan".to_string())],
        "carried scan row keeps its source"
    );
    drop_folder(&s, &f1).await;
    drop_folder(&s, &f2).await;
    s.delete_workspace(&tgt).await.ok();

    // ── Split half: a same-name merged workspace (two repos, one scan +
    // one manual row) heals into two workspaces; sources ride along.
    let mname = format!("mgsrc-{uniq}");
    let mw = s.create_workspace(&mname, None, None).await.unwrap();
    let (fa, ra) = create_test_repo_folder(
        &s,
        &mname,
        &format!("/_test/memb-{uniq}/sa/site"),
        &format!("test/memb-{uniq}/sa"),
        "git",
    )
    .await;
    let (fb, rb) = create_test_repo_folder(
        &s,
        &mname,
        &format!("/_test/memb-{uniq}/sb/site"),
        &format!("test/memb-{uniq}/sb"),
        "git",
    )
    .await;
    s.link_workspace_repository_with_source(&mw, &ra, WorkspaceMembershipSource::Scan)
        .await
        .unwrap();
    s.link_workspace_repository(&mw, &rb).await.unwrap(); // manual

    s.heal_merged_workspaces().await.unwrap();

    let ma = memberships_of(&s, &ra).await;
    let mb = memberships_of(&s, &rb).await;
    assert_eq!(ma.len(), 1, "scan repo ends in exactly one workspace: {ma:?}");
    assert_eq!(ma[0].1, "scan", "split row keeps the scan source");
    assert_eq!(mb.len(), 1, "manual repo ends in exactly one workspace: {mb:?}");
    assert_eq!(mb[0].1, "manual", "split row keeps the manual source");
    assert_ne!(ma[0].0, mb[0].0, "the heal split them into distinct workspaces");

    drop_folder(&s, &fa).await;
    drop_folder(&s, &fb).await;
    s.delete_workspace(&ma[0].0).await.ok();
    s.delete_workspace(&mb[0].0).await.ok();
    s.delete_workspace(&mw).await.ok();
}

#[tokio::test]
async fn workspace_for_repository_path_prefers_junction_and_unlink_removes_it() {
    let s = pg_store().await;
    let suffix = format!("prec_{}", uuid::Uuid::new_v4());
    let (ws, fid) = create_test_workspace_and_folder(&s, &suffix).await;
    let (abs_path,): (String,) =
        sqlx_core::query_as::query_as("SELECT abs_path FROM sensei.folders WHERE id = $1")
            .bind(fid)
            .fetch_one(s.pool())
            .await
            .unwrap();
    let (rid,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO sensei.repositories (repo_key, name) VALUES ($1, 'prec') RETURNING id",
    )
    .bind(format!("github.com/test/prec-{}", uuid::Uuid::new_v4()))
    .fetch_one(s.pool())
    .await
    .unwrap();
    sqlx_core::query::query("UPDATE sensei.folders SET repository_id = $2 WHERE id = $1")
        .bind(fid)
        .bind(rid)
        .execute(s.pool())
        .await
        .unwrap();

    // No junction row yet: scan-derived grouping applies (None).
    assert_eq!(s.workspace_for_repository_path(&abs_path).await.unwrap(), None);

    assert!(s.link_repository_to_workspace(&ws, &rid, "manual").await.unwrap());
    assert_eq!(
        s.workspace_for_repository_path(&abs_path).await.unwrap(),
        Some(ws),
        "stored membership wins over scan-derived grouping"
    );

    assert!(s.unlink_repository_from_workspace(&ws, &rid).await.unwrap());
    assert_eq!(s.workspace_for_repository_path(&abs_path).await.unwrap(), None);
    assert!(
        !s.unlink_repository_from_workspace(&ws, &rid).await.unwrap(),
        "a second unlink finds nothing to remove"
    );

    sqlx_core::query::query("DELETE FROM sensei.repositories WHERE id = $1")
        .bind(rid)
        .execute(s.pool())
        .await
        .unwrap();
    drop_folder(&s, &fid).await;
    s.delete_workspace(&ws).await.ok();
}

#[tokio::test]
async fn tracker_task_refs_for_workspace_returns_live_tasks_only() {
    let s = pg_store().await;
    let suffix = format!("refs_{}", uuid::Uuid::new_v4());
    let (ws, fid) = create_test_workspace_and_folder(&s, &suffix).await;
    let other = s.create_workspace(&format!("_test:{suffix}_other"), None, None).await.unwrap();
    let tid = insert_tracker(&s, ws, "https://jira.example.com", "AUTH", "svc-refs").await.unwrap();
    let (other_tid,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO sensei.trackers (workspace_id, kind, base_url, account, external_scope, board_ref, secret_service) \
         VALUES ($1, 'github', 'https://github.com', 'dev@example.com', '', '', 'svc-refs') RETURNING id",
    )
    .bind(other)
    .fetch_one(s.pool())
    .await
    .unwrap();
    for (tracker, key, removed) in
        [(tid, "AUTH-1", false), (tid, "AUTH-2", true), (other_tid, "x/y#1", false)]
    {
        sqlx_core::query::query(
            "INSERT INTO sensei.tracker_tasks (tracker_id, external_id, key, summary, removed_at) \
             VALUES ($1, $2, $3, 'sum', CASE WHEN $4 THEN now() END)",
        )
        .bind(tracker)
        .bind(key)
        .bind(key)
        .bind(removed)
        .execute(s.pool())
        .await
        .unwrap();
    }

    let rows = s.tracker_task_refs_for_workspace(ws).await.unwrap();
    assert_eq!(rows.len(), 1, "tombstoned and other-workspace tasks excluded: {rows:?}");
    assert_eq!(rows[0].key, "AUTH-1");
    assert_eq!(rows[0].provider, "jira");
    assert_eq!(rows[0].base_url, "https://jira.example.com");

    sqlx_core::query::query("DELETE FROM sensei.trackers WHERE id = ANY($1)")
        .bind([tid, other_tid])
        .execute(s.pool())
        .await
        .unwrap();
    drop_folder(&s, &fid).await;
    s.delete_workspace(&ws).await.ok();
    s.delete_workspace(&other).await.ok();
}
