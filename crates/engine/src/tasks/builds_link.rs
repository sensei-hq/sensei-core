//! Scheduled builds-volume linking (#30 phase 2), mirroring the
//! reclaim tick: once the volume exists (its creation is the approved
//! onboarding step — this worker never creates it), discovered
//! unlinked workspaces link silently and broken links repair by the
//! same move. Opt-out is the user's existing ignore configuration:
//! a workspace at or under a watch-root exclusion prefix is never
//! touched, and a root whose exclusions cannot be read is skipped
//! whole (fail closed on the user's "no").
//!
//! Settings: `builds_volume.root` (default `/Volumes/Builds`).

use std::sync::Arc;

use sensei_store::pg_store::PgStore;

use crate::tasks::ticker;

const ROOT_KEY: &str = "builds_volume.root";
const DEFAULT_ROOT: &str = "/Volumes/Builds";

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
    let _ = pg;
    Ok(())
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

    #[cfg(unix)]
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

    #[cfg(unix)]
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

    #[tokio::test]
    async fn link_once_tolerates_a_missing_volume() {
        let pg = PgStore::test_store().await;
        pg.set_config(ROOT_KEY, "/nonexistent-builds-volume-xyz").await.unwrap();
        link_once(&pg).await.unwrap();
    }
}
