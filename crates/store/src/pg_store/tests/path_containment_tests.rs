use super::*;

// ── #39: one containment rule for stored paths ─────────────────────────────
//
// `sensei.path_is_within` / `sensei.path_is_below` compare the canonical form of
// both sides, so `D:\src\app\pkg` is below `D:\src\app` and `_` is a character,
// not a wildcard. A hand-written `starts_with(x, y || '/')` or `LIKE y || '/%'`
// is wrong on Windows (backslashes), and the LIKE form is wrong on POSIX too.

/// Every hand-written path-containment test left in the store's SQL and the
/// DDL, as `path:line: text`. Comment lines are skipped; the two functions
/// that own the rule are the only places allowed to spell it.
fn hand_written_containment() -> Vec<String> {
    let patterns = [
        // starts_with(x, y || '/') — and the rtrim(...) || '/' spelling.
        r"starts_with\(.*\|\|\s*'/'\s*\)",
        // x LIKE y || '/%'
        r"(?i)\bLIKE\s+[^'\s]+\s*\|\|\s*'/%'",
        // "absolute" spelled as a leading '/': $2 LIKE '/%', left(p, 1) <> '/'
        r"(?i)\bLIKE\s+'/%'",
        r"(?i)left\([^)]*,\s*1\)\s*<>\s*'/'",
        // a checkout's own store spelled with '/': abs_path || '/.git'
        r"[=<>]\s*[\w.]+\s*\|\|\s*'/\.git'",
    ]
    .map(|p| regex::Regex::new(p).unwrap());
    let owners = ["path_is_within.ddl", "path_is_below.ddl", "path_is_absolute.ddl"];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in
            std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())).flatten()
        {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs" || x == "ddl") {
                out.push(p);
            }
        }
    }
    walk(&root.join("crates/store/src/pg_store"), &mut files);
    walk(&root.join("database/ddl"), &mut files);
    let mut found = Vec::new();
    for f in &files {
        let name = f.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if owners.contains(&name) || f.components().any(|c| c.as_os_str() == "tests") {
            continue;
        }
        let text = std::fs::read_to_string(f).unwrap();
        for (i, line) in text.lines().enumerate() {
            let t = line.trim_start();
            if t.starts_with("//") || t.starts_with("--") {
                continue;
            }
            if patterns.iter().any(|p| p.is_match(line)) {
                found.push(format!(
                    "{}:{}: {}",
                    f.strip_prefix(&root).unwrap_or(f).display(),
                    i + 1,
                    t
                ));
            }
        }
    }
    found
}

#[test]
fn no_stored_path_containment_is_hand_written() {
    let found = hand_written_containment();
    assert!(
        found.is_empty(),
        "use sensei.path_is_within / path_is_below / path_is_absolute (#39):\n  {}",
        found.join("\n  ")
    );
}

// ── Behaviour, with Windows-shaped stored paths ────────────────────────────

async fn watch(s: &PgStore, path: &str) -> uuid::Uuid {
    sqlx_core::query_scalar::query_scalar(
        "INSERT INTO sensei.folders_to_watch(path, name, status) \
         VALUES($1, 't39', 'watching'::sensei.watch_status) \
         ON CONFLICT(path) DO UPDATE SET name = EXCLUDED.name RETURNING id",
    )
    .bind(path)
    .fetch_one(s.pool())
    .await
    .unwrap()
}

async fn folder(s: &PgStore, root: &uuid::Uuid, abs: &str, kind: &str) -> uuid::Uuid {
    let name = abs.rsplit(['/', '\\']).next().unwrap_or(abs);
    sqlx_core::query_scalar::query_scalar(
        "INSERT INTO sensei.folders(root_id, kind, name, path, abs_path) \
         VALUES($1, $2::sensei.folder_kind, $3, $3, $4) \
         ON CONFLICT(abs_path) DO UPDATE SET kind = EXCLUDED.kind, root_id = EXCLUDED.root_id \
         RETURNING id",
    )
    .bind(root)
    .bind(kind)
    .bind(name)
    .bind(abs)
    .fetch_one(s.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn folder_ids_under_finds_windows_subfolders_and_is_underscore_safe() {
    let s = PgStore::connect_test().await.expect("lane test template");
    let root = watch(&s, r"W:\t39a").await;
    folder(&s, &root, r"W:\t39a\app", "git").await;
    folder(&s, &root, r"W:\t39a\app\pkg", "folder").await;
    folder(&s, &root, r"W:\t39a\app2", "git").await;
    let under: Vec<String> = s
        .folder_ids_under(r"W:\t39a\app")
        .await
        .unwrap()
        .keys()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    assert_eq!(under, vec![r"W:\t39a\app".to_string(), r"W:\t39a\app\pkg".to_string()]);

    let proot = watch(&s, "/t39a").await;
    folder(&s, &proot, "/t39a/next_js", "git").await;
    folder(&s, &proot, "/t39a/nextXjs/x", "folder").await;
    let under = s.folder_ids_under("/t39a/next_js").await.unwrap();
    assert_eq!(under.len(), 1, "`_` is a character, not a wildcard: {under:?}");
}

#[tokio::test]
async fn first_party_packages_finds_modules_below_a_windows_repo() {
    let s = PgStore::connect_test().await.expect("lane test template");
    let root = watch(&s, r"W:\t39b").await;
    let app = folder(&s, &root, r"W:\t39b\app", "git").await;
    folder(&s, &root, r"W:\t39b\app\packages\t39core", "module").await;
    folder(&s, &root, r"W:\t39b\app2\packages\t39other", "module").await;
    let pkgs = s.first_party_packages(&app).await.unwrap();
    assert!(pkgs.contains("t39core"), "{pkgs:?}");
    assert!(!pkgs.contains("t39other"), "a sibling repo's module is not first-party: {pkgs:?}");
}

#[tokio::test]
async fn prune_under_prefix_removes_a_windows_subtree_only() {
    let s = PgStore::connect_test().await.expect("lane test template");
    let root = watch(&s, r"W:\t39c").await;
    folder(&s, &root, r"W:\t39c\app", "git").await;
    folder(&s, &root, r"W:\t39c\app\x", "folder").await;
    let sibling = folder(&s, &root, r"W:\t39c\app2", "git").await;
    assert_eq!(s.prune_under_prefix(r"w:/t39c/app").await.unwrap(), 2);
    let left: Option<(uuid::Uuid,)> =
        sqlx_core::query_as::query_as("SELECT id FROM sensei.folders WHERE id = $1")
            .bind(sibling)
            .fetch_optional(s.pool())
            .await
            .unwrap();
    assert!(left.is_some(), "the prefix-sharing sibling survives");
}

#[tokio::test]
async fn watch_root_lookups_resolve_windows_paths() {
    let s = PgStore::connect_test().await.expect("lane test template");
    let outer = watch(&s, r"W:\t39d").await;
    let inner = watch(&s, r"W:\t39d\inner").await;
    let enclosing = s.enclosing_watch_root(r"W:\t39d\inner\src").await.unwrap();
    assert_eq!(enclosing.map(|(id, _)| id), Some(inner), "the deepest root wins");
    assert_eq!(s.covering_watch_root("w:/t39d/inner").await.unwrap(), Some(outer));
    assert_eq!(
        s.covering_watch_root(r"W:\t39d").await.unwrap(),
        None,
        "a root never covers itself"
    );
}

#[tokio::test]
async fn misrooted_folders_accepts_a_windows_folder_under_its_root() {
    let s = PgStore::connect_test().await.expect("lane test template");
    let root = watch(&s, r"W:\t39e").await;
    folder(&s, &root, r"W:\t39e\app", "git").await;
    folder(&s, &root, r"W:\t39eX\app", "git").await;
    let misrooted: Vec<String> =
        s.misrooted_folders().await.unwrap().into_iter().map(|(f, _)| f).collect();
    assert!(!misrooted.contains(&r"W:\t39e\app".to_string()), "{misrooted:?}");
    assert!(misrooted.contains(&r"W:\t39eX\app".to_string()), "{misrooted:?}");
}

#[tokio::test]
async fn top_level_repos_leave_out_a_windows_nested_repo() {
    let s = PgStore::connect_test().await.expect("lane test template");
    let root = watch(&s, r"W:\t39f").await;
    let ws =
        s.create_workspace(&format!("t39f-{}", uuid::Uuid::new_v4()), None, None).await.unwrap();
    for (abs, key) in [(r"W:\t39f\app", "t39f/app"), (r"W:\t39f\app\vendor\lib", "t39f/lib")] {
        let id = folder(&s, &root, abs, "git").await;
        let rid = s.upsert_repository(key, None).await.unwrap();
        s.link_folder_to_repository(&id, &rid).await.unwrap();
        s.link_workspace_repository(&ws, &rid).await.unwrap();
    }
    let tops: Vec<String> = s
        .get_workspace_top_level_repos(&ws)
        .await
        .unwrap()
        .iter()
        .map(|t| t["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(tops, vec![r"W:\t39f\app".to_string()]);
}

#[tokio::test]
async fn linked_worktree_folders_recognises_a_windows_worktree() {
    let s = PgStore::connect_test().await.expect("lane test template");
    let root = watch(&s, r"W:\t39g").await;
    let main = folder(&s, &root, r"W:\t39g\main", "git").await;
    let wt = folder(&s, &root, r"W:\t39g\wt", "git").await;
    let src = folder(&s, &root, r"W:\t39g\wt\src", "folder").await;
    sqlx_core::query::query("UPDATE sensei.folders SET git_common_dir = $1 WHERE id = ANY($2)")
        .bind(r"W:\t39g\main\.git")
        .bind(vec![main, wt])
        .execute(s.pool())
        .await
        .unwrap();
    let mut got: Vec<uuid::Uuid> = sqlx_core::query_scalar::query_scalar(
        "SELECT folder_id FROM sensei.linked_worktree_folders WHERE worktree_id = $1",
    )
    .bind(wt)
    .fetch_all(s.pool())
    .await
    .unwrap();
    got.sort();
    let mut want = vec![wt, src];
    want.sort();
    assert_eq!(got, want);
}
