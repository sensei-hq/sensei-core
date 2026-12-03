//! Phase 3 of `add-worktree-overlay-index`: the cores. A store keeps a core per
//! active branch (`main` complete, `develop` a layer on it), and every checkout
//! is a layer on its base core (design D2, D3).
use super::*;

/// 3.2: a `core` folder can be recorded and a checkout layered on it through
/// `folders.core_folder_id`; deleting the core sets that key NULL on every
/// layer (D3: a deleted core is rebuilt, its layers are not lost with it).
///
/// Breaking mutations: drop the `core` kind; make the key cascade (deleting a
/// core would delete every checkout layered on it).
#[tokio::test]
async fn a_checkout_layers_on_a_core_and_outlives_it() {
    let s = pg_store().await;
    let uid = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    let checkout = create_test_folder(&s, &format!("ovl_co_{uid}")).await;
    let (core,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO sensei.folders(root_id, kind, name, path, abs_path, branch)
         SELECT root_id, 'core'::sensei.folder_kind, 'main', 'main', $2, 'main'
           FROM sensei.folders WHERE id = $1
         RETURNING id",
    )
    .bind(checkout)
    .bind(format!("/_test/cores/ovl_{uid}/main"))
    .fetch_one(s.pool())
    .await
    .unwrap();
    sqlx_core::query::query("UPDATE sensei.folders SET core_folder_id = $2 WHERE id = $1")
        .bind(checkout)
        .bind(core)
        .execute(s.pool())
        .await
        .unwrap();

    sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = $1")
        .bind(core)
        .execute(s.pool())
        .await
        .unwrap();
    let (layer,): (Option<uuid::Uuid>,) =
        sqlx_core::query_as::query_as("SELECT core_folder_id FROM sensei.folders WHERE id = $1")
            .bind(checkout)
            .fetch_one(s.pool())
            .await
            .expect("the checkout survives its core");
    assert_eq!(layer, None, "the layer's link is cleared, the layer kept");

    sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = $1")
        .bind(checkout)
        .execute(s.pool())
        .await
        .unwrap();
}

/// 3.3: a core is recorded with everything its layers need — kind `core`, its
/// repository and store, branch, commit and the layer below — once per path;
/// a fetch that moves it updates the commit in place (same id, so its layers
/// keep pointing at it).
///
/// Breaking mutations: key it on anything but the path (a moved core becomes a
/// second core); drop the commit or the layer below.
#[tokio::test]
async fn a_core_is_recorded_once_per_path_and_follows_its_commit() {
    let s = pg_store().await;
    let uid = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    let checkout = create_test_folder(&s, &format!("ovl_core_{uid}")).await;
    let (root_id, repository_id): (uuid::Uuid, uuid::Uuid) = sqlx_core::query_as::query_as(
        "SELECT root_id, repository_id FROM sensei.folders WHERE id = $1",
    )
    .bind(checkout)
    .fetch_one(s.pool())
    .await
    .unwrap();
    let store = format!("/_test/ovl_core_{uid}/.git");
    let main_path = format!("/_test/cores/{uid}/main");
    let core = |commit: &'static str| crate::pg_store::CoreFolder {
        root_id: &root_id,
        repository_id: &repository_id,
        git_common_dir: &store,
        branch: "main",
        abs_path: &main_path,
        commit,
        below: None,
    };
    let main = s.upsert_core_folder(&core("c1")).await.unwrap();
    let again = s.upsert_core_folder(&core("c2")).await.unwrap();
    assert_eq!(main, again, "one core per path, moved in place");

    let dev_path = format!("/_test/cores/{uid}/develop");
    let develop = s
        .upsert_core_folder(&crate::pg_store::CoreFolder {
            branch: "develop",
            abs_path: &dev_path,
            commit: "d1",
            below: Some(&main),
            ..core("c2")
        })
        .await
        .unwrap();

    type CoreRow = (String, String, Option<String>, Option<uuid::Uuid>, Option<String>);
    let rows: Vec<CoreRow> = sqlx_core::query_as::query_as(
        "SELECT kind::text, branch, props->>'core_commit', core_folder_id, git_common_dir
               FROM sensei.folders WHERE id = ANY($1) ORDER BY branch DESC",
    )
    .bind(vec![main, develop])
    .fetch_all(s.pool())
    .await
    .unwrap();
    assert_eq!(
        rows[0],
        ("core".into(), "main".into(), Some("c2".into()), None, Some(store.clone()))
    );
    assert_eq!(
        rows[1],
        ("core".into(), "develop".into(), Some("d1".into()), Some(main), Some(store))
    );

    sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = ANY($1)")
        .bind(vec![develop, main, checkout])
        .execute(s.pool())
        .await
        .unwrap();
}
