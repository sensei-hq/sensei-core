//! Recorded production deployments (#108 D-1): read-only forge readers
//! (GitHub Actions, Azure Pipelines) and the release-tag fallback write
//! here; `engine::dora` reads. All deployment SQL lives here.

use super::*;

/// One deployment as a reader records it (borrowed).
#[derive(Debug, Clone)]
pub struct DeploymentWrite<'a> {
    pub repository_id: &'a uuid::Uuid,
    pub environment: &'a str,
    pub external_id: &'a str,
    pub source: &'a str,
    pub outcome: &'a str,
    pub commit_sha: Option<&'a str>,
    pub commit_at: Option<chrono::DateTime<chrono::Utc>>,
    pub deployed_at: chrono::DateTime<chrono::Utc>,
    pub closes_bug_ticket: bool,
    pub tag_derived: bool,
}

/// One stored deployment read back (owned).
#[derive(Debug, Clone, PartialEq)]
pub struct DeploymentRecord {
    pub id: uuid::Uuid,
    pub repository_id: uuid::Uuid,
    pub environment: String,
    pub external_id: String,
    pub source: String,
    pub outcome: String,
    pub commit_sha: Option<String>,
    pub commit_at: Option<chrono::DateTime<chrono::Utc>>,
    pub deployed_at: chrono::DateTime<chrono::Utc>,
    pub closes_bug_ticket: bool,
    pub tag_derived: bool,
}

impl PgStore {
    /// Record one deployment, idempotently per (repository, source,
    /// external_id): a re-sync updates outcome/commit facts in place
    /// instead of duplicating the run. Returns the row id.
    pub async fn upsert_deployment(&self, d: &DeploymentWrite<'_>) -> Result<uuid::Uuid, String> {
        let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.deployments (
                repository_id, environment, external_id, source, outcome,
                commit_sha, commit_at, deployed_at, closes_bug_ticket, tag_derived)
             VALUES ($1,$2,$3,$4::sensei.deployment_source,$5::sensei.deployment_outcome,
                     $6,$7,$8,$9,$10)
             ON CONFLICT (repository_id, source, external_id) DO UPDATE SET
                environment = EXCLUDED.environment,
                outcome = EXCLUDED.outcome,
                commit_sha = EXCLUDED.commit_sha,
                commit_at = EXCLUDED.commit_at,
                deployed_at = EXCLUDED.deployed_at,
                closes_bug_ticket = EXCLUDED.closes_bug_ticket,
                tag_derived = EXCLUDED.tag_derived
             RETURNING id",
        )
        .bind(d.repository_id)
        .bind(d.environment)
        .bind(d.external_id)
        .bind(d.source)
        .bind(d.outcome)
        .bind(d.commit_sha)
        .bind(d.commit_at)
        .bind(d.deployed_at)
        .bind(d.closes_bug_ticket)
        .bind(d.tag_derived)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// Every recorded deployment of a repository, production first by
    /// time. An empty vec is the honest "not measured" — never invented
    /// rows (the tag fallback feeds this only from real tags).
    pub async fn list_deployments(
        &self,
        repository_id: &uuid::Uuid,
    ) -> Result<Vec<DeploymentRecord>, String> {
        use sqlx_core::row::Row;
        let rows = sqlx_core::query::query(
            "SELECT id, repository_id, environment, external_id, source::text AS source,
                    outcome::text AS outcome, commit_sha, commit_at, deployed_at,
                    closes_bug_ticket, tag_derived
               FROM sensei.deployments
              WHERE repository_id = $1
              ORDER BY deployed_at, external_id",
        )
        .bind(repository_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            out.push(DeploymentRecord {
                id: r.try_get("id").map_err(|e| e.to_string())?,
                repository_id: r.try_get("repository_id").map_err(|e| e.to_string())?,
                environment: r.try_get("environment").map_err(|e| e.to_string())?,
                external_id: r.try_get("external_id").map_err(|e| e.to_string())?,
                source: r.try_get("source").map_err(|e| e.to_string())?,
                outcome: r.try_get("outcome").map_err(|e| e.to_string())?,
                commit_sha: r.try_get("commit_sha").map_err(|e| e.to_string())?,
                commit_at: r.try_get("commit_at").map_err(|e| e.to_string())?,
                deployed_at: r.try_get("deployed_at").map_err(|e| e.to_string())?,
                closes_bug_ticket: r.try_get("closes_bug_ticket").map_err(|e| e.to_string())?,
                tag_derived: r.try_get("tag_derived").map_err(|e| e.to_string())?,
            });
        }
        Ok(out)
    }
}
