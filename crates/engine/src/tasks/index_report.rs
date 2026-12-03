//! Gathers the facts for the `index` block from the store, the task queue and
//! the watcher, and tags the response's rows with their checkout and branch.

use std::path::Path;

use crate::code_read::envelope::{self, IndexFacts};
use crate::code_read::scope::CodeScope;
use crate::tasks::queue::TaskQueue;
use crate::watcher::root_watcher::RootWatcher;
use sensei_model::model::code_read::provenance;
use sensei_store::pg_store::PgStore;

/// How many pending files the block lists by name.
const PENDING_SAMPLE: i64 = 20;

/// Tag `response`'s rows and return the `index` block for a read served from
/// `scope` that `found` something or not.
pub async fn index_report(
    pg: &PgStore,
    queue: &std::sync::Arc<TaskQueue>,
    scope: &CodeScope,
    roots: &[String],
    response: &mut serde_json::Value,
    found: bool,
) -> Result<serde_json::Value, String> {
    let known = pg.node_provenance(&provenance::node_ids(response)).await?;
    provenance::annotate(response, &known);
    let mut returned: Vec<(String, i64)> =
        known.values().map(|p| (p.file.clone(), p.indexed_mtime)).collect();
    returned.sort();
    returned.dedup();
    let stale = envelope::stale_files(&returned);

    let (watch, health) = {
        let watcher = RootWatcher::instance(queue.clone())
            .lock()
            .map_err(|e| format!("index_report: watcher lock poisoned: {e}"))?;
        let at = scope.checkout.as_deref().filter(|c| !c.is_empty());
        (at.map(|c| watcher.watch_state_of(Path::new(c))), watcher.health())
    };
    let mut extra: Vec<String> = queue.pending_index_paths(roots).await.into_iter().collect();
    for root in roots {
        extra.extend(health.unflushed_under(Path::new(root)));
    }
    let (pending_count, pending_sample) =
        pg.pending_files_in_scope(&scope.folder_ids, &extra, PENDING_SAMPLE).await?;
    let (parsed_files, as_of) = pg.scope_index_summary(&scope.folder_ids).await?;

    Ok(envelope::build(&IndexFacts {
        scope,
        pending_count,
        pending_sample,
        stale,
        watch,
        as_of,
        parsed_files,
        found,
    }))
}

/// The default wait applies only to a pending set this small: an edit or two,
/// not an initial index.
pub const SMALL_PENDING: usize = 50;
/// How long a read waits by default for a small pending set to drain.
pub const DEFAULT_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);
/// The most a caller may ask a read to wait.
pub const MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long to wait for `pending` paths given the caller's `wait_ms`.
pub fn wait_budget(pending: usize, wait_ms: Option<u64>) -> std::time::Duration {
    match wait_ms {
        _ if pending == 0 => std::time::Duration::ZERO,
        Some(ms) => std::time::Duration::from_millis(ms).min(MAX_WAIT),
        None if pending <= SMALL_PENDING => DEFAULT_WAIT,
        None => std::time::Duration::ZERO,
    }
}

/// Wait, up to the budget, for the index work under `roots` to drain. Returns
/// how long it waited. A wait that runs out is not an error: the read goes
/// ahead and its `index` block reports what is still pending.
pub async fn await_pending(
    queue: &std::sync::Arc<TaskQueue>,
    roots: &[String],
    wait_ms: Option<u64>,
) -> std::time::Duration {
    let started = std::time::Instant::now();
    // A poisoned lock still guards sound data: the watcher's roots and health
    // handle, never a half-written invariant.
    let health = RootWatcher::instance(queue.clone())
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .health();
    let pending = || async {
        let mut n = queue.pending_index_paths(roots).await.len();
        for root in roots {
            n += health.unflushed_under(Path::new(root)).len();
        }
        n
    };
    let budget = wait_budget(pending().await, wait_ms);
    if budget.is_zero() {
        return std::time::Duration::ZERO;
    }
    // Rechecked on every queue event and at least every 100 ms: an edit moving
    // from the watcher's window into the queue sends no event.
    let mut events = queue.sender().subscribe();
    while started.elapsed() < budget && pending().await > 0 {
        let left = budget.saturating_sub(started.elapsed());
        let tick = left.min(std::time::Duration::from_millis(100));
        // Either outcome means "look again": an event, a lagged receiver, or
        // the tick running out.
        tokio::time::timeout(tick, events.recv()).await.ok();
    }
    started.elapsed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::{Task, TaskKind};
    use std::time::Duration;

    /// Breaking mutation: wait by default on any pending set — a read during
    /// an initial index stalls 1.5 s for nothing.
    #[test]
    fn the_default_wait_covers_a_small_pending_set_only() {
        assert_eq!(wait_budget(0, None), Duration::ZERO, "nothing pending");
        assert_eq!(wait_budget(3, None), DEFAULT_WAIT);
        assert_eq!(wait_budget(SMALL_PENDING + 1, None), Duration::ZERO, "an initial index");
        assert_eq!(wait_budget(SMALL_PENDING + 1, Some(4000)), Duration::from_millis(4000));
        assert_eq!(wait_budget(3, Some(0)), Duration::ZERO, "0 turns it off");
        assert_eq!(wait_budget(3, Some(60_000)), MAX_WAIT, "capped");
    }

    /// An edit queued under the checkout: the read waits for its parse, and
    /// no longer.
    #[tokio::test]
    async fn a_read_waits_for_an_edit_to_be_indexed() {
        let q = std::sync::Arc::new(TaskQueue::new());
        let roots = vec!["/w/lane".to_string()];
        q.enqueue(Task::new(TaskKind::ProcessFile, "/w/lane", "/w/lane/src/a.rs")).await;
        let worker = {
            let q = q.clone();
            tokio::spawn(async move {
                let t = q.next_task().await;
                tokio::time::sleep(Duration::from_millis(200)).await;
                q.complete(t.id).await;
            })
        };
        let waited = await_pending(&q, &roots, None).await;
        worker.await.unwrap();
        assert!(waited >= Duration::from_millis(150), "it waited for the parse: {waited:?}");
        assert!(waited < DEFAULT_WAIT, "and stopped once it was done: {waited:?}");
        assert!(q.pending_index_paths(&roots).await.is_empty());
    }

    #[tokio::test]
    async fn a_wait_that_runs_out_still_returns() {
        let q = std::sync::Arc::new(TaskQueue::new());
        let roots = vec!["/w/lane".to_string()];
        q.enqueue(Task::new(TaskKind::ProcessFile, "/w/lane", "/w/lane/src/a.rs")).await;
        let waited = await_pending(&q, &roots, Some(300)).await;
        assert!(
            waited >= Duration::from_millis(300) && waited < Duration::from_millis(1000),
            "{waited:?}"
        );
    }
}
