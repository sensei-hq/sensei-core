//! Production incidents + persisted release-gate results
//! (sensei-core#109, D-2/D-4 store half). Decisions are made by the
//! pure engine core (`engine::dora`); this module only records them
//! and reads them back.

use super::*;

#[allow(dead_code, clippy::type_complexity)]
impl PgStore {
    /// Record a production incident against a deployment. Returns the
    /// incident id.
    pub async fn record_incident(
        &self,
        workspace_id: &uuid::Uuid,
        deployment_id: &uuid::Uuid,
        title: &str,
        blocking: bool,
        opened_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<uuid::Uuid, String> {
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.production_incidents
                (workspace_id, deployment_id, title, blocking, opened_at)
             VALUES ($1, $2, $3, $4, $5) RETURNING id",
        )
        .bind(workspace_id)
        .bind(deployment_id)
        .bind(title)
        .bind(blocking)
        .bind(opened_at)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Mark an incident restored (sets `restored_at`; drives
    /// time-to-restore). No-op when the incident does not exist.
    pub async fn restore_incident(
        &self,
        incident_id: &uuid::Uuid,
        restored_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE sensei.production_incidents SET restored_at = $2 WHERE id = $1",
        )
        .bind(incident_id)
        .bind(restored_at)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// All incidents for a workspace as `(deployment_id, opened_at,
    /// restored_at, blocking)` — the rows `engine::dora` consumes.
    /// Times come back as epoch seconds via `extract(epoch …)`.
    pub async fn list_incidents(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<(uuid::Uuid, i64, Option<i64>, bool)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT deployment_id,
                    extract(epoch from opened_at)::bigint,
                    extract(epoch from restored_at)::bigint,
                    blocking
               FROM sensei.production_incidents
              WHERE workspace_id = $1
              ORDER BY opened_at",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    /// Ids (as text) of currently-open blocking incidents — the gate
    /// input. Open = blocking and not yet restored.
    pub async fn open_blocking_incidents(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<String>, String> {
        let rows: Vec<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT id FROM sensei.production_incidents
              WHERE workspace_id = $1 AND blocking AND restored_at IS NULL
              ORDER BY opened_at",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id,)| id.to_string()).collect())
    }

    /// Persist one release-gate evaluation. `decision` is
    /// `ready|blocked|warned`; `reasons` are the gate's human-readable
    /// strings. A blank override note is stored as NULL (it overrides
    /// nothing and is never kept as an empty string).
    pub async fn record_gate_result(
        &self,
        workspace_id: &uuid::Uuid,
        release_ref: &str,
        decision: &str,
        reasons: &[String],
        override_note: Option<&str>,
    ) -> Result<uuid::Uuid, String> {
        let note = override_note.map(str::trim).filter(|n| !n.is_empty());
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.release_gate_results
                (workspace_id, release_ref, decision, reasons, override_note)
             VALUES ($1, $2, $3, $4, $5) RETURNING id",
        )
        .bind(workspace_id)
        .bind(release_ref)
        .bind(decision)
        .bind(serde_json::json!(reasons))
        .bind(note)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// The latest gate result for a workspace:
    /// `(release_ref, decision, reasons, override_note)`.
    pub async fn latest_gate_result(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Option<(String, String, Vec<String>, Option<String>)>, String> {
        let row: Option<(String, String, serde_json::Value, Option<String>)> =
            sqlx_core::query_as::query_as(
                "SELECT release_ref, decision, reasons, override_note
                   FROM sensei.release_gate_results
                  WHERE workspace_id = $1
                  ORDER BY evaluated_at DESC LIMIT 1",
            )
            .bind(workspace_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(row.map(|(r, d, reasons, note)| {
            let reasons = reasons
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            (r, d, reasons, note)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn incident_lifecycle_and_open_blocking_listing() {
        let pg = PgStore::test_store().await;
        let ws = pg
            .create_workspace(&format!("_test:inc-{}", uuid::Uuid::new_v4()), None, None)
            .await
            .unwrap();
        let dep = uuid::Uuid::new_v4();
        let opened = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let id = pg.record_incident(&ws, &dep, "checkout 500s", true, opened).await.unwrap();
        assert_eq!(pg.open_blocking_incidents(&ws).await.unwrap(), vec![id.to_string()]);

        pg.restore_incident(&id, chrono::DateTime::from_timestamp(1_700_014_400, 0).unwrap())
            .await
            .unwrap();
        assert!(
            pg.open_blocking_incidents(&ws).await.unwrap().is_empty(),
            "restored no longer holds"
        );
        let rows = pg.list_incidents(&ws).await.unwrap();
        assert_eq!(rows, vec![(dep, 1_700_000_000, Some(1_700_014_400), true)]);

        sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
            .bind(ws)
            .execute(pg.pool())
            .await
            .ok();
    }

    #[tokio::test]
    async fn gate_result_round_trips_with_override_note_kept() {
        let pg = PgStore::test_store().await;
        let ws = pg
            .create_workspace(&format!("_test:gate-{}", uuid::Uuid::new_v4()), None, None)
            .await
            .unwrap();
        pg.record_gate_result(
            &ws,
            "v1.2.0-rc1",
            "blocked",
            &["hard-rule violation added by this release: coverage auth/**".into()],
            Some("ship anyway: tracked in #42"),
        )
        .await
        .unwrap();
        let (release_ref, decision, reasons, note) =
            pg.latest_gate_result(&ws).await.unwrap().expect("result recorded");
        assert_eq!(release_ref, "v1.2.0-rc1");
        assert_eq!(decision, "blocked");
        assert_eq!(reasons.len(), 1);
        assert_eq!(note.as_deref(), Some("ship anyway: tracked in #42"));

        // A blank note is never kept as an override.
        pg.record_gate_result(&ws, "v1.2.0-rc2", "blocked", &["x".into()], Some("   "))
            .await
            .unwrap();
        let (_, _, _, note2) = pg.latest_gate_result(&ws).await.unwrap().expect("latest");
        assert_eq!(note2, None);

        sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
            .bind(ws)
            .execute(pg.pool())
            .await
            .ok();
    }
}
