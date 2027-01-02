//! #108 D-1: recorded deployments — idempotent upsert + honest listing.
use super::*;

#[tokio::test]
async fn a_resync_updates_in_place_never_duplicates() {
    let s = pg_store().await;
    let repo_key = format!("github.com/ztest-deploy-{}", uuid::Uuid::new_v4());
    let (repo_id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO sensei.repositories (repo_key, remote_url, name) VALUES ($1,$2,$3) RETURNING id",
    )
    .bind(&repo_key)
    .bind(format!("git@github.com:{repo_key}.git"))
    .bind("deploy-fixture")
    .fetch_one(s.pool())
    .await
    .unwrap();
    let at = chrono::DateTime::parse_from_rfc3339("2026-12-01T10:00:00Z").unwrap().fixed_offset();
    let at = at.with_timezone(&chrono::Utc);
    let write = |outcome: &'static str| crate::pg_store::DeploymentWrite {
        repository_id: &repo_id,
        environment: "production",
        external_id: "run-42",
        source: "github_actions",
        outcome,
        commit_sha: Some("abc123"),
        commit_at: Some(at),
        deployed_at: at,
        closes_bug_ticket: false,
        tag_derived: false,
    };
    let first = s.upsert_deployment(&write("success")).await.unwrap();
    let second = s.upsert_deployment(&write("success")).await.unwrap();
    assert_eq!(first, second, "same (repo, source, external) is the same row");
    let rows = s.list_deployments(&repo_id).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, "success");

    // A later outcome for the same run updates the row, still one row.
    s.upsert_deployment(&write("failure")).await.unwrap();
    let rows = s.list_deployments(&repo_id).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, "failure");

    sqlx_core::query::query("DELETE FROM sensei.repositories WHERE id = $1")
        .bind(repo_id)
        .execute(s.pool())
        .await
        .ok();
}

#[tokio::test]
async fn no_connection_no_tags_is_an_empty_sample() {
    // D-1 honesty: a repository with no recorded deployments lists
    // empty — dora reads that as not measured, never as zeroes.
    let s = pg_store().await;
    let repo_key = format!("github.com/ztest-deploy-empty-{}", uuid::Uuid::new_v4());
    let (repo_id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
        "INSERT INTO sensei.repositories (repo_key, remote_url, name) VALUES ($1,$2,$3) RETURNING id",
    )
    .bind(&repo_key)
    .bind(format!("git@github.com:{repo_key}.git"))
    .bind("deploy-empty-fixture")
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert!(s.list_deployments(&repo_id).await.unwrap().is_empty());
    sqlx_core::query::query("DELETE FROM sensei.repositories WHERE id = $1")
        .bind(repo_id)
        .execute(s.pool())
        .await
        .ok();
}
