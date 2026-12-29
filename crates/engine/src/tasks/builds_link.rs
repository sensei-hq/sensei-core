//! Scheduled builds-volume linking (#30 phase 2), mirroring the
//! reclaim tick: once the volume exists (its creation is the approved
//! onboarding step — this worker never creates it), discovered
//! unlinked workspaces link silently and broken links repair by the
//! same move. Opt-out is the user's existing ignore configuration:
//! a workspace at or under a watch-root exclusion prefix is never
//! touched, and a root whose exclusions cannot be read is skipped
//! whole (fail closed on the user's "no").
//!
//! Settings: `builds_volume.root` (platform default — see
//! `builds_volume::resolve_volume_root`),
//! `builds_volume.link_node_modules` (`true` opts into bun
//! `node_modules` linking — the one ecosystem proven to tolerate a
//! cross-volume symlink; see `builds_volume::node_modules_opted_in`),
//! `builds_volume.link_jvm_target` (same opt-in for Maven `target/`;
//! Gradle is unspiked and never offered),
//! `builds_volume.link_swift_build` (same opt-in for SwiftPM
//! `.build/`; spike-proven, see `builds_volume::swift_build_opted_in`).

use std::sync::Arc;

use sensei_store::pg_store::PgStore;

use crate::tasks::ticker;

const ROOT_KEY: &str = "builds_volume.root";
const NODE_MODULES_KEY: &str = "builds_volume.link_node_modules";
const JVM_TARGET_KEY: &str = "builds_volume.link_jvm_target";
const SWIFT_BUILD_KEY: &str = "builds_volume.link_swift_build";

/// The housekeeping ticker for this worker, beside the reclaim spawn.
pub fn spawn(pg: Arc<PgStore>) {
    tokio::spawn(async move {
        ticker::run_scheduled(
            pg.clone(),
            "builds_link",
            Arc::new(crate::notifications::DesktopNotifier),
            move || {
                let pg = pg.clone();
                async move { link_once(&pg).await }
            },
        )
        .await;
    });
}

/// One pass over every non-paused watch root. Fail-open by design —
/// see the module docs.
pub async fn link_once(pg: &PgStore) -> Result<(), String> {
    let volume = crate::builds_volume::resolve_volume_root(pg.get_config(ROOT_KEY).await?);
    let link_node_modules =
        crate::builds_volume::node_modules_opted_in(pg.get_config(NODE_MODULES_KEY).await?);
    let link_jvm_target =
        crate::builds_volume::jvm_target_opted_in(pg.get_config(JVM_TARGET_KEY).await?);
    let link_swift_build =
        crate::builds_volume::swift_build_opted_in(pg.get_config(SWIFT_BUILD_KEY).await?);
    if !volume.is_dir() {
        // No volume, no setup approval to lean on: the daemon never
        // creates it (onboarding does), so there is nothing to do.
        tracing::debug!(
            volume = %volume.display(),
            "builds_link: no builds volume here; nothing to link"
        );
        return Ok(());
    }
    let roots = match pg.list_watch_roots_to_sync().await {
        Ok(rows) => rows,
        Err(e) => return Err(format!("builds_link: list watch roots: {e}")),
    };

    let stamp = chrono::Local::now().format("%Y%m%d%H%M%S").to_string();
    let mut linked: Vec<std::path::PathBuf> = Vec::new();
    let mut recreated: Vec<std::path::PathBuf> = Vec::new();
    let mut failed: Vec<(std::path::PathBuf, String)> = Vec::new();

    for row in &roots {
        let Some(path) = row["path"].as_str().filter(|s| !s.is_empty()) else { continue };
        let root = std::path::PathBuf::from(path);
        // Fail closed on the user's "no": a root whose exclusions
        // cannot be read is skipped whole, never linked blind.
        let Ok(prefixes) = pg.root_exclusion_prefixes(path).await else {
            tracing::warn!(
                root = %root.display(),
                "builds_link: exclusions unreadable; root skipped"
            );
            continue;
        };
        let excluded: Vec<std::path::PathBuf> =
            prefixes.into_iter().map(std::path::PathBuf::from).collect();
        let name_root = script_name_root(&root);
        let statuses: Vec<crate::builds_volume::WorkspaceStatus> =
            crate::builds_volume::discover_workspaces(&root)
                .iter()
                .map(|ws| crate::builds_volume::workspace_status(ws, &volume, &name_root))
                .collect();

        let candidates = crate::builds_volume::link_candidates(&statuses, &volume, &excluded);
        let outcome = crate::builds_volume::apply_links(&candidates, &stamp);
        linked.extend(outcome.linked);
        failed.extend(outcome.failed);

        // Opt-in bun node_modules pass (#30 phase 4): same exclusions,
        // same fail-closed root rule (this whole block sits after it).
        if link_node_modules {
            let nm_statuses: Vec<crate::builds_volume::NodeModulesStatus> =
                crate::builds_volume::discover_bun_packages(&root)
                    .iter()
                    .map(|pkg| crate::builds_volume::node_modules_status(pkg, &volume, &name_root))
                    .collect();
            let nm_candidates =
                crate::builds_volume::node_modules_candidates(&nm_statuses, &volume, &excluded);
            let nm_outcome = crate::builds_volume::apply_node_modules_links(&nm_candidates, &stamp);
            linked.extend(nm_outcome.linked);
            failed.extend(nm_outcome.failed);
        }

        // Opt-in Maven target pass (#30 phase 4): same exclusions.
        if link_jvm_target {
            let jvm_statuses: Vec<crate::builds_volume::JvmTargetStatus> =
                crate::builds_volume::discover_maven_projects(&root)
                    .iter()
                    .map(|pkg| crate::builds_volume::jvm_target_status(pkg, &volume, &name_root))
                    .collect();
            let jvm_candidates =
                crate::builds_volume::jvm_target_candidates(&jvm_statuses, &volume, &excluded);
            let jvm_outcome = crate::builds_volume::apply_jvm_target_links(&jvm_candidates, &stamp);
            linked.extend(jvm_outcome.linked);
            failed.extend(jvm_outcome.failed);
        }

        // Opt-in Swift `.build` pass (#112): same exclusions.
        if link_swift_build {
            let sw_statuses: Vec<crate::builds_volume::SwiftBuildStatus> =
                crate::builds_volume::discover_swift_packages(&root)
                    .iter()
                    .map(|pkg| crate::builds_volume::swift_build_status(pkg, &volume, &name_root))
                    .collect();
            let sw_candidates =
                crate::builds_volume::swift_build_candidates(&sw_statuses, &volume, &excluded);
            let sw_outcome = crate::builds_volume::apply_swift_build_links(&sw_candidates, &stamp);
            linked.extend(sw_outcome.linked);
            failed.extend(sw_outcome.failed);
        }

        // A linked workspace whose volume folder vanished (deleted by
        // hand) gets the folder back; the symlink itself is intact.
        for st in &statuses {
            if st.state == crate::builds_volume::LinkState::Linked
                && !st.volume_folder.is_dir()
                && !excluded.iter().any(|p| st.workspace.starts_with(p))
            {
                match crate::builds_volume::ensure_volume_folder(&st.volume_folder) {
                    Ok(()) => recreated.push(st.workspace.clone()),
                    Err(e) => failed.push((st.workspace.clone(), e)),
                }
            }
        }
    }

    if !linked.is_empty() || !recreated.is_empty() || !failed.is_empty() {
        tracing::info!(
            linked = linked.len(),
            recreated = recreated.len(),
            failed = failed.len(),
            "builds_link: pass complete"
        );
    }
    for (path, error) in &failed {
        tracing::warn!(path = %path.display(), error = %error, "builds_link: workspace failed");
    }
    Ok(())
}

/// The name root the script uses (`$HOME/Developer`): folder names
/// must match what `link-build-dir` already created on the volume.
/// Without a HOME there is nothing script-made to match, so the
/// watch root itself names its workspaces.
fn script_name_root(watch_root: &std::path::Path) -> std::path::PathBuf {
    match std::env::var_os("HOME") {
        Some(home) if !home.is_empty() => std::path::PathBuf::from(home).join("Developer"),
        _ => watch_root.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    async fn cleanup_root(pg: &PgStore, id: uuid::Uuid) {
        let _ = sqlx_core::query::query("DELETE FROM sensei.folders_to_watch WHERE id = $1")
            .bind(id)
            .execute(pg.pool())
            .await;
    }

    #[cfg(any(unix, windows))]
    #[tokio::test]
    async fn link_once_links_unlinked_workspace() {
        let pg = PgStore::test_store().await;
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        std::fs::create_dir_all(&vol).unwrap();
        let ws = dev.join("repo");
        write(&ws.join("Cargo.lock"), "");
        write(&ws.join("target/debug/app"), "payload");
        let root_id =
            pg.add_watch_root(dev.to_str().unwrap(), "dev", &serde_json::json!([])).await.unwrap();
        pg.set_config(ROOT_KEY, vol.to_str().unwrap()).await.unwrap();

        link_once(&pg).await.unwrap();

        let target = ws.join("target");
        assert!(target.is_symlink(), "target linked by the tick");
        let dest = std::fs::read_link(&target).unwrap();
        assert_eq!(dest.parent(), Some(vol.as_path()), "link lands on the volume: {dest:?}");
        assert!(dest.join("CACHEDIR.TAG").is_file());
        assert_eq!(std::fs::read_to_string(dest.join("debug/app")).unwrap(), "payload");
        cleanup_root(&pg, root_id).await;
    }

    #[cfg(any(unix, windows))]
    #[tokio::test]
    async fn link_once_skips_excluded_workspace() {
        let pg = PgStore::test_store().await;
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        std::fs::create_dir_all(&vol).unwrap();
        let ws = dev.join("repo");
        write(&ws.join("Cargo.lock"), "");
        write(&ws.join("target/debug/app"), "payload");
        let root_id = pg
            .add_watch_root(dev.to_str().unwrap(), "dev", &serde_json::json!(["repo"]))
            .await
            .unwrap();
        pg.set_config(ROOT_KEY, vol.to_str().unwrap()).await.unwrap();

        link_once(&pg).await.unwrap();

        let target = ws.join("target");
        assert!(!target.is_symlink(), "excluded workspace stays a real directory");
        assert_eq!(std::fs::read_to_string(target.join("debug/app")).unwrap(), "payload");
        cleanup_root(&pg, root_id).await;
    }

    #[cfg(any(unix, windows))]
    #[tokio::test]
    async fn link_once_links_bun_node_modules_only_when_opted_in() {
        let pg = PgStore::test_store().await;
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        std::fs::create_dir_all(&vol).unwrap();
        let pkg = dev.join("app");
        write(&pkg.join("package.json"), "{}");
        write(&pkg.join("bun.lockb"), "");
        write(&pkg.join("node_modules/is-odd/index.js"), "payload");
        let root_id =
            pg.add_watch_root(dev.to_str().unwrap(), "dev", &serde_json::json!([])).await.unwrap();
        pg.set_config(ROOT_KEY, vol.to_str().unwrap()).await.unwrap();

        // Default (no opt-in): node_modules untouched.
        link_once(&pg).await.unwrap();
        assert!(!pkg.join("node_modules").is_symlink(), "opt-in off: untouched");

        pg.set_config(NODE_MODULES_KEY, "true").await.unwrap();
        link_once(&pg).await.unwrap();

        let modules = pkg.join("node_modules");
        assert!(modules.is_symlink(), "opted in: bun node_modules linked by the tick");
        assert_eq!(std::fs::read_to_string(modules.join("is-odd/index.js")).unwrap(), "payload");
        cleanup_root(&pg, root_id).await;
    }

    #[cfg(any(unix, windows))]
    #[tokio::test]
    async fn link_once_links_maven_target_only_when_opted_in() {
        let pg = PgStore::test_store().await;
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        std::fs::create_dir_all(&vol).unwrap();
        let pkg = dev.join("svc");
        write(&pkg.join("pom.xml"), "<project/>");
        write(&pkg.join("target/classes/A.class"), "payload");
        let root_id =
            pg.add_watch_root(dev.to_str().unwrap(), "dev", &serde_json::json!([])).await.unwrap();
        pg.set_config(ROOT_KEY, vol.to_str().unwrap()).await.unwrap();

        link_once(&pg).await.unwrap();
        assert!(!pkg.join("target").is_symlink(), "opt-in off: untouched");

        pg.set_config(JVM_TARGET_KEY, "true").await.unwrap();
        link_once(&pg).await.unwrap();

        let target = pkg.join("target");
        assert!(target.is_symlink(), "opted in: maven target linked by the tick");
        assert_eq!(std::fs::read_to_string(target.join("classes/A.class")).unwrap(), "payload");
        cleanup_root(&pg, root_id).await;
    }

    #[cfg(any(unix, windows))]
    #[tokio::test]
    async fn link_once_links_swift_build_only_when_opted_in() {
        let pg = PgStore::test_store().await;
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        std::fs::create_dir_all(&vol).unwrap();
        let pkg = dev.join("telly/Packages/TellyCore");
        write(&pkg.join("Package.swift"), "// swift-tools-version: 6.0");
        write(&pkg.join(".build/debug/App.o"), "payload");
        let root_id =
            pg.add_watch_root(dev.to_str().unwrap(), "dev", &serde_json::json!([])).await.unwrap();
        pg.set_config(ROOT_KEY, vol.to_str().unwrap()).await.unwrap();

        // Default (no opt-in): .build untouched.
        link_once(&pg).await.unwrap();
        assert!(!pkg.join(".build").is_symlink(), "opt-in off: untouched");

        pg.set_config(SWIFT_BUILD_KEY, "true").await.unwrap();
        link_once(&pg).await.unwrap();

        let build = pkg.join(".build");
        assert!(build.is_symlink(), "opted in: Swift .build linked by the tick");
        assert_eq!(std::fs::read_to_string(build.join("debug/App.o")).unwrap(), "payload");
        cleanup_root(&pg, root_id).await;
    }

    #[tokio::test]
    async fn link_once_tolerates_a_missing_volume() {
        let pg = PgStore::test_store().await;
        pg.set_config(ROOT_KEY, "/nonexistent-builds-volume-xyz").await.unwrap();
        link_once(&pg).await.unwrap();
    }
}
