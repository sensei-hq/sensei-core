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
    let ws = workspace.to_string_lossy().into_owned();
    let root = name_root.to_string_lossy().into_owned();
    // Windows paths join with `\` and carry a drive colon; normalize
    // to the unix shape this naming rule expects, then drop the
    // colon so the result is a valid folder name there (#51). The
    // unix result is unchanged.
    #[cfg(windows)]
    let (ws, root) = (ws.replace('\\', "/"), root.replace('\\', "/"));
    let rel = ws.strip_prefix(&format!("{root}/")).unwrap_or(&ws);
    let name = rel.strip_prefix('/').unwrap_or(rel).replace('/', "__");
    #[cfg(windows)]
    let name = name.replace(':', "");
    name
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
            if !is_real_dir(&path) {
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

/// A directory itself — not a symlink to one, not a file. Only these are
/// reclaimable: `cargo clean --target-dir` deletes a file it is pointed at,
/// and cleans through a symlink.
fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|md| md.is_dir())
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
            if !is_real_dir(&path) {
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
        // Re-checked here, not trusted from the report: the path can change
        // between the scan and the apply.
        if !is_real_dir(&c.path) {
            outcome
                .failed
                .push((c.path.clone(), "not a directory (or a symlink); left alone".into()));
            continue;
        }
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
/// Move `from` to `dest`: a rename when the filesystem allows it,
/// else (the volume root on another drive/filesystem — the Windows
/// norm, and possible on unix too) a recursive copy followed by
/// deleting the source. A failed copy removes the partial dest so
/// `from` stays the only copy.
fn move_path(from: &Path, dest: &Path) -> Result<(), String> {
    if std::fs::rename(from, dest).is_ok() {
        return Ok(());
    }
    fn copy_dir_all(from: &Path, dest: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
        let rd = std::fs::read_dir(from).map_err(|e| format!("read {}: {e}", from.display()))?;
        for entry in rd.flatten() {
            let src = entry.path();
            let dst = dest.join(entry.file_name());
            let md = entry.metadata().map_err(|e| format!("stat {}: {e}", src.display()))?;
            if md.is_dir() {
                copy_dir_all(&src, &dst)?;
            } else {
                std::fs::copy(&src, &dst)
                    .map_err(|e| format!("copy {} -> {}: {e}", src.display(), dst.display()))?;
            }
        }
        Ok(())
    }
    if let Err(e) = copy_dir_all(from, dest) {
        let _ = std::fs::remove_dir_all(dest);
        return Err(e);
    }
    std::fs::remove_dir_all(from)
        .map_err(|e| format!("remove moved source {}: {e}", from.display()))
}

/// Move a real local dir onto the volume at `dest`, set-asiding a
/// non-empty existing dest first — `link-build-dir`'s ordering, which
/// guarantees a failed move leaves `from` a working directory (the
/// set-aside rolls back). Returns whether anything moved.
fn move_dir_into_volume(from: &Path, dest: &Path, stamp: &str) -> Result<bool, String> {
    if dest.exists() && !dest.is_dir() {
        return Err(format!("volume folder {} exists and is not a directory", dest.display()));
    }
    if !from.is_dir() || from.is_symlink() {
        return Ok(false);
    }
    // The volume root itself is the caller's precondition (the tick
    // checks it exists; the script checks it is mounted) — creating
    // the parent here only covers a root removed mid-pass.
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create volume {}: {e}", parent.display()))?;
    }
    let mut aside: Option<PathBuf> = None;
    if dest.is_dir() {
        let mut entries = std::fs::read_dir(dest)
            .map_err(|e| format!("read volume folder {}: {e}", dest.display()))?;
        if entries.next().is_some() {
            let stale = PathBuf::from(format!("{}.stale-{stamp}", dest.display()));
            std::fs::rename(dest, &stale)
                .map_err(|e| format!("set aside {} -> {}: {e}", dest.display(), stale.display()))?;
            aside = Some(stale);
        } else {
            std::fs::remove_dir(dest)
                .map_err(|e| format!("remove empty {}: {e}", dest.display()))?;
        }
    }
    if let Err(e) = move_path(from, dest) {
        if let Some(stale) = &aside {
            let _ = move_path(stale, dest);
        }
        return Err(e);
    }
    Ok(true)
}

/// Create the directory link `link` → `dest` — the platform seam
/// (#51): a symlink on unix, a directory junction on Windows
/// (`mklink /J`: no admin rights or developer mode needed, survives
/// reboot, and `symlink_metadata`/`read_link` report it like a
/// symlink, so status detection carries over unchanged).
#[cfg(unix)]
fn link_dir(link: &Path, dest: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(dest, link)
}

#[cfg(windows)]
fn link_dir(link: &Path, dest: &Path) -> std::io::Result<()> {
    // mklink rejects mixed separators (a configured root typed with
    // `/`, or a join through a `/`-separated literal); normalize to
    // backslashes for the command. Junction targets compare
    // component-wise, so status detection is unaffected.
    let link_s = link.to_string_lossy().replace('/', "\\");
    let dest_s = dest.to_string_lossy().replace('/', "\\");
    let status =
        Command::new("cmd").arg("/C").arg("mklink").arg("/J").arg(&link_s).arg(&dest_s).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            format!("mklink /J {} {} exited {}", link.display(), dest.display(), status),
        ))
    }
}

/// Link `link` → `dest`; on failure a just-moved dir rolls back so
/// the local path stays a working directory.
#[cfg(any(unix, windows))]
fn link_or_rollback(from: &Path, dest: &Path, moved: bool) -> Result<(), String> {
    if let Err(e) = link_dir(from, dest) {
        if moved {
            let _ = move_path(dest, from);
        }
        return Err(format!("link {} -> {}: {e}", from.display(), dest.display()));
    }
    Ok(())
}

#[cfg(any(unix, windows))]
pub fn apply_link(status: &WorkspaceStatus, stamp: &str) -> Result<(), String> {
    let target = status.workspace.join("target");
    let dest = &status.volume_folder;

    let moved_target = move_dir_into_volume(&target, dest, stamp)?;

    ensure_volume_folder(dest)?;
    link_or_rollback(&target, dest, moved_target)?;

    exclude_from_git(&status.workspace);
    #[cfg(target_os = "macos")]
    {
        // Best-effort like the script (which warns): a missed exclusion
        // only means Time Machine backs up build churn.
        let _ = Command::new("tmutil").arg("addexclusion").arg(dest).output();
    }
    Ok(())
}

/// Linking is a symlink/junction move; off unix+windows there is
/// nothing to mirror.
#[cfg(not(any(unix, windows)))]
pub fn apply_link(status: &WorkspaceStatus, _stamp: &str) -> Result<(), String> {
    Err(format!("builds linking is unsupported on this platform: {}", status.workspace.display()))
}

/// Hide `ws/target` from git exactly like the script's
/// `exclude_from_git`: append `<rel>/target` to the repo's common-dir
/// `info/exclude` when absent. Best-effort — not a git repo, no git,
/// or an unwritable exclude file all leave the link in place (the
/// script likewise returns success). Platform-neutral (git plumbing
/// only), so Windows junctions hide from `git status` exactly like
/// unix symlinks (#51).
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
    // Windows canonicalizes to `\\?\` verbatim paths; bring the
    // git-reported top level into the same shape so the prefix
    // strip below can succeed.
    #[cfg(windows)]
    let top = std::path::Path::new(&top)
        .canonicalize()
        .unwrap_or_else(|_| std::path::PathBuf::from(&top));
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

/// Whether the user opted into `node_modules` linking
/// (`builds_volume.link_node_modules`): an explicit, case-insensitive
/// `true` — anything else (unset, false, garbage) is off. Opt-in
/// because a symlinked `node_modules` is proven only for bun
/// (2026-12-16 spike: install + run pass; pnpm fails its kill-test
/// by deleting the target and leaving a dangling link).
pub fn node_modules_opted_in(configured: Option<String>) -> bool {
    configured.is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
}

/// Bun package dirs under `dev_root`: a `package.json` beside a
/// `bun.lockb`/`bun.lock`, within depth 5, never descending into
/// `target/`, `node_modules/`, or `fixtures/` (discovery parity with
/// [`discover_workspaces`]). The bun lockfile is the gate: it is the
/// one ecosystem the spike proved tolerates a cross-volume symlink.
pub fn discover_bun_packages(dev_root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let path = e.path();
            if !is_real_dir(&path) {
                continue;
            }
            let name = e.file_name();
            if name == "target" || name == "node_modules" || name == "fixtures" {
                continue;
            }
            let child_depth = depth + 1;
            if child_depth < 5
                && path.join("package.json").is_file()
                && (path.join("bun.lockb").is_file() || path.join("bun.lock").is_file())
            {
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

/// How a package's `node_modules` sits relative to the volume —
/// [`LinkState`]'s twin, plus [`NodeModulesState::Absent`] for the
/// pre-install shape (link first, install lands on the volume).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeModulesState {
    Linked,
    OtherLink(PathBuf),
    Tracked,
    Unlinked { size_bytes: Option<u64> },
    Absent,
}

/// One package's node_modules status. Its volume folder is a sibling
/// of the workspace's cargo folder (`<folder>__node_modules`), never
/// nested inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeModulesStatus {
    pub package: PathBuf,
    pub state: NodeModulesState,
    pub volume_folder: PathBuf,
}

fn git_tracked_member(ws: &Path, member: &str) -> bool {
    match Command::new("git").arg("-C").arg(ws).args(["ls-files", "--", member]).output() {
        Ok(out) => out.status.success() && out.stdout.iter().any(|b| *b != b'\n'),
        Err(_) => false,
    }
}

/// One package's node_modules status, mirroring [`workspace_status`]'s
/// order: symlink first, then git-tracked, then unlinked.
pub fn node_modules_status(package: &Path, volume: &Path, name_root: &Path) -> NodeModulesStatus {
    let volume_folder = volume.join(format!("{}__node_modules", folder_name(package, name_root)));
    let modules = package.join("node_modules");
    let state = if modules.is_symlink() {
        match std::fs::read_link(&modules) {
            Ok(dest) if dest == volume_folder => NodeModulesState::Linked,
            Ok(dest) => NodeModulesState::OtherLink(dest),
            Err(_) => NodeModulesState::Unlinked { size_bytes: None },
        }
    } else if git_tracked_member(package, "node_modules") {
        NodeModulesState::Tracked
    } else if modules.is_dir() {
        NodeModulesState::Unlinked { size_bytes: Some(dir_size(&modules)) }
    } else {
        NodeModulesState::Absent
    };
    NodeModulesStatus { package: package.to_path_buf(), state, volume_folder }
}

/// Packages whose node_modules may link: unlinked or absent, never
/// under the volume itself, never under an exclusion prefix.
pub fn node_modules_candidates(
    statuses: &[NodeModulesStatus],
    volume: &Path,
    excluded_prefixes: &[PathBuf],
) -> Vec<NodeModulesStatus> {
    statuses
        .iter()
        .filter(|s| {
            matches!(s.state, NodeModulesState::Unlinked { .. } | NodeModulesState::Absent)
                && !s.package.starts_with(volume)
                && !excluded_prefixes.iter().any(|p| s.package.starts_with(p))
        })
        .cloned()
        .collect()
}

/// Link one package's `node_modules` exactly like [`apply_link`]'s
/// move (set-aside, rename, rollback), minus cargo's cache tag and
/// the git-exclude step (`node_modules` is excluded as a directory
/// by the overwhelmingly common gitignore shape, and the tree is
/// opt-in-only). An absent `node_modules` links pre-install.
#[cfg(any(unix, windows))]
pub fn apply_node_modules_link(status: &NodeModulesStatus, stamp: &str) -> Result<(), String> {
    let modules = status.package.join("node_modules");
    let dest = &status.volume_folder;
    let moved = move_dir_into_volume(&modules, dest, stamp)?;
    std::fs::create_dir_all(dest)
        .map_err(|e| format!("create volume folder {}: {e}", dest.display()))?;
    link_or_rollback(&modules, dest, moved)?;
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("tmutil").arg("addexclusion").arg(dest).output();
    }
    Ok(())
}

/// Linking is a symlink/junction move; off unix+windows there is
/// nothing to mirror.
#[cfg(not(any(unix, windows)))]
pub fn apply_node_modules_link(_status: &NodeModulesStatus, _stamp: &str) -> Result<(), String> {
    Err(format!("builds linking is unsupported on this platform: {}", _status.package.display()))
}

/// Apply a node_modules link pass fail-open per package.
pub fn apply_node_modules_links(candidates: &[NodeModulesStatus], stamp: &str) -> LinkOutcome {
    let mut outcome = LinkOutcome::default();
    for c in candidates {
        match apply_node_modules_link(c, stamp) {
            Ok(()) => outcome.linked.push(c.package.clone()),
            Err(e) => outcome.failed.push((c.package.clone(), e)),
        }
    }
    outcome
}

/// Whether the user opted into JVM `target/` linking
/// (`builds_volume.link_jvm_target`): explicit `true` only, like
/// [`node_modules_opted_in`]. Proven for Maven by spike; Gradle is
/// unspiked and discovery never offers it.
pub fn jvm_target_opted_in(configured: Option<String>) -> bool {
    configured.is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
}

/// Maven projects under `dev_root`: directories holding a `pom.xml`
/// within depth 5, same pruning as [`discover_workspaces`].
/// `build.gradle` projects are deliberately absent — unspiked.
pub fn discover_maven_projects(dev_root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let path = e.path();
            if !is_real_dir(&path) {
                continue;
            }
            let name = e.file_name();
            if name == "target" || name == "node_modules" || name == "fixtures" {
                continue;
            }
            let child_depth = depth + 1;
            if child_depth < 5 && path.join("pom.xml").is_file() {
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

/// How a Maven project's `target/` sits relative to the volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JvmTargetState {
    Linked,
    OtherLink(PathBuf),
    Tracked,
    Unlinked { size_bytes: Option<u64> },
    Absent,
}

/// One Maven project's JVM-target status. Sibling folder
/// (`<folder>__jvm_target`) so a hybrid repo's cargo and JVM outputs
/// never share a volume folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JvmTargetStatus {
    pub package: PathBuf,
    pub state: JvmTargetState,
    pub volume_folder: PathBuf,
}

/// One Maven project's JVM-target status, mirroring
/// [`node_modules_status`]'s order.
pub fn jvm_target_status(package: &Path, volume: &Path, name_root: &Path) -> JvmTargetStatus {
    let volume_folder = volume.join(format!("{}__jvm_target", folder_name(package, name_root)));
    let target = package.join("target");
    let state = if target.is_symlink() {
        match std::fs::read_link(&target) {
            Ok(dest) if dest == volume_folder => JvmTargetState::Linked,
            Ok(dest) => JvmTargetState::OtherLink(dest),
            Err(_) => JvmTargetState::Unlinked { size_bytes: None },
        }
    } else if git_tracked_member(package, "target") {
        JvmTargetState::Tracked
    } else if target.is_dir() {
        JvmTargetState::Unlinked { size_bytes: Some(dir_size(&target)) }
    } else {
        JvmTargetState::Absent
    };
    JvmTargetStatus { package: package.to_path_buf(), state, volume_folder }
}

/// Maven projects whose `target/` may link: unlinked or absent,
/// never under the volume, never under an exclusion prefix.
pub fn jvm_target_candidates(
    statuses: &[JvmTargetStatus],
    volume: &Path,
    excluded_prefixes: &[PathBuf],
) -> Vec<JvmTargetStatus> {
    statuses
        .iter()
        .filter(|s| {
            matches!(s.state, JvmTargetState::Unlinked { .. } | JvmTargetState::Absent)
                && !s.package.starts_with(volume)
                && !excluded_prefixes.iter().any(|p| s.package.starts_with(p))
        })
        .cloned()
        .collect()
}

/// Link one Maven project's `target/` like
/// [`apply_node_modules_link`]'s move, minus the cargo cache tag.
#[cfg(any(unix, windows))]
pub fn apply_jvm_target_link(status: &JvmTargetStatus, stamp: &str) -> Result<(), String> {
    let target = status.package.join("target");
    let dest = &status.volume_folder;
    let moved = move_dir_into_volume(&target, dest, stamp)?;
    std::fs::create_dir_all(dest)
        .map_err(|e| format!("create volume folder {}: {e}", dest.display()))?;
    link_or_rollback(&target, dest, moved)?;
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("tmutil").arg("addexclusion").arg(dest).output();
    }
    Ok(())
}

/// Linking is a symlink/junction move; off unix+windows there is
/// nothing to mirror.
#[cfg(not(any(unix, windows)))]
pub fn apply_jvm_target_link(_status: &JvmTargetStatus, _stamp: &str) -> Result<(), String> {
    Err(format!("builds linking is unsupported on this platform: {}", _status.package.display()))
}

/// Apply a JVM-target link pass fail-open per project.
pub fn apply_jvm_target_links(candidates: &[JvmTargetStatus], stamp: &str) -> LinkOutcome {
    let mut outcome = LinkOutcome::default();
    for c in candidates {
        match apply_jvm_target_link(c, stamp) {
            Ok(()) => outcome.linked.push(c.package.clone()),
            Err(e) => outcome.failed.push((c.package.clone(), e)),
        }
    }
    outcome
}

/// Whether the user opted into Swift `.build` linking
/// (`builds_volume.link_swift_build`): explicit `true` only, like
/// [`jvm_target_opted_in`]. Proven by the #112 spike (2026-12-29,
/// Swift 6.4.4): `swift build`/`swift test`, incremental rebuilds,
/// `swift package clean` and `swift package reset` all pass
/// against a symlinked `.build`, and a dangling target is recreated
/// by SwiftPM itself. Local-path dependency checkouts are referenced
/// in place; remote checkouts are ordinary directories inside
/// `.build` and move with it.
pub fn swift_build_opted_in(configured: Option<String>) -> bool {
    configured.is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
}

/// Swift packages under `dev_root`: directories holding a
/// `Package.swift` within depth 5, same pruning as
/// [`discover_maven_projects`] plus `.build` itself — a linked or
/// real `.build` holds dependent checkouts with manifests of their
/// own, which are not packages to offer.
pub fn discover_swift_packages(dev_root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let path = e.path();
            if !is_real_dir(&path) {
                continue;
            }
            let name = e.file_name();
            if name == "target" || name == "node_modules" || name == "fixtures" || name == ".build"
            {
                continue;
            }
            let child_depth = depth + 1;
            if child_depth < 5 && path.join("Package.swift").is_file() {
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

/// How a Swift package's `.build/` sits relative to the volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwiftBuildState {
    Linked,
    OtherLink(PathBuf),
    Tracked,
    Unlinked { size_bytes: Option<u64> },
    Absent,
}

/// One Swift package's `.build` status. Sibling folder
/// (`<folder>__swift_build`) so a package that is also a cargo
/// workspace never shares a volume folder with its `target/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwiftBuildStatus {
    pub package: PathBuf,
    pub state: SwiftBuildState,
    pub volume_folder: PathBuf,
}

/// One Swift package's `.build` status, mirroring
/// [`jvm_target_status`]'s order.
pub fn swift_build_status(package: &Path, volume: &Path, name_root: &Path) -> SwiftBuildStatus {
    let volume_folder = volume.join(format!("{}__swift_build", folder_name(package, name_root)));
    let build = package.join(".build");
    let state = if build.is_symlink() {
        match std::fs::read_link(&build) {
            Ok(dest) if dest == volume_folder => SwiftBuildState::Linked,
            Ok(dest) => SwiftBuildState::OtherLink(dest),
            Err(_) => SwiftBuildState::Unlinked { size_bytes: None },
        }
    } else if git_tracked_member(package, ".build") {
        SwiftBuildState::Tracked
    } else if build.is_dir() {
        SwiftBuildState::Unlinked { size_bytes: Some(dir_size(&build)) }
    } else {
        SwiftBuildState::Absent
    };
    SwiftBuildStatus { package: package.to_path_buf(), state, volume_folder }
}

/// Swift packages whose `.build/` may link: unlinked or absent,
/// never under the volume, never under an exclusion prefix.
pub fn swift_build_candidates(
    statuses: &[SwiftBuildStatus],
    volume: &Path,
    excluded_prefixes: &[PathBuf],
) -> Vec<SwiftBuildStatus> {
    statuses
        .iter()
        .filter(|s| {
            matches!(s.state, SwiftBuildState::Unlinked { .. } | SwiftBuildState::Absent)
                && !s.package.starts_with(volume)
                && !excluded_prefixes.iter().any(|p| s.package.starts_with(p))
        })
        .cloned()
        .collect()
}

/// Link one Swift package's `.build/` like
/// [`apply_jvm_target_link`]'s move, minus the cargo cache tag.
#[cfg(any(unix, windows))]
pub fn apply_swift_build_link(status: &SwiftBuildStatus, stamp: &str) -> Result<(), String> {
    let build = status.package.join(".build");
    let dest = &status.volume_folder;
    let moved = move_dir_into_volume(&build, dest, stamp)?;
    std::fs::create_dir_all(dest)
        .map_err(|e| format!("create volume folder {}: {e}", dest.display()))?;
    link_or_rollback(&build, dest, moved)?;
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("tmutil").arg("addexclusion").arg(dest).output();
    }
    Ok(())
}

/// Linking is a symlink/junction move; off unix+windows there is
/// nothing to mirror.
#[cfg(not(any(unix, windows)))]
pub fn apply_swift_build_link(_status: &SwiftBuildStatus, _stamp: &str) -> Result<(), String> {
    Err(format!("builds linking is unsupported on this platform: {}", _status.package.display()))
}

/// Apply a Swift `.build` link pass fail-open per package.
pub fn apply_swift_build_links(candidates: &[SwiftBuildStatus], stamp: &str) -> LinkOutcome {
    let mut outcome = LinkOutcome::default();
    for c in candidates {
        match apply_swift_build_link(c, stamp) {
            Ok(()) => outcome.linked.push(c.package.clone()),
            Err(e) => outcome.failed.push((c.package.clone(), e)),
        }
    }
    outcome
}

/// The configured builds-volume root: the trimmed setting, or the
/// platform default from foundation (`/Volumes/Builds` on macOS,
/// `~/sensei-builds` on Linux, `%LOCALAPPDATA%\Sensei\Builds` on
/// Windows — #51).
pub fn resolve_volume_root(configured: Option<String>) -> PathBuf {
    match configured.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(root) => PathBuf::from(root),
        None => sensei_foundation::build_volume::default_root(),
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

    // The #51 round-trip: apply_link moves a real target onto the
    // volume, links it back (symlink on unix, junction on Windows),
    // and status then reads Linked. Runs on every platform with a
    // link seam.
    #[cfg(any(unix, windows))]
    #[test]
    fn apply_link_round_trips_a_real_target() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        std::fs::create_dir_all(&vol).unwrap();
        let ws = dev.join("repo");
        write(&ws.join("target/debug/app"), "payload");

        let st = workspace_status(&ws, &vol, &dev);
        apply_link(&st, "stamp51").unwrap();

        let target = ws.join("target");
        assert!(target.is_symlink(), "target linked (symlink or junction)");
        assert_eq!(std::fs::read_to_string(target.join("debug/app")).unwrap(), "payload");
        assert!(st.volume_folder.join("CACHEDIR.TAG").is_file());
        assert_eq!(workspace_status(&ws, &vol, &dev).state, LinkState::Linked);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn apply_node_modules_link_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        std::fs::create_dir_all(&vol).unwrap();
        let pkg = dev.join("app");
        write(&pkg.join("node_modules/is-odd/index.js"), "payload");

        let st = node_modules_status(&pkg, &vol, &dev);
        apply_node_modules_link(&st, "stamp51").unwrap();

        let modules = pkg.join("node_modules");
        assert!(modules.is_symlink(), "node_modules linked (symlink or junction)");
        assert_eq!(std::fs::read_to_string(modules.join("is-odd/index.js")).unwrap(), "payload");
        assert_eq!(node_modules_status(&pkg, &vol, &dev).state, NodeModulesState::Linked);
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
        assert_eq!(
            std::fs::read_to_string(&gone).unwrap(),
            "not a directory",
            "the file is left alone"
        );
    }

    /// A candidate that became a symlink between report and apply is refused,
    /// never cleaned through: the directory it points at keeps its contents.
    #[cfg(unix)]
    #[test]
    fn apply_refuses_a_symlinked_candidate() {
        let tmp = tempfile::tempdir().unwrap();
        let vol = tmp.path().join("Builds");
        let elsewhere = tmp.path().join("elsewhere");
        cargo_own(&elsewhere);
        write(&elsewhere.join("keep.txt"), "precious");
        std::fs::create_dir_all(&vol).unwrap();
        let link = vol.join("linked-cache");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        let candidates =
            vec![ReclaimCandidate { path: link.clone(), size_bytes: 0, stale_copy: false }];
        let outcome = apply_reclaim(&candidates, &vol);
        assert!(outcome.cleaned.is_empty(), "{outcome:?}");
        assert_eq!(outcome.failed.len(), 1, "{outcome:?}");
        assert_eq!(outcome.failed[0].0, link);
        assert_eq!(std::fs::read_to_string(elsewhere.join("keep.txt")).unwrap(), "precious");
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

    // ── node_modules opt-in linking (#30 phase 4, bun spike) ──────────
    //
    // Spike (2026-12-16): bun installs and runs correctly through a
    // cross-volume symlinked node_modules (files copy — APFS hardlinks
    // cannot cross volumes — and bun falls back cleanly). pnpm FAILS
    // the kill-test (it removes the target and leaves a dangling
    // link), so the opt-in is gated to bun-lockfile packages only.

    #[test]
    fn node_modules_opt_in_requires_the_explicit_true_setting() {
        assert!(node_modules_opted_in(Some("true".into())));
        assert!(node_modules_opted_in(Some(" True ".into())));
        assert!(!node_modules_opted_in(Some("false".into())));
        assert!(!node_modules_opted_in(None));
    }

    #[test]
    fn bun_packages_are_discovered_by_lockfile_not_package_json_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Developer");
        write(&root.join("app/package.json"), "{}");
        write(&root.join("app/bun.lockb"), "");
        write(&root.join("npm-app/package.json"), "{}");
        write(&root.join("npm-app/package-lock.json"), "{}");
        assert_eq!(discover_bun_packages(&root), vec![root.join("app")]);
    }

    #[cfg(unix)]
    #[test]
    fn node_modules_link_moves_a_real_dir_and_preserves_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let pkg = dev.join("app");
        write(&pkg.join("package.json"), "{}");
        write(&pkg.join("node_modules/is-odd/index.js"), "module.exports = 1;");
        let st = node_modules_status(&pkg, &vol, &dev);
        assert!(matches!(st.state, NodeModulesState::Unlinked { .. }), "{st:?}");

        apply_node_modules_link(&st, "20261216090000").unwrap();

        let link = pkg.join("node_modules");
        assert!(link.is_symlink(), "node_modules is now a link");
        assert_eq!(std::fs::read_link(&link).unwrap(), st.volume_folder);
        assert_eq!(
            std::fs::read_to_string(link.join("is-odd/index.js")).unwrap(),
            "module.exports = 1;"
        );
    }

    #[cfg(unix)]
    #[test]
    fn node_modules_link_creates_the_folder_when_absent() {
        // Pre-install linking is the safe shape (the .venv lesson):
        // no node_modules yet, link first, install lands on the volume.
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let pkg = dev.join("app");
        write(&pkg.join("package.json"), "{}");
        let st = node_modules_status(&pkg, &vol, &dev);
        assert_eq!(st.state, NodeModulesState::Absent);

        apply_node_modules_link(&st, "20261216090000").unwrap();

        let link = pkg.join("node_modules");
        assert!(link.is_symlink());
        assert!(st.volume_folder.is_dir());
    }

    #[test]
    fn node_modules_candidates_skip_excluded_and_linked() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let a = dev.join("app");
        let b = dev.join("excluded-app");
        write(&a.join("node_modules/x"), "1");
        write(&b.join("node_modules/x"), "1");
        let statuses =
            vec![node_modules_status(&a, &vol, &dev), node_modules_status(&b, &vol, &dev)];
        let got = node_modules_candidates(&statuses, &vol, std::slice::from_ref(&b));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].package, a);
    }

    #[test]
    fn npm_only_packages_get_no_node_modules_candidates() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let pkg = dev.join("npm-app");
        write(&pkg.join("package-lock.json"), "{}");
        write(&pkg.join("node_modules/x"), "1");
        assert!(discover_bun_packages(&dev).is_empty(), "pnpm/npm shapes are not bun-locked");
        let st = node_modules_status(&pkg, &vol, &dev);
        // Status is still computable; candidacy is what discovery gates.
        assert!(matches!(st.state, NodeModulesState::Unlinked { .. }), "{st:?}");
    }

    // ── JVM target opt-in linking (#30 phase 4, maven spike) ─────────
    //
    // Spike (2026-12-16): Maven compiles and incrementally recompiles
    // through a cross-volume symlinked target/ with classes landing on
    // the volume. Gradle is present on this host but UNspiked (it
    // canonicalizes paths more aggressively), so discovery gates to
    // pom.xml only; dotnet has no toolchain here at all.

    #[test]
    fn jvm_opt_in_requires_the_explicit_true_setting() {
        assert!(jvm_target_opted_in(Some("true".into())));
        assert!(!jvm_target_opted_in(Some("yes".into())));
        assert!(!jvm_target_opted_in(None));
    }

    #[test]
    fn maven_projects_are_discovered_by_pom_not_gradle_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Developer");
        write(&root.join("svc/pom.xml"), "<project/>");
        write(&root.join("grad/build.gradle"), "");
        assert_eq!(discover_maven_projects(&root), vec![root.join("svc")]);
    }

    #[cfg(unix)]
    #[test]
    fn jvm_target_link_moves_a_real_dir_and_preserves_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let pkg = dev.join("svc");
        write(&pkg.join("pom.xml"), "<project/>");
        write(&pkg.join("target/classes/spike/A.class"), "bytes");
        let st = jvm_target_status(&pkg, &vol, &dev);
        assert!(matches!(st.state, JvmTargetState::Unlinked { .. }), "{st:?}");

        apply_jvm_target_link(&st, "20261216090000").unwrap();

        let link = pkg.join("target");
        assert!(link.is_symlink(), "target is now a link");
        assert_eq!(std::fs::read_link(&link).unwrap(), st.volume_folder);
        assert_eq!(std::fs::read_to_string(link.join("classes/spike/A.class")).unwrap(), "bytes");
    }

    #[cfg(unix)]
    #[test]
    fn jvm_target_link_creates_the_folder_when_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let pkg = dev.join("svc");
        write(&pkg.join("pom.xml"), "<project/>");
        let st = jvm_target_status(&pkg, &vol, &dev);
        assert_eq!(st.state, JvmTargetState::Absent);

        apply_jvm_target_link(&st, "20261216090000").unwrap();

        assert!(pkg.join("target").is_symlink());
        assert!(st.volume_folder.is_dir());
    }

    #[test]
    fn jvm_target_candidates_skip_excluded() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let a = dev.join("svc-a");
        let b = dev.join("svc-b");
        write(&a.join("target/x"), "1");
        write(&b.join("target/x"), "1");
        let statuses = vec![jvm_target_status(&a, &vol, &dev), jvm_target_status(&b, &vol, &dev)];
        let got = jvm_target_candidates(&statuses, &vol, std::slice::from_ref(&b));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].package, a);
    }

    #[test]
    fn swift_opt_in_requires_the_explicit_true_setting() {
        assert!(swift_build_opted_in(Some("true".into())));
        assert!(!swift_build_opted_in(Some("yes".into())));
        assert!(!swift_build_opted_in(None));
    }

    #[test]
    fn swift_packages_are_discovered_by_manifest_and_build_dirs_pruned() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Developer");
        write(&root.join("telly/Packages/TellyCore/Package.swift"), "// swift-tools-version: 6.0");
        // A dependent checkout inside .build carries its own manifest;
        // discovery must never descend into .build and offer it.
        write(&root.join("telly/.build/checkouts/dep/Package.swift"), "// dep");
        assert_eq!(discover_swift_packages(&root), vec![root.join("telly/Packages/TellyCore")]);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn swift_build_link_moves_a_real_dir_and_preserves_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let pkg = dev.join("telly/Packages/TellyCore");
        write(&pkg.join("Package.swift"), "// swift-tools-version: 6.0");
        write(&pkg.join(".build/debug/App.o"), "bytes");
        let st = swift_build_status(&pkg, &vol, &dev);
        assert!(matches!(st.state, SwiftBuildState::Unlinked { .. }), "{st:?}");
        assert!(
            st.volume_folder.file_name().unwrap().to_string_lossy().ends_with("__swift_build"),
            "{st:?}"
        );

        apply_swift_build_link(&st, "20261229090000").unwrap();

        let link = pkg.join(".build");
        assert!(link.is_symlink(), ".build is now a link");
        assert_eq!(std::fs::read_link(&link).unwrap(), st.volume_folder);
        assert_eq!(std::fs::read_to_string(link.join("debug/App.o")).unwrap(), "bytes");
        assert_eq!(swift_build_status(&pkg, &vol, &dev).state, SwiftBuildState::Linked);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn swift_build_link_creates_the_folder_when_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let pkg = dev.join("TellyCore");
        write(&pkg.join("Package.swift"), "// swift-tools-version: 6.0");
        let st = swift_build_status(&pkg, &vol, &dev);
        assert_eq!(st.state, SwiftBuildState::Absent);

        apply_swift_build_link(&st, "20261229090000").unwrap();

        assert!(pkg.join(".build").is_symlink());
        assert!(st.volume_folder.is_dir());
    }

    #[test]
    fn swift_build_candidates_skip_excluded() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("Developer");
        let vol = tmp.path().join("Builds");
        let a = dev.join("pkg-a");
        let b = dev.join("pkg-b");
        write(&a.join(".build/x"), "1");
        write(&b.join(".build/x"), "1");
        let statuses = vec![swift_build_status(&a, &vol, &dev), swift_build_status(&b, &vol, &dev)];
        let got = swift_build_candidates(&statuses, &vol, std::slice::from_ref(&b));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].package, a);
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
