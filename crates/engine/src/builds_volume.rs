//! Phase 1 (core #30): read-only builds-volume discovery — implemented
//! against the tests below; see `openspec/changes/builds-volume/`.

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::SystemTime;

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn touch_old(path: &Path) {
        let st = Command::new("touch")
            .arg("-t")
            .arg("202001010000")
            .arg(path)
            .status()
            .unwrap();
        assert!(st.success(), "touch {path:?}");
    }

    fn touch_old_recursive(root: &Path) {
        fn walk(p: &Path) {
            for e in std::fs::read_dir(p).unwrap() {
                let e = e.unwrap();
                let path = e.path();
                if path.is_dir() && !path.is_symlink() {
                    walk(&path);
                }
            }
            touch_old(p);
        }
        walk(root);
    }

    fn git(dir: &Path, args: &[&str]) {
        let st = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", dir)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?} in {dir:?}");
    }

    #[test]
    fn folder_name_mirrors_link_build_dir() {
        let root = Path::new("/home/dev/Developer");
        assert_eq!(
            folder_name(Path::new("/home/dev/Developer/sensei-hq/sensei-core"), root),
            "sensei-hq__sensei-core"
        );
        assert_eq!(
            folder_name(Path::new("/elsewhere/scratch/x"), root),
            "elsewhere__scratch__x"
        );
    }

    #[cfg(unix)]
    #[test]
    fn linked_workspace_is_recognized() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let ws = dev.join("sensei-hq/sensei-core");
        std::fs::create_dir_all(&ws).unwrap();
        let folder = vol.join(folder_name(&ws, &dev));
        write(&folder.join("CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55\n");
        std::os::unix::fs::symlink(&folder, ws.join("target")).unwrap();

        let st = workspace_status(&ws, &vol, &dev);
        assert_eq!(st.state, LinkState::Linked);
        assert_eq!(st.volume_folder, folder);
    }

    #[cfg(unix)]
    #[test]
    fn other_symlink_is_reported_as_is() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let ws = dev.join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, ws.join("target")).unwrap();

        let st = workspace_status(&ws, &vol, &dev);
        assert_eq!(st.state, LinkState::OtherLink(elsewhere));
    }

    #[test]
    fn unlinked_real_target_reports_its_size() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let ws = dev.join("repo");
        write(&ws.join("target/debug/build.out"), "12345");

        let st = workspace_status(&ws, &vol, &dev);
        assert_eq!(st.state, LinkState::Unlinked { size_bytes: Some(5) });
    }

    #[test]
    fn missing_target_is_unlinked_without_size() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let ws = dev.join("repo");
        std::fs::create_dir_all(&ws).unwrap();

        let st = workspace_status(&ws, &vol, &dev);
        assert_eq!(st.state, LinkState::Unlinked { size_bytes: None });
    }

    #[test]
    fn tracked_target_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let ws = dev.join("repo");
        write(&ws.join("target/kept.txt"), "keep me\n");
        git(&ws, &["init", "-q"]);
        git(&ws, &["add", "target/kept.txt"]);
        git(&ws, &["commit", "-qm", "fixture"]);

        let st = workspace_status(&ws, &vol, &dev);
        assert_eq!(st.state, LinkState::Tracked);
    }

    #[test]
    fn discovery_finds_cargo_workspaces_and_prunes() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        for rel in [
            "a/Cargo.lock",
            "target/Cargo.lock",
            "node_modules/x/Cargo.lock",
            "fixtures/y/Cargo.lock",
            "deep1/deep2/deep3/deep4/Cargo.lock",
            "deep1/deep2/deep3/deep4/deep5/Cargo.lock",
        ] {
            write(&dev.join(rel), "");
        }
        let found = discover_workspaces(&dev);
        assert_eq!(
            found,
            vec![dev.join("a"), dev.join("deep1/deep2/deep3/deep4")],
            "found: {found:?}"
        );
    }

    #[test]
    fn reclaim_reports_idle_stale_copy_and_skips_the_rest() {
        let tmp = tempfile::tempdir().unwrap();
        let vol = tmp.path().join("Builds");
        // Idle stale copy (old CACHEDIR.TAG + old payload).
        let stale = vol.join("sensei-hq__sensei-core.stale-20261213093915");
        write(&stale.join("CACHEDIR.TAG"), "Signature: cargo\n");
        write(&stale.join("debug/app"), "payload");
        touch_old_recursive(&stale);
        // Fresh cache: kept.
        let fresh = vol.join("fresh-cache");
        write(&fresh.join("CACHEDIR.TAG"), "Signature: cargo\n");
        write(&fresh.join("debug/app"), "payload");
        // Idle cache with a nested tagged dir: outer candidate, inner not listed.
        let outer = vol.join("idle-cache");
        write(&outer.join("CACHEDIR.TAG"), "Signature: cargo\n");
        write(&outer.join("inner/CACHEDIR.TAG"), "Signature: cargo\n");
        write(&outer.join("inner/app"), "payload");
        touch_old_recursive(&outer);
        // Git-tracked cache: never a candidate.
        let tracked = vol.join("tracked-cache");
        write(&tracked.join("CACHEDIR.TAG"), "Signature: cargo\n");
        touch_old_recursive(&tracked);
        git(&vol, &["init", "-q"]);
        git(&vol, &["add", "tracked-cache/CACHEDIR.TAG"]);
        git(&vol, &["commit", "-qm", "fixture"]);

        let got = reclaim_candidates(&[vol.clone()], 2, SystemTime::now());
        let paths: Vec<&Path> = got.iter().map(|c| c.path.as_path()).collect();
        assert!(paths.contains(&stale.as_path()), "stale copy candidate: {got:?}");
        let stale_c = got.iter().find(|c| c.path == stale).unwrap();
        assert!(stale_c.stale_copy, "stale copy flagged: {stale_c:?}");
        assert!(stale_c.size_bytes > 0);
        assert!(paths.contains(&outer.as_path()), "idle outer candidate: {got:?}");
        assert!(!paths.iter().any(|p| p.ends_with("inner")), "nested not listed: {got:?}");
        assert!(!paths.contains(&fresh.as_path()), "fresh kept: {got:?}");
        assert!(!paths.contains(&tracked.as_path()), "tracked kept: {got:?}");
    }
}
