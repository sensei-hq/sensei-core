//! TG1 · gating eligibility (docs/spec/dojo/targets-and-gates.md §TG1), read from
//! the seeded `sensei.metric_gating` (`import/staging/metric_gating.jsonl`).
use super::*;

#[tokio::test]
async fn gating_reads_eligible_metrics_with_their_comparator() {
    let s = pg_store().await;
    let rows = s.metric_gating().await.unwrap();
    let coverage = rows.iter().find(|r| r.metric_key == "coverage").expect("coverage is gated");
    assert!(coverage.eligible, "coverage is target 2");
    assert!(!coverage.delta_scoped, "an absolute, ratchetable reading");
    assert_eq!(coverage.min_coverage, 0.5);
    assert_eq!(
        coverage.comparator.as_deref(),
        Some(">="),
        "from metrics.direction = higher_better"
    );

    let ftr = rows.iter().find(|r| r.metric_key == "ftr").expect("ftr has a row saying why not");
    assert!(!ftr.eligible, "an insight, never a target");
    assert_eq!(ftr.unit.as_deref(), Some("%"), "the unit is the catalogue's");
}

/// The comparator follows the catalogue's direction, not a copy of it: a
/// lower-is-better metric reads `<=`, and a neutral one has none.
#[tokio::test]
async fn the_comparator_is_derived_from_the_metrics_direction() {
    let s = pg_store().await;
    s.execute_raw(
        "INSERT INTO sensei.metric_gating(metric_id, eligible, delta_scoped, min_coverage, note)
         SELECT id, direction <> 'neutral', false, 1.0, '_test' FROM sensei.metrics
          WHERE key IN ('churn_concentration')
             OR id = (SELECT id FROM sensei.metrics WHERE direction = 'lower_better' ORDER BY key LIMIT 1)
         ON CONFLICT (metric_id) DO NOTHING",
    )
    .await
    .unwrap();
    let (lower,): (String,) = query_as(
        "SELECT key FROM sensei.metrics WHERE direction = 'lower_better' ORDER BY key LIMIT 1",
    )
    .fetch_one(s.pool())
    .await
    .unwrap();
    let rows = s.metric_gating().await.unwrap();
    let of =
        |k: &str| rows.iter().find(|r| r.metric_key == k).unwrap_or_else(|| panic!("{k} gated"));
    assert_eq!(of(&lower).comparator.as_deref(), Some("<="), "{lower} is lower_better");
    assert_eq!(of("churn_concentration").comparator, None, "neutral: no comparator");
    assert!(!of("churn_concentration").eligible);
}

/// A metric with no gating row is not eligible, and is not given a default row.
#[tokio::test]
async fn an_absent_gating_row_is_not_eligible() {
    let s = pg_store().await;
    let (ungated,): (String,) = query_as(
        "SELECT m.key FROM sensei.metrics m
          WHERE NOT EXISTS (SELECT 1 FROM sensei.metric_gating g WHERE g.metric_id = m.id)
          ORDER BY m.key LIMIT 1",
    )
    .fetch_one(s.pool())
    .await
    .unwrap();
    let rows = s.metric_gating().await.unwrap();
    assert!(!rows.is_empty(), "the seed is read");
    assert!(
        rows.iter().all(|r| r.metric_key != ungated),
        "{ungated} has no gating row, so none is invented for it"
    );
}

/// D83 (review r1 M1): a gating read that fails is the caller's error, never an
/// empty list — TG4 reads this list as "which targets exist", so an empty one on
/// a failure would read as "no target can miss". The read is first shown to work,
/// so this cannot pass on a read that always fails.
#[tokio::test]
async fn a_failed_gating_read_is_an_error_not_an_empty_list() {
    let s = pg_store().await;
    assert!(!s.metric_gating().await.unwrap().is_empty(), "the seeded read works first");
    // This test's own clone: the table is gone, so the read cannot be made.
    s.execute_raw("DROP TABLE sensei.metric_gating CASCADE").await.unwrap();
    let read = s.metric_gating().await;
    assert!(read.is_err(), "a failed read is an error, got {read:?}");
}

#[tokio::test]
async fn a_tick_replaces_each_context_whole() {
    // #113: replacing a context removes rows the resolver no longer
    // returns; other contexts are untouched; fetched_at is stamped.
    let s = pg_store().await;
    let repo_key = format!("github.com/ztest-replica-{}", uuid::Uuid::new_v4());
    let repo_id: (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO sensei.repositories (repo_key, remote_url, name) VALUES ($1,$2,$3) RETURNING id",
    )
    .bind(&repo_key)
    .bind(format!("git@github.com:{repo_key}.git"))
    .bind("replica-fixture")
    .fetch_one(s.pool())
    .await
    .unwrap();
    let repo_id = repo_id.0;
    let t1 = uuid::Uuid::new_v4();
    let t2 = uuid::Uuid::new_v4();
    fn row<'a>(
        target_id: &'a uuid::Uuid,
        threshold: f64,
        paths: Option<&'a [String]>,
    ) -> crate::pg_store::TargetResolutionRow<'a> {
        crate::pg_store::TargetResolutionRow {
            target_id,
            level: "workspace",
            metric_key: "coverage",
            paths,
            threshold,
            comparator: ">=",
            mode: "block",
            ratchet: false,
            delta_scoped: false,
            min_coverage: Some(0.5),
            unit: None,
            source_label: Some("Workspace W"),
            set_at: None,
            note: None,
            entitled: true,
            reason_code: None,
        }
    }
    let auth = vec![String::from("auth/**")];
    let first = vec![row(&t1, 0.85, None), row(&t2, 0.9, Some(&auth))];
    assert_eq!(s.replace_target_context(&repo_id, None, None, None, &first).await.unwrap(), 2);
    // Sprint context is a different context — untouched by bare replace.
    let sprint = vec![row(&t1, 0.95, None)];
    s.replace_target_context(&repo_id, Some("SPR-1"), None, None, &sprint).await.unwrap();

    // Resolver now returns only t1 for the bare context.
    let second = vec![row(&t1, 0.86, None)];
    assert_eq!(s.replace_target_context(&repo_id, None, None, None, &second).await.unwrap(), 1);
    let bare = s.list_target_resolutions(&repo_id, None, None, None).await.unwrap();
    assert_eq!(bare.len(), 1, "the vanished target is gone locally");
    assert_eq!(bare[0].threshold, 0.86);

    let spr = s.list_target_resolutions(&repo_id, Some("SPR-1"), None, None).await.unwrap();
    assert_eq!(spr.len(), 1, "other contexts untouched");

    sqlx_core::query::query("DELETE FROM sensei.repositories WHERE id = $1")
        .bind(repo_id)
        .execute(s.pool())
        .await
        .ok();
}

#[tokio::test]
async fn a_reevaluation_replaces_the_head_row_and_resets_shared() {
    // TG4: one row per (target, repository, subject, head); a change
    // result never enters the push queue; marking shared touches
    // exactly the accepted ids.
    let s = pg_store().await;
    let repo_key = format!("github.com/ztest-results-{}", uuid::Uuid::new_v4());
    let (repo_id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO sensei.repositories (repo_key, remote_url, name) VALUES ($1,$2,$3) RETURNING id",
    )
    .bind(&repo_key)
    .bind(format!("git@github.com:{repo_key}.git"))
    .bind("results-fixture")
    .fetch_one(s.pool())
    .await
    .unwrap();
    let target_id = uuid::Uuid::new_v4();
    let fix = serde_json::json!([]);
    let write = |kind: &'static str, verdict: &'static str| crate::pg_store::TargetResultWrite {
        repository_id: &repo_id,
        target_id: &target_id,
        subject_kind: kind,
        subject_key: Some("AUTH-1"),
        head_sha: "head1",
        base_sha: None,
        metric_key: "coverage",
        paths: None,
        level: "workspace",
        mode: "block",
        threshold: 0.85,
        effective_threshold: 0.85,
        comparator: ">=",
        reading: Some(0.77),
        baseline: None,
        coverage: Some(1.0),
        verdict,
        reason_code: None,
        fix_items: &fix,
        fix_title: None,
        fix_detail: None,
        persona_id: None,
    };
    let id1 = s.upsert_target_result(&write("ticket", "missed")).await.unwrap();
    let id2 = s.upsert_target_result(&write("ticket", "met")).await.unwrap();
    assert_eq!(id1, id2, "same head is the same row");
    let queue = s.unshared_target_results(&repo_id, 10).await.unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].verdict, "met", "the replacement verdict is current");

    // A change-subject row never enters the push queue.
    let change_fix = serde_json::json!([]);
    let change = crate::pg_store::TargetResultWrite {
        subject_kind: "change",
        head_sha: "wt1",
        fix_items: &change_fix,
        ..write("ticket", "met")
    };
    s.upsert_target_result(&change).await.unwrap();
    assert_eq!(s.unshared_target_results(&repo_id, 10).await.unwrap().len(), 1);

    // Marking shared touches exactly the accepted ids.
    assert_eq!(s.mark_target_results_shared(&[id1]).await.unwrap(), 1);
    assert!(s.unshared_target_results(&repo_id, 10).await.unwrap().is_empty());

    // Baseline round-trip (set, read back, advance).
    assert_eq!(s.target_baseline(&repo_id, "coverage", None).await.unwrap(), None);
    s.set_target_baseline(&repo_id, "coverage", None, 0.72, 3).await.unwrap();
    assert_eq!(s.target_baseline(&repo_id, "coverage", None).await.unwrap(), Some(0.72));
    s.set_target_baseline(&repo_id, "coverage", None, 0.79, 6).await.unwrap();
    assert_eq!(s.target_baseline(&repo_id, "coverage", None).await.unwrap(), Some(0.79));

    sqlx_core::query::query("DELETE FROM sensei.repositories WHERE id = $1")
        .bind(repo_id)
        .execute(s.pool())
        .await
        .ok();
}
