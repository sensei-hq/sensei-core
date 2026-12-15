//! Builds-volume discovery (#30, phase 1: read-only status).
//!
//! Mirrors the local scripts' semantics exactly — `link-build-dir`
//! (`--check` reporting) and the cargo section of `reclaim-space` — so the
//! daemon report and the scripts never disagree about a workspace or a
//! cache. Nothing here mutates: linking and reclaim are later phases.
//! See `openspec/changes/builds-volume/`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

/// The volume folder name for a workspace: its path relative to the name
/// root with `/` joined by `__`; a workspace outside the root keeps its
/// full path (minus the leading slash), so scratch worktrees never collide
/// with a repository's folder. (`link-build-dir`'s `name_for`.)
pub fn folder_name(workspace: &Path, name_root: &Path) -> String {
    let ws = workspace.to_string_lossy();
    let root = name_root.to_string_lossy();
    let rel = ws.strip_prefix(&format!("{root}/")).unwrap_or(&ws);
    rel.strip_prefix('/').unwrap_or(rel).replace('/', "__")
}

/// How a workspace's build dir sits relative to the volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkState {
    Linked,
    /// A symlink, but not to the workspace's volume folder (left alone).
    OtherLink(PathBuf),
    /// `target/` holds git-tracked files (left alone).
    Tracked,
    /// A real directory on this volume (`Some` size), or no `target/` at all.
    Unlinked {
        size_bytes: Option<u64>,
    },
}

/// One workspace's build-volume status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceStatus {
    pub workspace: PathBuf,
    pub state: LinkState,
    /// Where this workspace's folder lives (or would live) on the volume.
    pub volume_folder: PathBuf,
}

/// Whether `ws/target` holds git-tracked files (`git ls-files -- target`
/// answers from the index, so even a deleted-but-tracked target counts).
fn git_tracked_target(ws: &Path) -> bool {
    match Command::new("git").arg("-C").arg(ws).args(["ls-files", "--", "target"]).output() {
        Ok(out) => out.status.success() && out.stdout.iter().any(|b| *b != b'\n'),
        Err(_) => false,
    }
}

/// Whether anything under `dir` is git-tracked (reclaim's skip rule).
fn git_tracked_dir(dir: &Path) -> bool {
    let out = Command::new("git").arg("-C").arg(dir).args(["ls-files", "--", "."]).output();
    match out {
        Ok(out) => out.status.success() && out.stdout.iter().any(|b| *b != b'\n'),
        Err(_) => false,
    }
}

/// Total size of regular files under `dir`, never following symlinks.
fn dir_size(dir: &Path) -> u64 {
    fn walk(p: &Path, total: &mut u64) {
        let Ok(rd) = std::fs::read_dir(p) else { return };
        for e in rd.flatten() {
            let path = e.path();
            let Ok(md) = std::fs::symlink_metadata(&path) else { continue };
            if md.file_type().is_symlink() {
                continue;
            } else if md.is_dir() {
                walk(&path, total);
            } else {
                *total += md.len();
            }
        }
    }
    let mut total = 0;
    walk(dir, &mut total);
    total
}

/// One workspace's status, mirroring `link-build-dir`'s reporting order:
/// symlink first, then git-tracked, then unlinked.
pub fn workspace_status(workspace: &Path, volume: &Path, name_root: &Path) -> WorkspaceStatus {
    let volume_folder = volume.join(folder_name(workspace, name_root));
    let target = workspace.join("target");
    let state = if target.is_symlink() {
        match std::fs::read_link(&target) {
            Ok(dest) if dest == volume_folder => LinkState::Linked,
            Ok(dest) => LinkState::OtherLink(dest),
            Err(_) => LinkState::Unlinked { size_bytes: None },
        }
    } else if git_tracked_target(workspace) {
        LinkState::Tracked
    } else if target.is_dir() {
        LinkState::Unlinked { size_bytes: Some(dir_size(&target)) }
    } else {
        LinkState::Unlinked { size_bytes: None }
    };
    WorkspaceStatus { workspace: workspace.to_path_buf(), state, volume_folder }
}

/// Rust workspaces under `dev_root`: directories holding a `Cargo.lock`
/// within depth 5, never descending into `target/`, `node_modules/`, or
/// `fixtures/` (`link-build-dir`'s discovery, sorted).
pub fn discover_workspaces(dev_root: &Path) -> Vec<PathBuf> {
    // Depth counts components below the root, as `find -maxdepth 5` does:
    // root/a/Cargo.lock is depth 2, root/d1/d2/d3/d4/Cargo.lock is depth 5.
    fn walk(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let path = e.path();
            let Ok(md) = std::fs::symlink_metadata(&path) else { continue };
            if md.file_type().is_symlink() || !md.is_dir() {
                continue;
            }
            let name = e.file_name();
            if name == "target" || name == "node_modules" || name == "fixtures" {
                continue;
            }
            let child_depth = depth + 1;
            if child_depth < 5 && path.join("Cargo.lock").is_file() {
                found.push(path.clone());
            }
            if child_depth < 5 {
                walk(&path, child_depth, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(dev_root, 0, &mut found);
    found.sort();
    found.dedup();
    found
}

/// One reclaimable cache: idle beyond keep-days, untracked, outermost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReclaimCandidate {
    pub path: PathBuf,
    pub size_bytes: u64,
    /// A `link-build-dir` set-aside copy (`.stale-*` in the folder name).
    pub stale_copy: bool,
}

/// Dry-run reclaim report over `roots`, mirroring `reclaim-space`'s cargo
/// section: dirs tagged `CACHEDIR.TAG` mentioning cargo, skipping nested
/// tags, git-tracked dirs, and anything touched within `keep_days`
/// (recency looks at most 2 levels deep, like the script's `find`).
pub fn reclaim_candidates(
    roots: &[PathBuf],
    keep_days: u64,
    now: SystemTime,
) -> Vec<ReclaimCandidate> {
    fn tagged(dir: &Path) -> bool {
        std::fs::read_to_string(dir.join("CACHEDIR.TAG"))
            .map(|s| s.contains("cargo"))
            .unwrap_or(false)
    }
    fn walk(dir: &Path, tagged_dirs: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let path = e.path();
            let Ok(md) = std::fs::symlink_metadata(&path) else { continue };
            if md.file_type().is_symlink() || !md.is_dir() {
                continue;
            }
            let name = e.file_name();
            if name == "node_modules" || name == ".git" {
                continue;
            }
            if tagged(&path) {
                tagged_dirs.push(path.clone());
            }
            walk(&path, tagged_dirs);
        }
    }
    fn recent(dir: &Path, cutoff: SystemTime) -> bool {
        fn touched(p: &Path, cutoff: SystemTime) -> bool {
            std::fs::symlink_metadata(p)
                .and_then(|m| m.modified())
                .map(|t| t >= cutoff)
                .unwrap_or(false)
        }
        if touched(dir, cutoff) {
            return true;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return false };
        for e in rd.flatten() {
            let path = e.path();
            if touched(&path, cutoff) {
                return true;
            }
            if path.is_dir()
                && !path.is_symlink()
                && let Ok(rd2) = std::fs::read_dir(&path)
            {
                for e2 in rd2.flatten() {
                    if touched(&e2.path(), cutoff) {
                        return true;
                    }
                }
            }
        }
        false
    }

    let mut tagged_dirs: Vec<PathBuf> = Vec::new();
    for root in roots {
        walk(root, &mut tagged_dirs);
    }
    // The roots themselves may be tagged caches.
    for root in roots {
        if root.is_dir() && tagged(root) && !tagged_dirs.contains(root) {
            tagged_dirs.push(root.clone());
        }
    }
    tagged_dirs.sort();
    tagged_dirs.dedup();
    let cutoff = now
        .checked_sub(Duration::from_secs(keep_days.saturating_mul(86_400)))
        .unwrap_or(SystemTime::UNIX_EPOCH);

    let mut out = Vec::new();
    for dir in &tagged_dirs {
        if let Some(parent) = dir.parent()
            && tagged_dirs.iter().any(|d| d == parent)
        {
            continue; // nested: the parent cache covers it
        }
        if git_tracked_dir(dir) {
            continue;
        }
        if recent(dir, cutoff) {
            continue;
        }
        let stale_copy =
            dir.file_name().map(|n| n.to_string_lossy().contains(".stale-")).unwrap_or(false);
        out.push(ReclaimCandidate { path: dir.clone(), size_bytes: dir_size(dir), stale_copy });
    }
    out
}

/// Default idle window for reclaim candidates (the script's `--keep-days`).
pub const DEFAULT_KEEP_DAYS: u64 = 2;

/// Resolve the configured keep-days: a whole number as-is, anything else
/// (unset, unparseable) falls back to the default. Pure so the rule is
/// testable without a database, like the pruners' resolvers.
pub fn effective_keep_days(configured: Option<String>) -> u64 {
    match configured.and_then(|s| s.trim().parse::<u64>().ok()) {
        Some(n) => n,
        None => DEFAULT_KEEP_DAYS,
    }
}

/// What one apply pass did: cleaned candidates (their pre-clean sizes are
/// the bytes freed) and per-candidate failures, in candidate order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReclaimOutcome {
    pub cleaned: Vec<ReclaimCandidate>,
    pub failed: Vec<(PathBuf, String)>,
}

/// Apply a reclaim report, mirroring `reclaim-space --apply`'s cargo
/// section: `cargo clean --target-dir` per candidate through a disposable
/// dependency-free manifest (offline, caller's `CARGO_TARGET_DIR`
/// removed). A set-aside copy at the volume root stays deleted; any other
/// cleaned cache under the volume is recreated empty so a symlink to it
/// never dangles. Fail-open per candidate: failures are collected, the
/// pass continues.
pub fn apply_reclaim(candidates: &[ReclaimCandidate], volume_root: &Path) -> ReclaimOutcome {
    static NONCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = NONCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dummy = std::env::temp_dir().join(format!("sensei-reclaim-{}-{nonce}", std::process::id()));
    let prepare = (|| -> Result<(), String> {
        std::fs::create_dir_all(dummy.join("src"))
            .map_err(|e| format!("reclaim manifest dir {}: {e}", dummy.display()))?;
        std::fs::write(
            dummy.join("Cargo.toml"),
            "[package]\nname=\"reclaim\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
        )
        .map_err(|e| format!("reclaim manifest: {e}"))?;
        std::fs::write(dummy.join("src/lib.rs"), "")
            .map_err(|e| format!("reclaim manifest lib: {e}"))?;
        Ok(())
    })();

    let mut outcome = ReclaimOutcome::default();
    if let Err(e) = prepare {
        for c in candidates {
            outcome.failed.push((c.path.clone(), e.clone()));
        }
        return outcome;
    }

    for c in candidates {
        let cleaned = Command::new("cargo")
            .env_remove("CARGO_TARGET_DIR")
            .args(["clean", "--offline", "--manifest-path"])
            .arg(dummy.join("Cargo.toml"))
            .arg("--target-dir")
            .arg(&c.path)
            .output();
        match cleaned {
            Ok(out) if out.status.success() => {
                let stale_at_root = c.stale_copy && c.path.parent() == Some(volume_root);
                if !stale_at_root && c.path.starts_with(volume_root) {
                    let _ = std::fs::create_dir_all(&c.path);
                }
                outcome.cleaned.push(c.clone());
            }
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                let last = err.lines().last().unwrap_or("cargo clean failed");
                outcome.failed.push((c.path.clone(), last.to_string()));
            }
            Err(e) => outcome.failed.push((c.path.clone(), format!("spawn cargo: {e}"))),
        }
    }
    let _ = std::fs::remove_dir_all(&dummy);
    outcome
}

/// What one link pass did: newly linked workspaces and per-workspace
/// failures, in candidate order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LinkOutcome {
    pub linked: Vec<PathBuf>,
    pub failed: Vec<(PathBuf, String)>,
}

/// The workspaces a link pass should act on: unlinked ones outside the
/// volume and outside every exclusion prefix. Linked, other-symlink,
/// and git-tracked workspaces are never candidates.
pub fn link_candidates(
    statuses: &[WorkspaceStatus],
    volume: &Path,
    excluded_prefixes: &[PathBuf],
) -> Vec<WorkspaceStatus> {
    statuses
        .iter()
        .filter(|s| {
            matches!(s.state, LinkState::Unlinked { .. })
                && !s.workspace.starts_with(volume)
                && !excluded_prefixes.iter().any(|p| s.workspace.starts_with(p))
        })
        .cloned()
        .collect()
}

/// Cargo's cache-dir tag, byte-equal to what `cargo` (and the script's
/// `ensure_dest`) writes.
const CACHEDIR_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n\
     # This file is a cache directory tag created by cargo.\n\
     # For information about cache directory tags see https://bford.info/cachedir/\n";

/// Create `folder` as a cargo cache dir (the script's `ensure_dest`):
/// the directory plus cargo's `CACHEDIR.TAG` when missing, so
/// `cargo clean --target-dir` accepts a linked-but-never-built folder.
pub fn ensure_volume_folder(folder: &Path) -> Result<(), String> {
    std::fs::create_dir_all(folder)
        .map_err(|e| format!("create volume folder {}: {e}", folder.display()))?;
    let tag = folder.join("CACHEDIR.TAG");
    if !tag.exists() {
        std::fs::write(&tag, CACHEDIR_TAG).map_err(|e| format!("write {}: {e}", tag.display()))?;
    }
    Ok(())
}

/// Link one unlinked workspace, mirroring `link-build-dir`'s move:
/// set aside a non-empty existing volume folder, move the real
/// `target/` onto the volume, tag, symlink, hide from git, exclude
/// from Time Machine where available. `stamp` names the set-aside
/// (`<folder>.stale-<stamp>`). On failure the local `target/` stays a
/// working directory.
#[cfg(unix)]
pub fn apply_link(status: &WorkspaceStatus, stamp: &str) -> Result<(), String> {
    let target = status.workspace.join("target");
    let dest = &status.volume_folder;
    if dest.exists() && !dest.is_dir() {
        return Err(format!("volume folder {} exists and is not a directory", dest.display()));
    }

    let moved_target = target.is_dir() && !target.is_symlink();
    let mut aside: Option<PathBuf> = None;
    if moved_target {
        // The volume root itself is the caller's precondition (the
        // tick checks it exists; the script checks it is mounted) —
        // creating the parent here only covers a volume root that
        // was removed between the check and the move.
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create volume {}: {e}", parent.display()))?;
        }
        if dest.is_dir() {
            let mut entries = std::fs::read_dir(dest)
                .map_err(|e| format!("read volume folder {}: {e}", dest.display()))?;
            if entries.next().is_some() {
                let stale = PathBuf::from(format!("{}.stale-{stamp}", dest.display()));
                std::fs::rename(dest, &stale).map_err(|e| {
                    format!("set aside {} -> {}: {e}", dest.display(), stale.display())
                })?;
                aside = Some(stale);
            } else {
                std::fs::remove_dir(dest)
                    .map_err(|e| format!("remove empty {}: {e}", dest.display()))?;
            }
        }
        if let Err(e) = std::fs::rename(&target, dest) {
            // Roll the set-aside back: the local target never moved, so
            // putting the old volume folder back leaves both intact.
            if let Some(stale) = &aside {
                let _ = std::fs::rename(stale, dest);
            }
            return Err(format!("move {} -> {}: {e}", target.display(), dest.display()));
        }
    }

    ensure_volume_folder(dest)?;
    if let Err(e) = std::os::unix::fs::symlink(dest, &target) {
        if moved_target {
            let _ = std::fs::rename(dest, &target);
        }
        return Err(format!("link {} -> {}: {e}", target.display(), dest.display()));
    }

    exclude_from_git(&status.workspace);
    #[cfg(target_os = "macos")]
    {
        // Best-effort like the script (which warns): a missed exclusion
        // only means Time Machine backs up build churn.
        let _ = Command::new("tmutil").arg("addexclusion").arg(dest).output();
    }
    Ok(())
}

/// Linking is a symlink move; off Unix there is nothing to mirror.
#[cfg(not(unix))]
pub fn apply_link(status: &WorkspaceStatus, _stamp: &str) -> Result<(), String> {
    Err(format!("builds linking is unsupported on this platform: {}", status.workspace.display()))
}

/// Hide `ws/target` from git exactly like the script's
/// `exclude_from_git`: append `<rel>/target` to the repo's common-dir
/// `info/exclude` when absent. Best-effort — not a git repo, no git,
/// or an unwritable exclude file all leave the link in place (the
/// script likewise returns success).
#[cfg(unix)]
fn exclude_from_git(ws: &Path) {
    fn git_stdout(ws: &Path, args: &[&str]) -> Option<String> {
        // No answer (git missing, not a repo, nonzero exit) is a real
        // state the caller reads as "skip the exclude", never a value.
        match Command::new("git").arg("-C").arg(ws).args(args).output() {
            Ok(out) if out.status.success() => {
                Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
            }
            _ => None,
        }
    }
    let Some(top) = git_stdout(ws, &["rev-parse", "--show-toplevel"]) else { return };
    let Some(common_rel) = git_stdout(ws, &["rev-parse", "--git-common-dir"]) else { return };
    let common = if Path::new(&common_rel).is_absolute() {
        PathBuf::from(&common_rel)
    } else {
        ws.join(&common_rel)
    };
    let common = common.canonicalize().unwrap_or(common);
    let ws_abs = ws.canonicalize().unwrap_or_else(|_| ws.to_path_buf());
    let Ok(rel_path) = ws_abs.strip_prefix(&top) else { return };
    let rel = rel_path.to_string_lossy().replace('\\', "/");
    let line = format!("{rel}/target");
    let exclude = common.join("info").join("exclude");
    if let Some(parent) = exclude.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let existing = match std::fs::read_to_string(&exclude) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return,
    };
    if !existing.lines().any(|l| l == line) {
        let _ = std::fs::write(&exclude, format!("{existing}{line}\n"));
    }
}

/// Apply a link pass fail-open per workspace, mirroring
/// [`apply_reclaim`]'s outcome shape.
pub fn apply_links(candidates: &[WorkspaceStatus], stamp: &str) -> LinkOutcome {
    let mut outcome = LinkOutcome::default();
    for c in candidates {
        match apply_link(c, stamp) {
            Ok(()) => outcome.linked.push(c.workspace.clone()),
            Err(e) => outcome.failed.push((c.workspace.clone(), e)),
        }
    }
    outcome
}

/// The configured builds-volume root: the trimmed setting, or the
/// default (`/Volumes/Builds`, the script's `BUILD_VOLUME`).
pub fn resolve_volume_root(configured: Option<String>) -> PathBuf {
    match configured.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(root) => PathBuf::from(root),
        None => PathBuf::from("/Volumes/Builds"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;
    use std::time::SystemTime;

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn touch_old(path: &Path) {
        let st = Command::new("touch").arg("-t").arg("202001010000").arg(path).status().unwrap();
        assert!(st.success(), "touch {path:?}");
    }

    fn touch_old_recursive(root: &Path) {
        fn walk(p: &Path) {
            for e in std::fs::read_dir(p).unwrap() {
                let e = e.unwrap();
                let path = e.path();
                if path.is_dir() && !path.is_symlink() {
                    walk(&path);
                } else {
                    touch_old(&path);
                }
            }
            touch_old(p);
        }
        walk(root);
    }

    /// Make a fixture dir genuinely cargo-owned (fingerprints + lockfile),
    /// so `cargo clean`'s unrelated-files guard accepts it — like every
    /// real cache the daemon will ever meet.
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
        assert_eq!(folder_name(Path::new("/elsewhere/scratch/x"), root), "elsewhere__scratch__x");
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

        let got = reclaim_candidates(std::slice::from_ref(&vol), 2, SystemTime::now());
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

    #[test]
    fn effective_keep_days_defaults_and_parses() {
        assert_eq!(effective_keep_days(None), 2);
        assert_eq!(effective_keep_days(Some("7".into())), 7);
        assert_eq!(effective_keep_days(Some("0".into())), 0);
        assert_eq!(effective_keep_days(Some("bogus".into())), 2);
        assert_eq!(effective_keep_days(Some("-1".into())), 2);
        assert_eq!(effective_keep_days(Some(" 3 ".into())), 3);
    }

    /// Phase 3 apply, script parity: a stale copy is left deleted; an idle
    /// cache under the volume is cleaned and recreated empty (so a symlink
    /// to it never dangles).
    #[test]
    fn apply_removes_stale_copies_and_recreates_cleaned_caches() {
        let tmp = tempfile::tempdir().unwrap();
        let vol = tmp.path().join("Builds");
        let stale = vol.join("ws.stale-20261213093915");
        cargo_own(&stale); // cargo creates the dir + its CACHEDIR.TAG
        touch_old_recursive(&stale);
        let idle = vol.join("idle-cache");
        cargo_own(&idle);
        touch_old_recursive(&idle);

        let candidates = reclaim_candidates(std::slice::from_ref(&vol), 2, SystemTime::now());
        assert_eq!(candidates.len(), 2, "{candidates:?}");
        let outcome = apply_reclaim(&candidates, &vol);
        assert!(outcome.failed.is_empty(), "failed: {:?}", outcome.failed);
        assert_eq!(outcome.cleaned.len(), 2);
        assert!(!stale.exists(), "stale copy left deleted");
        assert!(idle.is_dir(), "cleaned cache recreated (symlink never dangles)");
        assert_eq!(std::fs::read_dir(&idle).unwrap().count(), 0, "recreated empty");
    }

    /// Fail-open per candidate: one vanished/vandalised candidate records a
    /// failure and the rest still clean.
    #[test]
    fn apply_is_fail_open_per_candidate() {
        let tmp = tempfile::tempdir().unwrap();
        let vol = tmp.path().join("Builds");
        let stale = vol.join("ws.stale-1");
        cargo_own(&stale);
        touch_old_recursive(&stale);
        // A regular file where a cache dir should be: cargo clean must refuse it.
        let gone = vol.join("gone-cache");
        write(&gone, "not a directory");
        let candidates = reclaim_candidates(std::slice::from_ref(&vol), 2, SystemTime::now());
        let mut candidates = candidates;
        candidates.push(ReclaimCandidate { path: gone.clone(), size_bytes: 0, stale_copy: false });
        let outcome = apply_reclaim(&candidates, &vol);
        assert_eq!(outcome.cleaned.len(), 1, "{outcome:?}");
        assert_eq!(outcome.failed.len(), 1, "{outcome:?}");
        assert_eq!(outcome.failed[0].0, gone);
        assert!(!stale.exists());
    }

    /// Phase 2 link, script parity: a real target moves to the volume,
    /// gains cargo's tag, and `target/` becomes a symlink to it; the
    /// link is hidden from git.
    #[cfg(unix)]
    #[test]
    fn link_moves_real_target_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let ws = dev.join("repo");
        write(&ws.join("target/debug/app"), "payload");
        git(&ws, &["init", "-q"]);

        let st = workspace_status(&ws, &vol, &dev);
        apply_link(&st, "20261214120000").unwrap();

        let target = ws.join("target");
        assert!(target.is_symlink(), "target is a symlink after linking");
        assert_eq!(std::fs::read_link(&target).unwrap(), st.volume_folder);
        assert_eq!(std::fs::read_to_string(st.volume_folder.join("debug/app")).unwrap(), "payload");
        let tag = std::fs::read_to_string(st.volume_folder.join("CACHEDIR.TAG")).unwrap();
        assert!(tag.contains("cargo"), "cargo tag written: {tag:?}");
        let exclude = std::fs::read_to_string(ws.join(".git/info/exclude")).unwrap();
        assert!(
            exclude.lines().any(|l| l.ends_with("target")),
            "git exclude hides link: {exclude:?}"
        );
    }

    /// A workspace with no target yet gets the volume folder (tagged)
    /// and the symlink directly, so its first build lands on the volume.
    #[cfg(unix)]
    #[test]
    fn link_without_existing_target_creates_folder_and_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let ws = dev.join("repo");
        std::fs::create_dir_all(&ws).unwrap();

        let st = workspace_status(&ws, &vol, &dev);
        apply_link(&st, "20261214120000").unwrap();

        assert!(ws.join("target").is_symlink());
        assert!(st.volume_folder.join("CACHEDIR.TAG").is_file());
    }

    /// Repair: the symlink was deleted (stray `cargo clean`) and a real
    /// local target was rebuilt — it is the newer build, so the old
    /// volume copy is set aside and the local target moves over.
    #[cfg(unix)]
    #[test]
    fn repair_sets_aside_existing_volume_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let ws = dev.join("repo");
        write(&ws.join("target/debug/new"), "new build");
        let st = workspace_status(&ws, &vol, &dev);
        write(&st.volume_folder.join("debug/old"), "old build");

        apply_link(&st, "20261214120000").unwrap();

        let aside = PathBuf::from(format!("{}.stale-20261214120000", st.volume_folder.display()));
        assert_eq!(std::fs::read_to_string(aside.join("debug/old")).unwrap(), "old build");
        assert_eq!(
            std::fs::read_to_string(st.volume_folder.join("debug/new")).unwrap(),
            "new build"
        );
        assert!(ws.join("target").is_symlink());
    }

    /// Candidates are unlinked workspaces only: tracked, other-link,
    /// linked, excluded, and volume-internal workspaces never qualify.
    #[cfg(unix)]
    #[test]
    fn link_candidates_skip_tracked_other_excluded_and_volume_internal() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let plain = dev.join("plain");
        write(&plain.join("target/debug/app"), "x");
        let tracked = dev.join("tracked");
        write(&tracked.join("target/kept.txt"), "keep");
        git(&tracked, &["init", "-q"]);
        git(&tracked, &["add", "target/kept.txt"]);
        git(&tracked, &["commit", "-qm", "fixture"]);
        let other = dev.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, other.join("target")).unwrap();
        let excluded = dev.join("excluded-repo");
        write(&excluded.join("target/debug/app"), "x");

        let statuses: Vec<WorkspaceStatus> = [plain.clone(), tracked, other, excluded.clone()]
            .iter()
            .map(|ws| workspace_status(ws, &vol, &dev))
            .collect();
        let mut with_volume_internal = statuses.clone();
        with_volume_internal.push(WorkspaceStatus {
            workspace: vol.join("ws-inside-volume"),
            state: LinkState::Unlinked { size_bytes: None },
            volume_folder: vol.join("ws-inside-volume"),
        });

        let got = link_candidates(&with_volume_internal, &vol, &[excluded]);
        let paths: Vec<&Path> = got.iter().map(|s| s.workspace.as_path()).collect();
        assert_eq!(paths, vec![plain.as_path()], "only the plain unlinked workspace qualifies");
    }

    /// Fail-open: a volume folder blocked by a regular file fails the
    /// link and leaves the local target a working directory.
    #[cfg(unix)]
    #[test]
    fn failed_link_leaves_local_target_working() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let ws = dev.join("repo");
        write(&ws.join("target/debug/app"), "payload");
        let st = workspace_status(&ws, &vol, &dev);
        write(&st.volume_folder, "not a directory");

        assert!(apply_link(&st, "20261214120000").is_err(), "blocked dest must fail");

        let target = ws.join("target");
        assert!(!target.is_symlink(), "no symlink left behind");
        assert_eq!(std::fs::read_to_string(target.join("debug/app")).unwrap(), "payload");
    }

    #[test]
    fn ensure_volume_folder_creates_tag_and_preserves_existing() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("ws");
        ensure_volume_folder(&folder).unwrap();
        assert!(folder.join("CACHEDIR.TAG").is_file(), "tag created");

        write(&folder.join("CACHEDIR.TAG"), "custom tag\n");
        ensure_volume_folder(&folder).unwrap();
        assert_eq!(std::fs::read_to_string(folder.join("CACHEDIR.TAG")).unwrap(), "custom tag\n");
    }
}
