//! Process phase: index repos, folders, and files; handle deletions.

use super::super::executor::TaskContext;

use super::super::Task;
use sensei_model::fsutil::classify_unscannable;
use sensei_store::pg_store::NodeRow;
use std::path::Path;
use tracing::Instrument;

// ── Process Repo ──────────────────────────────────────────────────────────

// ── Reconcile identity ─────────────────────────────────────────────────────

/// Reconcile a workspace root's identity FROM its README frontmatter — folder
/// props (incl. the frontmatter snapshot), icons, workspace identity, role,
/// repository_namespaces and the detected stacks' pack adoptions.
/// Filesystem-READ-ONLY (it never writes the README, so it can't trigger a
/// file-change loop), idempotent, and additive. Shared by the
/// scan pipeline (process_git_folder) and the watcher's ReconcileRepoMetadata task.
pub async fn reconcile_repo_identity(
    ctx: &TaskContext,
    repo_abs_path: &str,
) -> Result<u32, String> {
    use sensei_indexer::adapters::metadata;
    let repo_path = Path::new(repo_abs_path);

    let Some(folder) = ctx.pg().get_repo_by_path(repo_abs_path).await.ok().flatten() else {
        return Ok(0); // not a registered folder
    };
    // Only workspace roots carry identity. A README inside a subfolder
    // (kind='folder') must not reconcile workspace/namespace/icon state.
    if !matches!(folder["kind"].as_str(), Some("git" | "standalone" | "subtree")) {
        return Ok(0);
    }
    let Some(folder_id) = sensei_model::util::json_uuid(&folder["id"]) else {
        return Ok(0);
    };

    let fm = metadata::read_frontmatter(repo_path).unwrap_or_default();
    let icon = metadata::scan_icons(repo_path);
    let links = sensei_indexer::adapters::external_links::scan_external_links(repo_path);
    let summary = metadata::extract_summary(repo_path);
    let stack = sensei_indexer::scan_logic::detect_stack(repo_path);

    // Folder props: scanned metadata + the parsed frontmatter blob. The
    // frontmatter snapshot here is what reconcile_repo_metadata compares against to
    // suppress no-op re-reconciles.
    let meta = serde_json::json!({
        "icon": icon,
        "external_links": links.links,
        "summary": summary,
        "frontmatter": serde_json::to_value(&fm).unwrap_or(serde_json::Value::Null),
    });
    if let Err(e) = ctx.pg().set_folder_props(&folder_id, &meta).await {
        tracing::warn!(folder_id = %folder_id, error = %e, "set_folder_props (reconcile meta) failed");
    }

    // Icon variants + URL-vs-repo-relative classification (root READMEs only).
    if let Some(icon_path) = fm.icon.as_deref() {
        let mut icons = serde_json::json!({
            "custom": icon_path,
            "custom_is_url": metadata::icon_is_url(icon_path),
        });
        if let Some(dark) = fm.icon_dark.as_deref() {
            icons["custom_dark"] = serde_json::json!(dark);
            icons["custom_dark_is_url"] = serde_json::json!(metadata::icon_is_url(dark));
        }
        if let Err(e) = ctx.pg().set_folder_icons(&folder_id, &icons).await {
            tracing::warn!(folder_id = %folder_id, error = %e, "set_folder_icons failed");
        }
    }

    // Workspace identity + role + namespaces (only when linked to a workspace).
    if let Some(pid) = folder["workspace_id"].as_str().and_then(|s| uuid::Uuid::parse_str(s).ok()) {
        // Authoritative workspace name (matches what the scan created) for the
        // `workspace`-rung namespace; fall back to frontmatter / folder name. Fetched
        // once and reused below for icon inference (name + current icon).
        let workspace = ctx.pg().get_workspace(&pid).await.ok().flatten();
        let workspace_name = workspace
            .as_ref()
            .and_then(|p| p["name"].as_str().map(String::from))
            .or_else(|| fm.workspace.clone())
            .or_else(|| folder["name"].as_str().map(String::from))
            .unwrap_or_default();

        let id_stack: Vec<String> =
            if fm.stack.is_empty() { stack.clone() } else { fm.stack.clone() };
        let mut tags: Vec<String> = Vec::new();
        if let Some(role) = fm.role.as_deref() {
            // Keep the raw role as a workspace tag (lossless).
            tags.push(format!("role:{role}"));
        }
        // folder.role enum: explicit README frontmatter wins; otherwise infer it
        // from the folder's manifest + layout so monorepo members are classified
        // automatically (library / tool / website). See `role_reconciliation` for
        // the write-vs-skip decision that reconciles stale pre-refactor rows.
        let folder_role = fm
            .role
            .as_deref()
            .and_then(metadata::folder_role_from_frontmatter)
            .or_else(|| sensei_indexer::scan_logic::infer_role(repo_path));
        if let Some(role_arg) = role_reconciliation(folder_role, fm.role.as_deref()) {
            ctx.pg().update_folder_role(&folder_id, role_arg).await.unwrap_or_else(
                |e| tracing::warn!(folder_id = %folder_id, error = %e, "update_folder_role failed"),
            );
        }
        if let Some(org) = fm.organization.as_deref() {
            tags.push(format!("org:{}", metadata::slugify(org)));
        }
        if let Err(e) = ctx
            .pg()
            .set_workspace_identity(
                &pid,
                &sensei_store::pg_store::WorkspaceIdentity {
                    description: fm.summary.as_deref(),
                    client: fm.client.as_deref(),
                    stack: &id_stack,
                    tags: &tags,
                },
            )
            .await
        {
            tracing::warn!(workspace_id = %pid, error = %e, "set_workspace_identity (reconcile) failed");
        }

        // Deterministic workspace-icon inference — fills the generic 場 fallback
        // so the workspace card shows something recognisable (repo logo /
        // kanji-from-stack / letter initial). Never overrides an author choice;
        // only upgrades a prior machine icon; non-fatal. [[pipeline/workspace-icon]].
        //
        // The logo tier is LIVE: the scanned repo-relative asset path
        // (`icon.path`, from `scan_icons` above) is passed through so a detected
        // logo wins as `{kind:"image", value:<rel path>}`. The daemon serves the
        // bytes at `GET /api/workspaces/{id}/icon` (path-safety in
        // `analysis::workspace_icon::read_icon_bytes`), and the app renders it with
        // a kanji fallback on image error.
        use crate::analysis::workspace_icon::{IconDecision, infer_icon};
        let logo_paths: Vec<String> = icon.path.iter().cloned().collect();
        let existing_icon =
            workspace.as_ref().map(|p| p["icon"].clone()).unwrap_or(serde_json::Value::Null);
        if let IconDecision::Set(inferred) =
            infer_icon(&workspace_name, &id_stack, &existing_icon, &logo_paths)
            && let Err(e) = ctx
                .pg()
                .set_workspace_icon(
                    &pid,
                    &serde_json::to_value(&inferred).unwrap_or(serde_json::Value::Null),
                )
                .await
        {
            tracing::warn!(workspace_id = %pid, error = %e, "set_workspace_icon (reconcile) failed");
        }

        // The ladder is dōjō → workspace → repository (#318 R6, D25). The
        // README names the organization (the dōjō's rung); the workspace is the
        // workspace's own. A team or client is not a rung (D25/D32), so the
        // README's `team:` makes no namespace.
        let mut ns: Vec<(&str, String)> = Vec::new();
        if let Some(org) = fm.organization.as_deref() {
            ns.push(("organization", org.to_string()));
        }
        if !workspace_name.is_empty() {
            ns.push(("workspace", workspace_name.clone()));
        }
        // The namespace ROWS are all created — the `workspace` one included,
        // because it is the workspace's governance identity and the dōjō reads
        // its slug. What differs is what gets BOUND.
        //
        // Only repository facts are bound, and they are bound to the
        // REPOSITORY. A `workspace`-scope namespace is deliberately NOT bound:
        // membership is `repositories_in_workspaces`, and binding it here would be a
        // second writer for the same fact — which is how eight folders came to
        // claim a workspace their repository does not belong to.
        // `namespaces_for_folder` reaches the workspace namespace through the
        // workspace instead, so nothing downstream loses it.
        let repository_id = match ctx.pg().repository_id_for_folder(&folder_id).await {
            Ok(rid) => rid,
            Err(e) => {
                tracing::warn!(folder_id = %folder_id, error = %e, "repository_id_for_folder failed");
                None
            }
        };
        for (scope, name) in &ns {
            let slug = metadata::slugify(name);
            if slug.is_empty() {
                continue;
            }
            let Ok(ns_id) = ctx.pg().upsert_namespace(scope, name, &slug).await else {
                continue;
            };
            if *scope == "workspace" {
                continue;
            }
            let Some(rid) = repository_id else {
                // A repo-root folder with no `repositories` row cannot hold a
                // namespace. Say so rather than dropping the binding quietly —
                // the same silence that hid the missing junction writer.
                tracing::warn!(folder_id = %folder_id, ns_id = %ns_id, scope,
                    "namespace not bound: folder carries no repository");
                continue;
            };
            ctx.pg().link_repository_namespace(&rid, &ns_id).await
                .unwrap_or_else(|e| tracing::warn!(repository_id = %rid, ns_id = %ns_id, error = %e, "link_repository_namespace failed"));
        }

        // A stack is a pack applied at a level, not a level (D29): each detected
        // stack adopts its `stack:<slug>` pack at the repository's own namespace
        // (D33) — the reach the retired `technology` binding had. Additive, as
        // that binding was.
        for lang in &id_stack {
            let slug = metadata::slugify(lang);
            if slug.is_empty() {
                continue;
            }
            let Some(rid) = repository_id else {
                tracing::warn!(folder_id = %folder_id, stack = %lang,
                    "stack pack not adopted: folder carries no repository");
                continue;
            };
            if let Err(e) = ctx.pg().adopt_stack_pack(&rid, &slug, lang).await {
                tracing::warn!(repository_id = %rid, stack = %lang, error = %e, "adopt_stack_pack failed");
            }
        }
    }

    // Sub-project roles: classify each nested sub-project (declared workspace
    // members and standalone sub-apps like a `site/`) so a monorepo's packages,
    // crates and apps are individually typed (library / tool / website). Only
    // runs for monorepo roots — a single-package repo has nothing nested to
    // find. Role assignment is independent of workspace membership.
    if sensei_indexer::scan_logic::is_monorepo(repo_path)
        && let Some(root_id) = sensei_model::util::json_uuid(&folder["root_id"])
    {
        for sub in sensei_indexer::scan_logic::find_subprojects(repo_path, 3) {
            let Some(role) = sensei_indexer::scan_logic::infer_role(&sub) else { continue };
            let sub_abs = sub.to_string_lossy().to_string();
            let rel = sub.strip_prefix(repo_path).unwrap_or(&sub).to_string_lossy().to_string();
            let name = sub.file_name().and_then(|n| n.to_str()).unwrap_or(rel.as_str()).to_string();
            // D5a: a monorepo sub-project is a `workspace_member` (not a plain
            // structural `folder`) — its own boundary in the graph, keeping the
            // inferred role. The kind-aware upsert relabels an existing `folder`
            // member but never reclassifies a nested project root.
            match ctx
                .pg()
                .upsert_subfolder(&sensei_store::pg_store::SubfolderRow {
                    root_id: &root_id,
                    kind: "module",
                    name: &name,
                    path: &rel,
                    abs_path: &sub_abs,
                    parent_id: Some(&folder_id),
                })
                .await
            {
                Ok(sub_id) => {
                    if let Err(e) = ctx.pg().update_folder_role(&sub_id, Some(role)).await {
                        tracing::warn!(sub = %sub_abs, error = %e, "sub-project update_folder_role failed");
                    }
                }
                Err(e) => {
                    tracing::warn!(sub = %sub_abs, error = %e, "sub-project upsert_subfolder failed")
                }
            }
        }
    }
    Ok(1)
}

/// Watcher-triggered re-reconcile: re-apply identity when a workspace-root README
/// changes — but only if its frontmatter actually differs from the snapshot we
/// last stored. The change-detection makes a frontmatter write-back (#22) or a
/// body-only README edit a no-op, so a UI-driven change → README write → watcher
/// event neither loops nor churns the DB. `task.path` is the workspace-root abs
/// path (set by the watcher).
pub async fn reconcile_repo_metadata(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    use sensei_indexer::adapters::metadata;
    let repo_path = Path::new(&task.path);

    let fresh = serde_json::to_value(metadata::read_frontmatter(repo_path).unwrap_or_default())
        .unwrap_or(serde_json::Value::Null);
    let stored = ctx
        .pg()
        .get_repo_by_path(&task.path)
        .await
        .ok()
        .flatten()
        .and_then(|f| f.get("props").and_then(|p| p.get("frontmatter")).cloned());
    if stored.as_ref() == Some(&fresh) {
        tracing::debug!("reconcile_repo_metadata: {} — frontmatter unchanged, skipping", task.path);
        return Ok(0);
    }

    tracing::info!("reconcile_repo_metadata: {} — frontmatter changed, reconciling", task.path);
    reconcile_repo_identity(ctx, &task.path).await
}

// ── Process Folder ────────────────────────────────────────────────────────

/// Create module node for a folder.
pub async fn process_folder(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    // folder_path is the repo's abs_path by contract — look the row up
    // directly instead of round-tripping through name (which can collide
    // across roots and breaks for subtrees whose DB name is a composite
    // like "sensei:homebrew").
    let folder = ctx.pg().get_repo_by_path(&task.folder_path).await.ok().flatten();
    let folder_id = folder.as_ref().and_then(|f| sensei_model::util::json_uuid(&f["id"]));

    let rel_dir = Path::new(&task.path)
        .strip_prefix(Path::new(&task.folder_path))
        .unwrap_or(Path::new(&task.path))
        .to_string_lossy()
        .to_string();

    // Write module node to PG
    if let Some(ref fid) = folder_id {
        let mod_name =
            if rel_dir.is_empty() { "(root)".to_string() } else { rel_dir.replace('\\', "/") };
        if let Err(e) = ctx.pg().upsert_dir_node(fid, "module", &mod_name, &task.path).await {
            tracing::warn!(folder_id = %fid, module = %mod_name, error = %e, "upsert_node (module) failed");
        }
    }

    Ok(0)
}

// ── Process File ──────────────────────────────────────────────────────────

/// Parse a single file using file_processor, then write results to graph.
/// Test-only fault seam (D6c-trigger): lets a test force a fatal DB-write
/// failure for a specific file path, so the fatal path (folder → `failed`,
/// `Err`, no `files` row advance) is exercised without needing a live DB fault.
#[cfg(test)]
pub(super) mod fault {
    use std::collections::HashSet;
    use std::sync::Mutex;

    static FAIL_PATHS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

    /// Force the next `process_file` on `abs_path` to hit the fatal path.
    pub fn fail_for(abs_path: &str) {
        FAIL_PATHS.lock().unwrap().get_or_insert_with(HashSet::new).insert(abs_path.to_string());
    }
    /// Stop forcing failure for `abs_path`.
    pub fn clear(abs_path: &str) {
        if let Some(set) = FAIL_PATHS.lock().unwrap().as_mut() {
            set.remove(abs_path);
        }
    }
    /// Whether `abs_path` is currently marked to fail.
    pub fn should_fail(abs_path: &str) -> bool {
        FAIL_PATHS.lock().unwrap().as_ref().is_some_and(|s| s.contains(abs_path))
    }
}

/// What a parse of a compiled-language file does about its project's compile
/// (add-two-phase-placement D1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompileStep {
    /// A current compile is at hand: place with it.
    PlaceNow,
    /// A live edit with no current compile: index the symbols now, calls
    /// `placement_pending`, and queue a placement pass.
    Provisional,
    /// A scan or a placement pass: wait for the compile, as before.
    Wait,
}

/// The step for a parse: `live` and `awaits_compile` from its task, `ready`
/// whether a current compile is at hand.
pub fn compile_step(live: bool, awaits_compile: bool, ready: bool) -> CompileStep {
    match (live && !awaits_compile, ready) {
        (true, true) => CompileStep::PlaceNow,
        (true, false) => CompileStep::Provisional,
        (false, _) => CompileStep::Wait,
    }
}

pub async fn process_file(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    let abs_path = &task.path;

    // Pruned-at-walk paths (#88, #52): the scan never created a `files` row
    // for them, so parsing would fail deep in upsert on the missing-row
    // invariant. The watcher's `should_watch_path` already filters these
    // events; this guard covers stale/direct tasks. Segments are judged
    // repo-relative (a `src` ABOVE the folder root is not source layout),
    // against the scan's single owner list. Like the unscannable skip
    // below, this returns Ok — an Err would block the folder barrier.
    {
        let fpath = std::path::Path::new(abs_path);
        let rel = fpath.strip_prefix(&task.folder_path).unwrap_or(fpath);
        let mut under_src = false;
        let mut pruned = false;
        for seg in rel.components() {
            let name = seg.as_os_str().to_string_lossy();
            if sensei_indexer::scan_logic::is_prune_dir(&name, under_src) {
                pruned = true;
                break;
            }
            if name == "src" {
                under_src = true;
            }
        }
        if pruned {
            tracing::debug!(file = %abs_path, "process_file: path under a pruned directory — not indexed");
            return Ok(0);
        }
    }

    // Skip files we can't parse as source text. Returning Ok (not Err) is
    // critical: a failed ProcessFile task would block its folder's
    // post-processing barrier, leaving the folder stuck at 'discovered'. The
    // rule is the scan's own (`classify_unscannable`): the watcher enqueues this
    // task straight from a file change, past the scan, so a second, narrower
    // test here would parse what the scan refuses — a file past the parse
    // bounds (#178) among them.
    let fpath = std::path::Path::new(abs_path);
    let ext = fpath.extension().and_then(|e| e.to_str()).unwrap_or("");
    if classify_unscannable(fpath, ext).is_some() {
        return Ok(0);
    }

    // Lookup once by abs_path; folder name comes from the DB row so subtree
    // composite names ("sensei:homebrew") survive as the repo_id passed to
    // downstream processors that namespace symbol IDs by repo.
    let folder = ctx.pg().get_repo_by_path(&task.folder_path).await.ok().flatten();
    let folder_name =
        folder.as_ref().and_then(|r| r["name"].as_str()).unwrap_or_else(|| task.folder_name());

    // Parse on a blocking thread. Parsing is synchronous, CPU-bound work; left
    // on the async runtime it blocks the worker's poll() — and a parse that
    // wedges (a pathological input, or a shared non-Sync parser contended by
    // concurrent files) would freeze the thread *inside* poll(), which the
    // executor watchdog cannot preempt (tokio::timeout only fires when the
    // future yields Pending). spawn_blocking moves it off the runtime so the
    // worker yields, the watchdog can fire, and one bad file can't wedge the
    // pool. A read/parse error is tolerated (skip, don't fail) so it never
    // blocks the folder's post-processing barrier.
    let folder_id = folder.as_ref().and_then(|f| sensei_model::util::json_uuid(&f["id"]));

    // ── RUST IS v2's. v1 IS GONE FOR IT ───────────────────────────────────────
    //
    // `index_file` reads the file and PLACES its references; `persist::write`
    // writes the facts and resolves each edge target to a node id as it goes —
    // `OnMiss::CreateStub` mints the node for a target no file has declared yet
    // and the edge carries that id, so a later scan of the DECLARING file fills
    // the same fqn in. Nothing is relinked, because the id was never wrong.
    //
    // **NO FALLBACK, and v1's rust parser is deleted rather than bypassed.**
    // The two mint different identities (`languages/fqn.rs` against
    // `indexer/fqn.rs`), so a graph holding both could never join them. A rust
    // file v2 cannot PLACE is not indexed: a visible gap, never a hand-off.
    //
    // Each further language flips the same way — land the adapter, delete
    // `languages/<lang>.rs` — so this condition only grows and v1 shrinks.
    // WHICH LANGUAGES THIS INDEXER OWNS IS NOT DECIDED HERE. The registry says
    // (`lang::PRODUCTION_LANGUAGES`, the one place), and this handler only
    // dispatches on the answer. A `== Language::Rust` written here would be a
    // second copy of the frontier, and a language that flipped in one code path
    // and not another puts two producers with different fqn schemes on one set
    // of tables.
    //
    // The language is then CARRIED to `placement_on_disk`, whose module-path
    // rule is the adapter's own. It used to be hardcoded to `Language::Rust`
    // there; that agreed with the gate only by coincidence, and the first
    // language to flip would have been placed by rust's rule (which drops a
    // trailing `mod`/`lib` — javascript KEEPS a trailing `index`), silently
    // minting the wrong fqn for every symbol in the file.
    if let Some(language) =
        sensei_indexer::lang::production_adapter_for_ext(&format!(".{ext}")).map(|a| a.language())
    {
        // A production language NEVER falls through to v1, and the missing
        // folder is not an exception to that.
        //
        // This used to be `&& let Some(ref fid) = folder_id`, which reads as a
        // guard and behaves as a FALLBACK: a file whose folder row is absent
        // skipped past and got parsed by the legacy producer, under a different
        // fqn scheme, into the same tables. It was invisible while rust was the
        // only production language because v1 still had a rust parser; it turned
        // into a panic the moment the TypeScript adapters became detection-only,
        // which is how it surfaced.
        //
        // With no folder there is nothing to persist against, so the honest
        // answer is that the file is not indexed — and saying so is a debug line,
        // not a second producer.
        let Some(ref fid) = folder_id else {
            tracing::debug!(file = %abs_path, "v2: no folder row for this file — not indexed");
            return Ok(0);
        };
        let repo_root = std::path::Path::new(&task.folder_path);
        let rel = fpath
            .strip_prefix(repo_root)
            .map(|r| r.to_string_lossy().to_string())
            .unwrap_or_else(|_| abs_path.clone());

        // The same fault seam the v1 path honours, and FIRST — before placement
        // can return early, or rust would be exempt from the only test of
        // "a fatal DB write leaves the folder failed and does not advance the
        // fingerprint".
        #[cfg(test)]
        if fault::should_fail(abs_path) {
            return fail_folder(
                ctx,
                fid,
                &rel,
                "injected fatal DB-write failure (test fault seam)".to_string(),
            )
            .await;
        }

        let Some(placement) =
            sensei_indexer::placement_on_disk::placement_on_disk(fpath, repo_root, language)
        else {
            tracing::debug!(file = %rel, "v2: no manifest names a package — not indexed");
            return Ok(0);
        };
        // BYTES THEN DECODE, not `read_to_string`. SSMS exports UTF-16LE with a
        // BOM and `read_to_string` refuses it as invalid UTF-8 — and the scan
        // gate has already agreed the file is text, so reading it with a
        // narrower rule here would skip a file nothing said was skippable.
        // `classifiers::decode_source` is the one owner both call.
        let text = match std::fs::read(fpath) {
            Ok(bytes) => match sensei_model::classifiers::decode_source(&bytes) {
                sensei_model::classifiers::Decoded::Text(text) => text,
                other => {
                    tracing::debug!(file = %rel, ?other, "v2: not text — not indexed");
                    return Ok(0);
                }
            },
            Err(e) => {
                tracing::debug!(file = %rel, error = %e, "v2: unreadable — not indexed");
                return Ok(0);
            }
        };
        // THE REPO-WIDE WORLD, built once per scan and shared.
        //
        // Four of World's five fields were empty in production, so three rungs
        // could never fire — `declared_by_its_type` had 0 rows in the entire
        // database. It is read from a COMPLETED pass, which is the contract: a
        // world that grew during the scan would let file 500 resolve against
        // more knowledge than file 1, and the repo would index differently
        // depending on order (R6).
        //
        // A read failure degrades to this file's own package rather than failing
        // the parse — the file still indexes, intra-package edges still place.
        // Logged, because a degraded world loses edges silently.
        let t0 = std::time::Instant::now();
        let told = async {
            match crate::tasks::code_index::pipeline::shared_world(ctx.pg(), fid).await {
                Ok(w) => w,
                Err(e) => {
                    tracing::warn!(error = %e, folder_id = %fid,
                        "world unavailable — resolving with this file's package alone, so \
                         cross-package and receiver-typed edges will not place");
                    std::sync::Arc::new(sensei_indexer::tell_file::TellFile::about(
                        &placement.package,
                    ))
                }
            }
        }
        .instrument(tracing::debug_span!("indexer.phase", phase = "world_load", file = %rel))
        .await;
        let world_ms = t0.elapsed().as_millis() as i64;
        sensei_indexer::phases::PhaseSplits::record(|p| p.world_load_ms = Some(world_ms));
        // THE COMPILER, for a language whose adapter declares one: this file's
        // project compiled once per scan (the first file to ask waits for it,
        // the rest share it). A failure is logged with its cause and the file's
        // calls then say `engine_not_run` — never the walk's answer standing in.
        let engine = sensei_indexer::lang::adapter_for_ext(
            &fpath.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default(),
        )
        .and_then(|a| a.compiler());
        let sessions = sensei_indexer::compiler_session::CompilerSessions::shared(fid, repo_root)?;
        // A LIVE first pass never waits for its compile (add-two-phase-placement
        // D1): with a current compile at hand it places now, without one it
        // indexes the symbols and queues a placement pass for the calls.
        let mut pending = false;
        let project = match engine {
            Some(engine) => {
                match sensei_indexer::placement_on_disk::owning_manifest_on_disk(
                    fpath, repo_root, language,
                ) {
                    Some((package_dir, _)) if task.live && !task.awaits_compile => {
                        let ready = match sessions.ready_for(engine, &package_dir).await {
                            Ok(ready) => ready,
                            Err(e) => {
                                tracing::warn!(file = %rel, error = %e,
                                    "could not tell whether a current compile is at hand — placing after it");
                                None
                            }
                        };
                        match compile_step(task.live, task.awaits_compile, ready.is_some()) {
                            CompileStep::PlaceNow => ready,
                            CompileStep::Provisional => {
                                pending = true;
                                None
                            }
                            CompileStep::Wait => None,
                        }
                    }
                    Some((package_dir, _)) => {
                        let t0 = std::time::Instant::now();
                        let out = async {
                            match sessions.compiled_for(engine, &package_dir).await {
                                Ok(project) => Some(project),
                                Err(e) => {
                                    tracing::warn!(file = %rel, error = %e,
                                    "compiler not run for this file's project — its calls are engine_not_run");
                                    None
                                }
                            }
                        }
                        .instrument(tracing::debug_span!(
                            "indexer.phase",
                            phase = "compile_wait",
                            file = %rel
                        ))
                        .await;
                        let ms = t0.elapsed().as_millis() as i64;
                        sensei_indexer::phases::PhaseSplits::record(|p| {
                            p.compile_wait_ms = Some(ms)
                        });
                        out
                    }
                    None => None,
                }
            }
            None => None,
        };
        // A compile describes the sources it saw. A file placed against one
        // whose project has moved on would be placed against positions and
        // declarations that are gone — and marked parsed, so nothing revisits
        // it. Such a file writes nothing and waits for a fresh compile.
        if let (Some(engine), Some(compiled)) = (engine, &project) {
            match sessions.is_current(engine, compiled).await {
                Ok(true) => {}
                Ok(false) => {
                    tracing::info!(file = %rel,
                        "its project changed since it was compiled — queued again behind a fresh compile");
                    let compile = ctx
                        .queue
                        .enqueue_covered(
                            crate::tasks::Task::new(
                                crate::tasks::TaskKind::CompileProjects,
                                &task.folder_path,
                                "",
                            )
                            .live(task.live),
                        )
                        .await;
                    ctx.queue
                        .enqueue(
                            crate::tasks::Task::for_file(
                                crate::tasks::TaskKind::ProcessFile,
                                &task.folder_path,
                                &task.path,
                            )
                            .forced(task.force)
                            .live(task.live)
                            .awaiting_compile(task.awaits_compile)
                            .blocked_by(vec![compile]),
                        )
                        .await;
                    return Ok(0);
                }
                Err(e) => tracing::warn!(file = %rel, error = %e,
                    "could not tell whether this file's compile is current — placing with it"),
            }
        }
        let canonical_file = sensei_indexer::compiler_session::canonical(fpath);
        let path_in_project = project
            .as_ref()
            .and_then(|p| canonical_file.strip_prefix(&p.root).ok())
            .map(|p| p.to_string_lossy().into_owned());
        let declarations = project.as_ref().map(|p| sessions.declarations(p));
        let compiled = match (&project, &path_in_project, &declarations) {
            (Some(p), Some(path), Some(d)) => Some(sensei_indexer::lang::compiler::Compiled {
                index: &p.index,
                path,
                declarations: d,
            }),
            _ => None,
        };
        let written = crate::tasks::code_index::pipeline::index_and_persist(
            ctx.pg(),
            fid,
            sensei_indexer::index::FileInput {
                repo: &task.folder_path,
                path: &rel,
                mode: sensei_indexer::index::Mode::Update,
                package: &placement.package,
                module: &placement.module,
                text: &text,
                world: &told.world(),
                compiled: if pending {
                    sensei_indexer::index::Compile::Pending
                } else {
                    compiled.as_ref().into()
                },
            },
        )
        .await?;
        let count = written.map(|w| w.symbols as u32).unwrap_or(0);
        if let Some((mtime, hash)) = sensei_model::fsutil::file_fingerprint(fpath)
            && let Err(e) = ctx
                .pg()
                .upsert_scan_state(&sensei_store::pg_store::FileFingerprint {
                    folder_id: fid,
                    file_path: &rel,
                    mtime,
                    content_hash: &hash,
                })
                .await
        {
            return fail_folder(ctx, fid, &rel, format!("upsert_scan_state: {e}")).await;
        }
        // RECORD THE PARSE. `upsert_scan_state` advances the fingerprint but
        // only ever RESETS `parsed_at` (its `ON CONFLICT` sets it to NULL when
        // the hash moved, else leaves it) — it never sets one. `parsed_at` is
        // the `files` lifecycle's discovered/parsed bit, and the gate's work
        // list is `skip_reason IS NULL AND parsed_at IS NULL`, so a file that
        // parsed but was never marked is handed back on every single scan.
        //
        // Measured before this line existed: 0 of 112,177 rows had `parsed_at`
        // set, so the "discovered" state was the only state any file ever
        // reached.
        // A PROVISIONAL parse is not a finished one: `parsed_at` stays unset so
        // `CompileProjects` (which compiles the packages of unparsed files)
        // compiles this file's project, and reads keep it pending until the
        // placement pass lands and marks it.
        if !pending && let Err(e) = ctx.pg().mark_file_parsed(fid, &rel).await {
            return fail_folder(ctx, fid, &rel, format!("mark_file_parsed: {e}")).await;
        }
        // THE PLACEMENT PASS for a provisional parse: the same file, forced (its
        // hash is already recorded), still live, and waiting for a fresh compile
        // of its project (add-two-phase-placement D2).
        if pending {
            let compile = ctx
                .queue
                .enqueue_covered(
                    crate::tasks::Task::new(
                        crate::tasks::TaskKind::CompileProjects,
                        &task.folder_path,
                        "",
                    )
                    .live(task.live),
                )
                .await;
            ctx.queue
                .enqueue(
                    crate::tasks::Task::for_file(
                        crate::tasks::TaskKind::ProcessFile,
                        &task.folder_path,
                        &task.path,
                    )
                    .forced(true)
                    .live(task.live)
                    .awaiting_compile(true)
                    .blocked_by(vec![compile]),
                )
                .await;
        }
        return Ok(count);
    }

    let abs_owned = abs_path.clone();
    let folder_path_owned = task.folder_path.clone();
    let folder_name_owned = folder_name.to_string();
    let t_parse = std::time::Instant::now();
    let parsed = async {
        tokio::task::spawn_blocking(move || {
            crate::tasks::processors::process_file(
                &abs_owned,
                &folder_path_owned,
                &folder_name_owned,
            )
        })
        .await
    }
    .instrument(tracing::debug_span!("indexer.phase", phase = "parse", file = %abs_path))
    .await;
    let parse_ms = t_parse.elapsed().as_millis() as i64;
    sensei_indexer::phases::PhaseSplits::record(|p| p.parse_ms = Some(parse_ms));
    let result = match parsed {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            // Read/parse error — record per-file in index_errors (surfaced in the
            // UI) instead of silently dropping it. If THAT write also fails,
            // surface the second failure so an operator can see the DB is unhappy;
            // otherwise the parse-error observability itself becomes silent.
            if let Some(fid) = &folder_id
                && let Err(log_err) = ctx
                    .pg()
                    .log_index_error(&sensei_store::pg_store::IndexErrorRow {
                        folder_id: fid,
                        file_path: abs_path,
                        error: &e,
                        adapter: Some(ext),
                        phase: Some("parse"),
                    })
                    .await
            {
                tracing::warn!(error = %log_err, path = %abs_path, "log_index_error failed for parse error");
            }
            tracing::debug!("process_file: skipping unparseable {abs_path}: {e}");
            return Ok(0);
        }
        Err(join_err) => {
            // The parser panicked (e.g. a tree-sitter node byte-range past the
            // source). spawn_blocking turned it into a JoinError so the worker
            // survives; record which file so panicking inputs are observable
            // rather than vanishing.
            let msg = format!("parser panicked: {join_err}");
            if let Some(fid) = &folder_id
                && let Err(log_err) = ctx
                    .pg()
                    .log_index_error(&sensei_store::pg_store::IndexErrorRow {
                        folder_id: fid,
                        file_path: abs_path,
                        error: &msg,
                        adapter: Some(ext),
                        phase: Some("parse"),
                    })
                    .await
            {
                tracing::warn!(error = %log_err, path = %abs_path, "log_index_error failed for parser panic");
            }
            tracing::warn!("process_file: {abs_path}: {msg}");
            return Ok(0);
        }
    };

    // Write parsed symbols to PG. A DB-write failure here is FATAL (D6c-trigger):
    // the file isn't correctly indexed, so we must NOT advance its `files` row and
    // must surface it — mark the folder `failed` (the fail-closed barrier D6d
    // checks this) and propagate `Err` (recorded to task_executions and
    // bounded-retried, D6c). Parse/read errors were TOLERATED above (Ok). A
    // folder row that doesn't exist yet is a no-op.
    let symbols_count = result.symbols.len();
    let Some(folder_id) = folder_id else {
        return Ok(symbols_count as u32);
    };

    // Test seam (D6c-trigger): exercise the fatal path without a live DB fault.
    #[cfg(test)]
    if fault::should_fail(abs_path) {
        return fail_folder(
            ctx,
            &folder_id,
            &result.rel_path,
            "injected fatal DB-write failure (test fault seam)".to_string(),
        )
        .await;
    }

    // Any DB write in here failing is fatal — `?` propagates it out of the async
    // block and we handle it uniformly below (no partial "success").
    let t_write = std::time::Instant::now();
    let write_future = async {
        // D3 upsert-then-prune: UPSERT the file's current nodes (surviving symbols
        // keep their id → community_id/embedding/inbound edges), then prune the
        // ones that vanished from the parse. No destructive delete-then-insert.

        // File node.
        let file_node_id = ctx
            .pg()
            .upsert_node(&NodeRow {
                folder_id: &folder_id,
                kind: &result.kind,
                name: &result.rel_path,
                file_path: &result.rel_path,
                parent_id: None,
                signature: None,
                line_start: None,
                line_end: None,
                is_exported: false,
            })
            .await
            .map_err(|e| format!("upsert file node: {e}"))?;

        // Symbol nodes (functions, classes, types, …), captured by (name,
        // line_start) so call edges can be sourced from the caller node — not the
        // file. Keyed on line because same-named methods across impl blocks are
        // legal in Rust.
        let mut sym_ids: std::collections::HashMap<(String, i32), uuid::Uuid> =
            std::collections::HashMap::new();
        for sym in &result.symbols {
            let id = ctx
                .pg()
                .upsert_node(&NodeRow {
                    folder_id: &folder_id,
                    kind: &sym.kind,
                    name: &sym.name,
                    file_path: &result.rel_path,
                    parent_id: Some(&file_node_id),
                    signature: sym.signature.as_deref(),
                    line_start: Some(sym.line as i32),
                    line_end: Some(sym.line_end as i32),
                    is_exported: sym.is_exported,
                })
                .await
                .map_err(|e| format!("upsert symbol node {}: {e}", sym.name))?;
            sym_ids.insert((sym.name.clone(), sym.line as i32), id);
        }

        // D5b: nested doc `section` nodes (file → H1 → H2 → H3). Identity is the
        // full heading PATH ("Design > Auth > Refresh") with a NULL `line_start`,
        // so a section keeps its id across line edits (line-independent identity,
        // 0.4) — the real line + level live in `props`. Written through this same
        // upsert/prune path, so a re-index reconciles the section set (a removed
        // heading is pruned, no duplicates). Empty for code files.
        let mut section_ids: Vec<uuid::Uuid> = Vec::with_capacity(result.sections.len());
        // Stack of (level, heading_segment, node_id) for the current ancestor chain.
        let mut path_stack: Vec<(u8, String, uuid::Uuid)> = Vec::new();
        // Disambiguate identical-text siblings under the same parent: the Nth
        // (N>1) occurrence of a full heading path gets a " #N" suffix, so two
        // `## Setup` under one H1 are DISTINCT nodes rather than the second's
        // upsert colliding onto the first (which would silently clobber it). The
        // suffix flows into the stacked segment, so children of the second Setup
        // ("… > Setup #2 > …") don't collide with children of the first either.
        // Deterministic per document ⇒ idempotent on re-index.
        let mut seen_paths: std::collections::HashMap<String, u32> =
            std::collections::HashMap::new();
        for sec in &result.sections {
            while path_stack.last().is_some_and(|(lvl, _, _)| *lvl >= sec.level) {
                path_stack.pop();
            }
            let parent_id = path_stack.last().map(|(_, _, id)| *id).unwrap_or(file_node_id);
            let base_path = path_stack
                .iter()
                .map(|(_, h, _)| h.as_str())
                .chain(std::iter::once(sec.heading.as_str()))
                .collect::<Vec<_>>()
                .join(" > ");
            let occ = {
                let c = seen_paths.entry(base_path.clone()).or_insert(0);
                *c += 1;
                *c
            };
            let (heading_path, segment) = if occ == 1 {
                (base_path, sec.heading.clone())
            } else {
                (format!("{base_path} #{occ}"), format!("{} #{occ}", sec.heading))
            };
            let sec_id = ctx
                .pg()
                .upsert_node(&NodeRow {
                    folder_id: &folder_id,
                    kind: "section",
                    name: &heading_path,
                    file_path: &result.rel_path,
                    parent_id: Some(&parent_id),
                    signature: None,
                    line_start: None,
                    line_end: None,
                    is_exported: false,
                })
                .await
                .map_err(|e| format!("upsert section node {}: {e}", heading_path))?;
            let props = serde_json::json!({
                "level": sec.level,
                "line_start": sec.line_start,
                "line_end": sec.line_end,
                "preview": sec.content_preview,
            });
            ctx.pg()
                .set_node_props(&sec_id, &props)
                .await
                .map_err(|e| format!("set section props {}: {e}", heading_path))?;
            section_ids.push(sec_id);
            // Stack holds each heading's OWN (disambiguated) segment so the next
            // child's path joins ancestors + itself exactly once, carrying the suffix.
            path_stack.push((sec.level, segment, sec_id));
        }

        // D5b: rationale nodes (NOTE/WHY/HACK/TODO/IMPORTANT) — the design "why".
        // Parented to the file node (finer function/section parenting is a
        // follow-up), keyed on (name=text, line_start) so identical markers on
        // different lines are distinct and a re-index of unchanged text is a no-op.
        let mut rationale_ids: Vec<uuid::Uuid> = Vec::with_capacity(result.rationales.len());
        for r in &result.rationales {
            let id = ctx
                .pg()
                .upsert_node(&NodeRow {
                    folder_id: &folder_id,
                    kind: "rationale",
                    name: &r.text,
                    file_path: &result.rel_path,
                    parent_id: Some(&file_node_id),
                    signature: None,
                    line_start: Some(r.line as i32),
                    line_end: Some(r.line as i32),
                    is_exported: false,
                })
                .await
                .map_err(|e| format!("upsert rationale node: {e}"))?;
            ctx.pg()
                .set_node_props(&id, &serde_json::json!({ "marker": r.marker }))
                .await
                .map_err(|e| format!("set rationale props: {e}"))?;
            rationale_ids.push(id);
        }

        // Everything just upserted is this file's current node set (its source
        // nodes for out-edges too). `kept` is never empty — the file node always
        // survives.
        let kept: Vec<uuid::Uuid> = std::iter::once(file_node_id)
            .chain(sym_ids.values().copied())
            .chain(section_ids.iter().copied())
            .chain(rationale_ids.iter().copied())
            .collect();

        // D3 prune: delete the file's nodes that vanished from the parse (their
        // out-edges cascade). Inbound FQN edges (target_id set) cascade-delete with
        // the node — the demote-to-stub refinement (plan 0.5) is a deferred
        // follow-up; a full reindex heals a removed-but-referenced def.
        ctx.pg()
            .prune_file_nodes(&folder_id, &result.rel_path, &kept)
            .await
            .map_err(|e| format!("prune_file_nodes: {e}"))?;

        // D2/D3 per-file out-edge reconcile: a SURVIVING node keeps its id, so its
        // stale out-edges (a call/import a re-edit removed) don't cascade — clear
        // this file's out-edges, then re-insert the current set below (replace,
        // not append).
        ctx.pg()
            .delete_edges_from_sources(&folder_id, &kept)
            .await
            .map_err(|e| format!("delete_edges_from_sources: {e}"))?;

        // Call edges. The FQN path emits RESOLVED node→node edges AT EMIT: the
        // target is get-or-created by FQN (a stub if its definition isn't indexed
        // yet — enriched later, keeping the same id; a `lib_symbol` for an external
        // crate). An out-of-0.7 receiver (unresolvable) or an un-migrated language
        // keeps an honest bare-name edge (target_name only) — the `dyn`/residual
        // tail. Phase 7.1 retired the resolve_edges fallback, so these stay
        // unresolved rather than being bare-name-matched to an arbitrary node.
        for call in &result.unresolved_calls {
            let source = sym_ids
                .get(&(call.caller_name.clone(), call.caller_line as i32))
                .copied()
                .unwrap_or(file_node_id);
            ctx.pg()
                .insert_edge(
                    &folder_id,
                    &source,
                    sensei_store::pg_store::EdgeTarget::Unresolved {
                        name: Some(&call.callee_name),
                        file: None,
                    },
                    "calls",
                )
                .await
                .map_err(|e| format!("insert_edge (calls): {e}"))?;
        }

        // No containment edge here. This used to emit `extends` per parent ref,
        // which was wrong three ways: `extends` means inheritance, the source
        // was the FILE rather than the type, and `pref.method_id` — the only
        // field that could have expressed "type -> method" — was discarded. All
        // 7,905 such edges in the live graph were unresolved, so they carried
        // nothing. Type -> method containment lives on `nodes.parent_id`, set
        // from `parent_fqn` in the FQN emit above.

        // Doc references (D2): an explicit doc→file path ref AND a doc→symbol
        // mention are both `references` edges — per the edge_kind contract
        // ("doc section references a symbol or file"). `covers` is reserved for
        // BuildConnections' folder-derived stem-proximity set, which it REPLACES
        // wholesale; a doc→file ref must not be `covers` or that replace would
        // wipe it (the two-producer data-loss D2 review caught).
        if result.kind == "doc" {
            // Doc references RESOLVE to what they name, like call and import
            // edges do — 241,514 of these sat at 0% because nothing tried.
            //
            // A file reference is repo-relative (the extractor stores it that
            // way now) and `nodes.file_path` is too, so the two match directly
            // onto the file's MODULE node — v2 mints no `kind = 'file'` node,
            // and the old lookup by that kind answered None for every file.
            // A miss stays unresolved and keeps `target_name`; unlike an import,
            // a doc reference must NOT create a stub, because a doc naming a file
            // that does not exist is a broken link — that is a fact about the
            // doc, not evidence the file exists somewhere unindexed.
            for file_ref in &result.file_refs {
                let target = ctx
                    .pg()
                    .module_node_id_by_file(&folder_id, file_ref)
                    .await
                    .map_err(|e| format!("module_node_id_by_file({file_ref}): {e}"))?;
                match target {
                    Some(t) => ctx
                        .pg()
                        .insert_edge(
                            &folder_id,
                            &file_node_id,
                            sensei_store::pg_store::EdgeTarget::Node(&t),
                            "references",
                        )
                        .await
                        .map_err(|e| format!("insert_edge (references, file resolved): {e}"))?,
                    None => ctx
                        .pg()
                        .insert_edge(
                            &folder_id,
                            &file_node_id,
                            sensei_store::pg_store::EdgeTarget::Unresolved {
                                name: Some(file_ref),
                                file: None,
                            },
                            "references",
                        )
                        .await
                        .map_err(|e| format!("insert_edge (references, file): {e}"))?,
                };
            }
            // External URLs (#246) are facts about the doc, not broken links:
            // each becomes a NAMED unresolved edge, pruned with the rest when
            // the link leaves the doc.
            for external in &result.external_refs {
                ctx.pg()
                    .insert_edge(
                        &folder_id,
                        &file_node_id,
                        sensei_store::pg_store::EdgeTarget::Unresolved {
                            name: Some(external),
                            file: None,
                        },
                        "references",
                    )
                    .await
                    .map_err(|e| format!("insert_edge (references, external): {e}"))?;
            }
            // A symbol mention resolves ONLY when the name is unambiguous in this
            // folder. A doc writes `` `handleAuth` `` with no signature and no
            // module path, so with several same-named definitions there is
            // nothing to choose on — picking one would publish a guess as a fact.
            // Ambiguous and absent both stay unresolved, carrying the mention in
            // `target_name`.
            for fn_ref in &result.fn_mentions {
                if let Some(t) = ctx
                    .pg()
                    .sole_definition_id_by_name(&folder_id, fn_ref)
                    .await
                    .map_err(|e| format!("sole_definition_id_by_name({fn_ref}): {e}"))?
                {
                    ctx.pg()
                        .insert_edge(
                            &folder_id,
                            &file_node_id,
                            sensei_store::pg_store::EdgeTarget::Node(&t),
                            "references",
                        )
                        .await
                        .map_err(|e| format!("insert_edge (references, symbol resolved): {e}"))?;
                    continue;
                }
                ctx.pg()
                    .insert_edge(
                        &folder_id,
                        &file_node_id,
                        sensei_store::pg_store::EdgeTarget::Unresolved {
                            name: Some(fn_ref),
                            file: None,
                        },
                        "references",
                    )
                    .await
                    .map_err(|e| format!("insert_edge (references, symbol): {e}"))?;
            }
        }

        // is_test: a FILE-level flag stamped on every one of this file's nodes so
        // the UI can filter tests out when focusing on production code. Set after
        // emit (all nodes exist); IS DISTINCT FROM makes a no-op re-scan cheap and
        // a test↔prod rename flips the file's nodes.
        // `.txt` is parsed by the markdown doc processor, but the write-time stamp
        // is extension-derived and `.txt` cannot be decided from the extension —
        // the llms corpus is markdown, a licence is not. Correct it here, where the
        // content is in hand. MEASURED: 2,565 of 2,896 null-language `.txt` nodes
        // are rokkit's `docs/llms/**` corpus.
        if result.rel_path.to_ascii_lowercase().ends_with(".txt")
            && let Ok(text) = std::fs::read_to_string(&result.abs_path)
        {
            let lang = sensei_model::languages::text_language_from_content(&text);
            if let Err(e) =
                ctx.pg().set_nodes_language_for_file(&folder_id, &result.rel_path, lang).await
            {
                tracing::warn!(file = %result.rel_path, error = %e, "set_nodes_language_for_file failed");
            }
        }

        let is_test = sensei_model::languages::is_test_path(
            &result.rel_path,
            sensei_model::languages::language_for_path(&result.rel_path),
        );
        ctx.pg()
            .set_nodes_is_test_for_file(&folder_id, &result.rel_path, is_test)
            .await
            .map_err(|e| format!("set_nodes_is_test_for_file: {e}"))?;
        Ok::<(), String>(())
    };
    let write_result: Result<(), String> = write_future
        .instrument(tracing::debug_span!("indexer.phase", phase = "write", file = %abs_path))
        .await;

    let write_ms = t_write.elapsed().as_millis() as i64;
    sensei_indexer::phases::PhaseSplits::record(|p| p.write_ms = Some(write_ms));

    if let Err(e) = write_result {
        return fail_folder(ctx, &folder_id, &result.rel_path, e).await;
    }

    // Record this file's fingerprint LAST — only a fully-written file is "seen",
    // so a fatal failure above leaves the `files` row unadvanced and the next scan
    // retries it. A `files` write failure is itself fatal.
    if let Some((mtime, hash)) = sensei_model::fsutil::file_fingerprint(fpath)
        && let Err(e) = ctx
            .pg()
            .upsert_scan_state(&sensei_store::pg_store::FileFingerprint {
                folder_id: &folder_id,
                file_path: &result.rel_path,
                mtime,
                content_hash: &hash,
            })
            .await
    {
        return fail_folder(ctx, &folder_id, &result.rel_path, format!("upsert_scan_state: {e}"))
            .await;
    }

    Ok(symbols_count as u32)
}

async fn fail_folder(
    ctx: &TaskContext,
    folder_id: &uuid::Uuid,
    rel_path: &str,
    err: String,
) -> Result<u32, String> {
    if let Err(se) = ctx.pg().update_folder_status(folder_id, "failed").await {
        tracing::warn!(error = %se, folder_id = %folder_id, "process_file: marking folder failed also failed");
    }
    tracing::warn!(folder_id = %folder_id, file = %rel_path, error = %err,
        "process_file: fatal DB write — folder left `failed`, `files` row not advanced");
    Err(format!("process_file fatal DB write ({rel_path}): {err}"))
}

// ── Delete File / Folder ──────────────────────────────────────────────────

pub async fn delete_file(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    // folder_path is the repo abs_path (Task contract).
    let folder = ctx.pg().get_repo_by_path(&task.folder_path).await.ok().flatten();
    if let Some(folder) = folder
        && let Some(folder_id) = sensei_model::util::json_uuid(&folder["id"])
        && let Err(e) = ctx.pg().delete_nodes_by_file(&folder_id, &task.path).await
    {
        tracing::warn!(folder_id = %folder_id, file = %task.path, error = %e, "delete_nodes_by_file (delete_file) failed");
    }
    tracing::info!("delete_file: {}", task.path);
    Ok(0)
}

pub async fn delete_folder(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    let folder = ctx.pg().get_repo_by_path(&task.folder_path).await.ok().flatten();
    if let Some(folder) = folder
        && let Some(folder_id) = sensei_model::util::json_uuid(&folder["id"])
        && let Err(e) = ctx.pg().delete_nodes_by_path_prefix(&folder_id, &task.path).await
    {
        tracing::warn!(folder_id = %folder_id, path = %task.path, error = %e, "delete_nodes_by_path_prefix (delete_folder) failed");
    }
    tracing::info!("delete_folder: {}", task.path);
    Ok(0)
}

/// Decide what to write to a folder's role column given the classifier's
/// output and the frontmatter's raw `role:` value.
///
/// Reconciles stale rows from before the classifier refactor (#8): the old
/// classifier had a `backend` fallback and left rows tagged `backend`
/// wherever it could not infer a real role. The new classifier returns
/// `None` for un-inferrable folders, but the writer used to skip those,
/// leaving the stale `backend` in place forever. This helper makes the
/// silent-frontmatter + no-classification case actively clear the DB.
///
/// - `classified`: the classifier's decision (`None` means "cannot classify").
/// - `raw_frontmatter_role`: whatever the README's `role:` field literally said,
///   before it was mapped through `folder_role_from_frontmatter`. `Some("")`
///   still counts as "the user wrote something" — only true `None` means the
///   frontmatter is silent.
///
/// Returns `Some(role_arg)` when we should call `update_folder_role`, where
/// `role_arg` may itself be `Some(&str)` (write that value) or `None` (clear
/// the DB column). Returns outer `None` to skip the write entirely — used
/// when the user wrote an unrecognised role that we neither map nor override.
pub fn role_reconciliation<'a>(
    classified: Option<&'a str>,
    raw_frontmatter_role: Option<&str>,
) -> Option<Option<&'a str>> {
    match (classified, raw_frontmatter_role) {
        (Some(fr), _) => Some(Some(fr)),
        (None, None) => Some(None),
        (None, Some(_)) => None,
    }
}

#[cfg(test)]
mod role_reconciliation_tests {
    use super::role_reconciliation;

    #[test]
    fn writes_classifier_result_when_classified() {
        assert_eq!(role_reconciliation(Some("library"), None), Some(Some("library")));
    }

    #[test]
    fn writes_classifier_result_even_when_frontmatter_says_something_else() {
        // Frontmatter took precedence upstream (folder_role_from_frontmatter
        // returned the mapped value). If we got here with a classified value,
        // trust it — the caller already resolved precedence.
        assert_eq!(role_reconciliation(Some("website"), Some("backend")), Some(Some("website")),);
    }

    #[test]
    fn clears_stale_value_when_frontmatter_silent_and_no_classification() {
        // The #8 fix: a rescan of a folder with no manifest signals AND no
        // frontmatter role must clear the DB, not skip. Otherwise pre-refactor
        // "backend" rows persist forever.
        assert_eq!(role_reconciliation(None, None), Some(None));
    }

    #[test]
    fn preserves_db_when_frontmatter_has_unrecognised_role() {
        // The user wrote `role: platform` (or similar not-mapped value). We
        // don't know if the DB already holds their previous choice — leave it
        // alone rather than clobber.
        assert_eq!(role_reconciliation(None, Some("platform")), None);
        assert_eq!(role_reconciliation(None, Some("")), None);
    }
}

#[cfg(test)]
mod tests {
    /// Drive `process_file` the way the pipeline does — barrier first.
    ///
    /// Stage 3 is a BARRIER (R14): the scan writes every `files` row for a
    /// folder BEFORE enqueuing a single `ProcessFile` task, so by the time this
    /// handler runs its file is already tracked and the writers can LOOK IT UP
    /// AND FAIL CLOSED (R13) instead of minting a row on a write path.
    ///
    /// A fixture calling `process_file` directly skipped the scan, so it skipped
    /// the barrier. This performs that one step and then runs the real handler —
    /// the handler is still what is under test.
    ///
    /// The folder is resolved the same way `process_file` resolves it (by
    /// `folder_path`), so the seeded row lands under the folder the handler will
    /// look in rather than one the fixture guessed at.
    async fn processed(ctx: &TaskContext, repo_path: &str, abs: &str) -> Result<u32, String> {
        let folder = ctx
            .pg()
            .get_repo_by_path(repo_path)
            .await?
            .ok_or_else(|| format!("processed: no folder at {repo_path}"))?;
        let folder_id = sensei_model::util::json_uuid(&folder["id"])
            .ok_or_else(|| format!("processed: the folder at {repo_path} carries no id"))?;
        let rel = abs.strip_prefix(repo_path).map(|r| r.trim_start_matches('/')).unwrap_or(abs);
        ctx.pg().seed_only_file(&folder_id, rel).await?;
        // As the gate orders it: the repository's compile, then the file.
        super::super::compile_projects(ctx, &Task::new(TaskKind::CompileProjects, repo_path, ""))
            .await?;
        process_file(ctx, &Task::for_file(TaskKind::ProcessFile, repo_path, abs)).await
    }

    use super::*;
    use sensei_store::pg_store::graph_seed::SeedGraph;

    use crate::tasks::{Task, TaskKind};

    use super::super::super::executor::TaskContext;

    /// Build a TaskContext backed by PgStore and a fresh TaskQueue.
    use crate::tasks::test_support::make_ctx;

    #[tokio::test]
    async fn process_folder_creates_module_node() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();

        let ctx = make_ctx().await;
        let folder_name = "test-repo";
        let repo_path = tmp.path().to_string_lossy().to_string();

        // Register the workspace so process_folder can look up its path
        {
            let root_id =
                ctx.pg().add_watch_root(&repo_path, "test", &serde_json::json!([])).await.unwrap();
            sensei_store::pg_store::test_support::seed_repo_folder(
                ctx.pg(),
                &root_id,
                folder_name,
                &repo_path,
            )
            .await
            .unwrap();
        }

        let pkg_id = format!("pkg:{}:(root)", folder_name);

        let mut task =
            Task::for_file(TaskKind::ProcessFolder, &repo_path, &src_dir.to_string_lossy());
        task.module_id = Some(pkg_id.clone());

        process_folder(&ctx, &task).await.unwrap();

        // TODO: verify module node once module writes are implemented
    }

    /// Reconciling a monorepo git root classifies each nested sub-project with
    /// its own folder.role: a lib crate → library, a bin crate → tool, and a
    /// (non-member) SvelteKit sub-app → website. Guards the end-to-end wiring
    /// (is_monorepo → find_subprojects → upsert_subfolder → update_folder_role).
    #[tokio::test]
    async fn reconcile_classifies_monorepo_member_roles() {
        async fn role_of(ctx: &TaskContext, abs: &str) -> Option<String> {
            let row: Option<(Option<String>,)> = sqlx_core::query_as::query_as(
                "SELECT role::text FROM sensei.folders WHERE abs_path = $1",
            )
            .bind(abs)
            .fetch_optional(ctx.pg().pool())
            .await
            .unwrap();
            row.and_then(|r| r.0)
        }
        async fn kind_of(ctx: &TaskContext, abs: &str) -> Option<String> {
            let row: Option<(String,)> = sqlx_core::query_as::query_as(
                "SELECT kind::text FROM sensei.folders WHERE abs_path = $1",
            )
            .bind(abs)
            .fetch_optional(ctx.pg().pool())
            .await
            .unwrap();
            row.map(|r| r.0)
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers=[\"crates/*\"]").unwrap();
        std::fs::create_dir_all(root.join("crates/mylib/src")).unwrap();
        std::fs::write(root.join("crates/mylib/Cargo.toml"), "[package]\nname=\"mylib\"").unwrap();
        std::fs::write(root.join("crates/mylib/src/lib.rs"), "pub fn a() {}").unwrap();
        std::fs::create_dir_all(root.join("crates/mytool/src")).unwrap();
        std::fs::write(
            root.join("crates/mytool/Cargo.toml"),
            "[package]\nname=\"mytool\"\n\n[[bin]]\nname=\"mytool\"",
        )
        .unwrap();
        std::fs::write(root.join("crates/mytool/src/main.rs"), "fn main() {}").unwrap();
        std::fs::create_dir_all(root.join("site/src/routes")).unwrap();
        std::fs::write(
            root.join("site/package.json"),
            "{\"name\":\"site\",\"devDependencies\":{\"@sveltejs/kit\":\"^2\"}}",
        )
        .unwrap();

        let ctx = make_ctx().await;
        let repo_path = root.to_string_lossy().to_string();
        let root_id =
            ctx.pg().add_watch_root(&repo_path, "mono", &serde_json::json!([])).await.unwrap();
        ctx.pg().upsert_repo_kind(&root_id, "git", "mono", &repo_path).await.unwrap();

        reconcile_repo_identity(&ctx, &repo_path).await.unwrap();

        assert_eq!(
            role_of(&ctx, &root.join("crates/mylib").to_string_lossy()).await.as_deref(),
            Some("library")
        );
        assert_eq!(
            role_of(&ctx, &root.join("crates/mytool").to_string_lossy()).await.as_deref(),
            Some("tool")
        );
        assert_eq!(
            role_of(&ctx, &root.join("site").to_string_lossy()).await.as_deref(),
            Some("website")
        );

        // D5a: each sub-project is classified `workspace_member` (not a plain
        // structural `folder`), keeping its inferred role.
        assert_eq!(
            kind_of(&ctx, &root.join("crates/mylib").to_string_lossy()).await.as_deref(),
            Some("module")
        );
        assert_eq!(
            kind_of(&ctx, &root.join("crates/mytool").to_string_lossy()).await.as_deref(),
            Some("module")
        );
        assert_eq!(
            kind_of(&ctx, &root.join("site").to_string_lossy()).await.as_deref(),
            Some("module")
        );

        ctx.pg().remove_watch_root(&root_id).await.ok();
    }

    /// **A DETECTED STACK ADOPTS ITS PACK AT THE REPOSITORY** (#318 R6, D29/D33).
    /// A stack is a pack applied at a level, not a level: reconciling a repository
    /// adopts `stack:<slug>` at the repository's own namespace — where the
    /// retired `technology` binding used to reach — and makes no namespace on a
    /// retired rung (`technology`, `team`), whatever the README says.
    ///
    /// Mutations that must break this: bind a `technology` namespace again;
    /// adopt at the workspace instead of the repository; read `team:` back.
    #[tokio::test]
    async fn a_detected_stack_adopts_its_pack_at_the_repository() {
        let ctx = make_ctx().await;
        let pool = ctx.pg().pool().clone();
        let uniq = uuid::Uuid::new_v4().simple().to_string();
        let stack = format!("r6zig{}", &uniq[..8]);
        let org = format!("r6-org-{}", &uniq[..8]);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(format!("r6-{}", &uniq[..8]));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("README.md"),
            format!("---\norganization: {org}\nteam: mobile\nstack: [{stack}]\n---\n# r6\n"),
        )
        .unwrap();
        let repo_path = root.to_string_lossy().to_string();
        let watch = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "r6", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx.pg().upsert_repo_kind(&watch, "git", "r6", &repo_path).await.unwrap();
        let repo_key = format!("ztest.host/r6/{uniq}");
        let (rid,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.repositories (repo_key, name) VALUES ($1, 'r6') RETURNING id",
        )
        .bind(&repo_key)
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx_core::query::query("UPDATE sensei.folders SET repository_id = $2 WHERE id = $1")
            .bind(fid)
            .bind(rid)
            .execute(&pool)
            .await
            .unwrap();
        let wid = ctx.pg().create_workspace(&format!("r6-ws-{uniq}"), None, None).await.unwrap();
        ctx.pg().set_folder_workspace(&fid, &wid, "root", None).await.unwrap();

        reconcile_repo_identity(&ctx, &repo_path).await.unwrap();

        let adopted: Vec<(String, String)> = sqlx_core::query_as::query_as(
            "SELECT n.scope_key, n.slug
               FROM sensei.rule_pack_adoptions a
               JOIN sensei.rule_packs p ON p.id = a.pack_id
               JOIN sensei.namespaces n ON n.id = a.namespace_id
               JOIN sensei.repository_namespaces rn ON rn.namespace_id = n.id
              WHERE p.slug = $1 AND p.area = 'tech_stack' AND rn.repository_id = $2",
        )
        .bind(format!("stack:{stack}"))
        .bind(rid)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            adopted,
            vec![("repository".to_string(), repo_key.clone())],
            "the stack's pack is adopted at the repository's own namespace, once"
        );
        let pairs = ctx.pg().folder_namespace_pairs(&fid).await.unwrap();
        assert!(
            pairs.contains(&("organization".to_string(), org.clone())),
            "the organization is still bound: {pairs:?}"
        );
        assert!(
            !pairs.iter().any(|(scope, _)| scope == "technology" || scope == "team"),
            "no namespace on a retired rung: {pairs:?}"
        );

        sqlx_core::query::query("DELETE FROM sensei.rule_packs WHERE slug = $1")
            .bind(format!("stack:{stack}"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx_core::query::query(
            "DELETE FROM sensei.namespaces WHERE (scope_key, slug) IN (('repository', $1), ('organization', $2))",
        )
        .bind(&repo_key)
        .bind(&org)
        .execute(&pool)
        .await
        .unwrap();
        ctx.pg().remove_watch_root(&watch).await.ok();
    }

    /// **A FILE IS NEVER PLACED AGAINST A COMPILE OF SOURCES THAT MOVED ON.**
    /// Edited after its project was compiled, a file was placed against the old
    /// answers and marked parsed — wrong verdicts nothing would revisit. It now
    /// writes nothing and goes back in the queue behind a fresh compile.
    ///
    /// Mutation that must break this: drop the `is_current` check.
    #[tokio::test]
    async fn a_file_edited_after_its_compile_waits_for_a_fresh_one() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("moved");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"moved\"\n[workspace]\n")
            .unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn a() {}\npub fn b() { a(); }\n").unwrap();
        let repo_path = repo.to_string_lossy().to_string();
        let rid = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "moved", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx.pg().upsert_repo_kind(&rid, "git", "moved", &repo_path).await.unwrap();
        ctx.pg().update_folder_status(&fid, "indexing").await.unwrap();
        ctx.pg().seed_only_file(&fid, "src/lib.rs").await.unwrap();
        super::super::compile_projects(&ctx, &Task::new(TaskKind::CompileProjects, &repo_path, ""))
            .await
            .unwrap();

        std::fs::write(
            repo.join("src/lib.rs"),
            "pub fn z() {}\npub fn a() {}\npub fn b() { a(); }\n",
        )
        .unwrap();
        let abs = repo.join("src/lib.rs").to_string_lossy().to_string();
        let wrote = process_file(&ctx, &Task::for_file(TaskKind::ProcessFile, &repo_path, &abs))
            .await
            .unwrap();
        assert_eq!(wrote, 0, "nothing is written against a stale compile");
        let (parsed,): (Option<chrono::DateTime<chrono::Utc>>,) = sqlx_core::query_as::query_as(
            "SELECT parsed_at FROM sensei.files WHERE folder_id = $1 AND file_path = 'src/lib.rs'",
        )
        .bind(fid)
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(parsed, None, "the file is not marked parsed");
        let queued = ctx.queue.snapshot_tasks().await;
        let compile = queued
            .iter()
            .find(|t| t.kind == TaskKind::CompileProjects && t.folder_path == repo_path)
            .expect("a fresh compile is queued");
        let again = queued
            .iter()
            .find(|t| t.kind == TaskKind::ProcessFile && t.path == abs)
            .expect("the file is queued again");
        assert!(again.depends_on.contains(&compile.id), "behind the fresh compile");
        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    /// A LOCAL import resolves to the target's module node AT EMIT. Before this,
    /// `process.rs` passed `target_id = None` for every import, so 0 of 162,690
    /// import edges resolved — 25,693 of them pointing at local code.
    /// `extends` means INHERITANCE, and nothing else may claim it.
    ///
    /// Every one of the 7,905 `extends` edges in the live graph was
    /// `file -> (unresolved type declared in that same file)`. The emit's own
    /// comment said "HAS_METHOD: type -> method", but it passed `file_node_id`
    /// as the source and DISCARDED `pref.method_id`, so it could never express
    /// the relation it described. All 7,905 were unresolved, so they
    /// contributed zero usable edges to the Atlas or to community adjacency.
    ///
    /// Retiring them loses nothing, because the containment they garbled is
    /// already carried correctly by `nodes.parent_id` — measured at
    /// 60,201/60,201 method nodes. This asserts BOTH halves: no `extends` edge
    /// from a file, and the real containment still present.
    ///
    /// Breaking mutation: restore the `for pref in &result.parent_refs` emit.
    #[tokio::test]
    async fn a_type_with_methods_emits_no_extends_edge_but_keeps_its_parent_link() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("cont");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"cont\"\n").unwrap();
        std::fs::write(
            repo.join("src/lib.rs"),
            "pub struct Holder;\nimpl Holder {\n    pub fn one(&self) {}\n    pub fn two(&self) {}\n}\n",
        )
        .unwrap();

        let repo_path = repo.to_string_lossy().to_string();
        let rid = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "cont", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx.pg().upsert_repo_kind(&rid, "git", "cont", &repo_path).await.unwrap();
        ctx.pg().update_folder_status(&fid, "indexing").await.unwrap();
        let abs = repo.join("src/lib.rs").to_string_lossy().to_string();
        processed(&ctx, &repo_path, &abs).await.unwrap();

        let extends: Vec<(Option<String>,)> = sqlx_core::query_as::query_as(
            "SELECT e.target_name FROM sensei.edges e
              WHERE e.folder_id = $1 AND e.kind = 'extends'::sensei.edge_kind",
        )
        .bind(fid)
        .fetch_all(ctx.pg().pool())
        .await
        .unwrap();
        assert!(
            extends.is_empty(),
            "`extends` is inheritance; a type's own methods must not produce one: {extends:?}"
        );

        // The containment that emit was garbling must still be here, on the node.
        let parent_names: Vec<Option<String>> = sqlx_core::query_scalar::query_scalar(
            "SELECT p.name FROM sensei.nodes n
               LEFT JOIN sensei.nodes p ON p.id = n.parent_id
              WHERE n.folder_id = $1 AND n.name IN ('one', 'two')",
        )
        .bind(fid)
        .fetch_all(ctx.pg().pool())
        .await
        .unwrap();
        assert!(!parent_names.is_empty(), "the methods themselves must be indexed");
        assert!(
            parent_names.iter().all(|p| p.as_deref() == Some("Holder")),
            "each method must still hang off its TYPE via parent_id: {parent_names:?}"
        );

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    /// Every CALL emit arm must fire, scoped to the `calls` kind.
    ///
    /// Calls had no arm coverage before this. Their ladder is the same shape as
    /// inheritance's — lib / in-file / stub / unresolvable — which is the
    /// duplication increment 4 collapses, and the `in-file` arm is again
    /// invisible in final state.
    ///
    /// Breaking mutation: remove the `fqn_ids` lookup from the persister's
    /// Internal arm — `calls/in-file` stops firing while every other call test
    /// stays green.
    #[tokio::test]
    async fn every_call_emit_arm_fires() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        const ARMS: [&str; 3] = ["calls/lib", "calls/stub", "calls/in-file"];

        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("callarms");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        // A real crate: the compiler places calls only in files a crate root
        // reaches, exactly as rustc compiles only those.
        std::fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"callarms\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub mod caller;\npub mod other;\n").unwrap();
        std::fs::write(repo.join("src/other.rs"), "pub fn faraway() {}\n").unwrap();
        // One file reaching three arms: a std call (lib), a call into another
        // file (stub, since `other.rs` is processed second), and a call to a
        // function defined in THIS file (in-file).
        std::fs::write(
            repo.join("src/caller.rs"),
            "use crate::other::faraway;\npub fn local() {}\npub fn drive() {\n    local();\n    faraway();\n    let _ = String::new();\n}\n",
        )
        .unwrap();

        let repo_path = repo.to_string_lossy().to_string();
        let rid = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "callarms", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx.pg().upsert_repo_kind(&rid, "git", "callarms", &repo_path).await.unwrap();
        ctx.pg().update_folder_status(&fid, "indexing").await.unwrap();

        sensei_model::graph_facts::arm_tally::reset();
        let abs = repo.join("src/caller.rs").to_string_lossy().to_string();
        processed(&ctx, &repo_path, &abs).await.unwrap();
        let fired = sensei_model::graph_facts::arm_tally::take();

        assert!(!fired.is_empty(), "no arms fired — calls are not going through the persister");
        for arm in &ARMS {
            assert!(
                fired.get(*arm).copied().unwrap_or(0) >= 1,
                "call emit arm {arm:?} never fired; got {fired:?}"
            );
        }

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    /// Every inheritance emit ARM must actually fire, and the list is hardcoded.
    ///
    /// This is the mechanism the slice-3 gate needs. Four of the emit arms are
    /// indistinguishable in FINAL STATE — `inh/in-file` and `inh/stub` both end
    /// as a resolved edge to an enriched node — so a check that classifies rows
    /// after the fact cannot prove which branch ran. A migration that routed
    /// every internal target through `upsert_node_by_fqn`, dropping the
    /// `fqn_ids` fast path, would leave the graph identical and be caught by
    /// nothing.
    ///
    /// The arm list is a CONST, iterated. An earlier design built a map by
    /// counting observed arms and asserted each count >= 1, which cannot fail:
    /// an arm that stops firing is an absent key, not a zero.
    ///
    /// Breaking mutation: delete any one arm's `bump` call, or collapse two
    /// branches into one — the missing arm is named in the failure.
    #[tokio::test]
    async fn every_inheritance_emit_arm_fires() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // Kind-agnostic: the persister serves every edge kind. Only inheritance
        // is migrated in this increment, so attribution is unambiguous; when
        // calls migrate too, this test must scope by kind or it will pass on
        // another arm's firing.
        // SCOPED BY EDGE KIND. One persister serves every kind, so an unscoped
        // list would let this test pass on a CALL arm's firing once calls
        // migrate too — a test that cannot tell which caller exercised a branch
        // pins neither.
        const ARMS: [&str; 4] =
            ["implements/lib", "implements/stub", "implements/in-file", "implements/unresolvable"];

        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("arms");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"arms\"\n").unwrap();
        std::fs::write(repo.join("src/greet.rs"), "pub trait Greet {}\n").unwrap();
        // One file reaching all three arms: an external trait (lib), a trait in
        // ANOTHER file (stub — the 99.5% real case), and one nothing can place.
        std::fs::write(
            repo.join("src/widget.rs"),
            "use crate::greet::Greet;\npub struct W;\nimpl std::fmt::Debug for W {}\nimpl Greet for W {}\nimpl Mystery for W {}\n",
        )
        .unwrap();

        let repo_path = repo.to_string_lossy().to_string();
        let rid = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "arms", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx.pg().upsert_repo_kind(&rid, "git", "arms", &repo_path).await.unwrap();
        ctx.pg().update_folder_status(&fid, "indexing").await.unwrap();

        // `inh/in-file` needs BOTH sides in ONE file, because `fqn_ids` holds
        // only this file's defs. Without such a fixture, collapsing the fast
        // path into the stub path leaves every test green — verified by probing
        // exactly that, which is why this file exists.
        std::fs::write(
            repo.join("src/pair.rs"),
            "pub trait Pair {}\npub struct P;\nimpl Pair for P {}\n",
        )
        .unwrap();

        sensei_model::graph_facts::arm_tally::reset();
        for f in ["src/widget.rs", "src/pair.rs"] {
            let abs = repo.join(f).to_string_lossy().to_string();
            processed(&ctx, &repo_path, &abs).await.unwrap();
        }
        let fired = sensei_model::graph_facts::arm_tally::take();

        assert!(!fired.is_empty(), "no arms fired at all — the tally is not wired");
        for arm in ARMS {
            assert!(
                fired.get(arm).copied().unwrap_or(0) >= 1,
                "emit arm {arm:?} never fired; got {fired:?}"
            );
        }

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    /// Inheritance persists as an edge, and the SUBTYPE-FIRST order still
    /// resolves.
    ///
    /// Order-independence is the whole design constraint, not a nicety: measured
    /// over the corpus, 404 of 406 java relations (99.5%) have their parent type
    /// in a DIFFERENT file. A probe-only resolver would leave roughly half of
    /// them unresolved on a cold index and never heal, trading the 7,905
    /// mislabelled edges for a fresh pile of unresolved ones. So the impl file
    /// here is processed BEFORE the file defining the trait.
    ///
    /// Breaking mutations: (1) replace the `upsert_node_by_fqn` stub with a
    /// `node_id_by_fqn` probe — the target is NULL because the trait does not
    /// exist yet; (2) drop the props stamp — the discriminant is NULL and a rust
    /// trait impl becomes indistinguishable from java `implements`.
    #[tokio::test]
    async fn a_trait_impl_persists_as_an_implements_edge_before_its_trait_exists() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("inh");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"inh\"\n").unwrap();
        std::fs::write(repo.join("src/greet.rs"), "pub trait Greet {\n    fn hi(&self);\n}\n")
            .unwrap();
        std::fs::write(
            repo.join("src/widget.rs"),
            "use crate::greet::Greet;\npub struct W;\nimpl Greet for W {\n    fn hi(&self) {}\n}\n",
        )
        .unwrap();

        let repo_path = repo.to_string_lossy().to_string();
        let rid = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "inh", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx.pg().upsert_repo_kind(&rid, "git", "inh", &repo_path).await.unwrap();
        ctx.pg().update_folder_status(&fid, "indexing").await.unwrap();

        // SUBTYPE FIRST — its parent does not exist in the graph yet.
        for f in ["src/widget.rs", "src/greet.rs"] {
            let abs = repo.join(f).to_string_lossy().to_string();
            processed(&ctx, &repo_path, &abs).await.unwrap();
        }

        // (target_id, target_name, props.relation, resolved target's name)
        type ImplEdgeRow = (Option<uuid::Uuid>, Option<String>, Option<String>, Option<String>);
        let rows: Vec<ImplEdgeRow> = sqlx_core::query_as::query_as(
            "SELECT e.target_id, e.target_name, e.props->>'relation', t.name
                   FROM sensei.edges e
                   LEFT JOIN sensei.nodes t ON t.id = e.target_id
                  WHERE e.folder_id = $1 AND e.kind = 'implements'::sensei.edge_kind",
        )
        .bind(fid)
        .fetch_all(ctx.pg().pool())
        .await
        .unwrap();

        assert_eq!(rows.len(), 1, "exactly one trait impl should persist: {rows:?}");
        let (tid, tname, relation, target_name) = &rows[0];
        assert_eq!(
            relation.as_deref(),
            Some("trait_impl"),
            "the discriminant separates this from java `implements`"
        );
        assert!(
            tid.is_some(),
            "must resolve even though the trait was indexed AFTER the impl \
             (stub-then-enrich, not probe-only): target_name={tname:?}"
        );
        assert_eq!(
            target_name.as_deref(),
            Some("Greet"),
            "and it must point at the trait, not something same-named"
        );

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    /// Slice 1b end to end: kotlin, C and swift symbols must reach the DB WITH
    /// an fqn.
    ///
    /// The unit and corpus tests prove the producers work on real source. This
    /// proves the daemon's own path calls them and persists the result — a
    /// producer nothing invokes is indistinguishable from no producer, and the
    /// live graph showed exactly that shape before this landed: kotlin 0/1542
    /// nodes with an fqn, swift 0/8, c 1/322.
    ///
    /// **THE THREE NO LONGER TAKE ONE PATH.** Kotlin and swift are still v1's;
    /// C cut over to `sensei_indexer::lang::c` and is routed to v2 before v1 is
    /// reached. The assertion is the same either way — a node with an fqn
    /// starting with its language — which is what makes it worth keeping as one
    /// test rather than splitting it.
    ///
    /// SWIFT IS DELIBERATELY ABSENT. It had the last remaining walk in the
    /// retired producer — 733 lines for 2 files in the watched roots, which had
    /// produced 0 nodes — and no adapter replaced it. So Swift is not indexed,
    /// and that is a visible gap rather than a hand-off to a second producer
    /// minting identities under another scheme. Restoring it means writing an
    /// adapter, not reviving a fallback.
    ///
    /// Breaking mutation: remove `Language::Kotlin` or `Language::C` from
    /// `PRODUCTION_LANGUAGES`. Each fails with that language's node names
    /// printed.
    #[tokio::test]
    async fn kotlin_and_c_symbols_reach_the_db_with_fqns() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("mixed");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        // A CMakeLists.txt with a `project()` call, because v2 places a file
        // only under a manifest that STATES a package name. A `Makefile` stood
        // here and named nothing — which v1 papered over by deriving a package
        // from the directory, and which v2 refuses. `CMakeManifestAdapter` is
        // what makes this the realistic shape rather than a contrived one.
        std::fs::write(
            repo.join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.10)\nproject(mixed LANGUAGES C)\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("src/Widget.kt"),
            "package com.acme.svc\n\nclass Widget {\n    fun render() {}\n}\n",
        )
        .unwrap();
        std::fs::write(repo.join("src/util.c"), "int compute(void) {\n  return 1;\n}\n").unwrap();
        std::fs::write(repo.join("src/Unread.swift"), "class Thing {\n    func go() {}\n}\n")
            .unwrap();

        let repo_path = repo.to_string_lossy().to_string();
        let rid = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "mixed", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx.pg().upsert_repo_kind(&rid, "git", "mixed", &repo_path).await.unwrap();
        ctx.pg().update_folder_status(&fid, "indexing").await.unwrap();

        for f in ["src/Widget.kt", "src/util.c", "src/Unread.swift"] {
            let abs = repo.join(f).to_string_lossy().to_string();
            processed(&ctx, &repo_path, &abs).await.unwrap();
        }

        for (lang, sym) in [("kotlin", "Widget"), ("c", "compute")] {
            let fqns: Vec<Option<String>> = sqlx_core::query_scalar::query_scalar(
                "SELECT fqn FROM sensei.nodes
                  WHERE folder_id = $1 AND language = $2 AND name = $3",
            )
            .bind(fid)
            .bind(lang)
            .bind(sym)
            .fetch_all(ctx.pg().pool())
            .await
            .unwrap();

            assert!(!fqns.is_empty(), "{lang}: no node named {sym} was persisted at all");
            assert!(
                fqns.iter().any(|f| f.as_deref().is_some_and(|f| f.starts_with(lang))),
                "{lang}: {sym} persisted without an fqn beginning `{lang}·`: {fqns:?}"
            );
        }

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    /// A doc's file reference and its unambiguous symbol mention both RESOLVE;
    /// an ambiguous mention and a broken link stay unresolved. 241,514
    /// `references` edges sat at 0% because nothing tried to resolve them.
    ///
    /// Breaking mutation: revert either arm to the unconditional
    /// `insert_edge(.., None, Some(x), .., "references")`.
    #[tokio::test]
    async fn doc_references_resolve_to_files_and_unambiguous_symbols() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("docref");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"docref\"\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn only_once() -> i32 { 1 }\n").unwrap();
        // `twice` is defined in TWO files — an ambiguous mention.
        std::fs::write(repo.join("src/a.rs"), "pub fn twice() -> i32 { 1 }\n").unwrap();
        std::fs::write(repo.join("src/b.rs"), "pub fn twice() -> i32 { 2 }\n").unwrap();
        std::fs::write(
            repo.join("README.md"),
            "# Doc\n\nSee `src/lib.rs` for `only_once`, and `twice` lives in two places. \
             Also `src/missing.rs` is a broken link.\n",
        )
        .unwrap();
        let repo_path = repo.to_string_lossy().to_string();
        let rid = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "docref", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx.pg().upsert_repo_kind(&rid, "git", "docref", &repo_path).await.unwrap();
        ctx.pg().update_folder_status(&fid, "indexing").await.unwrap();

        // Code first, so the doc has something to resolve against.
        for f in ["src/lib.rs", "src/a.rs", "src/b.rs", "README.md"] {
            let abs = repo.join(f).to_string_lossy().to_string();
            processed(&ctx, &repo_path, &abs).await.unwrap();
        }

        let rows: Vec<(Option<uuid::Uuid>, Option<String>)> = sqlx_core::query_as::query_as(
            "SELECT e.target_id, e.target_name FROM sensei.edges e
               JOIN sensei.nodes n ON n.id = e.source_id
              WHERE e.folder_id = $1 AND e.kind = 'references'::sensei.edge_kind
                AND EXISTS (SELECT 1 FROM sensei.node_paths np
                            WHERE np.node_id = n.id AND np.file_path = 'README.md')",
        )
        .bind(fid)
        .fetch_all(ctx.pg().pool())
        .await
        .unwrap();
        assert!(!rows.is_empty(), "the README produced reference edges");

        // **A FILE'S IDENTITY IS THE MODULE IT DECLARES.** v1 minted a
        // `kind='file'` node for a doc reference to land on; v2 does not,
        // because a file is a row in `sensei.files` and a node REFERENCES one
        // (`nodes.file_id`). What a doc reference to `src/lib.rs` resolves to
        // is that file's MODULE node — `index::file_identity` /
        // `LanguageAdapter::file_fqn`, documented as "the identity of the file
        // itself, which is the identity of the module it declares".
        //
        // So the assertion is on the file the target NAMES, not on a node kind
        // that should not exist.
        let resolved_files: Vec<uuid::Uuid> = rows.iter().filter_map(|(t, _)| *t).collect();
        let mut hit_lib = false;
        for t in &resolved_files {
            let (kind, fp): (String, Option<String>) = sqlx_core::query_as::query_as(
                "SELECT n.kind::text, np.file_path FROM sensei.nodes n LEFT JOIN sensei.node_paths np ON np.node_id = n.id WHERE n.id = $1",
            )
            .bind(t)
            .fetch_one(ctx.pg().pool())
            .await
            .unwrap();
            if fp.as_deref() == Some("src/lib.rs") && kind != "file" {
                hit_lib = true;
            }
        }
        assert!(
            hit_lib,
            "a doc reference to `src/lib.rs` must resolve to a node OF that file — its module \
             identity — and never to a `kind='file'` node, which v2 does not mint"
        );

        // The unambiguous symbol resolved; the ambiguous one and the broken link
        // did not — and both kept their mention.
        let unresolved: Vec<&str> =
            rows.iter().filter(|(t, _)| t.is_none()).filter_map(|(_, n)| n.as_deref()).collect();
        assert!(
            !unresolved.contains(&"only_once"),
            "an unambiguous symbol mention resolves: {unresolved:?}"
        );
        assert!(
            unresolved.contains(&"twice"),
            "an AMBIGUOUS mention must stay unresolved rather than pick one: {unresolved:?}"
        );
        // A broken link produces NO reference edge at all — `extract_file_refs`
        // gates on the file existing, so it never reaches the emit site. (Broken
        // links are tracked separately by the doc-drift scan.) What matters here
        // is the invariant either way: it must not mint a node for a file that
        // does not exist.
        assert!(
            !unresolved.contains(&"src/missing.rs"),
            "a nonexistent file is filtered at extraction, not carried as a ref: {unresolved:?}"
        );
        assert_eq!(
            ctx.pg().module_node_id_by_file(&fid, "src/missing.rs").await.unwrap(),
            None,
            "a doc naming a nonexistent file is never evidence the file exists"
        );

        ctx.pg().delete_nodes_by_folder(&fid).await.unwrap();
    }

    /// #246: a markdown link to a source file resolves to a `references`
    /// edge on that file's node; an external URL becomes a NAMED unresolved
    /// edge rather than vanishing.
    #[tokio::test]
    async fn doc_markdown_links_resolve_and_externals_stay_named() {
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("doclinks");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"doclinks\"\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn only_once() -> i32 { 1 }\n").unwrap();
        std::fs::write(
            repo.join("README.md"),
            "# Doc\n\nSee [the lib](src/lib.rs) and [the site](https://example.com/x).\n",
        )
        .unwrap();
        let repo_path = repo.to_string_lossy().to_string();
        let rid = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "doclinks", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx.pg().upsert_repo_kind(&rid, "git", "doclinks", &repo_path).await.unwrap();
        ctx.pg().update_folder_status(&fid, "indexing").await.unwrap();

        for f in ["src/lib.rs", "README.md"] {
            let abs = repo.join(f).to_string_lossy().to_string();
            processed(&ctx, &repo_path, &abs).await.unwrap();
        }

        let rows: Vec<(Option<uuid::Uuid>, Option<String>)> = sqlx_core::query_as::query_as(
            "SELECT e.target_id, e.target_name FROM sensei.edges e
               JOIN sensei.nodes n ON n.id = e.source_id
              WHERE e.folder_id = $1 AND e.kind = 'references'::sensei.edge_kind
                AND EXISTS (SELECT 1 FROM sensei.node_paths np
                            WHERE np.node_id = n.id AND np.file_path = 'README.md')",
        )
        .bind(fid)
        .fetch_all(ctx.pg().pool())
        .await
        .unwrap();
        let resolved: Vec<uuid::Uuid> = rows.iter().filter_map(|(t, _)| *t).collect();
        assert_eq!(resolved.len(), 1, "the markdown link resolved: {rows:?}");
        let (fp,): (Option<String>,) = sqlx_core::query_as::query_as(
            "SELECT np.file_path FROM sensei.node_paths np WHERE np.node_id = $1",
        )
        .bind(resolved[0])
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(fp.as_deref(), Some("src/lib.rs"));
        let unresolved: Vec<&str> =
            rows.iter().filter(|(t, _)| t.is_none()).filter_map(|(_, n)| n.as_deref()).collect();
        assert!(
            unresolved.contains(&"https://example.com/x"),
            "the external URL stays named: {unresolved:?}"
        );

        ctx.pg().delete_nodes_by_folder(&fid).await.unwrap();
    }

    #[tokio::test]
    async fn external_calls_link_to_lib_nodes() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // Phase 4: a call into a dependency links to a first-class external node
        // grouped (props.package + parent_id) under a per-package `package`
        // container, and the dependency is queryable per repo. No external call dropped.
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("libcrate");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        // A crate that compiles: a call into the standard library, which every
        // toolchain has, rather than an undeclared dependency no compiler could
        // resolve.
        std::fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"libcrate\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("src/lib.rs"),
            "pub fn load(s: &str) { let _ = std::env::var(s); }\n",
        )
        .unwrap();
        let repo_path = repo.to_string_lossy().to_string();
        let rid = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "libc", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx.pg().upsert_repo_kind(&rid, "git", "libcrate", &repo_path).await.unwrap();
        ctx.pg().update_folder_status(&fid, "indexing").await.unwrap();

        let abs = repo.join("src/lib.rs").to_string_lossy().to_string();
        processed(&ctx, &repo_path, &abs).await.unwrap();

        // The external symbol is a `lib_symbol`, grouped by package.
        let (sym_id, sym_pkg, parent): (uuid::Uuid, Option<String>, Option<uuid::Uuid>) = sqlx_core::query_as::query_as(
            "SELECT id, props->>'package', parent_id FROM sensei.nodes WHERE folder_id=$1 AND kind='unknown'::sensei.node_kind AND name='var'")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(sym_pkg.as_deref(), Some("std"), "lib symbol grouped by package");

        // …under a per-package `lib_package` container.
        let (container_id, container_name): (uuid::Uuid, String) =
            sqlx_core::query_as::query_as(&format!(
                "SELECT id, name FROM sensei.nodes WHERE folder_id=$1 \
              AND kind='package'::sensei.node_kind AND {ext}",
                ext = sensei_model::languages::fqn::sql_is_external("fqn")
            ))
            .bind(fid)
            .fetch_one(ctx.pg().pool())
            .await
            .unwrap();
        assert_eq!(container_name, "std", "a lib_package container per dependency");
        assert_eq!(
            parent,
            Some(container_id),
            "the lib symbol is parented under its package container"
        );

        // A RESOLVED call edge load → var (external call not dropped).
        let (edge_target,): (Option<uuid::Uuid>,) = sqlx_core::query_as::query_as(
            "SELECT e.target_id FROM sensei.edges e JOIN sensei.nodes s ON s.id=e.source_id
              WHERE e.folder_id=$1 AND s.name='load' AND e.kind='calls'::sensei.edge_kind",
        )
        .bind(fid)
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(edge_target, Some(sym_id), "the external call resolves to the lib symbol node");

        // Queryable per repo.
        let deps = ctx.pg().list_dependencies(&fid).await.unwrap();
        assert!(
            deps.iter().any(|d| d["package"] == "std" && d["symbol_count"] == 1),
            "std is a queryable dependency with one used symbol, got {deps:?}"
        );

        ctx.pg().delete_nodes_by_folder(&fid).await.unwrap();
    }

    #[tokio::test]
    async fn process_file_flags_test_file_nodes_is_test() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // Every node in a test file gets is_test=true (UI filters tests out);
        // production-file nodes stay is_test=false.
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("istest");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join("tests")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname=\"istest\"\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn compute() -> i32 { 1 }\n").unwrap();
        std::fs::write(repo.join("tests/it.rs"), "fn helper() {}\nfn check() { helper(); }\n")
            .unwrap();
        let repo_path = repo.to_string_lossy().to_string();
        let rid = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "istest", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx.pg().upsert_repo_kind(&rid, "git", "istest", &repo_path).await.unwrap();
        ctx.pg().update_folder_status(&fid, "indexing").await.unwrap();

        for rel in ["src/lib.rs", "tests/it.rs"] {
            let abs = repo.join(rel).to_string_lossy().to_string();
            processed(&ctx, &repo_path, &abs).await.unwrap();
        }

        let count = |sql: &'static str| {
            let pool = ctx.pg().pool().clone();
            async move {
                let (n,): (i64,) =
                    sqlx_core::query_as::query_as(sql).bind(fid).fetch_one(&pool).await.unwrap();
                n
            }
        };
        // Every node of the test file is flagged; none left unflagged.
        assert!(count("SELECT count(*) FROM sensei.nodes n JOIN sensei.node_paths np ON np.node_id = n.id \
              WHERE n.folder_id=$1 AND np.file_path='tests/it.rs' AND n.is_test").await >= 1,
            "test-file nodes are is_test=true");
        assert_eq!(count("SELECT count(*) FROM sensei.nodes n JOIN sensei.node_paths np ON np.node_id = n.id \
              WHERE n.folder_id=$1 AND np.file_path='tests/it.rs' AND NOT n.is_test").await, 0,
            "no test-file node left unflagged");
        // Production file nodes exist and are NOT flagged.
        assert!(
            count(
                "SELECT count(*) FROM sensei.nodes n JOIN sensei.node_paths np ON np.node_id = n.id \
              WHERE n.folder_id=$1 AND np.file_path='src/lib.rs'"
            )
            .await
                >= 1,
            "prod file produced nodes"
        );
        assert_eq!(count("SELECT count(*) FROM sensei.nodes n JOIN sensei.node_paths np ON np.node_id = n.id \
              WHERE n.folder_id=$1 AND np.file_path='src/lib.rs' AND n.is_test").await, 0,
            "production-file nodes are not is_test");

        ctx.pg().delete_nodes_by_folder(&fid).await.unwrap();
    }

    #[tokio::test]
    async fn process_file_ts_emits_fqn_nodes() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // THE END-TO-END PROOF OF THE TYPESCRIPT CUTOVER. A `.ts` file with a
        // package.json goes in and nodes come out — through
        // `sensei_indexer::lang`, because TypeScript is in PRODUCTION_LANGUAGES
        // now, not through the legacy producer this test was written against.
        //
        // The expectations gained a REACH SEGMENT (`·item`) and nothing else,
        // which is the visible difference between the two fqn grammars: v1 named
        // `<lang>·<pkg>·<module>·<name>`, and v2 adds how the name is REACHED so
        // a field and a same-named method stay two symbols (see
        // `indexer::fqn::Reach`). That the rest matched on the first run — the
        // src-stripped module, the resolved call edge, the language column — is
        // the result worth keeping.
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("tsapp");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("package.json"), "{\"name\": \"tsapp\"}").unwrap();
        std::fs::write(repo.join("src/util.ts"),
            "export function compute() { return helper(); }\nexport function helper() { return 1; }\n").unwrap();
        let repo_path = repo.to_string_lossy().to_string();
        let rid = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "ts", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx.pg().upsert_repo_kind(&rid, "git", "tsapp", &repo_path).await.unwrap();
        ctx.pg().update_folder_status(&fid, "indexing").await.unwrap();

        let abs = repo.join("src/util.ts").to_string_lossy().to_string();
        processed(&ctx, &repo_path, &abs).await.unwrap();

        let (compute_id, compute_fqn, compute_lang): (uuid::Uuid, Option<String>, Option<String>) =
            sqlx_core::query_as::query_as(
                "SELECT id, fqn, language FROM sensei.nodes WHERE folder_id=$1 AND name='compute' AND kind='function'::sensei.node_kind")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(
            compute_fqn.as_deref(),
            Some("typescript·tsapp·util·compute·item"),
            "src/ stripped module + the v2 walk's definition, with its reach segment"
        );
        assert_eq!(
            compute_lang.as_deref(),
            Some("typescript"),
            "language column is the file's language, not hardcoded rust"
        );

        let (helper_id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "SELECT id FROM sensei.nodes WHERE folder_id=$1 AND fqn='typescript·tsapp·util·helper·item'",
        )
        .bind(fid)
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        let (target,): (Option<uuid::Uuid>,) = sqlx_core::query_as::query_as(
            "SELECT target_id FROM sensei.edges WHERE folder_id=$1 AND source_id=$2 AND kind='calls'::sensei.edge_kind")
            .bind(fid).bind(compute_id).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(target, Some(helper_id), "compute→helper resolves to the FQN target at emit");

        ctx.pg().delete_nodes_by_folder(&fid).await.unwrap();
    }

    async fn seed_indexing_repo(
        ctx: &TaskContext,
        root: &std::path::Path,
        name: &str,
    ) -> (uuid::Uuid, uuid::Uuid, String) {
        let repo_path = root.join("repo").to_string_lossy().to_string();
        // A MANIFEST, because v2 must be TOLD its package and will not invent
        // one — `placement_on_disk` answers `None` when nothing at or above a
        // file names a package, and an unplaced file is not indexed. Every real
        // rust repo has this; the v1 fixtures did not.
        std::fs::create_dir_all(root.join("repo")).ok();
        std::fs::write(
            root.join("repo/Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
        )
        .ok();
        let rid = ctx
            .pg()
            .add_watch_root(&root.to_string_lossy(), name, &serde_json::json!([]))
            .await
            .unwrap();
        ctx.pg().upsert_repo_kind(&rid, "git", "repo", &repo_path).await.unwrap();
        let (fid,): (uuid::Uuid,) =
            sqlx_core::query_as::query_as("SELECT id FROM sensei.folders WHERE abs_path = $1")
                .bind(&repo_path)
                .fetch_one(ctx.pg().pool())
                .await
                .unwrap();
        ctx.pg().update_folder_status(&fid, "indexing").await.unwrap();

        // MODEL STAGE 3'S BARRIER. Production creates every `files` row before
        // any parse task exists (R14), which is what lets node persistence FAIL
        // CLOSED on a missing file (R13, 06 S6). A fixture that seeds a repo on
        // disk and jumps straight to `process_file` skips that, and the writer
        // correctly refuses — so the barrier belongs in the fixture, not a
        // get-or-create in the writer.
        barrier(ctx, &fid, std::path::Path::new(&repo_path)).await;
        (rid, fid, repo_path)
    }

    /// Walk a seeded repo and create its `files` rows — the fixture's stand-in
    /// for stage 3. Paths are folder-relative, exactly as the walk records them.
    async fn barrier(ctx: &TaskContext, folder_id: &uuid::Uuid, repo_root: &std::path::Path) {
        fn collect(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    if p.file_name().and_then(|n| n.to_str()) != Some(".git") {
                        collect(&p, out);
                    }
                } else {
                    out.push(p);
                }
            }
        }
        let mut files = Vec::new();
        collect(repo_root, &mut files);
        for f in files {
            let Ok(rel) = f.strip_prefix(repo_root) else { continue };
            let _ = sensei_store::pg_store::test_support::seed_file(
                ctx.pg(),
                folder_id,
                &rel.to_string_lossy(),
            )
            .await;
        }
    }

    #[tokio::test]
    async fn graph_scan_end_to_end() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // 7.5: scan the committed fixture repo through the real handler chain and
        // assert the WHOLE graph at once — code + doc-section + rationale nodes,
        // resolved edges (dup-factor 1.0), deterministic communities, the folder
        // reaching `indexed`, and the retrieval contract (tree + per-node
        // community_id + live overview). Then re-run → convergent (zero net rows),
        // then mutate a doc → scoped incremental. (The monorepo `workspace_member`
        // kind is covered separately by `reconcile_classifies_monorepo_member_roles`;
        // this fixture is manifest-free by design.)
        let ctx = make_ctx().await;
        // Materialise the committed fixture into a tempdir — read the real committed
        // files by their known relative paths — so the incremental step can mutate
        // it without dirtying the repo.
        let src_fixture =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/graph-scan");
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("graph-scan");
        // Cargo.toml is materialised too so the Rust FQN producer can derive the
        // package (nearest manifest) and resolve compute→helper AT EMIT (7.1).
        for rel in ["Cargo.toml", "src/lib.rs", "docs/design.md"] {
            let content = std::fs::read_to_string(src_fixture.join(rel)).unwrap();
            let dst = repo.join(rel);
            std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
            std::fs::write(&dst, content).unwrap();
        }
        let repo_path = repo.to_string_lossy().to_string();

        let rid = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "gse", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = ctx.pg().upsert_repo_kind(&rid, "git", "graph-scan", &repo_path).await.unwrap();
        ctx.pg().update_folder_status(&fid, "indexing").await.unwrap();

        // Drive the real handler chain (deterministic — the queue's next_task
        // blocks, so tests drive handlers directly, the codebase idiom).
        async fn scan_files(
            ctx: &TaskContext,
            repo: &std::path::Path,
            repo_path: &str,
            rels: &[&str],
        ) {
            for rel in rels {
                let abs = repo.join(rel).to_string_lossy().to_string();
                processed(ctx, repo_path, &abs).await.unwrap();
            }
            crate::tasks::handlers::detect_communities(
                ctx,
                &Task::new(TaskKind::DetectCommunities, repo_path, ""),
            )
            .await
            .unwrap();
        }
        let files = ["src/lib.rs", "docs/design.md"];
        scan_files(&ctx, &repo, &repo_path, &files).await;

        let count = |sql: &'static str| {
            let pool = ctx.pg().pool().clone();
            async move {
                let (n,): (i64,) =
                    sqlx_core::query_as::query_as(sql).bind(fid).fetch_one(&pool).await.unwrap();
                n
            }
        };

        // ── Whole-graph: kinds present ──
        //
        // A FILE IS NOT A NODE. Files live in `sensei.files`; `sensei.nodes`
        // holds graph nodes — symbols — and each REFERENCES its file through
        // `nodes.file_id`. v1 wrote `kind='file'` nodes, which is where this
        // repo's 54,342 fqn-less rows came from; v2 does not, and anything
        // wanting file-level information reads `sensei.files`.
        assert!(
            count("SELECT count(*) FROM sensei.files WHERE folder_id=$1").await >= 1,
            "files rows (NOT `kind='file'` nodes — a file is not a node)"
        );
        assert!(
            count("SELECT count(*) FROM sensei.nodes WHERE folder_id=$1 AND kind='file'::sensei.node_kind").await == 0,
            "no `kind='file'` node may exist: a file is a row in `sensei.files`, and a node \
             that named one carried no fqn and could never be an edge target"
        );
        assert!(count("SELECT count(*) FROM sensei.nodes WHERE folder_id=$1 AND kind='function'::sensei.node_kind").await >= 2, "compute + helper function nodes");
        assert!(count("SELECT count(*) FROM sensei.nodes WHERE folder_id=$1 AND kind='section'::sensei.node_kind").await >= 3, "nested section nodes (Design/Auth/Refresh/Storage)");
        assert_eq!(count("SELECT count(*) FROM sensei.nodes WHERE folder_id=$1 AND kind='rationale'::sensei.node_kind").await, 1, "one TODO rationale");

        // ── Section nesting (Refresh under Auth under a doc/file node) ──
        let (nested,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.nodes s JOIN sensei.nodes p ON s.parent_id=p.id
              WHERE s.folder_id=$1 AND s.kind='section'::sensei.node_kind AND p.kind IN ('doc'::sensei.node_kind,'file'::sensei.node_kind,'section'::sensei.node_kind)")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert!(nested >= 3, "sections nest via parent_id");

        // ── Resolved call edge (compute → helper) ──
        let (resolved_calls,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.edges WHERE folder_id=$1 AND kind='calls'::sensei.edge_kind AND target_id IS NOT NULL")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert!(resolved_calls >= 1, "the compute→helper call resolved");

        // ── dup-factor 1.0 for every edge kind ──
        let (dup_kinds,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM (
               SELECT kind, count(*) c, count(DISTINCT (source_id,target_id,target_name,target_file)) d
                 FROM sensei.edges WHERE folder_id=$1 GROUP BY kind) t WHERE c <> d")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(dup_kinds, 0, "no duplicate edges — dup-factor 1.0 for every kind");

        // ── Communities deterministic + coverage ──
        let code_uncovered = count("SELECT count(*) FROM sensei.nodes WHERE folder_id=$1 AND kind IN ('function'::sensei.node_kind,'file'::sensei.node_kind) AND community_id IS NULL").await;
        assert_eq!(code_uncovered, 0, "every code/file node carries a community_id (coverage)");

        // ── Folder reached `indexed` (terminal barrier) ──
        assert_eq!(
            ctx.pg().get_folder_status(&fid).await.unwrap().as_deref(),
            Some("indexed"),
            "the terminal DetectCommunities barrier flipped the folder to indexed"
        );

        // ── Retrieval contract: tree nests, node projection carries community_id, live overview ──
        let folders = ctx.pg().get_folders_scoped(&[fid]).await.unwrap();
        let nodes = ctx.pg().get_nodes_scoped(&[fid]).await.unwrap();
        assert!(
            nodes.iter().any(|n| n.get("community_id").is_some()),
            "get_nodes_scoped projects community_id"
        );
        let tree = crate::code_tree::build_tree(&folders, &nodes);
        let roots = tree["tree"].as_array().unwrap();
        assert!(!roots.is_empty(), "tree has a root folder");
        // The root folder exposes file/doc nodes, and a doc node has section children.
        let has_section_child = |v: &serde_json::Value| -> bool {
            v["nodes"]
                .as_array()
                .map(|ns| {
                    ns.iter().any(|f| {
                        f["children"]
                            .as_array()
                            .map(|c| c.iter().any(|ch| ch["kind"] == "section"))
                            .unwrap_or(false)
                    })
                })
                .unwrap_or(false)
        };
        assert!(roots.iter().any(has_section_child), "the tree nests a doc → section subtree");
        let live = ctx.pg().list_communities_live_scoped(&[fid]).await.unwrap();
        assert!(
            !live.is_empty() && live.iter().all(|c| c["node_count"].as_i64().unwrap_or(0) > 0),
            "live overview sized by real membership"
        );

        // ── Idempotency / convergence: re-run is IDENTITY-STABLE, not just
        // count-stable. Capture every node's id keyed on its natural key
        // (file_path,kind,name,line_start); after a second scan assert the id map
        // is byte-identical — so a regression to delete-then-insert (which keeps
        // counts equal but MINTS NEW UUIDs, nulling embeddings/community) fails
        // here, per invariant 2 (identical nodes.id set on re-run).
        let ids_before: std::collections::BTreeMap<
            (String, String, String, Option<i32>),
            uuid::Uuid,
        > = {
            let rows: Vec<(String, String, String, Option<i32>, uuid::Uuid)> = sqlx_core::query_as::query_as(
                "SELECT np.file_path, n.kind::text, n.name, n.line_start, n.id FROM sensei.nodes n \
                   JOIN sensei.node_paths np ON np.node_id = n.id WHERE n.folder_id=$1")
                .bind(fid).fetch_all(ctx.pg().pool()).await.unwrap();
            rows.into_iter().map(|(fp, k, n, ls, id)| ((fp, k, n, ls), id)).collect()
        };
        let e0 = count("SELECT count(*) FROM sensei.edges WHERE folder_id=$1").await;
        scan_files(&ctx, &repo, &repo_path, &files).await;
        let ids_after: std::collections::BTreeMap<
            (String, String, String, Option<i32>),
            uuid::Uuid,
        > = {
            let rows: Vec<(String, String, String, Option<i32>, uuid::Uuid)> = sqlx_core::query_as::query_as(
                "SELECT np.file_path, n.kind::text, n.name, n.line_start, n.id FROM sensei.nodes n \
                   JOIN sensei.node_paths np ON np.node_id = n.id WHERE n.folder_id=$1")
                .bind(fid).fetch_all(ctx.pg().pool()).await.unwrap();
            rows.into_iter().map(|(fp, k, n, ls, id)| ((fp, k, n, ls), id)).collect()
        };
        let e1 = count("SELECT count(*) FROM sensei.edges WHERE folder_id=$1").await;
        assert_eq!(
            ids_before, ids_after,
            "a second scan is identity-stable — every node keeps its exact id (not delete-then-insert)"
        );
        assert_eq!(e0, e1, "a second scan adds no edges (dup-factor 1.0, convergent)");

        // ── Scoped incremental: add a heading to the doc → new section, and an
        // unrelated code node keeps its exact id AND community (upsert-then-prune,
        // not a wholesale re-mint) ──
        let (compute_id_before, compute_comm_before): (uuid::Uuid, Option<i32>) = sqlx_core::query_as::query_as(
            "SELECT id, community_id FROM sensei.nodes WHERE folder_id=$1 AND kind='function'::sensei.node_kind AND name='compute'")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        async fn community_members(
            ctx: &TaskContext,
            fid: uuid::Uuid,
            comm: Option<i32>,
        ) -> std::collections::BTreeSet<uuid::Uuid> {
            let rows: Vec<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
                "SELECT id FROM sensei.nodes WHERE folder_id=$1 AND community_id=$2",
            )
            .bind(fid)
            .bind(comm)
            .fetch_all(ctx.pg().pool())
            .await
            .unwrap();
            rows.into_iter().map(|(id,)| id).collect()
        }
        let members_before = community_members(&ctx, fid, compute_comm_before).await;
        let design = repo.join("docs/design.md");
        let mut doc = std::fs::read_to_string(&design).unwrap();
        doc.push_str("\n## Extra\n\nAdded section.\n");
        std::fs::write(&design, &doc).unwrap();
        scan_files(&ctx, &repo, &repo_path, &files).await;

        let (extra,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.nodes WHERE folder_id=$1 AND kind='section'::sensei.node_kind AND name='Design > Extra'")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(extra, 1, "the new heading became a section node");
        let (compute_id_after, compute_comm_after): (uuid::Uuid, Option<i32>) = sqlx_core::query_as::query_as(
            "SELECT id, community_id FROM sensei.nodes WHERE folder_id=$1 AND kind='function'::sensei.node_kind AND name='compute'")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(
            compute_id_after, compute_id_before,
            "an unrelated code node keeps its EXACT id across a scoped doc edit (upsert-then-prune)"
        );
        // Community MEMBERSHIP, not the rank id: ids 1..k re-derive wholesale
        // each detect (ranked by min member), so a new community ahead of
        // compute's group shifts its id without touching its members. Under
        // Leiden the added section split the section group in two, moving
        // compute 3 -> 4 with {compute, helper, lib} intact (core #16).
        // Same-tree exact-id determinism is pinned by
        // processing_order_invariant below.
        assert_eq!(
            community_members(&ctx, fid, compute_comm_after).await,
            members_before,
            "and keeps its community membership across a scoped doc edit"
        );
        // Still no duplicate edges after the incremental edit.
        let (dup2,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM (SELECT kind, count(*) c, count(DISTINCT (source_id,target_id,target_name,target_file)) d FROM sensei.edges WHERE folder_id=$1 GROUP BY kind) t WHERE c <> d")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(dup2, 0, "still dup-factor 1.0 after the incremental edit");

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    #[tokio::test]
    async fn processing_order_invariant() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // 7.4: processing the same files in DIFFERENT orders yields an identical
        // graph — the node set (by natural key), per-kind edge counts, and the
        // deterministic community_id per node all match. This is the convergence
        // guarantee D1–D4 exist to provide.
        use std::collections::BTreeMap;
        // Natural key = (file_path, kind, name, line_start); a graph snapshot maps
        // each to its community_id, plus per-kind edge counts.
        type NatKey = (String, String, String, Option<i32>);
        type GraphSnap = (BTreeMap<NatKey, Option<i32>>, BTreeMap<String, i64>);
        type NodeRow = (String, String, String, Option<i32>, Option<i32>);

        // Snapshot a folder's graph by NATURAL key (not the random UUID):
        // {(file_path,kind,name,line_start) → community_id} + per-kind edge counts.
        async fn snapshot(ctx: &TaskContext, fid: uuid::Uuid) -> GraphSnap {
            let node_rows: Vec<NodeRow> = sqlx_core::query_as::query_as(
                "SELECT np.file_path, n.kind::text, n.name, n.line_start, n.community_id FROM sensei.nodes n \
                   JOIN sensei.node_paths np ON np.node_id = n.id WHERE n.folder_id=$1")
                .bind(fid).fetch_all(ctx.pg().pool()).await.unwrap();
            let nodes =
                node_rows.into_iter().map(|(fp, k, n, ls, cid)| ((fp, k, n, ls), cid)).collect();
            let edge_rows: Vec<(String, i64)> = sqlx_core::query_as::query_as(
                "SELECT kind::text, count(*) FROM sensei.edges WHERE folder_id=$1 GROUP BY kind::text")
                .bind(fid).fetch_all(ctx.pg().pool()).await.unwrap();
            (nodes, edge_rows.into_iter().collect())
        }

        // Build a repo with identical content under `root/repo`, then process the
        // given file order (edges resolve at emit) and detect communities.
        async fn build_and_scan(
            ctx: &TaskContext,
            root: &std::path::Path,
            name: &str,
            order: &[&str],
        ) -> uuid::Uuid {
            std::fs::create_dir_all(root.join("repo/src")).unwrap();
            std::fs::create_dir_all(root.join("repo/docs")).unwrap();
            std::fs::write(root.join("repo/src/a.rs"), "pub fn caller() { helper(); }\n").unwrap();
            std::fs::write(root.join("repo/src/b.rs"), "pub fn helper() {}\n").unwrap();
            std::fs::write(
                root.join("repo/docs/design.md"),
                "# Design\n\n## Auth\n\nAuth text.\n\n<!-- TODO: wire the retry path -->\n",
            )
            .unwrap();
            let (_rid, fid, repo_path) = seed_indexing_repo(ctx, root, name).await;
            for rel in order {
                let abs = root.join("repo").join(rel).to_string_lossy().to_string();
                processed(ctx, &repo_path, &abs).await.unwrap();
            }
            crate::tasks::code_index::community::detect_communities_for_folder(ctx.pg(), &fid)
                .await
                .unwrap();
            fid
        }

        let ctx = make_ctx().await;
        let tmp_a = tempfile::tempdir().unwrap();
        let tmp_b = tempfile::tempdir().unwrap();
        // Opposite processing orders over identical content.
        let fid_a = build_and_scan(
            &ctx,
            tmp_a.path(),
            "order_a",
            &["src/a.rs", "src/b.rs", "docs/design.md"],
        )
        .await;
        let fid_b = build_and_scan(
            &ctx,
            tmp_b.path(),
            "order_b",
            &["docs/design.md", "src/b.rs", "src/a.rs"],
        )
        .await;

        let (nodes_a, edges_a) = snapshot(&ctx, fid_a).await;
        let (nodes_b, edges_b) = snapshot(&ctx, fid_b).await;

        assert!(!nodes_a.is_empty(), "the scan produced nodes");
        assert_eq!(
            nodes_a.keys().collect::<Vec<_>>(),
            nodes_b.keys().collect::<Vec<_>>(),
            "identical node set (by natural key) regardless of processing order"
        );
        assert_eq!(
            nodes_a, nodes_b,
            "identical community_id per node regardless of processing order (deterministic)"
        );
        assert_eq!(
            edges_a, edges_b,
            "identical per-kind edge counts regardless of processing order"
        );
        // The resolved call edge exists (so this isn't a vacuously-empty comparison).
        assert_eq!(edges_a.get("calls").copied(), Some(1), "caller→helper call edge resolved");
    }

    #[tokio::test]
    async fn process_file_fatal_db_write_marks_folder_failed_and_skips_scan_state() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // D6c-trigger: a fatal DB-write failure (simulated via the test fault
        // seam) propagates as Err, marks the folder `failed` (so the fail-closed
        // barrier D6d won't mark it indexed), and does NOT advance the file's
        // `files` row — so the next scan retries it.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo/src")).unwrap();
        let file = root.join("repo/src/lib.rs");
        std::fs::write(&file, "pub fn a() {}").unwrap();

        let ctx = make_ctx().await;
        let (rid, fid, repo_path) = seed_indexing_repo(&ctx, root, "d6c_fatal").await;

        let abs = file.to_string_lossy().to_string();
        super::fault::fail_for(&abs);
        let res = processed(&ctx, &repo_path, &abs).await;
        super::fault::clear(&abs);

        assert!(res.is_err(), "a fatal DB write propagates as Err, not Ok");
        assert_eq!(
            ctx.pg().get_folder_status(&fid).await.unwrap().as_deref(),
            Some("failed"),
            "the folder is left `failed` (fail-closed)"
        );
        // The row EXISTS — stage 3's barrier (R14) creates one for every file
        // before any parse task runs, and `processed` reproduces that. What must
        // not happen is the fingerprint ADVANCING: that is the handler's record
        // of "this file was processed", and a fatally-failed file has not been.
        // SCOPED TO THE FILE UNDER TEST, not every row in the folder: the
        // fixture also carries a `Cargo.toml` (v2 requires a manifest to place
        // a file) and that one IS processed. What this test is about is the
        // fatally-failed file's own fingerprint.
        let rows = ctx.pg().list_scan_state(&fid).await.unwrap();
        assert!(
            rows.iter()
                .filter(|(path, _)| path == "src/lib.rs")
                .all(|(_, mtime)| *mtime == sensei_store::pg_store::graph_seed::BARRIER_MTIME),
            "the `files` row is NOT advanced for a fatally-failed file: {rows:?}"
        );

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    /// The watcher enqueues `ProcessFile` straight from a file change, past the
    /// scan's classification, so the parse gate must apply the SAME rule: a file
    /// past the parse bounds is never handed to a parser (#178). The source is
    /// valid rust — without the gate it parses and its row advances.
    #[tokio::test]
    async fn process_file_refuses_a_file_past_the_parse_bounds() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo/src")).unwrap();
        let file = root.join("repo/src/lib.rs");
        std::fs::write(&file, format!("pub fn a() {{}}\n// {}\n", "x".repeat(20_000))).unwrap();

        let ctx = make_ctx().await;
        let (rid, fid, repo_path) = seed_indexing_repo(&ctx, root, "oversized").await;

        let abs = file.to_string_lossy().to_string();
        let task = Task::for_file(TaskKind::ProcessFile, &repo_path, &abs);
        assert_eq!(process_file(&ctx, &task).await.unwrap(), 0);

        let (parsed,): (Option<chrono::DateTime<chrono::Utc>>,) = sqlx_core::query_as::query_as(
            "SELECT parsed_at FROM sensei.files WHERE folder_id = $1 AND file_path = 'src/lib.rs'",
        )
        .bind(fid)
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(parsed, None, "an oversized file is never handed to a parser");
        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    /// D1's table: a live first pass places with a current compile or goes
    /// provisional without one; a placement pass and a scan wait, as before.
    ///
    /// Breaking mutations: go provisional in a scan (every file parsed twice),
    /// or in a placement pass (a loop while the compile stays stale).
    #[test]
    fn the_compile_step_follows_the_two_phase_table() {
        use super::{CompileStep, compile_step};
        let (now, provisional, wait) =
            (CompileStep::PlaceNow, CompileStep::Provisional, CompileStep::Wait);
        assert_eq!(compile_step(true, false, true), now, "live, current compile");
        assert_eq!(compile_step(true, false, false), provisional, "live, no current compile");
        assert_eq!(compile_step(true, true, false), wait, "a placement pass waits");
        assert_eq!(compile_step(false, false, false), wait, "a scan waits");
        assert_eq!(compile_step(false, false, true), wait, "a scan keeps today's path");
    }

    /// A live edit to a Rust file with no compile: its symbols land now, every
    /// call is `placement_pending`, and a placement pass is queued — forced,
    /// live, awaiting the compile, and blocked on it (add-two-phase-placement).
    ///
    /// Breaking mutations: wait for the compile; label the calls
    /// `engine_not_run`; queue no placement pass, or one that does not wait.
    #[tokio::test]
    async fn a_live_edit_without_a_compile_lands_now_and_queues_its_placement() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo/src")).unwrap();
        let file = root.join("repo/src/lib.rs");
        std::fs::write(&file, "pub fn fresh() { helper(); }\nfn helper() {}\n").unwrap();
        let ctx = make_ctx().await;
        let (rid, fid, repo_path) = seed_indexing_repo(&ctx, root, "two_phase").await;
        let abs = file.to_string_lossy().to_string();

        process_file(&ctx, &Task::for_file(TaskKind::ProcessFile, &repo_path, &abs).live(true))
            .await
            .unwrap();

        let (nodes,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.nodes WHERE folder_id = $1 AND name = 'fresh'",
        )
        .bind(fid)
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(nodes, 1, "the new function is indexed now");
        let reasons: Vec<(Option<String>,)> = sqlx_core::query_as::query_as(
            "SELECT e.unresolved_reason FROM sensei.edges e JOIN sensei.nodes n ON n.id = e.source_id
              WHERE e.folder_id = $1 AND e.kind = 'calls'::sensei.edge_kind AND n.name = 'fresh'",
        )
        .bind(fid)
        .fetch_all(ctx.pg().pool())
        .await
        .unwrap();
        assert!(!reasons.is_empty(), "the call to helper() is written");
        assert!(
            reasons.iter().all(|(r,)| r.as_deref() == Some("placement_pending")),
            "every call waits for its placement: {reasons:?}"
        );

        let tasks = ctx.queue.snapshot_tasks().await;
        let compile = tasks
            .iter()
            .find(|t| t.kind == TaskKind::CompileProjects && t.folder_path == repo_path)
            .map(|t| t.id)
            .expect("the compile is queued for the placement pass");
        let pass = tasks
            .iter()
            .find(|t| t.kind == TaskKind::ProcessFile && t.path == abs)
            .expect("a placement pass is queued");
        assert!(pass.awaits_compile && pass.force && pass.live, "{pass:?}");
        assert!(pass.depends_on.contains(&compile), "blocked on the compile");
        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    /// A provisional parse is not a finished one: the file keeps `parsed_at`
    /// unset, so `CompileProjects` — which compiles the packages of the files
    /// still waiting — compiles its project, and reads keep it pending until
    /// the placement pass lands. Live 2026-11-30: marked parsed, the compile
    /// found nothing to compile (9 ms), released the pass, and the call ended
    /// `engine_not_run`.
    ///
    /// Breaking mutation: mark the provisional parse parsed.
    #[tokio::test]
    async fn a_provisional_parse_leaves_the_file_for_its_compile() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo/src")).unwrap();
        let file = root.join("repo/src/lib.rs");
        std::fs::write(&file, "pub fn fresh() { helper(); }\nfn helper() {}\n").unwrap();
        let ctx = make_ctx().await;
        let (rid, fid, repo_path) = seed_indexing_repo(&ctx, root, "two_phase_unparsed").await;
        let abs = file.to_string_lossy().to_string();

        process_file(&ctx, &Task::for_file(TaskKind::ProcessFile, &repo_path, &abs).live(true))
            .await
            .unwrap();

        let unparsed = ctx.pg().list_unparsed_files(&fid).await.unwrap();
        assert!(
            unparsed.iter().any(|p| p == "src/lib.rs"),
            "the compile must still see the file: {unparsed:?}"
        );
        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    #[tokio::test]
    async fn process_file_success_advances_scan_state_and_keeps_folder_status() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // The success counterpart: a fully-written file advances its `files` row and
        // does NOT spuriously mark the folder failed (it stays `indexing` for the
        // barrier to flip to `indexed`).
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo/src")).unwrap();
        let file = root.join("repo/src/lib.rs");
        std::fs::write(&file, "pub fn a() {}").unwrap();

        let ctx = make_ctx().await;
        let (rid, fid, repo_path) = seed_indexing_repo(&ctx, root, "d6c_ok").await;

        let abs = file.to_string_lossy().to_string();
        let task = Task::for_file(TaskKind::ProcessFile, &repo_path, &abs);
        process_file(&ctx, &task).await.unwrap();

        // Named, not counted: the fixture also has a `Cargo.toml`.
        let rows = ctx.pg().list_scan_state(&fid).await.unwrap();
        assert!(
            rows.iter().any(|(path, mtime)| path == "src/lib.rs"
                && *mtime != sensei_store::pg_store::graph_seed::BARRIER_MTIME),
            "a fully-written file advances its `files` row: {rows:?}"
        );
        assert_eq!(
            ctx.pg().get_folder_status(&fid).await.unwrap().as_deref(),
            Some("indexing"),
            "a successful file does not spuriously mark the folder failed"
        );

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    #[tokio::test]
    async fn process_file_skips_a_pruned_path_that_has_no_files_row() {
        // #88: the scan prunes `bin/` at walk time (#52) and never creates a
        // files row for it. A stale/direct ProcessFile task for such a path
        // must skip (Ok), not fail deep in upsert on the missing-row invariant.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo/bin")).unwrap();
        std::fs::create_dir_all(root.join("repo/src/bin")).unwrap();
        std::fs::write(root.join("repo/bin/gen.rs"), "pub fn generated() {}").unwrap();
        std::fs::write(root.join("repo/src/bin/main.rs"), "fn main() {}").unwrap();

        let ctx = make_ctx().await;
        let (rid, fid, repo_path) = seed_indexing_repo(&ctx, root, "d6c_pruned").await;

        // The fixture barrier seeded a row for bin/gen.rs (its walk has no
        // prune); remove it — that absence is the state the real scan
        // leaves behind for a pruned path.
        sqlx_core::query::query(
            "DELETE FROM sensei.files WHERE folder_id = $1 AND file_path = 'bin/gen.rs'",
        )
        .bind(fid)
        .execute(ctx.pg().pool())
        .await
        .unwrap();

        let abs = root.join("repo/bin/gen.rs").to_string_lossy().to_string();
        let task = Task::for_file(TaskKind::ProcessFile, &repo_path, &abs);
        assert_eq!(process_file(&ctx, &task).await.unwrap(), 0);
        assert_eq!(
            ctx.pg().get_folder_status(&fid).await.unwrap().as_deref(),
            Some("indexing"),
            "a skipped pruned path does not fail the folder"
        );

        // Control: src/bin is source layout — its row exists and it indexes.
        let abs2 = root.join("repo/src/bin/main.rs").to_string_lossy().to_string();
        let task2 = Task::for_file(TaskKind::ProcessFile, &repo_path, &abs2);
        process_file(&ctx, &task2).await.unwrap();

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    #[tokio::test]
    async fn process_file_fatal_on_one_file_does_not_block_a_sibling() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // The fatal path is per-file: a sibling file still indexes (its `files` row
        // is written) even though another file in the same folder failed fatally.
        // The folder ends `failed` (fail-closed), but the healthy file's work is
        // durable.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo/src")).unwrap();
        let bad = root.join("repo/src/bad.rs");
        let good = root.join("repo/src/good.rs");
        std::fs::write(&bad, "pub fn a() {}").unwrap();
        std::fs::write(&good, "pub fn b() {}").unwrap();

        let ctx = make_ctx().await;
        let (rid, fid, repo_path) = seed_indexing_repo(&ctx, root, "d6c_sibling").await;

        let bad_abs = bad.to_string_lossy().to_string();
        super::fault::fail_for(&bad_abs);
        let bad_res = processed(&ctx, &repo_path, &bad_abs).await;
        super::fault::clear(&bad_abs);
        // The sibling processes independently and succeeds.
        let good_abs = good.to_string_lossy().to_string();
        processed(&ctx, &repo_path, &good_abs).await.unwrap();

        assert!(bad_res.is_err(), "the bad file fails fatally");
        assert_eq!(
            ctx.pg().get_folder_status(&fid).await.unwrap().as_deref(),
            Some("failed"),
            "the folder is `failed` because one of its files failed"
        );
        // Both files have a row (stage 3's barrier, R14). Only one has a real
        // fingerprint — advancing past `BARRIER_MTIME` is what "processed" means.
        let scan = ctx.pg().list_scan_state(&fid).await.unwrap();
        // Restricted to the two `.rs` files this test is about: the fixture
        // also carries a `Cargo.toml`, which v2 needs to place a file and
        // which is itself processed.
        let advanced: Vec<&(String, i64)> = scan
            .iter()
            .filter(|(path, _)| path.ends_with(".rs"))
            .filter(|(_, mtime)| *mtime != sensei_store::pg_store::graph_seed::BARRIER_MTIME)
            .collect();
        assert_eq!(
            advanced.len(),
            1,
            "only the healthy sibling advanced its `files` row: {scan:?}"
        );
        assert!(
            advanced.iter().any(|(p, _)| p.ends_with("good.rs")),
            "the sibling's fingerprint is recorded"
        );
        assert!(
            !advanced.iter().any(|(p, _)| p.ends_with("bad.rs")),
            "the failed file did NOT advance its `files` row"
        );

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    #[tokio::test]
    async fn process_file_reindex_keeps_surviving_node_and_prunes_removed() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // D3 end-to-end: re-indexing a file KEEPS a surviving symbol's node id
        // (and its community_id — proving upsert-then-prune, not delete-then-
        // insert) and PRUNES a symbol removed from the source.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo/src")).unwrap();
        let file = root.join("repo/src/lib.rs");
        std::fs::write(&file, "pub fn keep() {}\npub fn gone() {}\n").unwrap();

        let ctx = make_ctx().await;
        let (rid, fid, repo_path) = seed_indexing_repo(&ctx, root, "d3_reindex").await;
        let abs = file.to_string_lossy().to_string();
        let task = Task::for_file(TaskKind::ProcessFile, &repo_path, &abs);

        process_file(&ctx, &task).await.unwrap();
        let keep_id: uuid::Uuid = sqlx_core::query_as::query_as::<_, (uuid::Uuid,)>(
            "SELECT id FROM sensei.nodes WHERE folder_id=$1 AND name='keep' AND kind='function'::sensei.node_kind")
            .bind(fid).fetch_one(ctx.pg().pool()).await
            .expect("first index creates the `keep` function node").0;
        sqlx_core::query::query("UPDATE sensei.nodes SET community_id=42 WHERE id=$1")
            .bind(keep_id)
            .execute(ctx.pg().pool())
            .await
            .unwrap();

        // Edit: remove `gone`; `keep` stays at line 1 (unchanged identity), so it
        // survives with the same id (upsert-then-prune, not delete-then-insert).
        std::fs::write(&file, "pub fn keep() {}\n").unwrap();
        process_file(&ctx, &task).await.unwrap();

        let keep_after: Option<(uuid::Uuid, Option<i32>)> = sqlx_core::query_as::query_as(
            "SELECT id, community_id FROM sensei.nodes WHERE folder_id=$1 AND name='keep' AND kind='function'::sensei.node_kind")
            .bind(fid).fetch_optional(ctx.pg().pool()).await.unwrap();
        assert_eq!(
            keep_after,
            Some((keep_id, Some(42))),
            "surviving symbol keeps its id AND community_id across a reindex (upsert-then-prune)"
        );
        // **DEMOTED, NOT DELETED — and that is v2's design, not a shortfall.**
        // `reconcile` releases this file's claim on `gone`, and because no file
        // claims it any more the node is DEMOTED to a stub (`resolved = false`)
        // rather than removed. Deleting it would orphan anything that still
        // references it; a stub keeps the edge pointing somewhere real and lets
        // a later scan promote it again if the symbol comes back. The only
        // deletion reconcile performs is an edge row with nothing left on it.
        //
        // So the assertion is that no DECLARATION of `gone` survives, which is
        // the property the test is named for — v1 expressed it as "the row is
        // gone" because v1 deleted.
        let (gone_declared,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.nodes
              WHERE folder_id=$1 AND name='gone' AND resolved",
        )
        .bind(fid)
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(gone_declared, 0, "the removed symbol is no longer a declaration (demoted)");

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    #[tokio::test]
    async fn doc_decomposes_into_nested_sections() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // D5b: a design doc decomposes into nested `section` nodes (file → H1 → H2
        // → H3 via parent_id, level in props), keyed on the heading PATH so a
        // re-index reconciles the set (no duplicate headings). Line-independent
        // identity: a body edit that shifts a heading's line keeps the section's id.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo/docs")).unwrap();
        let file = root.join("repo/docs/design.md");
        std::fs::write(&file,
            "# Design\n\nIntro.\n\n## Auth\n\nAuth overview.\n\n### Refresh\n\nToken refresh.\n\n## Storage\n\nStorage overview.\n"
        ).unwrap();

        let ctx = make_ctx().await;
        let (rid, fid, repo_path) = seed_indexing_repo(&ctx, root, "d5b_sections").await;
        let abs = file.to_string_lossy().to_string();
        let task = Task::for_file(TaskKind::ProcessFile, &repo_path, &abs);

        process_file(&ctx, &task).await.unwrap();

        // Four section nodes: Design(H1), Auth(H2), Refresh(H3), Storage(H2).
        let (sec_cnt,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.nodes WHERE folder_id=$1 AND kind='section'::sensei.node_kind")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(sec_cnt, 4, "one section node per heading");

        // Nesting: Refresh's parent is Auth, Auth's parent is the H1 Design, and
        // Design's parent is the file node. Identity is the heading PATH.
        let parent_kind_name = |name: &str| {
            let pool = ctx.pg().pool().clone();
            let name = name.to_string();
            async move {
                let row: (String, String) = sqlx_core::query_as::query_as(
                    "SELECT p.kind::text, p.name FROM sensei.nodes s JOIN sensei.nodes p ON s.parent_id=p.id
                      WHERE s.folder_id=$1 AND s.kind='section'::sensei.node_kind AND s.name=$2")
                    .bind(fid).bind(&name).fetch_one(&pool).await.unwrap();
                row
            }
        };
        assert_eq!(
            parent_kind_name("Design > Auth > Refresh").await,
            ("section".into(), "Design > Auth".into()),
            "H3 Refresh nests under H2 Auth"
        );
        assert_eq!(
            parent_kind_name("Design > Auth").await,
            ("section".into(), "Design".into()),
            "H2 Auth nests under H1 Design"
        );
        assert_eq!(
            parent_kind_name("Design").await.0,
            "doc",
            "the top-level H1 nests under the doc/file node"
        );

        // level lives in props; the heading line is carried, identity is the path.
        let (level, line_start_col): (Option<i32>, Option<i32>) = sqlx_core::query_as::query_as(
            "SELECT (props->>'level')::int, line_start FROM sensei.nodes
              WHERE folder_id=$1 AND kind='section'::sensei.node_kind AND name='Design > Auth > Refresh'")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(level, Some(3), "H3 level stamped in props");
        assert_eq!(
            line_start_col,
            Some(9),
            "the section's line_start is its heading line (v2 identity is the FQN, \
             line-independent by construction — the v1 NULL was the natural-key \
             workaround and cannot survive the v2 round trip, which reads the \
             span back from this column)"
        );

        // Capture Refresh's id, then re-index with the heading MOVED down (extra
        // intro line) — same heading path ⇒ same id, and still exactly 4 sections.
        let (refresh_id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "SELECT id FROM sensei.nodes WHERE folder_id=$1 AND name='Design > Auth > Refresh'",
        )
        .bind(fid)
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        std::fs::write(&file,
            "# Design\n\nIntro paragraph one.\nIntro paragraph two.\n\n## Auth\n\nAuth overview.\n\n### Refresh\n\nToken refresh.\n\n## Storage\n\nStorage overview.\n"
        ).unwrap();
        process_file(&ctx, &task).await.unwrap();

        let (sec_cnt2,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.nodes WHERE folder_id=$1 AND kind='section'::sensei.node_kind")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(sec_cnt2, 4, "re-index reconciles — no duplicate sections");
        let (refresh_id2,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "SELECT id FROM sensei.nodes WHERE folder_id=$1 AND name='Design > Auth > Refresh'",
        )
        .bind(fid)
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(
            refresh_id2, refresh_id,
            "a moved heading keeps its id (line-independent identity)"
        );

        // Remove the Refresh heading → it is released. v2 demotes a released
        // symbol to an unresolved stub (kind `unknown`, no file) rather than
        // deleting the row — the one rule for every kind, so inbound edges
        // survive averted; the v1 hard prune is gone with the natural key.
        std::fs::write(
            &file,
            "# Design\n\nIntro.\n\n## Auth\n\nAuth overview.\n\n## Storage\n\nStorage overview.\n",
        )
        .unwrap();
        process_file(&ctx, &task).await.unwrap();
        let (refresh_gone,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.nodes WHERE folder_id=$1 AND name='Design > Auth > Refresh' AND resolved")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(refresh_gone, 0, "a removed heading leaves no resolved section");

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    #[tokio::test]
    async fn doc_duplicate_sibling_headings_are_distinct_sections() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // D5b review fix: two identical-text siblings under the same parent must be
        // DISTINCT section nodes — else the second's upsert collides onto the first
        // (same heading-path + parent_id) and silently clobbers it. The Nth (N>1)
        // occurrence gets a " #N" suffix that also flows to its children, so a child
        // of the second sibling doesn't collide with a child of the first.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo/docs")).unwrap();
        let file = root.join("repo/docs/faq.md");
        std::fs::write(&file,
            "# FAQ\n\n## Setup\n\nFirst setup.\n\n### Step\n\nA.\n\n## Setup\n\nSecond setup.\n\n### Step\n\nB.\n"
        ).unwrap();

        let ctx = make_ctx().await;
        let (rid, fid, repo_path) = seed_indexing_repo(&ctx, root, "d5b_dupe").await;
        let abs = file.to_string_lossy().to_string();
        let task = Task::for_file(TaskKind::ProcessFile, &repo_path, &abs);

        process_file(&ctx, &task).await.unwrap();

        // 5 distinct sections: FAQ, "FAQ > Setup", "FAQ > Setup > Step",
        // "FAQ > Setup #2", "FAQ > Setup #2 > Step".
        let names: Vec<String> = sqlx_core::query_as::query_as::<_, (String,)>(
            "SELECT name FROM sensei.nodes WHERE folder_id=$1 AND kind='section'::sensei.node_kind ORDER BY name")
            .bind(fid).fetch_all(ctx.pg().pool()).await.unwrap()
            .into_iter().map(|(n,)| n).collect();
        assert_eq!(
            names,
            vec![
                "FAQ".to_string(),
                "FAQ > Setup".to_string(),
                "FAQ > Setup #2".to_string(),
                "FAQ > Setup #2 > Step".to_string(),
                "FAQ > Setup > Step".to_string(),
            ],
            "duplicate siblings + their children are distinct nodes"
        );

        // Both Setup sections exist with their OWN preview (neither clobbered).
        let previews: Vec<Option<String>> = sqlx_core::query_as::query_as::<_, (Option<String>,)>(
            "SELECT props->>'preview' FROM sensei.nodes
              WHERE folder_id=$1 AND kind='section'::sensei.node_kind AND name IN ('FAQ > Setup','FAQ > Setup #2')
              ORDER BY name")
            .bind(fid).fetch_all(ctx.pg().pool()).await.unwrap()
            .into_iter().map(|(p,)| p).collect();
        assert!(
            previews[0].as_deref().unwrap_or("").contains("First setup"),
            "first Setup keeps its own content"
        );
        assert!(
            previews[1].as_deref().unwrap_or("").contains("Second setup"),
            "second Setup keeps its own content (not clobbered)"
        );

        // Idempotent: re-index yields the same 5, no growth.
        process_file(&ctx, &task).await.unwrap();
        let (cnt,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.nodes WHERE folder_id=$1 AND kind='section'::sensei.node_kind")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(cnt, 5, "re-index of duplicate-sibling doc is idempotent");

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    #[tokio::test]
    async fn doc_rationale_comment_emits_rationale_node() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // D5b: a NOTE/WHY/HACK/TODO/IMPORTANT marker in a doc becomes a `rationale`
        // node parented to the file, with the marker in props. Re-indexing the
        // unchanged doc is idempotent (no duplicate rationale).
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo/docs")).unwrap();
        let file = root.join("repo/docs/plan.md");
        std::fs::write(&file,
            "# Plan\n\nSome design text.\n\n<!-- TODO: wire the retry path -->\n\nMore text noting nothing.\n"
        ).unwrap();

        let ctx = make_ctx().await;
        let (rid, fid, repo_path) = seed_indexing_repo(&ctx, root, "d5b_rationale").await;
        let abs = file.to_string_lossy().to_string();
        let task = Task::for_file(TaskKind::ProcessFile, &repo_path, &abs);

        process_file(&ctx, &task).await.unwrap();

        // Exactly one rationale (the lowercase "noting" prose must NOT match).
        let rows: Vec<(String, Option<uuid::Uuid>, String)> = sqlx_core::query_as::query_as(
            "SELECT name, parent_id, props->>'marker' FROM sensei.nodes
              WHERE folder_id=$1 AND kind='rationale'::sensei.node_kind",
        )
        .bind(fid)
        .fetch_all(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(rows.len(), 1, "one rationale node (prose 'noting' does not match)");
        assert!(rows[0].0.starts_with("TODO"), "rationale text keeps the marker: {}", rows[0].0);
        assert_eq!(rows[0].2, "TODO", "marker stamped in props");

        // Parent is the doc/file node.
        let (pkind,): (String,) = sqlx_core::query_as::query_as(
            "SELECT p.kind::text FROM sensei.nodes r JOIN sensei.nodes p ON r.parent_id=p.id
              WHERE r.id=(SELECT id FROM sensei.nodes WHERE folder_id=$1 AND kind='rationale'::sensei.node_kind LIMIT 1)")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(pkind, "doc", "rationale is parented to the doc file node");

        // Idempotent re-index.
        process_file(&ctx, &task).await.unwrap();
        let (cnt2,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.nodes WHERE folder_id=$1 AND kind='rationale'::sensei.node_kind")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(cnt2, 1, "re-index does not duplicate the rationale");

        // Remove the marker → the rationale is pruned.
        std::fs::write(&file, "# Plan\n\nSome design text.\n").unwrap();
        process_file(&ctx, &task).await.unwrap();
        let (cnt3,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.nodes WHERE folder_id=$1 AND kind='rationale'::sensei.node_kind")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(cnt3, 0, "a removed rationale marker is pruned");

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    /// #29: a schema reference written before its target is described cannot
    /// be placed (no `schema_entities` row to point at) and was dropped. The
    /// inferred (ORM) batch writes Orders → Customers first; the stated (dbd)
    /// batch describing Customers lands later; the terminal barrier settles
    /// the pending reference. A reference to a never-described table is
    /// reported pending, never guessed into a row.
    #[tokio::test]
    async fn an_out_of_order_fk_resolves_at_the_terminal_barrier() {
        use sensei_model::model::code_graph::facts::{
            Naming, SchemaFact, SchemaKind, SchemaRef, SchemaSource,
        };

        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo")).unwrap();
        let (rid, fid, repo_path) = seed_indexing_repo(&ctx, root, "fk_resolver").await;

        let identity = |name: &str| {
            sensei_indexer::lang::sql::facts::object_identity("fk_resolver", "dbo", name)
                .expect("fixture identity")
        };
        let fact = |name: &str, refs: Vec<SchemaRef>| SchemaFact {
            fqn: identity(name),
            kind: SchemaKind::Table,
            db_schema: "dbo".into(),
            source: SchemaSource::Prisma,
            naming: Naming::Convention,
            note: None,
            note_md: None,
            module: None,
            columns: Vec::new(),
            indexes: Vec::new(),
            checks: Vec::new(),
            refs,
            enum_values: Vec::new(),
        };
        let fk = |column: &str, to: &str| SchemaRef {
            from_column: column.into(),
            to: identity(to),
            to_column: "Id".into(),
            on_delete: None,
        };
        let refs_of = |name: &str| {
            let pool = ctx.pg().pool().clone();
            let name = name.to_string();
            async move {
                let (n,): (i64,) = sqlx_core::query_as::query_as(
                    "SELECT count(*) FROM sensei.schema_refs sr \
                       JOIN sensei.nodes n ON n.id = sr.from_node_id \
                      WHERE n.folder_id = $1 AND n.name = $2",
                )
                .bind(fid)
                .bind(&name)
                .fetch_one(&pool)
                .await
                .unwrap();
                n
            }
        };
        let barrier = || {
            let ctx = &ctx;
            let repo_path = repo_path.clone();
            async move {
                let task = Task::new(TaskKind::DetectCommunities, &repo_path, "");
                crate::tasks::handlers::community::detect_communities(ctx, &task).await.unwrap();
            }
        };

        // The inferred batch lands first: Orders exists, Customers does not.
        let scope = crate::tasks::code_index::persist::BatchScope {
            source: SchemaSource::Prisma,
            package: "fk_resolver".into(),
        };
        let written = crate::tasks::code_index::persist::write_schema(
            ctx.pg(),
            &fid,
            &scope,
            &[fact("Orders", vec![fk("CustomerId", "Customers")])],
        )
        .await
        .unwrap();
        assert_eq!(written.unplaced_refs.len(), 1, "unplaced at write time");
        barrier().await;
        assert_eq!(refs_of("Orders").await, 0, "nothing to point at yet");

        // The stated batch describing Customers lands; the barrier settles it.
        let scope = crate::tasks::code_index::persist::BatchScope {
            source: SchemaSource::Dbd,
            package: "fk_resolver".into(),
        };
        crate::tasks::code_index::persist::write_schema(
            ctx.pg(),
            &fid,
            &scope,
            &[fact("Customers", Vec::new())],
        )
        .await
        .unwrap();
        barrier().await;
        assert_eq!(
            refs_of("Orders").await,
            1,
            "the barrier settled the out-of-order FK against the repo-scope store"
        );

        // A reference to a never-described table stays unplaced.
        let scope = crate::tasks::code_index::persist::BatchScope {
            source: SchemaSource::Prisma,
            package: "fk_resolver".into(),
        };
        crate::tasks::code_index::persist::write_schema(
            ctx.pg(),
            &fid,
            &scope,
            &[fact("Orphan", vec![fk("GhostId", "Missing")])],
        )
        .await
        .unwrap();
        barrier().await;
        assert_eq!(refs_of("Orphan").await, 0, "never guessed into a row");

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    #[tokio::test]
    async fn process_file_persists_is_exported_from_visibility() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // A `pub` symbol is exported; a private one is not. The parser computes
        // is_exported from the visibility modifier; process_file must PERSIST it
        // (via upsert_node_ex) — it was previously dropped, so every symbol read
        // back as is_exported=false (the "0 exports" call-flow bug).
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo/src")).unwrap();
        let file = root.join("repo/src/lib.rs");
        std::fs::write(&file, "pub fn exported_fn() {}\nfn private_fn() {}\n").unwrap();

        let ctx = make_ctx().await;
        let (rid, fid, repo_path) = seed_indexing_repo(&ctx, root, "isexp").await;
        let abs = file.to_string_lossy().to_string();
        processed(&ctx, &repo_path, &abs).await.unwrap();

        let exported = |name: &str| {
            let pool = ctx.pg().pool().clone();
            let name = name.to_string();
            async move {
                let (e,): (bool,) = sqlx_core::query_as::query_as(
                    "SELECT is_exported FROM sensei.nodes WHERE folder_id=$1 AND name=$2 AND kind='function'::sensei.node_kind")
                    .bind(fid).bind(&name).fetch_one(&pool).await.unwrap();
                e
            }
        };
        assert!(exported("exported_fn").await, "a pub fn is is_exported=true");
        assert!(!exported("private_fn").await, "a private fn is is_exported=false");

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    #[tokio::test]
    async fn process_file_reindex_reconciles_a_removed_out_edge() {
        // The version-rescan sweep deletes every `files` row; this test's own
        // must survive from the seed to its last assertion.
        // D3 per-file out-edge reconcile (end-to-end): a SURVIVING symbol whose
        // call is removed on re-edit drops its stale edge — the surviving node
        // isn't deleted, so the edge doesn't cascade; delete_edges_from_sources
        // clears the file's out-edges before re-inserting the current set.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo/src")).unwrap();
        let file = root.join("repo/src/lib.rs");
        std::fs::write(&file, "pub fn keep() { gone(); }\npub fn gone() {}\n").unwrap();

        let ctx = make_ctx().await;
        let (rid, fid, repo_path) = seed_indexing_repo(&ctx, root, "d3_edge").await;
        let abs = file.to_string_lossy().to_string();
        let task = Task::for_file(TaskKind::ProcessFile, &repo_path, &abs);

        process_file(&ctx, &task).await.unwrap();
        let (calls_before,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.edges WHERE folder_id=$1 AND kind='calls'::sensei.edge_kind")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(calls_before, 1, "keep→gone call edge is created on first index");

        // Re-edit: keep no longer calls gone (both fns stay at their lines).
        std::fs::write(&file, "pub fn keep() {}\npub fn gone() {}\n").unwrap();
        process_file(&ctx, &task).await.unwrap();

        let (calls_after,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.edges WHERE folder_id=$1 AND kind='calls'::sensei.edge_kind")
            .bind(fid).fetch_one(ctx.pg().pool()).await.unwrap();
        assert_eq!(
            calls_after, 0,
            "the removed call's stale edge is reconciled away (replace, not append)"
        );

        ctx.pg().remove_watch_root(&rid).await.ok();
    }

    #[tokio::test]
    async fn scan_state_list_and_delete_file_roundtrip() {
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo_path = tmp.path().to_string_lossy().to_string();
        let root_id =
            ctx.pg().add_watch_root(&repo_path, "ss", &serde_json::json!([])).await.unwrap();
        let fid = sensei_store::pg_store::test_support::seed_repo_folder(
            ctx.pg(),
            &root_id,
            "ss-repo",
            &repo_path,
        )
        .await
        .unwrap();

        ctx.pg()
            .upsert_scan_state(&sensei_store::pg_store::FileFingerprint {
                folder_id: &fid,
                file_path: "a.rs",
                mtime: 111,
                content_hash: "hashA",
            })
            .await
            .unwrap();
        ctx.pg()
            .upsert_scan_state(&sensei_store::pg_store::FileFingerprint {
                folder_id: &fid,
                file_path: "b.rs",
                mtime: 222,
                content_hash: "hashB",
            })
            .await
            .unwrap();
        let state = ctx.pg().list_scan_state(&fid).await.unwrap();
        assert_eq!(state.len(), 2, "two fingerprints recorded");

        ctx.pg().delete_scan_state_file(&fid, "a.rs").await.unwrap();
        let after = ctx.pg().list_scan_state(&fid).await.unwrap();
        assert_eq!(after.len(), 1);
        assert!(after.iter().all(|(p, _)| p != "a.rs"), "a.rs dropped, b.rs kept");
    }

    /// Every skip reason the indexer can record is a label the PG enum takes.
    /// A variant added in Rust without its `scan_skip_reason` value would fail
    /// the scan's insert at runtime, on the first file that met it (#178).
    #[tokio::test]
    async fn every_skip_reason_is_a_label_the_database_accepts() {
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo_path = tmp.path().to_string_lossy().to_string();
        let root_id =
            ctx.pg().add_watch_root(&repo_path, "reasons", &serde_json::json!([])).await.unwrap();
        let fid = sensei_store::pg_store::test_support::seed_repo_folder(
            ctx.pg(),
            &root_id,
            "reasons-repo",
            &repo_path,
        )
        .await
        .unwrap();
        for reason in sensei_model::classifiers::ScanSkipReason::ALL {
            let file = format!("{}.txt", reason.as_db());
            ctx.pg()
                .upsert_scan_state_skipped(
                    &sensei_store::pg_store::FileFingerprint {
                        folder_id: &fid,
                        file_path: &file,
                        mtime: 1,
                        content_hash: "h",
                    },
                    reason,
                )
                .await
                .unwrap_or_else(|e| panic!("{} is not a scan_skip_reason: {e}", reason.as_db()));
        }
    }

    /// A skipped file must be fingerprinted WITH its reason, and re-indexing it
    /// later must CLEAR that reason. Without the fingerprint, `plan_reindex`
    /// treats the file as changed on every pass and re-enqueues it forever; if
    /// the reason were left stale, a file the user fixed would keep reporting as
    /// unscannable.
    #[tokio::test]
    async fn scan_state_records_skip_reason_and_clears_it_on_reindex() {
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo_path = tmp.path().to_string_lossy().to_string();
        let root_id = ctx
            .pg()
            .add_watch_root(&repo_path, "skipreason", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = sensei_store::pg_store::test_support::seed_repo_folder(
            ctx.pg(),
            &root_id,
            "skipreason-repo",
            &repo_path,
        )
        .await
        .unwrap();

        // Skipped: fingerprint + reason recorded (exercises the ::enum cast).
        ctx.pg()
            .upsert_scan_state_skipped(
                &sensei_store::pg_store::FileFingerprint {
                    folder_id: &fid,
                    file_path: "docs/License.txt",
                    mtime: 111,
                    content_hash: "hashA",
                },
                sensei_model::classifiers::ScanSkipReason::InvalidUtf8,
            )
            .await
            .unwrap();

        let reason: Option<String> = sqlx_core::query_scalar::query_scalar(
            "SELECT skip_reason::text FROM sensei.files WHERE folder_id = $1 AND file_path = $2",
        )
        .bind(fid)
        .bind("docs/License.txt")
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(reason.as_deref(), Some("invalid_utf8"), "skip reason persisted");

        // The fingerprint itself must be visible to the change-detection gate —
        // that is what stops the re-enqueue loop.
        let state = ctx.pg().list_scan_state(&fid).await.unwrap();
        assert!(
            state.iter().any(|(p, _)| p == "docs/License.txt"),
            "a skipped file must still carry a fingerprint the mtime gate can match"
        );

        // User fixes the encoding → the file indexes normally → reason cleared.
        ctx.pg()
            .upsert_scan_state(&sensei_store::pg_store::FileFingerprint {
                folder_id: &fid,
                file_path: "docs/License.txt",
                mtime: 222,
                content_hash: "hashB",
            })
            .await
            .unwrap();
        let cleared: Option<String> = sqlx_core::query_scalar::query_scalar(
            "SELECT skip_reason::text FROM sensei.files WHERE folder_id = $1 AND file_path = $2",
        )
        .bind(fid)
        .bind("docs/License.txt")
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert_eq!(cleared, None, "re-indexing a fixed file must clear the stale skip reason");
    }

    #[tokio::test]
    async fn unresolve_edges_to_file_nulls_target_keeps_name() {
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo_path = tmp.path().to_string_lossy().to_string();
        let root_id =
            ctx.pg().add_watch_root(&repo_path, "ur", &serde_json::json!([])).await.unwrap();
        let fid = sensei_store::pg_store::test_support::seed_repo_folder(
            ctx.pg(),
            &root_id,
            "ur-repo",
            &repo_path,
        )
        .await
        .unwrap();

        // funcA lives in a.rs; funcB in b.rs calls it. A call starts UNRESOLVED
        // (target_name only); resolve_edge points it at funcA — the production
        // path that preserves target_name for later re-resolution (D1).
        let node_a = ctx
            .pg()
            .seed_node(&fid, "function", "funcA", "a.rs", None, None, None, None)
            .await
            .unwrap();
        let node_b = ctx
            .pg()
            .seed_node(&fid, "function", "funcB", "b.rs", None, None, None, None)
            .await
            .unwrap();
        let edge = ctx
            .pg()
            .insert_edge(
                &fid,
                &node_b,
                sensei_store::pg_store::EdgeTarget::Unresolved { name: Some("funcA"), file: None },
                "calls",
            )
            .await
            .unwrap();
        ctx.pg().resolve_edge(&edge, &node_a).await.unwrap();

        // Re-indexing a.rs un-resolves inbound edges instead of letting the
        // cascade delete them: target_id cleared, target_name preserved.
        let n = ctx.pg().unresolve_edges_to_file(&fid, "a.rs").await.unwrap();
        assert_eq!(n, 1, "the one inbound edge should be un-resolved");

        let edges = ctx.pg().get_edges_by_kind(&fid, "calls").await.unwrap();
        assert_eq!(edges.len(), 1);
        assert!(edges[0]["target_id"].is_null(), "target_id cleared");
        assert_eq!(
            edges[0]["target_name"].as_str(),
            Some("funcA"),
            "target_name preserved for re-resolution"
        );
    }

    #[tokio::test]
    async fn delete_file_succeeds() {
        let ctx = make_ctx().await;
        let folder_name = "test-repo";

        // Register a workspace
        {
            let root_id =
                ctx.pg().add_watch_root("/tmp/test", "test", &serde_json::json!([])).await.unwrap();
            sensei_store::pg_store::test_support::seed_repo_folder(
                ctx.pg(),
                &root_id,
                folder_name,
                "/tmp/test",
            )
            .await
            .unwrap();
        }

        let task = Task::new(TaskKind::DeleteFile, "/tmp/test", "/tmp/a.rs");
        let result = delete_file(&ctx, &task).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn delete_folder_removes_module_and_child_nodes() {
        let ctx = make_ctx().await;
        let folder_name = "test-repo";
        let repo_path = "/tmp/myrepo";

        // Register workspace
        {
            let root_id =
                ctx.pg().add_watch_root(repo_path, "test", &serde_json::json!([])).await.unwrap();
            sensei_store::pg_store::test_support::seed_repo_folder(
                ctx.pg(),
                &root_id,
                folder_name,
                repo_path,
            )
            .await
            .unwrap();
        }

        let task = Task::new(TaskKind::DeleteFolder, repo_path, "/tmp/myrepo/src");
        delete_folder(&ctx, &task).await.unwrap();
    }

    // FOUR TYPESCRIPT IMPORT TESTS STOOD HERE and went with the cutover:
    // `local_imports_resolve_to_the_target_module_at_emit`,
    // `an_import_before_its_target_creates_a_stub_then_enriches_it`,
    // `import_resolution_probes_every_candidate_before_creating_one` and
    // `an_external_import_mints_a_lib_node_and_a_local_one_still_stubs`.
    //
    // Each built a `.ts` package and asserted how V1'S import emission behaved —
    // its stub minting, its candidate probing, its lib/local split. `.ts` routes
    // to `sensei_indexer::lang` now, so they were asserting one producer's
    // behaviour against another's output.
    //
    // Each property is held in v2, and by a test that was checked to exist
    // before these were removed:
    //   - an import names its target  -> `indexer::acceptance::an_import_named_target_resolves` (A1, >=99.9%)
    //   - a target seen later still merges -> `indexer::resolve::indexing_the_corpus_in_either_order_produces_the_same_facts` (A6)
    //   - ours vs a library's         -> `indexer::acceptance::every_import_is_classified_as_ours_or_a_librarys` (R5)
    //
    // `process_file_ts_emits_fqn_nodes` stays, and is now the end-to-end proof
    // that a `.ts` file goes in and v2 nodes come out.
}
