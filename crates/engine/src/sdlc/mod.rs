//! SDLC metrics (spec `docs/spec/daemon/tracker-sdlc-metrics.md`): what the AI
//! sessions linked to a ticket did — builds, tests, reviews, holds — derived
//! from captured hook events and read alongside the tracker's own history.

pub mod sprint_replay;
pub mod ticket;

/// Whether `tracker_id`'s adapter reads ticket history (§G8). A missing tracker or an
/// unregistered kind is an error.
pub async fn reads_history(
    pg: &sensei_store::pg_store::PgStore,
    tracker_id: uuid::Uuid,
) -> Result<bool, String> {
    let row = pg
        .tracker_by_id(tracker_id)
        .await?
        .ok_or_else(|| format!("tracker {tracker_id} not found"))?;
    sensei_model::model::tracker::TrackerKind::parse(&row.kind)
        .map(|k| k.capabilities().history)
        .ok_or_else(|| format!("no adapter registered for tracker kind {:?}", row.kind))
}

/// The `sdlc_metrics` reason codes the datafile registers, for tests that check
/// every reason a figure gives is one of them.
#[cfg(any(test, feature = "test-support"))]
pub fn registered_reasons() -> std::collections::HashSet<String> {
    include_str!("../../../../database/import/staging/reason_codes.jsonl")
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).expect("a JSON line"))
        .filter(|v| v["domain"] == "sdlc_metrics")
        .map(|v| v["code"].as_str().unwrap().to_string())
        .collect()
}

#[cfg(test)]
mod capability_tests {
    #[tokio::test]
    async fn a_jira_tracker_reads_history_and_a_missing_tracker_is_an_error() {
        let pg = sensei_store::pg_store::PgStore::test_store().await;
        let (t, _p) = crate::tracker::connect::tests::connected_tracker(&pg).await;
        assert_eq!(super::reads_history(&pg, t).await, Ok(true));
        assert!(super::reads_history(&pg, uuid::Uuid::new_v4()).await.is_err());
    }
}
