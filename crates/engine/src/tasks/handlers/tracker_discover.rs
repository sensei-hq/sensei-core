//! Tracker-discovery task entry points (spec R11): the ingest hook that queues
//! one `TrackerDiscover` per tracker a new session names, and the handler that
//! runs it. What discovery does lives in `crate::tracker::discover`.

use crate::tasks::executor::TaskContext;
use crate::tasks::queue::TaskQueue;
use crate::tasks::{Task, TaskKind};
use crate::tracker::discover::{DiscoverError, Scope};
use crate::tracker::runtime::discover_stored;
use sensei_store::pg_store::PgStore;

/// Ingest hook: queue one discovery per tracker whose candidates include this
/// client session, unless one is already pending. Returns how many were queued.
pub async fn after_ingest(
    pg: &PgStore,
    queue: &TaskQueue,
    client_session_id: &str,
) -> Result<u32, String> {
    let mut queued = 0;
    for tracker_id in pg.trackers_for_client_session(client_session_id).await? {
        let path = tracker_id.to_string();
        if queue.has_pending_kind_path(TaskKind::TrackerDiscover, &path).await {
            continue;
        }
        queue.enqueue(Task::new(TaskKind::TrackerDiscover, "", &path)).await;
        queued += 1;
    }
    Ok(queued)
}

/// `TaskKind::TrackerDiscover`: `task.path` is the tracker id. A busy or paused
/// tracker is not an error — the next ingest queues it again.
pub async fn run_task(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    let id: uuid::Uuid =
        task.path.parse().map_err(|e| format!("tracker id {:?}: {e}", task.path))?;
    let pg = ctx.pg();
    let Some(row) = pg.tracker_by_id(id).await? else { return Ok(0) };
    match discover_stored(pg, &ctx.trackers, &row, Scope::Ingested).await {
        Ok(out) => Ok(out.inserted.len() as u32),
        Err(DiscoverError::Busy | DiscoverError::Paused | DiscoverError::Gone) => Ok(0),
        Err(DiscoverError::Failed(e)) => {
            tracing::warn!(tracker_id = %id, code = e.code(), "tracker discovery failed");
            Err(format!("tracker discovery: {}", e.code()))
        }
        Err(DiscoverError::Db(e)) => Err(format!("tracker discovery: database: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tracker::connect::tests::{connected_tracker, workspace};
    use crate::tracker::test_support::{repo_in, session_with};

    #[tokio::test]
    async fn ingest_queues_one_discovery_per_tracker_while_one_is_pending() {
        let pg = PgStore::test_store().await;
        let (t, p) = connected_tracker(&pg).await;
        let repo = repo_in(&pg, p).await;
        let s = session_with(&pg, Some(repo), &["AUTH-900"], &[]).await;
        let client: (Option<String>,) = sqlx_core::query_as::query_as(
            "SELECT client_session_id FROM activity.sessions WHERE id = $1",
        )
        .bind(s)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        let client = client.0.unwrap();
        let queue = TaskQueue::new();
        assert_eq!(after_ingest(&pg, &queue, &client).await, Ok(1));
        assert_eq!(after_ingest(&pg, &queue, &client).await, Ok(0), "coalesced");
        assert!(
            queue
                .has_pending_kind_path(crate::tasks::TaskKind::TrackerDiscover, &t.to_string())
                .await
        );

        // A session outside every tracker's workspace queues nothing.
        let elsewhere = repo_in(&pg, workspace(&pg).await).await;
        let o = session_with(&pg, Some(elsewhere), &["AUTH-900"], &[]).await;
        let other: (Option<String>,) = sqlx_core::query_as::query_as(
            "SELECT client_session_id FROM activity.sessions WHERE id = $1",
        )
        .bind(o)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(after_ingest(&pg, &TaskQueue::new(), &other.0.unwrap()).await, Ok(0));
    }
}
