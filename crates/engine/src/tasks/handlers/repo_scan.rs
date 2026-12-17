//! The manifest→files gate.
//!
//! Two handlers, and a barrier that is REUSED rather than rebuilt.
//!
//! ## Why a gate at all
//!
//! `index_file` cannot mint an fqn without knowing the file's PACKAGE, and the
//! package is named by a manifest. So every manifest in a repo must be read
//! before any of its files are parsed — otherwise a file indexed early gets no
//! placement and is dropped (`Skipped::Unplaced`), which is a visible gap that
//! only a full re-scan closes.
//!
//! ## Why there is no counter here
//!
//! [`crate::tasks::queue::TaskQueue`] already implements a general dependency
//! barrier: a task carries `depends_on`, `complete` and `fail` both drop the
//! dep and promote the task once the list empties, and a task whose deps are
//! ALREADY complete goes straight to pending. So the gate is one ordinary
//! blocked task:
//!
//! ```ignore
//! let ids = manifests.map(|m| queue.enqueue(Task::new(ProcessManifest, repo, m)));
//! queue.enqueue(Task::new(ProcessRepoFiles, repo, "").blocked_by(ids));
//! ```
//!
//! Writing a counter here would be a second implementation of that, and the
//! two would disagree the first time a manifest task failed. Both edge cases
//! are already covered by the queue's own tests: `failed_task_unblocks_dependents`
//! (a broken manifest cannot deadlock the gate) and `blocked_by(vec![])`
//! leaving the status `Pending` (a repo with NO manifests runs immediately).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::super::executor::TaskContext;
use super::super::{Task, TaskKind};

/// Enqueue one `ProcessManifest` per manifest, then the `ProcessRepoFiles` gate
/// blocked on all of them. Returns the gate's task id.
///
/// The ORDER matters and is not arbitrary: the manifests are enqueued first so
/// their ids exist to block on. Enqueueing the gate first and adding
/// dependencies afterwards is possible (`add_dependency`) but opens a window in
/// which the gate is runnable with no deps — and it would fan out over files
/// that have no placement yet.
///
pub async fn enqueue_manifest_gate(
    ctx: &TaskContext,
    repo_path: &str,
    manifests: &[String],
    force: bool,
    live: bool,
) -> u64 {
    let mut manifest_ids = Vec::with_capacity(manifests.len());
    for rel in manifests {
        manifest_ids.push(
            ctx.queue
                .enqueue(Task::new(TaskKind::ProcessManifest, repo_path, rel).live(live))
                .await,
        );
    }
    ctx.queue
        .enqueue({
            // FORCE RIDES THE CHAIN. The flag is set on the ScanRoot the user
            // asked for, and the gate that honours it is three tasks further
            // down — so every hop has to carry it or the override dies quietly
            // at the first one.
            let mut t =
                Task::new(TaskKind::ProcessRepoFiles, repo_path, "").blocked_by(manifest_ids);
            t.force = force;
            t.live = live;
            t
        })
        .await
}

/// Read ONE manifest, through the SINGLE per-manifest pass.
///
/// `task.folder_path` is the repo root; `task.path` is the manifest's path
/// relative to it.
///
/// Delegates to [`pipeline::apply_manifest`] rather than doing its own thing.
/// This handler previously read only the package NAME — the "underpowered
/// duplicate" `pipeline.rs` warns about by name — which left
/// `referenced_libraries`, `folder_dependency` and `folder_commands` with no
/// production writer at all once the old `ResolveLibs` enqueue was removed.
/// The adapter already knows the ecosystem, the dependencies, its own lockfile
/// formats and the named commands; taking `.name` and discarding the rest is
/// exactly what the adapter pattern exists to prevent.
pub async fn process_manifest(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    let repo_root = Path::new(&task.folder_path);
    let manifest_abs = repo_root.join(&task.path);

    let Some(name) = manifest_abs.file_name().and_then(|n| n.to_str()) else {
        return Ok(0);
    };
    // The adapter that CLAIMS this file decides the ecosystem — `accepts`
    // covers both fixed names and the extension-only ecosystems (.NET).
    let Some(adapter) =
        sensei_indexer::adapters::manifest::registered_adapters().iter().find(|a| a.accepts(name))
    else {
        tracing::debug!(manifest = %task.path, "process_manifest: no adapter claims it");
        return Ok(0);
    };

    let Some(repo) = ctx.pg().get_repo_by_path(&task.folder_path).await? else {
        // The structure write has not run, so there is nothing to hang facts
        // off. Erroring would retry this manifest for ever.
        tracing::warn!(repo = %task.folder_path, "process_manifest: repo folder row missing");
        return Ok(0);
    };
    let (Some(root_id), Some(repo_folder_id)) = (
        sensei_model::util::json_uuid(&repo["root_id"]),
        sensei_model::util::json_uuid(&repo["id"]),
    ) else {
        return Err(format!("process_manifest: repo row for {} has no ids", task.folder_path));
    };

    // Facts belong to the folder that HOLDS the manifest (D11).
    let dir_rel = Path::new(&task.path).parent().unwrap_or(Path::new(""));
    let dir_abs = repo_root.join(dir_rel);
    let folder_ids = ctx.pg().folder_ids_under(&task.folder_path).await?;
    let folder_id = folder_ids.get(&dir_abs).copied().unwrap_or(repo_folder_id);

    // Lockfile candidates, found through the SAME search every other walk uses.
    // `nearest_lockfile` then picks the one this adapter can actually read.
    let lock_names = sensei_indexer::adapters::manifest::all_lockfile_filenames()
        .iter()
        .map(|s| (*s).to_string())
        .collect::<Vec<_>>();
    let lockfiles: Vec<PathBuf> =
        sensei_indexer::search::search(&sensei_indexer::search::SearchSpec {
            root: repo_root,
            patterns: &lock_names,
            kinds: sensei_indexer::search::Kinds::Files,
            exclusions: &[],
            prunes: &sensei_indexer::repo::default_prunes(),
            gitignore: false,
            hidden: false,
        })?
        .found
        .iter()
        .map(|f| repo_root.join(&f.rel_path))
        .collect();

    let outcome = crate::tasks::code_index::pipeline::apply_manifest(
        ctx.pg(),
        crate::tasks::code_index::pipeline::ManifestJob {
            repo_root,
            manifest: &manifest_abs,
            ecosystem: adapter.ecosystem(),
            folder_id,
            folder_ids: &folder_ids,
            lockfiles: &lockfiles,
        },
    )
    .await;

    for e in &outcome.errors {
        tracing::warn!(manifest = %task.path, error = %e, "process_manifest");
    }

    // The manifest's DIRECTORY is the build unit — `folders.kind = 'module'`
    // already means exactly "a manifest-bearing build unit inside a repo". The
    // repo root's own manifest describes the repo folder, which already exists.
    if let Some(package) = &outcome.package
        && !dir_rel.as_os_str().is_empty()
    {
        ctx.pg()
            .upsert_subfolder(&sensei_store::pg_store::SubfolderRow {
                root_id: &root_id,
                kind: "module",
                name: package,
                path: &dir_rel.to_string_lossy(),
                abs_path: &dir_abs.to_string_lossy(),
                parent_id: Some(&repo_folder_id),
            })
            .await?;
    }

    tracing::info!(
        manifest = %task.path, package = ?outcome.package,
        local_deps = outcome.local_deps, external_deps = outcome.external_deps,
        commands = outcome.commands,
        "process_manifest: applied"
    );
    Ok(outcome.external_deps + outcome.local_deps + outcome.commands)
}

/// The gate. Fans out one `ProcessFile` per file still awaiting a parse.
///
/// Carries no work list — it reads the unparsed set back from `files`, which is
/// what makes a re-run idempotent (see
/// [`sensei_store::pg_store::PgStore::list_unparsed_files`]).
/// **COMPILE THE REPOSITORY'S PROJECTS** — every file's project, through its
/// language's compiler, once for the scan. The answers stay in the scan's
/// `CompilerSessions`, which the file tasks read. A project that fails to
/// compile is logged with its cause; its files say `engine_not_run`.
pub async fn compile_projects(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    let Some(repo) = ctx.pg().get_repo_by_path(&task.folder_path).await? else {
        return Ok(0);
    };
    let Some(folder_id) = sensei_model::util::json_uuid(&repo["id"]) else {
        return Err(format!("compile_projects: repo row for {} has no id", task.folder_path));
    };
    let repo_root = Path::new(&task.folder_path);
    let sessions =
        sensei_indexer::compiler_session::CompilerSessions::shared(&folder_id, repo_root)?;
    // Each package directory once, with the engine its files' language
    // declares; the session dedups packages that share one project.
    let mut packages: std::collections::BTreeMap<
        (&'static str, std::path::PathBuf),
        &'static dyn sensei_indexer::lang::compiler::CompilerEngine,
    > = std::collections::BTreeMap::new();
    for rel in ctx.pg().list_unparsed_files(&folder_id).await? {
        let abs = repo_root.join(&rel);
        let ext = abs.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let Some(adapter) = sensei_indexer::lang::adapter_for_ext(&ext) else { continue };
        let Some(engine) = adapter.compiler() else { continue };
        if let Some((dir, _)) = sensei_indexer::placement_on_disk::owning_manifest_on_disk(
            &abs,
            repo_root,
            adapter.language(),
        ) {
            packages.entry((engine.manifest(), dir)).or_insert(engine);
        }
    }
    let mut compiled = 0u32;
    let packages: Vec<_> = packages.into_iter().map(|((_, dir), engine)| (engine, dir)).collect();
    for (project, answer) in sessions.compile_packages(packages).await {
        match answer {
            Ok(_) => compiled += 1,
            Err(e) => tracing::warn!(project = %project.display(), error = %e,
                "compile_projects: not compiled — its files' calls will be engine_not_run"),
        }
    }
    Ok(compiled)
}

pub async fn process_repo_files(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    let Some(repo) = ctx.pg().get_repo_by_path(&task.folder_path).await? else {
        tracing::warn!(repo = %task.folder_path, "process_repo_files: repo folder row missing");
        return Ok(0);
    };
    let Some(folder_id) = sensei_model::util::json_uuid(&repo["id"]) else {
        return Err(format!("process_repo_files: repo row for {} has no id", task.folder_path));
    };

    // THE ONE INVALIDATION POINT for the repo-wide world. This gate runs once
    // per repo immediately before the file fan-out, so clearing here means every
    // file of this scan sees one world, built from the pass that finished. A
    // second invalidation site would let it change mid-scan and reintroduce the
    // order dependence R6 forbids.
    crate::tasks::code_index::pipeline::forget_world(&folder_id);
    // The compiler's answers are NOT cleared here: they are keyed by the state
    // of the sources they were compiled from (`CompilerSessions::project_for`),
    // so a gate that fires twice in one scan shares one compile.

    // A FORCED scan clears `parsed_at` first, so every file falls back into the
    // unparsed set below. Nothing is deleted — the writer upserts by path, so a
    // re-parse replaces what it finds.
    if task.force {
        let reopened = ctx.pg().mark_folder_unparsed(&folder_id).await?;
        tracing::info!(repo = %task.folder_path, reopened, "forced rescan: files reopened for parsing");
    }

    let files = ctx.pg().list_unparsed_files(&folder_id).await?;
    let mut file_ids: Vec<u64> = Vec::with_capacity(files.len());
    let mut enqueued = 0u32;

    // THE COMPILE, ahead of every file: each language with a compiler compiles
    // the repository's projects ONCE, in a task of its own, and the files read
    // its answers. See `TaskKind::CompileProjects` for why it is not done by the
    // first file to ask.
    //
    // ONE compile in flight per repository: a gate that fires again while one
    // is queued or running hangs its files on that one. Nothing to parse,
    // nothing to compile.
    let compile = if files.is_empty() {
        None
    } else {
        Some(
            ctx.queue
                .enqueue_covered(
                    Task::new(TaskKind::CompileProjects, &task.folder_path, "").live(task.live),
                )
                .await,
        )
    };
    for rel in &files {
        // ABSOLUTE. `files.file_path` is repo-RELATIVE, and `process_file`
        // reads `task.path` as an absolute path (`process.rs`: `let abs_path =
        // &task.path`). Handing it the relative form made `strip_prefix` fail,
        // `placement_on_disk` walk up from the DAEMON's cwd, and every file
        // return `Ok(0)` — "not indexed" reported as success, re-fanned for
        // ever because no fingerprint advanced. `Task::for_file` names the
        // contract: (kind, folder_ABS_path, file_ABS_path).
        let abs = Path::new(&task.folder_path).join(rel);
        // Single-writer: a concurrent scan must not fan out a second parse task
        // for the same file.
        // A `None` here is a DEDUP: a task for this exact file is already in
        // flight, so its own scan's barrier is already waiting on it. Adding
        // nothing is right — inventing an id would block this barrier on a task
        // that will never report to it.
        if let Some(id) = ctx
            .queue
            .enqueue_unique(
                Task::for_file(TaskKind::ProcessFile, &task.folder_path, &abs.to_string_lossy())
                    .live(task.live)
                    // A scan parses each file once, with its compile. A live
                    // edit does not wait for it: the parse asks for a current
                    // compile and goes provisional without one, queuing its
                    // own placement pass (add-two-phase-placement D1).
                    .blocked_by(if task.live { vec![] } else { compile.into_iter().collect() }),
            )
            .await
        {
            file_ids.push(id);
            enqueued += 1;
        }
    }

    // THE TERMINAL BARRIER, blocked on the FILE TASKS — the whole reason it is
    // enqueued here and not by the repo scan. `DetectCommunities` is the sole
    // writer of `folders.status = 'indexed'`, so releasing it before the files
    // are parsed marks the folder complete over a graph that does not exist.
    //
    // An empty `file_ids` (nothing to parse) leaves `blocked_by` empty, so both
    // tasks are Pending immediately — correct: there is no work to wait for.
    let embed = ctx
        .queue
        .enqueue(
            Task::new(TaskKind::EmbedNodes, &task.folder_path, "").blocked_by(file_ids.clone()),
        )
        .await;
    let mut barrier_deps = file_ids.clone();
    barrier_deps.push(embed);
    // A dbd design's detail goes onto the nodes its DDL files produce, so each
    // import waits on the file tasks — and the barrier waits on the imports.
    // An ORM's mapping is read off the walks too, so it waits on them the same way.
    if super::orm_schema::has_dotnet_project(Path::new(&task.folder_path))? {
        barrier_deps.push(
            ctx.queue
                .enqueue(
                    Task::new(TaskKind::DeriveOrmSchema, &task.folder_path, "")
                        .blocked_by(file_ids.clone()),
                )
                .await,
        );
    }
    for design in super::dbd_schema::designs_under(Path::new(&task.folder_path))? {
        barrier_deps.push(
            ctx.queue
                .enqueue(
                    Task::new(TaskKind::ImportDbdSchema, &task.folder_path, &design)
                        .blocked_by(file_ids.clone()),
                )
                .await,
        );
    }
    ctx.queue
        .enqueue(
            Task::new(TaskKind::DetectCommunities, &task.folder_path, "").blocked_by(barrier_deps),
        )
        .await;
    tracing::info!(
        repo = %task.folder_path,
        unparsed = files.len(),
        enqueued,
        "process_repo_files: manifest gate opened, files fanned out"
    );
    Ok(enqueued)
}

#[cfg(test)]
mod tests {
    use super::super::super::queue::TaskQueue;
    use super::super::super::{Task, TaskKind};
    use crate::tasks::test_support::make_ctx;

    /// The gate stays shut until EVERY manifest has finished, then opens.
    ///
    /// Driven through the real `TaskQueue` on purpose: the whole point is that
    /// this handler owns no ordering logic, so a test that counted manifests
    /// itself would prove something no production code does.
    #[tokio::test]
    async fn the_gate_opens_only_after_every_manifest_completes() {
        let q = TaskQueue::new();
        let m1 = q.enqueue(Task::new(TaskKind::ProcessManifest, "repo", "Cargo.toml")).await;
        let m2 = q.enqueue(Task::new(TaskKind::ProcessManifest, "repo", "app/package.json")).await;
        let gate = q
            .enqueue(Task::new(TaskKind::ProcessRepoFiles, "repo", "").blocked_by(vec![m1, m2]))
            .await;

        assert_eq!(q.status().await.blocked, 1, "the gate starts shut");

        let t = q.next_task().await;
        q.complete(t.id).await;
        assert_eq!(q.status().await.blocked, 1, "one manifest left — still shut");

        let t = q.next_task().await;
        q.complete(t.id).await;
        assert_eq!(q.status().await.blocked, 0, "the last manifest opens it");

        assert_eq!(q.next_task().await.id, gate);
    }

    /// `enqueue_manifest_gate` ITSELF blocks the gate — the property the
    /// module exists for.
    ///
    /// The sibling tests hand-build `blocked_by(vec![m1, m2])` and so prove the
    /// QUEUE's barrier, which is the queue's own responsibility. Mutating
    /// `enqueue_manifest_gate` to `blocked_by(vec![])` left every one of them
    /// green. This one calls the production function.
    #[tokio::test]
    async fn enqueue_manifest_gate_blocks_the_gate_on_its_manifests() {
        let ctx = make_ctx().await;
        let manifests = vec!["Cargo.toml".to_string(), "app/package.json".to_string()];

        let gate = super::enqueue_manifest_gate(&ctx, "/repo", &manifests, false, false).await;

        let status = ctx.queue.status().await;
        assert_eq!(status.blocked, 1, "the gate must be BLOCKED on its manifests");
        assert_eq!(status.pending, 2, "both manifest tasks are runnable");

        // Drain the manifests; only then may the gate run.
        for _ in 0..2 {
            let t = ctx.queue.next_task().await;
            assert_eq!(t.kind, TaskKind::ProcessManifest);
            ctx.queue.complete(t.id).await;
        }
        assert_eq!(ctx.queue.status().await.blocked, 0);
        assert_eq!(ctx.queue.next_task().await.id, gate);
    }

    /// A repo with NO manifests must index immediately, not hang forever.
    ///
    /// `blocked_by(vec![])` leaves the status `Pending`, so this falls out of
    /// the queue's own semantics — but a repo with no `Cargo.toml` or
    /// `package.json` is the common case, and a gate that deadlocked on it
    /// would stall every file in the repo silently.
    #[tokio::test]
    async fn a_repo_with_no_manifests_opens_the_gate_at_once() {
        let q = TaskQueue::new();
        let gate =
            q.enqueue(Task::new(TaskKind::ProcessRepoFiles, "repo", "").blocked_by(vec![])).await;

        let status = q.status().await;
        assert_eq!(status.blocked, 0, "nothing to wait for");
        assert_eq!(status.pending, 1);
        assert_eq!(q.next_task().await.id, gate);
    }

    /// A manifest that FAILS still opens the gate.
    ///
    /// Fail-open here is deliberate and is the lesser harm: files whose
    /// placement came from the broken manifest are skipped as unplaced — a
    /// visible gap — whereas holding the gate shut strands every OTHER file in
    /// the repo behind one bad `Cargo.toml`, with nothing counting them.
    #[tokio::test]
    async fn a_failed_manifest_does_not_deadlock_the_gate() {
        let q = TaskQueue::new();
        let m = q.enqueue(Task::new(TaskKind::ProcessManifest, "repo", "Cargo.toml")).await;
        let gate =
            q.enqueue(Task::new(TaskKind::ProcessRepoFiles, "repo", "").blocked_by(vec![m])).await;

        let t = q.next_task().await;
        q.fail(t.id, "malformed toml".to_string()).await;

        assert_eq!(q.status().await.blocked, 0, "a failed manifest must not strand the repo");
        assert_eq!(q.next_task().await.id, gate);
    }
}

// ── The repo pass ────────────────────────────────────────────────────────
//
// Every step below is a call. The parts were built and tested separately —
// `repo::scan` walks and classifies, `repo::folder_tree` orders the folder
// rows, `apply_manifest` is the manifest pass, the queue owns the gate — so
// this is the sequence and nothing else. The function it replaces had grown to
// 776 lines by inlining all of them.

/// The watch root's exclusions for this repo, or none when it sits under no
/// registered root. Fails closed: a DB error propagates rather than reading as
/// "no exclusions", which would index exactly what the user excluded.
async fn exclusions_for(ctx: &TaskContext, repo_path: &str) -> Result<Vec<String>, String> {
    match ctx.pg().enclosing_watch_root(repo_path).await? {
        Some((_, watch_root)) => ctx.pg().root_exclusion_prefixes(&watch_root).await,
        None => Ok(Vec::new()),
    }
}

/// Write the folder rows, parents first, and return their ids by relative path.
///
/// `tree` is already ordered parents-before-children, so the parent's id is
/// always in the map by the time a child needs it. A child whose parent is
/// missing is SKIPPED rather than reparented to the repo root: a folder hung
/// off the wrong parent is worse than one absent, because nothing downstream
/// can tell it is wrong.
async fn write_folder_tree(
    ctx: &TaskContext,
    root_id: &uuid::Uuid,
    repo_folder_id: uuid::Uuid,
    repo_abs: &Path,
    tree: &[sensei_indexer::repo::PlannedFolder],
) -> BTreeMap<PathBuf, uuid::Uuid> {
    let mut ids: BTreeMap<PathBuf, uuid::Uuid> = BTreeMap::new();
    // The repo root's row already exists — it IS the repo folder.
    ids.insert(PathBuf::new(), repo_folder_id);

    for f in tree {
        if f.rel_path.as_os_str().is_empty() {
            continue;
        }
        let Some(parent) = f.parent.as_ref().and_then(|p| ids.get(p)).copied() else {
            tracing::warn!(folder = %f.rel_path.display(), "repo scan: parent row missing — folder skipped");
            continue;
        };
        let name =
            f.rel_path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let abs = repo_abs.join(&f.rel_path);
        match ctx
            .pg()
            .upsert_subfolder(&sensei_store::pg_store::SubfolderRow {
                root_id,
                kind: f.kind,
                name: &name,
                path: &f.rel_path.to_string_lossy(),
                abs_path: &abs.to_string_lossy(),
                parent_id: Some(&parent),
            })
            .await
        {
            Ok(id) => {
                ids.insert(f.rel_path.clone(), id);
            }
            Err(e) => {
                tracing::warn!(folder = %f.rel_path.display(), error = %e, "repo scan: upsert_subfolder failed")
            }
        }
    }
    ids
}

/// What `write_file_rows` actually managed to record.
///
/// `written` is the denominator `folder_completeness` divides by — the rows
/// that exist. `to_parse` is the TASK-grain count the gate will fan out, which
/// is smaller: a source file the byte-sniff rejects gets a `skip_reason` and is
/// never enqueued, so using `written` for the progress bar leaves its ceiling
/// permanently out of reach. `failed` is what makes a partial write visible
/// instead of being reported as a complete one.
#[derive(Debug, Default, Clone, Copy)]
struct FileRowOutcome {
    written: u32,
    to_parse: u32,
    failed: u32,
}

/// The extension without its dot, as `classify_unscannable` expects.
fn ext_of(rel: &Path) -> &str {
    rel.extension().and_then(|e| e.to_str()).unwrap_or("")
}

/// Write one `files` row per file, supported or not.
///
/// A SOURCE file lands at `BARRIER_MTIME` with no skip reason — the stage-3
/// barrier, so every row exists before any parse task runs and node
/// persistence cannot fail closed on a missing row. An UNSUPPORTED file is
/// recorded WITH `unsupported_format` and its real fingerprint, which is what
/// makes the skip stick instead of being re-enqueued every pass.
///
/// Manifests and lockfiles get no file row: they are structure, not graph
/// content, and `parsed_at` would never advance for them.
async fn write_file_rows(
    ctx: &TaskContext,
    folder_id: &uuid::Uuid,
    repo_abs: &Path,
    contents: &sensei_indexer::repo::RepoContents,
) -> FileRowOutcome {
    use sensei_indexer::repo::EntryClass;
    use sensei_store::pg_store::folders::{BARRIER_HASH, BARRIER_MTIME};

    let mut out = FileRowOutcome::default();
    let mut written = 0u32;
    // What the repository marks as not its own. Unreadable marks are reported
    // and read as no marks: the files are then indexed, not silently dropped.
    let dirs = contents.entries.iter().filter_map(|e| e.rel_path.parent().map(Path::to_path_buf));
    let marks = sensei_model::fsutil::LinguistMarks::load(repo_abs, dirs).unwrap_or_else(|e| {
        tracing::warn!(repo = %repo_abs.display(), error = %e,
            "repo scan: .gitattributes unreadable — vendored/generated marks not applied");
        sensei_model::fsutil::LinguistMarks::none()
    });
    for entry in &contents.entries {
        let rel = entry.rel_path.to_string_lossy().to_string();
        let res = match entry.class {
            EntryClass::Source { .. } => {
                // An extension a language adapter claims is not yet a file it
                // can READ: the bytes may be binary or not valid UTF-8. Catching
                // that HERE, with the real fingerprint and reason, is what stops
                // a doomed parse task being enqueued for ever — `process_file`
                // returns early for such a file WITHOUT writing a row, and a
                // file with no row reads as changed on the next pass.
                let abs = repo_abs.join(&entry.rel_path);
                let skip = marks.classify(&abs).or_else(|| {
                    sensei_model::fsutil::classify_unscannable(&abs, ext_of(&entry.rel_path))
                });
                match skip {
                    Some(reason) => {
                        let Some((mtime, hash)) = sensei_model::fsutil::file_fingerprint(&abs)
                        else {
                            continue;
                        };
                        let row = ctx
                            .pg()
                            .upsert_file_row(
                                &sensei_store::pg_store::FileFingerprint {
                                    folder_id,
                                    file_path: &rel,
                                    mtime,
                                    content_hash: &hash,
                                },
                                Some(reason),
                            )
                            .await;
                        // A file that is skipped NOW may have been indexed before
                        // (it became vendored, generated, binary): what it put in
                        // the graph goes with it.
                        if let Err(e) = ctx.pg().delete_nodes_by_file(folder_id, &rel).await {
                            tracing::warn!(file = %rel, error = %e,
                                "repo scan: a skipped file's nodes were not deleted");
                        }
                        row
                    }
                    None => {
                        // A supported source file, recorded at its REAL fingerprint.
                        //
                        // This branch used to write the barrier sentinel over every
                        // row, every pass, so that a file always "read as changed"
                        // and was certain to be parsed. It is certain the other way
                        // too: an ALREADY-PARSED file went `content_hash` real → ''
                        // , `upsert_file_row` saw `IS DISTINCT FROM`, and reset
                        // `parsed_at`. Since this pass reruns on every reconcile
                        // tick, every watcher batch and every FSEvents overflow — a
                        // `cargo build` overflows FSEvents reliably — an actively
                        // worked repository could never finish indexing. Measured
                        // 2026-09-30: sensei reached 1,746 of 1,757 files and
                        // returned to 0; 55,501 files machine-wide sat at the
                        // sentinel.
                        //
                        // The sentinel was never needed for its stated purpose:
                        // `list_unparsed_files` selects on `parsed_at IS NULL`, not
                        // on the hash, so a NEW row is fanned out whatever
                        // fingerprint it carries. Writing the truth instead lets
                        // `upsert_file_row` keep its documented contract — unchanged
                        // keeps its `parsed_at`, changed loses it.
                        out.to_parse += 1;
                        // An unreadable file keeps the sentinel, which here means
                        // what it says: the fingerprint is UNKNOWN, so the file must
                        // be parsed. The row still has to exist (R13 fails closed on
                        // a missing one), so this cannot `continue` the way the
                        // skip branches do.
                        let (mtime, hash) = match sensei_model::fsutil::file_fingerprint(&abs) {
                            Some(fp) => fp,
                            None => {
                                tracing::warn!(
                                    file = %rel,
                                    "repo scan: fingerprint unreadable — seeding the barrier sentinel"
                                );
                                (BARRIER_MTIME, BARRIER_HASH.to_string())
                            }
                        };
                        ctx.pg()
                            .upsert_file_row(
                                &sensei_store::pg_store::FileFingerprint {
                                    folder_id,
                                    file_path: &rel,
                                    mtime,
                                    content_hash: &hash,
                                },
                                None,
                            )
                            .await
                    }
                }
            }
            EntryClass::Unsupported => {
                // Only fingerprint what we actually observed — a file we could
                // not read gets no row rather than a fingerprint we invented.
                let Some((mtime, hash)) =
                    sensei_model::fsutil::file_fingerprint(&repo_abs.join(&entry.rel_path))
                else {
                    continue;
                };
                ctx.pg()
                    .upsert_file_row(
                        &sensei_store::pg_store::FileFingerprint {
                            folder_id,
                            file_path: &rel,
                            mtime,
                            content_hash: &hash,
                        },
                        Some(sensei_model::classifiers::ScanSkipReason::UnsupportedFormat),
                    )
                    .await
            }
            _ => continue,
        };
        match res {
            Ok(_) => written += 1,
            Err(e) => {
                out.failed += 1;
                tracing::warn!(file = %rel, error = %e, "repo scan: upsert_file_row failed");
            }
        }
    }
    out.written = written;
    out
}

/// THE REPO SCAN. `ScanRoot` enqueues one of these per repository it found.
///
/// The whole pass, and it is a sequence of calls because every step is built
/// and tested on its own:
///
///   walk+classify → folder rows → file rows → manifest gate → (gate) file tasks
///
/// It writes NO nodes and NO edges. Those come from `ProcessFile`, which the
/// gate fans out once every manifest has been read — because a file cannot be
/// placed, and therefore cannot be given an fqn, until its package is known.
pub async fn process_git_folder(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    use crate::tasks::progress_emitter as msg;
    use sensei_model::model::events::ActivityLevel;

    let started = std::time::Instant::now();
    let repo_abs = Path::new(&task.folder_path);
    let name = repo_abs.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let emit = emitter(ctx, started);

    // A repo whose directory is GONE must say so, not report a missing row: the
    // two are different facts and only the first is actionable (an unmounted
    // volume, a moved checkout). `reconcile_roots` owns absent roots; this task
    // simply fails and is retried.
    if !repo_abs.exists() {
        return Err(format!("Repo path does not exist: {}", task.folder_path));
    }

    let Some(row) = ctx.pg().get_repo_by_path(&task.folder_path).await? else {
        return Err(format!("process_git_folder: no folder row for {}", task.folder_path));
    };
    let (Some(root_id), Some(folder_id)) =
        (sensei_model::util::json_uuid(&row["root_id"]), sensei_model::util::json_uuid(&row["id"]))
    else {
        return Err(format!("process_git_folder: folder row for {} has no ids", task.folder_path));
    };
    // THE REPOSITORY FIRST, THEN THE WORKSPACE. Since #211 membership belongs to
    // the repository (`folders.repository_id` → `repositories_in_workspaces`), so
    // `set_folder_workspace` on a folder with no repository matches no row and
    // records NOTHING.
    //
    // That is not a hypothetical ordering: `scan_root` writes folder rows and
    // enqueues one `ProcessGitFolder` per repo, and only its RECONCILE — which
    // runs afterwards — calls `assign_repositories`. So on a fresh install this
    // handler always ran while `repository_id` was still NULL. Measured on a
    // from-scratch database against `~/Developer/sensei-hq`: 3 repositories, 3
    // workspaces, 27,860 nodes indexed, and `repositories_in_workspaces` EMPTY — every
    // workspace tagged `orphaned` with `repos_count: 0`, and every workspace-scoped
    // screen an empty graph over a fully indexed codebase.
    //
    // Keyed on the REMOTE via the one reader that answers "what is this repo's
    // remote" (`pipeline::origin_remote`), so this agrees with the reconcile
    // rather than minting a second, path-keyed identity for the same checkout.
    // A checkout with NO remote reuses the keyless repository its folder already
    // points at (#271): a plain keyless upsert inserts a new row every time, and
    // this runs on every ~300s reconcile.
    let repository_id = match ctx
        .pg()
        .repository_for_checkout(
            &folder_id,
            &name,
            crate::tasks::code_index::pipeline::origin_remote(&task.folder_path).as_deref(),
        )
        .await
    {
        Ok(rid) => {
            if let Err(e) = ctx.pg().link_folder_to_repository(&folder_id, &rid).await {
                tracing::warn!(folder_id = %folder_id, error = %e,
                        "process_git_folder: link_folder_to_repository failed");
            }
            Some(rid)
        }
        Err(e) => {
            tracing::warn!(folder_id = %folder_id, error = %e,
                    "process_git_folder: upsert_repository failed — membership cannot be recorded");
            None
        }
    };

    // The workspace, resolved and ATTACHED — a repository with no membership is
    // invisible to every workspace surface (UI, list_workspaces, metrics), and
    // nothing downstream repairs it.
    //
    // #14: this reconcile runs every ~300s, so it must record SCAN-derived
    // membership — via set_folder_workspace it would stamp a `manual` row
    // on every tick and a frontmatter flip could then never be reconciled
    // away. The role prop write keeps today's exact shape; the membership
    // goes through the atomic reconcile. The two writes are independent:
    // each failure warns and continues, and the reconcile runs even if the
    // props write fails (membership is the correctness-critical write).
    let (workspace_uuid, _created) =
        crate::tasks::code_index::workspace::resolve_workspace(ctx.pg(), repo_abs, &name).await?;
    if let Some(rid) = repository_id {
        if let Err(e) = ctx
            .pg()
            .set_folder_props(&folder_id, &serde_json::json!({"role": "root", "label": null}))
            .await
        {
            tracing::warn!(folder_id = %folder_id, error = %e, "process_git_folder: set_folder_props failed");
        }
        match ctx.pg().reconcile_scan_membership_for_folder(&folder_id, &workspace_uuid).await {
            Ok(removed) => {
                let mut errors = Vec::new();
                for ws in removed {
                    crate::tasks::code_index::pipeline::report_emptied_workspace(
                        ctx.pg(),
                        &ws,
                        &rid,
                        &mut errors,
                    )
                    .await;
                }
                for e in errors {
                    tracing::warn!(folder_id = %folder_id, error = %e, "process_git_folder: emptied-workspace report failed");
                }
            }
            Err(e) => {
                tracing::warn!(folder_id = %folder_id, error = %e, "process_git_folder: reconcile_scan_membership_for_folder failed");
            }
        }
    }

    // AND ITS HISTORY (#224). Enqueued rather than run inline: a first walk
    // reads the whole log, and this handler already gates `folders.status`.
    // `enqueue_unique` because the reconcile re-enqueues ProcessGitFolder every
    // ~300s and a re-walk, while harmless, is wasted work.
    ctx.queue
        .enqueue_unique(crate::tasks::Task::new(
            crate::tasks::TaskKind::ScanGitHistory,
            &task.folder_path,
            "",
        ))
        .await;
    // AND ITS COMPLEXITY, by local qlty (Code map). The task measures only when
    // HEAD moved, so a re-scan costs a `git rev-parse`.
    if let Some(rid) = repository_id {
        ctx.queue
            .enqueue_unique(crate::tasks::Task::new(
                crate::tasks::TaskKind::MeasureComplexity,
                &task.folder_path,
                &rid.to_string(),
            ))
            .await;
    }

    // The indexed git branch, in the TYPED column. Preferred from the
    // `BranchSwitch` task that triggered this re-index, else read from the
    // HEAD its gitlink names (`<gitdir>/HEAD` for a linked worktree, whose
    // `.git` is a file). `folders.branch` is a real partition key — one folder
    // per checkout — not a label.
    //
    // The same gitlink names the checkout's repository store
    // (`folders.git_common_dir`): a main checkout and its worktrees share one.
    let gitlink = match sensei_indexer::scan_logic::parse_gitlink(Path::new(&task.folder_path)) {
        Ok(g) => g,
        Err(e) => {
            tracing::warn!(folder = %task.folder_path, error = %e, "process_git_folder: gitlink unreadable");
            None
        }
    };
    if let Some(link) = &gitlink
        && let Err(e) = ctx
            .pg()
            .set_folder_git_common_dir(&folder_id, &link.common_dir().to_string_lossy())
            .await
    {
        tracing::warn!(folder_id = %folder_id, error = %e, "process_git_folder: set_folder_git_common_dir failed");
    }
    let branch = match (task.branch.clone(), &gitlink) {
        (Some(b), _) => Some(b),
        (None, Some(link)) => match link.branch() {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!(folder = %task.folder_path, error = %e, "process_git_folder: branch unreadable");
                None
            }
        },
        (None, None) => None,
    };
    if let Some(br) = branch
        && let Err(e) = ctx.pg().set_folder_branch(&folder_id, &br).await
    {
        tracing::warn!(folder_id = %folder_id, branch = %br, error = %e, "process_git_folder: set_folder_branch failed");
    }

    // Repo identity — stack, role, external links, summary, frontmatter props.
    // ONE call, and it is the same function `ReconcileRepoMetadata` runs, so a
    // scan and a README-triggered reconcile cannot disagree about a repo.
    if let Err(e) = super::process::reconcile_repo_identity(ctx, &task.folder_path).await {
        tracing::warn!(path = %task.folder_path, error = %e, "process_git_folder: reconcile_repo_identity failed");
    }

    let walked = walk_and_record(ctx, task, &root_id, folder_id, &name, &emit).await?;
    let (contents, folders, files, pruned, counts) =
        (walked.contents, walked.folders, walked.files, walked.pruned, walked.counts);
    let manifests: Vec<String> =
        contents.manifests().iter().map(|e| e.rel_path.to_string_lossy().to_string()).collect();

    // THIS REPO MAY BE A LIBRARY (#341): its `sensei.library.json` registers its
    // docs, skills, agents and packages. Here, in the scan that runs — the
    // pipeline stage that did it had no production caller, so dbd and rokkit
    // were only ever registered by hand. A failure is the library's, logged and
    // shown; it never fails the repository's scan.
    let root_manifests: Vec<(std::path::PathBuf, &'static str)> = contents
        .manifests()
        .iter()
        .filter(|e| e.rel_path.parent().is_none_or(|p| p.as_os_str().is_empty()))
        .filter_map(|e| {
            let file = e.rel_path.file_name()?.to_str()?;
            let adapter = sensei_indexer::adapters::manifest::manifest_adapter_for_filename(file)?;
            Some((repo_abs.join(&e.rel_path), adapter.ecosystem()))
        })
        .collect();
    let mut library = crate::tasks::code_index::pipeline::RepoResult::default();
    crate::tasks::code_index::pipeline::ingest_library(
        ctx.pg(),
        repo_abs,
        &root_manifests,
        &mut library,
    )
    .await;
    if let Some(lib) = &library.library {
        emit(
            ActivityLevel::Info,
            format!(
                "{name}: library {lib} — {} packages, {} doc pages",
                library.library_packages, library.library_pages
            ),
        );
    }
    for e in library.errors.iter().chain(library.library_docs_error.iter()) {
        tracing::warn!(repo = %name, error = %e, "process_git_folder: library discovery");
    }

    // ITS DEPENDENCIES MAY BE LIBRARIES (#341): each one's repository is queued
    // to be asked for a manifest. Queued, not read — the network is the task's.
    let package_jsons: Vec<std::path::PathBuf> = contents
        .manifests()
        .iter()
        .filter(|e| e.rel_path.file_name().is_some_and(|f| f == "package.json"))
        .map(|e| repo_abs.join(&e.rel_path))
        .collect();
    match super::discover_library::enqueue_dependency_discovery(ctx, repo_abs, &package_jsons).await
    {
        Ok(0) => {}
        Ok(n) => emit(
            ActivityLevel::Info,
            format!("{name}: {n} dependency repositories to ask for a library"),
        ),
        Err(e) => {
            tracing::warn!(repo = %name, error = %e, "process_git_folder: dependency discovery")
        }
    }
    emit(ActivityLevel::Info, msg::repo_manifests_processed_message(&name, manifests.len()));
    enqueue_index_chain(ctx, task, &manifests).await;

    tracing::info!(
        repo = %task.folder_path, folders = folders.len(), files, pruned,
        supported = counts.supported, manifests = manifests.len(),
        "process_git_folder: structure written, manifest gate enqueued"
    );
    Ok(files)
}

/// Build a repository's bottom core (overlay design D3): the store's first
/// active branch (`main`, else `develop`, else HEAD) extracted with `git
/// archive` into `~/.sensei/cores/<repository_id>/<branch>/`, recorded as a
/// `core` folder, and indexed with the shared tree chain. `task.folder_path`
/// is the store's main checkout. A core already holding that commit is left
/// alone; moving one to a new commit is not this task (3.5).
pub async fn build_core(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    build_core_into(ctx, task, &sensei_model::paths::sensei_dir().join("cores")).await
}

/// [`build_core`] with the cores directory injected.
pub async fn build_core_into(ctx: &TaskContext, task: &Task, cores: &Path) -> Result<u32, String> {
    let (_, root_id, repository_id, store) = ctx
        .pg()
        .checkout_store(&task.folder_path)
        .await?
        .ok_or_else(|| format!("build_core: no folder row for {}", task.folder_path))?;
    let (Some(repository_id), Some(store)) = (repository_id, store) else {
        return Err(format!(
            "build_core: {} has no repository or store yet — its scan has not recorded them",
            task.folder_path
        ));
    };
    let store_path = std::path::PathBuf::from(&store);
    let branches = {
        let store_path = store_path.clone();
        tokio::task::spawn_blocking(move || {
            sensei_indexer::scan_logic::active_branches(&store_path)
        })
        .await
        .map_err(|e| format!("build_core: active_branches panicked: {e}"))??
    };
    let Some(bottom) = branches.first() else {
        tracing::info!(store = %store, "build_core: no commit in the store yet — no core");
        return Ok(0);
    };
    let dest = cores.join(repository_id.to_string()).join(&bottom.branch);
    let dest_path = dest.to_string_lossy().to_string();
    match ctx.pg().core_commit_at(&dest_path).await? {
        Some(held) if held == bottom.commit && dest.exists() => return Ok(0),
        Some(held) if held != bottom.commit => {
            tracing::warn!(core = %dest_path, held = %held, wanted = %bottom.commit,
                "build_core: the core is at another commit — moving a core is not built yet (3.5); left as it is");
            return Ok(0);
        }
        _ => {}
    }
    // EXTRACTED BESIDE, THEN RENAMED IN: a crash mid-extraction never leaves a
    // half tree under the core's name.
    let partial =
        dest.with_file_name(format!("{}.partial-{}", bottom.branch, uuid::Uuid::new_v4()));
    {
        let (store_path, commit, partial) =
            (store_path.clone(), bottom.commit.clone(), partial.clone());
        tokio::task::spawn_blocking(move || {
            sensei_indexer::scan_logic::extract_tree(&store_path, &commit, &partial)
        })
        .await
        .map_err(|e| format!("build_core: extract panicked: {e}"))??;
    }
    std::fs::rename(&partial, &dest).map_err(|e| {
        format!("build_core: move {} into {}: {e}", partial.display(), dest.display())
    })?;

    let core_id = ctx
        .pg()
        .upsert_core_folder(&sensei_store::pg_store::CoreFolder {
            root_id: &root_id,
            repository_id: &repository_id,
            git_common_dir: &store,
            branch: &bottom.branch,
            abs_path: &dest_path,
            commit: &bottom.commit,
            below: None,
        })
        .await?;
    // THE TREE CHAIN A CHECKOUT USES, without the checkout's identity steps:
    // no workspace is minted for an extracted tree.
    let core_task = Task::new(TaskKind::BuildCore, &dest_path, "").live(task.live);
    let name = format!("core:{}", bottom.branch);
    let emit = emitter(ctx, std::time::Instant::now());
    let walked = walk_and_record(ctx, &core_task, &root_id, core_id, &name, &emit).await?;
    let manifests: Vec<String> = walked
        .contents
        .manifests()
        .iter()
        .map(|e| e.rel_path.to_string_lossy().to_string())
        .collect();
    enqueue_index_chain(ctx, &core_task, &manifests).await;
    tracing::info!(core = %dest_path, commit = %bottom.commit, files = walked.files,
        "build_core: core extracted and its index chain queued");
    Ok(walked.files)
}

/// The activity-event sender a scan reports progress through, timed from
/// `started`.
fn emitter(
    ctx: &TaskContext,
    started: std::time::Instant,
) -> impl Fn(sensei_model::model::events::ActivityLevel, String) + Sync + '_ {
    use sensei_model::model::events::{ActivityEvent, StateEvent};
    move |level, message: String| {
        let _ = ctx.event_tx.send(StateEvent::activity(ActivityEvent::new(
            level,
            &message,
            started.elapsed().as_secs_f64(),
        )));
    }
}

/// What [`walk_and_record`] walked and wrote.
struct Walked {
    contents: sensei_indexer::repo::RepoContents,
    folders: std::collections::BTreeMap<std::path::PathBuf, uuid::Uuid>,
    files: u32,
    pruned: u64,
    counts: sensei_indexer::repo::Counts,
}

/// Index a tree's STRUCTURE: mark the folder in flight, walk it, write its
/// folder and file rows (the stage-3 barrier), apply observed and inferred
/// deletions, and announce the folder to the progress emitter. Shared by a
/// checkout's scan and a core's build: everything here is about the tree on
/// disk, nothing about the checkout's identity.
async fn walk_and_record(
    ctx: &TaskContext,
    task: &Task,
    root_id: &uuid::Uuid,
    folder_id: uuid::Uuid,
    name: &str,
    emit: &(dyn Fn(sensei_model::model::events::ActivityLevel, String) + Sync),
) -> Result<Walked, String> {
    use crate::tasks::progress_emitter as msg;
    use sensei_indexer::repo;
    use sensei_model::model::events::ActivityLevel;
    let repo_abs = Path::new(&task.folder_path);
    let name = name.to_string();
    // MARK THE SCAN IN FLIGHT. `mark_folder_indexed_fail_closed` promotes ONLY
    // from `indexing`, so without this the terminal barrier reads `discovered`
    // and declines to promote — the folder never reaches `indexed`, and one
    // that `fail_folder` marked `failed` can never be cleared without hand SQL.
    if let Err(e) = ctx.pg().update_folder_status(&folder_id, "indexing").await {
        tracing::warn!(folder_id = %folder_id, error = %e, "scan_repo: update_folder_status(indexing) failed");
    }

    emit(ActivityLevel::Process, msg::repo_scanning_message(&name));

    // ONE walk, classified as it passes.
    let exclusions = exclusions_for(ctx, &task.folder_path).await?;
    // OFF THE ASYNC WORKER. `repo::scan` is a fully synchronous `ignore` walk,
    // so a repository on a stalled NFS mount blocks in `read_dir` inside the
    // handler future — it never returns `Pending`, so the executor's
    // `tokio::time::timeout` can never fire, the worker thread is lost, and the
    // repo's gate stays blocked for ever. `process_file` routes its parse
    // through `spawn_blocking` for exactly this reason.
    let walk_root = repo_abs.to_path_buf();
    let walk_exclusions = exclusions.clone();
    let contents = tokio::task::spawn_blocking(move || repo::scan(&walk_root, &walk_exclusions))
        .await
        .map_err(|e| format!("repo scan walk panicked: {e}"))??;
    let counts = contents.counts();
    emit(
        ActivityLevel::Info,
        msg::repo_identified_message(&name, counts.folders, counts.files, counts.supported),
    );

    let tree = repo::folder_tree(&contents);
    let folders = write_folder_tree(ctx, root_id, folder_id, repo_abs, &tree).await;
    emit(ActivityLevel::Info, msg::repo_folders_saved_message(&name, folders.len()));

    // STAGE 3 BARRIER: every `files` row exists before any parse task runs, so
    // node persistence can fail closed on a missing row instead of inventing one.
    let rows = write_file_rows(ctx, &folder_id, repo_abs, &contents).await;
    let files = rows.written;
    emit(ActivityLevel::Info, msg::repo_files_saved_message(&name, files as usize));

    // A ROW THAT DID NOT LAND IS A FILE THAT WILL NEVER BE INDEXED: the gate
    // fans out from `files`, so a missing row means no parse task, silently,
    // while `expected_files` still counts it. Fail the task so the retryable
    // `ProcessGitFolder` re-drives, rather than reporting a complete structure.
    if rows.failed > 0 {
        return Err(format!(
            "structure write incomplete: {} of {} file rows failed",
            rows.failed,
            rows.failed + rows.written
        ));
    }

    // The denominator, recorded while the walk still knows it. Nothing
    // downstream can reconstruct it: counting rows is vacuous, because a walk
    // that died partway leaves the unwritten ones absent rather than undecided.
    // THE ROWS THE BARRIER WROTE, not the source files. `folder_completeness`
    // counts a row as decided when `parsed_at` OR `skip_reason` is set, and
    // `write_file_rows` stamps `unsupported_format` on every Unsupported file
    // at the barrier — so a source-only denominator is already exceeded by its
    // own numerator the moment the walk ends, flipping `subtree_complete` true
    // before any source is parsed.
    if let Err(e) = ctx.pg().set_folder_expected_files(&folder_id, files as i64).await {
        tracing::warn!(folder_id = %folder_id, error = %e, "process_git_folder: set_folder_expected_files failed");
    }

    // DELETIONS — and the two kinds are not interchangeable.
    //
    // OBSERVED: an event said the file is gone. Safe at ANY scope, because
    // something watched it happen.
    for gone in task.scope.deleted() {
        let Ok(rel) = gone.strip_prefix(repo_abs) else { continue };
        let rel = rel.to_string_lossy().to_string();
        if let Err(e) = ctx.pg().unresolve_edges_to_file(&folder_id, &rel).await {
            tracing::warn!(file = %rel, error = %e, "scan_repo: unresolve_edges_to_file failed");
        }
        if let Err(e) = ctx.pg().delete_nodes_by_file(&folder_id, &rel).await {
            tracing::warn!(file = %rel, error = %e, "scan_repo: delete_nodes_by_file failed");
        }
        if let Err(e) = ctx.pg().delete_scan_state_file(&folder_id, &rel).await {
            tracing::warn!(file = %rel, error = %e, "scan_repo: delete_scan_state_file failed");
        }
    }

    // INFERRED: indexed before, absent from this walk. Only meaningful when the
    // walk looked at EVERYTHING. An event scope examined a shortlist, so a file
    // missing from it was never looked at — pruning on that basis would delete
    // the nodes of every file the batch did not happen to mention.
    let pruned = if task.scope.is_exhaustive() && contents.is_complete() {
        let live: std::collections::HashSet<String> =
            contents.entries.iter().map(|e| e.rel_path.to_string_lossy().to_string()).collect();
        super::scan::prune_vanished(ctx.pg(), &folder_id, &live).await
    } else {
        0
    };

    // The progress emitter builds this folder's tracker from FolderQueued and
    // cannot derive `files_total` any other way — without it the folder never
    // appears in the scan progress UI. `files_expected` is the SAME denominator
    // just written to the folder row, never re-derived: a second derivation can
    // disagree with the one the rest of the system uses (08 S2).
    let _ = ctx.queue.sender().send(sensei_model::model::task::progress::TaskEvent::FolderQueued {
        folder_path: task.folder_path.clone(),
        // TASK grain: what the gate will actually fan out. `counts.supported`
        // counts source files by EXTENSION, including ones the byte-sniff then
        // rejects — a bar keyed on it can never reach its own ceiling.
        files_total: rows.to_parse,
        files_expected: Some(files),
    });

    Ok(Walked { contents, folders, files, pruned, counts })
}

/// Queue a tree's index chain: the manifest gate (which fans out the file
/// parses), embeddings after it, and the `DetectCommunities` terminal barrier
/// that flips the folder to `indexed`.
async fn enqueue_index_chain(ctx: &TaskContext, task: &Task, manifests: &[String]) {
    let gate =
        enqueue_manifest_gate(ctx, &task.folder_path, manifests, task.force, task.live).await;

    // The terminal barrier, blocked on the GATE rather than on the file tasks:
    // the gate has not fanned them out yet, so their ids do not exist to depend
    // on. `process_repo_files` adds each file task as a dependency of the barrier
    // as it enqueues them, which is what `add_dependency` is for.
    //
    // `DetectCommunities` is what flips the folder to `indexed` — without it a
    // folder stays `indexing` for ever, which is why this cannot be dropped
    // from the pass.
    let embed = ctx
        .queue
        .enqueue(Task::new(TaskKind::EmbedNodes, &task.folder_path, "").blocked_by(vec![gate]))
        .await;
    ctx.queue
        .enqueue(
            Task::new(TaskKind::DetectCommunities, &task.folder_path, "")
                .blocked_by(vec![gate, embed]),
        )
        .await;
}

#[cfg(test)]
mod scan_tests {
    use super::super::super::{Task, TaskKind};
    use crate::tasks::test_support::make_ctx;
    use sensei_store::pg_store::graph_seed::SeedGraph;

    /// A repo folder with NO `repositories` row still ends up in its workspace.
    ///
    /// THE FRESH-INSTALL PATH, and the one that was broken. `scan_root` writes
    /// folder rows and enqueues a `ProcessGitFolder` per repo; only its
    /// RECONCILE, which runs afterwards, calls `assign_repositories`. So when
    /// this handler ran, `folders.repository_id` was still NULL — and since
    /// #211 membership is the repository's, so `set_folder_workspace` matched no
    /// row and recorded nothing. Measured on a from-scratch database against
    /// `~/Developer/sensei-hq`: 3 repositories, 3 workspaces, 27,860 nodes, and
    /// `repositories_in_workspaces` EMPTY — every workspace tagged `orphaned` with
    /// `repos_count: 0`, and the Structure diagram an empty graph.
    ///
    /// The handler must therefore establish the repository ITSELF rather than
    /// depend on a later step having done it.
    ///
    /// Mutation that must break this test: drop the `upsert_repository` +
    /// `link_folder_to_repository` pair from `process_git_folder`.
    #[tokio::test]
    async fn a_repo_with_no_repository_row_still_reaches_its_workspace() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("fresh");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn a() {}\n").unwrap();

        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt-fresh", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "fresh", &repo.to_string_lossy())
            .await
            .unwrap();
        // Exactly what the walk leaves behind, and nothing more.
        assert_eq!(
            ctx.pg().repository_id_for_folder(&fid).await.unwrap(),
            None,
            "precondition: the walk leaves a repo folder with no repository"
        );

        let task = Task::new(TaskKind::ProcessGitFolder, &repo.to_string_lossy(), "");
        super::process_git_folder(&ctx, &task).await.unwrap();

        let rid = ctx
            .pg()
            .repository_id_for_folder(&fid)
            .await
            .unwrap()
            .expect("the handler must give the folder a repository");

        // The MEMBERSHIP, which is the whole point — asserted through
        // `folder_workspaces`, the view every workspace-scoped read resolves by,
        // rather than through the junction it happens to be built from.
        let rows: Vec<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT workspace_id FROM sensei.folder_workspaces WHERE folder_id = $1",
        )
        .bind(fid)
        .fetch_all(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(
            rows.len(),
            1,
            "the folder must resolve to exactly one workspace; repository={rid}"
        );
    }

    /// A linked worktree's branch reaches `folders.branch`.
    ///
    /// Mutation that must break this test: read `<folder>/.git/HEAD` — a
    /// worktree's `.git` is a FILE, so the branch stays NULL (live, before the
    /// fix: all 9 `lanes/` worktrees had branch NULL).
    #[tokio::test]
    async fn a_worktree_folder_records_its_own_branch() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(t.path()).unwrap();
        let repo = base.join("main");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |dir: &std::path::Path, args: &[&str]| {
            let out =
                std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("lib.rs"), "pub fn a() {}\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "init"]);
        let wt = base.join("lane");
        git(&repo, &["worktree", "add", "-q", "-b", "fix/x", wt.to_str().unwrap()]);

        let root_id = ctx
            .pg()
            .add_watch_root(&base.to_string_lossy(), "wt-branch", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "lane", &wt.to_string_lossy())
            .await
            .unwrap();

        let task = Task::new(TaskKind::ProcessGitFolder, &wt.to_string_lossy(), "");
        super::process_git_folder(&ctx, &task).await.unwrap();

        let (branch,): (Option<String>,) =
            sqlx_core::query_as::query_as("SELECT branch FROM sensei.folders WHERE id = $1")
                .bind(fid)
                .fetch_one(ctx.pg().pool())
                .await
                .unwrap();
        assert_eq!(branch.as_deref(), Some("fix/x"));
    }

    /// A main checkout and its linked worktree record ONE repository store, so
    /// later phases can give them one core. A separate clone of the same remote
    /// records its own.
    ///
    /// Mutation that must break this test: store the checkout's own `.git` path
    /// — the worktree's is a file, so the two would never match.
    #[tokio::test]
    async fn a_checkout_and_its_worktree_record_one_repository_store() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(t.path()).unwrap();
        let repo = base.join("main");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |dir: &std::path::Path, args: &[&str]| {
            let out =
                std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("lib.rs"), "pub fn a() {}\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "init"]);
        let wt = base.join("lane");
        git(&repo, &["worktree", "add", "-q", "-b", "fix/x", wt.to_str().unwrap()]);

        let root_id = ctx
            .pg()
            .add_watch_root(&base.to_string_lossy(), "wt-store", &serde_json::json!([]))
            .await
            .unwrap();
        let mut stores = Vec::new();
        for (name, path) in [("main", &repo), ("lane", &wt)] {
            let fid = ctx
                .pg()
                .upsert_repo_kind(&root_id, "git", name, &path.to_string_lossy())
                .await
                .unwrap();
            let task = Task::new(TaskKind::ProcessGitFolder, &path.to_string_lossy(), "");
            super::process_git_folder(&ctx, &task).await.unwrap();
            let (store,): (Option<String>,) = sqlx_core::query_as::query_as(
                "SELECT git_common_dir FROM sensei.folders WHERE id = $1",
            )
            .bind(fid)
            .fetch_one(ctx.pg().pool())
            .await
            .unwrap();
            stores.push(store);
        }
        let expected = repo.join(".git").to_string_lossy().into_owned();
        assert_eq!(stores, vec![Some(expected.clone()), Some(expected)]);
    }

    /// D31: a README still on `project: X` is rewritten to `workspace: X` by the
    /// scan, BEFORE it reads — so the repository stays grouped under X, and the
    /// reader never has to understand the old key. A README already on
    /// `workspace:` is read as it is: no write, byte-identical.
    ///
    /// Mutation that must break this test: drop the migration call from
    /// `resolve_workspace` (the repo regroups under its folder name).
    #[tokio::test]
    async fn a_readme_on_project_is_migrated_by_the_scan_and_stays_grouped() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("d31-repo");
        std::fs::create_dir_all(&repo).unwrap();
        let name = format!("ztest-d31-{}", uuid::Uuid::new_v4().simple());
        let readme = repo.join("README.md");
        std::fs::write(&readme, format!("---\nproject: {name}\n---\n# r\n")).unwrap();

        let (wid, _) =
            crate::tasks::code_index::workspace::resolve_workspace(ctx.pg(), &repo, "d31-repo")
                .await
                .unwrap();
        let ws = ctx.pg().get_workspace(&wid).await.unwrap().expect("the workspace exists");
        assert_eq!(ws["name"], serde_json::json!(name), "grouped under the README's workspace");
        let migrated = format!("---\nworkspace: {name}\n---\n# r\n");
        assert_eq!(std::fs::read_to_string(&readme).unwrap(), migrated);

        // The next scan: already on `workspace:` — same workspace, file untouched.
        let (again, created) =
            crate::tasks::code_index::workspace::resolve_workspace(ctx.pg(), &repo, "d31-repo")
                .await
                .unwrap();
        assert_eq!((again, created), (wid, false));
        assert_eq!(std::fs::read_to_string(&readme).unwrap(), migrated);

        sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
            .bind(wid)
            .execute(ctx.pg().pool())
            .await
            .unwrap();
    }

    /// The whole pass over a real repository on disk: folder rows with parents,
    /// file rows for supported AND unsupported files, a workspace attached, and
    /// the manifest gate enqueued with the file fan-out behind it.
    #[tokio::test]
    async fn a_scanned_repo_that_ships_a_library_manifest_registers_the_library() {
        // #341: the daemon's scan never read sensei.library.json. Library
        // discovery lived in `scan_and_write_structure`, which only tests call;
        // production scans through this task, so dbd — under a watch root and
        // scanned today — still held only what a manual scan stored in September.
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let uniq = uuid::Uuid::new_v4().simple().to_string();
        let lib = format!("tlib{}", &uniq[..12]);
        let repo = t.path().join(&lib);
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("docs/skills/x")).unwrap();
        // A docs folder that is NOT the conventional docs/llms: the manifest's
        // `llms.path` says where the docs are, and is read as stated.
        std::fs::create_dir_all(repo.join("docs/reference")).unwrap();
        std::fs::write(
            repo.join("Cargo.toml"),
            format!("[package]\nname = \"{lib}-core\"\nversion = \"3.2.1\"\n"),
        )
        .unwrap();
        std::fs::write(repo.join("docs/skills/x/SKILL.md"), "# use it\n").unwrap();
        std::fs::write(repo.join("docs/reference/overview.txt"), "# Overview\nWhat it is.\n")
            .unwrap();
        std::fs::write(
            repo.join("sensei.library.json"),
            format!(
                r#"{{"library":"{lib}","version":">=3","packages":["{lib}-core"],
                    "llms":{{"path":"docs/reference"}},"site":"https://{lib}.example",
                    "repo":"git+https://github.com/acme/{lib}.git",
                    "skills":[{{"name":"{lib}","focus":"use","path":"docs/skills/x/SKILL.md",
                                "url":"/skills/x/SKILL.md"}}]}}"#
            ),
        )
        .unwrap();
        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        ctx.pg().upsert_repo_kind(&root_id, "git", &lib, &repo.to_string_lossy()).await.unwrap();

        let task = Task::new(TaskKind::ProcessGitFolder, &repo.to_string_lossy(), "");
        super::process_git_folder(&ctx, &task).await.unwrap();

        let skills = ctx.pg().list_library_skills(&lib).await.unwrap();
        assert_eq!(skills.len(), 1, "the library's skill is registered by the scan");
        assert_eq!(skills[0]["url"], "/skills/x/SKILL.md", "the skill's url is kept");
        assert_eq!(
            ctx.pg().library_id_for(&format!("{lib}-core")).await.unwrap(),
            ctx.pg().library_id_for(&lib).await.unwrap()
        );
        let id = ctx.pg().library_id_for(&lib).await.unwrap().unwrap();
        assert_eq!(
            ctx.pg().library_repository_url(&id).await.unwrap(),
            Some(format!("https://github.com/acme/{lib}")),
            "its repository, so a dependent's scan knows it is held here"
        );
        let libs = ctx.pg().list_libraries_with_usage(None, None, 1).await.unwrap();
        let row = libs.iter().find(|l| l["name"] == lib.as_str()).expect("listed");
        assert_eq!(row["version"], "3.2.1", "the library's own release, from Cargo.toml");
        assert!(
            !ctx.pg().get_library_pages(&lib, None).await.unwrap().is_empty(),
            "its llm docs, read from the folder llms.path names"
        );
    }

    /// A scanned repo's dependencies lead to their repositories, and each is
    /// queued to be asked for a library manifest (#341) — rokkit reaches a
    /// workspace through `@rokkit/ui`, whose npm package carries no manifest.
    #[tokio::test]
    async fn a_scanned_repos_dependencies_are_queued_for_library_discovery() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let uniq = uuid::Uuid::new_v4().simple().to_string();
        let dep = format!("dep{}", &uniq[..12]);
        let repo = t.path().join("app");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(
            repo.join("package.json"),
            format!(r#"{{"name":"app","dependencies":{{"{dep}":"^1"}}}}"#),
        )
        .unwrap();
        let installed = repo.join("node_modules").join(&dep);
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::write(
            installed.join("package.json"),
            format!(r#"{{"name":"{dep}","repository":"github:acme/{dep}"}}"#),
        )
        .unwrap();
        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        ctx.pg().upsert_repo_kind(&root_id, "git", "app", &repo.to_string_lossy()).await.unwrap();

        let task = Task::new(TaskKind::ProcessGitFolder, &repo.to_string_lossy(), "");
        super::process_git_folder(&ctx, &task).await.unwrap();

        assert!(
            ctx.queue
                .has_pending_kind_folder(
                    TaskKind::DiscoverLibrary,
                    &format!("https://github.com/acme/{dep}")
                )
                .await
        );
    }

    /// A scanned repository's complexity is measured by local qlty (Code map,
    /// Complexity lens): the scan queues it, for the repository it resolved.
    #[tokio::test]
    async fn a_scanned_repository_is_queued_for_its_complexity() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join(format!("cx{}", &uuid::Uuid::new_v4().simple().to_string()[..10]));
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"cx\"\n").unwrap();
        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        ctx.pg().upsert_repo_kind(&root_id, "git", "cx", &repo.to_string_lossy()).await.unwrap();

        let task = Task::new(TaskKind::ProcessGitFolder, &repo.to_string_lossy(), "");
        super::process_git_folder(&ctx, &task).await.unwrap();

        assert!(
            ctx.queue
                .has_pending_kind_folder(TaskKind::MeasureComplexity, &repo.to_string_lossy())
                .await,
            "the repository's complexity is queued"
        );
    }

    #[tokio::test]
    async fn scan_repo_writes_structure_and_enqueues_the_gate() {
        // This test writes `files` rows and then parses from them. Excluded
        // against the version-rescan sweep, which deletes them database-wide.
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("demo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
        std::fs::write(repo.join("README.md"), "# demo\n").unwrap();

        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "demo", &repo.to_string_lossy())
            .await
            .unwrap();
        // NO repository is pre-created. That is the real production state:
        // the walk writes the folder with `upsert_repo_kind`, and
        // `ProcessGitFolder` runs BEFORE `scan_root`'s reconcile assigns
        // repositories. Seeding one here is what hid the defect the live run
        // found — membership recorded against a folder that had no repository
        // yet, so nothing was recorded at all.

        let task = Task::new(TaskKind::ProcessGitFolder, &repo.to_string_lossy(), "");
        let written = super::process_git_folder(&ctx, &task).await.unwrap();

        // Every source file gets a row; the manifest does not.
        assert_eq!(written, 3, "src/main.rs, src/lib.rs and README.md");

        // The unparsed set is the SUPPORTED files only — and the README is
        // one now (markdown flipped to the indexer in #17), so the gate fans
        // out a task for it like any other source.
        let unparsed = ctx.pg().list_unparsed_files(&fid).await.unwrap();
        assert_eq!(
            unparsed,
            vec!["README.md".to_string(), "src/lib.rs".to_string(), "src/main.rs".to_string()]
        );

        // A workspace is attached — without it the folder is invisible to every
        // workspace surface, and nothing downstream repairs it.
        let row = ctx.pg().get_repo_by_path(&repo.to_string_lossy()).await.unwrap().unwrap();
        assert!(
            sensei_model::util::json_uuid(&row["workspace_id"]).is_some(),
            "workspace attached"
        );

        // The gate is queued, blocked on the one manifest, with the terminal
        // barrier behind it.
        let snapshot = ctx.queue.snapshot().await;
        let kinds: Vec<TaskKind> = snapshot.iter().map(|(k, _, _)| k.clone()).collect();
        assert!(kinds.contains(&TaskKind::ProcessManifest), "got {kinds:?}");
        assert!(kinds.contains(&TaskKind::ProcessRepoFiles), "got {kinds:?}");
        assert!(kinds.contains(&TaskKind::DetectCommunities), "terminal barrier queued");
    }

    /// A RESCAN KEEPS A MODULE A MODULE.
    ///
    /// The pipeline writes a manifest-bearing directory as `module`; this scan
    /// wrote every subfolder as `folder`, and the upsert relabels between the
    /// two. Live, each watcher-driven rescan of this repository demoted all of
    /// its workspace packages, and Settings → Workspaces lost the roles inferred
    /// from their manifests until the next full index.
    #[tokio::test]
    async fn a_rescan_keeps_a_manifest_folder_a_module() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("mono");
        std::fs::create_dir_all(repo.join("app/src")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("package.json"), "{\"workspaces\":[\"app\"]}").unwrap();
        std::fs::write(repo.join("app/package.json"), "{\"name\":\"app\"}").unwrap();
        std::fs::write(repo.join("app/src/a.ts"), "export const a = 1;\n").unwrap();

        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "mono", &repo.to_string_lossy())
            .await
            .unwrap();
        // As the indexer pipeline leaves it.
        let app = repo.join("app");
        ctx.pg()
            .upsert_subfolder(&sensei_store::pg_store::SubfolderRow {
                root_id: &root_id,
                kind: "module",
                name: "app",
                path: "app",
                abs_path: &app.to_string_lossy(),
                parent_id: Some(&fid),
            })
            .await
            .unwrap();

        let task = Task::new(TaskKind::ProcessGitFolder, &repo.to_string_lossy(), "");
        super::process_git_folder(&ctx, &task).await.unwrap();

        let kind_of = |p: std::path::PathBuf| {
            let pool = ctx.pg().pool().clone();
            async move {
                let (k,): (String,) = sqlx_core::query_as::query_as(
                    "SELECT kind::text FROM sensei.folders WHERE abs_path = $1",
                )
                .bind(p.to_string_lossy().to_string())
                .fetch_one(&pool)
                .await
                .unwrap();
                k
            }
        };
        assert_eq!(kind_of(app.clone()).await, "module", "app holds a manifest");
        assert_eq!(kind_of(app.join("src")).await, "folder", "app/src holds none");
    }

    /// AN EVENT SCOPE MUST NOT PRUNE WHAT IT DID NOT LOOK AT.
    ///
    /// The gate this pins is `task.scope.is_exhaustive() && contents.is_complete()`
    /// guarding `prune_vanished`. Mutating it to `if true` left every other test
    /// in this file green, because none of them ever builds a `Scope::Events`.
    ///
    /// The scenario is the real one: a batch mentions ONE file in a repository
    /// that holds others. Under a full scan the unmentioned files are absent
    /// from the walk and correctly pruned; under an event scope they were never
    /// looked at, and pruning them destroys the nodes of files that are still
    /// on disk.
    #[tokio::test]
    async fn an_event_scope_never_prunes_the_files_it_did_not_examine() {
        // This test writes `files` rows and then parses from them. Excluded
        // against the version-rescan sweep, which deletes them database-wide.
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("demo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        std::fs::write(repo.join("src/kept.rs"), "pub fn kept() {}\n").unwrap();

        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "demo", &repo.to_string_lossy())
            .await
            .unwrap();
        // As a scan leaves it: the repo folder carries a `repositories`
        // row. `process_git_folder` records membership against that row,
        // so a fixture without one is a state production never produces.
        sensei_store::pg_store::test_support::give_folder_a_repository(ctx.pg(), &fid, "demo")
            .await
            .unwrap();

        // A node for a file that is NOT in the event batch, and whose path the
        // walk will still see. `prune_vanished` drops nodes whose file is
        // absent from the live set it is handed.
        ctx.pg()
            .seed_node(&fid, "function", "ghost", "src/ghost.rs", None, None, None, None)
            .await
            .unwrap();

        let repo_path = repo.to_string_lossy().to_string();
        let scoped = Task::new(TaskKind::ProcessGitFolder, &repo_path, "").with_scope(
            crate::tasks::Scope::Events {
                changed: vec![repo.join("src/kept.rs")],
                deleted: vec![],
            },
        );
        super::process_git_folder(&ctx, &scoped).await.unwrap();

        let (alive,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.nodes WHERE folder_id=$1 AND name='ghost'",
        )
        .bind(fid)
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(
            alive, 1,
            "an event scope pruned a file it never examined — absence from a shortlist is not deletion"
        );
    }

    /// AN OBSERVED DELETE IS APPLIED, at any scope.
    ///
    /// The direct successor of the deleted `process_batch_delete_targets_repo`
    /// test: the watcher no longer enqueues `DeleteFile`, it puts the path in
    /// `scope.deleted()`, and `process_git_folder` applies it. Disabling that
    /// loop left all 75 tests across three modules green.
    #[tokio::test]
    async fn an_observed_delete_is_applied_even_under_an_event_scope() {
        // This test writes `files` rows and then parses from them. Excluded
        // against the version-rescan sweep, which deletes them database-wide.
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("demo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();

        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "demo", &repo.to_string_lossy())
            .await
            .unwrap();
        // As a scan leaves it: the repo folder carries a `repositories`
        // row. `process_git_folder` records membership against that row,
        // so a fixture without one is a state production never produces.
        sensei_store::pg_store::test_support::give_folder_a_repository(ctx.pg(), &fid, "demo")
            .await
            .unwrap();
        ctx.pg()
            .seed_node(&fid, "function", "doomed", "src/gone.rs", None, None, None, None)
            .await
            .unwrap();

        let repo_path = repo.to_string_lossy().to_string();
        let scoped = Task::new(TaskKind::ProcessGitFolder, &repo_path, "").with_scope(
            crate::tasks::Scope::Events {
                changed: vec![],
                deleted: vec![repo.join("src/gone.rs")],
            },
        );
        super::process_git_folder(&ctx, &scoped).await.unwrap();

        let (alive,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.nodes WHERE folder_id=$1 AND name='doomed'",
        )
        .bind(fid)
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(alive, 0, "an OBSERVED delete must be applied — something watched it happen");
    }

    /// THE CYCLE ACTUALLY PRODUCES A GRAPH.
    ///
    /// The enqueue-shape test above asserts that tasks appear; it cannot see
    /// whether running them indexes anything. This drives the gate's own output
    /// through `process_file` and asserts NODES EXIST — the only claim that
    /// distinguishes a working pipeline from one that silently indexes nothing.
    #[tokio::test]
    async fn the_gate_fans_out_file_tasks_that_actually_index() {
        // This test writes `files` rows and then parses from them. Excluded
        // against the version-rescan sweep, which deletes them database-wide.
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("demo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn alpha() {}\n").unwrap();

        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "demo", &repo.to_string_lossy())
            .await
            .unwrap();
        // As a scan leaves it: the repo folder carries a `repositories`
        // row. `process_git_folder` records membership against that row,
        // so a fixture without one is a state production never produces.
        sensei_store::pg_store::test_support::give_folder_a_repository(ctx.pg(), &fid, "demo")
            .await
            .unwrap();

        let repo_path = repo.to_string_lossy().to_string();
        super::process_git_folder(&ctx, &Task::new(TaskKind::ProcessGitFolder, &repo_path, ""))
            .await
            .unwrap();
        // BEFORE any parse, two things must hold, and they are asserted as
        // PROPERTIES rather than as a magic fingerprint value.
        //
        // The row must EXIST — that is the stage-3 barrier, and it is what lets
        // node persistence fail closed on a missing one (R13). And the file must
        // be listed unparsed, so the gate actually fans it out.
        //
        // This used to pin `(BARRIER_MTIME, BARRIER_HASH)`, on the reasoning that
        // a row bearing its true fingerprint "reads as UNCHANGED next pass and the
        // file is never indexed". That reasoning was wrong: `list_unparsed_files`
        // selects on `parsed_at IS NULL`, never on the hash, so a new row is fanned
        // out whatever fingerprint it carries. Pinning the sentinel instead locked
        // in a write that reset `parsed_at` on every rescan — see
        // `a_second_scan_of_an_unchanged_repo_keeps_the_parse_state`.
        let (mtime, hash): (i64, String) = sqlx_core::query_as::query_as(
            "SELECT mtime, content_hash FROM sensei.files WHERE folder_id=$1 AND file_path=$2",
        )
        .bind(fid)
        .bind("src/lib.rs")
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert!(
            mtime > 0 && !hash.is_empty(),
            "a readable source row must carry its REAL fingerprint, so an unchanged \
             file keeps its parse next pass; got ({mtime}, {hash:?})"
        );
        assert!(
            ctx.pg().list_unparsed_files(&fid).await.unwrap().iter().any(|p| p == "src/lib.rs"),
            "the barrier row exists but the gate will not fan it out — the file is \
             never indexed"
        );

        super::process_repo_files(&ctx, &Task::new(TaskKind::ProcessRepoFiles, &repo_path, ""))
            .await
            .unwrap();

        // Run every ProcessFile the gate produced, exactly as the executor would.
        let file_tasks: Vec<_> = ctx
            .queue
            .snapshot()
            .await
            .into_iter()
            .filter(|(k, _, _)| *k == TaskKind::ProcessFile)
            .collect();
        assert!(!file_tasks.is_empty(), "the gate fanned out no file tasks");
        for (_, folder_path, path) in &file_tasks {
            super::super::process_file(&ctx, &Task::new(TaskKind::ProcessFile, folder_path, path))
                .await
                .unwrap();
        }

        let (nodes,): (i64,) =
            sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.nodes WHERE folder_id = $1")
                .bind(fid)
                .fetch_one(ctx.pg().pool())
                .await
                .unwrap();
        assert!(nodes > 0, "the cycle produced NO nodes — the file was never indexed");

        // The stage-3 BARRIER SENTINEL, not a real fingerprint. A row bearing
        // the true mtime reads as UNCHANGED next pass and the file is never
        // indexed — the defect commit 8d488e2a fixed once already.

        // And the work list must EMPTY, or every later scan re-fans the same file.
        let still_unparsed = ctx.pg().list_unparsed_files(&fid).await.unwrap();
        assert!(
            still_unparsed.is_empty(),
            "an indexed file is still listed unparsed, so it is re-enqueued for ever: {still_unparsed:?}"
        );
    }

    /// **THE COMPILE IS ITS OWN TASK, AHEAD OF THE FILES.** A language's
    /// compiler runs over a whole project for minutes; inside a file task the
    /// 180s watchdog abandoned it, which dropped the compile, and the next file
    /// started it again — for ever. So the gate enqueues ONE `CompileProjects`
    /// per repository and every file task waits on it.
    ///
    /// Mutations that must break this: drop the enqueue; drop `blocked_by` on a
    /// file task.
    #[tokio::test]
    async fn every_file_task_waits_on_one_compile_of_the_repository() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let name = format!("compiled-{}", uuid::Uuid::new_v4().simple());
        let repo = t.path().join(&name);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"compiled\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub mod a;\npub fn f() {}\n").unwrap();
        std::fs::write(repo.join("src/a.rs"), "pub fn g() { crate::f(); }\n").unwrap();
        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", &name, &repo.to_string_lossy())
            .await
            .unwrap();
        sensei_store::pg_store::test_support::give_folder_a_repository(ctx.pg(), &fid, &name)
            .await
            .unwrap();
        let repo_path = repo.to_string_lossy().to_string();
        super::process_git_folder(&ctx, &Task::new(TaskKind::ProcessGitFolder, &repo_path, ""))
            .await
            .unwrap();
        super::process_repo_files(&ctx, &Task::new(TaskKind::ProcessRepoFiles, &repo_path, ""))
            .await
            .unwrap();

        let full = ctx.queue.snapshot_tasks().await;
        let compiles: Vec<_> =
            full.iter().filter(|t| t.kind == TaskKind::CompileProjects).collect();
        assert_eq!(compiles.len(), 1, "one compile per repository scan");
        let files: Vec<_> = full.iter().filter(|t| t.kind == TaskKind::ProcessFile).collect();
        assert!(!files.is_empty());
        assert!(
            files.iter().all(|f| f.depends_on.contains(&compiles[0].id)),
            "every file task must wait on the compile"
        );

        // The gate fires again while that compile is still waiting (a forced
        // rescan reopens files mid-scan): the compile that covers the files
        // is the one in flight, not a second compile of the same tree.
        super::process_repo_files(&ctx, &Task::new(TaskKind::ProcessRepoFiles, &repo_path, ""))
            .await
            .unwrap();
        let again = ctx.queue.snapshot_tasks().await;
        let compiles_again: Vec<_> =
            again.iter().filter(|t| t.kind == TaskKind::CompileProjects).collect();
        assert_eq!(compiles_again.len(), 1, "a gate firing again shares the compile in flight");
    }

    /// **ONLY THE CODE THE REPOSITORY OWNS IS INDEXED.** A file its
    /// `.gitattributes` marks `linguist-vendored` or `linguist-generated`, or
    /// whose head says a tool wrote it, is recorded with that reason and never
    /// parsed — and a file that BECOMES so sheds the nodes it had.
    ///
    /// Mutations that must break this: skip the attributes; skip the header
    /// sniff; drop the node deletion on a skip.
    #[tokio::test]
    async fn vendored_and_generated_code_is_recorded_and_never_indexed() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let name = format!("owned-{}", uuid::Uuid::new_v4().simple());
        let repo = t.path().join(&name);
        for dir in [".git", "src", "vendor/lib", "gen"] {
            std::fs::create_dir_all(repo.join(dir)).unwrap();
        }
        std::fs::write(
            repo.join("pyproject.toml"),
            "[project]\nname = \"owned\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(repo.join("src/app.py"), "def run():\n    return 1\n").unwrap();
        std::fs::write(repo.join("vendor/lib/x.py"), "def borrowed():\n    return 2\n").unwrap();
        std::fs::write(
            repo.join("src/schema.py"),
            "# @generated by schemagen\ndef made():\n    return 3\n",
        )
        .unwrap();
        std::fs::write(repo.join("gen/table.py"), "def tabled():\n    return 4\n").unwrap();
        std::fs::write(repo.join("gen/model.py"), "def modeled():\n    return 5\n").unwrap();
        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", &name, &repo.to_string_lossy())
            .await
            .unwrap();
        sensei_store::pg_store::test_support::give_folder_a_repository(ctx.pg(), &fid, &name)
            .await
            .unwrap();
        let repo_path = repo.to_string_lossy().to_string();
        let scan = || async {
            super::process_git_folder(&ctx, &Task::new(TaskKind::ProcessGitFolder, &repo_path, ""))
                .await
                .unwrap();
        };

        // Parsed once, before anything marks it: the vendored file has nodes.
        scan().await;
        let vendored = repo.join("vendor/lib/x.py").to_string_lossy().to_string();
        crate::tasks::handlers::process_file(
            &ctx,
            &Task::for_file(TaskKind::ProcessFile, &repo_path, &vendored),
        )
        .await
        .unwrap();
        let nodes_of = |rel: &'static str| {
            let pool = ctx.pg().pool().clone();
            async move {
                let (n,): (i64,) = sqlx_core::query_as::query_as(
                    "SELECT count(*) FROM sensei.nodes n JOIN sensei.files f ON f.id = n.file_id
                      WHERE f.folder_id = $1 AND f.file_path = $2",
                )
                .bind(fid)
                .bind(rel)
                .fetch_one(&pool)
                .await
                .unwrap();
                n
            }
        };
        assert!(nodes_of("vendor/lib/x.py").await > 0, "precondition: the file was indexed");

        std::fs::write(
            repo.join(".gitattributes"),
            "vendor/** linguist-vendored\ngen/*.py linguist-generated=true\ngen/table.py -linguist-generated\n",
        )
        .unwrap();
        scan().await;

        let reason = |rel: &'static str| {
            let pool = ctx.pg().pool().clone();
            async move {
                let (r,): (Option<String>,) = sqlx_core::query_as::query_as(
                    "SELECT skip_reason::text FROM sensei.files WHERE folder_id = $1 AND file_path = $2",
                )
                .bind(fid)
                .bind(rel)
                .fetch_one(&pool)
                .await
                .unwrap();
                r
            }
        };
        assert_eq!(reason("src/app.py").await, None);
        assert_eq!(reason("vendor/lib/x.py").await.as_deref(), Some("vendored"));
        assert_eq!(reason("src/schema.py").await.as_deref(), Some("generated"), "by its header");
        assert_eq!(reason("gen/model.py").await.as_deref(), Some("generated"), "by its attribute");
        assert_eq!(reason("gen/table.py").await, None, "a later line unsets the attribute");
        assert_eq!(
            nodes_of("vendor/lib/x.py").await,
            0,
            "a file that became vendored sheds its nodes"
        );
    }

    /// A gate with nothing unparsed compiles nothing: a compile exists for the
    /// files that wait on it.
    #[tokio::test]
    async fn a_gate_with_no_files_to_parse_compiles_nothing() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let name = format!("parsed-{}", uuid::Uuid::new_v4().simple());
        let repo = t.path().join(&name);
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("README.txt"), "no source here\n").unwrap();
        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", &name, &repo.to_string_lossy())
            .await
            .unwrap();
        sensei_store::pg_store::test_support::give_folder_a_repository(ctx.pg(), &fid, &name)
            .await
            .unwrap();
        let repo_path = repo.to_string_lossy().to_string();
        super::process_repo_files(&ctx, &Task::new(TaskKind::ProcessRepoFiles, &repo_path, ""))
            .await
            .unwrap();
        let compiles = ctx
            .queue
            .snapshot_tasks()
            .await
            .into_iter()
            .filter(|t| t.kind == TaskKind::CompileProjects && t.folder_path == repo_path)
            .count();
        assert_eq!(compiles, 0);
    }

    /// **A DBD DESIGN'S DETAIL LANDS ON THE NODES THE WALK WROTE (#251).** The
    /// scan fans out an `ImportDbdSchema` per `design.yaml`; run after the file
    /// tasks, it fills the schema store for the tables the SQL walk declared —
    /// on those nodes, with their spans, and without minting any of its own.
    ///
    /// Mutations that must break this: drop the enqueue; take the package from
    /// anything but the manifest (the fqns stop meeting, the import mints stubs).
    #[tokio::test]
    async fn a_dbd_design_lands_its_detail_on_the_walked_nodes() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        // A name of its own: the scan resolves the WORKSPACE by the repo's name, and
        // a fixed name would share one workspace with every earlier run's folders.
        let shop = format!("shop-{}", uuid::Uuid::new_v4().simple());
        let repo = t.path().join(&shop);
        let ddl = repo.join("database/ddl/table/app");
        std::fs::create_dir_all(&ddl).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(
            repo.join("database/design.yaml"),
            "project:\n  name: shopdb\nsource:\n  dialect: postgresql\nschemas:\n  - app\n",
        )
        .unwrap();
        std::fs::write(
            ddl.join("customers.ddl"),
            "set search_path to app;\n\ncreate table if not exists app.customers (\n  id uuid primary key\n);\n",
        )
        .unwrap();
        std::fs::write(
            ddl.join("orders.ddl"),
            "set search_path to app;\n\ncreate table if not exists app.orders (\n  id uuid primary key\n, customer_id uuid not null \
             references app.customers(id) on delete cascade\n);\n",
        )
        .unwrap();

        std::fs::create_dir_all(repo.join("database/ddl/view/app")).unwrap();
        std::fs::write(
            repo.join("database/ddl/view/app/order_count.ddl"),
            "set search_path to app;\n\ncreate or replace view app.order_count as\nselect count(*) as n from app.orders;\n",
        )
        .unwrap();
        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", &shop, &repo.to_string_lossy())
            .await
            .unwrap();
        sensei_store::pg_store::test_support::give_folder_a_repository(ctx.pg(), &fid, &shop)
            .await
            .unwrap();
        let repo_path = repo.to_string_lossy().to_string();
        super::process_git_folder(&ctx, &Task::new(TaskKind::ProcessGitFolder, &repo_path, ""))
            .await
            .unwrap();
        super::process_repo_files(&ctx, &Task::new(TaskKind::ProcessRepoFiles, &repo_path, ""))
            .await
            .unwrap();

        let tasks = ctx.queue.snapshot().await;
        for (_, folder_path, path) in tasks.iter().filter(|(k, _, _)| *k == TaskKind::ProcessFile) {
            super::super::process_file(&ctx, &Task::new(TaskKind::ProcessFile, folder_path, path))
                .await
                .unwrap();
        }
        let imports: Vec<_> =
            tasks.iter().filter(|(k, _, _)| *k == TaskKind::ImportDbdSchema).collect();
        assert_eq!(imports.len(), 1, "one import per design.yaml: {tasks:?}");
        assert_eq!(imports[0].2, "database/design.yaml");
        // ORDER: the import waits on every file task, and the terminal barrier
        // waits on the import — before the walk it would describe stubs, and a
        // folder must not read `indexed` while its schema is still pending.
        let full = ctx.queue.snapshot_tasks().await;
        let files: Vec<u64> =
            full.iter().filter(|t| t.kind == TaskKind::ProcessFile).map(|t| t.id).collect();
        let import = full.iter().find(|t| t.kind == TaskKind::ImportDbdSchema).unwrap();
        assert!(
            !files.is_empty() && files.iter().all(|f| import.depends_on.contains(f)),
            "the import must wait on every file task: {:?} vs {files:?}",
            import.depends_on
        );
        assert!(
            full.iter()
                .any(|t| t.kind == TaskKind::DetectCommunities && t.depends_on.contains(&import.id)),
            "the terminal barrier must wait on the import"
        );

        let nodes = |pg: &sensei_store::pg_store::PgStore| {
            let pg = pg.clone();
            async move {
                let (n,): (i64,) = sqlx_core::query_as::query_as(
                    "SELECT count(*) FROM sensei.nodes WHERE folder_id = $1",
                )
                .bind(fid)
                .fetch_one(pg.pool())
                .await
                .unwrap();
                n
            }
        };
        let walked = nodes(ctx.pg()).await;
        let (_, folder_path, path) = imports[0];
        super::super::import_dbd_schema(
            &ctx,
            &Task::new(TaskKind::ImportDbdSchema, folder_path, path),
        )
        .await
        .unwrap();
        assert_eq!(nodes(ctx.pg()).await, walked, "the import minted no node of its own");

        let detail = ctx.pg().schema_detail(&fid).await.unwrap();
        let names: Vec<&str> = detail.iter().map(|e| e.fqn.as_str()).collect();
        assert_eq!(
            names,
            [
                "sql·shopdb·app·customers·item",
                "sql·shopdb·app·order_count·item",
                "sql·shopdb·app·orders·item"
            ]
        );
        let orders = &detail[2];
        assert_eq!(orders.columns.len(), 2);
        assert_eq!(orders.refs.len(), 1, "the key is placed: {:?}", orders.refs);
        assert_eq!(orders.refs[0].to, "sql·shopdb·app·customers·item");
        let (spanned,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.schema_entities se JOIN sensei.nodes n ON n.id = se.node_id
              WHERE n.folder_id = $1 AND n.line_start IS NOT NULL",
        )
        .bind(fid)
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(spanned, 3, "the detail hangs off the walked nodes, spans and all");

        // THE READ SIDE (step 5): the workspace's payload, as the Schema diagram
        // gets it — the view's read of `orders` comes from the GRAPH's edge.
        let (workspace,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "SELECT workspace_id FROM sensei.folder_workspaces WHERE folder_id = $1",
        )
        .bind(fid)
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        let folders = ctx.pg().schema_folders_of_workspace(&workspace).await.unwrap();
        // The repo's directory folders are placed in the workspace too; the nodes
        // hang off the REPO folder, which must be among them.
        assert!(folders.contains(&fid), "{folders:?} misses the repo folder {fid}");
        let (entities, deps) = tokio::try_join!(
            ctx.pg().schema_detail_in(&folders),
            ctx.pg().schema_deps_in(&folders)
        )
        .unwrap();
        let payload = crate::analysis::schema_model::assemble(&entities, &deps).unwrap();
        let json = serde_json::to_value(&payload).unwrap();
        assert_eq!(json["tables"].as_array().unwrap().len(), 2, "{json}");
        assert_eq!(json["entities"][0]["name"], "order_count");
        assert_eq!(json["entities"][0]["kind"], "view");
        assert_eq!(
            json["refs"][0],
            serde_json::json!({ "from": { "s": "app", "t": "orders", "c": "customer_id" },
                                "to": { "s": "app", "t": "customers", "c": "id" },
                                "action": "cascade" })
        );
        // dbd's own `deps` carry a TABLE's references too (437 of this repo's
        // 793), so the key's table-level edge belongs here; and a call to a
        // built-in is an endpoint no node stands for — dimmed, never dropped.
        assert_eq!(
            json["deps"],
            serde_json::json!([
                { "from": { "s": "app", "n": "order_count" }, "to": { "s": "app", "n": "orders" },
                  "kind": "reads" },
                { "from": { "s": "app", "n": "order_count" }, "to": { "s": "app", "n": "count" },
                  "kind": "calls", "unresolved": true },
                { "from": { "s": "app", "n": "orders" }, "to": { "s": "app", "n": "customers" },
                  "kind": "reads" }
            ]),
            "the view's read and the key's table edge placed; the built-in dimmed"
        );
    }

    /// **AN EF CORE MAPPING LANDS IN THE SCHEMA STORE (#251 §7c).** A .NET
    /// repository gets a `DeriveOrmSchema` behind its file tasks; run, it fills
    /// the store with the tables the `DbContext` maps — names stated by
    /// `ToTable`, the provider's default schema where nothing states one, and the
    /// keys between them.
    ///
    /// Mutations that must break this: drop the enqueue; skip the provider read
    /// (the convention tables are then skipped, not filed under `dbo`).
    #[tokio::test]
    async fn an_ef_core_mapping_lands_in_the_schema_store() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let name = format!("store-{}", uuid::Uuid::new_v4().simple());
        let repo = t.path().join(&name);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(
            repo.join("src/Store.csproj"),
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <ItemGroup>
    <PackageReference Include="Microsoft.EntityFrameworkCore.SqlServer" Version="8.0.0" />
  </ItemGroup>
</Project>
"#,
        )
        .unwrap();
        std::fs::write(
            repo.join("src/StoreContext.cs"),
            r#"namespace Store;
public class StoreContext : DbContext {
    public DbSet<Order> Orders { get; set; }
    public DbSet<Customer> Customers { get; set; }
    protected override void OnModelCreating(ModelBuilder modelBuilder) {
        modelBuilder.Entity<Order>().ToTable("orders", "ops");
    }
}
"#,
        )
        .unwrap();
        std::fs::write(
            repo.join("src/Entities.cs"),
            r#"namespace Store;
public class Order { public int Id { get; set; } public Customer Customer { get; set; } public int CustomerId { get; set; } }
public class Customer { public int Id { get; set; } public string Name { get; set; } }
"#,
        )
        .unwrap();

        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", &name, &repo.to_string_lossy())
            .await
            .unwrap();
        sensei_store::pg_store::test_support::give_folder_a_repository(ctx.pg(), &fid, &name)
            .await
            .unwrap();
        let repo_path = repo.to_string_lossy().to_string();
        super::process_git_folder(&ctx, &Task::new(TaskKind::ProcessGitFolder, &repo_path, ""))
            .await
            .unwrap();
        // The manifests first, as the gate orders them: the provider comes from
        // the .csproj's package references.
        for (_, folder_path, path) in ctx
            .queue
            .snapshot()
            .await
            .into_iter()
            .filter(|(k, _, _)| *k == TaskKind::ProcessManifest)
        {
            super::process_manifest(
                &ctx,
                &Task::new(TaskKind::ProcessManifest, &folder_path, &path),
            )
            .await
            .unwrap();
        }
        super::process_repo_files(&ctx, &Task::new(TaskKind::ProcessRepoFiles, &repo_path, ""))
            .await
            .unwrap();
        let tasks = ctx.queue.snapshot_tasks().await;
        for file in tasks.iter().filter(|t| t.kind == TaskKind::ProcessFile) {
            super::super::process_file(
                &ctx,
                &Task::new(TaskKind::ProcessFile, &file.folder_path, &file.path),
            )
            .await
            .unwrap();
        }
        let derive = tasks.iter().find(|t| t.kind == TaskKind::DeriveOrmSchema).expect("enqueued");
        let files: Vec<u64> =
            tasks.iter().filter(|t| t.kind == TaskKind::ProcessFile).map(|t| t.id).collect();
        assert!(!files.is_empty() && files.iter().all(|f| derive.depends_on.contains(f)));
        assert!(
            tasks.iter().any(|t| t.kind == TaskKind::DetectCommunities && t.depends_on.contains(&derive.id)),
            "the barrier waits on the derivation"
        );

        super::super::derive_orm_schema(
            &ctx,
            &Task::new(TaskKind::DeriveOrmSchema, &repo_path, ""),
        )
        .await
        .unwrap();
        // THE BARRIER RUNS AFTER IT, as in production, and its GC collects
        // orphan stubs — which an ORM's file-less table nodes look like. Seen
        // live: 9 EF tables written, then deleted by this step (#251 7d).
        super::super::detect_communities(
            &ctx,
            &Task::new(TaskKind::DetectCommunities, &repo_path, ""),
        )
        .await
        .unwrap();
        let detail = ctx.pg().schema_detail(&fid).await.unwrap();
        let shape: Vec<(String, String, String)> =
            detail.iter().map(|e| (e.fqn.clone(), e.db_schema.clone(), e.naming.clone())).collect();
        assert_eq!(
            shape,
            [
                ("sql·Store·dbo·Customers·item".into(), "dbo".into(), "convention".into()),
                ("sql·Store·ops·orders·item".into(), "ops".into(), "stated".into()),
            ],
            "ToTable names orders; Customers is the DbSet's name under SQL Server's dbo"
        );
        let orders = &detail[1];
        assert_eq!(orders.source, "ef_core");
        assert_eq!(
            orders.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["Id", "CustomerId"]
        );
        assert_eq!(orders.refs.len(), 1, "the key to Customers is placed: {:?}", orders.refs);
        assert_eq!(orders.refs[0].to, "sql·Store·dbo·Customers·item");
    }

    /// A SECOND scan of an unchanged repository must leave the parse state alone.
    ///
    /// This is the one the index actually broke on. `process_git_folder` runs far
    /// more often than a person scans: the reconcile tick, every watcher batch,
    /// and every FSEvents overflow — and a `cargo build` writing into `target/`
    /// overflows FSEvents reliably. Measured on this machine 2026-09-30: it fired
    /// four times in twenty-five minutes for one repository.
    ///
    /// So when the structure pass wrote the barrier sentinel over EVERY row, an
    /// already-parsed file went `content_hash = '<real>'` → `''`, the upsert saw
    /// `IS DISTINCT FROM`, and `parsed_at` was reset. The whole repository
    /// returned to unparsed on every pass. Sensei reached 1,746 of 1,757 files
    /// and went back to 0; machine-wide, 55,501 files sat at the sentinel and
    /// could never converge.
    ///
    /// Mutation that must break this test: restore
    /// `upsert_file_row(.., BARRIER_MTIME, BARRIER_HASH, None)` on the
    /// barrier-seed branch of `write_file_rows`.
    #[tokio::test]
    async fn a_second_scan_of_an_unchanged_repo_keeps_the_parse_state() {
        // This test writes `files` rows and then parses from them. Excluded
        // against the version-rescan sweep, which deletes them database-wide.
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("steady");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"steady\"\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn alpha() {}\n").unwrap();

        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "steady", &repo.to_string_lossy())
            .await
            .unwrap();
        // As a scan leaves it: the repo folder carries a `repositories`
        // row. `process_git_folder` records membership against that row,
        // so a fixture without one is a state production never produces.
        sensei_store::pg_store::test_support::give_folder_a_repository(ctx.pg(), &fid, "steady")
            .await
            .unwrap();
        let repo_path = repo.to_string_lossy().to_string();

        // Full cycle once: structure → gate → parse.
        super::process_git_folder(&ctx, &Task::new(TaskKind::ProcessGitFolder, &repo_path, ""))
            .await
            .unwrap();
        super::process_repo_files(&ctx, &Task::new(TaskKind::ProcessRepoFiles, &repo_path, ""))
            .await
            .unwrap();
        let file_tasks: Vec<_> = ctx
            .queue
            .snapshot()
            .await
            .into_iter()
            .filter(|(k, _, _)| *k == TaskKind::ProcessFile)
            .collect();
        for (_, folder_path, path) in &file_tasks {
            super::super::process_file(&ctx, &Task::new(TaskKind::ProcessFile, folder_path, path))
                .await
                .unwrap();
        }
        assert!(
            ctx.pg().list_unparsed_files(&fid).await.unwrap().is_empty(),
            "precondition: the first cycle must leave nothing unparsed"
        );

        // NOTHING CHANGES ON DISK. Scan the structure again, as the watcher does.
        super::process_git_folder(&ctx, &Task::new(TaskKind::ProcessGitFolder, &repo_path, ""))
            .await
            .unwrap();

        let unparsed = ctx.pg().list_unparsed_files(&fid).await.unwrap();
        assert!(
            unparsed.is_empty(),
            "a rescan of an UNCHANGED repo reset the parse state — the index can never \
             converge, because this runs on every build: {unparsed:?}"
        );
    }

    /// `live` rides the index chain the way `force` does: a live repository
    /// scan hands it to its manifests and gate, and the gate to every file and
    /// compile it fans out. A hop that drops it sends an agent's edit to the
    /// back of the bulk band.
    ///
    /// Breaking mutations: drop the flag in `enqueue_manifest_gate`, or on the
    /// `ProcessFile` / `CompileProjects` that `process_repo_files` enqueues.
    /// 3.3: the bottom core of a store is its `main` commit, extracted beside
    /// the repository (never in it), recorded as a `core` folder carrying the
    /// repository, store, branch and commit, and indexed by the same chain a
    /// checkout uses — its file rows written, its gate queued. A second build of
    /// the same commit does nothing.
    ///
    /// Breaking mutations: extract the working tree instead of the commit;
    /// index the core as a checkout (minting a workspace); rebuild an unchanged
    /// core.
    #[tokio::test]
    async fn a_store_builds_its_main_core_beside_the_repository() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("corerepo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let git = |args: &[&str]| {
            let out =
                std::process::Command::new("git").args(args).current_dir(&repo).output().unwrap();
            assert!(out.status.success(), "git {args:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"corerepo\"\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn at_commit() {}\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "a"]);
        let commit = git(&["rev-parse", "HEAD"]);
        std::fs::write(repo.join("src/lib.rs"), "pub fn uncommitted() {}\n").unwrap();

        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "core", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "corerepo", &repo.to_string_lossy())
            .await
            .unwrap();
        sensei_store::pg_store::test_support::give_folder_a_repository(ctx.pg(), &fid, "corerepo")
            .await
            .unwrap();
        let store = std::fs::canonicalize(repo.join(".git")).unwrap();
        ctx.pg().set_folder_git_common_dir(&fid, &store.to_string_lossy()).await.unwrap();
        let repository = ctx.pg().repository_id_for_folder(&fid).await.unwrap().unwrap();
        let cores = t.path().join("cores");
        let repo_path = repo.to_string_lossy().to_string();

        super::build_core_into(&ctx, &Task::new(TaskKind::BuildCore, &repo_path, ""), &cores)
            .await
            .unwrap();

        let core_dir = cores.join(repository.to_string()).join("main");
        assert_eq!(
            std::fs::read_to_string(core_dir.join("src/lib.rs")).unwrap(),
            "pub fn at_commit() {}\n",
            "the commit's tree, not the working tree"
        );
        let core_path = core_dir.to_string_lossy().to_string();
        let (kind, branch, core_commit, repo_of): (
            String,
            Option<String>,
            Option<String>,
            Option<uuid::Uuid>,
        ) = sqlx_core::query_as::query_as(
            "SELECT kind::text, branch, props->>'core_commit', repository_id
                   FROM sensei.folders WHERE abs_path = $1",
        )
        .bind(&core_path)
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(
            (kind.as_str(), branch.as_deref(), core_commit.as_deref(), repo_of),
            ("core", Some("main"), Some(commit.as_str()), Some(repository))
        );
        let core_fid = sensei_model::util::json_uuid(
            &ctx.pg().get_repo_by_path(&core_path).await.unwrap().unwrap()["id"],
        )
        .unwrap();
        let rows = ctx.pg().list_scan_state(&core_fid).await.unwrap();
        assert!(rows.iter().any(|(p, _)| p == "src/lib.rs"), "file rows written: {rows:?}");
        let queued = ctx.queue.snapshot_tasks().await;
        assert!(
            queued
                .iter()
                .any(|t| t.kind == TaskKind::ProcessRepoFiles && t.folder_path == core_path),
            "the core's index chain is queued"
        );

        let before = queued.len();
        super::build_core_into(&ctx, &Task::new(TaskKind::BuildCore, &repo_path, ""), &cores)
            .await
            .unwrap();
        assert_eq!(
            ctx.queue.snapshot_tasks().await.len(),
            before,
            "an unchanged core is left alone"
        );
        ctx.pg().remove_watch_root(&root_id).await.ok();
    }

    /// EVERY EDGE BELONGS TO ITS CHECKOUT ROOT, never to a subfolder. The code
    /// graph views look edges up per checkout root (`workspace_code_checkouts`);
    /// an edge written against a subfolder would vanish from every diagram.
    /// Indexed through the real handlers, with source in nested folders.
    ///
    /// Breaking mutation: write a file's edges against its own subfolder.
    #[tokio::test]
    async fn every_edge_belongs_to_the_checkout_root() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("edgeowner");
        std::fs::create_dir_all(repo.join("src/deep/er")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"edgeowner\"\n").unwrap();
        std::fs::write(
            repo.join("src/lib.rs"),
            "pub mod deep;\npub fn top() { deep::er::low(); }\n",
        )
        .unwrap();
        std::fs::write(repo.join("src/deep/mod.rs"), "pub mod er;\n").unwrap();
        std::fs::write(repo.join("src/deep/er/mod.rs"), "pub fn low() {}\n").unwrap();
        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "eo", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "edgeowner", &repo.to_string_lossy())
            .await
            .unwrap();
        sensei_store::pg_store::test_support::give_folder_a_repository(ctx.pg(), &fid, "edgeowner")
            .await
            .unwrap();
        let repo_path = repo.to_string_lossy().to_string();
        super::process_git_folder(&ctx, &Task::new(TaskKind::ProcessGitFolder, &repo_path, ""))
            .await
            .unwrap();
        super::process_repo_files(&ctx, &Task::new(TaskKind::ProcessRepoFiles, &repo_path, ""))
            .await
            .unwrap();
        for task in ctx.queue.snapshot_tasks().await {
            if task.kind == TaskKind::ProcessFile && task.folder_path == repo_path {
                super::super::process::process_file(&ctx, &task).await.unwrap();
            }
        }

        let owners: Vec<(String, i64)> = sqlx_core::query_as::query_as(
            "SELECT f.kind::text, count(*) FROM sensei.edges e JOIN sensei.folders f ON f.id = e.folder_id
              WHERE f.root_id = $1 GROUP BY 1",
        )
        .bind(root_id)
        .fetch_all(ctx.pg().pool())
        .await
        .unwrap();
        assert!(!owners.is_empty(), "the fixture wrote edges");
        assert!(
            owners.iter().all(|(kind, _)| kind == "git"),
            "every edge belongs to the checkout root: {owners:?}"
        );
        ctx.pg().remove_watch_root(&root_id).await.ok();
    }

    /// A live fan-out queues its parses unblocked by the compile: each parse
    /// asks for a current compile itself and goes provisional without one
    /// (add-two-phase-placement D1). A scan keeps the block, so a file is parsed
    /// once, with its compile.
    ///
    /// Breaking mutation: block every parse on the compile, or none.
    #[tokio::test]
    async fn only_a_scan_blocks_its_parses_on_the_compile() {
        for live in [true, false] {
            let ctx = make_ctx().await;
            let t = tempfile::tempdir().unwrap();
            let repo = t.path().join("blockcheck");
            std::fs::create_dir_all(repo.join("src")).unwrap();
            std::fs::create_dir_all(repo.join(".git")).unwrap();
            std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"blockcheck\"\n").unwrap();
            std::fs::write(repo.join("src/lib.rs"), "pub fn alpha() {}\n").unwrap();
            let root_id = ctx
                .pg()
                .add_watch_root(&t.path().to_string_lossy(), "bc", &serde_json::json!([]))
                .await
                .unwrap();
            let fid = ctx
                .pg()
                .upsert_repo_kind(&root_id, "git", "blockcheck", &repo.to_string_lossy())
                .await
                .unwrap();
            sensei_store::pg_store::test_support::give_folder_a_repository(
                ctx.pg(),
                &fid,
                "blockcheck",
            )
            .await
            .unwrap();
            let repo_path = repo.to_string_lossy().to_string();
            super::process_git_folder(
                &ctx,
                &Task::new(TaskKind::ProcessGitFolder, &repo_path, "").live(live),
            )
            .await
            .unwrap();
            let gate = ctx
                .queue
                .snapshot_tasks()
                .await
                .into_iter()
                .find(|t| t.kind == TaskKind::ProcessRepoFiles && t.folder_path == repo_path)
                .expect("a gate");
            super::process_repo_files(&ctx, &gate).await.unwrap();
            let tasks = ctx.queue.snapshot_tasks().await;
            let compile = tasks
                .iter()
                .find(|t| t.kind == TaskKind::CompileProjects && t.folder_path == repo_path)
                .map(|t| t.id)
                .expect("the compile still runs");
            let files: Vec<_> = tasks
                .iter()
                .filter(|t| t.kind == TaskKind::ProcessFile && t.folder_path == repo_path)
                .collect();
            assert!(!files.is_empty());
            for f in files {
                assert_eq!(
                    f.depends_on.contains(&compile),
                    !live,
                    "live={live}: a parse is blocked on the compile only in a scan"
                );
            }
            ctx.pg().remove_watch_root(&root_id).await.ok();
        }
    }

    #[tokio::test]
    async fn a_live_repository_scan_hands_live_to_every_task_it_fans_out() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("livechain");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"livechain\"\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn alpha() {}\n").unwrap();
        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "lc", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "livechain", &repo.to_string_lossy())
            .await
            .unwrap();
        sensei_store::pg_store::test_support::give_folder_a_repository(ctx.pg(), &fid, "livechain")
            .await
            .unwrap();
        let repo_path = repo.to_string_lossy().to_string();

        super::process_git_folder(
            &ctx,
            &Task::new(TaskKind::ProcessGitFolder, &repo_path, "").live(true),
        )
        .await
        .unwrap();
        let queued = |kind: TaskKind| {
            let ctx = &ctx;
            let repo_path = repo_path.clone();
            async move {
                ctx.queue
                    .snapshot_tasks()
                    .await
                    .into_iter()
                    .filter(|t| t.kind == kind && t.folder_path == repo_path)
                    .collect::<Vec<_>>()
            }
        };
        let gate = queued(TaskKind::ProcessRepoFiles).await;
        assert_eq!(gate.len(), 1);
        assert!(gate[0].live, "the gate is live");
        let manifests = queued(TaskKind::ProcessManifest).await;
        assert!(!manifests.is_empty() && manifests.iter().all(|t| t.live), "manifests are live");

        super::process_repo_files(&ctx, &gate[0]).await.unwrap();
        let files = queued(TaskKind::ProcessFile).await;
        assert!(!files.is_empty() && files.iter().all(|t| t.live), "file parses are live");
        let compile = queued(TaskKind::CompileProjects).await;
        assert!(compile.iter().all(|t| t.live), "the compile they wait on is live");

        ctx.pg().remove_watch_root(&root_id).await.ok();
    }

    /// `--force` must reach `mark_folder_unparsed` THROUGH THE WHOLE CHAIN.
    ///
    /// Every link was verified in isolation and the force still never fired on the
    /// live daemon, so this asserts the chain end to end rather than any one hop:
    /// a forced `ProcessGitFolder` must hand `force` to the manifest gate, the
    /// gate must hand it to `ProcessRepoFiles`, and that must reopen files a
    /// previous pass already parsed. Any hop dropping the flag looks exactly like
    /// the others from outside — the scan "succeeds" and re-parses nothing.
    ///
    /// Mutation that must break this test: pass `false` instead of `task.force`
    /// to `enqueue_manifest_gate`, or drop the `t.force = force` assignment in it.
    #[tokio::test]
    async fn a_forced_scan_reopens_files_a_previous_pass_already_parsed() {
        // This test writes `files` rows and then parses from them. Excluded
        // against the version-rescan sweep, which deletes them database-wide.
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("forced");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"forced\"\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn alpha() {}\n").unwrap();

        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "forced", &repo.to_string_lossy())
            .await
            .unwrap();
        // As a scan leaves it: the repo folder carries a `repositories`
        // row. `process_git_folder` records membership against that row,
        // so a fixture without one is a state production never produces.
        sensei_store::pg_store::test_support::give_folder_a_repository(ctx.pg(), &fid, "forced")
            .await
            .unwrap();
        let repo_path = repo.to_string_lossy().to_string();

        // Parse everything once.
        super::process_git_folder(&ctx, &Task::new(TaskKind::ProcessGitFolder, &repo_path, ""))
            .await
            .unwrap();
        super::process_repo_files(&ctx, &Task::new(TaskKind::ProcessRepoFiles, &repo_path, ""))
            .await
            .unwrap();
        let file_tasks: Vec<_> = ctx
            .queue
            .snapshot()
            .await
            .into_iter()
            .filter(|(k, _, _)| *k == TaskKind::ProcessFile)
            .collect();
        for (_, folder_path, path) in &file_tasks {
            super::super::process_file(&ctx, &Task::new(TaskKind::ProcessFile, folder_path, path))
                .await
                .unwrap();
        }
        assert!(
            ctx.pg().list_unparsed_files(&fid).await.unwrap().is_empty(),
            "precondition: everything is parsed, so ONLY a force can reopen it"
        );

        // Now the forced pass — entered exactly where `scan_root` enters it.
        super::process_git_folder(
            &ctx,
            &Task::new(TaskKind::ProcessGitFolder, &repo_path, "").forced(true),
        )
        .await
        .unwrap();

        // The gate it enqueued must itself be forced. Run the real task the queue
        // holds, not a hand-built one, or the test proves nothing about the chain.
        //
        // The MOST RECENT gate, by id: the unforced first pass left its own gate
        // in the queue, and taking the first match silently asserted against that
        // one instead — which is how this test first "found" a bug that was its own.
        let gate = ctx
            .queue
            .snapshot_tasks()
            .await
            .into_iter()
            .filter(|t| t.kind == TaskKind::ProcessRepoFiles && t.folder_path == repo_path)
            .max_by_key(|t| t.id)
            .expect("the forced scan enqueued no manifest gate");
        assert!(gate.force, "ProcessGitFolder did not pass `force` to the gate it enqueued");

        super::process_repo_files(&ctx, &gate).await.unwrap();

        let reopened = ctx.pg().list_unparsed_files(&fid).await.unwrap();
        assert!(
            reopened.iter().any(|p| p == "src/lib.rs"),
            "a FORCED scan did not reopen an already-parsed file — `--force` is a no-op: \
             {reopened:?}"
        );
    }

    /// The other half: a file whose bytes DID change must come back as unparsed.
    ///
    /// Stated separately because the fix to the test above could trivially be
    /// "never reset `parsed_at`", which would make a changed file keep a parse
    /// describing bytes that are gone. Both properties have to hold at once, and
    /// only the REAL fingerprint delivers both.
    ///
    /// Mutation that must break this test: drop `content_hash` from the upsert's
    /// `ON CONFLICT` set, or seed the barrier row from the previous hash.
    #[tokio::test]
    async fn a_rescan_reparses_a_file_whose_content_changed() {
        // This test writes `files` rows and then parses from them. Excluded
        // against the version-rescan sweep, which deletes them database-wide.
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("moving");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"moving\"\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn alpha() {}\n").unwrap();

        let root_id = ctx
            .pg()
            .add_watch_root(&t.path().to_string_lossy(), "wt", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "moving", &repo.to_string_lossy())
            .await
            .unwrap();
        // As a scan leaves it: the repo folder carries a `repositories`
        // row. `process_git_folder` records membership against that row,
        // so a fixture without one is a state production never produces.
        sensei_store::pg_store::test_support::give_folder_a_repository(ctx.pg(), &fid, "moving")
            .await
            .unwrap();
        let repo_path = repo.to_string_lossy().to_string();

        super::process_git_folder(&ctx, &Task::new(TaskKind::ProcessGitFolder, &repo_path, ""))
            .await
            .unwrap();
        super::process_repo_files(&ctx, &Task::new(TaskKind::ProcessRepoFiles, &repo_path, ""))
            .await
            .unwrap();
        let file_tasks: Vec<_> = ctx
            .queue
            .snapshot()
            .await
            .into_iter()
            .filter(|(k, _, _)| *k == TaskKind::ProcessFile)
            .collect();
        for (_, folder_path, path) in &file_tasks {
            super::super::process_file(&ctx, &Task::new(TaskKind::ProcessFile, folder_path, path))
                .await
                .unwrap();
        }
        assert!(ctx.pg().list_unparsed_files(&fid).await.unwrap().is_empty());

        // Rewrite the file with DIFFERENT bytes. The mtime gate is second-grained
        // on some filesystems, so the content hash — not the timestamp — has to
        // be what carries this.
        std::fs::write(repo.join("src/lib.rs"), "pub fn alpha() {}\npub fn beta() {}\n").unwrap();

        super::process_git_folder(&ctx, &Task::new(TaskKind::ProcessGitFolder, &repo_path, ""))
            .await
            .unwrap();

        let unparsed = ctx.pg().list_unparsed_files(&fid).await.unwrap();
        assert!(
            unparsed.iter().any(|p| p == "src/lib.rs"),
            "a CHANGED file was not reopened for parsing — its declarations are now \
             stale but counted as decided: {unparsed:?}"
        );
    }

    /// #541 fix 3: the DEFAULT (folder-name) path mints a distinct workspace
    /// for a same-name repo at a non-nested path — the accident that merged
    /// unrelated repos is no longer representable through the scan. A re-scan
    /// still finds its own workspace by path equality.
    #[tokio::test]
    async fn resolve_workspace_mints_distinct_workspace_for_non_nested_same_name_repo() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let uniq = uuid::Uuid::new_v4().simple().to_string();
        let name = format!("ztest-split-{uniq}");
        // Two real dirs, same leaf name, non-nested, no README (default path).
        let repo_a = t.path().join("a").join(&name);
        let repo_b = t.path().join("b").join(&name);
        std::fs::create_dir_all(&repo_a).unwrap();
        std::fs::create_dir_all(&repo_b).unwrap();

        let (w1, created1) =
            crate::tasks::code_index::workspace::resolve_workspace(ctx.pg(), &repo_a, &name)
                .await
                .unwrap();
        assert!(created1, "first repo mints its workspace");
        // The scan links the repo after resolving; mirror that so the second
        // resolve sees the anchor it must not reuse.
        let (fa, _) = sensei_store::pg_store::test_support::create_test_repo_folder(
            ctx.pg(),
            &name,
            &repo_a.to_string_lossy(),
            &format!("test/scan541-{uniq}/a"),
            "git",
        )
        .await;
        ctx.pg().set_folder_workspace(&fa, &w1, "root", None).await.unwrap();

        let (w2, created2) =
            crate::tasks::code_index::workspace::resolve_workspace(ctx.pg(), &repo_b, &name)
                .await
                .unwrap();
        assert!(created2, "non-nested same-name repo must mint, not reuse");
        assert_ne!(w1, w2, "distinct rows for distinct paths");

        let (again, created3) =
            crate::tasks::code_index::workspace::resolve_workspace(ctx.pg(), &repo_a, &name)
                .await
                .unwrap();
        assert_eq!((again, created3), (w1, false), "re-scan finds its own workspace");

        sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = $1")
            .bind(fa)
            .execute(ctx.pg().pool())
            .await
            .unwrap();
        for w in [w1, w2] {
            sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
                .bind(w)
                .execute(ctx.pg().pool())
                .await
                .unwrap();
        }
    }

    /// #541 fix 3 negative: explicit README `workspace:` is OPT-IN grouping —
    /// non-nested repos that DECLARE the same workspace still share it.
    #[tokio::test]
    async fn resolve_workspace_explicit_frontmatter_still_groups_non_nested_repos() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let uniq = uuid::Uuid::new_v4().simple().to_string();
        let group = format!("ztest-group-{uniq}");
        let leaf = format!("proj-{uniq}");
        let repo_a = t.path().join("a").join(&leaf);
        let repo_b = t.path().join("b").join(&leaf);
        std::fs::create_dir_all(&repo_a).unwrap();
        std::fs::create_dir_all(&repo_b).unwrap();
        std::fs::write(repo_a.join("README.md"), format!("---\nworkspace: {group}\n---\n# a\n"))
            .unwrap();
        std::fs::write(repo_b.join("README.md"), format!("---\nworkspace: {group}\n---\n# b\n"))
            .unwrap();

        let (w1, _) =
            crate::tasks::code_index::workspace::resolve_workspace(ctx.pg(), &repo_a, &leaf)
                .await
                .unwrap();
        let (fa, _) = sensei_store::pg_store::test_support::create_test_repo_folder(
            ctx.pg(),
            &leaf,
            &repo_a.to_string_lossy(),
            &format!("test/scan541-{uniq}/a"),
            "git",
        )
        .await;
        ctx.pg().set_folder_workspace(&fa, &w1, "root", None).await.unwrap();

        let (w2, created2) =
            crate::tasks::code_index::workspace::resolve_workspace(ctx.pg(), &repo_b, &leaf)
                .await
                .unwrap();
        assert_eq!(w1, w2, "opt-in grouping survives fix 3");
        assert!(!created2, "the declared workspace is reused, not minted");

        sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = $1")
            .bind(fa)
            .execute(ctx.pg().pool())
            .await
            .unwrap();
        sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
            .bind(w1)
            .execute(ctx.pg().pool())
            .await
            .unwrap();
    }

    /// #19 phase 2.1 precedence: a STORED junction membership (set by
    /// connect/UI) overrides every scan-derived grouping — frontmatter
    /// included — so a user-placed repo stays placed across re-scans.
    #[tokio::test]
    async fn resolve_workspace_prefers_stored_junction_over_frontmatter() {
        let ctx = make_ctx().await;
        let t = tempfile::tempdir().unwrap();
        let uniq = uuid::Uuid::new_v4().simple().to_string();
        let leaf = format!("proj-{uniq}");
        let repo = t.path().join(&leaf);
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            repo.join("README.md"),
            format!("---\nworkspace: fm-{uniq}\n---\n# r\n"),
        )
        .unwrap();

        // The stored placement: workspace Y owns this repository.
        let stored = ctx
            .pg()
            .create_workspace(&format!("stored-{uniq}"), None, None)
            .await
            .unwrap();
        let (fa, rid) = sensei_store::pg_store::test_support::create_test_repo_folder(
            ctx.pg(),
            &leaf,
            &repo.to_string_lossy(),
            &format!("test/prec219-{uniq}"),
            "git",
        )
        .await;
        ctx.pg()
            .link_repository_to_workspace(&stored, &rid, "manual")
            .await
            .unwrap();

        let (resolved, created) =
            crate::tasks::code_index::workspace::resolve_workspace(ctx.pg(), &repo, &leaf)
                .await
                .unwrap();
        assert_eq!(resolved, stored, "junction membership beats frontmatter");
        assert!(!created, "the stored workspace is reused, not minted");

        ctx.pg().unlink_repository_from_workspace(&stored, &rid).await.unwrap();
        sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = $1")
            .bind(fa)
            .execute(ctx.pg().pool())
            .await
            .unwrap();
        sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
            .bind(stored)
            .execute(ctx.pg().pool())
            .await
            .unwrap();
    }
}
