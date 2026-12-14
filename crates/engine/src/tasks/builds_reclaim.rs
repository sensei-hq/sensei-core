//! Phase 3 (#30): the scheduled builds-reclaim tick — tests first; the
//! implementation lands against them. See `openspec/changes/builds-volume/`.

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    fn aged_cache(root: &Path, name: &str) -> std::path::PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join("debug")).unwrap();
        std::fs::write(dir.join("CACHEDIR.TAG"), "Signature: cargo\n").unwrap();
        std::fs::write(dir.join("debug/app"), "payload").unwrap();
        let st = Command::new("touch")
            .arg("-t")
            .arg("202001010000")
            .arg(dir.join("debug/app"))
            .arg(dir.join("CACHEDIR.TAG"))
            .arg(dir.join("debug"))
            .arg(&dir)
            .status()
            .unwrap();
        assert!(st.success());
        dir
    }

    #[tokio::test]
    async fn reclaim_once_clears_idle_stale_copies() {
        let pg = PgStore::test_store().await;
        let tmp = tempfile::tempdir().unwrap();
        let vol = tmp.path().join("Builds");
        std::fs::create_dir_all(&vol).unwrap();
        let stale = aged_cache(&vol, "ws.stale-20261213093915");
        pg.set_config("builds_volume.root", vol.to_str().unwrap()).await.unwrap();

        reclaim_once(&pg).await.unwrap();
        assert!(!stale.exists(), "idle stale copy reclaimed by the tick");
    }

    #[tokio::test]
    async fn reclaim_once_tolerates_a_missing_volume() {
        let pg = PgStore::test_store().await;
        pg.set_config("builds_volume.root", "/nonexistent-builds-volume-xyz")
            .await
            .unwrap();
        reclaim_once(&pg).await.unwrap();
    }
}
