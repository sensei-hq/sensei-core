//! Team-first workspace connect + clone-on-sync (#19 phases 1.3/1.4).
//!
//! A GitHub team (discovered by the daemon's auth endpoints) proposes a
//! workspace: repositories already cloned locally match by normalized
//! remote key and link into the workspace; the rest are clone candidates
//! for [`clone_repository`] under a user-chosen watch root. Matching is
//! by `repo_key` only — local layout never decides identity.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use sensei_store::pg_store::PgStore;
use sensei_store::pg_store::repo_key::normalize_repo_key;

/// One repository of a GitHub team, as the discovery read returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamRepo {
    pub name: String,
    pub full_name: String,
    pub clone_url: String,
    pub default_branch: Option<String>,
}

/// What a connect did: the workspace, which team repos matched a local
/// clone (by repo_key), and which are still missing locally.
#[derive(Debug)]
pub struct ConnectReport {
    pub workspace_id: uuid::Uuid,
    pub workspace_created: bool,
    pub matched: Vec<String>,
    pub missing: Vec<TeamRepo>,
}

/// Split a team's repos into (matched repo_keys, missing repos) against
/// the set of repo_keys this daemon has registered. Pure: the caller
/// owns the existing-set lookup. An unparseable clone URL can never
/// match — it lands in `missing` with its clone URL intact.
pub fn plan_team_connect(
    repos: &[TeamRepo],
    existing: &HashSet<String>,
) -> (Vec<String>, Vec<TeamRepo>) {
    let mut matched = Vec::new();
    let mut missing = Vec::new();
    for repo in repos {
        match normalize_repo_key(&repo.clone_url) {
            Some(key) if existing.contains(&key) => matched.push(key),
            _ => missing.push(repo.clone()),
        }
    }
    (matched, missing)
}

/// Connect a team to a workspace named `workspace_name` (created when
/// absent): link every matched repository into it (`manual` source —
/// a connect is a user-confirmed act) and report the missing rest.
/// Idempotent: re-connecting links nothing twice.
pub async fn connect_team(
    pg: &PgStore,
    workspace_name: &str,
    repos: &[TeamRepo],
) -> Result<ConnectReport, String> {
    let (workspace_id, workspace_created) =
        pg.get_or_create_workspace_by_name(workspace_name).await?;
    let mut existing = HashSet::new();
    for repo in repos {
        if let Some(key) = normalize_repo_key(&repo.clone_url) {
            if pg.repository_id_for_key(&key).await?.is_some() {
                existing.insert(key);
            }
        }
    }
    let (matched, missing) = plan_team_connect(repos, &existing);
    for key in &matched {
        let repository_id = pg
            .repository_id_for_key(key)
            .await?
            .ok_or_else(|| format!("matched repository vanished: {key}"))?;
        pg.link_repository_to_workspace(&workspace_id, &repository_id, "manual")
            .await?;
    }
    Ok(ConnectReport {
        workspace_id,
        workspace_created,
        matched,
        missing,
    })
}

/// Where a missing team repo clones: `<watch_root>/<workspace>/<repo>`
/// for a multi-repo workspace, `<watch_root>/<repo>` for a single-repo
/// one (`workspace_slug=None`). The watch root is the user's choice —
/// `~/Developer` here is one person's convention, not a default.
pub fn clone_dest(
    watch_root: &Path,
    workspace_slug: Option<&str>,
    repo_name: &str,
) -> PathBuf {
    match workspace_slug {
        Some(slug) => watch_root.join(slug).join(repo_name),
        None => watch_root.join(repo_name),
    }
}

/// The SSH form of a GitHub HTTPS clone URL — the clone rides the user's
/// existing SSH keys/agent instead of embedding a token in argv or the
/// remote URL. Non-GitHub URLs pass through unchanged.
pub fn ssh_clone_url(clone_url: &str) -> String {
    match clone_url.strip_prefix("https://github.com/") {
        Some(rest) => {
            let trimmed = rest.trim_end_matches('/');
            if trimmed.ends_with(".git") {
                format!("git@github.com:{trimmed}")
            } else {
                format!("git@github.com:{trimmed}.git")
            }
        }
        None => clone_url.to_string(),
    }
}

/// Clone one repository to `dest` (parent created). Refuses a dest that
/// already holds a clone — a name collision with a different remote must
/// surface, never silently merge. Registration/indexing is the scan
/// path's job afterwards (the caller enqueues it).
pub async fn clone_repository(clone_url: &str, dest: &Path) -> Result<(), String> {
    if dest.join(".git").exists() {
        return Err(format!("already cloned: {}", dest.display()));
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let url = ssh_clone_url(clone_url);
    let dest_s = dest.to_string_lossy().into_owned();
    let joined = tokio::task::spawn_blocking(move || {
        let out = std::process::Command::new("git")
            .arg("clone")
            .arg(&url)
            .arg(&dest_s)
            .output()
            .map_err(|e| format!("git clone could not run: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let tail: String = stderr.chars().rev().take(500).collect::<String>().chars().rev().collect();
            Err(format!("git clone {url} failed ({}): {tail}", out.status))
        }
    })
    .await
    .map_err(|e| format!("clone task panicked: {e}"))?;
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str, clone_url: &str) -> TeamRepo {
        TeamRepo {
            name: name.to_string(),
            full_name: format!("sensei-hq/{name}"),
            clone_url: clone_url.to_string(),
            default_branch: Some("develop".to_string()),
        }
    }

    #[test]
    fn plan_matches_by_normalized_key_across_url_forms() {
        let existing: HashSet<String> =
            ["github.com/sensei-hq/smith-story".to_string()].into_iter().collect();
        let repos = vec![
            repo("smith-story", "https://github.com/Sensei-HQ/smith-story.git"),
            repo("not-cloned", "git@github.com:sensei-hq/not-cloned.git"),
        ];
        let (matched, missing) = plan_team_connect(&repos, &existing);
        assert_eq!(matched, vec!["github.com/sensei-hq/smith-story"]);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].name, "not-cloned");
    }

    #[test]
    fn clone_dest_groups_multi_repo_and_flattens_single() {
        let root = Path::new("/watch");
        assert_eq!(
            clone_dest(root, Some("story-smith"), "smith-story"),
            Path::new("/watch/story-smith/smith-story")
        );
        assert_eq!(clone_dest(root, None, "solo"), Path::new("/watch/solo"));
    }

    #[test]
    fn ssh_url_converts_only_github_https() {
        assert_eq!(
            ssh_clone_url("https://github.com/sensei-hq/sensei.git"),
            "git@github.com:sensei-hq/sensei.git"
        );
        assert_eq!(
            ssh_clone_url("https://github.com/sensei-hq/sensei"),
            "git@github.com:sensei-hq/sensei.git"
        );
        assert_eq!(
            ssh_clone_url("git@github.com:sensei-hq/sensei.git"),
            "git@github.com:sensei-hq/sensei.git"
        );
        assert_eq!(
            ssh_clone_url("https://gitlab.example.com/a/b.git"),
            "https://gitlab.example.com/a/b.git"
        );
        assert_eq!(ssh_clone_url("/tmp/local-repo"), "/tmp/local-repo");
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[tokio::test]
    async fn clone_repository_clones_a_local_repo_and_refuses_a_second_clone() {
        let src = tempfile::tempdir().unwrap();
        git(src.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(src.path().join("README.md"), "hi").unwrap();
        git(src.path(), &["add", "."]);
        git(src.path(), &["commit", "-q", "-m", "c1"]);

        let dest_root = tempfile::tempdir().unwrap();
        let dest = clone_dest(dest_root.path(), Some("team"), "cloned");
        clone_repository(src.path().to_string_lossy().as_ref(), &dest).await.unwrap();
        assert!(dest.join(".git").exists(), "clone landed at the dest");
        assert!(dest.join("README.md").exists());

        let err = clone_repository(src.path().to_string_lossy().as_ref(), &dest).await.unwrap_err();
        assert!(err.contains("already cloned"), "{err}");
    }
}
