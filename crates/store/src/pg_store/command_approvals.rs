//! Command-approval items (#42): persistence for commands a workflow
//! action escalated under `workflow.command_approval` instead of
//! running unattended. One row per ask; `pending` until a human (via
//! Relay or any surface) approves or denies it. Decided rows are the
//! audit record — they are never deleted by the decider path.

use super::*;

#[allow(dead_code, clippy::type_complexity)]
impl PgStore {
    /// Record a pending approval request. Returns its id.
    pub async fn create_command_approval(
        &self,
        argv: &[String],
        cwd: Option<&str>,
        reason: &str,
    ) -> Result<i64, String> {
        let argv_json = serde_json::Value::Array(
            argv.iter().map(|a| serde_json::Value::String(a.clone())).collect(),
        );
        let (id,): (i64,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.command_approvals (argv, cwd, reason)
             VALUES ($1::jsonb, $2, $3) RETURNING id",
        )
        .bind(serde_json::to_string(&argv_json).map_err(|e| e.to_string())?)
        .bind(cwd)
        .bind(reason)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| format!("create_command_approval: {e}"))?;
        Ok(id)
    }

    /// One approval row by id, as the JSON shape every surface renders.
    pub async fn get_command_approval(&self, id: i64) -> Result<Option<serde_json::Value>, String> {
        let rows = sqlx_core::query_as::query_as::<_, ApprovalRow>(
            "SELECT id, argv, cwd, reason, status, decided_by, created_at, decided_at
               FROM sensei.command_approvals WHERE id = $1",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("get_command_approval: {e}"))?;
        Ok(rows.into_iter().next().map(ApprovalRow::into_json))
    }

    /// All pending approvals, oldest first — the inbox queue.
    pub async fn list_pending_command_approvals(&self) -> Result<Vec<serde_json::Value>, String> {
        let rows = sqlx_core::query_as::query_as::<_, ApprovalRow>(
            "SELECT id, argv, cwd, reason, status, decided_by, created_at, decided_at
               FROM sensei.command_approvals
              WHERE status = 'pending'
              ORDER BY created_at ASC, id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("list_pending_command_approvals: {e}"))?;
        Ok(rows.into_iter().map(ApprovalRow::into_json).collect())
    }

    /// Record a decision. Only a `pending` row transitions — a second
    /// decision (race, double-click, stale inbox) reports `false` and
    /// changes nothing, so the first recorded decision stands.
    pub async fn decide_command_approval(
        &self,
        id: i64,
        approve: bool,
        decided_by: &str,
    ) -> Result<bool, String> {
        let status = if approve { "approved" } else { "denied" };
        let result = sqlx_core::query::query(
            "UPDATE sensei.command_approvals
                SET status = $2, decided_by = $3, decided_at = now()
              WHERE id = $1 AND status = 'pending'",
        )
        .bind(id)
        .bind(status)
        .bind(decided_by)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("decide_command_approval: {e}"))?;
        Ok(result.rows_affected() > 0)
    }
}

type ApprovalRow = (
    i64,
    serde_json::Value,
    Option<String>,
    String,
    String,
    Option<String>,
    chrono::DateTime<chrono::Utc>,
    Option<chrono::DateTime<chrono::Utc>>,
);

trait ApprovalRowJson {
    fn into_json(self) -> serde_json::Value;
}

impl ApprovalRowJson for ApprovalRow {
    fn into_json(self) -> serde_json::Value {
        let (id, argv, cwd, reason, status, decided_by, created_at, decided_at) = self;
        serde_json::json!({
            "id": id,
            "argv": argv,
            "cwd": cwd,
            "reason": reason,
            "status": status,
            "decidedBy": decided_by,
            "createdAt": created_at.to_rfc3339(),
            "decidedAt": decided_at.map(|t| t.to_rfc3339()),
        })
    }
}
