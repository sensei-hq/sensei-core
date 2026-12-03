//! Which checkout a code-graph read is served from, and whether that is the
//! one the caller is working in (`add-code-read-provenance` D2).
//!
//! Before this, a worktree the daemon had not registered silently read the main
//! checkout: the answer came back under a bare `file_path`, and an agent had no
//! way to tell it was looking at another branch's code.

use std::path::Path;

use sensei_store::pg_store::PgStore;

/// The shape of the scope served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind {
    /// One linked worktree.
    Worktree,
    /// A workspace: one checkout per repository store it holds.
    Workspace,
}

/// Why the scope served is not the checkout asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeReason {
    /// The checkout sits under a watch root, but no scan has registered it yet.
    CheckoutNotDiscovered,
    /// The checkout sits under no watch root, so it is never indexed.
    OutsideWatchRoots,
    /// The caller's cwd could not be resolved on disk (it was removed, or is
    /// unreadable), so its checkout is unknown.
    CwdUnreadable,
    /// The caller's cwd is in no checkout (a folder holding several
    /// repositories) and no workspace is named, so nothing is searched.
    NoCheckout,
    /// No registered checkout has the branch asked for checked out.
    BranchNotCheckedOut,
    /// Several registered checkouts have the branch asked for checked out.
    BranchAmbiguous,
}

/// How to say where to read, appended to every fix.
const SAY_WHERE: &str =
    "or pass `path` (and `branch`) on the call, or call use_checkout once for the session";

impl ScopeReason {
    /// What the caller can do about it, given the checkout and branch asked.
    pub fn fix(self, checkout: &str, branch: Option<&str>) -> String {
        let branch = branch.unwrap_or("");
        match self {
            Self::CheckoutNotDiscovered => format!(
                "a scan of this checkout is queued; ask again once it is indexed, {SAY_WHERE}"
            ),
            Self::OutsideWatchRoots => format!("sensei watch {checkout}; {SAY_WHERE}"),
            Self::CwdUnreadable => {
                format!("{checkout} cannot be read; {SAY_WHERE} with an existing checkout")
            }
            Self::NoCheckout => {
                "pass `path` or `workspace` on the call, or call use_checkout(path) or \
                                 use_workspace(name) once for the session"
                    .to_string()
            }
            Self::BranchNotCheckedOut => format!(
                "no registered checkout has {branch} checked out: pass `path` for one of \
                 `checkouts` (or call use_checkout with it), or `git worktree add` {branch}"
            ),
            Self::BranchAmbiguous => format!(
                "several checkouts have {branch} checked out: pass `path` for one of \
                 `checkouts`, or call use_checkout with it"
            ),
        }
    }
}

/// The scope a code-graph read is served from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeScope {
    /// The checkout the caller is working in; "" when it sits in none.
    pub asked: String,
    /// The scope identifier the read uses (a worktree path, workspace name or id).
    pub served: String,
    pub kind: ScopeKind,
    /// The checkout in the served scope whose code answers for `asked`: the
    /// worktree itself, the checkout itself, or the main checkout of its store.
    pub checkout: Option<String>,
    /// That checkout's branch.
    pub branch: Option<String>,
    /// The folders the read covers.
    pub folder_ids: Vec<uuid::Uuid>,
    /// Whether `checkout` is `asked`, or the caller named the scope itself.
    pub matched: bool,
    pub reason: Option<ScopeReason>,
    /// The branch the caller asked for, when it named one.
    pub asked_branch: Option<String>,
    /// The checkouts (path, branch) to pick from when a branch did not
    /// resolve to exactly one.
    pub checkouts: Vec<(String, Option<String>)>,
}

/// The checkout a branch resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchPick {
    One(String),
    /// None has it; every checkout searched, with its branch.
    NotCheckedOut(Vec<(String, Option<String>)>),
    /// Several have it; those checkouts.
    Ambiguous(Vec<(String, Option<String>)>),
}

/// Find the checkout that has `branch` checked out, among the checkouts of the
/// repository `checkout` belongs to, or of `workspace`'s repositories when
/// `checkout` is not a registered one.
pub async fn checkout_for_branch(
    pg: &PgStore,
    workspace: &str,
    checkout: &Path,
    branch: &str,
) -> Result<BranchPick, String> {
    let asked = checkout.to_string_lossy();
    let registered =
        if asked.is_empty() { None } else { pg.checkout_folder_by_path(&asked).await? };
    let base = match registered {
        Some((id, _)) => vec![id],
        None => scope_ids(pg, workspace).await?,
    };
    let all = pg.sibling_checkouts(&base).await?;
    let mut have: Vec<_> =
        all.iter().filter(|(_, b)| b.as_deref() == Some(branch)).cloned().collect();
    Ok(match have.len() {
        0 => BranchPick::NotCheckedOut(all),
        1 => BranchPick::One(have.remove(0).0),
        _ => BranchPick::Ambiguous(have),
    })
}

/// Resolve the scope for a read in `workspace` from a caller whose checkout is
/// `checkout` ("" for none). `named` means the caller chose the workspace
/// explicitly, which is honoured as asked.
pub async fn resolve_code_scope(
    pg: &PgStore,
    workspace: &str,
    checkout: &Path,
    named: bool,
) -> Result<CodeScope, String> {
    let asked = checkout.to_string_lossy().into_owned();
    let registered =
        if asked.is_empty() { None } else { pg.checkout_folder_by_path(&asked).await? };

    // No checkout, or a workspace the caller named: served as asked.
    if asked.is_empty() || named {
        let folder_ids = scope_ids(pg, workspace).await?;
        let (checkout, branch) = match registered {
            Some((id, branch)) if folder_ids.contains(&id) => (Some(asked.clone()), branch),
            _ => (None, None),
        };
        return Ok(CodeScope {
            asked,
            served: workspace.to_string(),
            kind: ScopeKind::Workspace,
            checkout,
            branch,
            folder_ids,
            matched: true,
            reason: None,
            asked_branch: None,
            checkouts: vec![],
        });
    }

    // A registered linked worktree reads itself.
    if let Some(worktree) = pg.linked_worktree_by_path(&asked).await? {
        return Ok(CodeScope {
            served: asked.clone(),
            kind: ScopeKind::Worktree,
            checkout: Some(asked.clone()),
            branch: registered.and_then(|(_, branch)| branch),
            folder_ids: pg.linked_worktree_folder_ids(&worktree).await?,
            matched: true,
            reason: None,
            asked_branch: None,
            checkouts: vec![],
            asked,
        });
    }

    // Any other registered checkout reads the workspace that holds it.
    if let Some((id, branch)) = registered {
        let (served, folder_ids) = workspace_holding(pg, workspace, &id).await?;
        let matched = folder_ids.contains(&id);
        return Ok(CodeScope {
            served,
            kind: ScopeKind::Workspace,
            checkout: matched.then(|| asked.clone()),
            branch: if matched { branch } else { None },
            folder_ids,
            matched,
            reason: None,
            asked_branch: None,
            checkouts: vec![],
            asked,
        });
    }

    // Not registered: serve the main checkout of its repository store, labelled.
    let reason = if pg.enclosing_watch_root(&asked).await?.is_some() {
        ScopeReason::CheckoutNotDiscovered
    } else {
        ScopeReason::OutsideWatchRoots
    };
    let main = match sensei_indexer::scan_logic::parse_gitlink(checkout)? {
        Some(link) => pg.main_checkout_of_store(&link.common_dir().to_string_lossy()).await?,
        None => None,
    };
    let Some((main_id, main_abs, main_branch)) = main else {
        return Ok(CodeScope {
            served: workspace.to_string(),
            kind: ScopeKind::Workspace,
            checkout: None,
            branch: None,
            folder_ids: scope_ids(pg, workspace).await?,
            matched: false,
            reason: Some(reason),
            asked_branch: None,
            checkouts: vec![],
            asked,
        });
    };
    let (served, folder_ids) = workspace_holding(pg, workspace, &main_id).await?;
    let in_scope = folder_ids.contains(&main_id);
    Ok(CodeScope {
        served,
        kind: ScopeKind::Workspace,
        checkout: in_scope.then_some(main_abs),
        branch: if in_scope { main_branch } else { None },
        folder_ids,
        matched: false,
        reason: Some(reason),
        asked_branch: None,
        checkouts: vec![],
        asked,
    })
}

/// The folders of scope `ident`; none for an empty identifier.
async fn scope_ids(pg: &PgStore, ident: &str) -> Result<Vec<uuid::Uuid>, String> {
    if ident.is_empty() { Ok(vec![]) } else { pg.scope_folder_ids(ident).await }
}

/// `workspace` when it holds `folder`; otherwise the workspace `folder` belongs
/// to, when it has one; otherwise `workspace` unchanged.
async fn workspace_holding(
    pg: &PgStore,
    workspace: &str,
    folder: &uuid::Uuid,
) -> Result<(String, Vec<uuid::Uuid>), String> {
    let ids = scope_ids(pg, workspace).await?;
    if ids.contains(folder) {
        return Ok((workspace.to_string(), ids));
    }
    match pg.folder_workspace_id(folder).await? {
        Some(own) => {
            let own = own.to_string();
            let own_ids = pg.scope_folder_ids(&own).await?;
            Ok((own, own_ids))
        }
        None => Ok((workspace.to_string(), ids)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git").current_dir(dir).args(args).status().unwrap();
        assert!(ok.success(), "git {args:?}");
    }

    /// A real repository with one linked worktree on disk, the repository's
    /// main checkout registered and placed in a workspace, under a watch root.
    struct Fixture {
        _tmp: tempfile::TempDir,
        repo: PathBuf,
        wt: PathBuf,
        main: uuid::Uuid,
        workspace: String,
        workspace_id: uuid::Uuid,
        watch: uuid::Uuid,
    }

    async fn fixture(pg: &PgStore) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(
            &repo,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "i",
            ],
        );
        let wt = base.join("lanes/wt");
        git(&repo, &["worktree", "add", "-q", "-b", "fix/x", wt.to_str().unwrap()]);

        let uid = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        let workspace = format!("_test:codescope:{uid}");
        let workspace_id = pg.create_workspace(&workspace, None, None).await.unwrap();
        let watch = pg
            .add_watch_root(
                base.to_str().unwrap(),
                &format!("codescope_{uid}"),
                &serde_json::json!([]),
            )
            .await
            .unwrap();
        let main = sensei_store::pg_store::test_support::seed_repo_folder(
            pg,
            &watch,
            &format!("csmain_{uid}"),
            repo.to_str().unwrap(),
        )
        .await
        .unwrap();
        pg.set_folder_workspace(&main, &workspace_id, "main", None).await.unwrap();
        pg.set_folder_git_common_dir(&main, repo.join(".git").to_str().unwrap()).await.unwrap();
        pg.set_folder_branch(&main, "main").await.unwrap();
        Fixture { _tmp: tmp, repo, wt, main, workspace, workspace_id, watch }
    }

    /// Register the worktree the way a scan does.
    async fn register_worktree(pg: &PgStore, f: &Fixture) -> uuid::Uuid {
        let name = format!("cswt_{}", &f.workspace[f.workspace.len() - 8..]);
        let id = pg.upsert_repo(&f.watch, &name, f.wt.to_str().unwrap()).await.unwrap();
        let repository = pg.repository_id_for_folder(&f.main).await.unwrap().unwrap();
        pg.link_folder_to_repository(&id, &repository).await.unwrap();
        pg.set_folder_git_common_dir(&id, f.repo.join(".git").to_str().unwrap()).await.unwrap();
        pg.set_folder_branch(&id, "fix/x").await.unwrap();
        id
    }

    async fn cleanup(pg: &PgStore, f: &Fixture) {
        pg.remove_watch_root(&f.watch).await.ok();
        pg.delete_workspace(&f.workspace_id).await.ok();
    }

    fn s(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    async fn pg() -> PgStore {
        PgStore::connect_test().await.unwrap()
    }

    /// Breaking mutation: drop the worktree branch of the resolution — the read
    /// serves main's code while the caller works on `fix/x`.
    #[tokio::test]
    async fn a_registered_worktree_is_served_itself() {
        let pg = pg().await;
        let f = fixture(&pg).await;
        let wt_id = register_worktree(&pg, &f).await;
        let scope = resolve_code_scope(&pg, &f.workspace, &f.wt, false).await.unwrap();
        assert_eq!(scope.served, s(&f.wt));
        assert_eq!(scope.kind, ScopeKind::Worktree);
        assert_eq!(scope.checkout.as_deref(), Some(s(&f.wt).as_str()));
        assert_eq!(scope.branch.as_deref(), Some("fix/x"));
        assert!(scope.matched && scope.reason.is_none(), "{scope:?}");
        assert_eq!(scope.folder_ids, vec![wt_id]);
        cleanup(&pg, &f).await;
    }

    #[tokio::test]
    async fn the_main_checkout_is_served_through_its_workspace() {
        let pg = pg().await;
        let f = fixture(&pg).await;
        let scope = resolve_code_scope(&pg, &f.workspace, &f.repo, false).await.unwrap();
        assert_eq!(scope.served, f.workspace);
        assert_eq!(scope.kind, ScopeKind::Workspace);
        assert_eq!(scope.checkout.as_deref(), Some(s(&f.repo).as_str()));
        assert_eq!(scope.branch.as_deref(), Some("main"));
        assert!(scope.matched && scope.folder_ids.contains(&f.main), "{scope:?}");
        cleanup(&pg, &f).await;
    }

    /// Breaking mutation: report `matched: true` for the fallback — exactly the
    /// silent "main's code under your worktree's name" this change removes.
    #[tokio::test]
    async fn an_unregistered_worktree_is_served_main_and_says_so() {
        let pg = pg().await;
        let f = fixture(&pg).await;
        let scope = resolve_code_scope(&pg, &f.workspace, &f.wt, false).await.unwrap();
        assert_eq!(scope.asked, s(&f.wt));
        assert!(!scope.matched, "{scope:?}");
        assert_eq!(scope.reason, Some(ScopeReason::CheckoutNotDiscovered));
        assert_eq!(scope.checkout.as_deref(), Some(s(&f.repo).as_str()), "whose code it is");
        assert_eq!(scope.branch.as_deref(), Some("main"));
        assert!(scope.folder_ids.contains(&f.main));
        cleanup(&pg, &f).await;
    }

    /// The cwd matched no workspace (the worktree is not registered, so nothing
    /// claims its path): the main checkout's workspace serves, labelled.
    #[tokio::test]
    async fn an_unregistered_worktree_with_no_workspace_reads_its_stores_workspace() {
        let pg = pg().await;
        let f = fixture(&pg).await;
        let scope = resolve_code_scope(&pg, "", &f.wt, false).await.unwrap();
        assert!(!scope.matched);
        assert!(scope.folder_ids.contains(&f.main), "{scope:?}");
        cleanup(&pg, &f).await;
    }

    #[tokio::test]
    async fn a_checkout_outside_every_watch_root_says_how_to_fix_it() {
        let pg = pg().await;
        let f = fixture(&pg).await;
        let other = tempfile::tempdir().unwrap();
        let other = std::fs::canonicalize(other.path()).unwrap();
        git(&other, &["init", "-q"]);
        let scope = resolve_code_scope(&pg, &f.workspace, &other, false).await.unwrap();
        assert!(!scope.matched);
        assert_eq!(scope.reason, Some(ScopeReason::OutsideWatchRoots));
        let fix = ScopeReason::OutsideWatchRoots.fix(&scope.asked, None);
        assert!(fix.starts_with(&format!("sensei watch {}", s(&other))), "{fix}");
        cleanup(&pg, &f).await;
    }

    #[tokio::test]
    async fn no_checkout_and_a_named_workspace_are_served_as_asked() {
        let pg = pg().await;
        let f = fixture(&pg).await;
        let none = resolve_code_scope(&pg, &f.workspace, Path::new(""), false).await.unwrap();
        assert!(none.matched && none.checkout.is_none() && none.asked.is_empty(), "{none:?}");
        assert_eq!(none.served, f.workspace);

        let named = resolve_code_scope(&pg, &f.workspace, &f.wt, true).await.unwrap();
        assert!(named.matched && named.reason.is_none(), "{named:?}");
        assert_eq!(named.served, f.workspace);
        assert_eq!(named.asked, s(&f.wt), "the checkout is still reported");
        cleanup(&pg, &f).await;
    }

    /// Every way the checkout can be missed tells the agent how to say where
    /// it works: on the call, or once for the session.
    ///
    /// Breaking mutation: drop the remedy from one reason — an agent in a
    /// worktree the server cannot see keeps reading main with no way out.
    #[test]
    fn every_fix_names_the_parameters_and_the_call_that_say_where_to_read() {
        use ScopeReason::*;
        for r in [
            CheckoutNotDiscovered,
            OutsideWatchRoots,
            CwdUnreadable,
            NoCheckout,
            BranchNotCheckedOut,
            BranchAmbiguous,
        ] {
            let fix = r.fix("/r/x", Some("feat/y"));
            assert!(fix.contains("`path`") && fix.contains("use_checkout"), "{r:?}: {fix}");
        }
        let none = NoCheckout.fix("/r", None);
        assert!(none.contains("`workspace`") && none.contains("use_workspace"), "{none}");
        assert!(BranchNotCheckedOut.fix("/r", Some("feat/y")).contains("feat/y"));
        assert!(BranchAmbiguous.fix("/r", Some("feat/y")).contains("feat/y"));
    }

    /// A branch is read through the checkout that has it checked out, found
    /// among the checkouts of the asking checkout's repository, or of the
    /// workspace when the caller is in none.
    ///
    /// Breaking mutation: look only at the asking checkout itself — every
    /// branch asked from main reads as "not checked out".
    #[tokio::test]
    async fn a_branch_resolves_to_the_checkout_that_has_it() {
        let pg = pg().await;
        let f = fixture(&pg).await;
        register_worktree(&pg, &f).await;
        let wt = s(&f.wt);
        assert_eq!(
            checkout_for_branch(&pg, &f.workspace, &f.repo, "fix/x").await.unwrap(),
            BranchPick::One(wt.clone()),
            "asked from the main checkout"
        );
        assert_eq!(
            checkout_for_branch(&pg, &f.workspace, Path::new(""), "fix/x").await.unwrap(),
            BranchPick::One(wt.clone()),
            "asked from no checkout, among the workspace's repositories"
        );
        let mut all = vec![(s(&f.repo), Some("main".to_string())), (wt, Some("fix/x".to_string()))];
        all.sort();
        assert_eq!(
            checkout_for_branch(&pg, &f.workspace, &f.repo, "nope").await.unwrap(),
            BranchPick::NotCheckedOut(all)
        );

        let dup = f.wt.parent().unwrap().join("dup");
        let tag = &f.workspace[f.workspace.len() - 8..];
        let dup =
            pg.upsert_repo(&f.watch, &format!("csdup_{tag}"), dup.to_str().unwrap()).await.unwrap();
        pg.set_folder_git_common_dir(&dup, f.repo.join(".git").to_str().unwrap()).await.unwrap();
        pg.set_folder_branch(&dup, "fix/x").await.unwrap();
        let many = checkout_for_branch(&pg, &f.workspace, &f.repo, "fix/x").await.unwrap();
        assert!(matches!(&many, BranchPick::Ambiguous(v) if v.len() == 2), "{many:?}");
        cleanup(&pg, &f).await;
    }
}
