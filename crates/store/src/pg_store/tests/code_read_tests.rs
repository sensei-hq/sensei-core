//! `add-code-read-provenance`: what the index has not processed in a scope.
use super::*;

async fn folder(s: &PgStore, tag: &str) -> (uuid::Uuid, uuid::Uuid, String) {
    let uid = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    let base = format!("/_test/coderead_{tag}_{uid}");
    let watch =
        s.add_watch_root(&base, &format!("cr_{uid}"), &serde_json::json!([])).await.unwrap();
    let abs = format!("{base}/repo");
    let id = crate::pg_store::test_support::seed_repo_folder(s, &watch, &format!("cr_{uid}"), &abs)
        .await
        .unwrap();
    (watch, id, abs)
}

/// Discovered and not yet parsed counts; parsed, skipped, and another folder's
/// files do not. Live 2026-11-29: a checkout reading `indexed` with 2,840 such
/// files, and every search in it answering "not found".
///
/// Breaking mutation: drop `skip_reason IS NULL` — a vendored or unsupported
/// file would be reported as waiting for ever.
#[tokio::test]
async fn pending_files_in_scope_count_only_what_awaits_a_parse() {
    let s = pg_store().await;
    let (watch, id, abs) = folder(&s, "a").await;
    let (watch_b, other, _) = folder(&s, "b").await;
    for p in ["src/b.rs", "src/a.rs", "src/c.rs"] {
        crate::pg_store::test_support::seed_file(&s, &id, p).await.unwrap();
    }
    s.mark_file_parsed(&id, "src/c.rs").await.unwrap();
    s.upsert_file_row(
        &crate::pg_store::FileFingerprint {
            folder_id: &id,
            file_path: "vendor/x.rs",
            mtime: 1,
            content_hash: "v",
        },
        Some(sensei_model::classifiers::ScanSkipReason::Vendored),
    )
    .await
    .unwrap();
    crate::pg_store::test_support::seed_file(&s, &other, "src/elsewhere.rs").await.unwrap();

    let (count, sample) = s.pending_files_in_scope(&[id], &[], 1).await.unwrap();
    assert_eq!(count, 2, "a.rs and b.rs");
    assert_eq!(sample, vec![format!("{abs}/src/a.rs")], "sorted, limited");

    let (none, empty) = s.pending_files_in_scope(&[], &[], 20).await.unwrap();
    assert_eq!((none, empty.len()), (0, 0));

    s.remove_watch_root(&watch).await.ok();
    s.remove_watch_root(&watch_b).await.ok();
}

/// The queue's paths and the database's unparsed files are one pending set:
/// a file in both is counted once.
///
/// Breaking mutation: add the two counts — a file queued for its first parse
/// would be reported twice.
#[tokio::test]
async fn pending_files_in_scope_union_the_queue_with_the_database() {
    let s = pg_store().await;
    let (watch, id, abs) = folder(&s, "u").await;
    crate::pg_store::test_support::seed_file(&s, &id, "src/a.rs").await.unwrap();
    let extra =
        vec![format!("{abs}/src/a.rs"), format!("{abs}/src/new.rs"), format!("{abs}/sub/**")];
    let (count, sample) = s.pending_files_in_scope(&[id], &extra, 20).await.unwrap();
    assert_eq!(count, 3, "a.rs once, new.rs, sub/**");
    assert_eq!(sample, extra);
    let (only_queue, _) = s.pending_files_in_scope(&[], &extra[1..2], 20).await.unwrap();
    assert_eq!(only_queue, 1, "no folders: the queue alone");
    s.remove_watch_root(&watch).await.ok();
}

/// Breaking mutation: report the node's own folder — a node in a subfolder
/// would name `repo/crates/x` as its checkout, with no branch.
#[tokio::test]
async fn node_provenance_names_the_checkout_root_its_branch_and_the_indexed_mtime() {
    let s = pg_store().await;
    let (watch, id, abs) = folder(&s, "p").await;
    s.set_folder_branch(&id, "fix/x").await.unwrap();
    let sub_abs = format!("{abs}/crates/x");
    let sub = s
        .upsert_subfolder(&crate::pg_store::SubfolderRow {
            root_id: &watch,
            kind: "folder",
            name: "x",
            path: "crates/x",
            abs_path: &sub_abs,
            parent_id: Some(&id),
        })
        .await
        .unwrap();
    let node = crate::pg_store::test_support::seed_node(
        &s,
        &sub,
        "function",
        "f",
        "src/lib.rs",
        None,
        None,
        Some(1),
        Some(2),
    )
    .await
    .unwrap();
    let got = s.node_provenance(&[node, uuid::Uuid::new_v4()]).await.unwrap();
    assert_eq!(got.len(), 1, "an unknown id is absent, not invented");
    let p = &got[&node];
    assert_eq!(p.checkout, abs);
    assert_eq!(p.branch.as_deref(), Some("fix/x"));
    assert_eq!(p.file, format!("{sub_abs}/src/lib.rs"));
    assert_eq!(p.indexed_mtime, 1, "seed_file's mtime");
    s.remove_watch_root(&watch).await.ok();
}

#[tokio::test]
async fn scope_index_summary_counts_parsed_files_and_the_latest_index_time() {
    let s = pg_store().await;
    let (watch, id, _) = folder(&s, "s").await;
    crate::pg_store::test_support::seed_file(&s, &id, "a.rs").await.unwrap();
    crate::pg_store::test_support::seed_file(&s, &id, "b.rs").await.unwrap();
    s.mark_file_parsed(&id, "a.rs").await.unwrap();
    let (parsed, as_of) = s.scope_index_summary(&[id]).await.unwrap();
    assert_eq!(parsed, 1);
    assert!(as_of.is_some());
    let (none, never) = s.scope_index_summary(&[]).await.unwrap();
    assert_eq!((none, never), (0, None));
    s.remove_watch_root(&watch).await.ok();
}

/// The checkouts of one repository store, each with its branch: what a
/// `branch` is resolved among. Another store's checkout is not a sibling.
///
/// Breaking mutation: match on the folder ids alone — a branch asked from the
/// main checkout would never find the worktree that has it checked out.
#[tokio::test]
async fn sibling_checkouts_are_the_checkouts_of_the_same_store() {
    let s = pg_store().await;
    let (watch, main, main_abs) = folder(&s, "sib_main").await;
    let (watch_l, lane, lane_abs) = folder(&s, "sib_lane").await;
    let (watch_o, other, _) = folder(&s, "sib_other").await;
    let store = format!("{main_abs}/.git");
    s.set_folder_git_common_dir(&main, &store).await.unwrap();
    s.set_folder_git_common_dir(&lane, &store).await.unwrap();
    s.set_folder_git_common_dir(&other, "/_test/elsewhere/.git").await.unwrap();
    s.set_folder_branch(&main, "develop").await.unwrap();
    s.set_folder_branch(&lane, "feat/x").await.unwrap();

    let mut want = vec![
        (main_abs.clone(), Some("develop".to_string())),
        (lane_abs.clone(), Some("feat/x".to_string())),
    ];
    want.sort();
    assert_eq!(s.sibling_checkouts(&[lane]).await.unwrap(), want, "asked from the worktree");
    assert_eq!(s.sibling_checkouts(&[main, other]).await.unwrap().len(), 3, "two stores");
    assert!(s.sibling_checkouts(&[]).await.unwrap().is_empty());

    for w in [watch, watch_l, watch_o] {
        s.remove_watch_root(&w).await.ok();
    }
}
