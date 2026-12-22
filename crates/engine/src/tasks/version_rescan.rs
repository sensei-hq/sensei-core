//! Re-scan/re-analyze on a daemon binary-version change (D2).
//!
//! A freshly-installed daemon binary must not keep serving an index + derived
//! data that an OLDER binary built — a new binary parses code and derives
//! signals differently, so a stale graph silently misrepresents the codebase.
//! On boot we compare the running binary's version against the last version
//! that scanned this DB (persisted in `sensei.config`). When it changed we
//! re-scan every indexed root and force a full re-analysis, then record the
//! new version so the rebuild fires exactly ONCE per version change.
//!
//! Reuse (no hand-rolled scanning):
//! - **Re-scan** — one `ScanRoot` per watch root, the same task the
//!   `scan_folder` API enqueues; `ScanRoot` fans out `ProcessGitFolder` so the
//!   code graph rebuilds under the new binary.
//! - **Re-analyze** — clear the analyzer scheduler's full-refresh watermark
//!   (`analyzer.last_full_refresh`) so its next tick re-analyzes every active
//!   workspace via the existing daily-refresh path, rather than duplicating the
//!   per-workspace `AnalyzeWorkspace` enqueue loop.

use crate::tasks::queue::TaskQueue;
use crate::tasks::{Task, TaskKind};
use sensei_store::pg_store::PgStore;

/// `sensei.config` key holding the last daemon binary version that scanned +
/// analyzed this DB. Absent or differing ⇒ the index/derived data are stale.
pub const LAST_VERSION_KEY: &str = "daemon.last_version";

/// Analyzer scheduler's full-refresh watermark. Clearing it makes the next
/// scheduler tick treat every active workspace as due for a full re-analysis
/// (its documented daily-refresh path). Must match the key the scheduler owns.
const ANALYZER_LAST_REFRESH_KEY: &str = "analyzer.last_full_refresh";

/// Pure gate: the index is stale when we have never recorded a version
/// (`None`) or the stored version differs from the running binary's.
pub fn version_changed(stored: Option<&str>, current: &str) -> bool {
    match stored {
        None => true,
        Some(s) => s != current,
    }
}

/// Boot hook: if the binary version changed since this DB was last scanned,
/// re-scan all indexed roots, force a full re-analysis, and record the new
/// version. Returns `true` when it triggered a rebuild.
///
/// - **Non-fatal**: every DB/enqueue failure is logged — a version-rescan
///   hiccup must never block daemon boot.
/// - **Crash-safe through the cleared gate** (#544): each root's `files` rows
///   are deleted before the version is recorded, and a file regains its row
///   only once it has been re-indexed. A daemon that dies mid-rescan therefore
///   leaves the undone files gate-less, and the next scan of the root (boot or
///   the reconcile tick) re-derives them. Waiting for the task queue to go idle
///   before recording — the previous design — never happened on a machine whose
///   watchers keep the queue busy, so every boot re-ran the whole rescan.
/// - **Recorded only when every root was handled**: listing the roots, clearing
///   each gate and recording are all-or-nothing. Any failure leaves the version
///   unrecorded, so the next boot tries again rather than keeping an old graph.
///
/// Structured as a free async fn (not inlined into boot) so it is DB-testable
/// without standing up the whole daemon.
pub async fn maybe_rescan_on_version_change(
    pg: &PgStore,
    queue: &TaskQueue,
    current_version: &str,
) -> bool {
    let stored = match pg.get_config(LAST_VERSION_KEY).await {
        Ok(v) => v,
        Err(e) => {
            // Can't read the gate ⇒ don't guess. Skip (and DON'T write the
            // version) so a genuine change still triggers on a later boot.
            tracing::warn!(error = %e, "version rescan: reading {LAST_VERSION_KEY} failed; skipping rebuild this boot");
            return false;
        }
    };

    if !version_changed(stored.as_deref(), current_version) {
        return false;
    }

    let old = stored.as_deref().unwrap_or("(none)");
    tracing::info!("sensei upgraded {old}→{current_version}: re-scanning + re-analyzing");

    let mut every_root_handled = true;
    // Re-scan: one ScanRoot per watch root (the trigger `scan_folder` uses).
    // Bounded — one task per root, not per file.
    match pg.list_watch_roots_to_sync().await {
        Ok(roots) => {
            let mut enqueued = 0u32;
            for r in &roots {
                let Some(path) = r["path"].as_str().filter(|p| !p.is_empty()) else { continue };
                // CLEAR THE PER-FILE GATE, or no scan rebuilds anything.
                // `plan_reindex` skips a file whose (mtime, hash) is unchanged
                // and knows nothing about the indexer version, so a new binary
                // that parses code differently was silently served the old
                // graph. Observed before this: "0 changed files, 9822
                // unchanged" immediately after a fresh install. Cleared even
                // for a root whose scan is already queued: that scan, or the
                // next, then re-derives every file it has not yet indexed.
                match sensei_model::util::json_uuid(&r["id"]) {
                    Some(rid) => match pg.clear_scan_state_for_root(&rid).await {
                        Ok(n) if n > 0 => tracing::info!(
                            root = %path,
                            "version rescan: invalidated {n} files rows so the graph re-derives"
                        ),
                        Ok(_) => {}
                        Err(e) => {
                            every_root_handled = false;
                            tracing::warn!(error = %e, root = %path,
                                "version rescan: invalidating files rows failed; the version stays unrecorded so the next boot retries");
                        }
                    },
                    None => {
                        every_root_handled = false;
                        tracing::warn!(root = %path, "version rescan: watch root has no id; the version stays unrecorded");
                    }
                }
                // Single-writer (D6e/W5): a version-bump rescan must not race the
                // reconcile scheduler's tick — skip a root that already has a
                // ScanRoot pending/running.
                if queue.enqueue_unique(Task::new(TaskKind::ScanRoot, "", path)).await.is_some() {
                    enqueued += 1;
                }
            }
            tracing::info!("version rescan: enqueued {enqueued} ScanRoot task(s)");
        }
        Err(e) => {
            every_root_handled = false;
            tracing::warn!(error = %e, "version rescan: list_watch_roots failed; no roots re-scanned");
        }
    }

    // Re-analyze: reset the scheduler's full-refresh watermark so its next tick
    // re-analyzes every active workspace. delete is idempotent (absent ⇒ no-op).
    if let Err(e) = pg.delete_config(ANALYZER_LAST_REFRESH_KEY).await {
        tracing::warn!(error = %e, "version rescan: clearing analyzer full-refresh watermark failed; re-analysis waits for the daily cadence");
    }

    if every_root_handled {
        match pg.set_config(LAST_VERSION_KEY, current_version).await {
            Ok(_) => {
                tracing::info!("version rescan: recorded {LAST_VERSION_KEY}={current_version}")
            }
            Err(e) => tracing::warn!(error = %e,
                "version rescan: recording {LAST_VERSION_KEY} failed; the rebuild re-runs next boot"),
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn version_changed_truth_table() {
        // Never recorded → stale → rebuild.
        assert!(version_changed(None, "0.2.40"));
        // Same version → not stale → no rebuild.
        assert!(!version_changed(Some("0.2.40"), "0.2.40"));
        // Different version → stale → rebuild.
        assert!(version_changed(Some("0.2.39"), "0.2.40"));
    }

    /// Drain immediately-available tasks AND complete each so the per-folder
    /// concurrency cap never accumulates (all ScanRoots share folder_path="",
    /// so drain-without-complete would stall at the cap). Mirrors a boot whose
    /// scan runs to completion; leaves the queue idle.
    async fn drain_all(queue: &TaskQueue) -> Vec<Task> {
        let mut out = Vec::new();
        while let Ok(task) =
            tokio::time::timeout(Duration::from_millis(50), queue.next_task()).await
        {
            queue.complete(task.id).await;
            out.push(task);
        }
        out
    }

    /// Count ScanRoot tasks in a drained set targeting a specific root path.
    fn scanroots_for<'a>(tasks: &'a [Task], root_path: &str) -> Vec<&'a Task> {
        tasks.iter().filter(|t| t.kind == TaskKind::ScanRoot && t.path == root_path).collect()
    }

    /// #544: the version is recorded once every root's per-file gate is cleared
    /// and its rescan queued, whatever else the queue holds. It used to wait for
    /// the WHOLE queue to go idle, which a machine with file watchers and steady
    /// background work never reaches, so every boot re-ran the full rescan of
    /// every root. Crash safety comes from the cleared gate, not from waiting:
    /// a file regains a real fingerprint and a parse only once it is re-indexed,
    /// so any later scan of the root re-derives whatever an aborted rescan left
    /// undone.
    #[tokio::test]
    async fn the_version_is_recorded_once_every_root_is_queued_even_while_the_queue_is_busy() {
        // DATABASE-WIDE: this sweeps every watch root and invalidates their
        // `files` rows. Excludes the tests that depend on their own scan state.
        let pg = PgStore::connect_test().await.unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root_path = tmp.path().to_string_lossy().to_string();
        let rid = pg
            .add_watch_root(&root_path, "version_rescan_root", &serde_json::json!([]))
            .await
            .unwrap();
        pg.set_config(LAST_VERSION_KEY, "0.0.0-old").await.unwrap();
        pg.set_config(ANALYZER_LAST_REFRESH_KEY, "1234567890").await.unwrap();
        let current = "9.9.9-new";

        // Unrelated work that never finishes during this boot: the queue is
        // never idle, as on a machine whose watchers keep feeding it.
        let q1 = Arc::new(TaskQueue::with_max_repos(4096));
        q1.enqueue(Task::new(TaskKind::ScanRoot, "", "/busy-elsewhere")).await;

        assert!(
            maybe_rescan_on_version_change(&pg, &q1, current).await,
            "a version change triggers a rebuild",
        );
        assert_eq!(
            pg.get_config(LAST_VERSION_KEY).await.unwrap().as_deref(),
            Some(current),
            "the version is recorded once every root is cleared and queued, busy queue or not",
        );
        assert_eq!(
            pg.get_config(ANALYZER_LAST_REFRESH_KEY).await.unwrap(),
            None,
            "analyzer full-refresh watermark cleared to force re-analysis",
        );
        assert_eq!(
            scanroots_for(&drain_all(&q1).await, &root_path).len(),
            1,
            "one ScanRoot for our root"
        );

        // The next boot on the same version does nothing.
        let q2 = Arc::new(TaskQueue::with_max_repos(4096));
        assert!(
            !maybe_rescan_on_version_change(&pg, &q2, current).await,
            "the same version must not re-trigger the rebuild",
        );
        assert!(
            scanroots_for(&drain_all(&q2).await, &root_path).is_empty(),
            "no rescan on a recorded version"
        );

        pg.remove_watch_root(&rid).await.unwrap();
        pg.delete_config(LAST_VERSION_KEY).await.unwrap();
    }

    /// A version rescan CLEARS the per-file gate, or it rebuilds nothing.
    ///
    /// `plan_reindex` skips a file whose `(mtime, hash)` is unchanged and knows
    /// nothing about the indexer version, so a new binary that parses code
    /// differently was silently served the old graph — while this function's doc
    /// claimed "the code graph rebuilds under the new binary". Observed
    /// immediately after a fresh install: `process_git_folder: OmniRoute — 0
    /// changed files, 9822 unchanged`. Every indexer fix measured this cycle
    /// needed a manual `DELETE FROM sensei.files` first, which is the same
    /// admission.
    ///
    /// The file HOLDS A NODE, as every indexed file does (#36). Clearing the
    /// gate by deleting the `files` row was refused by `nodes_file_id_fkey` on
    /// every real install, so the version never recorded and every boot
    /// retried. The gate is invalidated in place instead: the row, and the
    /// node's `file_id`, keep their identity.
    ///
    /// Breaking mutation: drop the `clear_scan_state_for_root` call and the
    /// file keeps its fingerprint and its parse, so the enqueued ScanRoot skips
    /// the file it was queued to re-derive.
    #[tokio::test]
    async fn a_version_rescan_clears_the_per_file_gate_so_the_graph_re_derives() {
        // DATABASE-WIDE: this sweeps every watch root and invalidates their
        // `files` rows. Excludes the tests that depend on their own scan state.
        let pg = PgStore::connect_test().await.unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let root_path = tmp.path().to_string_lossy().to_string();
        let rid = pg
            .add_watch_root(&root_path, "version_gate_root", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = sensei_store::pg_store::test_support::seed_repo_folder(
            &pg,
            &rid,
            "gate-repo",
            &format!("{root_path}/repo"),
        )
        .await
        .unwrap();

        // A file the old binary already indexed and parsed, with a node in it —
        // the state that makes the next scan skip it.
        let node = sensei_store::pg_store::test_support::seed_node(
            &pg,
            &fid,
            "function",
            "gate_fn",
            "src/lib.rs",
            None,
            None,
            Some(1),
            Some(2),
        )
        .await
        .unwrap();
        pg.upsert_scan_state(&sensei_store::pg_store::FileFingerprint {
            folder_id: &fid,
            file_path: "src/lib.rs",
            mtime: 1,
            content_hash: "hash-unchanged",
        })
        .await
        .unwrap();
        pg.mark_file_parsed(&fid, "src/lib.rs").await.unwrap();
        let file_id = |pg: &PgStore| {
            let pg = pg.clone();
            async move {
                sqlx_core::query_as::query_as::<_, (uuid::Uuid,)>(
                    "SELECT id FROM sensei.files WHERE folder_id = $1 AND file_path = 'src/lib.rs'",
                )
                .bind(fid)
                .fetch_one(pg.pool())
                .await
                .unwrap()
                .0
            }
        };
        let file_before = file_id(&pg).await;
        assert!(pg.list_unparsed_files(&fid).await.unwrap().is_empty(), "parsed before the rescan");

        pg.set_config(LAST_VERSION_KEY, "0.0.0-old").await.unwrap();
        let q = Arc::new(TaskQueue::with_max_repos(4096));
        assert!(
            maybe_rescan_on_version_change(&pg, &q, "9.9.9-new").await,
            "a version change must trigger a rebuild",
        );

        // The gate no longer matches anything a walk can see, so the walk
        // re-hashes the file and its parse is owed again.
        let fingerprint = pg.list_scan_state_full(&fid).await.unwrap();
        assert_eq!(fingerprint.len(), 1, "{fingerprint:?}");
        assert_ne!(
            (fingerprint[0].1, fingerprint[0].2.as_str()),
            (1, "hash-unchanged"),
            "the version rescan must invalidate the per-file gate, or the ScanRoot it \
             queued will skip every unchanged file and rebuild nothing"
        );
        assert_eq!(
            pg.list_unparsed_files(&fid).await.unwrap(),
            vec!["src/lib.rs".to_string()],
            "the file is owed a parse under the new binary"
        );
        // Identity is kept: the row and the node that references it survive.
        assert_eq!(file_id(&pg).await, file_before, "the files row keeps its id");
        let node_left: (i64,) =
            sqlx_core::query_as::query_as("SELECT count(*) FROM sensei.nodes WHERE id = $1")
                .bind(node)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(node_left.0, 1, "the node is not deleted by a version rescan");
        // Every root was handled, so the version is recorded and the next boot
        // does not retry.
        assert_eq!(pg.get_config(LAST_VERSION_KEY).await.unwrap().as_deref(), Some("9.9.9-new"));

        pg.remove_watch_root(&rid).await.ok();
        pg.delete_config(LAST_VERSION_KEY).await.ok();
    }

    #[tokio::test]
    async fn version_rescan_skips_a_root_already_scanning() {
        // DATABASE-WIDE: this sweeps every watch root and invalidates their
        // `files` rows. Excludes the tests that depend on their own scan state.
        let pg = PgStore::connect_test().await.unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root_path = tmp.path().to_string_lossy().to_string();
        let rid = pg
            .add_watch_root(&root_path, "version_rescan_dedup_root", &serde_json::json!([]))
            .await
            .unwrap();
        let fid = sensei_store::pg_store::test_support::seed_repo_folder(
            &pg,
            &rid,
            "dedup-repo",
            &format!("{root_path}/repo"),
        )
        .await
        .unwrap();
        pg.upsert_scan_state(&sensei_store::pg_store::FileFingerprint {
            folder_id: &fid,
            file_path: "src/lib.rs",
            mtime: 1,
            content_hash: "hash-unchanged",
        })
        .await
        .unwrap();
        pg.set_config(LAST_VERSION_KEY, "0.0.0-old").await.unwrap();

        let q = Arc::new(TaskQueue::with_max_repos(4096));
        // Pre-seed: this root already has a ScanRoot in flight.
        q.enqueue(Task::new(TaskKind::ScanRoot, "", &root_path)).await;

        assert!(
            maybe_rescan_on_version_change(&pg, &q, "9.9.9-new").await,
            "version change still triggers a rebuild",
        );
        // Only the pre-seeded ScanRoot exists for our root — the rescan deduped.
        assert_eq!(
            scanroots_for(&drain_all(&q).await, &root_path).len(),
            1,
            "an in-flight ScanRoot is not stacked by the version rescan",
        );
        let gate = pg.list_scan_state_full(&fid).await.unwrap();
        assert!(
            gate.iter().all(|(_, mtime, hash)| (*mtime, hash.as_str()) != (1, "hash-unchanged")),
            "a root already scanning still has its gate cleared, or the version is \
             recorded over a graph the old binary built: {gate:?}"
        );

        pg.remove_watch_root(&rid).await.unwrap();
        pg.delete_config(LAST_VERSION_KEY).await.unwrap();
    }
}
