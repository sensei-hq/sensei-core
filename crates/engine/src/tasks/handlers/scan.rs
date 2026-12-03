//! Scan phase: discover folders, classify, enqueue ProcessGitFolder.
//! Only emits activity events. Workspace + folder events come from ProcessGitFolder.

use super::super::executor::TaskContext;
use super::super::{Task, TaskKind};
use sensei_indexer::scan_logic::{self, under};
use sensei_model::model::events::*;
use std::path::Path;
use std::time::Instant;

// ── Scan Root ──────────────────────────────────────────────────────────────

pub async fn scan_root(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    let root = Path::new(&task.path);
    if !root.exists() {
        return Err(format!("Root path does not exist: {}", task.path));
    }

    let start = Instant::now();
    let emit = |evt: StateEvent| {
        let _ = ctx.event_tx.send(evt);
    };

    // Resolve the EFFECTIVE watch root. Watch roots stay top-level: if this scan
    // targets a path inside an existing watch root, index under that root instead
    // of registering a redundant sub-root (a change still resolves to its own
    // repo via repo_root_for_path). Only a path under no existing root becomes a
    // new watch root.
    let root_name = root.file_name().and_then(|n| n.to_str()).unwrap_or("root");
    let (root_id, watch_root_path) = match ctx
        .pg()
        .enclosing_watch_root(&task.path)
        .await
        .map_err(|e| format!("enclosing_watch_root: {e}"))?
    {
        Some((id, path)) => {
            if path != task.path {
                tracing::info!(scan = %task.path, watch_root = %path,
                    "scan is inside an existing watch root — reusing it, not registering a new root");
            }
            (id, path)
        }
        None => {
            let (id, absorbed) = ctx
                .pg()
                .add_watch_root_consolidated(&task.path, root_name, &serde_json::json!([]))
                .await
                .map_err(|e| format!("Failed to register watch root: {}", e))?;
            // Absorbed rows are gone from the database; their live watcher
            // registrations must go with them, or edits under a deleted row
            // keep resolving (the #216 class of staleness).
            for a in &absorbed {
                crate::watcher::root_watcher::unregister_root(&ctx.queue, &a.path);
            }
            (id, task.path.clone())
        }
    };

    // Per-root exclusions (`folders_to_watch.excluded` on the effective root,
    // relative entries resolved to absolute `root/entry` prefixes). Filter the
    // discovered set so excluded subtrees are never classified as workspaces; the
    // watcher gets the same list so it ignores changes there.
    let exclusions = ctx
        .pg()
        .root_exclusion_prefixes(&watch_root_path)
        .await
        .map_err(|e| format!("read exclusions for {watch_root_path}: {e}"))?;

    // 1. DISCOVER — one walk, from disk, exclusions applied as it descends.
    //    A repository is a directory holding a `.git`, which is a DIRECTORY for
    //    a clone and a FILE for a submodule or linked worktree. There is no
    //    second kind: the `standalone` quasi-repo (a manifest-bearing directory
    //    with no `.git`) was retired, because "looks like a workspace" is a guess
    //    and a `.git` is a fact.
    // OFF THE ASYNC WORKER — see `repo_scan::process_git_folder`. A hung mount
    // inside a synchronous walk holds a tokio worker that no timeout can reach.
    let walk_root = root.to_path_buf();
    let walk_exclusions = exclusions.clone();
    let discovered = tokio::task::spawn_blocking(move || {
        sensei_indexer::repo::discover(&walk_root, &walk_exclusions)
    })
    .await
    .map_err(|e| format!("root discovery walk panicked: {e}"))?
    .map_err(|e| format!("discover {}: {e}", task.path))?;

    // An unreadable subtree is coverage this scan did NOT have. It is reported
    // rather than swallowed because "holds no repositories" and "could not be
    // opened" are opposite facts that look identical in the result — and on
    // macOS the second is routine (a TCC-protected directory returns
    // `Operation not permitted` and reads as EMPTY).
    for u in &discovered.unreadable {
        tracing::warn!(path = ?u.path, reason = %u.reason, "scan_root: directory unreadable");
    }

    // 1b. NARROW — an event batch only concerns the repositories that OWN a
    //     changed path. The walk above still runs (it is `.git`-only and
    //     pruned, and it is how a repository created since the last scan is
    //     found at all); what narrows is the fan-out, which is the expensive
    //     half. A full scan keeps everything.
    let repos = repos_in_scope(discovered.repos.clone(), &task.scope);

    for r in &repos {
        emit(StateEvent::activity(ActivityEvent::new(
            ActivityLevel::Discover,
            &format!("{} · git folder", r.display()),
            start.elapsed().as_secs_f64(),
        )));
    }

    // 2. Register each repository and enqueue its scan.
    for path in &repos {
        let path_str = path.to_string_lossy();
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        match ctx.pg().upsert_repo_kind(&root_id, "git", &name, &path_str).await {
            Ok(fid) => {
                // Capture the remotes so a future rename can be auto-detected by
                // shared remote (reconcile_roots → find_live_root_by_remote).
                // Written only when some were READ, so a transient `git` failure
                // never clobbers a captured set with an empty one.
                let owned = path_str.to_string();
                let remotes = tokio::task::spawn_blocking(move || {
                    sensei_model::git::read_git_remotes(&owned)
                })
                .await
                .unwrap_or_default();
                if !remotes.is_empty()
                    && let Err(e) = ctx
                        .pg()
                        .update_folder_remotes(&fid, &serde_json::Value::Array(remotes))
                        .await
                {
                    tracing::warn!(error = %e, folder_id = %fid, "scan_root: update_folder_remotes failed");
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, path = %path_str, "scan_root: upsert_repo_kind failed")
            }
        }
        // Single-writer (D6e/W5): skip if this folder is already being scanned,
        // so a concurrent ScanRoot can't fan out a second scan for it.
        let _ = ctx
            .queue
            .enqueue_unique(
                Task::for_folder(TaskKind::ProcessGitFolder, &path_str)
                    // FORCE IS SCOPED TO THE PATH ASKED FOR, not to the walk.
                    // Discovery widens to the enclosing WATCH ROOT — a scan of
                    // one repo under `~/Developer` walks all 129 repos under it
                    // — which is right for discovery and catastrophic for force:
                    // `--force <one repo>` would re-parse every repository on
                    // the machine. The flag therefore rides only the repos at or
                    // under the requested path.
                    .forced(task.force && under(&path_str, &task.path))
                    .live(task.live)
                    .with_parent(task.id)
                    // Each repository gets the slice of the batch that lies
                    // under it — and, with it, whether its own file walk may
                    // read absence as deletion.
                    .with_scope(task.scope.under(path)),
            )
            .await;
    }

    // 4.5 Reconcile: self-heal the index the scan can't fix additively.
    //     First re-absorb any `standalone` root mis-scoped inside a git repo
    //     (Bug 3) — it becomes a `kind=folder` of the repo's workspace, so a
    //     later `reconcile_roots` no longer sees it as a stale root. Then prune
    //     roots the scan no longer discovers (a root that lost its `.git`, was
    //     emptied, or moved lingers forever as a phantom workspace otherwise).
    let reabsorbed = ctx.pg().heal_nested_standalone_roots().await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "scan_root: heal_nested_standalone_roots failed");
        0
    });
    // Removals are only derivable from an EXHAUSTIVE walk. A scan that hit an
    // unreadable directory did not see everything, so it must not conclude that
    // the repositories it missed were deleted — a removal cascades nodes, edges
    // and files.
    let live: std::collections::HashSet<std::path::PathBuf> =
        discovered.repos.iter().cloned().collect();
    // REMOVALS ARE ONLY DERIVABLE FROM AN EXHAUSTIVE, COMPLETE WALK.
    //
    // Two ways this scan may have seen less than everything, and both are fatal
    // to the inference:
    //   * an EVENT scope looked at a shortlist, so every repository not on it
    //     is unvisited rather than gone;
    //   * an unreadable directory (a macOS TCC-protected folder returns
    //     `Operation not permitted` and reads as EMPTY) hides whatever is under
    //     it.
    // Either way `live` is a subset of what exists, and `reconcile_roots` would
    // read the difference as deleted — cascading nodes, edges and files for
    // repositories that are simply still there.
    let exhaustive = task.scope.is_exhaustive() && discovered.is_complete();
    let ReconcileRootsOutcome { removed, marked, remapped, archived } = if exhaustive {
        reconcile_roots(ctx.pg(), &root_id, &live).await
    } else {
        tracing::info!(
            scope_exhaustive = task.scope.is_exhaustive(),
            walk_complete = discovered.is_complete(),
            unreadable = discovered.unreadable.len(),
            "scan_root: skipping root reconcile — this scan did not see everything"
        );
        ReconcileRootsOutcome::default()
    };
    // Populate the canonical `sensei.repositories` registry + `folders.repository_id`
    // from the git roots' captured remotes (the repo-grain metric grain, D10). Runs
    // after the upsert loop stamped remote_urls. Best-effort — a failure is logged,
    // never fatal to the scan.
    let repos_assigned = ctx.pg().assign_repositories(&root_id).await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "scan_root: assign_repositories failed");
        0
    });
    // A SYMLINKED checkout adopts the repository of the directory it points at.
    //
    // `assign_repositories` keys on a git remote, and the symlinked twin of a
    // checkout has no `.git` of its own — it is classified `standalone`, so it
    // was skipped and left `repository_id = NULL`. Measured:
    // `~/Developer/sensei-hq/gateway` symlinks to `~/Developer/gateway`, one
    // inode tree indexed under two paths, sharing 4,543 fqns — the largest
    // duplicate pair in the graph and the whole rust duplicate population.
    //
    // Canonicalisation happens HERE because it touches the filesystem; the
    // grouping decision is pure and lives in `scan_logic`. Best-effort, like the
    // assignment above: a symlink we cannot resolve is simply not grouped.
    let symlinks_linked = match ctx.pg().folder_identities_for_root(&root_id).await {
        Ok(rows) => {
            let identities: Vec<sensei_indexer::scan_logic::FolderPathIdentity> = rows
                .into_iter()
                .map(|(id, abs_path, repository_id)| {
                    let real_path = std::fs::canonicalize(&abs_path)
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_else(|_| abs_path.clone());
                    sensei_indexer::scan_logic::FolderPathIdentity {
                        id,
                        abs_path,
                        real_path,
                        repository_id,
                    }
                })
                .collect();
            let links = sensei_indexer::scan_logic::symlink_repository_links(&identities);
            ctx.pg().link_folders_to_repositories(&links).await.unwrap_or_else(|e| {
                tracing::warn!(error = %e, "scan_root: link_folders_to_repositories failed");
                0
            })
        }
        Err(e) => {
            tracing::warn!(error = %e, "scan_root: folder_identities_for_root failed");
            0
        }
    };
    // Then prune ghost folder subtrees whose directory was deleted/moved on disk
    // (e.g. a renamed sub-crate). `reconcile_roots` only prunes workspace ROOTS and
    // `prune_vanished` only reconciles files *within* an indexed folder, so nothing
    // else removes a non-root `kind='folder'` row whose dir vanished — it lingers
    // dragging its whole subtree of nodes/edges/files.
    let ghosts = prune_vanished_folders(ctx.pg(), &root_id).await;
    // Enforce one-node-one-owner: prune any code node a structural (folder-kind)
    // subfolder still holds a duplicate of under the workspace's canonical root
    // owner. Twin-guarded (never removes a uniquely-held symbol); self-heals the
    // pre-fix #101 double-index residue and blocks future accumulation.
    let deduped = ctx.pg().dedup_structural_folder_nodes(&root_id).await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "scan_root: dedup_structural_folder_nodes failed");
        0
    });
    // MUST FOLLOW THE DEDUP. The dedup CREATES orphan stubs: deleting a
    // structural duplicate cascades its edges away, and an edge pointing at a
    // stub is precisely what made that stub ineligible for collection. The
    // per-folder pass already ran at the community terminal barrier by this
    // point, so nothing collected the rows the dedup had just orphaned —
    // measured 9,863 stubs matching the GC predicate exactly and surviving
    // anyway, every one of them in a `kind='folder'` folder.
    //
    // Fail-OPEN like the per-folder pass: reclaiming garbage is housekeeping and
    // must not fail a scan that indexed correctly. The rows wait for next pass.
    //
    // The same pass also collects the mislabelled containment rows the retired
    // `parent_refs` emit wrote under `extends` (7,916 in the live graph, all
    // unresolved). Both are housekeeping over the same folder set, so they
    // share the one `folder_ids_for_root` read.
    let (stubs_collected, bogus_extends) = match ctx.pg().folder_ids_for_root(&root_id).await {
        Ok(ids) => {
            let stubs = ctx.pg().prune_orphan_stubs_scoped(&ids).await.unwrap_or_else(|e| {
                tracing::warn!(error = %e, "scan_root: prune_orphan_stubs_scoped failed");
                0
            });
            let bogus =
                ctx.pg().prune_mislabelled_containment_extends(&ids).await.unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "scan_root: prune_mislabelled_extends failed");
                    0
                });
            // Lib nodes are GC-exempt from the stub pass above, so without this
            // one a minted lib node is permanent. It runs on every reconcile so
            // externals-as-lib_symbol is reversible by rescanning rather than by
            // hand-written SQL.
            let libs =
                ctx.pg().prune_unreferenced_lib_nodes_scoped(&ids).await.unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "scan_root: prune_unreferenced_lib_nodes failed");
                    0
                });
            if libs > 0 {
                tracing::info!("scan_root reconcile: collected {libs} unreferenced lib node(s)");
            }
            // A repository whose code is all tests is a Quality repository (#269),
            // only where no role was chosen.
            match ctx.pg().assign_quality_roles(&ids).await {
                Ok(n) if n > 0 => tracing::info!(
                    "scan_root reconcile: tagged {n} test-only repositor(ies) quality"
                ),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "scan_root: assign_quality_roles failed"),
            }
            (stubs, bogus)
        }
        Err(e) => {
            tracing::warn!(error = %e, "scan_root: folder_ids_for_root failed — stub GC skipped");
            (0, 0)
        }
    };
    if bogus_extends > 0 {
        tracing::info!(
            "scan_root reconcile: removed {bogus_extends} mislabelled containment `extends` edge(s)"
        );
    }
    if stubs_collected > 0 {
        tracing::info!(
            "scan_root reconcile: collected {stubs_collected} stub(s) the dedup orphaned"
        );
    }
    let orphaned = ctx.pg().mark_orphaned_workspaces().await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "scan_root: mark_orphaned_workspaces failed");
        0
    });
    // Delete the provably-empty phantom workspaces (no folder / session / artifact)
    // — pre-#101 residue that would otherwise inflate the workspace count.
    // Keyless repositories no folder references can never be reached again
    // (#271); dropping them first lets the workspace prune below see what they
    // left empty. Fail-open like the other housekeeping here.
    let orphan_repositories =
        ctx.pg().prune_orphan_keyless_repositories(60).await.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "scan_root: prune_orphan_keyless_repositories failed");
            0
        });
    if orphan_repositories > 0 {
        tracing::info!(
            "scan_root reconcile: removed {orphan_repositories} orphan keyless repositor(ies)"
        );
    }
    let pruned_workspaces = ctx.pg().prune_empty_workspaces(60).await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "scan_root: prune_empty_workspaces failed");
        0
    });
    // Tag files with the framework kinds of the symbols they contain
    // (hook/component) and their role by path (route/middleware), so
    // `get_patterns` / `get_file_tags` return real files.
    let tagged = ctx.pg().tag_files_by_framework_kind(&root_id).await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "scan_root: tag_files_by_framework_kind failed");
        0
    });
    if tagged > 0 {
        tracing::info!("scan_root reconcile: framework-tagged {tagged} file(s)");
    }
    if reabsorbed > 0 {
        tracing::info!(
            "scan_root reconcile: re-absorbed {reabsorbed} nested standalone root(s) into their enclosing repo's workspace"
        );
    }
    if removed > 0
        || marked > 0
        || remapped > 0
        || archived > 0
        || ghosts > 0
        || deduped > 0
        || stubs_collected > 0
        || pruned_workspaces > 0
        || repos_assigned > 0
        || symlinks_linked > 0
    {
        emit(StateEvent::activity(ActivityEvent::new(
            ActivityLevel::Info,
            &format!(
                "reconcile · {removed} stale roots removed · {remapped} moved roots remapped · {archived} vanished roots archived · {ghosts} ghost folders pruned · {deduped} duplicate nodes deduped · {stubs_collected} orphaned stubs collected · {pruned_workspaces} empty workspaces purged · {repos_assigned} folders linked to repositories · {symlinks_linked} symlinked checkouts grouped · {marked} flagged stale · {orphaned} workspaces re-tagged"
            ),
            start.elapsed().as_secs_f64(),
        )));
        tracing::info!(
            "scan_root reconcile: removed={removed} remapped={remapped} archived={archived} ghost_folders={ghosts} deduped_nodes={deduped} stubs_collected={stubs_collected} empty_workspaces_purged={pruned_workspaces} repos_assigned={repos_assigned} symlinks_linked={symlinks_linked} marked={marked} orphaned_retagged={orphaned}"
        );
    }

    // 5. Register watcher
    {
        let watcher = crate::watcher::root_watcher::RootWatcher::instance(ctx.queue.clone());
        match watcher.lock() {
            Ok(mut w) => w.register(std::path::PathBuf::from(&task.path), exclusions.clone()),
            Err(e) => {
                tracing::warn!(error = %e, path = %task.path, "scan_root: RootWatcher lock poisoned, watch root not registered")
            }
        }
    }

    // 6. Summary activity
    let found = discovered.repos.len();

    emit(StateEvent::activity(ActivityEvent::new(
        ActivityLevel::Info,
        &format!("{found} git repositories discovered"),
        start.elapsed().as_secs_f64(),
    )));

    tracing::info!("scan_root: {found} git repositories in {}", task.path);
    Ok(found as u32)
}

/// Prune workspace roots the scan no longer discovers, healing the index after a
/// repo loses its `.git`, is emptied, or is moved. Diffs the DB's recorded roots
/// (`kind` git/standalone/subtree) under this watch root against the freshly
/// discovered `live` set and applies [`scan_logic::classify_stale_root`]:
/// provably-dead roots are deleted (cascading nodes + subtree); ambiguous ones
/// (real content, no live owner) are tagged `stale` for the user to triage.
/// Returns `(removed, marked)`.
/// Tally of what [`reconcile_roots`] did this pass. `remapped` + `archived` are the
/// deletion-avoidance outcomes (a renamed root re-pointed / a history-bearing root
/// retained) that would previously have been silent hard-deletes.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReconcileRootsOutcome {
    pub removed: u32,
    pub marked: u32,
    pub remapped: u32,
    pub archived: u32,
}

/// Extract the `url` strings from a folder's `remote_urls` JSON (`[{name,url}]`).
fn remote_urls_of(v: &serde_json::Value) -> Vec<String> {
    v.get("remote_urls")
        .and_then(|r| r.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|e| e.get("url").and_then(|u| u.as_str()).map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

async fn reconcile_roots(
    pg: &sensei_store::pg_store::PgStore,
    root_id: &uuid::Uuid,
    live: &std::collections::HashSet<std::path::PathBuf>,
) -> ReconcileRootsOutcome {
    use scan_logic::{StaleAction, StaleDisposition};
    let recorded = pg.list_folders_by_root(root_id).await.unwrap_or_else(|e| { tracing::warn!(error = %e, root_id = %root_id, "reconcile_roots: list_folders_by_root failed, skipping reconcile"); Vec::new() });
    // Live root paths as strings — the candidate set a renamed root can remap onto.
    let live_abs: Vec<String> = live.iter().filter_map(|p| p.to_str().map(String::from)).collect();
    let mut out = ReconcileRootsOutcome::default();
    for r in &recorded {
        // Only workspace roots are reconciled here; kind=folder rows are owned by
        // their root and re-materialised when it is processed.
        if !matches!(r["kind"].as_str().unwrap_or(""), "git" | "standalone" | "subtree") {
            continue;
        }
        // An already-archived root is deliberately retained (its dir is gone but its
        // history is kept) — never re-delete or re-touch it.
        if r["status"].as_str() == Some("archived") {
            continue;
        }
        let abs = r["abs_path"].as_str().unwrap_or("");
        if abs.is_empty() {
            continue;
        }
        let p = std::path::PathBuf::from(abs);
        if live.contains(&p) {
            continue; // re-discovered this scan
        }
        let Some(id) = sensei_model::util::json_uuid(&r["id"]) else { continue };
        let exists = p.exists();
        let has_content = exists && scan_logic::dir_has_indexable_content(&p);
        let base = scan_logic::classify_stale_root(&p, live, exists, has_content);

        // Only a Remove candidate (path gone) is eligible for remap/archive; resolve
        // the two impure signals lazily. On a lookup ERROR, fail safe — skip the row
        // (keep it this pass) rather than fall through to a delete on uncertainty.
        let (remote_match, has_history) = if base == StaleAction::Remove {
            let remotes = remote_urls_of(r);
            let remote_match = match pg.find_live_root_by_remote(&remotes, &live_abs).await {
                Ok(m) => m,
                Err(e) => {
                    tracing::warn!(error = %e, path = %abs, "reconcile: find_live_root_by_remote failed, keeping root this pass");
                    continue;
                }
            };
            let has_history = if remote_match.is_none() {
                match pg.folder_has_sessions(&id).await {
                    Ok(h) => h,
                    Err(e) => {
                        tracing::warn!(error = %e, path = %abs, "reconcile: folder_has_sessions failed, keeping root this pass");
                        continue;
                    }
                }
            } else {
                false
            };
            (remote_match, has_history)
        } else {
            (None, false)
        };

        match scan_logic::decide_stale_root(base, remote_match, has_history) {
            StaleDisposition::Keep => {}
            StaleDisposition::Remap(to) => match pg.remap_folder(&id, abs, &to).await {
                Ok(_) => {
                    out.remapped += 1;
                    tracing::info!(
                        "reconcile: remapped moved root {abs} → {to} (git remote match)"
                    );
                }
                Err(e) => tracing::warn!(error = %e, path = %abs, "reconcile: remap_folder failed"),
            },
            StaleDisposition::Archive => match pg.archive_folder(&id).await {
                Ok(_) => {
                    out.archived += 1;
                    tracing::info!("reconcile: archived vanished history-bearing root {abs}");
                }
                Err(e) => {
                    tracing::warn!(error = %e, path = %abs, "reconcile: archive_folder failed")
                }
            },
            StaleDisposition::Remove => match pg.delete_folder_tree(&id).await {
                Ok(_) => {
                    out.removed += 1;
                    tracing::info!("reconcile: removed stale root {abs}");
                }
                Err(e) => {
                    tracing::warn!(error = %e, path = %abs, "reconcile: delete_folder_tree failed")
                }
            },
            StaleDisposition::MarkStale => match pg.tag_folder(&id, "stale").await {
                Ok(_) => {
                    out.marked += 1;
                    tracing::info!("reconcile: flagged stale root {abs}");
                }
                Err(e) => {
                    tracing::warn!(error = %e, path = %abs, "reconcile: tag_folder stale failed")
                }
            },
        }
    }
    out
}

/// Prune ghost folder subtrees the scan can never re-materialise: a non-root
/// `kind='folder'` row whose DIRECTORY was deleted or moved on disk (e.g.
/// `crates/hive-mind` renamed to `crates/dojo-mind`). The scanner never descends
/// into a directory that is gone, [`prune_vanished`] only reconciles FILE nodes
/// *within* one indexed folder, and [`reconcile_roots`] only prunes workspace
/// ROOTS — so nothing else ever removes such a row, and it lingers dragging its
/// whole subtree of nodes/edges/files (137 orphan nodes in the live sensei
/// index). Each ghost folder row is deleted via [`sensei_store::pg_store::PgStore::delete_folder_tree`],
/// cascading its nodes, edges, files and descendant folder rows.
///
/// SAFETY: a subfolder is pruned only when its enclosing workspace ROOT (kind
/// git/standalone/subtree) is confirmed PRESENT on disk. A root whose own
/// directory is absent (unmounted drive, moved repo) is skipped entirely so a
/// temporarily-missing volume never nukes a live index — [`reconcile_roots`] owns
/// absent roots. A folder whose existence check *errors* (permission/symlink) is
/// treated as present and kept (never delete on uncertainty). Root folders are
/// never pruned here. Non-fatal — every DB error is logged and skipped.
/// Idempotent. Returns the number of ghost folder rows pruned.
///
/// Orchestration only: it delegates detection to [`detect_vanished_folders`] and
/// deletion to [`apply_folder_prune`], so the read-only index integrity audit can
/// reuse the exact same ghost-folder detection without mutating anything.
async fn prune_vanished_folders(pg: &sensei_store::pg_store::PgStore, root_id: &uuid::Uuid) -> u64 {
    apply_folder_prune(pg, &detect_vanished_folders(pg, root_id).await).await
}

/// Detect (WITHOUT mutating) the ghost folder subtrees under one watch root: a
/// non-root `kind='folder'` row whose directory is *confirmed* gone on disk, and
/// which sits under a confirmed-PRESENT workspace root (the unmounted-volume guard —
/// see [`prune_vanished_folders`]). Returns `(folder_id, abs_path)` per ghost.
///
/// This is the detection half shared by [`prune_vanished_folders`] (which deletes
/// what this finds) and [`crate::tasks::index_audit`] (which reports it read-only
/// in `sensei index doctor`, and repairs via [`apply_folder_prune`]). Keeping one
/// detector means both paths agree on exactly what a "ghost folder" is.
pub async fn detect_vanished_folders(
    pg: &sensei_store::pg_store::PgStore,
    root_id: &uuid::Uuid,
) -> Vec<(uuid::Uuid, String)> {
    let recorded = pg.list_folders_by_root(root_id).await.unwrap_or_else(|e| { tracing::warn!(error = %e, root_id = %root_id, "detect_vanished_folders: list_folders_by_root failed, skipping"); Vec::new() });

    // Present workspace roots — a subfolder is eligible only when the root it lives
    // under is confirmed on disk (guards against an unmounted volume / moved repo).
    let present_roots: Vec<String> = recorded
        .iter()
        .filter(|r| matches!(r["kind"].as_str().unwrap_or(""), "git" | "standalone" | "subtree"))
        .filter_map(|r| r["abs_path"].as_str().map(String::from))
        .filter(|abs| dir_present(std::path::Path::new(abs)))
        .collect();
    if present_roots.is_empty() {
        return Vec::new(); // no confirmed-present root under this watch root — nothing eligible
    }

    let mut ghosts = Vec::new();
    for r in &recorded {
        // Only structural subfolders (`folder` + the monorepo-member `workspace_member`,
        // D5a); workspace ROOTS (git/standalone/subtree) are owned by reconcile_roots.
        if !matches!(r["kind"].as_str(), Some("folder") | Some("module")) {
            continue;
        }
        let Some(abs) = r["abs_path"].as_str() else { continue };
        // Must sit under a confirmed-present workspace root (exact-prefix + '/',
        // mirroring heal_nested_standalone_roots' starts_with).
        if !present_roots.iter().any(|root| abs.starts_with(&format!("{root}/"))) {
            continue; // enclosing root absent/unknown → leave the subtree intact
        }
        // Keep unless the directory is *confirmed* gone (errored check → present).
        if dir_present(std::path::Path::new(abs)) {
            continue;
        }
        let Some(id) = sensei_model::util::json_uuid(&r["id"]) else { continue };
        ghosts.push((id, abs.to_string()));
    }
    ghosts
}

/// Delete each detected ghost folder subtree via
/// [`sensei_store::pg_store::PgStore::delete_folder_tree`], cascading its nodes,
/// edges, files and descendant folder rows. Non-fatal — a failed delete is
/// logged and skipped. Idempotent. Returns the number pruned. The apply half of
/// [`detect_vanished_folders`], shared by the scan reconcile and the audit.
pub async fn apply_folder_prune(
    pg: &sensei_store::pg_store::PgStore,
    ghosts: &[(uuid::Uuid, String)],
) -> u64 {
    let mut pruned = 0u64;
    for (id, abs) in ghosts {
        match pg.delete_folder_tree(id).await {
            Ok(()) => {
                pruned += 1;
                tracing::info!(
                    "prune_vanished_folders: pruned ghost folder subtree {abs} (dir gone)"
                );
            }
            Err(e) => {
                tracing::warn!(error = %e, path = %abs, "prune_vanished_folders: delete_folder_tree failed")
            }
        }
    }
    pruned
}

/// True unless the path is *confirmed* absent (`try_exists() == Ok(false)`). An
/// errored check (permission, symlink loop) is treated as present so reconcile
/// never deletes a live index on uncertainty (fail-safe). Works for both files
/// and directories — the index audit reuses it to test a node's file existence.
pub fn dir_present(p: &std::path::Path) -> bool {
    !matches!(p.try_exists(), Ok(false))
}

/// The repositories a scan scope concerns: all of them for a full walk; for an
/// event batch, those owning a path it CHANGED OR DELETED. A deletion is the
/// one event that names a path no longer on disk, and narrowing by changed paths
/// alone dropped a deletion-only batch on the floor (#225).
pub fn repos_in_scope(
    repos: Vec<std::path::PathBuf>,
    scope: &crate::tasks::Scope,
) -> Vec<std::path::PathBuf> {
    match scope {
        crate::tasks::Scope::Full => repos,
        crate::tasks::Scope::Events { changed, deleted } => {
            let touched: Vec<std::path::PathBuf> = changed.iter().chain(deleted).cloned().collect();
            sensei_indexer::repo::narrow(repos, &touched)
        }
    }
}

/// Prune indexed nodes whose file no longer exists on disk (Bug 2 safety net).
/// Compares the folder's indexed file paths — every path with nodes (`sensei.nodes`,
/// module nodes excluded) AND every `sensei.files` row, so a file that parsed to
/// no symbols is pruned too (#225: its row otherwise outlived the file and rode
/// in the graph manifest) — against `live_paths`, the repo-relative paths
/// present on disk now, and drops any indexed path not in the live set. This catches
/// orphans the incremental `files` diff and the fs-watcher missed (e.g. a
/// moved sub-crate whose files vanished but whose struct nodes lingered). For
/// each vanished file it un-resolves inbound edges (preserving `target_name` for
/// re-resolution), deletes the nodes (cascading their edges) and clears the
/// scan-state row. Non-fatal — every DB error is logged and skipped. Returns the
/// number of files pruned.
pub async fn prune_vanished(
    pg: &sensei_store::pg_store::PgStore,
    folder_id: &uuid::Uuid,
    live_paths: &std::collections::HashSet<String>,
) -> u64 {
    // A failed read prunes nothing on its account (fail-safe), and says so.
    let with_nodes = pg.list_indexed_files(folder_id).await.unwrap_or_else(|e| {
        tracing::warn!(folder_id = %folder_id, error = %e, "prune_vanished: list_indexed_files failed");
        Vec::new()
    });
    let with_rows = pg.list_scan_state(folder_id).await.unwrap_or_else(|e| {
        tracing::warn!(folder_id = %folder_id, error = %e, "prune_vanished: list_scan_state failed");
        Vec::new()
    });
    let indexed: std::collections::BTreeSet<String> =
        with_nodes.into_iter().chain(with_rows.into_iter().map(|(path, _)| path)).collect();
    let mut pruned = 0u64;
    for path in indexed {
        if live_paths.contains(&path) {
            continue;
        }
        if let Err(e) = pg.unresolve_edges_to_file(folder_id, &path).await {
            tracing::warn!(folder_id = %folder_id, file = %path, error = %e, "prune_vanished: unresolve_edges_to_file failed");
        }
        if let Err(e) = pg.delete_nodes_by_file(folder_id, &path).await {
            tracing::warn!(folder_id = %folder_id, file = %path, error = %e, "prune_vanished: delete_nodes_by_file failed");
            continue;
        }
        if let Err(e) = pg.delete_scan_state_file(folder_id, &path).await {
            tracing::warn!(folder_id = %folder_id, file = %path, error = %e, "prune_vanished: delete_scan_state_file failed");
        }
        pruned += 1;
    }
    pruned
}

// ── Branch Switch ─────────────────────────────────────────────────────────

pub async fn branch_switch(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    let new_branch = task.branch.as_deref().ok_or("branch_switch requires branch field")?;

    let folder = ctx.pg().get_repo_by_path(&task.folder_path).await
        .unwrap_or_else(|e| { tracing::warn!(error = %e, path = %task.folder_path, "branch_switch: get_repo_by_path failed"); None });
    let folder_name =
        folder.as_ref().and_then(|f| f["name"].as_str()).unwrap_or_else(|| task.folder_name());

    // No wipe. A branch switch is just an incremental re-index: git rewrites
    // exactly the files that differ between the two branches (updating their
    // mtime), so process_git_folder's `files` diff re-indexes only those —
    // unchanged files keep their nodes + embeddings, and files that exist on the
    // old branch but not the new one are dropped as "removed". process_git_folder
    // records the new branch (from the task) in props.branch.
    let git_task = Task::new(TaskKind::ProcessGitFolder, &task.folder_path, &task.path)
        .forced(task.force)
        .with_parent(task.id)
        .with_branch(new_branch);
    // NOTE: branch_switch deliberately uses plain `enqueue`, NOT the single-writer
    // `enqueue_unique`. The dedup identity (kind, folder_path, path) omits the
    // branch, so guarding here could silently drop a branch switch that races an
    // in-flight plain scan — leaving props.branch stale. Proper single-writer +
    // branch handling for branch_switch is a tracked follow-up (docs/backlog.md).
    ctx.queue.enqueue(git_task).await;

    tracing::info!("branch_switch: {} → {} (incremental)", folder_name, new_branch);
    Ok(0)
}

fn _detect_current_branch(repo_path: &str) -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(repo_path)
        .output()
        .ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::executor::TaskContext;
    use super::*;
    use crate::tasks::Task;
    use crate::tasks::queue::TaskQueue;
    use sensei_store::pg_store::graph_seed::SeedGraph;
    use std::sync::Arc;

    async fn make_ctx() -> Arc<TaskContext> {
        let queue = Arc::new(TaskQueue::new());
        let gateway = crate::gateway_setup::init::init_gateway_test().await;
        let (event_tx, _) = tokio::sync::broadcast::channel(256);
        Arc::new(TaskContext {
            queue,
            store: sensei_store::pg_store::PgStore::connect_test().await.unwrap(),
            gateway,
            event_tx,
            trackers: Default::default(),
            _graph_path: None,
            logger: sensei_logger::Logger::noop(),
            notifier: std::sync::Arc::new(crate::notifications::NoopNotifier),
        })
    }

    async fn make_ctx_with_events()
    -> (Arc<TaskContext>, tokio::sync::broadcast::Receiver<StateEvent>) {
        let queue = Arc::new(TaskQueue::new());
        let gateway = crate::gateway_setup::init::init_gateway_test().await;
        let (event_tx, event_rx) = tokio::sync::broadcast::channel(256);
        let ctx = Arc::new(TaskContext {
            queue,
            store: sensei_store::pg_store::PgStore::connect_test().await.unwrap(),
            gateway,
            event_tx,
            trackers: Default::default(),
            _graph_path: None,
            logger: sensei_logger::Logger::noop(),
            notifier: std::sync::Arc::new(crate::notifications::NoopNotifier),
        });
        (ctx, event_rx)
    }

    /// **`--force` REACHES ONLY THE PATH ASKED FOR.**
    ///
    /// Discovery deliberately widens: a scan of one repository inside an
    /// existing watch root walks from that ROOT, so a redundant sub-root is not
    /// registered. Measured on this machine, `~/Developer` is a watch root with
    /// 129 git repositories under it — so a force flag that rode the walk would
    /// turn `sensei scan --force <one repo>` into a re-parse of every
    /// repository on the disk.
    ///
    /// The boundary is a SEGMENT, not a prefix: `/a/sensei-old` starts with
    /// `/a/sensei` and is a different repository.
    ///
    /// Mutation that must break this test: use `starts_with(requested)` without
    /// the trailing separator, or drop the `under()` guard entirely.
    #[test]
    fn force_is_scoped_to_the_requested_path_not_the_whole_watch_root() {
        assert!(under("/a/sensei", "/a/sensei"), "the repository itself");
        assert!(under("/a/sensei/crates/cli", "/a/sensei"), "and anything inside it");
        assert!(under("/a/sensei", "/a/sensei/"), "a trailing separator is not a different path");

        assert!(!under("/a/sensei-old", "/a/sensei"), "a SIBLING sharing a prefix is not inside");
        assert!(!under("/a/other", "/a/sensei"), "nor is an unrelated repository");
        assert!(
            !under("/a", "/a/sensei"),
            "nor is the PARENT — which is the watch root, and the whole point"
        );
    }

    #[tokio::test]
    async fn scan_root_errors_on_nonexistent_path() {
        let ctx = make_ctx().await;
        let task = Task::new(TaskKind::ScanRoot, "", "/nonexistent/path/xyz");
        let result = scan_root(&ctx, &task).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("does not exist"));
    }

    #[tokio::test]
    async fn scan_root_enqueues_only_git_folders() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("alpha/.git")).unwrap();
        std::fs::create_dir_all(tmp.path().join("beta/.git")).unwrap();
        std::fs::create_dir_all(tmp.path().join("notes")).unwrap(); // non-git

        let ctx = make_ctx().await;
        let task = Task::new(TaskKind::ScanRoot, "", &tmp.path().to_string_lossy());
        scan_root(&ctx, &task).await.unwrap();

        let status = ctx.queue.status().await;
        assert_eq!(status.pending, 2, "only git folders should be enqueued");
    }

    /// A watcher batch is work for files changing now, and so is every
    /// repository scan it fans out to; a boot or reconcile scan is not.
    ///
    /// Breaking mutation: drop `.live(task.live)` on the `ProcessGitFolder`.
    #[tokio::test]
    async fn a_live_scan_root_hands_live_to_each_repository() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("alpha/.git")).unwrap();
        let root = tmp.path().to_string_lossy().to_string();

        for live in [true, false] {
            let ctx = make_ctx().await;
            let task = Task::new(TaskKind::ScanRoot, "", &root).live(live);
            scan_root(&ctx, &task).await.unwrap();
            let repos: Vec<Task> = ctx
                .queue
                .snapshot_tasks()
                .await
                .into_iter()
                .filter(|t| t.kind == TaskKind::ProcessGitFolder)
                .collect();
            assert_eq!(repos.len(), 1);
            assert_eq!(repos[0].live, live, "the repository scan inherits live={live}");
        }
    }

    #[tokio::test]
    async fn dedup_structural_folder_nodes_removes_root_twins_keeps_uniques() {
        // #101 self-heal: a structural (folder-kind) subfolder must not carry a
        // code node the workspace's ROOT owner already holds. Twin-guarded: prune
        // only a duplicate the root owns (name+kind+path-suffix), NEVER a symbol
        // held uniquely under the subfolder. This is the reconcile that cleans
        // the pre-fix double-index residue without any risk of data loss.
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let root_str = root.to_string_lossy().to_string();

        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let root_id =
            ctx.pg().add_watch_root(&root_str, "dedup", &serde_json::json!([])).await.unwrap();
        // Both the repo root and its member share ONE workspace (as in prod, where
        // ProcessGitFolder attributes them) — the twin-guard scopes by workspace.
        let pid = ctx.pg().create_workspace("dedup-proj", None, None).await.unwrap();
        let repo_fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "repo", &repo.to_string_lossy())
            .await
            .unwrap();
        // The repo needs its `repositories` row before the workspace: membership
        // is the repository's, so without one `set_folder_workspace` records
        // nothing and the twin-guard's workspace intersection finds no overlap.
        sensei_store::pg_store::test_support::give_folder_a_repository(
            ctx.pg(),
            &repo_fid,
            "dedup-repo",
        )
        .await
        .unwrap();
        ctx.pg().set_folder_workspace(&repo_fid, &pid, "root", None).await.unwrap();

        // The canonical git-root copies, stored repo-relative: a code symbol AND
        // a `file` node (whose `name` IS the repo-relative path).
        let root_twin = ctx
            .pg()
            .seed_node(
                &repo_fid,
                "function",
                "run_task",
                "crates/member/src/lib.rs",
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let root_file = ctx
            .pg()
            .seed_node(
                &repo_fid,
                "file",
                "crates/member/src/lib.rs",
                "crates/member/src/lib.rs",
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();

        // A structural member subfolder carrying residue (subfolder-relative paths).
        let member = repo.join("crates/member");
        std::fs::create_dir_all(&member).unwrap();
        let member_fid = ctx
            .pg()
            .upsert_subfolder(&sensei_store::pg_store::SubfolderRow {
                root_id: &root_id,
                kind: "folder",
                name: "member",
                path: "crates/member",
                abs_path: &member.to_string_lossy(),
                parent_id: Some(&repo_fid),
            })
            .await
            .unwrap();
        // A duplicate of the git-root symbol → pruned (name equal, path-suffix twin).
        let dup = ctx
            .pg()
            .seed_node(&member_fid, "function", "run_task", "src/lib.rs", None, None, None, None)
            .await
            .unwrap();
        // A duplicate `file` node → pruned via NAME path-suffix ("src/lib.rs" ⊂
        // "crates/member/src/lib.rs"), the case a name-EQUAL rule would miss.
        let dup_file = ctx
            .pg()
            .seed_node(&member_fid, "file", "src/lib.rs", "src/lib.rs", None, None, None, None)
            .await
            .unwrap();
        // A symbol the root does NOT hold → KEPT (never lose a unique).
        let unique = ctx
            .pg()
            .seed_node(
                &member_fid,
                "function",
                "orphan_only",
                "src/gone.rs",
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        // A `file` node the root does NOT hold → KEPT (guard protects unique files too).
        let unique_file = ctx
            .pg()
            .seed_node(&member_fid, "file", "src/gone.rs", "src/gone.rs", None, None, None, None)
            .await
            .unwrap();

        let pruned = ctx.pg().dedup_structural_folder_nodes(&root_id).await.unwrap();
        assert_eq!(pruned, 2, "the two root-twin duplicates (symbol + file) are pruned");

        for (id, msg) in
            [(dup, "symbol duplicate pruned"), (dup_file, "file-node duplicate pruned")]
        {
            let (alive,): (i64,) =
                sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.nodes WHERE id=$1")
                    .bind(id)
                    .fetch_one(ctx.pg().pool())
                    .await
                    .unwrap();
            assert_eq!(alive, 0, "{msg}");
        }
        for (id, msg) in [
            (unique, "unique symbol preserved"),
            (unique_file, "unique file preserved"),
            (root_twin, "canonical git-root symbol untouched"),
            (root_file, "canonical git-root file untouched"),
        ] {
            let (alive,): (i64,) =
                sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.nodes WHERE id=$1")
                    .bind(id)
                    .fetch_one(ctx.pg().pool())
                    .await
                    .unwrap();
            assert_eq!(alive, 1, "{msg}");
        }
    }

    /// THE ORDERING: the reconcile's dedup ORPHANS stubs, so the stub GC has to
    /// run AFTER it, not before.
    ///
    /// The per-folder GC fires at the community terminal barrier, then
    /// `scan_root reconcile` runs `dedup_structural_folder_nodes` and deletes the
    /// structural duplicates. That cascade takes their edges with them — and an
    /// edge pointing at a stub is the only thing that made the stub ineligible
    /// for collection. Nothing ran the GC again, so live 9,863 stubs matched the
    /// GC predicate exactly and survived anyway, every one of them in a
    /// `kind='folder'` folder (the dedup's exact target set) across 4 folders.
    ///
    /// Driven through `scan_root` on purpose: the defect IS the order of two
    /// calls inside the reconcile, so a test that called dedup and then prune
    /// itself would pass while production stayed broken.
    #[tokio::test]
    async fn reconcile_collects_stubs_the_dedup_orphans() {
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let root_str = root.to_string_lossy().to_string();

        // Real directories, INCLUDING `.git`, so the walk classifies `repo` as a
        // live git root. Without it `reconcile_roots` prunes the root as
        // undiscovered and the whole subtree cascades away — which silently
        // satisfies the stub assertion for the wrong reason.
        let repo = root.join("repo");
        let member = repo.join("crates/member");
        std::fs::create_dir_all(&member).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();

        let root_id =
            ctx.pg().add_watch_root(&root_str, "gcorder", &serde_json::json!([])).await.unwrap();
        let pid = ctx.pg().create_workspace("gcorder-proj", None, None).await.unwrap();
        let repo_fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "repo", &repo.to_string_lossy())
            .await
            .unwrap();
        sensei_store::pg_store::test_support::give_folder_a_repository(
            ctx.pg(),
            &repo_fid,
            "gcorder-repo",
        )
        .await
        .unwrap();
        ctx.pg().set_folder_workspace(&repo_fid, &pid, "root", None).await.unwrap();
        let member_fid = ctx
            .pg()
            .upsert_subfolder(&sensei_store::pg_store::SubfolderRow {
                root_id: &root_id,
                kind: "folder",
                name: "member",
                path: "crates/member",
                abs_path: &member.to_string_lossy(),
                parent_id: Some(&repo_fid),
            })
            .await
            .unwrap();

        // The canonical root copy, and the structural duplicate the dedup removes.
        ctx.pg()
            .seed_node(
                &repo_fid,
                "function",
                "run_task",
                "crates/member/src/lib.rs",
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let dup = ctx
            .pg()
            .seed_node(&member_fid, "function", "run_task", "src/lib.rs", None, None, None, None)
            .await
            .unwrap();

        // A stub whose ONLY in-edge comes from the duplicate. Before the dedup it
        // is correctly ineligible — something references it. After the dedup that
        // edge is gone and it is garbage.
        let stub = ctx
            .pg()
            .seed_node_by_fqn(
                &member_fid,
                "rust·p·m·Ghost·vanishes",
                "function",
                "vanishes",
                Some("rust"),
                None,
            )
            .await
            .unwrap();
        ctx.pg()
            .insert_edge(
                &member_fid,
                &dup,
                sensei_store::pg_store::EdgeTarget::Node(&stub),
                "calls",
            )
            .await
            .unwrap();

        // Pre-state: the GC would NOT take it, which is what makes the ordering
        // the whole defect rather than a weak predicate.
        assert_eq!(
            ctx.pg().prune_orphan_stubs(&member_fid).await.unwrap(),
            0,
            "while the duplicate still references it, the stub is legitimately kept"
        );

        let task = Task::new(TaskKind::ScanRoot, "", &root_str);
        scan_root(&ctx, &task).await.unwrap();

        // The member FOLDER must survive: if the reconcile pruned it instead,
        // every node under it would cascade away and this test would pass for
        // entirely the wrong reason.
        let (member_alive,): (i64,) =
            sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.folders WHERE id=$1")
                .bind(member_fid)
                .fetch_one(ctx.pg().pool())
                .await
                .unwrap();
        assert_eq!(member_alive, 1, "the structural member folder is still indexed");

        let (dup_alive,): (i64,) =
            sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.nodes WHERE id=$1")
                .bind(dup)
                .fetch_one(ctx.pg().pool())
                .await
                .unwrap();
        assert_eq!(dup_alive, 0, "the reconcile's dedup removed the structural duplicate");

        let (stub_alive,): (i64,) =
            sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.nodes WHERE id=$1")
                .bind(stub)
                .fetch_one(ctx.pg().pool())
                .await
                .unwrap();
        assert_eq!(
            stub_alive, 0,
            "the dedup orphaned this stub, so the SAME reconcile must collect it — \
             leaving it is the 9,863-stub residue"
        );
    }

    #[tokio::test]
    async fn list_communities_scoped_aggregates_across_folders() {
        // #G5a regression: `get_communities` must aggregate across ALL scope
        // folders, not one lowest-UUID leaf. Communities live per-folder (the repo
        // root usually owns them), so a single-folder lookup missed them.
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let root_id = ctx
            .pg()
            .add_watch_root(&root.to_string_lossy(), "comm", &serde_json::json!([]))
            .await
            .unwrap();
        let repo_fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "repo", &root.join("repo").to_string_lossy())
            .await
            .unwrap();
        let sub_fid = ctx
            .pg()
            .upsert_subfolder(&sensei_store::pg_store::SubfolderRow {
                root_id: &root_id,
                kind: "folder",
                name: "sub",
                path: "repo/sub",
                abs_path: &root.join("repo/sub").to_string_lossy(),
                parent_id: Some(&repo_fid),
            })
            .await
            .unwrap();
        ctx.pg().upsert_community(&repo_fid, 1, "auth cluster", 42).await.unwrap();
        ctx.pg().upsert_community(&sub_fid, 2, "util cluster", 7).await.unwrap();

        // Aggregated across both folders → both communities.
        let all = ctx.pg().list_communities_scoped(&[repo_fid, sub_fid]).await.unwrap();
        assert_eq!(all.len(), 2, "aggregates communities from every scope folder");
        // The old single-folder path only ever saw one folder — the bug.
        let one = ctx.pg().list_communities(&sub_fid).await.unwrap();
        assert_eq!(one.len(), 1, "single-folder lookup sees only its own (the pre-fix behaviour)");
    }

    #[tokio::test]
    async fn prune_empty_workspaces_deletes_phantoms_keeps_populated() {
        // Phantom workspace-count fix: a `discovery` workspace with no folder / session
        // / artifact is deleted; a workspace with a folder + nodes is kept.
        let ctx = make_ctx().await;
        let phantom = ctx.pg().create_workspace("phantom-crate", None, None).await.unwrap();
        // Age it past the mid-population grace window so the prune can see it.
        sqlx_core::query::query(
            "UPDATE sensei.workspaces SET modified_at = now() - interval '2 minutes' WHERE id=$1",
        )
        .bind(phantom)
        .execute(ctx.pg().pool())
        .await
        .unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let root_id = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "pp", &serde_json::json!([]))
            .await
            .unwrap();
        let live = ctx.pg().create_workspace("live-repo", None, None).await.unwrap();
        let repo_fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "live", &tmp.path().join("live").to_string_lossy())
            .await
            .unwrap();
        sensei_store::pg_store::test_support::give_folder_a_repository(
            ctx.pg(),
            &repo_fid,
            "live-repo",
        )
        .await
        .unwrap();
        ctx.pg().set_folder_workspace(&repo_fid, &live, "root", None).await.unwrap();
        ctx.pg()
            .seed_node(&repo_fid, "function", "f", "live/lib.rs", None, None, None, None)
            .await
            .unwrap();

        // Global `rows_affected` is racy in the shared test DB (a concurrent
        // scan's reconcile prunes too), so assert on our specific rows below.
        ctx.pg().prune_empty_workspaces(60).await.unwrap();
        let (ph_alive,): (i64,) =
            sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.workspaces WHERE id=$1")
                .bind(phantom)
                .fetch_one(ctx.pg().pool())
                .await
                .unwrap();
        assert_eq!(ph_alive, 0, "empty phantom workspace deleted");
        let (live_alive,): (i64,) =
            sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.workspaces WHERE id=$1")
                .bind(live)
                .fetch_one(ctx.pg().pool())
                .await
                .unwrap();
        assert_eq!(live_alive, 1, "populated workspace kept");
    }

    #[tokio::test]
    async fn scan_root_skips_excluded_subtree() {
        // Exclusion path: a git repo under an excluded prefix is never
        // classified as a workspace → no ProcessGitFolder enqueued for it, while a
        // repo outside the prefix is still processed.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("keep/.git")).unwrap();
        std::fs::write(root.join("keep/Cargo.toml"), "[package]\nname=\"keep\"").unwrap();
        std::fs::create_dir_all(root.join("Archive/skipme/.git")).unwrap();
        std::fs::write(root.join("Archive/skipme/Cargo.toml"), "[package]\nname=\"skipme\"")
            .unwrap();

        let ctx = make_ctx().await;
        // Per-root exclusion: the watch root has excluded=["Archive"] (relative).
        // scan_root reads it via root_exclusion_prefixes(task.path).
        ctx.pg()
            .add_watch_root(&root.to_string_lossy(), "wt", &serde_json::json!(["Archive"]))
            .await
            .unwrap();

        let task = Task::new(TaskKind::ScanRoot, "", &root.to_string_lossy());
        scan_root(&ctx, &task).await.unwrap();

        let pgf: Vec<String> = ctx
            .queue
            .snapshot()
            .await
            .into_iter()
            .filter(|(k, _, _)| *k == TaskKind::ProcessGitFolder)
            .map(|(_, _, path)| path)
            .collect();
        assert!(pgf.iter().any(|p| p.ends_with("/keep")), "kept repo enqueued, got {pgf:?}");
        assert!(
            !pgf.iter().any(|p| p.contains("/skipme")),
            "excluded repo NOT enqueued, got {pgf:?}"
        );
    }

    #[tokio::test]
    async fn scan_under_existing_root_reuses_it_not_a_new_root() {
        // Watch roots stay top-level: scanning a sub-path of an existing root
        // indexes under that root, never registering a redundant sub-root.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("sub/repo/.git")).unwrap();
        std::fs::write(root.join("sub/repo/Cargo.toml"), "[package]\nname=\"r\"").unwrap();

        let ctx = make_ctx().await;
        let parent_id = ctx
            .pg()
            .add_watch_root(&root.to_string_lossy(), "top", &serde_json::json!([]))
            .await
            .unwrap();

        // Scan the SUB-PATH — must reuse the top-level root, not create a new one.
        let task = Task::new(TaskKind::ScanRoot, "", &root.join("sub").to_string_lossy());
        scan_root(&ctx, &task).await.unwrap();

        let enc = ctx.pg().enclosing_watch_root(&root.join("sub").to_string_lossy()).await.unwrap();
        assert_eq!(
            enc.map(|(_, p)| p),
            Some(root.to_string_lossy().to_string()),
            "no watch root registered at root/sub — the top-level root encloses it"
        );

        let pool = ctx.pg().pool();
        sqlx_core::query::query("DELETE FROM sensei.folders WHERE root_id=$1")
            .bind(parent_id)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM sensei.folders_to_watch WHERE id=$1")
            .bind(parent_id)
            .execute(pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn scan_root_enqueues_no_processgitfolder_for_a_workspace_member() {
        // #101 regression at the ENQUEUE/TRIGGER layer: a monorepo (git repo with
        // a workspace member crate) must enqueue exactly ONE ProcessGitFolder —
        // the repo — and NONE for the member. The member is structural; the repo
        // owns and indexes its files. This is the guard against re-promoting a
        // member to a second index owner (the 2026-07-13 double-owner residue).
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("mono/.git")).unwrap();
        std::fs::write(root.join("mono/Cargo.toml"), "[workspace]\nmembers=[\"crates/*\"]")
            .unwrap();
        std::fs::create_dir_all(root.join("mono/crates/mycrate/src")).unwrap();
        std::fs::write(root.join("mono/crates/mycrate/Cargo.toml"), "[package]\nname=\"mycrate\"")
            .unwrap();
        std::fs::write(root.join("mono/crates/mycrate/src/lib.rs"), "pub fn a() {}").unwrap();

        let ctx = make_ctx().await;
        let task = Task::new(TaskKind::ScanRoot, "", &root.to_string_lossy());
        scan_root(&ctx, &task).await.unwrap();

        let pgf: Vec<String> = ctx
            .queue
            .snapshot()
            .await
            .into_iter()
            .filter(|(k, _, _)| *k == TaskKind::ProcessGitFolder)
            .map(|(_, _, path)| path)
            .collect();
        assert_eq!(pgf.len(), 1, "exactly one ProcessGitFolder (the repo), got {pgf:?}");
        assert!(
            pgf[0].ends_with("/mono"),
            "the ProcessGitFolder targets the repo root, got {pgf:?}"
        );
        let member = root.join("mono/crates/mycrate").to_string_lossy().to_string();
        assert!(
            !pgf.iter().any(|p| p == &member),
            "no ProcessGitFolder for a workspace member, got {pgf:?}"
        );
    }

    #[tokio::test]
    async fn scan_root_does_not_double_enqueue_a_folder_already_scanning() {
        // Single-writer (D6e/W5): if a git folder is already being scanned, the
        // ScanRoot fan-out must not enqueue a second ProcessGitFolder for it.
        // Without the guard the repo shows two ProcessGitFolder tasks.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("repo/.git")).unwrap();
        std::fs::write(root.join("repo/Cargo.toml"), "[package]\nname=\"repo\"").unwrap();

        let ctx = make_ctx().await;
        let repo_path = root.join("repo").to_string_lossy().to_string();
        // Pre-seed: this repo is already being scanned.
        ctx.queue.enqueue(Task::for_folder(TaskKind::ProcessGitFolder, &repo_path)).await;

        let task = Task::new(TaskKind::ScanRoot, "", &root.to_string_lossy());
        scan_root(&ctx, &task).await.unwrap();

        let pgf: Vec<String> = ctx
            .queue
            .snapshot()
            .await
            .into_iter()
            .filter(|(k, _, p)| *k == TaskKind::ProcessGitFolder && *p == repo_path)
            .map(|(_, _, p)| p)
            .collect();
        assert_eq!(pgf.len(), 1, "the already-scanning repo is not double-enqueued, got {pgf:?}");
    }

    #[tokio::test]
    async fn scan_reconciles_stale_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // A live git repo.
        std::fs::create_dir_all(root.join("alive/.git")).unwrap();
        std::fs::write(root.join("alive/Cargo.toml"), "[package]\nname=\"alive\"").unwrap();
        // A git repo nested under a grouping dir; `group` is an ancestor-of-git,
        // so the scan never classifies it as a root — but it still has content.
        std::fs::create_dir_all(root.join("group/repo/.git")).unwrap();
        std::fs::write(root.join("group/repo/Cargo.toml"), "[package]\nname=\"repo\"").unwrap();
        // A former git repo that lost its `.git` but still holds code → the scan
        // re-classifies it as a quasi-repo (standalone), not a dead row.
        std::fs::create_dir_all(root.join("revived")).unwrap();
        std::fs::write(root.join("revived/Cargo.toml"), "[package]\nname=\"revived\"").unwrap();

        let ctx = make_ctx().await;
        let root_str = root.to_string_lossy().to_string();

        // Pre-register three stale roots as a prior scan would have:
        //  - `ghost`: kind=git whose path no longer exists on disk → must be removed
        //  - `group`: kind=git now an ancestor-of-git (no live owner) → must be flagged
        //  - `revived`: kind=git that lost `.git` but still has code → relabel standalone
        let root_id =
            ctx.pg().add_watch_root(&root_str, "root", &serde_json::json!([])).await.unwrap();
        let ghost = root.join("ghost"); // never created on disk
        ctx.pg()
            .upsert_repo_kind(&root_id, "git", "ghost", &ghost.to_string_lossy())
            .await
            .unwrap();
        let group = root.join("group");
        ctx.pg()
            .upsert_repo_kind(&root_id, "git", "group", &group.to_string_lossy())
            .await
            .unwrap();
        let revived = root.join("revived");
        ctx.pg()
            .upsert_repo_kind(&root_id, "git", "revived", &revived.to_string_lossy())
            .await
            .unwrap();

        let task = Task::new(TaskKind::ScanRoot, "", &root_str);
        scan_root(&ctx, &task).await.unwrap();

        // ghost (path gone) → removed entirely
        assert!(
            ctx.pg().get_repo_by_path(&ghost.to_string_lossy()).await.unwrap().is_none(),
            "stale root with no path on disk should be removed"
        );

        // group (exists with content, but no live owner) → kept and tagged `stale`
        let group_row = ctx
            .pg()
            .get_repo_by_path(&group.to_string_lossy())
            .await
            .unwrap()
            .expect("contentful stale root should be marked, not deleted");
        let tags: Vec<String> = group_row["tags"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .filter_map(|t| t.as_str().map(String::from))
            .collect();
        assert!(tags.contains(&"stale".to_string()), "group should be tagged stale, got {tags:?}");

        // alive remains a live git root, untouched
        assert!(
            ctx.pg()
                .get_repo_by_path(&root.join("alive").to_string_lossy())
                .await
                .unwrap()
                .is_some(),
            "live git repo should remain"
        );

        // A folder that LOST its `.git` is no longer a repository. It used to
        // be relabelled `standalone` — a quasi-repo — on the grounds that it
        // still held code; that kind is retired, because "looks like a workspace"
        // is a guess and a `.git` is a fact. It is now simply not rediscovered,
        // and `reconcile_roots` decides its fate from its content and history.
        let revived_row = ctx.pg().get_repo_by_path(&revived.to_string_lossy()).await.unwrap();
        assert!(
            revived_row.is_none_or(|r| r["kind"] != "standalone"),
            "a folder with no .git is not registered as a repository kind"
        );
    }

    #[tokio::test]
    async fn upsert_repo_kind_relabels_git_standalone_but_preserves_subtree() {
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let root_id = ctx
            .pg()
            .add_watch_root(&tmp.path().to_string_lossy(), "r", &serde_json::json!([]))
            .await
            .unwrap();

        // git ⇄ standalone is authoritative on re-registration.
        let p1 = tmp.path().join("a").to_string_lossy().to_string();
        ctx.pg().upsert_repo_kind(&root_id, "git", "a", &p1).await.unwrap();
        ctx.pg().upsert_repo_kind(&root_id, "standalone", "a", &p1).await.unwrap();
        assert_eq!(ctx.pg().get_repo_by_path(&p1).await.unwrap().unwrap()["kind"], "standalone");
        ctx.pg().upsert_repo_kind(&root_id, "git", "a", &p1).await.unwrap();
        assert_eq!(ctx.pg().get_repo_by_path(&p1).await.unwrap().unwrap()["kind"], "git");

        // A subtree must NOT be clobbered by a root re-registration.
        let p2 = tmp.path().join("b").to_string_lossy().to_string();
        ctx.pg()
            .upsert_folder(&sensei_store::pg_store::FolderRow {
                root_id: &root_id,
                kind: "subtree",
                name: "b",
                path: "b",
                abs_path: &p2,
                parent_id: None,
                workspace_root_id: None,
            })
            .await
            .unwrap();
        ctx.pg().upsert_repo_kind(&root_id, "git", "b", &p2).await.unwrap();
        assert_eq!(ctx.pg().get_repo_by_path(&p2).await.unwrap().unwrap()["kind"], "subtree");
    }

    #[tokio::test]
    async fn prune_vanished_drops_orphan_nodes_and_keeps_live() {
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo_path = tmp.path().to_string_lossy().to_string();
        let root_id =
            ctx.pg().add_watch_root(&repo_path, "pv", &serde_json::json!([])).await.unwrap();
        let fid = sensei_store::pg_store::test_support::seed_repo_folder(
            ctx.pg(),
            &root_id,
            "pv-repo",
            &repo_path,
        )
        .await
        .unwrap();

        // Two indexed files: a.rs (still on disk) and a moved-away b.rs (orphan),
        // plus a module node (abs dir path) that must never be pruned.
        ctx.pg().seed_node(&fid, "file", "a.rs", "a.rs", None, None, None, None).await.unwrap();
        ctx.pg()
            .seed_node(
                &fid,
                "struct",
                "Gone",
                "crates/hive-mind/src/config.rs",
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        ctx.pg().upsert_dir_node(&fid, "module", "src", &format!("{repo_path}/src")).await.unwrap();
        ctx.pg()
            .upsert_scan_state(&sensei_store::pg_store::FileFingerprint {
                folder_id: &fid,
                file_path: "crates/hive-mind/src/config.rs",
                mtime: 1,
                content_hash: "h",
            })
            .await
            .unwrap();

        // Live working-tree set: only a.rs survives.
        let live: std::collections::HashSet<String> = ["a.rs".to_string()].into_iter().collect();
        let pruned = prune_vanished(ctx.pg(), &fid, &live).await;
        assert_eq!(pruned, 1, "the one vanished file's nodes should be pruned");

        let files = ctx.pg().list_indexed_files(&fid).await.unwrap();
        assert!(files.contains(&"a.rs".to_string()), "live file's nodes survive");
        assert!(!files.iter().any(|p| p.contains("hive-mind")), "vanished file's nodes are gone");
        // The vanished file's scan-state row was cleared too.
        let ss = ctx.pg().list_scan_state(&fid).await.unwrap();
        assert!(
            ss.iter().all(|(p, _)| !p.contains("hive-mind")),
            "files row for the vanished file cleared"
        );
    }

    /// A vanished file with NO symbols still leaves (#225). Pruning used to read
    /// the indexed set from nodes, so a file that parsed to nothing — a doc, a
    /// data file, an empty module — kept its `files` row for ever, and that row
    /// kept riding in the graph manifest to the dōjō. Measured on this repository:
    /// 185 of 3,078 rows named paths no longer on disk.
    #[tokio::test]
    async fn prune_vanished_drops_a_vanished_file_that_had_no_nodes() {
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let repo_path = tmp.path().to_string_lossy().to_string();
        let root_id =
            ctx.pg().add_watch_root(&repo_path, "pv0", &serde_json::json!([])).await.unwrap();
        let fid = sensei_store::pg_store::test_support::seed_repo_folder(
            ctx.pg(),
            &root_id,
            "pv0-repo",
            &repo_path,
        )
        .await
        .unwrap();
        ctx.pg()
            .upsert_scan_state(&sensei_store::pg_store::FileFingerprint {
                folder_id: &fid,
                file_path: "src/kept.ts",
                mtime: 1,
                content_hash: "h1",
            })
            .await
            .unwrap();
        ctx.pg()
            .upsert_scan_state(&sensei_store::pg_store::FileFingerprint {
                folder_id: &fid,
                file_path: "docs/gone.md",
                mtime: 1,
                content_hash: "h2",
            })
            .await
            .unwrap();

        let live: std::collections::HashSet<String> =
            ["src/kept.ts".to_string()].into_iter().collect();
        let pruned = prune_vanished(ctx.pg(), &fid, &live).await;

        assert_eq!(pruned, 1, "the vanished, symbol-less file is pruned");
        let left: Vec<String> =
            ctx.pg().list_scan_state(&fid).await.unwrap().into_iter().map(|(p, _)| p).collect();
        assert_eq!(left, vec!["src/kept.ts".to_string()], "only the live file's row remains");
    }

    // ── repos_in_scope: which repositories an event batch concerns ──────────

    fn pb(paths: &[&str]) -> Vec<std::path::PathBuf> {
        paths.iter().map(std::path::PathBuf::from).collect()
    }

    #[test]
    fn a_full_scan_concerns_every_repository() {
        let repos = pb(&["/w/a", "/w/b"]);
        assert_eq!(repos_in_scope(repos.clone(), &crate::tasks::Scope::Full), repos);
    }

    #[test]
    fn an_event_batch_concerns_the_repositories_owning_a_changed_path() {
        let scope =
            crate::tasks::Scope::Events { changed: pb(&["/w/b/src/x.ts"]), deleted: vec![] };
        assert_eq!(repos_in_scope(pb(&["/w/a", "/w/b"]), &scope), pb(&["/w/b"]));
    }

    /// A batch that only DELETES used to narrow to no repository at all, so the
    /// observed deletion was dropped: the file's nodes and row stayed (#225 live
    /// check: `changed=0 deleted=1`, and the deleted file never left the index).
    #[test]
    fn a_deletion_only_batch_still_reaches_the_repository_that_owned_the_file() {
        let scope =
            crate::tasks::Scope::Events { changed: vec![], deleted: pb(&["/w/a/src/x.ts"]) };
        assert_eq!(repos_in_scope(pb(&["/w/a", "/w/b"]), &scope), pb(&["/w/a"]));
    }

    #[tokio::test]
    async fn prune_vanished_folders_drops_ghost_subtree_keeps_live() {
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let root_str = root.to_string_lossy().to_string();

        // A present git repo — the enclosing workspace root, confirmed on disk.
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let root_id =
            ctx.pg().add_watch_root(&root_str, "pvf", &serde_json::json!([])).await.unwrap();
        let repo_fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "repo", &repo.to_string_lossy())
            .await
            .unwrap();

        // A LIVE subfolder: its dir exists on disk → must be KEPT with its node.
        let live_dir = repo.join("live");
        std::fs::create_dir_all(&live_dir).unwrap();
        let live_fid = ctx
            .pg()
            .upsert_subfolder(&sensei_store::pg_store::SubfolderRow {
                root_id: &root_id,
                kind: "folder",
                name: "live",
                path: "live",
                abs_path: &live_dir.to_string_lossy(),
                parent_id: Some(&repo_fid),
            })
            .await
            .unwrap();
        let live_node = ctx
            .pg()
            .seed_node(&live_fid, "struct", "Kept", "mod.rs", None, None, None, None)
            .await
            .unwrap();

        // A GHOST subtree: `gone/` (renamed/moved away) + its child `gone/sub/` no
        // longer exist on disk, yet still carry folder rows + nodes/edge/files.
        let gone_dir = repo.join("gone"); // NOT created on disk
        let gone_sub = gone_dir.join("sub"); // NOT created on disk
        let gone_fid = ctx
            .pg()
            .upsert_subfolder(&sensei_store::pg_store::SubfolderRow {
                root_id: &root_id,
                kind: "folder",
                name: "gone",
                path: "gone",
                abs_path: &gone_dir.to_string_lossy(),
                parent_id: Some(&repo_fid),
            })
            .await
            .unwrap();
        let sub_fid = ctx
            .pg()
            .upsert_subfolder(&sensei_store::pg_store::SubfolderRow {
                root_id: &root_id,
                kind: "folder",
                name: "sub",
                path: "gone/sub",
                abs_path: &gone_sub.to_string_lossy(),
                parent_id: Some(&gone_fid),
            })
            .await
            .unwrap();
        let ghost_a = ctx
            .pg()
            .seed_node(&gone_fid, "struct", "HiveConfig", "config.rs", None, None, None, None)
            .await
            .unwrap();
        let ghost_b = ctx
            .pg()
            .seed_node(&sub_fid, "struct", "HiveStore", "store.rs", None, None, None, None)
            .await
            .unwrap();
        let ghost_edge = ctx
            .pg()
            .insert_edge(
                &gone_fid,
                &ghost_a,
                sensei_store::pg_store::EdgeTarget::Node(&ghost_b),
                "references",
            )
            .await
            .unwrap();
        ctx.pg()
            .upsert_scan_state(&sensei_store::pg_store::FileFingerprint {
                folder_id: &gone_fid,
                file_path: "gone/config.rs",
                mtime: 1,
                content_hash: "h",
            })
            .await
            .unwrap();

        // Prune: both ghost folder rows go, the live one stays.
        let pruned = prune_vanished_folders(ctx.pg(), &root_id).await;
        assert_eq!(pruned, 2, "both ghost folder rows (gone + gone/sub) should be pruned");

        // Ghost folder rows removed; repo + live folder rows survive.
        let abs_paths: std::collections::HashSet<String> = ctx
            .pg()
            .list_folders_by_root(&root_id)
            .await
            .unwrap()
            .iter()
            .filter_map(|r| r["abs_path"].as_str().map(String::from))
            .collect();
        assert!(
            !abs_paths.contains(&gone_dir.to_string_lossy().to_string()),
            "ghost folder row pruned"
        );
        assert!(
            !abs_paths.contains(&gone_sub.to_string_lossy().to_string()),
            "ghost child folder row pruned"
        );
        assert!(
            abs_paths.contains(&live_dir.to_string_lossy().to_string()),
            "live folder row kept"
        );
        assert!(abs_paths.contains(&repo.to_string_lossy().to_string()), "repo root kept");

        // Cascade: ghost nodes + edge + files gone; live node survives.
        let (ghost_nodes,): (i64,) =
            sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.nodes WHERE id = ANY($1)")
                .bind(vec![ghost_a, ghost_b])
                .fetch_one(ctx.pg().pool())
                .await
                .unwrap();
        assert_eq!(ghost_nodes, 0, "ghost nodes cascade-deleted");
        let (live_nodes,): (i64,) =
            sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.nodes WHERE id = $1")
                .bind(live_node)
                .fetch_one(ctx.pg().pool())
                .await
                .unwrap();
        assert_eq!(live_nodes, 1, "live node preserved");
        let (edge_count,): (i64,) =
            sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.edges WHERE id = $1")
                .bind(ghost_edge)
                .fetch_one(ctx.pg().pool())
                .await
                .unwrap();
        assert_eq!(edge_count, 0, "ghost edge cascade-deleted");
        assert!(
            ctx.pg().list_scan_state(&gone_fid).await.unwrap().is_empty(),
            "ghost files rows cascade-deleted"
        );
        assert_eq!(
            ctx.pg().list_indexed_files(&live_fid).await.unwrap(),
            vec!["live/mod.rs".to_string()],
            "live folder's nodes intact"
        );

        // Idempotent: a second run prunes nothing.
        assert_eq!(prune_vanished_folders(ctx.pg(), &root_id).await, 0, "re-run is a no-op");
    }

    #[tokio::test]
    async fn prune_vanished_folders_drops_ghost_workspace_member() {
        // D5a: a monorepo member (kind='module') whose dir vanished is
        // ghost-pruned like a structural `folder` — detect_vanished_folders was
        // extended to include workspace_member so a deleted member doesn't linger.
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let root_id = ctx
            .pg()
            .add_watch_root(&root.to_string_lossy(), "pvfwm", &serde_json::json!([]))
            .await
            .unwrap();
        let repo_fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "repo", &repo.to_string_lossy())
            .await
            .unwrap();

        // A LIVE member (dir exists) and a GHOST member (dir never created).
        let live = repo.join("packages/live");
        std::fs::create_dir_all(&live).unwrap();
        ctx.pg()
            .upsert_subfolder(&sensei_store::pg_store::SubfolderRow {
                root_id: &root_id,
                kind: "module",
                name: "live",
                path: "packages/live",
                abs_path: &live.to_string_lossy(),
                parent_id: Some(&repo_fid),
            })
            .await
            .unwrap();
        let gone = repo.join("packages/gone"); // NOT created on disk
        ctx.pg()
            .upsert_subfolder(&sensei_store::pg_store::SubfolderRow {
                root_id: &root_id,
                kind: "module",
                name: "gone",
                path: "packages/gone",
                abs_path: &gone.to_string_lossy(),
                parent_id: Some(&repo_fid),
            })
            .await
            .unwrap();

        let pruned = prune_vanished_folders(ctx.pg(), &root_id).await;
        assert_eq!(pruned, 1, "the vanished workspace_member is ghost-pruned");
        let abs_paths: std::collections::HashSet<String> = ctx
            .pg()
            .list_folders_by_root(&root_id)
            .await
            .unwrap()
            .iter()
            .filter_map(|r| r["abs_path"].as_str().map(String::from))
            .collect();
        assert!(
            !abs_paths.contains(&gone.to_string_lossy().to_string()),
            "ghost member row pruned"
        );
        assert!(abs_paths.contains(&live.to_string_lossy().to_string()), "live member row kept");
        assert!(abs_paths.contains(&repo.to_string_lossy().to_string()), "repo root kept");
    }

    #[tokio::test]
    async fn prune_vanished_folders_skips_when_enclosing_root_absent() {
        let ctx = make_ctx().await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let root_str = root.to_string_lossy().to_string();
        let root_id =
            ctx.pg().add_watch_root(&root_str, "pvf_absent", &serde_json::json!([])).await.unwrap();

        // A workspace root whose OWN directory is absent on disk (never created) —
        // simulates an unmounted volume / moved repo. reconcile_roots owns this;
        // prune_vanished_folders must NOT touch anything under it.
        let absent_repo = root.join("absent-repo"); // NOT created on disk
        let repo_fid = ctx
            .pg()
            .upsert_repo_kind(&root_id, "git", "absent-repo", &absent_repo.to_string_lossy())
            .await
            .unwrap();
        let sub = absent_repo.join("src"); // also absent
        let sub_fid = ctx
            .pg()
            .upsert_subfolder(&sensei_store::pg_store::SubfolderRow {
                root_id: &root_id,
                kind: "folder",
                name: "src",
                path: "src",
                abs_path: &sub.to_string_lossy(),
                parent_id: Some(&repo_fid),
            })
            .await
            .unwrap();
        let node = ctx
            .pg()
            .seed_node(&sub_fid, "struct", "Untouched", "src/lib.rs", None, None, None, None)
            .await
            .unwrap();

        // Prune: enclosing root absent → nothing under it is pruned.
        let pruned = prune_vanished_folders(ctx.pg(), &root_id).await;
        assert_eq!(
            pruned, 0,
            "an absent root must not have its subtree pruned (unmounted-volume safety)"
        );

        // The subfolder row + its node survive.
        let (exists,): (bool,) = sqlx_core::query_as::query_as(
            "SELECT EXISTS(SELECT 1 FROM sensei.nodes WHERE id = $1)",
        )
        .bind(node)
        .fetch_one(ctx.pg().pool())
        .await
        .unwrap();
        assert!(exists, "subtree under an absent root must be preserved");
    }

    #[tokio::test]
    async fn scan_emits_only_activity_events() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("proj/a/.git")).unwrap();
        std::fs::create_dir_all(tmp.path().join("proj/b/.git")).unwrap();
        std::fs::create_dir_all(tmp.path().join("proj/notes")).unwrap(); // non-git, no code → not a quasi-repo
        // quasi-repo: top-level non-git dir with a manifest
        std::fs::create_dir_all(tmp.path().join("loose")).unwrap();
        std::fs::write(tmp.path().join("loose/go.mod"), "module loose").unwrap();

        let (ctx, mut rx) = make_ctx_with_events().await;
        let task = Task::new(TaskKind::ScanRoot, "", &tmp.path().to_string_lossy());
        scan_root(&ctx, &task).await.unwrap();

        let mut events = vec![];
        while let Ok(evt) = rx.try_recv() {
            events.push(evt);
        }

        // ALL events must be activity — no workspace or folder events from ScanRoot
        for evt in &events {
            assert_eq!(
                evt.entity, "activity",
                "ScanRoot should only emit activity events, got entity={}",
                evt.entity
            );
        }

        // Discover events: one per GIT repository. A directory with code but no
        // `.git` is not a repository and emits nothing.
        let discovers: Vec<_> = events.iter().filter(|e| e.data["level"] == "discover").collect();
        assert_eq!(discovers.len(), 2, "expected 2 discover events, got {}", discovers.len());

        // Info summary
        let infos: Vec<_> = events.iter().filter(|e| e.data["level"] == "info").collect();
        assert_eq!(infos.len(), 1);
        let msg = infos[0].data["message"].as_str().unwrap();
        assert!(msg.contains("2 git repositories"), "summary: {}", msg);
        // No standalone count: the kind is retired, so the summary reports one
        // number and not two.
        assert!(!msg.contains("standalone"), "summary: {}", msg);
    }
}
