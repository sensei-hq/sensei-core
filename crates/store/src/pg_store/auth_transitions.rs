//! Assistant auth-mode transitions (openspec assistant-auth-modes):
//! current config flips and the append-only history row, in one
//! transaction. The engine's transition service decides; this layer
//! only writes. Modes travel as `sensei.auth_type` text (`api_key` /
//! `subscription` / `none`); mapping to typed modes is the engine's.

use super::*;

pub const AUTH_MODES_CONFIG_KEY: &str = "assistants.auth_modes";

/// One committed transition, as stored. No secret material exists here
/// by construction — modes, actor, and an optional reason only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthTransitionRow {
    pub id: uuid::Uuid,
    pub surface_kind: String,
    pub surface_id: String,
    pub from_mode: String,
    pub to_mode: String,
    pub actor: String,
    pub reason: Option<String>,
    pub created_at: String,
}

type AuthTransitionTuple =
    (uuid::Uuid, String, String, String, String, String, Option<String>, String);

fn transition_row(t: AuthTransitionTuple) -> AuthTransitionRow {
    AuthTransitionRow {
        id: t.0,
        surface_kind: t.1,
        surface_id: t.2,
        from_mode: t.3,
        to_mode: t.4,
        actor: t.5,
        reason: t.6,
        created_at: t.7,
    }
}

const TRANSITION_COLUMNS: &str = "id, surface_kind, surface_id, from_mode::text, \
     to_mode::text, actor, reason, created_at::text";

/// One decided transition to persist, bundled: persistence functions
/// take at most four positional parameters (architecture rule), and the
/// six fields here are one fact, not six arguments.
pub struct AuthTransitionWrite<'a> {
    pub surface_kind: &'a str,
    pub surface_id: &'a str,
    pub from_mode: &'a str,
    pub to_mode: &'a str,
    pub actor: &'a str,
    pub reason: Option<&'a str>,
}

impl PgStore {
    /// A router's current `authentication_type` (`api_key` / `subscription`
    /// / `none`), or `None` when no router has that name.
    pub async fn router_auth_type(&self, name: &str) -> Result<Option<String>, String> {
        let row: Option<(String,)> = sqlx_core::query_as::query_as(
            "SELECT authentication_type::text FROM gateway.routers WHERE name = $1",
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|r| r.0))
    }

    /// Commit one decided transition: flip the surface's current config
    /// (router column, or the `assistants.auth_modes` JSON merge) and
    /// append its history row, atomically. An unknown router is an error
    /// naming it; nothing is written.
    pub async fn apply_auth_transition(
        &self,
        write: AuthTransitionWrite<'_>,
    ) -> Result<AuthTransitionRow, String> {
        let AuthTransitionWrite { surface_kind, surface_id, from_mode, to_mode, actor, reason } =
            write;
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        match surface_kind {
            "router" => {
                let res = sqlx_core::query::query(
                    "UPDATE gateway.routers
                        SET authentication_type = $1::sensei.auth_type, modified_at = now()
                      WHERE name = $2",
                )
                .bind(to_mode)
                .bind(surface_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
                if res.rows_affected() == 0 {
                    return Err(format!("unknown router {surface_id}"));
                }
            }
            "assistant" => {
                let existing: Option<(String,)> = sqlx_core::query_as::query_as(
                    "SELECT value FROM sensei.config WHERE key = $1 FOR UPDATE",
                )
                .bind(AUTH_MODES_CONFIG_KEY)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
                // A malformed existing value is an error, never an empty
                // merge: defaulting here would silently wipe every
                // sibling assistant's configured mode.
                let mut map: serde_json::Map<String, serde_json::Value> = match existing {
                    None => serde_json::Map::new(),
                    Some((v,)) => serde_json::from_str(&v).map_err(|e| {
                        format!(
                            "{AUTH_MODES_CONFIG_KEY} is malformed JSON ({e}) — \
                             fix or clear it, then retry"
                        )
                    })?,
                };
                map.insert(surface_id.to_string(), serde_json::Value::String(to_mode.to_string()));
                sqlx_core::query::query(
                    "INSERT INTO sensei.config(key, value) VALUES($1, $2)
                     ON CONFLICT(key) DO UPDATE SET value = EXCLUDED.value",
                )
                .bind(AUTH_MODES_CONFIG_KEY)
                .bind(serde_json::Value::Object(map).to_string())
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
            }
            other => return Err(format!("unknown auth surface kind {other}")),
        }
        let row: AuthTransitionTuple = sqlx_core::query_as::query_as(&format!(
            "INSERT INTO sensei.assistant_auth_transitions
                (surface_kind, surface_id, from_mode, to_mode, actor, reason)
             VALUES($1, $2, $3::sensei.auth_type, $4::sensei.auth_type, $5, $6)
             RETURNING {TRANSITION_COLUMNS}"
        ))
        .bind(surface_kind)
        .bind(surface_id)
        .bind(from_mode)
        .bind(to_mode)
        .bind(actor)
        .bind(reason)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(transition_row(row))
    }

    /// A surface's transition history, latest first.
    pub async fn auth_transitions(
        &self,
        surface_kind: &str,
        surface_id: &str,
        limit: i64,
    ) -> Result<Vec<AuthTransitionRow>, String> {
        let rows: Vec<AuthTransitionTuple> = sqlx_core::query_as::query_as(&format!(
            "SELECT {TRANSITION_COLUMNS}
               FROM sensei.assistant_auth_transitions
              WHERE surface_kind = $1 AND surface_id = $2
              ORDER BY created_at DESC, id DESC
              LIMIT $3"
        ))
        .bind(surface_kind)
        .bind(surface_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(transition_row).collect())
    }

    /// The surface's most recent committed transition, if any.
    pub async fn latest_auth_transition(
        &self,
        surface_kind: &str,
        surface_id: &str,
    ) -> Result<Option<AuthTransitionRow>, String> {
        Ok(self.auth_transitions(surface_kind, surface_id, 1).await?.into_iter().next())
    }
}
