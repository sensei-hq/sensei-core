//! Stages 1-3 wired end to end: scan_root -> scan_repo -> structure write.
//!
//! Specs: `docs/spec/indexer/01-scan-root.md`, `02-scan-repo.md`,
//! `03-structure-write.md`.
//!
//! This is the IO half. The decisions all live in the pure functions those
//! stages already provide — [`sensei_indexer::repo::discover`],
//! [`sensei_indexer::scan_repo::scan_repo_files`], [`sensei_indexer::structure::plan_structure`]
//! — and this module only executes a plan it does not think about. That split
//! is why the interesting behaviour is testable without a database.
//!
//! It writes repositories, folders and files. It writes NO nodes and NO
//! edges, and enqueues no parse task: stage 3's barrier ends here (R14).
//
// These stages have no caller on purpose: the shipped indexer under
// `sensei_model::languages` keeps producing the graph until cutover
// (`docs/spec/indexer/10-cutover.md`), and wiring them in early would put two
// producers with different rules on one set of tables. The allow goes when the
// cutover gives them callers — it is not a licence for genuinely dead code.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};

use tracing::Instrument;

use sensei_indexer::repo;
use sensei_indexer::scan_repo::{self, RepoScan};
use sensei_indexer::structure::{self, ChangeKind, FileFacts};
use sensei_indexer::tell_file::TellFile;
use sensei_model::model::task::progress::StageEvents;
use sensei_store::pg_store::LibraryPageRow;
use sensei_store::pg_store::PgStore;

/// What one repo's structure write produced. Counts only — the rows are in
/// the database, which is where they are inspected.
#[derive(Debug, Clone, Default)]
pub struct RepoResult {
    pub abs_path: String,
    pub repository_id: Option<uuid::Uuid>,
    pub folder_id: Option<uuid::Uuid>,
    pub folders: usize,
    pub files: usize,
    pub manifests: usize,
    pub lockfiles: usize,
    pub submodules: usize,
    pub added: usize,
    pub changed: usize,
    pub unchanged: usize,
    pub removed: usize,
    /// The library this repo declares itself to be, if it ships a
    /// `sensei.library.json` at its root.
    pub library: Option<String>,
    /// Package names grouped under that library (02b S2).
    pub library_packages: u64,
    /// Documentation pages walked from its local `docs/llms/` corpus (S7b.1).
    pub library_pages: u32,
    /// Why the docs walk found nothing, when it did (S7b.2). Distinct from a
    /// library that legitimately ships none.
    pub library_docs_error: Option<String>,
    /// folder -> library edges written (`referenced_libraries`).
    pub external_deps: u32,
    /// folder -> folder edges written for first-party siblings.
    pub local_deps: u32,
    /// How many of `external_deps` got a version from the LOCKFILE that
    /// differs from the manifest's range floor — the measure of what reading
    /// lockfiles actually buys.
    pub deps_pinned_by_lockfile: u32,
    pub errors: Vec<String>,
}

/// The whole scan.
#[derive(Debug, Clone, Default)]
pub struct ScanSummary {
    pub repos: Vec<RepoResult>,
    pub roots_found: usize,
    pub unreadable: Vec<String>,
}

impl ScanSummary {
    pub fn total_files(&self) -> usize {
        self.repos.iter().map(|r| r.files).sum()
    }
    pub fn total_folders(&self) -> usize {
        self.repos.iter().map(|r| r.folders).sum()
    }
    pub fn total_manifests(&self) -> usize {
        self.repos.iter().map(|r| r.manifests).sum()
    }
    /// Every repo-level failure, prefixed with the repo it came from. A caller
    /// that only looks at the counts cannot tell a repo that failed from one
    /// that legitimately had nothing — this is how it tells.
    pub fn errors(&self) -> Vec<String> {
        self.repos
            .iter()
            .flat_map(|r| r.errors.iter().map(move |e| format!("{}: {e}", r.abs_path)))
            .collect()
    }
}

/// Read `origin`'s URL, or the first remote if there is no `origin`.
///
/// Reuses the walk-level reader in `tasks::handlers::scan` rather than
/// shelling out a second time — a second copy would be a second place for
/// "what counts as this repo's remote" to be answered differently.
pub fn origin_remote(repo_path: &str) -> Option<String> {
    let remotes = sensei_model::git::read_git_remotes(repo_path);
    let pick = remotes.iter().find(|r| r["name"] == "origin").or_else(|| remotes.first())?;
    pick["url"].as_str().map(str::to_string)
}

/// This file's `(mtime, sha256)`, reusing the previous scan's hash when the
/// timestamp has not moved.
///
/// The hash is what decides re-parsing, and computing it means READING the
/// file — 48,665 reads on a repo this size. The mtime is a stat. So the mtime
/// gates the read: if the file was seen before at this exact timestamp its
/// bytes cannot have changed, and last scan's hash is still its hash.
///
/// This is the two-tier gate the legacy scan already used (`scan_logic::plan_reindex`),
/// kept OUT of [`structure::plan_structure`] so that function stays pure and
/// hash-only. It is a caching decision, not a classification one.
fn file_facts(path: &std::path::Path, previous: Option<&FileFacts>) -> Option<FileFacts> {
    let mtime = sensei_model::fsutil::file_mtime_ms(path)?;
    if let Some(prev) = previous
        && prev.mtime == mtime
    {
        return Some(FileFacts { mtime, hash: prev.hash.clone() });
    }
    let hash = sensei_model::fsutil::hash_file(path)?;
    Some(FileFacts { mtime, hash })
}

/// Every workspace member this repo DECLARES, as repo-relative paths.
///
/// Asks every registered adapter, because one repo can declare members in more
/// than one ecosystem — this one has a Cargo workspace AND npm workspaces, and
/// taking only the first adapter's answer would label the other's members
/// `package`.
///
/// Reads the filesystem (each adapter opens the root manifest and resolves its
/// globs), which is why it lives here in the IO half rather than inside
/// [`structure::plan_folders`], which stays pure and is handed the result.
fn declared_workspace_members(repo_root: &std::path::Path) -> BTreeSet<String> {
    sensei_indexer::adapters::manifest::members::detect_workspace_members(repo_root)
        .into_iter()
        .map(|m| m.path)
        .collect()
}

/// Run stages 1-3 over `scan_dir` and write the structure.
///
/// `root_id` is the `folders_to_watch` row every folder hangs off.
pub async fn scan_and_write_structure(
    pg: &PgStore,
    scan_dir: &std::path::Path,
    root_id: &uuid::Uuid,
    events: StageEvents<'_>,
) -> ScanSummary {
    let mut summary = ScanSummary::default();
    let scan_path = scan_dir.display().to_string();

    // ── Stage 1 ──────────────────────────────────────────────────────────
    let stage = events.begin("scan_root", &scan_path);
    let discovered = match repo::discover(scan_dir, &[]) {
        Ok(d) => d,
        Err(e) => {
            // A search that could not even be built found nothing and must not
            // report an empty tree, which reads as "there are no repositories".
            stage.failed(&e);
            summary.unreadable.push(format!("{scan_path}: {e}"));
            return summary;
        }
    };
    summary.roots_found = discovered.repos.len();
    summary.unreadable =
        discovered.unreadable.iter().map(|u| format!("{:?}: {}", u.path, u.reason)).collect();
    // S5: an unreadable directory is coverage this scan did NOT have, and
    // reporting only the roots found would read as having seen everything.
    if discovered.is_complete() {
        stage.completed(discovered.repos.len() as u64);
    } else {
        stage.completed_capped(
            discovered.repos.len() as u64,
            &format!(
                "{} directories were unreadable and not descended",
                discovered.unreadable.len()
            ),
        );
    }

    for root in &discovered.repos {
        summary.repos.push(write_one_repo(pg, root, root_id, events).await);
    }
    summary
}

/// #14: a scan reconcile that took a repository out of a workspace may have
/// emptied it. The scan never deletes workspace rows — the discovery reaper
/// (`prune_empty_workspaces`, scan_root) owns deletion on its grace — but an
/// emptied workspace is REPORTED so it does not linger unnoticed: a promoted
/// workspace (renamed, or carrying sessions/memories) is never reaped and
/// needs a human. A count failure is recorded like any other scan error.
pub(crate) async fn report_emptied_workspace(
    pg: &PgStore,
    workspace_id: &uuid::Uuid,
    repository_id: &uuid::Uuid,
    errors: &mut Vec<String>,
) {
    match pg.workspace_membership_count(workspace_id).await {
        Ok(0) => tracing::warn!(
            workspace_id = %workspace_id,
            repository_id = %repository_id,
            "scan removed the last scan-derived membership; workspace left empty \
             (discovery workspaces are reaped by prune_empty_workspaces; \
             promoted ones need a human)"
        ),
        Ok(_) => {}
        Err(e) => errors.push(format!("workspace_membership_count: {e}")),
    }
}

async fn write_one_repo(
    pg: &PgStore,
    root: &std::path::Path,
    root_id: &uuid::Uuid,
    events: StageEvents<'_>,
) -> RepoResult {
    let abs = root.to_string_lossy().to_string();
    let mut out = RepoResult { abs_path: abs.clone(), ..Default::default() };
    let name = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();

    // A repo gets a WORKSPACE. Without it the chain that answers "which
    // workspaces use this library" — and everything keyed on it, including the
    // update scheduler and therefore the registry-URL extraction — had no input
    // at all. Named by the same rule the repo scan applies (README `workspace:`
    // frontmatter, else the folder name) so one scan never files a repo twice.
    //
    // The workspace is recorded BELOW, against the repository, once the folder
    // and its repository both exist. It is deliberately not an argument to the
    // folder upsert: since #211 there is no `folders.workspace_id` to put it in.
    let workspace_id =
        match crate::tasks::code_index::workspace::resolve_workspace(pg, root, &name).await {
            Ok((id, _created)) => Some(id),
            Err(e) => {
                out.errors.push(format!("resolve_workspace({name}): {e}"));
                None
            }
        };

    let folder_id = match pg
        .upsert_folder(&sensei_store::pg_store::FolderRow {
            root_id,
            kind: "git",
            name: &name,
            path: &abs,
            abs_path: &abs,
            parent_id: None,
            workspace_root_id: None,
        })
        .await
    {
        Ok(id) => id,
        Err(e) => {
            out.errors.push(format!("upsert_folder(root): {e}"));
            return out;
        }
    };
    out.folder_id = Some(folder_id);
    out.folders += 1;

    // ── Stage 1 S4/S5: the root folder's repository identity ─────────────
    // After the folder, so a remote-less checkout reuses the keyless repository
    // its folder already points at instead of minting one per scan (#271).
    match pg.repository_for_checkout(&folder_id, &name, origin_remote(&abs).as_deref()).await {
        Ok(id) => out.repository_id = Some(id),
        Err(e) => out.errors.push(format!("repository_for_checkout: {e}")),
    }

    // S4/S6: the link, both directions asserted by the caller.
    if let Some(rid) = out.repository_id
        && let Err(e) = pg.link_folder_to_repository(&folder_id, &rid).await
    {
        out.errors.push(format!("link_folder_to_repository: {e}"));
    }

    // AND THE MEMBERSHIP ITSELF, which is a different fact from either link
    // above. `repositories_in_workspaces` says which workspaces a REPOSITORY belongs
    // to, and since #210 that junction is the only thing `folder_workspaces` —
    // and so every view resolving a workspace — actually reads. #211 then
    // dropped `folders.workspace_id`, so it is not merely the thing read first;
    // it is the only place the answer exists.
    //
    // This write was missing. The scan had both ids in hand right here and
    // wrote neither into the junction, whose sole writer (`set_folder_workspace`)
    // has no production caller at all — every call site is inside `mod tests`.
    // So the junction held exactly what the one-time 2026-09-30 backfill put
    // there, and a repository scanned after it resolved to NO workspace: the inner
    // join found nothing and the repo's rows vanished from every migrated view,
    // as an empty result indistinguishable from a genuinely empty one.
    //
    // #14: the write is a RECONCILE, not a bare link. The row lands with
    // `source = 'scan'` and this repository's other scan-derived rows are
    // removed in the same transaction — so when the README's `workspace:`
    // declaration flips A → B, the rescan takes the repo out of A instead
    // of leaving it in both. Manual rows (hand assignments) are untouched.
    // (`set_folder_workspace` above is no longer quite caller-less —
    // `repo_scan`'s reconcile used it for its role prop; that path now
    // writes props + reconcile separately, leaving the manual link to the
    // senseid user path and tests.)
    if let (Some(rid), Some(pid)) = (out.repository_id, workspace_id) {
        match pg.reconcile_scan_membership_for_repository(&rid, &pid).await {
            Ok(removed) => {
                for ws in removed {
                    report_emptied_workspace(pg, &ws, &rid, &mut out.errors).await;
                }
            }
            Err(e) => out.errors.push(format!("reconcile_scan_membership: {e}")),
        }
    }

    // ── Stage 2 ──────────────────────────────────────────────────────────
    let stage = events.begin("scan_repo", &abs);
    if let Ok(text) = std::fs::read_to_string(root.join(".gitmodules")) {
        out.submodules = scan_repo::find_submodules(&text).len();
    }
    let scan: RepoScan = scan_repo::scan_repo_files(root);
    out.manifests = scan.manifests.len();
    out.lockfiles = scan.lockfiles.len();
    // The count is FILES, the thing this stage is here to find. Manifests and
    // lockfiles are also counted, into `RepoResult`, where a reader can see all
    // three rather than one number standing in for the others.
    stage.completed(scan.files.len() as u64);

    // ── Stage 3 ──────────────────────────────────────────────────────────
    let stage = events.begin("structure_write", &abs);
    // One repo's barrier failing is recorded against THAT repo and does not
    // stop the scan: the other roots are independent and their structure is
    // still correct. `out.errors` non-empty is how a caller tells the
    // difference between "this repo has no files" and "this repo failed".
    let folder_ids = match write_structure(pg, root_id, root, &folder_id, &scan, &mut out).await {
        Ok(ids) => {
            // The BARRIER's own number, the same one `folder_completeness`
            // divides by — not a recount (08 S2).
            stage.completed(out.files as u64);
            ids
        }
        Err(e) => {
            // S4: a stage that fails says so. Silence here is what leaves a UI
            // showing a scan that stopped running minutes ago.
            stage.failed(&e);
            out.errors.push(e);
            BTreeMap::new()
        }
    };

    // ── Stage 2 S8/S11: the dependency edges ─────────────────────────────
    write_dependencies(pg, root, &scan, &folder_ids, &mut out).await;

    // ── Stage 2b: this repo may BE a library ─────────────────────────────
    let stage = events.begin("library_discovery", &abs);
    let root_manifests: Vec<(std::path::PathBuf, &'static str)> =
        scan.manifests.iter().filter(|(p, _)| p.parent() == Some(root)).cloned().collect();
    ingest_library(pg, root, &root_manifests, &mut out).await;
    match out.library_docs_error.as_deref() {
        // A docs walk that failed is not an ingestion of zero pages. Saying so
        // is the difference between "this library ships no docs" and "we could
        // not read them" (R4).
        Some(err) => stage.failed(err),
        None => stage.completed(u64::from(out.library_pages)),
    }
    out
}

/// Version prefixes that mark a FIRST-PARTY dep rather than a release.
/// Mirrors the protocols `local_source_protocol` understands; a version
/// starting with one of these is a pointer, not a version.
const LOCAL_PROTOCOLS: &[&str] = &["link:", "workspace:", "file:", "path:", "portal:"];

/// Write each manifest's dependency edges: folder -> library for externals,
/// folder -> folder for local siblings (02 S8, 02b S11).
///
/// THE MISSING WRITER. `referenced_libraries` is how "which workspaces use this
/// library" and every version-drift question are answered, and nothing here
/// wrote it — `extract_deps` does, but only as a separate task handler that
/// this scan never invokes. Without it there are no folder -> library edges
/// at all, and `library_update_scheduler` (the only consumer of the registry
/// URLs) has nothing to tick over.
///
/// **The version recorded is the LOCKFILE PIN, not the manifest's range.**
/// `clean_version` strips the operator, so `^2.60.1` becomes `2.60.1` — a
/// range FLOOR indistinguishable from a pin once stored. Measured over this
/// machine's repos, 128 of 219 direct deps get a different, correct version
/// from the lockfile. The manifest selects WHICH packages; the lockfile
/// supplies WHICH version, looked up by name so the transitive tree stays out.
/// ONE manifest's worth of facts. The single per-manifest pass.
///
/// Both callers go through here: the repo-wide structure write
/// ([`write_dependencies`]) and the per-manifest task
/// (`crate::tasks::handlers::process_manifest`). A second implementation that
/// read only the package name is exactly the underpowered duplicate the
/// adapter pattern exists to prevent — the adapter already knows the
/// ecosystem, the dependencies, its own lockfile formats and how to pin, and a
/// caller that takes only `.name` throws all of it away and re-opens the file
/// somewhere else to get the rest.
pub struct ManifestJob<'a> {
    pub repo_root: &'a std::path::Path,
    /// ABSOLUTE path to the manifest.
    pub manifest: &'a std::path::Path,
    pub ecosystem: &'a str,
    /// The folder row that HOLDS the manifest — facts belong to it (D11).
    pub folder_id: uuid::Uuid,
    /// Repo folders by absolute path, for resolving a `link:`/`workspace:`
    /// sibling to a real folder id.
    pub folder_ids: &'a BTreeMap<std::path::PathBuf, uuid::Uuid>,
    /// Lockfile candidates in this repo; `nearest_lockfile` picks from them.
    pub lockfiles: &'a [std::path::PathBuf],
}

/// What one manifest yielded.
#[derive(Debug, Default)]
pub struct ManifestOutcome {
    /// The package this manifest NAMES. `None` is a real state — a manifest
    /// may declare only a workspace — and never a fabricated name.
    pub package: Option<String>,
    pub local_deps: u32,
    pub external_deps: u32,
    pub deps_pinned_by_lockfile: u32,
    /// Rows written to `sensei.folder_commands` for this manifest.
    pub commands: u32,
    pub errors: Vec<String>,
}

pub async fn apply_manifest(pg: &PgStore, job: ManifestJob<'_>) -> ManifestOutcome {
    let mut out = ManifestOutcome::default();
    let Some(dir) = job.manifest.parent() else { return out };

    // The adapter is resolved from the ECOSYSTEM the classifier already
    // determined, so the two cannot disagree about which adapter owns a file.
    let Some(adapter) = sensei_indexer::adapters::manifest::registered_adapters()
        .iter()
        .find(|a| a.ecosystem() == job.ecosystem)
    else {
        out.errors.push(format!("no adapter for ecosystem {}", job.ecosystem));
        return out;
    };
    let Ok(content) = std::fs::read_to_string(job.manifest) else {
        out.errors.push(format!("read manifest {}: unreadable", job.manifest.display()));
        return out;
    };

    // The package this manifest names — the PLACEMENT half, which is why every
    // manifest must be read before any file is parsed.
    out.package = sensei_indexer::placement::package_named_by(job.manifest, &content);

    // The named commands this ecosystem exposes for THIS manifest — the
    // workspace window's action buttons and the `get_commands` MCP tool read
    // them out of `sensei.folder_commands`.
    //
    // Per MANIFEST, which is the fix: `extract_deps` asks only for manifests at
    // the REPO ROOT (`repo.join(filename)`), so every member package of a
    // monorepo had its scripts silently undiscovered. Running per manifest
    // reaches them without a second walk.
    //
    // Non-fatal: a command scan that fails must not cost the manifest its
    // dependencies. Idempotent — `replace_folder_commands` is delete+insert
    // scoped to (folder, ecosystem).
    let commands = adapter.parse_commands(&content);
    if !commands.is_empty() {
        let rows: Vec<(String, String, Option<&str>)> = commands
            .iter()
            .map(|c| (c.raw_name.clone(), c.command_line.clone(), c.category))
            .collect();
        match pg
            .replace_folder_commands(&job.folder_id, job.ecosystem, job.manifest.to_str(), &rows)
            .await
        {
            Ok(n) => out.commands = n as u32,
            Err(e) => out.errors.push(format!("replace_folder_commands: {e}")),
        }
    }

    // The nearest lockfile AT OR ABOVE this manifest, stopping at the repo
    // root (02 S6c). Not the repo root's: `tools/session-report` has its
    // own Cargo.lock and they genuinely disagree.
    let pins = scan_repo::nearest_lockfile(
        dir,
        job.repo_root,
        adapter.lockfile_filenames(),
        job.lockfiles,
    )
    .and_then(|lock| {
        let name = lock.file_name()?.to_str()?.to_string();
        let content = std::fs::read_to_string(&lock).ok()?;
        Some(scan_repo::pins_by_name(job.ecosystem, &name, &content))
    })
    .unwrap_or_default();

    for dep in adapter.parse_dependencies(&content) {
        // A `link:`/`workspace:`/`file:`/`path=` dep is a FIRST-PARTY
        // sibling, not a library. It becomes a folder -> folder edge and
        // must never reach `libraries`, or a monorepo's own packages get
        // registered as external dependencies of themselves.
        if let Some(target) = &dep.local_source {
            let protocol = sensei_indexer::libraries::local::local_source_protocol(
                &dep.source,
                &dep.raw_version,
            );
            let Some(abs) = sensei_indexer::libraries::local::resolve_local_target(
                &dir.to_string_lossy(),
                protocol,
                target,
            ) else {
                continue;
            };
            let Some(to_id) = job.folder_ids.get(&abs).copied() else {
                continue; // target is outside this repo, or has no row yet
            };
            if to_id == job.folder_id {
                continue; // the table's CHECK forbids a self-edge
            }
            if let Err(e) = pg
                .upsert_folder_dependency(&sensei_store::pg_store::FolderDependencyRow {
                    from_folder_id: &job.folder_id,
                    to_folder_id: &to_id,
                    source_protocol: protocol,
                    source_manifest: &dep.source,
                    resolved_target: Some(target),
                })
                .await
            {
                out.errors.push(format!("upsert_folder_dependency({}): {e}", dep.lib_name));
            } else {
                out.local_deps += 1;
            }
            continue;
        }

        // `link:kavach` is a PROTOCOL, not a release. `local_source` is
        // unset when the payload is a bare name rather than a path, so the
        // dep reached here looking external and its "version" was stored
        // verbatim — producing a `library_versions` row keyed
        // `link:kavach` that no pin can ever match. A protocol-shaped
        // version means the dep is first-party; it is not a library.
        if LOCAL_PROTOCOLS.iter().any(|p| dep.version.starts_with(p)) {
            continue;
        }
        let version = scan_repo::resolve_pin(&pins, &dep.lib_name, &dep.version);
        let lib_id = match pg
            .upsert_library(&sensei_store::pg_store::LibraryRow {
                name: &dep.lib_name,
                ecosystem: job.ecosystem,
                version: Some(&version),
                description: None,
                source_type: None,
                base_url: None,
            })
            .await
        {
            Ok(id) => id,
            Err(e) => {
                out.errors.push(format!("upsert_library({}): {e}", dep.lib_name));
                continue;
            }
        };
        if let Err(e) =
            pg.upsert_referenced_library(&job.folder_id, &lib_id, Some(&version), None).await
        {
            out.errors.push(format!("upsert_referenced_library({}): {e}", dep.lib_name));
            continue;
        }
        out.external_deps += 1;
        if version != dep.version {
            out.deps_pinned_by_lockfile += 1;
        }
    }
    out
}

/// Every manifest in the repo, through [`apply_manifest`].
async fn write_dependencies(
    pg: &PgStore,
    repo_root: &std::path::Path,
    scan: &RepoScan,
    folder_ids: &BTreeMap<std::path::PathBuf, uuid::Uuid>,
    out: &mut RepoResult,
) {
    for (manifest, ecosystem) in &scan.manifests {
        let Some(dir) = manifest.parent() else { continue };
        // Facts belong to the folder that holds the manifest (D11). A manifest
        // in a directory with no folder row is a `plan_folders` disagreement,
        // not something to attach to the repo root as a guess.
        let Some(folder_id) = folder_ids.get(dir).copied() else { continue };
        let o = apply_manifest(
            pg,
            ManifestJob {
                repo_root,
                manifest,
                ecosystem,
                folder_id,
                folder_ids,
                lockfiles: &scan.lockfiles,
            },
        )
        .await;
        out.local_deps += o.local_deps;
        out.external_deps += o.external_deps;
        out.deps_pinned_by_lockfile += o.deps_pinned_by_lockfile;
        out.errors.extend(o.errors);
    }
}

/// A Cargo root's `[workspace.package] version`, for a package that writes
/// `version.workspace = true`.
///
/// `parse_manifest` reads `package.version` and gets a TABLE rather than a
/// string there, so it returns `None` — and dbd's docs landed under `unknown`
/// as a result. The inherited value is in the same file for a workspace root,
/// which is the only manifest this is asked about.
fn workspace_inherited_version(content: &str) -> Option<String> {
    let v: toml::Value = content.parse().ok()?;
    v.get("workspace")?.get("package")?.get("version")?.as_str().map(str::to_string)
}

/// If this repo ships a `sensei.library.json` at its root, register the
/// library and group the packages it publishes (02b S1, S2).
///
/// THE MISSING TRIGGER. Every piece of this was already built —
/// `read_manifest`, `ingest_manifest_at`, `replace_library_packages` — and
/// `library_packages` still had zero rows, because the only two callers were a
/// manual API endpoint and a task that requires a URL. Nothing ran it during a
/// scan, so a library sitting on disk was never noticed.
///
/// `root_manifests` are the package manifests AT the repo root, with their
/// ecosystem — all this needs from a walk. The production scan
/// (`process_git_folder`) and this pipeline both call it, so a scanned library is
/// registered by the scan that actually runs (#341: only tests ran this one).
pub async fn ingest_library(
    pg: &PgStore,
    repo_root: &std::path::Path,
    root_manifests: &[(std::path::PathBuf, &'static str)],
    out: &mut RepoResult,
) {
    let Some(m) = sensei_indexer::libraries::read_manifest(repo_root) else {
        return; // not a library. The common case, and not an error.
    };
    out.library = Some(m.library.clone());

    // The ecosystem comes from the manifest AT THE REPO ROOT — rokkit's
    // package.json makes it npm, dbd's Cargo.toml makes it cargo. It is never
    // guessed from the name: `libraries` is keyed `(ecosystem, name)`, so a
    // wrong ecosystem mints a second identity for one library and the grouping
    // attaches to the wrong row. No root manifest means no answer, and this
    // says so rather than picking one.
    let Some(ecosystem) = root_manifests.first().map(|(_, eco)| *eco) else {
        out.errors.push(format!(
            "library {}: no manifest at the repo root, so its ecosystem is unknown — not registered",
            m.library
        ));
        return;
    };

    // The library's OWN version, from the package manifest at the repo root —
    // rokkit's package.json says 1.4.1. NOT `m.version`, which is the
    // sensei.library.json's applies-to RANGE (`>=1.3`): a range is not a
    // release, and storing one as a version key produced rows like `>=1.3`
    // holding the local pages, which no pin can ever match.
    let own_version = root_manifests
        .iter()
        .find_map(|(p, eco)| {
            let content = std::fs::read_to_string(p).ok()?;
            let a = sensei_indexer::adapters::manifest::registered_adapters()
                .iter()
                .find(|a| a.ecosystem() == *eco)?;
            a.parse_manifest(&content).version.or_else(|| workspace_inherited_version(&content))
        })
        // No release in a package manifest: the one the manifest says its docs
        // describe (`documents`, #341) — a release, unlike its `version` range.
        .or_else(|| m.documents.clone());
    let library_id = match pg
        .upsert_library(&sensei_store::pg_store::LibraryRow {
            name: &m.library,
            ecosystem,
            version: own_version.as_deref(),
            description: None,
            source_type: None,
            base_url: m.site.as_deref(),
        })
        .await
    {
        Ok(id) => id,
        Err(e) => {
            out.errors.push(format!("upsert_library({}): {e}", m.library));
            return;
        }
    };

    match crate::tasks::code_index::libraries::ingest_manifest_at(pg, &library_id, repo_root).await
    {
        Some((_, _, np)) => out.library_packages = np,
        None => out.errors.push(format!("ingest_manifest_at({}): returned nothing", m.library)),
    }

    let llms_root = m.llms_path.as_deref().map(|p| repo_root.join(p));
    ingest_library_pages(pg, &library_id, repo_root, llms_root.as_deref(), &m.library, out).await;
}

/// Walk a library's LOCAL docs corpus and store its pages (02b S7b.1).
///
/// The local route's trigger. `resolve_library_pages` has implemented this arm
/// all along; nothing called it during a scan, so kavach sat with 15 `.txt`
/// files in `docs/llms/` and ZERO pages — the content was already on disk and
/// the system knew where it was.
///
/// Offline by construction: `LibSource::LocalDir` reads the filesystem, so this
/// runs in the scan without putting network I/O anywhere near it.
async fn ingest_library_pages(
    pg: &PgStore,
    library_id: &uuid::Uuid,
    repo_root: &std::path::Path,
    llms_root: Option<&std::path::Path>,
    lib_name: &str,
    out: &mut RepoResult,
) {
    use sensei_indexer::lib_indexer::{LibSource, local_llms_pages, resolve_library_pages};

    // A docs folder the manifest STATES is read there (#341); otherwise the
    // conventional guess — the repo root as an llms root, else `docs/llms`.
    let read = match llms_root {
        Some(root) => local_llms_pages(root, lib_name),
        None => {
            resolve_library_pages(
                &LibSource::LocalDir(repo_root.to_string_lossy().to_string()),
                lib_name,
            )
            .await
        }
    };
    let pages = match read {
        Ok(p) => p,
        Err(e) => {
            // S7b.2/S7b.3. The error IS the staleness signal — recorded against
            // the version so it is queryable, NOT swallowed into a log. Any
            // pages already held are left alone: they are the last known-true
            // content, and dropping them on a read error trades a stale answer
            // for no answer.
            //
            // S7b.4: the local convention is `docs/llms/*.txt`, not markdown.
            // A library with a rich `docs/` tree and no `docs/llms/` lands
            // here, which is correct and confusing — so the recorded reason is
            // the resolver's verbatim message, naming the path it looked in.
            if let Err(e2) = pg.record_library_docs_error(library_id, Some(&e)).await {
                out.errors.push(format!("record_library_docs_error({lib_name}): {e2}"));
            }
            out.library_docs_error = Some(e);
            return;
        }
    };

    for page in &pages {
        // A local page's location is a filesystem path, so it belongs in
        // `local_path`; `url` stays null rather than holding a path.
        match pg
            .upsert_library_page(&LibraryPageRow {
                library_id,
                title: &page.doc.title,
                url: None,
                local_path: Some(page.location.as_str()),
                description: Some(&page.doc.summary),
                content: Some(&page.doc.content),
                source_type: page.source_type,
                component: page.doc.component.as_deref(),
                // A component is not package membership — nothing in
                // `docs/llms/list.txt` says it documents `@rokkit/ui`. `None` is
                // "not stated"; inferring it from the component name would be
                // the R4 guess.
                package_name: None,
                version: None,
            })
            .await
        {
            Ok(_) => out.library_pages += 1,
            Err(e) => out.errors.push(format!("upsert_library_page({}): {e}", page.doc.title)),
        }
    }

    if let Err(e) = pg.update_library_page_count(library_id).await {
        out.errors.push(format!("update_library_page_count({lib_name}): {e}"));
    }
    // Docs are current: clear any staleness recorded by an earlier run.
    if let Err(e) = pg.record_library_docs_error(library_id, None).await {
        out.errors.push(format!("record_library_docs_error({lib_name}): {e}"));
    }
}

/// The barrier (S1): every folder row, then every file row, then stop.
///
/// Returns `Err` rather than a half-written structure. A partial structure
/// means the barrier never happened, and half a denominator is worse than
/// none (03 §4) — so the folder loop aborts on the first failure and the
/// previous-state read is propagated, never defaulted.
async fn write_structure(
    pg: &PgStore,
    root_id: &uuid::Uuid,
    repo_root: &std::path::Path,
    root_folder_id: &uuid::Uuid,
    scan: &RepoScan,
    out: &mut RepoResult,
) -> Result<BTreeMap<std::path::PathBuf, uuid::Uuid>, String> {
    let declared = declared_workspace_members(repo_root);
    let fplan = structure::plan_folders(repo_root, &scan.manifest_dirs(), &declared, &scan.files);

    // Folders first, parents before children — `plan_folders` guarantees that
    // ordering, and it is what lets `parent_id` be resolved from the map
    // rather than created on the fly, which would hide an ordering bug.
    let mut ids: BTreeMap<std::path::PathBuf, uuid::Uuid> = BTreeMap::new();
    ids.insert(repo_root.to_path_buf(), *root_folder_id);
    for f in &fplan.folders {
        if f.abs_path == repo_root {
            continue; // written by `write_one_repo` as kind `git`
        }
        let parent = f.parent.as_ref().and_then(|p| ids.get(p.as_path())).copied();
        let parent = parent.ok_or_else(|| {
            format!("folder {} has no parent row — plan_folders ordering bug", f.abs_path.display())
        })?;
        let rel = f.abs_path.strip_prefix(repo_root).map_err(|e| e.to_string())?;
        let name =
            f.abs_path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        // The workspace that DECLARES this module, resolved from its path to
        // the folder id. `plan_folders` names WHICH root rather than a bare
        // flag, so this is a map lookup — and it stays correct if a nested
        // workspace root is ever detected.
        let ws_root = f.workspace_root.as_ref().and_then(|w| ids.get(w.as_path())).copied();
        let id = pg
            .upsert_folder(&sensei_store::pg_store::FolderRow {
                root_id,
                kind: f.kind,
                name: &name,
                path: &rel.to_string_lossy(),
                abs_path: &f.abs_path.to_string_lossy(),
                parent_id: Some(&parent),
                // No repository field: a module belongs to its repo's workspace
                // because it inherits the repo's REPOSITORY, which the upsert
                // resolves from the anchor. The membership itself is written
                // once, against the repository, by `scan_root`.
                workspace_root_id: ws_root.as_ref(),
            })
            .await
            .map_err(|e| format!("upsert_folder({}): {e}", rel.display()))?;
        ids.insert(f.abs_path.clone(), id);
        out.folders += 1;
    }

    // Then the files, one folder at a time. The plan is per FOLDER because
    // `files` is keyed `(folder_id, file_path)` and `expected_files` is a
    // per-folder denominator — a repo-wide plan would give every workspace
    // member a denominator of zero and make the recursive rollup meaningless.
    for (folder_abs, planned) in fplan.by_folder() {
        let folder_id =
            ids.get(folder_abs).copied().ok_or_else(|| format!("no id for {folder_abs:?}"))?;

        // What the LAST scan recorded. Read before the walk's facts, because
        // it supplies the hashes `file_facts` reuses for files whose mtime has
        // not moved.
        //
        // The error is PROPAGATED, never defaulted to empty. An empty previous
        // state is a real thing — a folder scanned for the first time — and a
        // failed read that returned one would be indistinguishable from it:
        // every file would classify as Added and re-parse, and `plan.removed`
        // would be empty so nothing already-deleted would ever reconcile.
        let previous: BTreeMap<String, FileFacts> = pg
            .list_scan_state_full(&folder_id)
            .await
            .map_err(|e| format!("list_scan_state_full({folder_abs:?}): {e}"))?
            .into_iter()
            .map(|(path, mtime, hash)| (path, FileFacts { mtime, hash }))
            .collect();

        let current: BTreeMap<String, FileFacts> = planned
            .iter()
            .filter_map(|pf| {
                let facts = file_facts(&pf.abs_path, previous.get(&pf.rel_path))?;
                Some((pf.rel_path.clone(), facts))
            })
            .collect();

        let plan = structure::plan_structure(&current, &previous);
        out.added += plan.count(ChangeKind::Added);
        out.changed += plan.count(ChangeKind::ContentChanged);
        out.unchanged += plan.count(ChangeKind::Unchanged) + plan.count(ChangeKind::TouchedOnly);
        out.removed += plan.removed.len();

        for (rel, _) in &plan.files {
            let Some(f) = current.get(rel) else { continue };
            pg.upsert_file_row(
                &sensei_store::pg_store::FileFingerprint {
                    folder_id: &folder_id,
                    file_path: rel,
                    mtime: f.mtime,
                    content_hash: &f.hash,
                },
                None,
            )
            .await
            .map_err(|e| format!("upsert_file_row({rel}): {e}"))?;
            out.files += 1;
        }

        // S3: the denominator, recorded AT the barrier from the plan — never
        // recomputed later by a second count.
        pg.set_folder_expected_files(&folder_id, plan.expected_files() as i64)
            .await
            .map_err(|e| format!("set_folder_expected_files({folder_abs:?}): {e}"))?;
    }
    Ok(ids)
}

/// **ONE FILE IN, ROWS OUT — the IO half of stages 4-6.**
///
/// The join `pipeline.rs` deliberately stopped short of: its header says stage
/// 3 "writes NO nodes and NO edges, and enqueues no parse task", because R14
/// puts the structure barrier first and the per-file work second. This is that
/// second half, and it is the whole of what a parse task does.
///
/// Pure decisions stay where they were — [`index_file`] reads the file and
/// [`persist::write`] writes the facts. Nothing is decided here; this executes.
///
/// **AN EMPTY READ IS A RESULT, NOT A FAILURE** (S2, §7). A file no adapter
/// claims, or one that parsed to nothing, returns `Ok(None)`: there are no rows
/// to write and no error to report. The caller records the reason from the
/// returned [`FileIndex`] rather than inferring it from an absence — which is
/// why the reason rides along instead of being flattened to `None`.
///
/// **THE FIRST PASS RESOLVES NOTHING, BY DESIGN.** `index_file` is handed
/// `TypeHomes::unknown()` because one file may not reach for a repo-wide table
/// (S5), so its references arrive `Unresolved` and `persist` keys them by the
/// name it could not place (`TargetKey::Named`, against the nullable
/// `target_id`/`target_name`). No heal PASS is needed: the fqn is the join key,
/// so the file that DECLARES a target fills its node in on its own upsert and
/// every edge already naming it is linked by that write.
///
/// Takes [`FileInput`] rather than its six fields loose: the type already
/// exists for exactly this bundle, and a second parameter list naming the same
/// things is how the two drift.
pub async fn index_and_persist(
    pg: &PgStore,
    folder_id: &uuid::Uuid,
    input: sensei_indexer::index::FileInput<'_>,
) -> Result<Option<crate::tasks::code_index::persist::Written>, String> {
    let index = sensei_indexer::index::index_file(input);
    match index.indexed {
        sensei_indexer::index::Indexed::Read(facts) => {
            // **RECONCILE, NOT A BARE WRITE.** `persist::write` only ADDS, so a
            // call deleted from a source file would keep its edge for ever.
            // `reconcile` is the re-index primitive — "write what it says now,
            // remove what it stopped saying, and touch nothing that belongs to
            // another file" (R10.6) — and it calls `persist::write` itself, so
            // this is the same write plus the release of the claims this file
            // no longer makes.
            //
            // `again` is the second read the brake needs, and the ONE exception
            // R1 records to "no stage re-reads source bytes": reconcile has no
            // IO of its own, so re-reading is the caller's business. Here it is
            // the text we were handed — this function is given the bytes, so a
            // re-read is the same bytes and the brake compares like with like.
            let for_again = facts.clone();
            let stated = crate::tasks::code_index::reconcile::Stated::Parsed(facts);
            let again =
                move || Ok(crate::tasks::code_index::reconcile::Stated::Parsed(for_again.clone()));
            let t0 = std::time::Instant::now();
            let reconciled = async {
                crate::tasks::code_index::reconcile::reconcile(pg, folder_id, &stated, &again).await
            }
            .instrument(tracing::debug_span!("indexer.phase", phase = "write"))
            .await?;
            let write_ms = t0.elapsed().as_millis() as i64;
            sensei_indexer::phases::PhaseSplits::record(|p| p.write_ms = Some(write_ms));
            Ok(match reconciled.wrote {
                crate::tasks::code_index::reconcile::Wrote::Facts(w) => Some(w),
                crate::tasks::code_index::reconcile::Wrote::Nothing => None,
            })
        }
        // No nodes and no edges, and the reason is already in `index`. Writing
        // nothing is the correct outcome, so it is `Ok` — and it is `None`
        // rather than an empty `Written`, which a caller could not tell from a
        // file that genuinely wrote zero rows.
        sensei_indexer::index::Indexed::Empty(_) => Ok(None),
    }
}

/// Per-repo world cache. See [`shared_world`] for why it exists and
/// [`forget_world`] for who is allowed to clear it.
fn cache()
-> &'static std::sync::Mutex<std::collections::HashMap<uuid::Uuid, std::sync::Arc<TellFile>>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<uuid::Uuid, std::sync::Arc<TellFile>>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Build the repo-wide world ONCE and hand out shared references to it.
///
/// The sets are ~15,800 rows on this repository and `process_file` runs per
/// FILE, so rebuilding per file would move tens of millions of rows per
/// scan. It would also be WRONG: `World` is a barrier artifact built from a
/// completed pass, and a world that grew as the scan progressed would let
/// file 500 resolve against more knowledge than file 1 — the same repository
/// would then index differently depending on order, which is exactly what R6
/// forbids. Stale within a scan is the contract, not a compromise.
///
/// An `Arc` rather than a clone because `World` BORROWS its collections;
/// copying them per file would reintroduce the cost the cache removes.
pub async fn shared_world(
    pg: &sensei_store::pg_store::PgStore,
    folder_id: &uuid::Uuid,
) -> Result<std::sync::Arc<TellFile>, String> {
    if let Some(found) = cache().lock().map_err(|_| "world cache poisoned")?.get(folder_id) {
        return Ok(found.clone());
    }
    let first_party = pg.first_party_packages(folder_id).await?;
    let (members, declared_names, returns_by_name) = pg.world_sets_for_folder(folder_id).await?;

    // `from_stored`, because these strings came OUT of the graph, where the
    // encoder put them. Re-deriving them here would be a second minting site
    // and the two would drift — which is the whole reason fqn minting has one
    // owner.
    let declared =
        declared_names.into_iter().map(sensei_model::model::code_graph::fqn::from_stored).collect();
    let returns = returns_by_name
        .into_iter()
        .map(|(f, t)| (sensei_model::model::code_graph::fqn::from_stored(f), t))
        .collect();

    let built = std::sync::Arc::new(TellFile::of_repo(first_party, members, declared, returns));
    cache().lock().map_err(|_| "world cache poisoned")?.insert(*folder_id, built.clone());
    Ok(built)
}

/// Drop the cached world for one repo.
///
/// ONE WRITER, and it is `process_repo_files` — the manifest gate, which
/// runs once per repo immediately before the file fan-out. A second
/// invalidation point would let the world change mid-scan and reintroduce
/// the order dependence the cache exists to prevent.
pub fn forget_world(folder_id: &uuid::Uuid) {
    if let Ok(mut c) = cache().lock() {
        c.remove(folder_id);
    }
}

/// Test-only: how many times a world has been built, so a test can assert
/// "once per scan" as a COUNT rather than by reading the code.
#[cfg(test)]
pub fn cached_world_count() -> usize {
    cache().lock().map(|c| c.len()).unwrap_or(0)
}

#[cfg(test)]
mod parse_task {
    use super::*;

    /// THE WORLD IS BUILT ONCE PER REPO SCAN, asserted as a count rather than
    /// read off the code.
    ///
    /// ~15,800 rows on this repository and `process_file` runs per FILE, so a
    /// rebuild per file moves tens of millions of rows per scan. It would also
    /// be WRONG: `World` is a barrier artifact from a completed pass, and one
    /// that grew mid-scan would let file 500 resolve against more knowledge than
    /// file 1 — the same repo indexing differently depending on order, which R6
    /// forbids.
    ///
    /// Breaking mutation: drop the cache lookup at the top of `shared` so every
    /// call rebuilds — the two Arcs no longer point at one allocation.
    #[tokio::test]
    async fn the_world_is_built_once_per_repo_and_shared() {
        let pg = PgStore::test_store().await;
        let folder = uuid::Uuid::new_v4();
        forget_world(&folder);

        let first = shared_world(&pg, &folder).await.expect("a world is built");
        let second = shared_world(&pg, &folder).await.expect("and reused");

        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "the second call rebuilt the world instead of sharing it — per-file \
             rebuilds move tens of millions of rows and break order independence"
        );

        // And the gate clears it: the next scan gets a fresh one.
        forget_world(&folder);
        let third = shared_world(&pg, &folder).await.expect("a later scan rebuilds");
        assert!(
            !std::sync::Arc::ptr_eq(&first, &third),
            "forget() did not clear the cache — a later scan would resolve against \
             a world from before its own changes"
        );
        forget_world(&folder);
    }

    /// `scanned` must stay empty. It is the one field R6 forbids reading, and a
    /// world carrying it would make placement depend on how much of the scan had
    /// happened yet.
    ///
    /// Breaking mutation: populate `scanned` in `shared`.
    #[tokio::test]
    async fn the_shared_world_never_carries_scanned() {
        let pg = PgStore::test_store().await;
        let folder = uuid::Uuid::new_v4();
        forget_world(&folder);
        let world = shared_world(&pg, &folder).await.expect("a world is built");
        assert!(
            world.world().scanned.is_empty(),
            "`scanned` is the field order-independence depends on staying empty"
        );
        forget_world(&folder);
    }

    /// **THE ONE MISSING JOIN: `index_file` -> `persist::write`.**
    ///
    /// Every piece of v2's per-file path is built and test-covered, and none of
    /// it is reachable from production: `index_file` (stage 11's I8, "one file
    /// in, nodes and edges out") and `persist::write` (stage 6) have no caller
    /// between them. `pipeline.rs` stops at the structure barrier by its own
    /// header — "writes NO nodes and NO edges, and enqueues no parse task" —
    /// and `TaskKind::ProcessFile` still runs v1. So this is the seam, and it
    /// is the whole of what a v2 rust cycle needs.
    ///
    /// **THE FIRST PASS RESOLVES NOTHING, AND THAT IS THE DESIGN RATHER THAN A
    /// GAP.** `index_file` is handed `TypeHomes::unknown()` because one file may
    /// not reach for a repo-wide table (S5). Its references therefore arrive as
    /// `Resolution::Unresolved`, and `persist` already has the shape for that:
    /// `TargetKey::Named` keys an edge by "the name it could not place" against
    /// the nullable `target_id`/`target_name` columns. Healing needs no pass —
    /// the fqn IS the join key, so when the file that DECLARES the target is
    /// indexed, its upsert fills the node in and every edge already pointing at
    /// that name is linked.
    ///
    /// So what this asserts is deliberately NOT "the edge resolved". It is that
    /// the facts reached the database at all, which is the property the seam
    /// owns. Resolution is the next file's business.
    ///
    /// MUTATION: drop the `persist::write` call from `index_and_persist` — the
    /// read-back is empty and the first assertion names what it got.
    #[tokio::test]
    async fn a_parsed_file_reaches_the_database() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        let pg = PgStore::test_store().await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();

        let rid = pg
            .add_watch_root(&root.to_string_lossy(), "v2_parse_seam", &serde_json::json!([]))
            .await
            .unwrap();
        let repo = root.to_string_lossy().to_string();
        pg.upsert_repo_kind(&rid, "git", "seam", &repo).await.unwrap();
        let (folder_id,): (uuid::Uuid,) =
            sqlx_core::query_as::query_as("SELECT id FROM sensei.folders WHERE abs_path = $1")
                .bind(&repo)
                .fetch_one(pg.pool())
                .await
                .unwrap();

        // Stage 3's barrier: the `files` row exists before the parse, which is
        // what lets node persistence fail closed on a missing one (R13).
        pg.upsert_file_row(
            &sensei_store::pg_store::FileFingerprint {
                folder_id: &folder_id,
                file_path: "src/lib.rs",
                mtime: sensei_store::pg_store::folders::BARRIER_MTIME,
                content_hash: sensei_store::pg_store::folders::BARRIER_HASH,
            },
            None,
        )
        .await
        .unwrap();

        let told = TellFile::about("p");
        let world = told.world();

        // The file on disk, in a crate its compiler can read: Rust's references
        // are placed by rust-analyzer, as in production (`process_file`).
        let text = "pub struct Widget;\npub fn make() -> Widget { Widget }\n";
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"p\"\n[workspace]\n").unwrap();
        std::fs::write(root.join("src/lib.rs"), text).unwrap();
        let engine = &sensei_indexer::lang::rust::compiler::RUST_ENGINE;
        let sessions = sensei_indexer::compiler_session::CompilerSessions::new(root);
        let project = sessions.project_for(engine, root).await.expect("rust-analyzer compiles");
        let declarations = sessions.declarations(&project);
        let compiled = sensei_indexer::lang::compiler::Compiled {
            index: &project.index,
            path: "src/lib.rs",
            declarations: &declarations,
        };

        let written = index_and_persist(
            &pg,
            &folder_id,
            sensei_indexer::index::FileInput {
                repo: &repo,
                path: "src/lib.rs",
                mode: sensei_indexer::index::Mode::New,
                package: "p",
                module: "lib",
                text,
                world: &world,
                compiled: sensei_indexer::index::Compile::Ran(&compiled),
            },
        )
        .await
        .expect("the seam writes");

        let stored =
            crate::tasks::code_index::persist::read_back(&pg, &folder_id).await.expect("read back");
        assert!(
            stored.symbols.iter().any(|s| s.name == "Widget"),
            "the declarations the walk read must reach the database: wrote {written:?}, read \
             back {:?}",
            stored.symbols.iter().map(|s| s.name.as_str()).collect::<Vec<_>>()
        );
        assert!(
            stored.symbols.iter().any(|s| s.name == "make"),
            "every declaration, not just the first: {:?}",
            stored.symbols.iter().map(|s| s.name.as_str()).collect::<Vec<_>>()
        );

        // **AND THE LADDER RAN.** This is the property the seam was missing:
        // before `index_file` placed its references, every one came back
        // `Reason::Unplaced` with no fqn, so persistence had nothing to point
        // an edge at and wrote `target_name` with a null target. Now a
        // reference the file's own text establishes is `Resolved`, which is
        // what lets `TargetRef::Internal { on_miss: CreateStub }` mint the
        // target node and reuse its id — no separate relink, and no
        // `target_id` fix-up pass.
        //
        // Asserted on `target_fqn` rather than on a count, because a count
        // passes on an edge that resolved to the wrong thing.
        let resolved: Vec<&str> = stored
            .references
            .iter()
            .filter_map(|r| match &r.target {
                crate::tasks::code_index::persist::TargetRow::Resolved { fqn, .. } => {
                    Some(fqn.as_str())
                }
                crate::tasks::code_index::persist::TargetRow::Unresolved { .. } => None,
            })
            .collect();
        let unplaced = stored
            .references
            .iter()
            .filter(|r| {
                matches!(
                    &r.target,
                    crate::tasks::code_index::persist::TargetRow::Unresolved {
                        reason: sensei_model::model::code_graph::facts::Reason::Unplaced,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(
            unplaced, 0,
            "`Reason::Unplaced` means the ladder never ran — it must be EMPTY once it has. \
             Resolved targets were {resolved:?}"
        );
        assert!(
            resolved.iter().any(|f| f.contains("Widget")),
            "`make() -> Widget` must reach a RESOLVED target the writer can stub and reuse \
             the id of: resolved {resolved:?}"
        );

        pg.remove_watch_root(&rid).await.ok();
    }

    /// **AN INDEXED FILE ATTRIBUTES ITS PHASES.** Parse, resolve, and write
    /// splits land in the task-local outbox for the executor to persist —
    /// so an 82-second file says where its seconds went.
    #[tokio::test]
    async fn an_indexed_file_records_parse_resolve_and_write_splits() {
        let pg = PgStore::test_store().await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        let rid = pg
            .add_watch_root(&root.to_string_lossy(), "phases-seam", &serde_json::json!([]))
            .await
            .unwrap();
        let repo = root.to_string_lossy().to_string();
        pg.upsert_repo_kind(&rid, "git", "seam", &repo).await.unwrap();
        let (folder_id,): (uuid::Uuid,) =
            sqlx_core::query_as::query_as("SELECT id FROM sensei.folders WHERE abs_path = $1")
                .bind(&repo)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        pg.upsert_file_row(
            &sensei_store::pg_store::FileFingerprint {
                folder_id: &folder_id,
                file_path: "src/lib.rs",
                mtime: sensei_store::pg_store::folders::BARRIER_MTIME,
                content_hash: sensei_store::pg_store::folders::BARRIER_HASH,
            },
            None,
        )
        .await
        .unwrap();
        let told = TellFile::about("p");
        let world = told.world();
        let text = "pub struct Widget;\npub fn make() -> Widget { Widget }\n";
        let phases = sensei_indexer::phases::scope(async {
            index_and_persist(
                &pg,
                &folder_id,
                sensei_indexer::index::FileInput {
                    repo: &repo,
                    path: "src/lib.rs",
                    mode: sensei_indexer::index::Mode::New,
                    package: "p",
                    module: "lib",
                    text,
                    world: &world,
                    compiled: sensei_indexer::index::Compile::NotRun,
                },
            )
            .await
            .expect("the seam writes");
            sensei_indexer::phases::PhaseSplits::take_json()
        })
        .await;
        let phases = phases.expect("splits recorded");
        for key in ["parse_ms", "resolve_ms", "write_ms"] {
            assert!(
                phases.get(key).and_then(|v| v.as_i64()).is_some_and(|ms| ms >= 0),
                "phase {key} recorded: {phases}"
            );
        }
        pg.remove_watch_root(&rid).await.ok();
    }
}

#[cfg(test)]
mod corpus {
    use super::*;
    use sensei_model::model::task::progress::TaskEvent;

    /// What to scan: `SENSEI_SCAN_DIR` if set, else the repo this crate lives
    /// in (`crates/senseid` up two levels). The override is how the same
    /// runner does the real rebuild over `~/Developer` instead of one repo.
    fn scan_dir() -> std::path::PathBuf {
        match std::env::var("SENSEI_SCAN_DIR") {
            Ok(d) => std::path::PathBuf::from(d).canonicalize().expect("SENSEI_SCAN_DIR"),
            Err(_) => std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .canonicalize()
                .unwrap(),
        }
    }

    /// The `folders_to_watch` row `dir` belongs under.
    ///
    /// Longest existing prefix wins. Creating a root nested inside another is
    /// the failure this avoids: the same directory would then be described by
    /// two trees with different `root_id`s, and `folder_ids_for_root` — which
    /// scopes reconcile — would return a different set depending on which one
    /// the caller started from.
    async fn resolve_watch_root(pg: &PgStore, dir: &std::path::Path) -> uuid::Uuid {
        let existing: Vec<(uuid::Uuid, String)> =
            sqlx_core::query_as::query_as("SELECT id, path FROM sensei.folders_to_watch")
                .fetch_all(pg.pool())
                .await
                .expect("list watch roots");

        let best = existing
            .iter()
            .filter(|(_, p)| dir.starts_with(p))
            .max_by_key(|(_, p)| p.len())
            .map(|(id, _)| *id);
        if let Some(id) = best {
            return id;
        }

        let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.folders_to_watch(path, name, status)
             VALUES($1, $2, 'watching'::sensei.watch_status)
             ON CONFLICT (path) DO UPDATE SET name = EXCLUDED.name
             RETURNING id",
        )
        .bind(dir.to_string_lossy().to_string())
        .bind(dir.file_name().unwrap().to_string_lossy().to_string())
        .fetch_one(pg.pool())
        .await
        .expect("create watch root");
        id
    }

    /// The THREE INGESTION ROUTES, against the real rokkit / kavach / dbd —
    /// local, github AT A VERSION TAG, and the published website (02b §3b).
    ///
    /// `#[ignore]`: network + database. Every library indexed so far arrived by
    /// the LOCAL route, so S9's precedence had never ranked more than one
    /// candidate. This is what puts three real routes in the table at once.
    ///
    /// The github arm is the one worth proving: `LibSource::GitHubTree`'s
    /// `branch` field goes straight into the contents API's `?ref=`, which
    /// resolves a TAG as readily as a branch — so docs can be pinned to the
    /// release they describe rather than to whatever `develop` holds today.
    ///
    /// `cargo test -p senseid --bin senseid three_routes -- --ignored --nocapture`
    /// Every stage is visible in the stream the UI already subscribes to
    /// (08 S1/S4).
    ///
    /// Before this, `scan_and_write_structure` emitted NOTHING — stages 1, 2, 2b
    /// and 3 ran silently, so a scan could only be waited on, not watched. The
    /// mechanism was never missing; the stages simply never reached it.
    ///
    /// Asserted as START-AND-TERMINAL PER STAGE rather than as a total count:
    /// "twelve events were emitted" is the kind of tally that is correct over
    /// the wrong population. A stage that emits a start and never finishes is
    /// exactly what leaves a UI spinning forever, and only the pairing catches
    /// it.
    #[tokio::test]
    async fn every_stage_reaches_the_progress_stream() {
        let pg = PgStore::test_store().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname=\"emit\"\nversion=\"0.1.0\"")
            .unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn a() {}").unwrap();

        let root_id = resolve_watch_root(&pg, tmp.path()).await;
        let (tx, mut rx) = tokio::sync::broadcast::channel(256);
        scan_and_write_structure(&pg, tmp.path(), &root_id, StageEvents::to(&tx)).await;

        let mut started: BTreeSet<String> = BTreeSet::new();
        let mut ended: BTreeSet<String> = BTreeSet::new();
        while let Ok(evt) = rx.try_recv() {
            match evt {
                TaskEvent::StageStarted { stage, .. } => {
                    started.insert(stage);
                }
                TaskEvent::StageCompleted { stage, .. } | TaskEvent::StageFailed { stage, .. } => {
                    ended.insert(stage);
                }
                _ => {}
            }
        }

        let expected: BTreeSet<String> =
            ["scan_root", "scan_repo", "library_discovery", "structure_write"]
                .into_iter()
                .map(String::from)
                .collect();
        assert_eq!(started, expected, "every stage announces itself");
        assert_eq!(
            ended, expected,
            "and every stage reaches a terminal event — a stage that starts and never ends is \
             what leaves the UI showing work that is already over"
        );

        pg.remove_watch_root(&root_id).await.ok();
    }

    /// **No silent caps** (08 S5). A stage that could not see everything says
    /// so, in the event, at the one moment it is knowable.
    ///
    /// A directory the scan could not descend is coverage it did not have.
    /// Reporting only "3 roots found" reads as having seen the whole tree, and
    /// nothing downstream can tell that reading from a complete one — which is
    /// the shape of wrong answer R4 ranks below no answer.
    #[tokio::test]
    async fn a_scan_that_could_not_see_everything_says_so() {
        let pg = PgStore::test_store().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname=\"cap\"\nversion=\"0.1.0\"")
            .unwrap();

        let locked = tmp.path().join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        // Running as root defeats the fixture — permissions do not apply — and a
        // test that silently passes because it measured nothing is worse than
        // one that is absent.
        if std::fs::read_dir(&locked).is_ok() {
            return;
        }

        let root_id = resolve_watch_root(&pg, tmp.path()).await;
        let (tx, mut rx) = tokio::sync::broadcast::channel(256);
        scan_and_write_structure(&pg, tmp.path(), &root_id, StageEvents::to(&tx)).await;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).ok();
        }

        let mut capped = None;
        while let Ok(evt) = rx.try_recv() {
            if let TaskEvent::StageCompleted { stage, capped: c, .. } = evt
                && stage == "scan_root"
            {
                capped = Some(c);
            }
        }
        let capped = capped.expect("scan_root completed, so it reported").expect(
            "a directory it could not descend is a CAP on coverage and must be named in the event",
        );
        assert!(
            capped.contains("unreadable"),
            "and the cap says what was missed, not merely that something was: {capped}"
        );

        pg.remove_watch_root(&root_id).await.ok();
    }

    /// One progress mechanism, not two (08 §2, §5).
    ///
    /// An earlier draft of the spec proposed an append-only
    /// `~/.sensei/scan-progress.jsonl` alongside the SSE stream. It was
    /// withdrawn, because two mechanisms mean the UI and the daemon can disagree
    /// about what a scan is doing and neither is wrong. This is what keeps the
    /// withdrawal from being re-invented by someone who did not read the spec.
    #[test]
    fn no_second_progress_channel_exists() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut read = 0;
        for entry in walkdir::WalkDir::new(&root) {
            let entry = entry.expect("the source tree must be readable");
            if entry.path().extension().is_none_or(|e| e != "rs") {
                continue;
            }
            // Only PRODUCTION code. A test may name the banned thing — this one
            // does, in its own assertion — and forbidding that would make the
            // guard unable to say what it guards against. Same split the fqn
            // guard uses, and the same reason.
            let body = std::fs::read_to_string(entry.path()).expect("a source file reads");
            let body = sensei_indexer::outside_tests(&body);
            let relative = entry.path().strip_prefix(&root).unwrap().display().to_string();
            read += 1;
            for banned in ["scan-progress", "scan_progress", "progress.jsonl"] {
                assert!(
                    !body.contains(banned),
                    "{relative} names `{banned}` — a second progress channel beside the SSE \
                     stream. Two mechanisms can disagree about what a scan is doing, which is \
                     why the JSONL draft was withdrawn; extend `TaskEvent` instead."
                );
            }
        }
        assert!(read > 100, "the guard read {read} files, so it nearly passed vacuously");
    }

    #[tokio::test]
    #[ignore]
    async fn three_routes_ingest_the_same_libraries() {
        use sensei_indexer::lib_indexer::{LibSource, resolve_library_pages};

        let pg = PgStore::connect_test().await.expect("connect");

        /// One library to ingest by all three routes:
        /// `(library, ecosystem, owner, repo, tag, website llms URL)`.
        type SeedLibrary = (
            &'static str,
            &'static str,
            &'static str,
            &'static str,
            &'static str,
            Option<&'static str>,
        );

        // The website URLs are the ones each library's OWN
        // `sensei.library.json` declares under `llms.index` — NOT a guessed
        // `/llms.txt`, and NOT GitHub's `homepage` field. Both of those led
        // somewhere wrong: kavach's repo homepage points at an unrelated
        // application, and `/llms.txt` is not where either library publishes.
        let libs: &[SeedLibrary] = &[
            (
                "rokkit",
                "npm",
                "devuser",
                "rokkit",
                "v1.4.1",
                Some("https://rokkit.sensei-hq.com/llms/index.txt"),
            ),
            (
                "kavach",
                "npm",
                "devuser",
                "kavach",
                "v1.1.3",
                Some("https://kavach.sensei-hq.com/llms/llms.txt"),
            ),
            (
                "dbd",
                "cargo",
                "sensei-hq",
                "dbd",
                "v0.12.6",
                Some("https://dbd.sensei-hq.com/llms.txt"),
            ),
        ];

        for (name, eco, owner, repo, tag, site) in libs {
            let lib_id = pg
                .upsert_library(&sensei_store::pg_store::LibraryRow {
                    name,
                    ecosystem: eco,
                    version: None,
                    description: None,
                    source_type: None,
                    base_url: None,
                })
                .await
                .unwrap_or_else(|e| panic!("{name}: upsert_library: {e}"));

            // ── github, AT THE VERSION TAG ───────────────────────────────
            let src = LibSource::GitHubTree {
                owner: (*owner).to_string(),
                repo: (*repo).to_string(),
                branch: (*tag).to_string(),
                path: "docs/llms".to_string(),
            };
            // The version these docs describe IS the tag, minus the `v`.
            let version = tag.trim_start_matches('v');
            match resolve_library_pages(&src, name).await {
                Ok(pages) => {
                    let mut n = 0;
                    for page in &pages {
                        if pg
                            .upsert_library_page(&LibraryPageRow {
                                library_id: &lib_id,
                                title: &page.doc.title,
                                url: Some(page.location.as_str()),
                                local_path: None,
                                description: Some(&page.doc.summary),
                                content: Some(&page.doc.content),
                                source_type: page.source_type,
                                component: page.doc.component.as_deref(),
                                package_name: None,
                                version: Some(version),
                            })
                            .await
                            .is_ok()
                        {
                            n += 1;
                        }
                    }
                    println!("  {name:8} github @{tag:10} -> {n:4} pages (version {version})");
                    assert!(n > 0, "{name}: the tag yielded no pages");
                }
                Err(e) => panic!("{name}: github @{tag} failed: {e}"),
            }

            // ── website ──────────────────────────────────────────────────
            let Some(url) = site else {
                println!("  {name:8} website              -- publishes no llms.txt");
                continue;
            };
            match resolve_library_pages(&LibSource::Website((*url).to_string()), name).await {
                Ok(pages) => {
                    let mut n = 0;
                    for page in &pages {
                        if pg
                            .upsert_library_page(&LibraryPageRow {
                                library_id: &lib_id,
                                title: &page.doc.title,
                                url: Some(page.location.as_str()),
                                local_path: None,
                                description: Some(&page.doc.summary),
                                content: Some(&page.doc.content),
                                source_type: page.source_type,
                                component: page.doc.component.as_deref(),
                                package_name: None,
                                // A site documents whatever is current. S11:
                                // `latest` IS a version, and recording it as one
                                // keeps the dedup key total.
                                version: Some("latest"),
                            })
                            .await
                            .is_ok()
                        {
                            n += 1;
                        }
                    }
                    println!("  {name:8} website              -> {n:4} pages (version latest)");
                    assert!(n > 0, "{name}: the website yielded no pages");
                }
                Err(e) => panic!("{name}: website {url} failed: {e}"),
            }
        }

        // ── S9 across THREE REAL ROUTES ──────────────────────────────────
        // Until now every library arrived by the local route, so the
        // precedence had never ranked more than one candidate. dbd now holds
        // 0.13.0 (local, its working tree), 0.12.6 (github, the tag) and
        // `latest` (website) — three sources, three versions.
        use sensei_model::model::libraries::docs_source::{
            DocCandidate, DocRoute, VersionFit, choose_docs,
        };
        let dbd = [
            DocCandidate { route: DocRoute::Local, version: Some("0.13.0".into()) },
            DocCandidate { route: DocRoute::GitHub, version: Some("0.12.6".into()) },
            DocCandidate { route: DocRoute::Website, version: Some("latest".into()) },
        ];

        // A project ON the released version gets the GITHUB tag — not the
        // website, which outranks it, and not the local tree that is ahead.
        // This is the inversion the whole rule exists for.
        let pinned = choose_docs("0.12.6", &dbd).unwrap();
        println!("\n  S9  pin 0.12.6 -> {:?} {:?}", pinned.route, pinned.fit);
        assert_eq!(pinned.route, DocRoute::GitHub);
        assert_eq!(pinned.fit, VersionFit::Exact);

        // A project on a version NOBODY holds gets the closest, LABELLED.
        let other = choose_docs("0.12.0", &dbd).unwrap();
        println!("  S9  pin 0.12.0 -> {:?} {:?}", other.route, other.fit.label());
        assert_eq!(other.route, DocRoute::GitHub, "0.12.6 is closer than 0.13.0");
        assert!(other.fit.label().is_some(), "a wrong-version answer must say so");
    }

    /// Run stages 1-3 against THIS repository and write the structure.
    ///
    /// `#[ignore]` because it needs a database and writes real rows — the same
    /// reason stage 2's corpus check is ignored. Run it deliberately:
    ///
    /// ```text
    /// A SCANNED REPOSITORY REACHES THE JUNCTION, not just `folders.workspace_id`.
    ///
    /// `sensei.repositories_in_workspaces` is where membership now lives (#210), and
    /// every view migrated onto `folder_workspaces` reads it and nothing else. The
    /// scan path had both ids in hand — `upsert_repository` returns the
    /// repository, `get_or_create_workspace_by_name` the workspace — and wrote
    /// neither into the junction: the only writer, `set_folder_workspace`, has no
    /// production caller at all, every call site being inside `mod tests`.
    ///
    /// So the junction held only what the one-time 2026-09-30 backfill put
    /// there. A repository scanned after it resolved to NO workspace, and because
    /// `folder_workspaces` inner-joins the junction, that repository's rows simply
    /// ceased to exist in every migrated view — an empty result indistinguishable
    /// from a genuinely empty one, which is the exact failure the no-fabrication
    /// rule exists to prevent, in its silent-absence direction.
    ///
    /// Asserted on a repository this test creates, so it cannot pass on the
    /// backfill's residue.
    ///
    /// Mutation that must break this test: drop the `link_workspace_repository`
    /// call from `write_one_repo`.
    #[tokio::test]
    async fn a_scanned_repository_records_its_workspace_in_the_junction() {
        let pg = PgStore::test_store().await;
        let tmp = tempfile::tempdir().unwrap();
        // A name unique to this run: a shared `sensei_test` carries other runs'
        // workspaces, and a fixed name would let a previous run's junction row
        // satisfy the assertion.
        let name = format!("junction{}", uuid::Uuid::new_v4().simple());
        let repo = tmp.path().join(&name);
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), format!("[package]\nname=\"{name}\"\n")).unwrap();

        let root_id = resolve_watch_root(&pg, tmp.path()).await;
        let summary =
            scan_and_write_structure(&pg, tmp.path(), &root_id, StageEvents::none()).await;
        let written =
            summary.repos.iter().find(|r| r.repository_id.is_some()).expect("repo written");
        let repository_id = written.repository_id.expect("repository row");

        let linked: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "SELECT p.name FROM sensei.repositories_in_workspaces pr
               JOIN sensei.workspaces p ON p.id = pr.workspace_id
              WHERE pr.repository_id = $1",
        )
        .bind(repository_id)
        .fetch_all(pg.pool())
        .await
        .expect("read junction");

        assert_eq!(
            linked,
            vec![name.clone()],
            "a freshly scanned repository is absent from `repositories_in_workspaces`, so every view \
             resolving through `folder_workspaces` silently drops it"
        );

        // And the resolution the views actually perform must agree, or the
        // junction row is present but unreachable.
        let resolved: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "SELECT DISTINCT workspace FROM sensei.folder_workspaces WHERE folder_id = $1",
        )
        .bind(written.folder_id.expect("folder row"))
        .fetch_all(pg.pool())
        .await
        .expect("read folder_workspaces");
        assert_eq!(resolved, vec![name], "`folder_workspaces` cannot resolve the scanned repo");
    }

    /// A README that opts into a workspace (`workspace:` frontmatter) is grouped
    /// there by THIS scan too, the same rule `tasks::code_index::workspace::resolve_workspace` applies.
    /// Otherwise one `sensei scan` puts the repo in two workspaces: the grouped
    /// one, and a second named after its folder.
    ///
    /// Mutation that must break this test: name the workspace after the folder
    /// in `write_one_repo` again.
    #[tokio::test]
    async fn a_readme_workspace_groups_the_scanned_repository_and_mints_no_folder_workspace() {
        let pg = PgStore::test_store().await;
        let tmp = tempfile::tempdir().unwrap();
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let (folder, grouped) = (format!("member{tag}"), format!("group{tag}"));
        let repo = tmp.path().join(&folder);
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("README.md"), format!("---\nworkspace: {grouped}\n---\n# m\n"))
            .unwrap();

        let root_id = resolve_watch_root(&pg, tmp.path()).await;
        let summary =
            scan_and_write_structure(&pg, tmp.path(), &root_id, StageEvents::none()).await;
        let written =
            summary.repos.iter().find(|r| r.repository_id.is_some()).expect("repo written");

        let linked: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "SELECT p.name FROM sensei.repositories_in_workspaces pr
               JOIN sensei.workspaces p ON p.id = pr.workspace_id
              WHERE pr.repository_id = $1",
        )
        .bind(written.repository_id.expect("repository row"))
        .fetch_all(pg.pool())
        .await
        .expect("read junction");
        assert_eq!(linked, vec![grouped], "the README's workspace is the repo's only workspace");

        let minted: i64 = sqlx_core::query_scalar::query_scalar(
            "SELECT count(*) FROM sensei.workspaces WHERE name = $1",
        )
        .bind(&folder)
        .fetch_one(pg.pool())
        .await
        .expect("count");
        assert_eq!(minted, 0, "no workspace named after the folder");
    }

    /// #14: rescanning after the README's `workspace:` flips A → B must take
    /// the repository OUT of A (its membership there was scan-derived),
    /// leaving only B — while the A workspace ROW itself persists (the scan
    /// reports emptied workspaces; it never deletes them — the discovery
    /// reaper owns deletion, on its grace).
    ///
    /// Mutation that must break this test: drop the
    /// `reconcile_scan_membership_for_repository` call from `write_one_repo`.
    #[tokio::test]
    async fn a_rescan_after_workspace_flip_leaves_only_the_new_workspace() {
        let pg = PgStore::test_store().await;
        let tmp = tempfile::tempdir().unwrap();
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let folder = format!("flip{tag}");
        let (ws_a, ws_b) = (format!("flipa{tag}"), format!("flipb{tag}"));
        let repo = tmp.path().join(&folder);
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("README.md"), format!("---\nworkspace: {ws_a}\n---\n# f\n"))
            .unwrap();

        let root_id = resolve_watch_root(&pg, tmp.path()).await;
        let first = scan_and_write_structure(&pg, tmp.path(), &root_id, StageEvents::none()).await;
        let written = first.repos.iter().find(|r| r.repository_id.is_some()).expect("repo written");
        let repository_id = written.repository_id.expect("repository row");

        // The flip: same repo, new declaration, rescan.
        std::fs::write(repo.join("README.md"), format!("---\nworkspace: {ws_b}\n---\n# f\n"))
            .unwrap();
        let _second =
            scan_and_write_structure(&pg, tmp.path(), &root_id, StageEvents::none()).await;

        let linked: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "SELECT p.name FROM sensei.repositories_in_workspaces pr
               JOIN sensei.workspaces p ON p.id = pr.workspace_id
              WHERE pr.repository_id = $1 ORDER BY p.name",
        )
        .bind(repository_id)
        .fetch_all(pg.pool())
        .await
        .expect("read junction");
        assert_eq!(
            linked,
            vec![ws_b.clone()],
            "after the flip the repo is only in B — the scan-derived A membership must be gone"
        );

        let a_rows: i64 = sqlx_core::query_scalar::query_scalar(
            "SELECT count(*) FROM sensei.workspaces WHERE name = $1",
        )
        .bind(&ws_a)
        .fetch_one(pg.pool())
        .await
        .expect("count A");
        assert_eq!(a_rows, 1, "the scan never deletes the emptied workspace row");
    }

    /// #19 2.1 precedence, corrected: a MANUAL placement outranks the
    /// README declaration on every rescan — the flip test above covers
    /// scan rows yielding, this covers manual rows sticking. A user who
    /// placed the repo by hand (Settings · Workspaces add, team connect)
    /// must not have the scan re-file it under the README's workspace.
    #[tokio::test]
    async fn a_manual_placement_outranks_the_readme_workspace_on_rescan() {
        let pg = PgStore::test_store().await;
        let tmp = tempfile::tempdir().unwrap();
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let folder = format!("manual{tag}");
        let declared = format!("declared{tag}");
        let placed = format!("placed{tag}");
        let repo = tmp.path().join(&folder);
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join("README.md"), format!("---\nworkspace: {declared}\n---\n# f\n"))
            .unwrap();

        let root_id = resolve_watch_root(&pg, tmp.path()).await;
        let first = scan_and_write_structure(&pg, tmp.path(), &root_id, StageEvents::none()).await;
        let written = first.repos.iter().find(|r| r.repository_id.is_some()).expect("repo written");
        let repository_id = written.repository_id.expect("repository row");

        // The hand placement: manual row into `placed`.
        let placed_id = pg.create_workspace(&placed, None, None).await.unwrap();
        pg.link_workspace_repository(&placed_id, &repository_id).await.unwrap();

        let _second =
            scan_and_write_structure(&pg, tmp.path(), &root_id, StageEvents::none()).await;

        let linked: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "SELECT p.name FROM sensei.repositories_in_workspaces pr
               JOIN sensei.workspaces p ON p.id = pr.workspace_id
              WHERE pr.repository_id = $1 ORDER BY p.name",
        )
        .bind(repository_id)
        .fetch_all(pg.pool())
        .await
        .expect("read junction");
        assert_eq!(
            linked,
            vec![placed.clone()],
            "the manual placement stands; the scan-derived declared row is gone"
        );
    }

    /// cargo test -p senseid --lib tasks::code_index::pipeline::corpus -- --ignored --nocapture
    /// ```
    ///
    /// Defaults to `sensei_test`. Point it at another database with
    /// `TEST_DATABASE_URL`.
    #[tokio::test]
    #[ignore]
    async fn scan_this_repo_and_write_structure() {
        let pg = PgStore::connect_test().await.expect("connect");
        let root = scan_dir();

        // The watch root every folder hangs off. Resolve to the LONGEST
        // EXISTING root that contains the scan dir before creating one:
        // `~/Developer` is already a watch root here, and adding a
        // second one nested inside it would give this repo's folders a
        // different root_id from every sibling repo's — two trees describing
        // one directory. Only a scan dir under no existing root gets a new one.
        let root_id = resolve_watch_root(&pg, &root).await;

        let t = std::time::Instant::now();
        let summary = scan_and_write_structure(&pg, &root, &root_id, StageEvents::none()).await;
        let elapsed = t.elapsed();

        println!("\n── stages 1-3 over {} ──", root.display());
        println!("roots found     {}", summary.roots_found);
        println!("folders written {}", summary.total_folders());
        println!("files written   {}", summary.total_files());
        println!("manifests       {}", summary.total_manifests());
        let ext: u32 = summary.repos.iter().map(|r| r.external_deps).sum();
        let loc: u32 = summary.repos.iter().map(|r| r.local_deps).sum();
        let pinned: u32 = summary.repos.iter().map(|r| r.deps_pinned_by_lockfile).sum();
        println!("external deps   {ext} ({pinned} corrected by a lockfile)");
        println!("local deps      {loc}");
        let libs: Vec<&RepoResult> = summary.repos.iter().filter(|r| r.library.is_some()).collect();
        println!("libraries       {}", libs.len());
        for l in &libs {
            println!(
                "  library {:14} packages={:<4} pages={:<5} {}",
                l.library.as_deref().unwrap_or(""),
                l.library_packages,
                l.library_pages,
                l.library_docs_error.as_deref().unwrap_or("")
            );
        }
        for r in &summary.repos {
            println!(
                "  {} -> repo={:?} folders={} files={} manifests={} lockfiles={} submodules={} \
                 added={} changed={} unchanged={} removed={}",
                r.abs_path,
                r.repository_id.is_some(),
                r.folders,
                r.files,
                r.manifests,
                r.lockfiles,
                r.submodules,
                r.added,
                r.changed,
                r.unchanged,
                r.removed
            );
        }
        let errors = summary.errors();
        for e in &errors {
            println!("  ERROR {e}");
        }
        println!("elapsed         {elapsed:?}\n");

        assert!(errors.is_empty(), "structure write reported failures");
        assert!(summary.roots_found >= 1, "at least one repo root");
        assert!(summary.total_files() > 1_000, "this repo has thousands of files");
        assert!(
            summary.total_manifests() >= 18,
            "stage 2 measured 18 manifests in this repo alone"
        );
    }
}
