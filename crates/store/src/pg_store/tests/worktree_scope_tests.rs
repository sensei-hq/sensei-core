//! Phase 2 of `add-worktree-overlay-index`: one checkout per repository store
//! in a workspace scope, and a worktree read when it is the one asked for.
//!
//! Live before this: the function `is_checkout` came back 9 times from one
//! workspace search — once from the main checkout and once from each linked
//! worktree, because every checkout shares the repository and so the workspace.
use super::*;

struct Fixture {
    workspace: String,
    main: uuid::Uuid,
    main_child: uuid::Uuid,
    lane: uuid::Uuid,
    lane_child: uuid::Uuid,
    lane_abs: String,
    lane_name: String,
    watch: uuid::Uuid,
    workspace_id: uuid::Uuid,
}

/// A workspace whose repository has a main checkout and one linked worktree,
/// each with a subfolder. `main_indexed = false` leaves the main checkout out,
/// as when it sits outside every watch root.
async fn fixture(s: &PgStore, main_indexed: bool) -> Fixture {
    let uid = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    let workspace = format!("_test:wtscope:{uid}");
    let workspace_id = s.create_workspace(&workspace, None, None).await.unwrap();
    let base = format!("/_test/wtscope_{uid}");
    let watch =
        s.add_watch_root(&base, &format!("wtscope_{uid}"), &serde_json::json!([])).await.unwrap();
    let store = format!("{base}/main/.git");

    let main_abs = format!("{base}/main");
    let main_name = format!("wtmain_{uid}");
    let main = crate::pg_store::test_support::seed_repo_folder(s, &watch, &main_name, &main_abs)
        .await
        .unwrap();
    let repository = s.repository_id_for_folder(&main).await.unwrap().unwrap();
    s.set_folder_workspace(&main, &workspace_id, "main", None).await.unwrap();
    if main_indexed {
        s.set_folder_git_common_dir(&main, &store).await.unwrap();
    }
    let main_child = sub(s, &watch, &main, &format!("{main_abs}/src")).await;

    let lane_abs = format!("{base}/lanes/lane");
    let lane_name = format!("wtlane_{uid}");
    let lane = s.upsert_repo(&watch, &lane_name, &lane_abs).await.unwrap();
    s.link_folder_to_repository(&lane, &repository).await.unwrap();
    s.set_folder_git_common_dir(&lane, &store).await.unwrap();
    let lane_child = sub(s, &watch, &lane, &format!("{lane_abs}/src")).await;

    if !main_indexed {
        sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = ANY($1::uuid[])")
            .bind(vec![main_child, main])
            .execute(s.pool())
            .await
            .unwrap();
    }
    Fixture {
        workspace,
        main,
        main_child,
        lane,
        lane_child,
        lane_abs,
        lane_name,
        watch,
        workspace_id,
    }
}

async fn sub(s: &PgStore, watch: &uuid::Uuid, parent: &uuid::Uuid, abs: &str) -> uuid::Uuid {
    let name = abs.rsplit('/').next().unwrap().to_string();
    let id = s
        .upsert_subfolder(&crate::pg_store::SubfolderRow {
            root_id: watch,
            kind: "folder",
            name: &name,
            path: &name,
            abs_path: abs,
            parent_id: Some(parent),
        })
        .await
        .unwrap();
    let repository = s.repository_id_for_folder(parent).await.unwrap();
    if let Some(r) = repository {
        s.link_folder_to_repository(&id, &r).await.unwrap();
    }
    id
}

async fn cleanup(s: &PgStore, f: &Fixture) {
    sqlx_core::query::query("DELETE FROM sensei.folders WHERE root_id = $1")
        .bind(f.watch)
        .execute(s.pool())
        .await
        .ok();
    s.delete_workspace(&f.workspace_id).await.ok();
}

/// Mutation that must break this test: drop the linked-worktree exclusion — the
/// workspace scope reads both checkouts and every symbol comes back twice.
#[tokio::test]
async fn a_workspace_scope_reads_the_main_checkout_not_its_worktrees() {
    let s = pg_store().await;
    let f = fixture(&s, true).await;
    let ids = s.scope_folder_ids(&f.workspace).await.unwrap();
    assert!(
        ids.contains(&f.main) && ids.contains(&f.main_child),
        "main checkout in scope: {ids:?}"
    );
    assert!(
        !ids.contains(&f.lane) && !ids.contains(&f.lane_child),
        "a linked worktree and its subfolders are out of the workspace scope: {ids:?}"
    );
    cleanup(&s, &f).await;
}

/// A worktree whose main checkout is not indexed is the only copy there is —
/// excluding it would lose the repository from the scope.
#[tokio::test]
async fn a_worktree_without_an_indexed_main_checkout_stays_in_scope() {
    let s = pg_store().await;
    let f = fixture(&s, false).await;
    let ids = s.scope_folder_ids(&f.workspace).await.unwrap();
    assert!(ids.contains(&f.lane) && ids.contains(&f.lane_child), "{ids:?}");
    cleanup(&s, &f).await;
}

/// Naming a worktree — by its path or its folder name — reads that worktree.
#[tokio::test]
async fn naming_a_worktree_reads_that_worktree() {
    let s = pg_store().await;
    let f = fixture(&s, true).await;
    for ident in [f.lane_abs.as_str(), f.lane_name.as_str()] {
        let mut ids = s.scope_folder_ids(ident).await.unwrap();
        ids.sort_unstable();
        let mut want = vec![f.lane, f.lane_child];
        want.sort_unstable();
        assert_eq!(ids, want, "scope for {ident}");
    }
    cleanup(&s, &f).await;
}

/// The diagrams read the workspace through the same scope as code reads: the
/// main checkout per repository, never a linked worktree's copy beside it
/// (design D7). Live 2026-12-01: the sensei workspace's diagrams read three
/// checkouts' graphs — every node drawn three times, structure and zones
/// 5.7–5.9 s — because the views drive from `folder_workspaces` directly.
///
/// Breaking mutation: drive a code-graph view from `folder_workspaces` again.
#[tokio::test]
async fn the_diagram_views_read_the_main_checkout_not_its_worktrees() {
    let s = pg_store().await;
    let f = fixture(&s, true).await;
    for (folder, name) in [(f.main, "in_main"), (f.lane, "in_lane")] {
        crate::pg_store::test_support::seed_node(
            &s,
            &folder,
            "function",
            name,
            "src/a.rs",
            None,
            None,
            Some(1),
            Some(2),
        )
        .await
        .unwrap();
    }
    for view in ["graph_nodes", "symbols"] {
        let names: Vec<(String,)> = sqlx_core::query_as::query_as(&format!(
            "SELECT name FROM sensei.{view} WHERE workspace_id = $1 AND kind::text = 'function'"
        ))
        .bind(f.workspace_id)
        .fetch_all(s.pool())
        .await
        .unwrap();
        let names: Vec<&str> = names.iter().map(|(n,)| n.as_str()).collect();
        assert_eq!(names, ["in_main"], "{view} reads the main checkout only");
    }
    let (lane_files,): (i64,) = sqlx_core::query_as::query_as(
        "SELECT count(*) FROM sensei.structure_graph g JOIN sensei.files fi ON fi.id = g.file_id
          WHERE g.workspace_id = $1 AND fi.folder_id = ANY($2)",
    )
    .bind(f.workspace_id)
    .bind(vec![f.lane, f.lane_child])
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert_eq!(lane_files, 0, "structure_graph draws no worktree file");
    cleanup(&s, &f).await;
}

/// The structure screen's other reads keep to the scope too: a worktree's
/// unplaced edges are not the workspace's, and a worktree re-indexing does not
/// move the workspace's graph version — which keys the diagram cache, so it
/// missed on every write in any worktree (live 2026-12-01: structure 20 s, its
/// unplaced count joining every folder of every checkout).
///
/// Breaking mutation: read either through `folder_workspaces` again.
#[tokio::test]
async fn the_structure_counts_and_graph_version_ignore_worktrees() {
    let s = pg_store().await;
    let f = fixture(&s, true).await;
    let mut sources = vec![];
    for (folder, name) in [(f.main, "src_main"), (f.lane, "src_lane")] {
        let n = crate::pg_store::test_support::seed_node(
            &s,
            &folder,
            "function",
            name,
            "src/a.rs",
            None,
            None,
            Some(1),
            Some(2),
        )
        .await
        .unwrap();
        sources.push((folder, n));
    }
    for (folder, source) in &sources {
        sqlx_core::query::query(
            "INSERT INTO sensei.edges(folder_id, source_id, target_name, kind)
             VALUES ($1, $2, 'nowhere', 'calls'::sensei.edge_kind)",
        )
        .bind(folder)
        .bind(source)
        .execute(s.pool())
        .await
        .unwrap();
    }
    let unplaced = s.structure_unplaced(&f.workspace_id, &["calls".to_string()]).await.unwrap();
    assert_eq!(unplaced, 1, "only the main checkout's unplaced call counts");

    let before = s.workspace_graph_version(&f.workspace_id).await.unwrap();
    sqlx_core::query::query(
        "UPDATE sensei.files SET indexed_at = now() + interval '1 hour' WHERE folder_id = $1",
    )
    .bind(f.lane)
    .execute(s.pool())
    .await
    .unwrap();
    assert_eq!(
        s.workspace_graph_version(&f.workspace_id).await.unwrap(),
        before,
        "a worktree re-indexing does not move the workspace's graph version"
    );
    cleanup(&s, &f).await;
}
