//! Scheduled builds-volume reclaim (#30 phase 3), mirroring the pruners:
//! config-read failures propagate to the ticker (logged, retried next
//! pass), a missing volume is an honest no-op, and per-candidate failures
//! inside a pass are logged by the outcome, never fatal.
//!
//! Settings: `builds_volume.root` (default `/Volumes/Builds`),
//! `builds_volume.keep_days` (default 2). Roots scanned: the volume plus
//! every registered watch root.

use std::sync::Arc;

use sensei_store::pg_store::PgStore;

use crate::tasks::ticker;

const ROOT_KEY: &str = "builds_volume.root";
const KEEP_DAYS_KEY: &str = "builds_volume.keep_days";
const DEFAULT_ROOT: &str = "/Volumes/Builds";

/// The housekeeping ticker for this worker, beside the pruners' spawns.
pub fn spawn(pg: Arc<PgStore>) {
    tokio::spawn(async move {
        ticker::run_scheduled(
            pg.clone(),
            "builds_reclaim",
            Arc::new(crate::notifications::DesktopNotifier),
            move || {
                let pg = pg.clone();
                async move { reclaim_once(&pg).await }
            },
        )
        .await;
    });
}

/// One pass: report candidates over the volume + watch roots, apply them,
/// log the outcome. Fail-open by design — see the module docs.
pub async fn reclaim_once(pg: &PgStore) -> Result<(), String> {
    let configured_root = pg.get_config(ROOT_KEY).await?;
    let root_text = configured_root.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let volume = std::path::PathBuf::from(root_text.unwrap_or(DEFAULT_ROOT));
    if !volume.is_dir() {
        tracing::debug!(
            volume = %volume.display(),
            "builds_reclaim: no builds volume here; nothing to reclaim"
        );
        return Ok(());
    }
    let keep_days = crate::builds_volume::effective_keep_days(pg.get_config(KEEP_DAYS_KEY).await?);

    let mut roots = vec![volume.clone()];
    match pg.list_watch_roots_to_sync().await {
        Ok(rows) => {
            for r in &rows {
                if let Some(path) = r["path"].as_str()
                    && !path.is_empty()
                {
                    let p = std::path::PathBuf::from(path);
                    if !roots.contains(&p) {
                        roots.push(p);
                    }
                }
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "builds_reclaim: list_watch_roots failed; volume only");
        }
    }

    let candidates =
        crate::builds_volume::reclaim_candidates(&roots, keep_days, std::time::SystemTime::now());
    if candidates.is_empty() {
        return Ok(());
    }
    let outcome = crate::builds_volume::apply_reclaim(&candidates, &volume);
    let freed: u64 = outcome.cleaned.iter().map(|c| c.size_bytes).sum();
    tracing::info!(
        cleaned = outcome.cleaned.len(),
        failed = outcome.failed.len(),
        freed_bytes = freed,
        "builds_reclaim: volume reclaimed"
    );
    for (path, error) in &outcome.failed {
        tracing::warn!(path = %path.display(), error = %error, "builds_reclaim: candidate failed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    /// Make a fixture dir genuinely cargo-owned so `cargo clean` accepts it.
    fn cargo_own(dir: &Path) {
        let dummy = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dummy.path().join("src")).unwrap();
        std::fs::write(
            dummy.path().join("Cargo.toml"),
            "[workspace]\n[package]\nname=\"reclaim\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
        )
        .unwrap();
        std::fs::write(dummy.path().join("src/lib.rs"), "").unwrap();
        let st = Command::new("cargo")
            .env_remove("CARGO_TARGET_DIR")
            .args(["build", "--offline", "--manifest-path"])
            .arg(dummy.path().join("Cargo.toml"))
            .arg("--target-dir")
            .arg(dir)
            .status()
            .unwrap();
        assert!(st.success(), "cargo build into {dir:?}");
    }

    fn aged_cache(root: &Path, name: &str) -> std::path::PathBuf {
        let dir = root.join(name);
        cargo_own(&dir); // cargo creates the dir + its CACHEDIR.TAG
        let st = Command::new("find")
            .arg(&dir)
            .args(["-exec", "touch", "-t", "202001010000", "{}", "+"])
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
        pg.set_config("builds_volume.root", "/nonexistent-builds-volume-xyz").await.unwrap();
        reclaim_once(&pg).await.unwrap();
    }
}
