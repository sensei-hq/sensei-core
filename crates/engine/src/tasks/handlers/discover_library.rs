//! A dependency's library, discovered from its repository (#341).
//!
//! A scanned repo's dependencies lead to their repositories
//! ([`dependency_repos`]); a repository that ships a `sensei.library.json` is a
//! library, and its docs, skills and agents are registered here — read at the
//! ref the dependent is pinned to. The scan only queues the work: the network
//! read happens in this task, never in the scan.

use std::path::{Path, PathBuf};

use crate::tasks::executor::TaskContext;
use crate::tasks::{Task, TaskKind};
use sensei_indexer::libraries::dependencies::{
    DependencyRepo, dependency_repos, dependency_sites, read_remote_manifest, read_site_manifest,
};

/// How long a repository's answer stands before a scan asks it again.
pub const RECHECK_HOURS: i32 = 24;

/// Read the dependency's manifest from its repository and register the library.
pub async fn discover_library(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    discover_with(ctx, task, fetch_text).await
}

/// A URL's body; `None` for a 404 — a repository without a manifest.
async fn fetch_text(url: String) -> Result<Option<String>, String> {
    let client = crate::http::bounded_builder()
        .user_agent("sensei-daemon")
        .build()
        .map_err(|e| format!("HTTP client: {e}"))?;
    let resp = client.get(&url).send().await.map_err(|e| format!("{url}: {e}"))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let resp = resp.error_for_status().map_err(|e| format!("{url}: {e}"))?;
    resp.text().await.map(Some).map_err(|e| format!("{url}: {e}"))
}

pub async fn discover_with<F, Fut>(ctx: &TaskContext, task: &Task, fetch: F) -> Result<u32, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<String>, String>>,
{
    let payload =
        task.url.as_deref().ok_or("discover_library: the dependency is missing (task.url)")?;
    // A site payload (`{"site": …}`, issue #21) discovers from the
    // site's `.well-known` manifest instead of a dependency repository.
    let site_payload = serde_json::from_str::<serde_json::Value>(payload).ok().and_then(|v| {
        if v.get("owner").is_some() {
            None
        } else {
            v.get("site").and_then(|s| s.as_str()).map(str::to_string)
        }
    });
    if let Some(site) = site_payload {
        return discover_site_with(ctx, &site, fetch).await;
    }
    let dep: DependencyRepo = serde_json::from_str(payload)
        .map_err(|e| format!("discover_library: unreadable dependency {payload}: {e}"))?;
    let Some(m) = read_remote_manifest(&dep, fetch).await? else {
        return Ok(0); // not a library — the common case
    };
    register_and_queue_docs(ctx, &dep, &m).await
}

/// Discover from a site's `.well-known` manifest (issue #21): the same
/// registration as the repository flow when the manifest names a
/// repository, or a site-only registration when it does not.
async fn discover_site_with<F, Fut>(ctx: &TaskContext, site: &str, fetch: F) -> Result<u32, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<String>, String>>,
{
    let Some(m) = read_site_manifest(site, fetch).await? else {
        return Ok(0); // the site publishes no manifest — not a library
    };
    let repository = m.repository.as_deref().and_then(|url| {
        let path = url.strip_prefix("https://github.com/").unwrap_or(url);
        let (owner, repo) = path.split_once('/')?;
        Some((owner.to_string(), repo.trim_end_matches('/').to_string()))
    });
    match repository {
        Some((owner, repo)) => {
            let dep = DependencyRepo {
                owner,
                repo,
                git_ref: m.git_ref.clone(),
                ecosystem: m.ecosystem.clone().unwrap_or_else(|| "docs".to_string()),
                packages: Vec::new(),
            };
            register_and_queue_docs(ctx, &dep, &m).await
        }
        None => {
            let id = crate::tasks::code_index::libraries::register_site_library(ctx.pg(), site, &m)
                .await?;
            tracing::info!(library = %m.library, site, "discover_library: registered from its site");
            let _ = id;
            Ok(1)
        }
    }
}

/// Register a discovered manifest against its repository and queue its
/// docs — the tail both discovery flows share.
async fn register_and_queue_docs(
    ctx: &TaskContext,
    dep: &DependencyRepo,
    m: &sensei_indexer::libraries::ResolvedManifest,
) -> Result<u32, String> {
    let id =
        crate::tasks::code_index::libraries::register_dependency_library(ctx.pg(), dep, m).await?;
    // Its docs, through the one docs route: index_library reads a GitHub tree.
    if let Some(path) = m.llms_path.as_deref().filter(|p| !p.contains("..")) {
        let url = format!(
            "https://github.com/{}/{}/tree/{}/{}",
            dep.owner,
            dep.repo,
            dep.git_ref.as_deref().unwrap_or("HEAD"),
            path.trim_matches('/')
        );
        ctx.queue
            .enqueue_unique(
                Task::new(TaskKind::IndexLibrary, &id.to_string(), &m.library).with_url(&url),
            )
            .await;
    }
    tracing::info!(library = %m.library, repository = %dep.url(), "discover_library: registered");
    Ok(1)
}

/// Queue a discovery for each repository a repo's dependencies come from —
/// except one whose library is held locally (its own scan registers it, from
/// the working copy) and one already asked within [`RECHECK_HOURS`].
pub async fn enqueue_dependency_discovery(
    ctx: &TaskContext,
    repo_root: &Path,
    package_jsons: &[PathBuf],
) -> Result<u32, String> {
    let deps = dependency_repos(repo_root, package_jsons);
    let sites = dependency_sites(repo_root, package_jsons);
    if deps.is_empty() && sites.is_empty() {
        return Ok(0);
    }
    let keys: Vec<(String, String)> = deps.iter().map(|d| (d.url(), d.key())).collect();
    let settled = ctx.pg().dependency_repos_settled(&keys, RECHECK_HOURS).await?;
    let mut queued = 0;
    for dep in deps.iter().filter(|d| !settled.contains(&d.key())) {
        let payload = serde_json::to_string(dep).map_err(|e| format!("discover_library: {e}"))?;
        let task = Task::new(TaskKind::DiscoverLibrary, &dep.url(), &dep.key()).with_url(&payload);
        if ctx.queue.enqueue_unique(task).await.is_some() {
            queued += 1;
        }
    }
    // Dependency homepages are discovery sites (issue #21): the same
    // task kind, a `{"site": …}` payload, settled by the site URL.
    let site_keys: Vec<(String, String)> = sites.iter().map(|s| (s.clone(), s.clone())).collect();
    let settled_sites = ctx.pg().dependency_repos_settled(&site_keys, RECHECK_HOURS).await?;
    for site in sites.iter().filter(|s| !settled_sites.contains(s.as_str())) {
        let payload = serde_json::json!({ "site": site }).to_string();
        let task = Task::new(TaskKind::DiscoverLibrary, site, site).with_url(&payload);
        if ctx.queue.enqueue_unique(task).await.is_some() {
            queued += 1;
        }
    }
    Ok(queued)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::test_support::make_ctx;

    fn dep(owner: &str, repo: &str, packages: &[&str]) -> DependencyRepo {
        DependencyRepo {
            owner: owner.into(),
            repo: repo.into(),
            git_ref: Some("v2.0.0".into()),
            ecosystem: "npm".into(),
            packages: packages.iter().map(|p| p.to_string()).collect(),
        }
    }

    fn task_for(d: &DependencyRepo) -> Task {
        Task::new(TaskKind::DiscoverLibrary, &d.url(), &d.key())
            .with_url(&serde_json::to_string(d).unwrap())
    }

    /// A dependency whose repository ships a manifest becomes a library with
    /// its skills, its packages — the ones the manifest names and the ones the
    /// dependent uses — its repository, and its docs queued from the pinned ref.
    #[tokio::test]
    async fn a_dependencys_repository_manifest_registers_its_library() {
        let ctx = make_ctx().await;
        let uniq = uuid::Uuid::new_v4().simple().to_string();
        let lib = format!("dlib{}", &uniq[..12]);
        let d = dep("acme", &lib, &[&format!("@{lib}/ui")]);
        let base = format!("https://raw.githubusercontent.com/acme/{lib}/v2.0.0");
        let files: std::collections::HashMap<String, String> = [
            (
                format!("{base}/sensei.library.json"),
                format!(
                    r#"{{"library":"{lib}","version":">=2","documents":"2.0.0",
                        "packages":["@{lib}/core"],"llms":{{"path":"docs/llms"}},
                        "skills":[{{"name":"{lib}","focus":"use","path":"skills/a/SKILL.md"}}]}}"#
                ),
            ),
            (format!("{base}/skills/a/SKILL.md"), "# use it".to_string()),
        ]
        .into_iter()
        .collect();
        let fetch = |url: String| {
            let hit = files.get(&url).cloned();
            async move { Ok(hit) }
        };

        assert_eq!(discover_with(&ctx, &task_for(&d), fetch).await.unwrap(), 1);

        let skills = ctx.pg().list_library_skills(&lib).await.unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0]["body"], "# use it", "the body is read from the same ref");
        let id = ctx.pg().library_id_for(&lib).await.unwrap().expect("registered");
        for pkg in [format!("@{lib}/core"), format!("@{lib}/ui")] {
            assert_eq!(ctx.pg().library_id_for(&pkg).await.unwrap(), Some(id), "{pkg}");
        }
        assert_eq!(
            ctx.pg().library_repository_url(&id).await.unwrap().as_deref(),
            Some(d.url().as_str())
        );
        assert!(
            ctx.queue.has_pending_kind_folder(TaskKind::IndexLibrary, &id.to_string()).await,
            "its docs are indexed from the repository"
        );
    }

    /// No manifest in the repository: nothing is registered, and it is not an error.
    #[tokio::test]
    async fn a_dependency_without_a_manifest_registers_nothing() {
        let ctx = make_ctx().await;
        let uniq = uuid::Uuid::new_v4().simple().to_string();
        let d = dep("acme", &format!("plain{}", &uniq[..12]), &["plain"]);
        let got = discover_with(&ctx, &task_for(&d), |_u: String| async { Ok(None) }).await;
        assert_eq!(got.unwrap(), 0);
        assert_eq!(ctx.pg().library_id_for(&d.repo).await.unwrap(), None);
    }

    fn site_task_for(site: &str) -> Task {
        Task::new(TaskKind::DiscoverLibrary, site, site)
            .with_url(&serde_json::json!({ "site": site }).to_string())
    }

    /// Issue #21: a library's site publishes the manifest under
    /// `.well-known`; discovery from the site alone (no watched working
    /// copy, no dependency repository scan) registers it identically.
    #[tokio::test]
    async fn a_site_well_known_manifest_registers_its_library() {
        let ctx = make_ctx().await;
        let uniq = uuid::Uuid::new_v4().simple().to_string();
        let lib = format!("wlib{}", &uniq[..10]);
        let site = "https://widgets.example.com";
        let files: std::collections::HashMap<String, String> = [
            (
                format!("{site}/.well-known/sensei.library.json"),
                format!(
                    r#"{{"library":"{lib}","version":">=1","repo":"github:acme/{lib}",
                        "llms":{{"path":"docs/llms"}},
                        "skills":[{{"name":"{lib}","focus":"use","path":"skills/w/SKILL.md"}}]}}"#
                ),
            ),
            (
                format!("https://raw.githubusercontent.com/acme/{lib}/HEAD/skills/w/SKILL.md"),
                "# from the repo".to_string(),
            ),
        ]
        .into_iter()
        .collect();
        let fetch = |url: String| {
            let hit = files.get(&url).cloned();
            async move { Ok(hit) }
        };

        assert_eq!(discover_with(&ctx, &site_task_for(site), fetch).await.unwrap(), 1);

        let skills = ctx.pg().list_library_skills(&lib).await.unwrap();
        assert_eq!(skills[0]["body"], "# from the repo");
        let id = ctx.pg().library_id_for(&lib).await.unwrap().expect("registered");
        assert_eq!(
            ctx.pg().library_repository_url(&id).await.unwrap().as_deref(),
            Some(format!("https://github.com/acme/{lib}").as_str())
        );
        assert!(
            ctx.queue.has_pending_kind_folder(TaskKind::IndexLibrary, &id.to_string()).await,
            "its docs are queued from the repository the manifest names"
        );
    }

    #[tokio::test]
    async fn a_site_without_a_well_known_manifest_registers_nothing() {
        let ctx = make_ctx().await;
        let got =
            discover_with(&ctx, &site_task_for("https://plain.example.com"), |_u: String| async {
                Ok(None)
            })
            .await;
        assert_eq!(got.unwrap(), 0);
    }

    /// A dependency's homepage is a discovery site: queued beside the
    /// repository discoveries, once (pending dedupe settles the repeat).
    #[tokio::test]
    async fn a_scan_queues_site_discovery_from_dependency_homepages() {
        let ctx = make_ctx().await;
        let uniq = uuid::Uuid::new_v4().simple().to_string();
        let dep_name = format!("homedep{}", &uniq[..8]);
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let deps: serde_json::Map<String, serde_json::Value> =
            [(dep_name.clone(), serde_json::json!("^1"))].into_iter().collect();
        std::fs::write(
            root.join("package.json"),
            serde_json::json!({"dependencies": deps}).to_string(),
        )
        .unwrap();
        let dir = root.join("node_modules").join(&dep_name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            r#"{"homepage": "https://homedep.example.com/docs/"}"#,
        )
        .unwrap();

        let queued =
            enqueue_dependency_discovery(&ctx, root, &[root.join("package.json")]).await.unwrap();
        assert_eq!(queued, 1, "the homepage queues one site discovery");
        assert!(
            ctx.queue
                .has_pending_kind_folder(
                    TaskKind::DiscoverLibrary,
                    "https://homedep.example.com/docs/"
                )
                .await,
            "the site task sits under the site URL"
        );
        let again =
            enqueue_dependency_discovery(&ctx, root, &[root.join("package.json")]).await.unwrap();
        assert_eq!(again, 0, "a pending site discovery is not queued twice");
    }

    /// A scan queues one discovery per dependency repository; a repository
    /// asked today, or whose library is scanned here from a watched working
    /// copy, is not asked again. A working copy nothing watches any more is
    /// not one: kavach's path was recorded by a manual scan and never refreshed.
    #[tokio::test]
    async fn a_scan_queues_discovery_once_a_day_and_never_for_a_watched_library() {
        let ctx = make_ctx().await;
        let uniq = uuid::Uuid::new_v4().simple().to_string();
        let (fresh, asked, local, stale) = (
            format!("fresh{}", &uniq[..10]),
            format!("asked{}", &uniq[..10]),
            format!("local{}", &uniq[..10]),
            format!("stale{}", &uniq[..10]),
        );
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let names = [&fresh, &asked, &local, &stale];
        let deps: serde_json::Map<String, serde_json::Value> =
            names.iter().map(|n| (n.to_string(), serde_json::json!("^1"))).collect();
        std::fs::write(
            root.join("package.json"),
            serde_json::json!({"dependencies": deps}).to_string(),
        )
        .unwrap();
        for n in names {
            let dir = root.join("node_modules").join(n);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("package.json"),
                format!(r#"{{"repository": "github:acme/{n}"}}"#),
            )
            .unwrap();
        }
        // `asked`: discovered an hour ago.
        let pg = ctx.pg();
        let run = pg
            .start_task_execution(&sensei_store::pg_store::TaskExecutionStart {
                task_id: 1,
                parent_task_id: None,
                task_kind: "discover_library",
                folder_path: &format!("https://github.com/acme/{asked}"),
                path: &format!("acme/{asked}"),
                retry_number: 0,
                retried_from: None,
            })
            .await
            .unwrap();
        pg.complete_task_execution(&run, 0, 10, None).await.unwrap();
        // `local`: a library this machine scans, from a working copy under a
        // watched folder. `stale`: a working copy no watched folder holds.
        let watched = format!("/tmp/watched-{uniq}");
        pg.add_watch_root(&watched, "watched", &serde_json::json!([])).await.unwrap();
        for (name, path) in
            [(&local, format!("{watched}/{local}")), (&stale, format!("/tmp/gone-{uniq}"))]
        {
            let id = pg
                .upsert_library(&sensei_store::pg_store::LibraryRow {
                    name,
                    ecosystem: "npm",
                    version: None,
                    description: None,
                    source_type: None,
                    base_url: None,
                })
                .await
                .unwrap();
            pg.set_library_local_path(&id, &path).await.unwrap();
            pg.set_library_repository_url(&id, &format!("https://github.com/acme/{name}"))
                .await
                .unwrap();
        }

        let queued =
            enqueue_dependency_discovery(&ctx, root, &[root.join("package.json")]).await.unwrap();

        assert_eq!(queued, 2, "the repository nobody has asked, and the unwatched copy's");
        for name in [&fresh, &stale] {
            let url = format!("https://github.com/acme/{name}");
            assert!(ctx.queue.has_pending_kind_folder(TaskKind::DiscoverLibrary, &url).await);
        }
    }
}
