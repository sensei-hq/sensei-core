//! Root watcher — watches registered directories for file changes and enqueues tasks.
//! Singleton pattern: use `RootWatcher::instance(queue)` to access.

// TEST-ONLY since #216: the watcher no longer touches the database. Its
// fixtures still seed one to prove a batch resolves WITHOUT it.
use crate::tasks::queue::TaskQueue;
use crate::tasks::{Task, TaskKind};
use notify::{Event, EventKind, RecursiveMode, Watcher};
use sensei_model::model::code_read::WatchState;
#[cfg(test)]
use sensei_store::pg_store::PgStore;
use sensei_transcript::TranscriptGranularity;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const DEBOUNCE_MS: u64 = 500;

// No built-in dir list here (#52): `should_watch_path` derives its segments
// from the single owner in `sensei_indexer::scan_logic` (`is_prune_dir`) so
// watcher and scanner cannot drift. `.git` is handled inline there (the
// scanner matches `.git` for discovery; the watcher must never chase its
// internals).

// ── Types ────────────────────────────────────────────────────────────────

/// Status of the watcher.
#[derive(Debug, Clone, PartialEq)]
pub enum WatcherStatus {
    Watching,
    Stopped(String), // reason
}

/// What a watched root holds: code (a `folders_to_watch` row, reconciled by
/// scoped scans) or transcripts (an adapter source dir, ingested per file).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchKind {
    Code,
    Transcript { source: &'static str, granularity: TranscriptGranularity },
}

/// Drop a root from the live watcher — on removal AND on pause.
///
/// Since #216 the watcher resolves a change against its OWN root list rather
/// than re-reading the database, so a registration that outlives its row (or
/// its sync) keeps resolving edits under a tree nobody asked about — and
/// `scan_root` re-creates a missing root row, so a deleted root would come back.
///
/// The std Mutex must not be held across an await, so this is synchronous.
pub fn unregister_root(queue: &Arc<TaskQueue>, path: &str) {
    let w_mutex: &Mutex<RootWatcher> = RootWatcher::instance(queue.clone());
    match w_mutex.lock() {
        Ok(mut w) => {
            w.unregister(&std::path::PathBuf::from(path));
            // Re-establish the stream over the remaining roots. `start()` is a
            // no-op teardown+respawn; with no roots left it simply stops.
            let _ = w.start();
        }
        Err(e) => tracing::warn!(
            error = %e, %path,
            "unregister_root: RootWatcher mutex poisoned; root stays registered"
        ),
    }
}

/// A root directory with its exclusion list.
#[derive(Debug, Clone)]
pub struct WatchedRoot {
    pub excluded: Vec<String>,
    pub kind: WatchKind,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ChangeKind {
    Create,
    Modify,
    Delete,
}

// ── Watcher liveness / health ─────────────────────────────────────────────

/// Lock-free liveness + health of the watch thread, shared between the
/// singleton [`RootWatcher`] (read side — the status API + watchdog) and the
/// spawned notify thread (write side). Kept as plain atomics so the watchdog can
/// snapshot health WITHOUT contending on the watch loop or the singleton mutex.
///
/// This is what makes a silent freeze impossible: `last_event_at_ms` is a
/// heartbeat updated on every delivered fs event (previously a local var inside
/// the thread — invisible from outside), and the flags let the watchdog tell a
/// dead thread / errored stream apart from a merely-idle one.
#[derive(Debug)]
pub struct WatcherHealth {
    /// Epoch millis of the last delivered fs event (0 = none since start).
    last_event_at_ms: AtomicI64,
    /// Epoch millis of the last (re)start of the watch thread.
    started_at_ms: AtomicI64,
    /// Number of roots the notify backend is actively watching.
    roots_watched: AtomicUsize,
    /// False once the notify callback reports an error (stream degraded).
    stream_healthy: AtomicBool,
    /// True while the watch thread is alive; flipped false on exit (incl. panic,
    /// via the drop guard).
    thread_alive: AtomicBool,
    /// Watchdog verdict — the single "is the watcher OK?" flag the status API
    /// exposes. Also gates warn-once-per-episode so a stall doesn't spam logs.
    healthy: AtomicBool,
    /// Changes the watch thread has seen and not yet handed to the queue (the
    /// debounce window). A code read reports them as pending.
    unflushed: Mutex<std::collections::BTreeSet<PathBuf>>,
}

impl WatcherHealth {
    fn new() -> Self {
        Self {
            last_event_at_ms: AtomicI64::new(0),
            started_at_ms: AtomicI64::new(0),
            roots_watched: AtomicUsize::new(0),
            stream_healthy: AtomicBool::new(true),
            thread_alive: AtomicBool::new(false),
            healthy: AtomicBool::new(false),
            unflushed: Mutex::new(std::collections::BTreeSet::new()),
        }
    }

    pub fn last_event_at_ms(&self) -> i64 {
        self.last_event_at_ms.load(Ordering::Relaxed)
    }
    pub fn started_at_ms(&self) -> i64 {
        self.started_at_ms.load(Ordering::Relaxed)
    }
    pub fn roots_watched(&self) -> usize {
        self.roots_watched.load(Ordering::Relaxed)
    }
    pub fn stream_healthy(&self) -> bool {
        self.stream_healthy.load(Ordering::Relaxed)
    }
    pub fn thread_alive(&self) -> bool {
        self.thread_alive.load(Ordering::Relaxed)
    }
    pub fn healthy(&self) -> bool {
        self.healthy.load(Ordering::Relaxed)
    }

    /// Heartbeat — record that the stream just delivered an event.
    fn touch(&self, now_ms: i64) {
        self.last_event_at_ms.store(now_ms, Ordering::Relaxed);
    }

    /// The notify callback reported an error — the stream can no longer be
    /// trusted. Never swallowed silently: the caller also logs it.
    fn mark_stream_error(&self) {
        self.stream_healthy.store(false, Ordering::Relaxed);
    }

    /// Called by the watch thread once it is up and watching. Resets the stall
    /// clock so a fresh (re)start isn't immediately flagged stalled.
    fn on_thread_start(&self, now_ms: i64, roots_watched: usize) {
        self.started_at_ms.store(now_ms, Ordering::Relaxed);
        self.last_event_at_ms.store(now_ms, Ordering::Relaxed);
        self.roots_watched.store(roots_watched, Ordering::Relaxed);
        self.stream_healthy.store(true, Ordering::Relaxed);
        self.thread_alive.store(true, Ordering::Relaxed);
        self.healthy.store(true, Ordering::Relaxed);
    }

    /// Called when the watch thread exits (any reason, incl. panic via the guard).
    fn on_thread_exit(&self) {
        self.thread_alive.store(false, Ordering::Relaxed);
        self.healthy.store(false, Ordering::Relaxed);
    }

    /// Watchdog sets the overall verdict (surfaced by the status API).
    pub fn set_healthy(&self, v: bool) {
        self.healthy.store(v, Ordering::Relaxed);
    }

    /// The watch thread saw a change to `path`; no task exists for it yet.
    fn note_unflushed(&self, path: &Path) {
        self.unflushed_set().insert(path.to_path_buf());
    }

    /// These paths were handed to the queue.
    fn forget_unflushed<'a>(&self, paths: impl Iterator<Item = &'a PathBuf>) {
        let mut set = self.unflushed_set();
        for p in paths {
            set.remove(p);
        }
    }

    /// Changes under `dir` still in the debounce window, sorted.
    pub fn unflushed_under(&self, dir: &Path) -> Vec<String> {
        self.unflushed_set()
            .iter()
            .filter(|p| p.starts_with(dir) && p.as_path() != dir)
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    }

    /// The set survives a panic elsewhere: it holds paths, never a half-made
    /// invariant, so a poisoned lock's data is still the truth.
    fn unflushed_set(&self) -> std::sync::MutexGuard<'_, std::collections::BTreeSet<PathBuf>> {
        self.unflushed.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Flips `thread_alive` false whenever the watch thread unwinds — break, return,
/// OR panic. Without this a panicked thread would leave `thread_alive == true`
/// forever and the watchdog would never restart it.
struct AliveGuard(Arc<WatcherHealth>);
impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.on_thread_exit();
    }
}

/// Pure watchdog verdict: is the watch thread stalled? A dead thread is stalled
/// unconditionally; a live thread that has delivered no event for `threshold_ms`
/// is *suspected* stalled (indistinguishable from merely idle, so the watchdog's
/// response — a cheap reconcile + stream re-establish — is safe either way).
/// Clock injected so it is testable without sleeping.
pub fn watcher_is_stalled(
    last_event_at_ms: i64,
    now_ms: i64,
    threshold_ms: i64,
    thread_alive: bool,
) -> bool {
    !thread_alive || now_ms.saturating_sub(last_event_at_ms) >= threshold_ms
}

/// The registered watch root that contains `path` (longest matching prefix), or
/// `None` if `path` is outside every root. Pure — reused by the branch-switch
/// and rescan reconcile paths to pick which root to re-scan.
///
/// Delegates to [`incremental::owning_root`](sensei_indexer::incremental::owning_root),
/// which owns the longest-prefix rule. Two root sets, one rule: this answers
/// "which WATCH root" and stage 9 answers "which REPOSITORY", and the sets
/// genuinely differ — a watch root holds many repos. What must not differ is
/// what "longest prefix" means, and a second copy of six words of iterator is
/// exactly how that drifts. The component-wise `Path::starts_with` that stops
/// `/a/proj` matching `/a/workspace` lives there too, tested there.
pub fn watch_root_for_path(path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    sensei_indexer::incremental::owning_root(path, roots).cloned()
}

/// The path to reconcile after a branch switch: the REPOSITORY whose `.git/HEAD`
/// moved, not the watch root containing it.
///
/// A `ScanRoot` walks from `task.path` (`scan.rs` resolves the enclosing watch
/// root for `root_id`, but discovers folders from the path it was given), so
/// handing it the repository scopes the reconcile to that repository while the
/// folder rows still land under the right root.
///
/// This matters because of scale, not correctness of the old behaviour: a watch
/// root holds MANY repositories (measured on the dev install: 18 at depth 2, 30
/// registered as git folders), so reconciling the root turned one `git checkout`
/// into a discovery walk and a per-folder stat sweep across all of them. The
/// per-FILE cost was never the issue — `process_git_folder`'s
/// two-tier gate skips an unchanged file without reading it, and its own comment
/// names `branch-switch-to-same`.
///
/// `None` when the path is not a `.git/HEAD` or the repository lies outside every
/// watch root. Both are fail-closed on SCOPE: a repository nobody asked us to
/// watch must not pull a scan in, and a helper that reconciled the grandparent of
/// any path would be a trap for the next caller.
pub fn branch_switch_reconcile_target(head_path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    // Shape check, component-wise: `<repo>/.git/HEAD`.
    if head_path.file_name()? != "HEAD" {
        return None;
    }
    let git_dir = head_path.parent()?;
    if is_worktree_head(head_path) {
        return worktree_of_gitdir(git_dir).filter(|wt| watch_root_for_path(wt, roots).is_some());
    }
    if git_dir.file_name()? != ".git" {
        return None;
    }
    let repo = git_dir.parent()?;
    // Must be inside a watch root — the repo itself being the root is fine, and
    // is then the narrowest scope available.
    watch_root_for_path(repo, roots).map(|_| repo.to_path_buf())
}

/// `<store>/worktrees/<name>/HEAD`: a linked worktree's HEAD, kept in the main
/// repository's store rather than in the worktree.
fn is_worktree_head(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == "HEAD")
        && path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .is_some_and(|n| n == "worktrees")
}

/// The worktree a `<store>/worktrees/<name>` gitdir belongs to, from the
/// `gitdir` file git keeps there (the absolute path of the worktree's `.git`).
fn worktree_of_gitdir(gitdir: &Path) -> Option<PathBuf> {
    let file = gitdir.join("gitdir");
    match std::fs::read_to_string(&file) {
        Ok(content) => Path::new(content.trim()).parent().map(Path::to_path_buf),
        Err(e) => {
            tracing::warn!(file = %file.display(), error = %e, "worktree HEAD: gitdir file unreadable — not reconciling");
            None
        }
    }
}

/// Given an FSEvents rescan/overflow event's paths and the watch roots, return
/// the roots to force-reconcile. An empty path list (a global overflow with no
/// specific path), or a path outside every root, conservatively reconciles ALL
/// roots — a dropped-events signal must never be under-served. Pure/testable.
pub fn rescan_reconcile_roots(paths: &[PathBuf], roots: &[PathBuf]) -> Vec<PathBuf> {
    if paths.is_empty() {
        return roots.to_vec();
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        if let Some(r) = watch_root_for_path(p, roots)
            && !out.contains(&r)
        {
            out.push(r);
        }
    }
    if out.is_empty() { roots.to_vec() } else { out }
}

/// How long a root rests after an overflow-driven reconcile before another
/// overflow can trigger one.
///
/// Matched to the reconcile SCHEDULER's own 300s cadence, deliberately. That
/// scheduler is the convergence guarantee; this watcher path is only a fast
/// catch-up on top of it, so resting for one scheduler period can never delay
/// convergence past what is already promised — while a burst of overflows
/// collapses to a single rescan.
pub const OVERFLOW_RECONCILE_COOLDOWN_MS: i64 = 300_000;

/// Drop the targets that were reconciled within the cooldown, and stamp those
/// that pass. Pure/testable apart from the map it updates.
///
/// AN OVERFLOW BURST IS ONE EVENT, NOT N REASONS TO RESCAN. `need_rescan` means
/// "events were lost", and a single `cargo build` writing into `target/` loses
/// them continuously: measured 2026-09-30, **226 overflow events in six minutes**,
/// which drove 29 full structure passes over one repository and starved the parse
/// queue that was supposed to be draining. Every one of those carried the same
/// information as the first.
///
/// The existing per-path overlap guard in [`enqueue_scanroot_reconcile`] cannot
/// absorb this: it only suppresses a reconcile while one is still PENDING, so the
/// next overflow after a scan completes enqueues another, for ever.
pub fn targets_off_cooldown(
    targets: Vec<PathBuf>,
    last_reconcile_ms: &mut HashMap<PathBuf, i64>,
    now_ms: i64,
    cooldown_ms: i64,
) -> Vec<PathBuf> {
    targets
        .into_iter()
        .filter(|t| match last_reconcile_ms.get(t) {
            Some(prev) if now_ms.saturating_sub(*prev) < cooldown_ms => false,
            _ => {
                last_reconcile_ms.insert(t.clone(), now_ms);
                true
            }
        })
        .collect()
}

/// What an FSEvents overflow should actually reconcile: the affected roots, less
/// the ones still resting. The whole decision the watch loop makes on a
/// `need_rescan` event, so the loop itself is left with a call and an enqueue.
///
/// Composing the two matters, and the sharp case is a GLOBAL overflow — one with
/// no paths, which [`rescan_reconcile_roots`] widens to every root. Without the
/// per-root throttle a build in one tree would rescan every other tree on the
/// machine, repeatedly.
pub fn overflow_reconcile_targets(
    paths: &[PathBuf],
    roots: &[PathBuf],
    last_reconcile_ms: &mut HashMap<PathBuf, i64>,
    now_ms: i64,
    cooldown_ms: i64,
) -> Vec<PathBuf> {
    let affected = rescan_reconcile_roots(paths, roots);
    targets_off_cooldown(affected, last_reconcile_ms, now_ms, cooldown_ms)
}

/// Enqueue one `ScanRoot` reconcile per target — the same task the `scan_folder`
/// API, version-rescan, and reconcile-scheduler use. A target is a watch root for
/// an overflow rescan, or a single REPOSITORY for a branch switch (see
/// [`branch_switch_reconcile_target`]).
///
/// Overlap-guarded per TARGET PATH so watcher-driven reconciles never stack on the
/// same scope, while two different repositories switching branches still both get
/// one. Fire-and-forget onto the tokio runtime because the caller is the
/// (non-async) watch thread.
fn enqueue_scanroot_reconcile(
    rt: &tokio::runtime::Handle,
    queue: &Arc<TaskQueue>,
    roots: Vec<PathBuf>,
) {
    if roots.is_empty() {
        return;
    }
    let q = queue.clone();
    rt.spawn(async move {
        for r in roots {
            let path = r.to_string_lossy().to_string();
            // Per-PATH, not per-kind. The guard was global, which was safe while
            // every reconcile targeted a whole watch root — but branch switches
            // now target a REPOSITORY, and a global guard would let a pending
            // scan of one repository silently drop another's reconcile.
            //
            // Known tradeoff: a pending scan of an ANCESTOR (the whole root) also
            // covers this repository, and this will still enqueue a scoped scan
            // for it. That is one extra repo-scoped, idempotent pass — cheaper
            // than the containment logic it would take to avoid, and far cheaper
            // than the dropped reconcile the global guard risked.
            if q.has_pending_kind_path(TaskKind::ScanRoot, &path).await {
                continue; // a reconcile of this exact target is already queued
            }
            q.enqueue(Task::new(TaskKind::ScanRoot, "", &path)).await;
        }
    });
}

// ── Singleton ────────────────────────────────────────────────────────────

static INSTANCE: OnceLock<Mutex<RootWatcher>> = OnceLock::new();

// ── RootWatcher ──────────────────────────────────────────────────────────

/// Watches registered root directories for file changes and enqueues tasks.
/// Singleton — use `RootWatcher::instance(queue)` to access.
pub struct RootWatcher {
    roots: HashMap<PathBuf, WatchedRoot>,
    queue: Arc<TaskQueue>,
    /// Set at daemon boot (`set_store`). `process_batch` uses it to resolve each
    /// changed file to its owning indexed repo so incremental tasks target the
    /// right folder_path. `None` before boot wiring (e.g. in isolated tests) — the
    /// watch loop then can't resolve and logs a warning instead of enqueueing.
    status: WatcherStatus,
    stop_flag: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// Liveness/health shared with the watch thread; survives restarts so the
    /// status API + watchdog always read the same handle.
    health: Arc<WatcherHealth>,
}

impl RootWatcher {
    /// Get or initialize the singleton RootWatcher instance.
    pub fn instance(queue: Arc<TaskQueue>) -> &'static Mutex<RootWatcher> {
        INSTANCE.get_or_init(|| Mutex::new(RootWatcher::new(queue)))
    }

    fn new(queue: Arc<TaskQueue>) -> Self {
        Self {
            roots: HashMap::new(),
            queue,
            status: WatcherStatus::Stopped("no roots".into()),
            stop_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            thread: None,
            health: Arc::new(WatcherHealth::new()),
        }
    }

    pub fn register(&mut self, root: PathBuf, exclusions: Vec<String>) {
        self.roots.insert(root, WatchedRoot { excluded: exclusions, kind: WatchKind::Code });
    }

    /// Register a transcript source dir (or db file): changes under it
    /// ingest transcripts, never scan code.
    pub fn register_transcript(
        &mut self,
        root: PathBuf,
        source: &'static str,
        granularity: TranscriptGranularity,
    ) {
        self.roots.insert(
            root,
            WatchedRoot {
                excluded: Vec::new(),
                kind: WatchKind::Transcript { source, granularity },
            },
        );
    }

    pub fn unregister(&mut self, root: &PathBuf) {
        self.roots.remove(root);
    }

    pub fn status(&self) -> &WatcherStatus {
        &self.status
    }

    /// Shared liveness/health handle — cloned by the watchdog + status API so a
    /// watcher freeze is queryable from OUTSIDE the watch thread.
    pub fn health(&self) -> Arc<WatcherHealth> {
        self.health.clone()
    }

    pub fn roots(&self) -> &HashMap<PathBuf, WatchedRoot> {
        &self.roots
    }

    /// Whether edits under `path` reach the index.
    pub fn watch_state_of(&self, path: &Path) -> WatchState {
        let covered =
            self.roots.iter().any(|(root, r)| r.kind == WatchKind::Code && path.starts_with(root));
        if !covered {
            WatchState::Unwatched
        } else if self.status == WatcherStatus::Watching
            && self.health.thread_alive()
            && self.health.healthy()
        {
            WatchState::Watching
        } else {
            WatchState::Stopped
        }
    }

    pub fn start(&mut self) -> Result<(), String> {
        // Stop existing thread if restarting
        self.stop();

        if self.roots.is_empty() {
            self.status = WatcherStatus::Stopped("no roots".into());
            return Ok(());
        }

        // Reset stop flag for (re)start
        self.stop_flag.store(false, std::sync::atomic::Ordering::Release);

        let stop = self.stop_flag.clone();
        let roots: Vec<(PathBuf, WatchKind)> =
            self.roots.iter().map(|(p, r)| (p.clone(), r.kind)).collect();
        let root_paths: Vec<PathBuf> = roots.iter().map(|(p, _)| p.clone()).collect();
        let exclusions: Vec<String> =
            self.roots.values().flat_map(|r| r.excluded.clone()).collect();
        let queue = self.queue.clone();
        let health = self.health.clone();

        let rt = tokio::runtime::Handle::try_current()
            .map_err(|_| "RootWatcher requires tokio runtime".to_string())?;

        let thread = std::thread::spawn(move || {
            let (tx, rx) = std::sync::mpsc::channel();
            // The callback used to drop `Err(_)` silently — a stream error would
            // vanish. Now it logs AND marks the stream degraded so the watchdog
            // re-establishes it (no silent errors).
            let health_cb = health.clone();
            let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
                match res {
                    Ok(event) => { let _ = tx.send(event); }
                    Err(e) => {
                        tracing::warn!(error = %e, "RootWatcher: notify stream error — marking stream degraded");
                        health_cb.mark_stream_error();
                    }
                }
            }).expect("failed to create watcher");

            let mut watched = 0usize;
            for (root, kind) in &roots {
                // Transcript db files are watched as FILES (their changes name
                // no unit); everything else watches recursively.
                let mode = match kind {
                    WatchKind::Transcript {
                        granularity: TranscriptGranularity::WholeDb, ..
                    } => RecursiveMode::NonRecursive,
                    _ => RecursiveMode::Recursive,
                };
                match watcher.watch(root, mode) {
                    Ok(()) => watched += 1,
                    Err(e) => {
                        tracing::warn!(error = %e, root = %root.display(), "failed to watch root")
                    }
                }
            }

            // Publish liveness BEFORE the loop, and flip it false on ANY exit
            // (break / return / panic) via the drop guard.
            health.on_thread_start(chrono::Utc::now().timestamp_millis(), watched);
            let _alive = AliveGuard(health.clone());

            tracing::info!("RootWatcher started: {} roots ({} watched)", roots.len(), watched);

            let mut pending: HashMap<PathBuf, ChangeKind> = HashMap::new();
            let mut last_event = std::time::Instant::now();
            // When each root was last reconciled BECAUSE OF AN OVERFLOW, so a
            // burst collapses to one rescan. See `targets_off_cooldown`.
            let mut last_overflow_ms: HashMap<PathBuf, i64> = HashMap::new();

            loop {
                if stop.load(std::sync::atomic::Ordering::Acquire) {
                    drop(watcher);
                    break;
                }
                match rx.recv_timeout(Duration::from_millis(DEBOUNCE_MS)) {
                    Ok(event) => {
                        // Heartbeat: any delivered event is liveness proof.
                        health.touch(chrono::Utc::now().timestamp_millis());

                        // FSEvents overflow / kernel-or-user-dropped events. The
                        // notify Rescan flag means "events were lost — the state
                        // you have can no longer be trusted". classify_event would
                        // silently fold this into a Modify and drop it, so handle
                        // it explicitly: force a reconcile of the affected root(s).
                        if event.need_rescan() {
                            // THROTTLED PER ROOT. A burst of overflows all carry
                            // the same information as the first — see
                            // `targets_off_cooldown` for the measured storm.
                            let targets = overflow_reconcile_targets(
                                &event.paths,
                                &root_paths,
                                &mut last_overflow_ms,
                                chrono::Utc::now().timestamp_millis(),
                                OVERFLOW_RECONCILE_COOLDOWN_MS,
                            );
                            if targets.is_empty() {
                                tracing::debug!(
                                    paths = ?event.paths,
                                    "RootWatcher: FSEvents rescan/overflow — every affected root is resting; \
                                     the 300s reconcile scheduler still guarantees convergence",
                                );
                                continue;
                            }
                            tracing::warn!(
                                targets = targets.len(),
                                paths = ?event.paths,
                                "RootWatcher: FSEvents rescan/overflow — forcing reconcile of affected root(s)",
                            );
                            // Transcript targets re-run the cursor-guarded
                            // backfill (a lost transcript change is a missed
                            // ingest, not a repo to re-walk); code targets
                            // reconcile as before.
                            let (code, transcripts): (Vec<_>, Vec<_>) =
                                targets.into_iter().partition(|t| {
                                    !roots.iter().any(|(p, k)| {
                                        p == t && matches!(k, WatchKind::Transcript { .. })
                                    })
                                });
                            if !transcripts.is_empty() {
                                let q = queue.clone();
                                rt.spawn(async move {
                                    crate::tasks::transcript_scheduler::enqueue_backfill(&q).await;
                                });
                            }
                            enqueue_scanroot_reconcile(&rt, &queue, code);
                            continue;
                        }

                        // Reads and metadata-only updates change nothing; acting on
                        // them makes the watcher react to its own reads.
                        if !RootWatcher::is_change_event(&event.kind) {
                            continue;
                        }

                        let change_kind = RootWatcher::classify_event(&event.kind);

                        for path in event.paths {
                            // A branch switch / rebase / checkout rewrote .git/HEAD.
                            // This is where drift is born (a rename/move under a
                            // switched tree), so force a FULL repo reconcile
                            // (ScanRoot → prunes ghost folders, re-scopes phantom
                            // standalone roots, re-indexes changed files) rather
                            // than only an incremental re-index. Fire even when the
                            // branch is unreadable (detached HEAD mid-rebase).
                            if RootWatcher::triggers_branch_reconcile(&event.kind, &path) {
                                // The REPOSITORY, not the watch root containing it:
                                // a root here holds 67 repositories, and one
                                // checkout should not re-walk the other 66.
                                if let Some(repo) =
                                    branch_switch_reconcile_target(&path, &root_paths)
                                {
                                    let branch = read_git_head(&path.to_string_lossy());
                                    tracing::info!(
                                        repo = %repo.display(),
                                        branch = ?branch,
                                        ".git/HEAD changed — reconciling this repository",
                                    );
                                    enqueue_scanroot_reconcile(&rt, &queue, vec![repo]);
                                }
                                continue;
                            }

                            if change_kind != ChangeKind::Delete && !path.is_file() {
                                continue;
                            }
                            // Resolve the owning root FIRST: code and transcript
                            // roots filter differently (code by language +
                            // exclusions, transcripts by transcript kinds), and
                            // a path under no root is nobody's to act on.
                            // Symlink-tolerant: FSEvents reports resolved paths.
                            let Some((_, kind, event_path)) = resolve_event_path(&path, &roots)
                            else {
                                continue;
                            };
                            let wanted = match kind {
                                WatchKind::Code => {
                                    RootWatcher::should_watch_path(&event_path, &exclusions)
                                }
                                WatchKind::Transcript { granularity, .. } => {
                                    RootWatcher::is_transcript_path(&event_path, granularity)
                                }
                            };
                            if !wanted {
                                continue;
                            }

                            health.note_unflushed(&event_path);
                            pending.insert(event_path, change_kind);
                            last_event = std::time::Instant::now();
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if !pending.is_empty()
                            && last_event.elapsed() >= Duration::from_millis(DEBOUNCE_MS)
                        {
                            let batch: HashMap<PathBuf, ChangeKind> = std::mem::take(&mut pending);
                            let q = queue.clone();
                            // The thread's OWN roots — the ones it is watching.
                            let r = roots.clone();
                            let h = health.clone();
                            rt.spawn(async move {
                                let handed: Vec<PathBuf> = batch.keys().cloned().collect();
                                RootWatcher::process_batch(batch, &q, &r).await;
                                h.forget_unflushed(handed.iter());
                            });
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        self.thread = Some(thread);
        self.status = WatcherStatus::Watching;
        Ok(())
    }

    pub fn stop(&mut self) {
        if self.thread.is_none() {
            return;
        }
        self.stop_flag.store(true, std::sync::atomic::Ordering::Release);
        if let Some(handle) = self.thread.take()
            && handle.join().is_err()
        {
            tracing::error!("RootWatcher thread panicked during shutdown");
        }
        self.status = WatcherStatus::Stopped("manual".into());
    }

    // ── Pure helpers (testable without threads) ──────────────────────

    pub fn classify_event(kind: &EventKind) -> ChangeKind {
        match kind {
            EventKind::Remove(_) => ChangeKind::Delete,
            EventKind::Create(_) => ChangeKind::Create,
            _ => ChangeKind::Modify,
        }
    }

    pub fn should_watch_path(path: &Path, exclusions: &[String]) -> bool {
        // Built-in prune segments, shared with the scanner (#52): segment-
        // based (boundary-safe, like the scanner's matcher) with the generic
        // names' `src/` exemption. The checkout exemption cannot apply here
        // — this predicate is pure path logic over events; a missed event
        // under a checkout nested in a generic dir is recovered by
        // reconcile, while a watched build tree churns tasks forever.
        let mut under_src = false;
        for seg in path.components() {
            let name = seg.as_os_str().to_string_lossy();
            if name == ".git"
                || sensei_indexer::scan_logic::is_prune_dir(&name, under_src)
            {
                return false;
            }
            if name == "src" {
                under_src = true;
            }
        }
        // ONE owner for the exclusion rule. This used to be a second copy that
        // supported both the absolute and bare forms while `is_excluded`
        // supported only the first — so a bare exclusion gated the watcher here
        // and pruned nothing in the scanner. Delegating is what keeps the two
        // from disagreeing again.
        if sensei_indexer::scan_logic::is_excluded(path, exclusions) {
            return false;
        }

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e))
            .unwrap_or_default();
        let is_code = sensei_indexer::lang::adapter_for_ext(&ext).is_some();
        let is_doc = ext == ".md" || ext == ".mdx";
        is_code || is_doc
    }

    /// Whether a path under a transcript root is worth enqueueing: per-file
    /// sources read `.jsonl` transcripts (every file-backed adapter's unit
    /// format — anything else the handler would skip as an unknown unit, so
    /// the watcher does not spend a task on it); db sources watch the db
    /// file itself, so any change to it counts.
    pub fn is_transcript_path(path: &Path, granularity: TranscriptGranularity) -> bool {
        match granularity {
            TranscriptGranularity::WholeDb => true,
            TranscriptGranularity::PerFile => path.extension().is_some_and(|e| e == "jsonl"),
        }
    }

    /// Whether `kind` can mean the file's content or name changed.
    ///
    /// inotify (Linux) reports reads — open, close-after-read, access — as
    /// `Access(_)`, and an atime bump as `Modify(Metadata(_))`. Neither changes
    /// anything the index cares about, and reacting to them makes the watcher
    /// fire on its own reads (the `.git/HEAD` reconcile loop). A close after a
    /// WRITE is kept: it marks a finished write.
    pub fn is_change_event(kind: &EventKind) -> bool {
        use notify::event::{AccessKind, AccessMode, ModifyKind};
        match kind {
            EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
            EventKind::Access(_) => false,
            EventKind::Modify(ModifyKind::Metadata(_)) => false,
            _ => true,
        }
    }

    /// A branch switch / checkout / rebase: `.git/HEAD` was written, not merely read.
    pub fn triggers_branch_reconcile(kind: &EventKind, path: &Path) -> bool {
        Self::is_change_event(kind) && Self::is_branch_switch(path)
    }

    pub fn is_branch_switch(path: &Path) -> bool {
        let s = path.to_string_lossy();
        s.ends_with(".git/HEAD") || s.ends_with(".git\\HEAD") || is_worktree_head(path)
    }

    /// Turn a debounced batch of filesystem events into ONE scoped `ScanRoot`
    /// per watch root, and stop there.
    ///
    /// THE WATCHER DOES NOT DECIDE WHAT TO INDEX. It reports what changed; the
    /// scan flow decides what that implies. Everything this used to do itself —
    /// resolving each path to its owning repository, filtering out gitignored
    /// artefacts, pairing a deleted file with its vanished directory, fanning
    /// out one `ProcessFile` each and hanging an `EmbedNodes` barrier off them —
    /// is work the flow already does, and doing it twice is how the two came to
    /// disagree about what belongs in the index (the add/prune churn loop over
    /// generated files that `visible_files_in_dir` was written to stop).
    ///
    /// What travels is a [`Scope::Events`]: the changed paths, the deleted ones,
    /// and — by being `Events` rather than `Full` — the fact that this set is a
    /// SHORTLIST. That single bit is what stops the repo diff and the file diff
    /// reading "absent from the batch" as "deleted from disk".
    ///
    /// A path under no watch root is dropped: nobody asked us to watch it.
    /// TAKES THE ROOTS, rather than asking a database for them (#216).
    ///
    /// This used to hold an `Option<&PgStore>` and call `list_watch_roots()`,
    /// with two paths that threw the whole batch away: no store, or a failed
    /// read. The first fired on every fresh install — `spawn_root_watchers`
    /// returns before its `set_store` when no root exists yet, and the other
    /// three register/start paths never set it — and `start()` clones the store
    /// into the thread, so a later `set_store` could not reach a live watcher.
    ///
    /// The read was never necessary. The watch thread is watching these roots;
    /// it already has their paths. Passing them removes both drop paths and a
    /// DB round-trip per debounce window, and makes the failure unreachable
    /// rather than something four call sites must remember to prevent.
    ///
    /// It is also the MORE correct set: `list_watch_roots` returns every root in
    /// the database, including ones this watcher is not watching.
    pub async fn process_batch(
        changes: HashMap<PathBuf, ChangeKind>,
        queue: &TaskQueue,
        roots: &[(PathBuf, WatchKind)],
    ) {
        // Grouped by watch root, splitting OBSERVED deletions from changes: a
        // delete is something the filesystem told us happened, and it is the
        // only removal a non-exhaustive scan may act on.
        let paths: Vec<PathBuf> = roots.iter().map(|(p, _)| p.clone()).collect();
        let mut by_root: HashMap<PathBuf, (WatchKind, Vec<PathBuf>, Vec<PathBuf>)> = HashMap::new();
        for (path, kind) in changes {
            let Some(root) = watch_root_for_path(&path, &paths) else { continue };
            let watch_kind =
                roots.iter().find(|(p, _)| *p == root).map(|(_, k)| *k).unwrap_or(WatchKind::Code);
            let entry = by_root.entry(root).or_insert_with(|| (watch_kind, Vec::new(), Vec::new()));
            match kind {
                ChangeKind::Delete => entry.2.push(path),
                ChangeKind::Create | ChangeKind::Modify => entry.1.push(path),
            }
        }

        for (root, (watch_kind, changed, deleted)) in by_root {
            match watch_kind {
                WatchKind::Code => {
                    Self::process_code_batch(queue, &root, changed, deleted).await;
                }
                WatchKind::Transcript { source, granularity } => {
                    Self::process_transcript_batch(
                        queue,
                        &root,
                        source,
                        granularity,
                        changed,
                        deleted,
                    )
                    .await;
                }
            }
        }
    }

    async fn process_code_batch(
        queue: &TaskQueue,
        root: &Path,
        changed: Vec<PathBuf>,
        deleted: Vec<PathBuf>,
    ) {
        let path = root.to_string_lossy().to_string();
        tracing::info!(
            root = %path, changed = changed.len(), deleted = deleted.len(),
            "process_batch: enqueueing scoped scan"
        );
        queue
            .enqueue(
                Task::new(TaskKind::ScanRoot, "", &path)
                    .with_scope(crate::tasks::Scope::Events { changed, deleted })
                    .live(true),
            )
            .await;
    }

    /// Transcript changes ingest transcripts; the code scan never sees them.
    /// Per-file sources enqueue one narrowed `IngestCapture` per changed
    /// path (deletes included — a gone file reads as a cursor-guarded
    /// no-op, never an error). Db sources re-run the cursor-guarded sweep,
    /// overlap-guarded like the scheduler's own tick.
    async fn process_transcript_batch(
        queue: &TaskQueue,
        root: &Path,
        source: &'static str,
        granularity: TranscriptGranularity,
        changed: Vec<PathBuf>,
        deleted: Vec<PathBuf>,
    ) {
        match granularity {
            TranscriptGranularity::PerFile => {
                for path in changed.into_iter().chain(deleted) {
                    let key = path.to_string_lossy().to_string();
                    tracing::info!(root = %root.display(), path = %key, "process_batch: enqueueing transcript ingest");
                    queue
                        .enqueue_unique(Task::for_capture(TaskKind::IngestCapture, source, &key))
                        .await;
                }
            }
            TranscriptGranularity::WholeDb => {
                crate::tasks::transcript_scheduler::enqueue_backfill(queue).await;
            }
        }
    }
}

// ── Helpers ──────────────────────────────────────────────────────────────

/// Resolve an event path to its owning root + kind, tolerating symlinks:
/// FSEvents reports resolved paths, so an event under a root registered
/// through a symlink (`/tmp/...`) matches nothing by string. Returns the
/// RAW root, the kind, and the event path re-rooted at the raw root —
/// downstream (DB rows, watermarks, scan diffing) keys on raw paths, so
/// only the MATCH sees canonical forms. Without symlinks the path comes
/// back byte-identical.
fn resolve_event_path(
    path: &Path,
    roots: &[(PathBuf, WatchKind)],
) -> Option<(PathBuf, WatchKind, PathBuf)> {
    let raws: Vec<PathBuf> = roots.iter().map(|(p, _)| p.clone()).collect();
    if let Some(hit) = watch_root_for_path(path, &raws) {
        let (raw, kind) = roots.iter().find(|(p, _)| p == &hit)?;
        return Some((raw.clone(), *kind, path.to_path_buf()));
    }
    let canon = canonical_event_path(path);
    let canons: Vec<PathBuf> = roots.iter().map(|(p, _)| canonical_root(p)).collect();
    let hit = watch_root_for_path(&canon, &canons)?;
    let idx = canons.iter().position(|p| p == &hit)?;
    let (raw, kind) = roots.get(idx)?;
    let rel = canon.strip_prefix(&hit).ok()?;
    Some((raw.clone(), *kind, raw.join(rel)))
}

/// Canonicalize a path for root matching. Falls back to the raw path when
/// it no longer exists — a deleted file has nothing to resolve, and its
/// parent chain still matches.
fn canonical_event_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn canonical_root(root: &Path) -> PathBuf {
    std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

/// Read current branch from .git/HEAD file.
pub fn read_git_head(head_path: &str) -> Option<String> {
    let content = std::fs::read_to_string(head_path).ok()?;
    sensei_indexer::scan_logic::branch_from_head(&content)
}

// ── Tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn make_queue() -> Arc<TaskQueue> {
        Arc::new(TaskQueue::new())
    }

    fn make_watcher() -> RootWatcher {
        RootWatcher::new(make_queue())
    }

    // ── new ───────────────────────────────────────────────────────────

    #[test]
    fn new_creates_empty_watcher_with_stopped_status() {
        let watcher = make_watcher();
        assert_eq!(*watcher.status(), WatcherStatus::Stopped("no roots".into()));
        assert!(watcher.roots().is_empty());
    }

    // ── register ──────────────────────────────────────────────────────

    #[test]
    fn register_adds_root_to_map() {
        let mut watcher = make_watcher();
        watcher.register(PathBuf::from("/tmp/workspace"), vec![]);
        assert_eq!(watcher.roots().len(), 1);
        assert!(watcher.roots().contains_key(&PathBuf::from("/tmp/workspace")));
    }

    #[test]
    fn register_stores_exclusions() {
        let mut watcher = make_watcher();
        watcher
            .register(PathBuf::from("/tmp/workspace"), vec!["node_modules".into(), "dist".into()]);
        let root = &watcher.roots()[&PathBuf::from("/tmp/workspace")];
        assert_eq!(root.excluded, vec!["node_modules", "dist"]);
    }

    #[test]
    fn register_same_root_twice_updates_exclusions() {
        let mut watcher = make_watcher();
        watcher.register(PathBuf::from("/tmp/workspace"), vec!["old".into()]);
        watcher.register(PathBuf::from("/tmp/workspace"), vec!["new".into()]);
        assert_eq!(watcher.roots().len(), 1);
        assert_eq!(watcher.roots()[&PathBuf::from("/tmp/workspace")].excluded, vec!["new"]);
    }

    #[test]
    fn register_multiple_roots() {
        let mut watcher = make_watcher();
        watcher.register(PathBuf::from("/tmp/a"), vec![]);
        watcher.register(PathBuf::from("/tmp/b"), vec![]);
        assert_eq!(watcher.roots().len(), 2);
    }

    // ── unregister ────────────────────────────────────────────────────

    #[test]
    fn unregister_removes_root() {
        let mut watcher = make_watcher();
        watcher.register(PathBuf::from("/tmp/workspace"), vec![]);
        watcher.unregister(&PathBuf::from("/tmp/workspace"));
        assert!(watcher.roots().is_empty());
    }

    #[test]
    fn unregister_nonexistent_root_is_noop() {
        let mut watcher = make_watcher();
        watcher.register(PathBuf::from("/tmp/a"), vec![]);
        watcher.unregister(&PathBuf::from("/tmp/b"));
        assert_eq!(watcher.roots().len(), 1);
    }

    // ── status ────────────────────────────────────────────────────────

    #[test]
    fn status_is_stopped_after_new() {
        let watcher = make_watcher();
        assert_eq!(*watcher.status(), WatcherStatus::Stopped("no roots".into()));
    }

    // ── singleton ─────────────────────────────────────────────────────

    #[test]
    fn instance_returns_same_reference() {
        let q = make_queue();
        let a = RootWatcher::instance(q.clone()) as *const Mutex<RootWatcher>;
        let b = RootWatcher::instance(q) as *const Mutex<RootWatcher>;
        assert_eq!(a, b, "instance() must return the same singleton");
    }

    // ── classify_event ────────────────────────────────────────────────

    #[test]
    fn classify_create_event() {
        assert_eq!(
            RootWatcher::classify_event(&EventKind::Create(notify::event::CreateKind::File)),
            ChangeKind::Create,
        );
    }

    #[test]
    fn classify_modify_event() {
        assert_eq!(
            RootWatcher::classify_event(&EventKind::Modify(notify::event::ModifyKind::Data(
                notify::event::DataChange::Content
            ))),
            ChangeKind::Modify,
        );
    }

    #[test]
    fn classify_remove_event() {
        assert_eq!(
            RootWatcher::classify_event(&EventKind::Remove(notify::event::RemoveKind::File)),
            ChangeKind::Delete,
        );
    }

    // ── is_change_event ───────────────────────────────────────────────
    //
    // On Linux (inotify) `notify` reports READS: IN_OPEN / IN_CLOSE_NOWRITE /
    // IN_ACCESS arrive as `Access(_)`, and an atime bump as
    // `Modify(Metadata(_))`. Treating them as changes made the watcher react to
    // its own work: logging a branch switch reads `.git/HEAD`, which fired
    // another "branch switch" — ~40k reconciles/s and an 88 GB log.

    #[test]
    fn reads_are_not_changes() {
        use notify::event::{AccessKind, AccessMode};
        for kind in [
            EventKind::Access(AccessKind::Open(AccessMode::Any)),
            EventKind::Access(AccessKind::Close(AccessMode::Read)),
            EventKind::Access(AccessKind::Read),
            EventKind::Access(AccessKind::Any),
        ] {
            assert!(!RootWatcher::is_change_event(&kind), "{kind:?} is a read, not a change");
        }
    }

    #[test]
    fn metadata_only_updates_are_not_changes() {
        use notify::event::{MetadataKind, ModifyKind};
        for kind in [
            EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime)),
            EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)),
        ] {
            assert!(!RootWatcher::is_change_event(&kind), "{kind:?} changes no content");
        }
    }

    #[test]
    fn writes_creates_renames_and_removes_are_changes() {
        use notify::event::{CreateKind, DataChange, ModifyKind, RemoveKind, RenameMode};
        for kind in [
            EventKind::Create(CreateKind::File),
            EventKind::Modify(ModifyKind::Data(DataChange::Content)),
            EventKind::Modify(ModifyKind::Any),
            // git rewrites HEAD as HEAD.lock → rename onto HEAD.
            EventKind::Modify(ModifyKind::Name(RenameMode::To)),
            EventKind::Remove(RemoveKind::File),
            // Close after WRITE means the content was just written.
            EventKind::Access(notify::event::AccessKind::Close(notify::event::AccessMode::Write)),
        ] {
            assert!(RootWatcher::is_change_event(&kind), "{kind:?} is a real change");
        }
    }

    #[test]
    fn reading_git_head_does_not_trigger_a_branch_reconcile() {
        use notify::event::{AccessKind, AccessMode, DataChange, ModifyKind};
        let head = PathBuf::from("/workspace/.git/HEAD");
        let read = EventKind::Access(AccessKind::Close(AccessMode::Read));
        assert!(!RootWatcher::triggers_branch_reconcile(&read, &head));
        let checkout = EventKind::Modify(ModifyKind::Data(DataChange::Content));
        assert!(RootWatcher::triggers_branch_reconcile(&checkout, &head));
    }

    // ── should_watch_path ─────────────────────────────────────────────

    #[test]
    fn should_watch_rust_file() {
        assert!(RootWatcher::should_watch_path(&PathBuf::from("/workspace/src/main.rs"), &[]));
    }

    #[test]
    fn should_watch_typescript_file() {
        assert!(RootWatcher::should_watch_path(&PathBuf::from("/workspace/src/app.tsx"), &[]));
    }

    #[test]
    fn should_watch_markdown_file() {
        assert!(RootWatcher::should_watch_path(&PathBuf::from("/workspace/docs/README.md"), &[]));
    }

    #[test]
    fn should_not_watch_image_file() {
        assert!(!RootWatcher::should_watch_path(&PathBuf::from("/workspace/logo.png"), &[]));
    }

    #[test]
    fn should_not_watch_node_modules() {
        assert!(!RootWatcher::should_watch_path(
            &PathBuf::from("/workspace/node_modules/foo/index.js"),
            &[]
        ));
    }

    /// The watcher's built-in prune list IS the scanner's (#52): expanded
    /// build/output names are not watched either, so scanner and watcher
    /// cannot drift apart again.
    #[test]
    fn should_not_watch_expanded_build_dirs() {
        for p in [
            "/workspace/.next/app.js",
            "/workspace/.cache/x.rs",
            "/workspace/coverage/x.rs",
            "/workspace/bin/gen.rs",
            "/workspace/obj/gen.rs",
        ] {
            assert!(!RootWatcher::should_watch_path(&PathBuf::from(p), &[]), "{p}");
        }
    }

    /// Generic names under `src/` are source layout, not build output:
    /// Rust entry points (`src/bin/main.rs`) stay watched (#52 guard).
    #[test]
    fn should_watch_src_bin_entry_points() {
        assert!(RootWatcher::should_watch_path(
            &PathBuf::from("/workspace/src/bin/main.rs"),
            &[]
        ));
    }

    #[test]
    fn should_not_watch_custom_exclusion() {
        assert!(!RootWatcher::should_watch_path(
            &PathBuf::from("/workspace/vendor/lib.rs"),
            &["vendor".into()]
        ));
    }

    #[test]
    fn should_not_watch_absolute_prefix_exclusion() {
        // An absolute-path exclusion (starts with `/`) is a subtree prefix, not a
        // path segment — a file under it is ignored, a sibling sharing the prefix
        // string is not.
        let ex = vec!["/Users/x/Developer/Code".to_string()];
        assert!(!RootWatcher::should_watch_path(
            &PathBuf::from("/Users/x/Developer/Code/repo/lib.rs"),
            &ex
        ));
        assert!(RootWatcher::should_watch_path(
            &PathBuf::from("/Users/x/Developer/Coder/lib.rs"),
            &ex
        ));
    }

    // ── is_branch_switch ──────────────────────────────────────────────

    #[test]
    fn detects_git_head_as_branch_switch() {
        assert!(RootWatcher::is_branch_switch(&PathBuf::from("/workspace/.git/HEAD")));
    }

    /// A linked worktree's HEAD lives in the main repository's store. Its
    /// reflog (`logs/HEAD`) and `ORIG_HEAD` are not switches.
    #[test]
    fn a_worktree_head_is_a_branch_switch() {
        assert!(RootWatcher::is_branch_switch(&PathBuf::from(
            "/dev/sensei/.git/worktrees/wt/HEAD"
        )));
        assert!(!RootWatcher::is_branch_switch(&PathBuf::from(
            "/dev/sensei/.git/worktrees/wt/logs/HEAD"
        )));
        assert!(!RootWatcher::is_branch_switch(&PathBuf::from(
            "/dev/sensei/.git/worktrees/wt/ORIG_HEAD"
        )));
        assert!(!RootWatcher::is_branch_switch(&PathBuf::from("/dev/sensei/.git/logs/HEAD")));
    }

    #[test]
    fn non_git_file_is_not_branch_switch() {
        assert!(!RootWatcher::is_branch_switch(&PathBuf::from("/workspace/src/main.rs")));
    }

    // ── watcher_is_stalled (watchdog decision) ────────────────────────

    #[test]
    fn watcher_is_stalled_dead_thread_is_always_stalled() {
        // A dead thread is stalled regardless of how recent the last event was.
        assert!(watcher_is_stalled(1_000_000, 1_000_000, 900_000, false));
    }

    #[test]
    fn watcher_is_stalled_live_and_fresh_is_not_stalled() {
        let now = 1_000_000;
        assert!(!watcher_is_stalled(now - 10_000, now, 900_000, true));
    }

    #[test]
    fn watcher_is_stalled_live_but_quiet_past_threshold() {
        let now = 2_000_000;
        // Exactly at the threshold counts as stalled (>=), and beyond it too.
        assert!(watcher_is_stalled(now - 900_000, now, 900_000, true));
        assert!(watcher_is_stalled(now - 900_001, now, 900_000, true));
        // One ms under the threshold is still healthy.
        assert!(!watcher_is_stalled(now - 899_999, now, 900_000, true));
    }

    // ── enqueue_scanroot_reconcile dedup ─────────────────────────────

    /// Two repositories switching branches must BOTH get a reconcile.
    ///
    /// The guard used to be `has_pending_kind(ScanRoot)` — global. That was safe
    /// while every target was a whole watch root, but with per-repository targets
    /// it would let the first repository's queued scan silently swallow the
    /// second's. A dropped reconcile is invisible: the graph just keeps the old
    /// branch's folders.
    #[tokio::test]
    async fn reconcile_dedups_per_target_not_across_repos() {
        let q = std::sync::Arc::new(TaskQueue::new());
        let rt = tokio::runtime::Handle::current();
        let a = PathBuf::from("/dev/repo-a");
        let b = PathBuf::from("/dev/repo-b");

        enqueue_scanroot_reconcile(&rt, &q, vec![a.clone()]);
        enqueue_scanroot_reconcile(&rt, &q, vec![b.clone()]);
        // The enqueue is fire-and-forget onto the runtime; let both land.
        for _ in 0..50 {
            if q.has_pending_kind_path(TaskKind::ScanRoot, &b.to_string_lossy()).await {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        assert!(
            q.has_pending_kind_path(TaskKind::ScanRoot, &a.to_string_lossy()).await,
            "repo-a's reconcile is queued",
        );
        assert!(
            q.has_pending_kind_path(TaskKind::ScanRoot, &b.to_string_lossy()).await,
            "repo-b's reconcile is queued too — a global guard would have dropped it",
        );
    }

    /// The same target twice collapses, which is what the guard is for.
    #[tokio::test]
    async fn reconcile_dedups_the_same_target() {
        let q = std::sync::Arc::new(TaskQueue::new());
        let rt = tokio::runtime::Handle::current();
        let a = PathBuf::from("/dev/repo-dedup");

        enqueue_scanroot_reconcile(&rt, &q, vec![a.clone()]);
        for _ in 0..50 {
            if q.has_pending_kind_path(TaskKind::ScanRoot, &a.to_string_lossy()).await {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        enqueue_scanroot_reconcile(&rt, &q, vec![a.clone()]);
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;

        let queued = q
            .snapshot()
            .await
            .iter()
            .filter(|(kind, _, p)| {
                *kind == TaskKind::ScanRoot && p == &a.to_string_lossy().to_string()
            })
            .count();
        assert_eq!(queued, 1, "one reconcile per target, not one per event");
    }

    // ── branch_switch_reconcile_target ───────────────────────────────

    /// A branch switch must reconcile the REPOSITORY whose HEAD moved, not the
    /// watch root containing it.
    ///
    /// MEASURED: `/Users/dev/Developer` holds 67 repositories, so the previous
    /// behaviour turned one `git checkout` into a folder-discovery walk and a
    /// per-folder stat sweep across all 67. The per-FILE cost was never the
    /// problem — `process_git_folder`'s two-tier gate already skips an unchanged
    /// file without reading it, and its own comment names
    /// `branch-switch-to-same`. The problem was the scope.
    #[test]
    fn branch_switch_reconciles_the_repo_not_the_whole_root() {
        let roots = vec![PathBuf::from("/dev")];
        assert_eq!(
            branch_switch_reconcile_target(&PathBuf::from("/dev/sensei/.git/HEAD"), &roots),
            Some(PathBuf::from("/dev/sensei")),
            "the repo, not /dev — reconciling the root re-walks every sibling repository",
        );
    }

    /// FSEvents reports resolved paths: an event under a root registered
    /// through a symlink resolves to the RAW root with the RAW-rooted path —
    /// downstream keys on raw paths, so only the match sees canonical forms.
    #[cfg(unix)]
    #[test]
    fn resolve_event_path_tolerates_symlinked_roots() {
        let base = std::env::temp_dir().join(format!("sensei-symlink-{}", uuid::Uuid::new_v4()));
        let real = base.join("real");
        std::fs::create_dir_all(real.join("repo")).unwrap();
        std::os::unix::fs::symlink(&real, base.join("linked")).unwrap();
        let roots = vec![(base.join("linked"), WatchKind::Code)];
        // As FSEvents would deliver it: resolved.
        let event = real.join("repo/a.rs");
        std::fs::write(&event, "x").unwrap();
        let resolved = resolve_event_path(&event, &roots);
        assert_eq!(
            resolved,
            Some((base.join("linked"), WatchKind::Code, base.join("linked/repo/a.rs"),)),
            "raw root + raw-rooted path, matched through the symlink"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn resolve_event_path_returns_none_outside_every_root() {
        let roots = vec![(PathBuf::from("/_test/watch/r"), WatchKind::Code)];
        assert_eq!(resolve_event_path(&PathBuf::from("/elsewhere/x.rs"), &roots), None);
    }

    /// A worktree's HEAD write reconciles the WORKTREE, found through the
    /// `gitdir` file git keeps beside that HEAD — not the main checkout whose
    /// store holds it.
    ///
    /// Mutation that must break this test: drop the worktree shape — the
    /// switch is never seen and the worktree keeps the old branch's graph.
    #[test]
    fn a_worktree_head_reconciles_the_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let store = base.join("sensei/.git/worktrees/wt");
        std::fs::create_dir_all(&store).unwrap();
        let wt = base.join("lanes/wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(store.join("gitdir"), format!("{}\n", wt.join(".git").display())).unwrap();

        let roots = vec![base.clone()];
        assert_eq!(branch_switch_reconcile_target(&store.join("HEAD"), &roots), Some(wt.clone()));

        // A worktree outside every watch root pulls no scan in.
        let only_main = vec![base.join("sensei")];
        assert_eq!(branch_switch_reconcile_target(&store.join("HEAD"), &only_main), None);
    }

    #[test]
    fn branch_switch_target_handles_a_nested_repo() {
        let roots = vec![PathBuf::from("/dev")];
        assert_eq!(
            branch_switch_reconcile_target(&PathBuf::from("/dev/group/repo/.git/HEAD"), &roots),
            Some(PathBuf::from("/dev/group/repo")),
        );
    }

    /// A repository that IS its own watch root reconciles that root — there is no
    /// narrower scope available, and returning None would drop the reconcile.
    #[test]
    fn branch_switch_target_allows_the_repo_to_be_the_root() {
        let roots = vec![PathBuf::from("/dev/sensei")];
        assert_eq!(
            branch_switch_reconcile_target(&PathBuf::from("/dev/sensei/.git/HEAD"), &roots),
            Some(PathBuf::from("/dev/sensei")),
        );
    }

    /// Outside every root there is nothing to reconcile. Fail closed on scope:
    /// a repository nobody asked us to watch must not pull a scan in.
    #[test]
    fn branch_switch_target_is_none_outside_every_root() {
        let roots = vec![PathBuf::from("/dev")];
        assert_eq!(
            branch_switch_reconcile_target(&PathBuf::from("/elsewhere/repo/.git/HEAD"), &roots),
            None,
        );
    }

    /// Defensive: only a `.git/HEAD` shape yields a target. `is_branch_switch`
    /// gates the caller today, but a helper that silently reconciled the
    /// grandparent of ANY path would be a trap for the next caller.
    #[test]
    fn branch_switch_target_is_none_for_a_non_head_path() {
        let roots = vec![PathBuf::from("/dev")];
        assert_eq!(
            branch_switch_reconcile_target(&PathBuf::from("/dev/sensei/src/main.rs"), &roots),
            None,
        );
        assert_eq!(
            branch_switch_reconcile_target(&PathBuf::from("/dev/sensei/HEAD"), &roots),
            None,
            "HEAD not under .git is not a branch switch",
        );
    }

    // ── watch_root_for_path ───────────────────────────────────────────

    #[test]
    fn watch_root_for_path_matches_containing_root() {
        let roots = vec![PathBuf::from("/a/workspace")];
        assert_eq!(
            watch_root_for_path(&PathBuf::from("/a/workspace/src/main.rs"), &roots),
            Some(PathBuf::from("/a/workspace")),
        );
    }

    #[test]
    fn watch_root_for_path_none_when_outside() {
        let roots = vec![PathBuf::from("/a/workspace")];
        assert_eq!(watch_root_for_path(&PathBuf::from("/b/other/x.rs"), &roots), None);
    }

    #[test]
    fn watch_root_for_path_is_component_wise_not_string_prefix() {
        // /a/workspace must NOT match /a/workspaceX (the classic string-prefix bug).
        let roots = vec![PathBuf::from("/a/workspace")];
        assert_eq!(watch_root_for_path(&PathBuf::from("/a/workspaceX/f.rs"), &roots), None);
    }

    #[test]
    fn watch_root_for_path_picks_longest_prefix_for_nested_roots() {
        let roots = vec![PathBuf::from("/a"), PathBuf::from("/a/nested")];
        assert_eq!(
            watch_root_for_path(&PathBuf::from("/a/nested/src/x.rs"), &roots),
            Some(PathBuf::from("/a/nested")),
        );
    }

    #[test]
    fn watch_root_for_path_maps_git_head_to_its_root() {
        // The branch-switch path: .git/HEAD resolves to the repo's watch root.
        let roots = vec![PathBuf::from("/a/repo")];
        assert_eq!(
            watch_root_for_path(&PathBuf::from("/a/repo/.git/HEAD"), &roots),
            Some(PathBuf::from("/a/repo")),
        );
    }

    // ── rescan_reconcile_roots (FSEvents overflow) ────────────────────

    #[test]
    fn rescan_empty_paths_reconciles_all_roots() {
        let roots = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        assert_eq!(rescan_reconcile_roots(&[], &roots), roots);
    }

    #[test]
    fn rescan_targets_only_affected_root_and_dedupes() {
        let roots = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        let paths = vec![
            PathBuf::from("/a/one.rs"),
            PathBuf::from("/a/two.rs"), // same root → deduped
        ];
        assert_eq!(rescan_reconcile_roots(&paths, &roots), vec![PathBuf::from("/a")]);
    }

    #[test]
    fn rescan_path_outside_all_roots_falls_back_to_all() {
        let roots = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        let paths = vec![PathBuf::from("/z/orphan.rs")];
        assert_eq!(rescan_reconcile_roots(&paths, &roots), roots);
    }

    #[test]
    fn need_rescan_detects_the_flag() {
        // Guards our reliance on notify's Rescan flag: a flagged event reports
        // need_rescan(), a plain one does not.
        use notify::event::Flag;
        let rescan = Event::new(EventKind::Any).set_flag(Flag::Rescan);
        assert!(rescan.need_rescan());
        let plain = Event::new(EventKind::Modify(notify::event::ModifyKind::Any));
        assert!(!plain.need_rescan());
    }

    // ── WatcherHealth ─────────────────────────────────────────────────

    #[test]
    fn watcher_health_lifecycle() {
        let h = WatcherHealth::new();
        // Fresh: not alive, not healthy, stream assumed ok.
        assert!(!h.thread_alive());
        assert!(!h.healthy());
        assert!(h.stream_healthy());
        assert_eq!(h.last_event_at_ms(), 0);

        // Thread comes up → alive + healthy, clock reset, roots recorded.
        h.on_thread_start(1_000, 3);
        assert!(h.thread_alive());
        assert!(h.healthy());
        assert_eq!(h.roots_watched(), 3);
        assert_eq!(h.last_event_at_ms(), 1_000);

        // Heartbeat advances the clock.
        h.touch(5_000);
        assert_eq!(h.last_event_at_ms(), 5_000);

        // A stream error degrades the stream (but doesn't touch liveness).
        h.mark_stream_error();
        assert!(!h.stream_healthy());
        assert!(h.thread_alive());

        // Exit flips alive + healthy false.
        h.on_thread_exit();
        assert!(!h.thread_alive());
        assert!(!h.healthy());
    }

    // ── read_git_head ─────────────────────────────────────────────────

    #[test]
    fn read_git_head_valid_branch() {
        let dir = tempfile::tempdir().unwrap();
        let head = dir.path().join("HEAD");
        std::fs::write(&head, "ref: refs/heads/main\n").unwrap();
        assert_eq!(read_git_head(head.to_str().unwrap()), Some("main".to_string()));
    }

    #[test]
    fn read_git_head_detached() {
        let dir = tempfile::tempdir().unwrap();
        let head = dir.path().join("HEAD");
        std::fs::write(&head, "abc123def456\n").unwrap();
        assert_eq!(read_git_head(head.to_str().unwrap()), None);
    }

    #[test]
    fn read_git_head_missing_file() {
        assert_eq!(read_git_head("/nonexistent/path/HEAD"), None);
    }

    // ── process_batch ─────────────────────────────────────────────────

    /// A batch resolves against the watcher's OWN roots, with no database.
    ///
    /// This is #216. `process_batch` used to take an `Option<&PgStore>` and ask
    /// it for `list_watch_roots()`, dropping the whole batch when the store was
    /// absent — and the store was absent on every fresh install, deterministically:
    /// `spawn_root_watchers` returns before its `set_store` when no live root
    /// exists (`api/server.rs`), and the three other register/start paths never
    /// set it at all. Worse, `start()` CLONES the store into the thread, so a
    /// later `set_store` could never reach a running watcher.
    ///
    /// The database was never needed. The only thing it supplied was the list of
    /// root paths — which the watch thread already owns, because it is watching
    /// them. Taking `roots` directly deletes both drop paths (the absent store
    /// AND a failing `list_watch_roots`) and a DB round-trip per debounce window.
    ///
    /// Mutation that must break this test: make `process_batch` take the roots
    /// from anywhere other than its argument, or restore the early return.
    #[tokio::test]
    async fn a_batch_resolves_against_the_watchers_own_roots_without_a_database() {
        let q = TaskQueue::new();
        let root = PathBuf::from("/_test/watch/no-db-root");

        let mut changes = HashMap::new();
        changes.insert(root.join("repo/src/a.rs"), ChangeKind::Modify);

        // No PgStore anywhere in this test — that is the point.
        let roots = [(root.clone(), WatchKind::Code)];
        RootWatcher::process_batch(changes, &q, &roots).await;

        let snap = q.snapshot().await;
        assert_eq!(snap.len(), 1, "the batch must survive without a database; got {snap:?}");
        assert_eq!(snap[0].0, TaskKind::ScanRoot);
    }

    /// A changed transcript ingests incrementally: one narrowed `IngestCapture`
    /// per changed file under a transcript root — never a scoped repo scan,
    /// which would walk code for a transcript change.
    #[tokio::test]
    async fn a_transcript_change_enqueues_a_narrowed_ingest() {
        let q = TaskQueue::new();
        let root = PathBuf::from("/_test/watch/tx-home/.claude/projects");
        let roots = [(
            root.clone(),
            WatchKind::Transcript {
                source: "claude_code",
                granularity: TranscriptGranularity::PerFile,
            },
        )];

        let mut changes = HashMap::new();
        changes.insert(root.join("proj/sess.jsonl"), ChangeKind::Modify);
        changes.insert(root.join("proj/gone.jsonl"), ChangeKind::Delete);

        RootWatcher::process_batch(changes, &q, &roots).await;

        let snap = q.snapshot().await;
        assert_eq!(snap.len(), 2, "one ingest per changed file; got {snap:?}");
        assert!(snap.iter().all(|(k, _, _)| *k == TaskKind::IngestCapture));
    }

    /// A changed transcript database re-runs the cursor-guarded sweep: db
    /// changes name no unit, so per-file tasks cannot address them.
    #[tokio::test]
    async fn a_transcript_db_change_enqueues_one_backfill() {
        let q = TaskQueue::new();
        let root = PathBuf::from("/_test/watch/tx-home/.local/share/opencode/opencode.db");
        let roots = [(
            root.clone(),
            WatchKind::Transcript {
                source: "opencode",
                granularity: TranscriptGranularity::WholeDb,
            },
        )];

        let mut changes = HashMap::new();
        changes.insert(root.clone(), ChangeKind::Modify);

        RootWatcher::process_batch(changes, &q, &roots).await;

        let snap = q.snapshot().await;
        assert_eq!(snap.len(), 1, "one backfill per batch; got {snap:?}");
        assert_eq!(snap[0].0, TaskKind::IngestCaptures);
    }

    /// A path under no watched root is still dropped — the grouping is what
    /// decides, and it must not become "enqueue everything" once the database
    /// stops gating it.
    #[tokio::test]
    async fn a_change_outside_every_watched_root_enqueues_nothing() {
        let q = TaskQueue::new();
        let root = PathBuf::from("/_test/watch/scoped-root");

        let mut changes = HashMap::new();
        changes.insert(PathBuf::from("/_test/watch/somewhere-else/x.rs"), ChangeKind::Modify);

        let roots = [(root.clone(), WatchKind::Code)];
        RootWatcher::process_batch(changes, &q, &roots).await;

        assert!(q.snapshot().await.is_empty(), "a path under no root must enqueue nothing");
    }

    /// Seed a `git` repo folder in the DB so `repo_root_for_path` resolves a
    /// change under it. Returns `(pg, repo_abs_path, root_id)`.
    async fn seed_watch_repo() -> (PgStore, String, uuid::Uuid) {
        let pg = PgStore::connect_test().await.unwrap();
        let uniq = uuid::Uuid::new_v4();
        let root = format!("/_test/watch/{uniq}");
        let repo = format!("{root}/repo");
        let root_id = pg.add_watch_root(&root, "wt", &serde_json::json!([])).await.unwrap();
        pg.upsert_repo_kind(&root_id, "git", "repo", &repo).await.unwrap();
        (pg, repo, root_id)
    }

    /// The batch becomes ONE scoped `ScanRoot` per watch root — and nothing
    /// else. The watcher no longer resolves repositories, filters gitignored
    /// paths or fans out per-file tasks; the scan flow does all of it, and
    /// doing it in two places is how the two came to disagree.
    #[tokio::test]
    async fn process_batch_enqueues_one_scoped_scan_per_watch_root() {
        let (pg, repo, root_id) = seed_watch_repo().await;
        let q = TaskQueue::new();

        let mut changes = HashMap::new();
        changes.insert(PathBuf::from(format!("{repo}/src/a.rs")), ChangeKind::Modify);
        changes.insert(PathBuf::from(format!("{repo}/src/b.rs")), ChangeKind::Create);
        changes.insert(PathBuf::from(format!("{repo}/src/gone.rs")), ChangeKind::Delete);

        // The watch root is `repo`'s parent — the thread's own root list, which
        // is what the watcher now resolves against instead of the database.
        let root = PathBuf::from(&repo).parent().unwrap().to_path_buf();
        let roots = [(root.clone(), WatchKind::Code)];
        RootWatcher::process_batch(changes, &q, &roots).await;

        let snap = q.snapshot().await;
        assert_eq!(snap.len(), 1, "one scan for one root, got {snap:?}");
        assert_eq!(snap[0].0, TaskKind::ScanRoot);

        cleanup_watch_repo(&pg, &root_id).await;
    }

    /// A DELETE is carried separately from a change, because it is the only
    /// removal a non-exhaustive scan may act on: absence from a shortlist
    /// proves nothing, but an observed delete is something that happened.
    #[tokio::test]
    async fn process_batch_carries_deletes_apart_from_changes() {
        let (pg, repo, root_id) = seed_watch_repo().await;
        let q = TaskQueue::new();

        let mut changes = HashMap::new();
        changes.insert(PathBuf::from(format!("{repo}/keep.rs")), ChangeKind::Modify);
        changes.insert(PathBuf::from(format!("{repo}/gone.rs")), ChangeKind::Delete);

        // The watch root is `repo`'s parent — the thread's own root list, which
        // is what the watcher now resolves against instead of the database.
        let root = PathBuf::from(&repo).parent().unwrap().to_path_buf();
        let roots = [(root.clone(), WatchKind::Code)];
        RootWatcher::process_batch(changes, &q, &roots).await;

        let task = q.next_task().await;
        match &task.scope {
            crate::tasks::Scope::Events { changed, deleted } => {
                assert_eq!(changed.len(), 1, "one change: {changed:?}");
                assert!(changed[0].ends_with("keep.rs"));
                assert_eq!(deleted.len(), 1, "one delete: {deleted:?}");
                assert!(deleted[0].ends_with("gone.rs"));
            }
            other => panic!("a watcher batch must be an Events scope, got {other:?}"),
        }
        assert!(task.live, "a watcher batch is work for files changing now");

        cleanup_watch_repo(&pg, &root_id).await;
    }

    /// A watcher batch is never `Full` — that bit is what lets the repo and
    /// file diffs read absence as deletion, and a shortlist has not earned it.
    #[tokio::test]
    async fn a_watcher_batch_is_never_exhaustive() {
        let (pg, repo, root_id) = seed_watch_repo().await;
        let q = TaskQueue::new();

        let mut changes = HashMap::new();
        changes.insert(PathBuf::from(format!("{repo}/a.rs")), ChangeKind::Modify);
        // The watch root is `repo`'s parent — the thread's own root list, which
        // is what the watcher now resolves against instead of the database.
        let root = PathBuf::from(&repo).parent().unwrap().to_path_buf();
        let roots = [(root.clone(), WatchKind::Code)];
        RootWatcher::process_batch(changes, &q, &roots).await;

        let task = q.next_task().await;
        assert!(!task.scope.is_exhaustive(), "a batch must not license absence-as-deletion");

        cleanup_watch_repo(&pg, &root_id).await;
    }

    /// A path under no watch root is dropped — nobody asked us to watch it.
    #[tokio::test]
    async fn process_batch_drops_paths_under_no_watch_root() {
        let (pg, repo, root_id) = seed_watch_repo().await;
        let q = TaskQueue::new();

        let mut changes = HashMap::new();
        changes.insert(PathBuf::from("/somewhere/else/x.rs"), ChangeKind::Modify);
        // The watch root is `repo`'s parent — the thread's own root list, which
        // is what the watcher now resolves against instead of the database.
        let root = PathBuf::from(&repo).parent().unwrap().to_path_buf();
        let roots = [(root.clone(), WatchKind::Code)];
        RootWatcher::process_batch(changes, &q, &roots).await;

        assert_eq!(q.status().await.pending, 0, "nothing outside a watch root is scanned");

        cleanup_watch_repo(&pg, &root_id).await;
    }

    async fn cleanup_watch_repo(pg: &PgStore, root_id: &uuid::Uuid) {
        let pool = pg.pool();
        sqlx_core::query::query("DELETE FROM sensei.folders WHERE root_id=$1")
            .bind(root_id)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM sensei.folders_to_watch WHERE id=$1")
            .bind(root_id)
            .execute(pool)
            .await
            .ok();
    }

    // ── start/stop lifecycle ──────────────────────────────────────────

    #[tokio::test]
    async fn start_with_no_roots_stays_stopped() {
        let mut watcher = make_watcher();
        let result = watcher.start();
        assert!(result.is_ok());
        assert_eq!(*watcher.status(), WatcherStatus::Stopped("no roots".into()));
    }

    #[tokio::test]
    async fn start_with_roots_becomes_watching() {
        let tmp = tempfile::tempdir().unwrap();
        let mut watcher = make_watcher();
        watcher.register(tmp.path().to_path_buf(), vec![]);
        watcher.start().unwrap();
        assert_eq!(*watcher.status(), WatcherStatus::Watching);
        watcher.stop();
    }

    #[tokio::test]
    async fn stop_sets_status_to_stopped() {
        let tmp = tempfile::tempdir().unwrap();
        let mut watcher = make_watcher();
        watcher.register(tmp.path().to_path_buf(), vec![]);
        watcher.start().unwrap();
        watcher.stop();
        assert_eq!(*watcher.status(), WatcherStatus::Stopped("manual".into()));
    }

    #[tokio::test]
    async fn stop_on_stopped_watcher_is_noop() {
        let mut watcher = make_watcher();
        watcher.stop();
        assert_eq!(*watcher.status(), WatcherStatus::Stopped("no roots".into()));
    }

    #[tokio::test]
    async fn start_stop_start_works() {
        let tmp = tempfile::tempdir().unwrap();
        let mut watcher = make_watcher();
        watcher.register(tmp.path().to_path_buf(), vec![]);
        watcher.start().unwrap();
        assert_eq!(*watcher.status(), WatcherStatus::Watching);
        watcher.stop();
        assert_eq!(*watcher.status(), WatcherStatus::Stopped("manual".into()));
        watcher.start().unwrap();
        assert_eq!(*watcher.status(), WatcherStatus::Watching);
        watcher.stop();
    }

    // ── what a code read can learn from the watcher ─────────────────────────

    /// An edit sits in the debounce window before any task exists for it; a
    /// read must still see it as pending, and stop seeing it once handed on.
    ///
    /// Breaking mutation: forget every path on flush rather than the batch's —
    /// an edit landing during a flush would vanish from both lists.
    #[test]
    fn unflushed_paths_show_under_their_checkout_until_their_batch_is_handed_on() {
        let h = WatcherHealth::new();
        h.note_unflushed(Path::new("/w/lane/src/a.rs"));
        h.note_unflushed(Path::new("/w/lane/src/b.rs"));
        h.note_unflushed(Path::new("/w/other/c.rs"));
        assert_eq!(
            h.unflushed_under(Path::new("/w/lane")),
            ["/w/lane/src/a.rs", "/w/lane/src/b.rs"]
        );
        h.forget_unflushed([PathBuf::from("/w/lane/src/a.rs")].iter());
        assert_eq!(h.unflushed_under(Path::new("/w/lane")), ["/w/lane/src/b.rs"]);
        assert!(h.unflushed_under(Path::new("/w/lan")).is_empty(), "a sibling prefix is not under");
    }

    #[test]
    fn watch_state_of_a_checkout() {
        let mut w = make_watcher();
        w.register(PathBuf::from("/w"), vec![]);
        w.register_transcript(PathBuf::from("/t"), "claude", TranscriptGranularity::PerFile);
        assert_eq!(w.watch_state_of(Path::new("/w/lane")), WatchState::Stopped, "not started");
        assert_eq!(w.watch_state_of(Path::new("/t/x")), WatchState::Unwatched, "transcripts only");
        assert_eq!(w.watch_state_of(Path::new("/elsewhere")), WatchState::Unwatched);
        w.status = WatcherStatus::Watching;
        w.health.on_thread_start(1, 1);
        assert_eq!(w.watch_state_of(Path::new("/w/lane")), WatchState::Watching);
        w.health.on_thread_exit();
        assert_eq!(w.watch_state_of(Path::new("/w/lane")), WatchState::Stopped, "thread died");
    }

    /// The live thread records an edit as unflushed and hands it to the queue.
    #[tokio::test]
    async fn a_live_edit_reaches_the_queue_and_leaves_the_unflushed_set() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let q = Arc::new(TaskQueue::new());
        let mut watcher = RootWatcher::new(q.clone());
        watcher.register(root.clone(), vec![]);
        watcher.start().unwrap();
        let file = root.join("lib.rs");
        let want = file.to_string_lossy().into_owned();
        let prefix = vec![root.to_string_lossy().into_owned()];
        let mut queued = false;
        // Re-touched each second: under a loaded suite the watch can arm after
        // a single early write, and that edit is then never observed.
        for i in 0..100 {
            if i % 10 == 0 {
                std::fs::write(&file, format!("fn a() {{}} // {i}")).unwrap();
            }
            if q.pending_index_paths(&prefix).await.contains(&want) {
                queued = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        watcher.stop();
        assert!(queued, "the edit reached the queue");
        assert!(watcher.health.unflushed_under(&root).is_empty(), "and left the unflushed set");
    }

    // ── overflow cooldown ───────────────────────────────────────────────────

    /// THE STORM PROPERTY: a burst of overflows is ONE reconcile, not N.
    ///
    /// Measured 2026-09-30: 226 `need_rescan` events in six minutes — a single
    /// `cargo build` writing into `target/` — drove 29 full structure passes over
    /// one repository. Each pass re-walked 2,343 files and re-opened the manifest
    /// gate, starving the parse queue it was meant to be helping.
    ///
    /// Mutation that must break this test: return `targets` unfiltered, or stamp
    /// the map without consulting it.
    #[test]
    fn a_burst_of_overflows_reconciles_a_root_once() {
        let root = PathBuf::from("/a/dev");
        let mut last = HashMap::new();
        let cooldown = super::OVERFLOW_RECONCILE_COOLDOWN_MS;

        let mut reconciles = 0;
        // 226 overflows arriving across six minutes, the measured shape.
        for i in 0..226 {
            let now = 1_000_000 + i * (360_000 / 226);
            reconciles +=
                super::targets_off_cooldown(vec![root.clone()], &mut last, now, cooldown).len();
        }
        assert_eq!(
            reconciles, 2,
            "a six-minute overflow burst must collapse to one reconcile per cooldown \
             period, not 226"
        );
    }

    /// The first overflow is never suppressed — the fast path has to stay fast.
    ///
    /// Mutation that must break this test: stamp the map before the lookup, so a
    /// first sighting reads as already-on-cooldown.
    #[test]
    fn the_first_overflow_for_a_root_always_passes() {
        let mut last = HashMap::new();
        let out = super::targets_off_cooldown(
            vec![PathBuf::from("/a/dev")],
            &mut last,
            1_000_000,
            300_000,
        );
        assert_eq!(out, vec![PathBuf::from("/a/dev")]);
    }

    /// Past the cooldown, a root reconciles again — this is a THROTTLE, never a
    /// mute. Dropped events must still converge.
    ///
    /// Mutation that must break this test: never refresh the stamp, so one
    /// reconcile permanently suppresses the root.
    #[test]
    fn a_root_reconciles_again_once_the_cooldown_elapses() {
        let root = PathBuf::from("/a/dev");
        let mut last = HashMap::new();
        assert_eq!(super::targets_off_cooldown(vec![root.clone()], &mut last, 0, 300_000).len(), 1);
        assert_eq!(
            super::targets_off_cooldown(vec![root.clone()], &mut last, 299_999, 300_000).len(),
            0,
            "one millisecond inside the window is still inside it"
        );
        assert_eq!(
            super::targets_off_cooldown(vec![root.clone()], &mut last, 300_000, 300_000).len(),
            1,
            "at the boundary the root is off cooldown"
        );
        assert_eq!(
            super::targets_off_cooldown(vec![root], &mut last, 900_000, 300_000).len(),
            1,
            "and it keeps converging on later bursts"
        );
    }

    /// The cooldown is PER ROOT. A busy root must not mute a quiet one — that
    /// would turn a throttle into dropped coverage for an unrelated tree.
    ///
    /// Mutation that must break this test: key the map on anything shared (a
    /// single timestamp, or the target count).
    #[test]
    fn one_roots_cooldown_does_not_suppress_another() {
        let (busy, quiet) = (PathBuf::from("/a/dev"), PathBuf::from("/a/work"));
        let mut last = HashMap::new();

        super::targets_off_cooldown(vec![busy.clone()], &mut last, 0, 300_000);
        let out = super::targets_off_cooldown(
            vec![busy.clone(), quiet.clone()],
            &mut last,
            1_000,
            300_000,
        );
        assert_eq!(out, vec![quiet], "the quiet root passes while the busy one rests");
    }

    /// The composed decision the watch loop makes, on the sharp case: a GLOBAL
    /// overflow carries no paths, so `rescan_reconcile_roots` widens it to every
    /// root. Without the throttle, one tree's build rescans every other tree on
    /// the machine, over and over.
    ///
    /// Mutation that must break this test: drop the `targets_off_cooldown` call
    /// from `overflow_reconcile_targets` and return the affected roots directly.
    #[test]
    fn a_global_overflow_widens_to_every_root_but_each_is_throttled() {
        let roots = vec![PathBuf::from("/a/dev"), PathBuf::from("/a/work")];
        let mut last = HashMap::new();
        let cooldown = super::OVERFLOW_RECONCILE_COOLDOWN_MS;

        // No paths ⇒ every root, and the first sighting must not be suppressed.
        let first = super::overflow_reconcile_targets(&[], &roots, &mut last, 0, cooldown);
        assert_eq!(first, roots, "a global overflow must reach every root the first time");

        // The burst that follows is the same signal repeated.
        for i in 1..50 {
            assert!(
                super::overflow_reconcile_targets(&[], &roots, &mut last, i * 1_000, cooldown)
                    .is_empty(),
                "overflow {i} of the same burst must not re-reconcile the whole machine"
            );
        }

        // A path-scoped overflow inside a resting root is still suppressed …
        assert!(
            super::overflow_reconcile_targets(
                &[PathBuf::from("/a/dev/sensei")],
                &roots,
                &mut last,
                60_000,
                cooldown,
            )
            .is_empty(),
            "a scoped overflow cannot bypass its own root's cooldown"
        );

        // … and once the window passes, convergence resumes.
        assert_eq!(
            super::overflow_reconcile_targets(&[], &roots, &mut last, cooldown, cooldown),
            roots,
            "the throttle is a delay, never a mute"
        );
    }
}
