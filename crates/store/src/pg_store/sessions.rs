use super::*;

/// One session's facet reading, validated and grounded by the analyzer
/// (B1, spec 2026-08-26 D1–D5), ready for [`PgStore::save_session_facets`].
/// `goal_tags`/`friction_tags` are `(value, weight)` pairs in closed
/// vocabularies owned by the analyzer (`session_process.rs`).
#[derive(Debug, Clone, PartialEq)]
pub struct SessionFacetDraft {
    pub underlying_goal: Option<String>,
    pub goal_outcome: Option<String>,
    pub primary_success: String,
    pub friction_detail: String,
    pub goal_tags: Vec<(String, i32)>,
    pub friction_tags: Vec<(String, i32)>,
}

/// One scored episode read for profile aggregation (B4a):
/// [`PgStore::skill_episodes`]. `facets` is the stored
/// `props.process.facets` object verbatim; the engine's aggregation
/// parses it defensively.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillEpisodeRow {
    pub session_ref: String,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub stage: Option<String>,
    pub facets: serde_json::Value,
    pub friction_tags: Vec<String>,
    /// B3/F15 outcome inputs (#46): goal judged achieved, token
    /// spend (in+out), and the files this session edited.
    pub accepted: bool,
    pub tokens: i64,
    pub files_edited: Vec<String>,
}

#[allow(dead_code, clippy::type_complexity)]
impl PgStore {
    /// List all sessions across all folders.
    /// List recent sessions, most recently active first. `range_days` (when `Some`)
    /// filters to sessions ACTIVE within the last N days: one that started earlier
    /// and is still going belongs to this week when it has turns in the window —
    /// the same population [`Self::activity_by_hour`] charts, so the list and the
    /// charts cover one set (#65). Powers the Observatory · Sessions digest range
    /// chips (7d/30d/90d); `None` = no time filter. `workspace` (when `Some`)
    /// scopes to one workspace. `agent` (the acp harness, e.g. "claude" / "zed")
    /// lets the digest label each row's assistant.
    pub async fn list_all_sessions(
        &self,
        limit: i64,
        range_days: Option<i64>,
        workspace: Option<&uuid::Uuid>,
    ) -> Result<Vec<serde_json::Value>, String> {
        // Join the workspace name so each session can be labelled, and return the
        // timestamps in the camelCase shape the SessionData wire type and the
        // observatory components actually read (startedAt / completedAt). `corrections`
        // powers the "Corrections" column (first-try / N× rework) per the mockup.
        // `duration` is the gap-aware active-work interval (seconds, so the UI need
        // not parse a Postgres interval); tokens_in/out + provider/model come from the
        // transcript capture (NULL when the source carried none — never a fabricated 0).
        // Read by column, not as a tuple: sqlx caps tuple `FromRow` at 16 columns, and the
        // digest carries 17. `activeByHour` is the R12 split filed by the hour it happened
        // (`[[epoch hour, claude ms, user ms], …]`), NULL until the session is analysed.
        use sqlx_core::row::Row;
        let rows = sqlx_core::query::query(
            "SELECT s.id, p.name, s.task, s.summary, s.outcome::text, s.ftr, s.turns, s.corrections,
                    s.started_at, s.completed_at, s.acp_id,
                    s.tokens_in, s.tokens_out, EXTRACT(EPOCH FROM s.duration)::float8, s.provider, s.model,
                    s.active_by_hour
             FROM activity.sessions s
             LEFT JOIN sensei.workspaces p ON p.id = s.workspace_id
             WHERE ($2::int IS NULL
                    OR coalesce(s.completed_at, s.started_at) >= now() - make_interval(days => $2::int)
                    OR EXISTS (SELECT 1 FROM activity.turns t
                                WHERE t.session_id = s.id
                                  AND t.started_at >= now() - make_interval(days => $2::int)))
               AND ($3::uuid IS NULL OR s.workspace_id = $3)
             ORDER BY coalesce(s.completed_at, s.started_at) DESC LIMIT $1"
        ).bind(limit).bind(range_days).bind(workspace).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        rows.iter()
            .map(|r| -> Result<serde_json::Value, sqlx_core::error::Error> {
                let started: chrono::DateTime<chrono::Utc> = r.try_get(8)?;
                let completed: Option<chrono::DateTime<chrono::Utc>> = r.try_get(9)?;
                Ok(serde_json::json!({
                    "id": r.try_get::<uuid::Uuid, _>(0)?,
                    "workspace": r.try_get::<Option<String>, _>(1)?,
                    "task": r.try_get::<String, _>(2)?,
                    "summary": r.try_get::<Option<String>, _>(3)?,
                    "outcome": r.try_get::<Option<String>, _>(4)?,
                    "ftr": r.try_get::<Option<bool>, _>(5)?,
                    "turns": r.try_get::<i32, _>(6)?,
                    "corrections": r.try_get::<i32, _>(7)?,
                    "startedAt": started.to_rfc3339(),
                    "completedAt": completed.map(|c| c.to_rfc3339()),
                    "agent": r.try_get::<Option<String>, _>(10)?,
                    "tokensIn": r.try_get::<Option<i64>, _>(11)?,
                    "tokensOut": r.try_get::<Option<i64>, _>(12)?,
                    "durationSecs": r.try_get::<Option<f64>, _>(13)?,
                    "provider": r.try_get::<Option<String>, _>(14)?,
                    "model": r.try_get::<Option<String>, _>(15)?,
                    "activeByHour": r.try_get::<Option<serde_json::Value>, _>(16)?,
                }))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// Work by the hour it happened, for the Sessions charts (user, 2026-10-29): per hour
    /// (ms since the epoch ÷ 3600000), `[hour, turns, corrected turns, tokens in, tokens out]`
    /// from the turns themselves, so a session that ran for days counts on every day it
    /// ran. Turns and corrections are yours: an automated prompt's turn (a `/loop` tick,
    /// a peer message) is left out, an unlabelled one counted. Tokens are every turn's,
    /// NULL in an hour no transcript turn was captured for — unknown, never 0. Scoped like [`Self::list_all_sessions`]: `range_days` back from now, and
    /// the session's workspace.
    pub async fn activity_by_hour(
        &self,
        range_days: Option<i64>,
        workspace: Option<&uuid::Uuid>,
    ) -> Result<serde_json::Value, String> {
        let rows: Vec<(i64, i64, i64, Option<i64>, Option<i64>)> = sqlx_core::query_as::query_as(
            "WITH t AS (
                SELECT floor(extract(epoch FROM t.started_at) / 3600)::bigint AS h,
                       count(*) AS turns, count(*) FILTER (WHERE t.is_correction) AS corrections
                  FROM activity.turns t JOIN activity.sessions s ON s.id = t.session_id
                 WHERE ($1::int IS NULL OR t.started_at >= now() - make_interval(days => $1::int))
                   AND ($2::uuid IS NULL OR s.workspace_id = $2)
                   AND coalesce(t.origin, 'human') = 'human'
                 GROUP BY 1),
             k AS (
                SELECT floor(extract(epoch FROM tt.started_at) / 3600)::bigint AS h,
                       sum(tt.tokens_in)::bigint AS tokens_in, sum(tt.tokens_out)::bigint AS tokens_out
                  FROM activity.transcript_turns tt JOIN activity.sessions s ON s.client_session_id = tt.session_id
                 WHERE ($1::int IS NULL OR tt.started_at >= now() - make_interval(days => $1::int))
                   AND ($2::uuid IS NULL OR s.workspace_id = $2)
                 GROUP BY 1)
             SELECT coalesce(t.h, k.h), coalesce(t.turns, 0), coalesce(t.corrections, 0), k.tokens_in, k.tokens_out
               FROM t FULL JOIN k ON k.h = t.h
              ORDER BY 1",
        )
        .bind(range_days)
        .bind(workspace)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(serde_json::Value::Array(
            rows.into_iter()
                .map(|(h, turns, corr, tin, tout)| serde_json::json!([h, turns, corr, tin, tout]))
                .collect(),
        ))
    }

    // ── Extensions ────────────────────────────────────────────────────

    pub async fn create_snapshot(&self, snap: &SnapshotRow<'_>) -> Result<uuid::Uuid, String> {
        let &SnapshotRow { session_id, folder_id, kind, progress, next_step, completed_steps } =
            snap;
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO activity.snapshots(session_id, folder_id, kind, progress_summary, next_step_hint, completed_steps) VALUES($1, $2, $3::sensei.snapshot_kind, $4, $5, $6) RETURNING id"
        ).bind(session_id).bind(folder_id).bind(kind).bind(progress).bind(next_step).bind(completed_steps)
            .fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    pub async fn get_latest_snapshot(
        &self,
        session_id: &uuid::Uuid,
    ) -> Result<Option<serde_json::Value>, String> {
        let row: Option<(uuid::Uuid, String, String, Option<String>, Vec<String>, chrono::DateTime<chrono::Utc>)> =
            sqlx_core::query_as::query_as(
                "SELECT id, kind::text, progress_summary, next_step_hint, completed_steps, created_at FROM activity.snapshots WHERE session_id = $1 ORDER BY created_at DESC LIMIT 1"
            ).bind(session_id).fetch_optional(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.map(|(id, kind, progress, next, steps, ts)| {
            serde_json::json!({ "id": id, "kind": kind, "progress_summary": progress, "next_step_hint": next, "completed_steps": steps, "created_at": ts.to_rfc3339() })
        }))
    }

    // ── Detected Patterns (inference) ──────────────────────────────────

    pub async fn create_session(
        &self,
        folder_id: &uuid::Uuid,
        task: &str,
        acp_id: Option<&str>,
    ) -> Result<uuid::Uuid, String> {
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO activity.sessions(folder_id, task, acp_id) VALUES($1, $2, $3) RETURNING id"
        ).bind(folder_id).bind(task).bind(acp_id)
            .fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Close a session. `id` may be the row id OR the assistant's own session id
    /// (`client_session_id`) — the second is what an agent holds: its SessionStart
    /// context names Claude Code's session id, and the row is keyed on it (#238).
    ///
    /// Returns whether a session was found. A miss is `Ok(false)`, never a silent
    /// success: matching `id` alone turned every agent's close into an UPDATE of
    /// zero rows that answered `{"ok": true}`.
    pub async fn complete_session(&self, row: &SessionOutcomeRow<'_>) -> Result<bool, String> {
        // EXHAUSTIVE (#161): a field added to `SessionOutcomeRow` stops this
        // compiling until someone binds it.
        let SessionOutcomeRow {
            id,
            outcome,
            ftr,
            turns,
            corrections,
            summary,
            tokens_in,
            tokens_out,
        } = row;
        // summary/tokens are COALESCE'd so a caller that omits them doesn't wipe a
        // previously-set value; these columns exist on activity.sessions and were
        // being silently dropped (the MCP schema advertised them).
        let res = sqlx_core::query::query(
            "UPDATE activity.sessions SET outcome = $2::sensei.session_outcome, ftr = $3, turns = $4, corrections = $5, \
             summary = COALESCE($6, summary), tokens_in = COALESCE($7, tokens_in), tokens_out = COALESCE($8, tokens_out), \
             completed_at = now() WHERE id = $1 OR client_session_id = $1::text"
        ).bind(id).bind(outcome).bind(ftr).bind(turns).bind(corrections)
            .bind(summary).bind(tokens_in).bind(tokens_out)
            .execute(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(res.rows_affected() > 0)
    }

    /// Find-or-create the `activity.sessions` row for an assistant
    /// `client_session_id`, attributing it to `folder_id`/`workspace_id`. Marks it
    /// completed when `is_end` (Stop / SessionEnd). Idempotent per
    /// client_session_id so every hook event of a session folds into one row (#31).
    pub async fn record_session_event(
        &self,
        event: &SessionEventRow<'_>,
    ) -> Result<uuid::Uuid, String> {
        let &SessionEventRow { client_session_id, folder_id, workspace_id, family, is_end } = event;
        // Derive the durable repo anchor from folder_id in the SAME write (spec 2026-08-18):
        // repo_anchor_for walks folder_id's abs_path up to its owning repo, so the session
        // attaches to a repo (repo_folder_id + repo_key) no matter which subfolder the cwd
        // landed in — and survives a prune of that folder (folder_id is SET NULL). folder_id
        // stays raw cwd provenance. This is how every caller (live hooks, repair, synthesis)
        // routes through the one shared mapper without a signature change.
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "WITH anchor AS (
                 SELECT a.repo_folder_id,
                        a.workspace_id AS anchor_workspace,
                        COALESCE(rf.remote_urls->0->>'url', a.repo_abs_path) AS repo_key
                   FROM sensei.folders f
                   JOIN LATERAL sensei.repo_anchor_for(f.abs_path) a ON true
                   JOIN sensei.folders rf ON rf.id = a.repo_folder_id
                  WHERE f.id = $2
             )
             INSERT INTO activity.sessions
                 (client_session_id, folder_id, workspace_id, acp_id, completed_at, repo_folder_id, repo_key)
             SELECT $1, $2,
                    COALESCE((SELECT anchor_workspace FROM anchor), $3), $4,
                    CASE WHEN $5 THEN now() ELSE NULL END,
                    (SELECT repo_folder_id FROM anchor),
                    (SELECT repo_key FROM anchor)
             ON CONFLICT (client_session_id) WHERE client_session_id IS NOT NULL
             DO UPDATE SET
                 completed_at   = CASE WHEN $5 THEN now() ELSE activity.sessions.completed_at END,
                 workspace_id   = COALESCE(activity.sessions.workspace_id, EXCLUDED.workspace_id),
                 repo_folder_id = COALESCE(activity.sessions.repo_folder_id, EXCLUDED.repo_folder_id),
                 repo_key       = COALESCE(activity.sessions.repo_key, EXCLUDED.repo_key)
             RETURNING id"
        ).bind(client_session_id).bind(folder_id).bind(workspace_id).bind(family).bind(is_end)
         .fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Resolve `activity.sessions.id` (observatory UUID) → `client_session_id`
    /// (the string the assistant's hook writer stamps on every
    /// `activity.assistant_events` row). The Replay endpoint (#84 Slice C)
    /// needs this because `assistant_events.session_id` is the client id,
    /// not the UUID.
    pub async fn get_session_client_id(&self, id: &uuid::Uuid) -> Result<Option<String>, String> {
        let row: Option<(Option<String>,)> = sqlx_core::query_as::query_as(
            "SELECT client_session_id FROM activity.sessions WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.and_then(|(c,)| c))
    }

    pub async fn get_session(&self, id: &uuid::Uuid) -> Result<Option<serde_json::Value>, String> {
        // folder_id is nullable since P1 (a pruned raw-cwd folder SET-NULLs it; the session
        // survives via repo_folder_id) — decode as Option so a pruned row doesn't error.
        let row: Option<(uuid::Uuid, Option<uuid::Uuid>, String, Option<String>, Option<String>, Option<bool>, i32, i32, chrono::DateTime<chrono::Utc>, Option<chrono::DateTime<chrono::Utc>>, Option<i64>, Option<i64>, Option<f64>, Option<String>, Option<String>, Option<String>)> =
            sqlx_core::query_as::query_as(
                "SELECT id, folder_id, task, acp_id, outcome::text, ftr, turns, corrections, started_at, completed_at, \
                        tokens_in, tokens_out, EXTRACT(EPOCH FROM duration)::float8, provider, model, host FROM activity.sessions WHERE id = $1"
            ).bind(id).fetch_optional(&self.pool).await.map_err(|e| e.to_string())?;

        Ok(row.map(
            |(
                id,
                fid,
                task,
                acp,
                outcome,
                ftr,
                turns,
                corr,
                started,
                completed,
                tokens_in,
                tokens_out,
                duration_secs,
                provider,
                model,
                host,
            )| {
                serde_json::json!({
                    "id": id, "folder_id": fid, "task": task, "acp_id": acp,
                    "outcome": outcome, "ftr": ftr, "turns": turns, "corrections": corr,
                    "started_at": started.to_rfc3339(),
                    "completed_at": completed.map(|t| t.to_rfc3339()),
                    "tokensIn": tokens_in, "tokensOut": tokens_out, "durationSecs": duration_secs,
                    "provider": provider, "model": model,
                    // The editor the session ran in (#455); null for a terminal session.
                    "host": host,
                })
            },
        ))
    }

    pub async fn list_sessions_by_folder(
        &self,
        folder_id: &uuid::Uuid,
        limit: i64,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, Option<String>, Option<bool>, i32, chrono::DateTime<chrono::Utc>)> =
            sqlx_core::query_as::query_as(
                "SELECT id, task, outcome::text, ftr, corrections, started_at FROM activity.sessions WHERE folder_id = $1 ORDER BY started_at DESC LIMIT $2"
            ).bind(folder_id).bind(limit).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;

        Ok(rows.into_iter().map(|(id, task, outcome, ftr, corr, started)| {
            serde_json::json!({ "id": id, "task": task, "outcome": outcome, "ftr": ftr, "corrections": corr, "started_at": started.to_rfc3339() })
        }).collect())
    }

    // ── Assistant events ───────────────────────────────────────────────

    /// Insert a hook event payload into activity.assistant_events.
    /// session_id is the assistant's string session ID (not a DB UUID).
    /// assistant_family identifies the source (claude, cursor, zed, …); defaults to 'claude'.
    pub async fn insert_hook_event(&self, row: &HookEventRow<'_>) -> Result<i64, String> {
        // EXHAUSTIVE (#161): a field added to `HookEventRow` stops this
        // compiling until someone binds it.
        let HookEventRow {
            session_id,
            assistant_family,
            event_type,
            tool_name,
            cwd,
            ts,
            success,
            payload,
        } = row;
        let row: (i64,) = sqlx_core::query_as::query_as(
            "INSERT INTO activity.assistant_events \
             (session_id, family, event_type, tool_name, cwd, ts, success, payload) \
             VALUES($1, $2::sensei.assistant_family, $3, $4, $5, $6, $7, $8) RETURNING id",
        )
        .bind(session_id)
        .bind(assistant_family)
        .bind(event_type)
        .bind(tool_name)
        .bind(cwd)
        .bind(ts)
        .bind(success)
        .bind(payload)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Insert a hook event only if an identical one isn't already stored, and
    /// return the new id (`None` when it was a duplicate). Used by the capture
    /// drain ([`crate::tasks::capture_drain`]) to import dead-lettered events
    /// without twinning a row the daemon already committed in the rare
    /// "curl timed out after the insert succeeded" race. Dedup is on the payload
    /// (identical on both the live POST and the fallback line) so it holds even
    /// though the two paths stamp `ts` independently.
    pub async fn insert_hook_event_if_absent(
        &self,
        row: &HookEventRow<'_>,
    ) -> Result<Option<i64>, String> {
        // EXHAUSTIVE (#161): a field added to `HookEventRow` stops this
        // compiling until someone binds it.
        let HookEventRow {
            session_id,
            assistant_family,
            event_type,
            tool_name,
            cwd,
            ts,
            success,
            payload,
        } = row;
        let row: Option<(i64,)> = sqlx_core::query_as::query_as(
            "INSERT INTO activity.assistant_events \
             (session_id, family, event_type, tool_name, cwd, ts, success, payload) \
             SELECT $1, $2::sensei.assistant_family, $3, $4, $5, $6, $7, $8 \
             WHERE NOT EXISTS ( \
               SELECT 1 FROM activity.assistant_events \
               WHERE session_id = $1 AND event_type = $3 \
                 AND tool_name IS NOT DISTINCT FROM $4 AND payload = $8 \
             ) RETURNING id",
        )
        .bind(session_id)
        .bind(assistant_family)
        .bind(event_type)
        .bind(tool_name)
        .bind(cwd)
        .bind(ts)
        .bind(success)
        .bind(payload)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|r| r.0))
    }

    /// Enrich up to `limit` un-enriched `activity.assistant_events` rows (the
    /// EnrichAssistantEvents worker step) — the POST-UPDATE half of the base-insert +
    /// post-update split: the hot capture path inserts raw (derived cols NULL,
    /// `enriched_at` NULL), and this derives the analyzable attributes in batches from
    /// the row's OWN `tool_name` + `payload->tool_input` + `cwd`. So it uniformly
    /// enriches forward-captured events, the historical backlog, and transcript-
    /// backfilled events (all land raw). Returns the number of rows enriched (`0` when
    /// the backlog is drained). Idempotent: only touches `enriched_at IS NULL` rows.
    ///
    /// Derivation (assistant-agnostic where it can be; keyed to the Claude/MCP naming
    /// that every current event uses):
    /// - `repository_id` = the `cwd`'s nearest repo-anchored folder's repository
    ///   (`repo_anchor_for(cwd)` → `folders.repository_id`); NULL when `cwd` is outside
    ///   any tracked checkout (honest — never fabricated).
    /// - `plugin`/`method` parsed from the MCP tool name (`mcp__plugin_<plugin>_<server>__<method>`).
    /// - `tool_kind` ∈ {mcp, bash, skill, agent, builtin}.
    /// - `call_info` = the most specific arg from `tool_input` (the bash command, skill
    ///   name, subagent type, …), capped so a giant command never bloats the row.
    ///
    /// `FOR UPDATE SKIP LOCKED` so concurrent worker ticks don't collide.
    pub async fn enrich_assistant_events(&self, limit: i64) -> Result<u64, String> {
        let res = sqlx_core::query::query(
            "WITH batch AS ( \
                 SELECT id FROM activity.assistant_events \
                  WHERE enriched_at IS NULL \
                  ORDER BY id LIMIT $1 FOR UPDATE SKIP LOCKED \
             ) \
             UPDATE activity.assistant_events ae SET \
                 repository_id = ( \
                     SELECT f.repository_id FROM sensei.repo_anchor_for(ae.cwd) ra \
                       JOIN sensei.folders f ON f.id = ra.repo_folder_id LIMIT 1), \
                 plugin = CASE WHEN starts_with(ae.tool_name, 'mcp__plugin_') \
                               THEN substring(ae.tool_name from '^mcp__plugin_([^_]+)_') END, \
                 method = CASE WHEN starts_with(ae.tool_name, 'mcp__') \
                               THEN regexp_replace(ae.tool_name, '^.*__', '') END, \
                 tool_kind = CASE \
                               WHEN ae.tool_name IS NULL THEN NULL \
                               WHEN starts_with(ae.tool_name, 'mcp__') THEN 'mcp' \
                               WHEN ae.tool_name = 'Bash' THEN 'bash' \
                               WHEN ae.tool_name = 'Skill' THEN 'skill' \
                               WHEN ae.tool_name IN ('Agent', 'Task') THEN 'agent' \
                               ELSE 'builtin' END, \
                 call_info = left(coalesce( \
                               ae.payload->'tool_input'->>'command', \
                               ae.payload->'tool_input'->>'skill', \
                               ae.payload->'tool_input'->>'subagent_type', \
                               ae.payload->'tool_input'->>'name', \
                               ae.payload->'tool_input'->>'description'), 2000), \
                 enriched_at = now() \
             FROM batch b WHERE ae.id = b.id",
        )
        .bind(limit)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// Newest hook_event timestamp (epoch ms) for an assistant family, or None
    /// when the daemon has never recorded one for it. `assistant_family` is a
    /// Postgres enum, so bind with the explicit cast.
    pub async fn latest_hook_event_ts(&self, family: &str) -> Result<Option<i64>, String> {
        let row: (Option<i64>,) = sqlx_core::query_as::query_as(
            "SELECT max(ts) FROM activity.assistant_events WHERE family = $1::sensei.assistant_family"
        )
        .bind(family)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// All assistant events for one session (by its string `session_id`),
    /// oldest-first, projected to the fields session enrichment reads (#66).
    pub async fn get_hook_events_for_session(
        &self,
        client_session_id: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(String, Option<String>, i64, serde_json::Value)> =
            sqlx_core::query_as::query_as(
                "SELECT event_type, tool_name, ts, payload FROM activity.assistant_events
             WHERE session_id = $1 ORDER BY ts",
            )
            .bind(client_session_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(event_type, tool_name, ts, payload)| {
            serde_json::json!({ "event_type": event_type, "tool_name": tool_name, "ts": ts, "payload": payload })
        }).collect())
    }

    /// Same as [`get_hook_events_for_session`] but also returns the DB row id
    /// so the verdict classifier (#90) can reference each `PostToolUse` by
    /// its `activity.assistant_events.id`.
    pub async fn get_hook_events_for_session_with_id(
        &self,
        client_session_id: &str,
    ) -> Result<Vec<(i64, String, Option<String>, i64, serde_json::Value)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT id, event_type, tool_name, ts, payload FROM activity.assistant_events
             WHERE session_id = $1 ORDER BY ts",
        )
        .bind(client_session_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    /// Mark a workspace's captured sessions for RE-enrichment (a backfill request) —
    /// clears `analyzed_at` so the next `AnalyzeWorkspace` re-derives every session
    /// from scratch with the current logic (used while metrics are being refined).
    /// Only sessions with a `client_session_id` (hook/transcript-captured) are
    /// reset, selected by `workspace_id` as `get_workspace_sessions_needing_enrichment`
    /// selects them — most sessions carry no folder. Returns the number marked.
    pub async fn reset_workspace_sessions_for_reenrichment(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<u64, String> {
        let res = sqlx_core::query::query(
            "UPDATE activity.sessions SET analyzed_at = NULL
              WHERE workspace_id = $1 AND client_session_id IS NOT NULL",
        )
        .bind(workspace_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// Per-tool usage breakdown for a workspace (Pass 2c) — the tools the ACPs
    /// actually invoked, summed from `sessions.props.tool_usage`
    /// (`{tool: {pre, post, failed}}`) across the workspace's sessions. This is the
    /// "which tools were used" view behind the tool-usage bubble + evidence — a
    /// RAW-invocation count, distinct from the `unused_tools` metric's
    /// verdict-based `used_tools`. Ordered by calls desc; capped by `limit`.
    pub async fn get_workspace_tool_breakdown(
        &self,
        workspace_id: &uuid::Uuid,
        limit: i64,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(String, i64, i64, i64)> = sqlx_core::query_as::query_as(
            "SELECT e.tool,
                    coalesce(sum((e.v->>'post')::int), 0)::int8   AS calls,
                    coalesce(sum((e.v->>'failed')::int), 0)::int8 AS failed,
                    count(*)::int8                                AS sessions
               FROM activity.sessions s
               JOIN sensei.folder_workspaces fp ON fp.folder_id = s.folder_id,
                    jsonb_each(s.props->'tool_usage') AS e(tool, v)
              WHERE fp.workspace_id = $1
                AND s.props ? 'tool_usage'
                AND jsonb_typeof(s.props->'tool_usage') = 'object'
              GROUP BY e.tool
              ORDER BY calls DESC, e.tool
              LIMIT $2",
        )
        .bind(workspace_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(tool, calls, failed, sessions)| {
            serde_json::json!({ "tool": tool, "calls": calls, "failed": failed, "sessions": sessions })
        }).collect())
    }

    /// Merge `props.resumed = true` onto a session (Phase B): it carried an
    /// in-session `command_invoked{action:resume}` marker, so it was reopened /
    /// continued — the read path shows "resumed" and never treats it as abandoned.
    /// Idempotent; guarded so a steady-state re-enrich changes 0 rows.
    pub async fn set_session_resumed(
        &self,
        session_id: &uuid::Uuid,
        resumed: bool,
    ) -> Result<u64, String> {
        let res = sqlx_core::query::query(
            "UPDATE activity.sessions
                SET props = coalesce(props, '{}'::jsonb) || jsonb_build_object('resumed', $2::bool)
              WHERE id = $1
                AND coalesce((props->>'resumed')::bool, false) IS DISTINCT FROM $2",
        )
        .bind(session_id)
        .bind(resumed)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// Store a session's deterministic drill-down `evidence` (Phase C) — the real
    /// transcript moments grounding its signals. Computed off-wire during
    /// enrichment; the drill-down reads it back verbatim. Guarded so a steady-state
    /// re-enrich changes 0 rows.
    pub async fn set_session_evidence(
        &self,
        session_id: &uuid::Uuid,
        evidence: &serde_json::Value,
    ) -> Result<u64, String> {
        let res = sqlx_core::query::query(
            "UPDATE activity.sessions SET evidence = $2
              WHERE id = $1 AND evidence IS DISTINCT FROM $2",
        )
        .bind(session_id)
        .bind(evidence)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// Store (or clear) a session's Phase-D `trouble` case in `props.trouble` — a
    /// Claude trouble hint with its context-pressure correlation. `null` removes
    /// the key (most sessions have no trouble). Guarded so a steady-state re-enrich
    /// changes 0 rows.
    pub async fn set_session_trouble(
        &self,
        session_id: &uuid::Uuid,
        trouble: &serde_json::Value,
    ) -> Result<u64, String> {
        let res = if trouble.is_null() {
            sqlx_core::query::query(
                "UPDATE activity.sessions SET props = props - 'trouble'
                  WHERE id = $1 AND props ? 'trouble'",
            )
            .bind(session_id)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?
        } else {
            sqlx_core::query::query(
                "UPDATE activity.sessions
                    SET props = coalesce(props, '{}'::jsonb) || jsonb_build_object('trouble', $2)
                  WHERE id = $1 AND (props->'trouble') IS DISTINCT FROM $2",
            )
            .bind(session_id)
            .bind(trouble)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?
        };
        Ok(res.rows_affected())
    }

    /// The most recent `TodoWrite` event for a session: its `(payload, cwd)`.
    /// `None` when the session has no `TodoWrite` yet. Feeds the relay
    /// segment-publish path (P2) — `payload` holds the todo list
    /// (`payload.tool_input.todos`, projected by [`crate::dojo::relay_project`]);
    /// `cwd` names the working folder for the run title. Reads the jsonb column
    /// straight into `serde_json::Value` (same pattern as
    /// [`Self::get_hook_events_for_session`]).
    pub async fn latest_todowrite(
        &self,
        session_id: &str,
    ) -> Result<Option<(serde_json::Value, Option<String>)>, String> {
        let row: Option<(serde_json::Value, Option<String>)> = sqlx_core::query_as::query_as(
            "SELECT payload, cwd FROM activity.assistant_events
             WHERE session_id = $1 AND tool_name = 'TodoWrite' ORDER BY ts DESC LIMIT 1",
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row)
    }

    /// Upsert a batch of tool-call verdicts (#90). Idempotent: repeated calls
    /// with a new heuristic just refresh the row (`ON CONFLICT (event_id) DO
    /// UPDATE`). Returns the number of rows written.
    pub async fn upsert_verdicts_batch(
        &self,
        rows: &[(String, i64, Option<String>, &'static str, f32, String)],
    ) -> Result<usize, String> {
        if rows.is_empty() {
            return Ok(0);
        }
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        for (session_id, event_id, tool_name, verdict, confidence, reason) in rows {
            sqlx_core::query::query(
                "INSERT INTO sensei.tool_call_verdicts \
                    (session_id, event_id, tool_name, verdict, confidence, reason, classified_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, now()) \
                 ON CONFLICT (event_id) DO UPDATE SET \
                    tool_name = EXCLUDED.tool_name, \
                    verdict = EXCLUDED.verdict, \
                    confidence = EXCLUDED.confidence, \
                    reason = EXCLUDED.reason, \
                    classified_at = now()",
            )
            .bind(session_id)
            .bind(event_id)
            .bind(tool_name)
            .bind(*verdict)
            .bind(*confidence)
            .bind(reason)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(rows.len())
    }

    /// Distinct session ids that still need verdict classification: sessions
    /// with a `PostToolUse` event inside the window that have no rows in
    /// `sensei.tool_call_verdicts` yet. Feeds the scheduled classifier
    /// (`ClassifyPendingVerdicts`) so the Health-tab aggregate reflects every
    /// session, not just the ones whose Replay tab was opened.
    ///
    /// Unclassified-only is a cheap gap-fill: it bounds the per-tick cost so we
    /// don't re-classify the whole corpus each scheduler tick. Correctness for
    /// anything already classified is covered by `upsert_verdicts_batch`'s
    /// idempotent upsert.
    ///
    /// `assistant_events.ts` is epoch millis (bigint), so the window cutoff is
    /// computed in millis — mirrors `get_tools_health`'s 14-day `PostToolUse`
    /// window; the parametrised-days form mirrors `get_verdict_split_per_tool`.
    /// Session-less events (`session_id = ''`) are excluded — they'd otherwise
    /// collapse every unattached event into one pseudo-session.
    pub async fn unclassified_verdict_sessions(
        &self,
        window_days: i32,
    ) -> Result<Vec<String>, String> {
        let rows: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT DISTINCT h.session_id
               FROM activity.assistant_events h
              WHERE h.event_type = 'PostToolUse'
                AND h.session_id <> ''
                AND h.ts >= (extract(epoch from now() - ($1::int || ' days')::interval) * 1000)::bigint
                AND NOT EXISTS (
                    SELECT 1 FROM sensei.tool_call_verdicts v WHERE v.session_id = h.session_id
                )"
        )
        .bind(window_days)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(s,)| s).collect())
    }

    // ── #84 Track 2 Slice B — MCP tool manifest cache ─────────────────────

    /// Per-tool verdict counts (`used` / `partial` / `ignored`) over the
    /// last N days. Feeds the Health tab's "usage split %" via
    /// `aggregate_tool_insights` (#84 T2 Slice D). Zero-row tools that
    /// still appear in `tool_usage_stats` land with all-zero counts on the
    /// caller side; this method returns only tools that have at least one
    /// classified verdict in the window.
    pub async fn get_verdict_split_per_tool(
        &self,
        days: i32,
    ) -> Result<Vec<(String, i64, i64, i64)>, String> {
        let rows: Vec<(String, i64, i64, i64)> = sqlx_core::query_as::query_as(
            "SELECT COALESCE(tool_name, '') AS tool_name,
                    count(*) FILTER (WHERE verdict = 'used')::bigint    AS used,
                    count(*) FILTER (WHERE verdict = 'partial')::bigint AS partial,
                    count(*) FILTER (WHERE verdict = 'ignored')::bigint AS ignored
               FROM sensei.tool_call_verdicts
              WHERE classified_at > now() - ($1::int || ' days')::interval
              GROUP BY tool_name
              HAVING count(*) > 0",
        )
        .bind(days)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    // ── #83 T1 commands surface — folder_commands writer + reader ────────

    /// Session timeline for the Replay tab (#84 T2 Slice C). Same
    /// paired-call shape as [`get_session_tool_calls`], but also joins
    /// `sensei.tool_call_verdicts` (#90) on the underlying PostToolUse
    /// event id so each row carries the usage verdict.
    ///
    /// Reads [`sensei.session_tool_calls`] — the one pairing — and joins
    /// verdicts on its `response_id` (the PostToolUse event id).
    pub async fn get_session_replay_timeline(
        &self,
        session_id: &str,
        limit: i32,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(
            i64,                       // pre_id (call_id)
            Option<i64>,               // post_id
            String,                    // tool_name
            String,                    // family
            serde_json::Value,         // request
            Option<serde_json::Value>, // response
            Option<bool>,              // success
            i64,                       // pre_ts
            Option<i64>,               // post_ts
            Option<i64>,               // duration_ms
            Option<String>,            // verdict
            Option<f32>,               // confidence
            Option<String>,            // reason
        )> = sqlx_core::query_as::query_as(
            // ONE pairing, the view's (by `tool_use_id`). This used to
            // recompute an order-based pairing of its own, which paired 69% of
            // parallel calls with another call's response and so hung their
            // verdicts on the wrong row (#238). `response_id` is the
            // PostToolUse event id the verdicts key on.
            "SELECT c.call_id, c.response_id, c.tool_name, c.family::text,
                    c.request, c.response, c.success,
                    c.started_at_ms, c.completed_at_ms, c.duration_ms,
                    v.verdict, v.confidence, v.reason
               FROM sensei.session_tool_calls c
               LEFT JOIN sensei.tool_call_verdicts v ON v.event_id = c.response_id
              WHERE c.session_id = $1
              ORDER BY c.started_at_ms ASC
             LIMIT $2",
        )
        .bind(session_id)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    pre_id,
                    post_id,
                    tool_name,
                    family,
                    request,
                    response,
                    success,
                    pre_ts,
                    post_ts,
                    duration_ms,
                    verdict,
                    confidence,
                    reason,
                )| {
                    serde_json::json!({
                        "callId":         pre_id,
                        "postEventId":    post_id,
                        "toolName":       tool_name,
                        "family":         family,
                        "request":        request,
                        "response":       response,
                        "success":        success,
                        "startedAtMs":    pre_ts,
                        "completedAtMs":  post_ts,
                        "durationMs":     duration_ms,
                        "inFlight":       post_ts.is_none(),
                        "verdict":        verdict,    // null when unclassified
                        "confidence":     confidence,
                        "verdictReason":  reason,
                    })
                },
            )
            .collect())
    }

    // ── #84 Track 2 Slice A — mcp_servers ─────────────────────────────────

    /// All verdicts for one session, ordered by the underlying event ts.
    /// Consumed by the Replay tab's timeline read path (#84 / #90).
    pub async fn get_verdicts_for_session(
        &self,
        client_session_id: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(
            i64,
            Option<String>,
            String,
            f32,
            Option<String>,
            chrono::DateTime<chrono::Utc>,
            i64,
        )> = sqlx_core::query_as::query_as(
            "SELECT v.event_id, v.tool_name, v.verdict, v.confidence, v.reason,
                        v.classified_at, ae.ts
                   FROM sensei.tool_call_verdicts v
                   JOIN activity.assistant_events ae ON ae.id = v.event_id
                  WHERE v.session_id = $1
               ORDER BY ae.ts",
        )
        .bind(client_session_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(event_id, tool_name, verdict, confidence, reason, classified_at, ts)| {
                serde_json::json!({
                    "event_id":       event_id,
                    "tool_name":      tool_name,
                    "verdict":        verdict,
                    "confidence":     confidence,
                    "reason":         reason,
                    "classified_at":  classified_at.to_rfc3339(),
                    "ts":             ts,
                })
            })
            .collect())
    }

    /// Session-level summary of verdicts — the counts by outcome. Cheap to
    /// project into a StatBlock on the Replay/Health tab.
    pub async fn get_verdict_summary_for_session(
        &self,
        client_session_id: &str,
    ) -> Result<serde_json::Value, String> {
        let rows: Vec<(String, i64)> = sqlx_core::query_as::query_as(
            "SELECT verdict, count(*)::bigint FROM sensei.tool_call_verdicts
              WHERE session_id = $1 GROUP BY verdict",
        )
        .bind(client_session_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        let mut used = 0i64;
        let mut partial = 0i64;
        let mut ignored = 0i64;
        let mut unknown = 0i64;
        for (v, n) in rows {
            match v.as_str() {
                "used" => used = n,
                "partial" => partial = n,
                "ignored" => ignored = n,
                "unknown" => unknown = n,
                _ => {}
            }
        }
        // `unknown` (no response captured, #278) is reported but kept out of
        // the judged total, so it never inflates the ignored share.
        let total = used + partial + ignored;
        Ok(serde_json::json!({
            "used":    used,
            "partial": partial,
            "ignored": ignored,
            "unknown": unknown,
            "total":   total,
        }))
    }

    /// `(session uuid, client_session_id)` for a workspace's sessions that NEED
    /// (re)enrichment — never analyzed (`analyzed_at IS NULL`), or with
    /// assistant_events, transcript turns or intent labels (#447) newer than the last analysis. Lets the scheduler skip
    /// unchanged sessions so enrichment cost scales with NEW activity, not total
    /// history (#67 incremental).
    pub async fn get_workspace_sessions_needing_enrichment(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<(uuid::Uuid, String, Option<uuid::Uuid>)>, String> {
        // coalesce to the repo anchor so a session whose raw folder was pruned (folder_id
        // SET NULL) still reports a folder to scope pattern derivation to; Option-decoded
        // in case both are null (a fully unattached session).
        let rows: Vec<(uuid::Uuid, String, Option<uuid::Uuid>)> = sqlx_core::query_as::query_as(
            "SELECT s.id, s.client_session_id, coalesce(s.folder_id, s.repo_folder_id) FROM activity.sessions s
             WHERE s.workspace_id = $1 AND s.client_session_id IS NOT NULL
               AND (s.analyzed_at IS NULL
                    OR (s.duration IS NOT NULL AND s.claude_time IS NULL)
                    OR (s.duration IS NOT NULL AND s.active_by_hour IS NULL)
                    OR EXISTS (SELECT 1 FROM activity.assistant_events e
                               WHERE e.session_id = s.client_session_id
                                 AND to_timestamp(e.ts / 1000.0) > s.analyzed_at)
                    OR EXISTS (SELECT 1 FROM activity.transcript_turns tt
                               WHERE tt.session_id = s.client_session_id
                                 AND (tt.created_at > s.analyzed_at OR tt.intent_at > s.analyzed_at)))"
        ).bind(workspace_id).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// The MEASURABLE sessions that ran on `day` for a workspace — the data behind a
    /// daily metric datapoint (the datapoint→sessions drill-down). Workspace scope is
    /// the folder-join (`sensei.folders.workspace_id`), matching how the daily metrics
    /// are computed (`session_outcomes`), so the set here is exactly the base a daily
    /// point was measured over — the fix for the old un-scoped digest that returned a
    /// fixed, workspace-agnostic three. `outcome IS NOT NULL` restricts to measurable
    /// (analyzed) sessions; `date_trunc('day', started_at)::date = day` pins the
    /// calendar day. Each row carries the structural fields the client renders a
    /// one-liner from (`outcome` + `ftr` + `turns` + `corrections`) plus the
    /// `client_session_id` reference, `started_at`, `task`, and the existing
    /// `summary` column (may be empty for backfilled sessions — the LLM per-session
    /// summary is a separate workstream). Newest-first. Empty when no measurable
    /// session ran that day (honest-empty, not a failure); propagates the read error.
    pub async fn get_workspace_sessions_for_day(
        &self,
        workspace_id: &uuid::Uuid,
        day: chrono::NaiveDate,
    ) -> Result<Vec<serde_json::Value>, String> {
        type Row = (
            Option<String>,
            chrono::DateTime<chrono::Utc>,
            Option<String>,
            Option<bool>,
            i32,
            i32,
            String,
            Option<String>,
            Option<serde_json::Value>,
            Option<bool>,
            Option<serde_json::Value>,
            Option<i64>,
            Option<i64>,
            Option<f64>,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<Row> = sqlx_core::query_as::query_as(
            "SELECT s.client_session_id, s.started_at, s.outcome::text, s.ftr,
                    s.turns, s.corrections, s.task, s.summary,
                    s.evidence, (s.props->>'resumed')::bool AS resumed, s.props->'trouble' AS trouble,
                    s.tokens_in, s.tokens_out, EXTRACT(EPOCH FROM s.duration)::float8, s.provider, s.model
               FROM activity.sessions s
               JOIN sensei.folder_workspaces fp ON fp.folder_id = s.folder_id
              WHERE fp.workspace_id = $1
                AND s.outcome   IS NOT NULL
                AND s.outcome   <> 'empty'::sensei.session_outcome
                AND date_trunc('day', s.started_at)::date = $2
              ORDER BY s.started_at DESC",
        )
        .bind(workspace_id)
        .bind(day)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    client_session_id,
                    started_at,
                    outcome,
                    ftr,
                    turns,
                    corrections,
                    task,
                    summary,
                    evidence,
                    resumed,
                    trouble,
                    tokens_in,
                    tokens_out,
                    duration_secs,
                    provider,
                    model,
                )| {
                    serde_json::json!({
                        "client_session_id": client_session_id,
                        "started_at":        started_at.to_rfc3339(),
                        "outcome":           outcome,
                        "ftr":               ftr,
                        "turns":             turns,
                        "corrections":       corrections,
                        "task":              task,
                        "summary":           summary,
                        "evidence":          evidence,
                        "resumed":           resumed.unwrap_or(false),
                        "trouble":           trouble,
                        "tokensIn":          tokens_in,
                        "tokensOut":         tokens_out,
                        "durationSecs":      duration_secs,
                        "provider":          provider,
                        "model":             model,
                    })
                },
            )
            .collect())
    }

    /// `(workspace_id, latest_session_activity)` for every workspace with attributed
    /// sessions — drives the analyzer scheduler's "what changed since last run"
    /// check (#67). A session's activity is its start, its end, and the last of its
    /// transcript turns to land: a transcript (re-)read changes what analysis derives
    /// without any new session.
    pub async fn get_workspaces_with_session_activity(
        &self,
    ) -> Result<Vec<(uuid::Uuid, chrono::DateTime<chrono::Utc>)>, String> {
        let rows: Vec<(uuid::Uuid, chrono::DateTime<chrono::Utc>)> = sqlx_core::query_as::query_as(
            "SELECT s.workspace_id, max(GREATEST(s.started_at, s.completed_at, t.landed))
               FROM activity.sessions s
               LEFT JOIN (SELECT session_id, max(created_at) AS landed
                            FROM activity.transcript_turns GROUP BY session_id) t
                      ON t.session_id = s.client_session_id
              WHERE s.workspace_id IS NOT NULL
              GROUP BY s.workspace_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// Per-(folder, file) re-edit churn across a workspace's sessions — the
    /// SignalDeriver's rework anti-pattern source (#68, L1). Tool failures aren't
    /// captured, so churn (the same file edited many times in ONE session) is the
    /// "result needed follow-ups" signal. Returns `(folder_id, file,
    /// max_session_edits, total_edits)` only for files whose busiest single
    /// session reaches `min_session_edits`.
    ///
    /// Whole workspace, always (#287). A file is placed by its own path: under the
    /// innermost repository root of the workspace that contains it, reported
    /// relative to that root — most sessions carry a workspace but no folder, so
    /// the session cannot place it. A path under none (`~/.claude/…`) is not the
    /// workspace's. A relative path stays with its session's folder, when it has
    /// one. Each edit event counts once, so duplicated events (#289) don't.
    pub async fn get_file_churn_stats(
        &self,
        workspace_id: &uuid::Uuid,
        min_session_edits: i64,
    ) -> Result<Vec<(uuid::Uuid, String, i64, i64)>, String> {
        let rows: Vec<(uuid::Uuid, String, i64, i64)> = sqlx_core::query_as::query_as(
            "WITH roots AS (
                 SELECT DISTINCT ON (f.repository_id) f.id AS folder_id, f.abs_path
                   FROM sensei.folders f
                   JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id
                  WHERE fp.workspace_id = $1 AND f.repository_id IS NOT NULL
                  ORDER BY f.repository_id, length(f.abs_path) ASC
             ), edits AS (
                 SELECT DISTINCT s.folder_id AS session_folder, ae.session_id, ae.ts,
                        ae.tool_name, ae.payload->'tool_input'->>'file_path' AS path
                   FROM activity.assistant_events ae
                   JOIN activity.sessions s ON s.client_session_id = ae.session_id
                  WHERE s.workspace_id = $1
                    AND ae.event_type = 'PostToolUse'
                    AND ae.tool_name IN ('Edit', 'Write', 'MultiEdit')
                    AND ae.payload->'tool_input'->>'file_path' IS NOT NULL
             ), ranked AS (
                 -- A session's first `Write` to a file is its CREATION, not a
                 -- re-edit (#430): authoring a big new file reads as churn
                 -- otherwise. Excluded from the count; later edits still
                 -- count. Same-ts ties break on tool name for determinism.
                 SELECT *, row_number() OVER (
                     PARTITION BY session_id, path ORDER BY ts, tool_name) AS rn
                   FROM edits
             ), placed AS (
                 (SELECT DISTINCT ON (e.session_id, e.ts, e.path)
                         r.folder_id, e.session_id,
                         substr(sensei.canonical_path(e.path), length(r.abs_path) + 2) AS file
                    FROM ranked e
                    JOIN roots r ON sensei.path_is_below(e.path, r.abs_path)
                   WHERE NOT (e.rn = 1 AND e.tool_name = 'Write')
                   ORDER BY e.session_id, e.ts, e.path, length(r.abs_path) DESC)
                 UNION ALL
                 SELECT session_folder, session_id, path
                   FROM ranked
                  WHERE NOT sensei.path_is_absolute(path) AND session_folder IS NOT NULL
                    AND NOT (rn = 1 AND tool_name = 'Write')
             ), per_session AS (
                 SELECT folder_id, file, session_id, count(*) AS edits
                   FROM placed
                  GROUP BY folder_id, file, session_id
             )
             SELECT folder_id, file,
                    max(edits)::bigint AS max_session_edits,
                    sum(edits)::bigint AS total_edits
             FROM per_session
             GROUP BY folder_id, file
             HAVING max(edits) >= $2",
        )
        .bind(workspace_id)
        .bind(min_session_edits)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// User prompts across a workspace's sessions, each with its intent label (#447)
    /// — the SignalDeriver's correction / rule-candidate source (#68, L1).
    /// `folders = Some(ids)` scopes to those folders (incremental re-derive);
    /// `None` = whole workspace.
    pub async fn get_workspace_prompts(
        &self,
        workspace_id: &uuid::Uuid,
        folders: Option<&[uuid::Uuid]>,
    ) -> Result<Vec<WorkspacePromptRow>, String> {
        #[allow(clippy::type_complexity)]
        let rows: Vec<(uuid::Uuid, String, String, Option<String>, Option<String>, Option<bool>)> =
            sqlx_core::query_as::query_as(
            "SELECT s.folder_id, ae.session_id, ae.payload->>'prompt', l.intent, l.source, l.answers
             FROM activity.assistant_events ae
             JOIN activity.sessions s ON s.client_session_id = ae.session_id
             LEFT JOIN LATERAL (
                  SELECT tt.intent::text AS intent, tt.intent_source::text AS source,
                         EXISTS (SELECT 1 FROM activity.transcript_turns p
                                  WHERE p.source = tt.source AND p.session_id = tt.session_id
                                    AND p.turn_index = tt.turn_index - 1) AS answers
                    FROM activity.transcript_turns tt
                   WHERE tt.session_id = ae.session_id AND tt.prompt_id = ae.payload->>'prompt_id'
                   LIMIT 1) l ON true
             WHERE s.workspace_id = $1
               AND ($2::uuid[] IS NULL OR s.folder_id = ANY($2))
               AND ae.event_type = 'UserPromptSubmit'
               AND ae.payload->>'prompt' IS NOT NULL
             ORDER BY ae.ts",
        )
        .bind(workspace_id)
        .bind(folders.map(<[uuid::Uuid]>::to_vec))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(folder_id, session_id, text, intent, source, answers_reply)| {
                WorkspacePromptRow {
                    folder_id,
                    session_id,
                    prompt: LabelledPrompt {
                        text,
                        intent: transcript::stored_intent(intent.as_deref(), source.as_deref()),
                        answers_reply,
                    },
                }
            })
            .collect())
    }

    // ── Transcript backfill (#73) ────────────────────────────────────────────

    /// The folder for the MOST-SPECIFIC of a session's cwds: the longest cwd that
    /// [`Self::find_folder_for_path`] resolves wins. A renamed subdir aliased to
    /// another folder is a stronger signal than a still-live parent that would
    /// shadow it. Sorts `cwds` longest-first in place. A lookup error is
    /// returned, never read as "unresolved".
    async fn find_folder_for_most_specific(
        &self,
        cwds: &mut [String],
    ) -> Result<Option<(uuid::Uuid, Option<uuid::Uuid>)>, String> {
        cwds.sort_by_key(|c| std::cmp::Reverse(c.len()));
        for cwd in cwds.iter() {
            if let Some(found) = self.find_folder_for_path(cwd).await? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    /// Re-attach orphaned sessions: `activity.assistant_events` rows whose session
    /// no longer has an `activity.sessions` row (its folder was cascade-deleted on a
    /// repo delete/rename, but the events — session-id-keyed, no FK — survived). For
    /// each, recreate the session row, resolving `folder_id` from the session's cwd
    /// via [`find_folder_for_path`] (alias-aware, so a renamed repo's history
    /// re-attaches to the current folder + workspace). Sessions whose cwd still doesn't
    /// resolve (no folder, no alias) are left orphaned. Idempotent — a session that
    /// already has a row isn't reprocessed. Returns the number repaired.
    pub async fn repair_orphaned_sessions(&self) -> Result<u32, String> {
        // All distinct cwds per orphaned session. We try them MOST-SPECIFIC (longest)
        // first: a renamed subdir (`…/monorepo/docs`, aliased to the new repo) is a
        // deeper — and thus stronger — signal than a still-live parent (`…/strategos`)
        // that would otherwise shadow it and misattribute. find_folder_for_path is
        // alias-aware, so the longest matching path wins via its alias.
        // min/max event ts (ms) per orphan → the session's REAL historical start/end,
        // so a repaired row carries its true timestamps instead of masquerading as today.
        let orphans: Vec<(String, Vec<String>, String, i64, i64)> = sqlx_core::query_as::query_as(
            "SELECT e.session_id,
                    COALESCE(array_agg(DISTINCT e.cwd) FILTER (WHERE e.cwd IS NOT NULL), '{}') AS cwds,
                    (array_agg(e.family::text))[1] AS family,
                    min(e.ts) AS started_ms,
                    max(e.ts) AS completed_ms
               FROM activity.assistant_events e
              WHERE e.session_id <> ''
                AND NOT EXISTS (
                    SELECT 1 FROM activity.sessions s WHERE s.client_session_id = e.session_id)
              GROUP BY e.session_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let mut repaired = 0u32;
        for (session_id, mut cwds, family, started_ms, completed_ms) in orphans {
            let Some((folder_id, workspace_id)) =
                self.find_folder_for_most_specific(&mut cwds).await?
            else {
                continue; // no cwd resolves (no folder, no alias) — leave orphaned
            };
            if self
                .record_session_event(&crate::pg_store::SessionEventRow {
                    client_session_id: &session_id,
                    folder_id: &folder_id,
                    workspace_id: workspace_id.as_ref(),
                    family: &family,
                    is_end: true,
                })
                .await
                .is_ok()
            {
                // record_session_event defaults started_at/completed_at to now(); backfill the
                // REAL start/end from the surviving events, or a historical repaired session
                // masquerades as "today" and pollutes the recency ordering + FTR/quality time
                // windows (mirrors set_session_history in the #75 cold-start synthesis path).
                if let Err(e) =
                    self.set_session_history(&session_id, started_ms, completed_ms).await
                {
                    tracing::warn!(error = %e, session = %session_id, "repair_orphaned_sessions: set_session_history failed");
                }
                repaired += 1;
            }
        }
        Ok(repaired)
    }

    /// Create sessions for transcripts that have TURNS but no session row.
    ///
    /// The sibling of [`Self::repair_orphaned_sessions`], which recovers sessions
    /// from surviving EVENTS. This covers the case that one cannot: a transcript
    /// whose prose was ingested but whose synthesis was skipped — because the
    /// source reconstructed no events, or because none of its cwds resolved to a
    /// tracked folder at the time. Measured here, 67 transcript sessions (46 Zed,
    /// 18 Claude, 3 OpenCode) were in exactly that state, so their turns existed
    /// but could join nothing.
    ///
    /// Runs on every backfill rather than as a one-off patch: a folder tracked
    /// AFTER a transcript was ingested makes previously-unresolvable cwds
    /// resolvable, so this converges over time instead of needing a manual sweep.
    ///
    /// `cwd` comes from the turn's retained `attrs` where the source records one.
    /// A session whose cwd still does not resolve is LEFT ALONE — attaching it to
    /// a guessed folder would misattribute real work to the wrong repository, and
    /// a wrong attribution is worse than a missing one.
    pub async fn repair_sessions_from_transcripts(&self) -> Result<u32, String> {
        let orphans: Vec<(String, Vec<String>, String, Option<chrono::DateTime<chrono::Utc>>, Option<chrono::DateTime<chrono::Utc>>)> =
            sqlx_core::query_as::query_as(
                "SELECT t.session_id,
                        -- Each source names its working directory differently, so
                        -- take whichever it recorded: Claude `cwd`, OpenCode `path`,
                        -- Zed the first worktree of its project snapshot.
                        COALESCE(array_agg(DISTINCT COALESCE(
                                     t.attrs->>'cwd',
                                     t.attrs->>'path',
                                     t.attrs #>> '{initial_project_snapshot,worktree_snapshots,0,worktree_path}'
                                 )) FILTER (WHERE COALESCE(
                                     t.attrs->>'cwd',
                                     t.attrs->>'path',
                                     t.attrs #>> '{initial_project_snapshot,worktree_snapshots,0,worktree_path}'
                                 ) IS NOT NULL), '{}') AS cwds,
                        (array_agg(t.family))[1] AS family,
                        min(t.started_at) AS started_at,
                        max(t.started_at) AS completed_at
                   FROM activity.transcript_turns t
                  WHERE t.session_id <> ''
                    AND NOT EXISTS (
                        SELECT 1 FROM activity.sessions s
                         WHERE s.client_session_id = t.session_id)
                  GROUP BY t.session_id",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;

        let mut repaired = 0u32;
        for (session_id, mut cwds, family, started, completed) in orphans {
            let Some((folder_id, workspace_id)) =
                self.find_folder_for_most_specific(&mut cwds).await?
            else {
                continue; // unresolvable — leave it rather than misattribute
            };
            if self
                .record_session_event(&crate::pg_store::SessionEventRow {
                    client_session_id: &session_id,
                    folder_id: &folder_id,
                    workspace_id: workspace_id.as_ref(),
                    family: &family,
                    is_end: true,
                })
                .await
                .is_ok()
            {
                // The row would otherwise default to now() and masquerade as today,
                // polluting recency order and every time-windowed metric.
                if let (Some(a), Some(b)) = (started, completed)
                    && let Err(e) = self
                        .set_session_history(
                            &session_id,
                            a.timestamp_millis(),
                            b.timestamp_millis(),
                        )
                        .await
                {
                    tracing::warn!(error = %e, session = %session_id,
                        "repair_sessions_from_transcripts: set_session_history failed");
                }
                repaired += 1;
            }
        }
        Ok(repaired)
    }

    /// True if a session already has captured/imported events — the dedup guard
    /// so the importer never double-counts a live-captured (or already-imported) session.
    pub async fn session_has_events(&self, client_session_id: &str) -> Result<bool, String> {
        let row: (bool,) = sqlx_core::query_as::query_as(
            "SELECT EXISTS(SELECT 1 FROM activity.assistant_events WHERE session_id = $1)",
        )
        .bind(client_session_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// True when a session's metadata (inference model + token usage) has never
    /// been attempted from its transcript — the signal the transcript backfill uses
    /// to force a one-time metadata refresh for sessions captured before token
    /// capture existed. `false` when the row is absent (a new session gets its
    /// metadata via synthesis) or already attempted (skip the wasteful re-read, even
    /// for a token-less source like a Zed thread). Keys on `meta_synced_at IS NULL`.
    pub async fn session_needs_meta_backfill(
        &self,
        client_session_id: &str,
    ) -> Result<bool, String> {
        let row: Option<(Option<chrono::DateTime<chrono::Utc>>,)> = sqlx_core::query_as::query_as(
            "SELECT meta_synced_at FROM activity.sessions WHERE client_session_id = $1",
        )
        .bind(client_session_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(matches!(row, Some((None,))))
    }

    /// Mark a session as synthesized from a historical transcript (#75) and set
    /// its real historical start/end from the transcript timestamps (so it
    /// doesn't masquerade as "today" in the FTR/quality time windows).
    pub async fn set_session_history(
        &self,
        client_session_id: &str,
        started_ms: i64,
        completed_ms: i64,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE activity.sessions SET backfilled = true,
                 started_at   = to_timestamp($2::float8 / 1000.0),
                 completed_at = to_timestamp($3::float8 / 1000.0)
             WHERE client_session_id = $1",
        )
        .bind(client_session_id)
        .bind(started_ms)
        .bind(completed_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Persist a session's transcript-derived metadata — inference `provider`/`model`
    /// and input/output token usage — in one idempotent write, and stamp
    /// `meta_synced_at` so the attempt is never repeated. Each field is only
    /// overwritten when a real value is supplied (`COALESCE` preserves the existing
    /// column on `None`); an absent value is left untouched, never replaced by a
    /// fabricated default/zero. Powers effectiveness-by-model + token-usage reporting.
    /// A no-op (0 rows) when the session row doesn't exist yet.
    pub async fn set_session_metadata(
        &self,
        client_session_id: &str,
        patch: &SessionMetadataPatch<'_>,
    ) -> Result<(), String> {
        let &SessionMetadataPatch { provider, model, tokens_in, tokens_out, split, host } = patch;
        // COALESCE throughout: a source that reports no split must not erase what
        // another pass captured, and `tokens_in` keeps its "all input" meaning.
        sqlx_core::query::query(
            "UPDATE activity.sessions
                SET provider       = COALESCE($2, provider),
                    model          = COALESCE($3, model),
                    tokens_in      = COALESCE($4, tokens_in),
                    tokens_out     = COALESCE($5, tokens_out),
                    tokens_fresh   = COALESCE($6, tokens_fresh),
                    cache_read     = COALESCE($7, cache_read),
                    cache_write    = COALESCE($8, cache_write),
                    tokens_reasoning = COALESCE($9, tokens_reasoning),
                    metered_cost   = COALESCE($10, metered_cost),
                    host           = COALESCE($11, host),
                    meta_synced_at = now()
              WHERE client_session_id = $1",
        )
        .bind(client_session_id)
        .bind(provider)
        .bind(model)
        .bind(tokens_in)
        .bind(tokens_out)
        .bind(split.map(|t| t.input))
        .bind(split.and_then(|t| t.cache_read))
        .bind(split.and_then(|t| t.cache_write))
        .bind(split.and_then(|t| t.reasoning))
        .bind(split.and_then(|t| t.cost))
        .bind(host)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Set a session's token columns from `activity.turn_usage` (#280): the ONE
    /// writer for a session with turn rows, so a turn both the hook and the
    /// transcript saw is counted once and a subagent's hook-only turn is counted
    /// at all. `tokens_in` keeps its meaning — ALL input (fresh + cache read +
    /// cache write). `false` when nothing changed: the session has no turn rows (a
    /// source that reports only a session total keeps it, untouched), or already
    /// holds its sums.
    pub async fn refresh_session_tokens(&self, client_session_id: &str) -> Result<bool, String> {
        Ok(self.write_session_token_sums(Some(client_session_id)).await? > 0)
    }

    /// The backfill's repair pass: every session with turn rows brought to its
    /// sums, writing only those that differ. Returns the sessions changed.
    pub async fn refresh_all_session_tokens(&self) -> Result<u64, String> {
        self.write_session_token_sums(None).await
    }

    async fn write_session_token_sums(&self, only: Option<&str>) -> Result<u64, String> {
        let res = sqlx_core::query::query(
            "UPDATE activity.sessions s
                SET tokens_in    = u.fresh + u.cache_read + u.cache_write,
                    tokens_fresh = u.fresh,
                    cache_read   = u.cache_read,
                    cache_write  = u.cache_write,
                    tokens_out   = u.output
               FROM (SELECT session_id,
                            sum(fresh)::int8 AS fresh, sum(cache_read)::int8 AS cache_read,
                            sum(cache_write)::int8 AS cache_write, sum(output)::int8 AS output
                       FROM activity.turn_usage
                      WHERE $1::text IS NULL OR session_id = $1
                      GROUP BY session_id) u
              WHERE s.client_session_id = u.session_id
                AND (s.tokens_in, s.tokens_fresh, s.cache_read, s.cache_write, s.tokens_out)
                    IS DISTINCT FROM
                    (u.fresh + u.cache_read + u.cache_write, u.fresh, u.cache_read, u.cache_write, u.output)",
        )
        .bind(only)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// Raise a session's list-price cost to `usd` (#238): the largest /cost total
    /// any SessionMeasure reported, so a late-drained smaller figure cannot
    /// regress it (`GREATEST` ignores the NULL of a first reading). `false` when
    /// no session row has that client id — a miss, never reported as written.
    pub async fn raise_session_list_cost(
        &self,
        client_session_id: &str,
        usd: f64,
    ) -> Result<bool, String> {
        let done = sqlx_core::query::query(
            "UPDATE activity.sessions
                SET list_cost_usd = GREATEST(list_cost_usd, $2::numeric)
              WHERE client_session_id = $1",
        )
        .bind(client_session_id)
        .bind(usd)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(done.rows_affected() > 0)
    }

    /// Fill a session's editor host when none is set (#512). `COALESCE` keeps
    /// a host the transcript — or any earlier event — already set: a later
    /// write with a different host, or none, never clears it. True when the
    /// session has a row (whether or not the host moved).
    pub async fn fill_session_host(
        &self,
        client_session_id: &str,
        host: &str,
    ) -> Result<bool, String> {
        let done = sqlx_core::query::query(
            "UPDATE activity.sessions
                SET host = COALESCE(host, $2)
              WHERE client_session_id = $1",
        )
        .bind(client_session_id)
        .bind(host)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(done.rows_affected() > 0)
    }

    /// Write enrichment metrics onto a session (#66). Sets the derived fields
    /// and merges `tool_usage` into `props` — deliberately does NOT touch
    /// `completed_at` (owned by the hook-stream session derivation, #31).
    pub async fn update_session_metrics(&self, row: &SessionMetricsRow<'_>) -> Result<(), String> {
        // EXHAUSTIVE (#161): a field added to `SessionMetricsRow` stops this
        // compiling until someone binds it.
        let SessionMetricsRow {
            session_id,
            turns,
            corrections,
            outcome,
            ftr,
            duration_ms,
            claude_ms,
            user_ms,
            active_by_hour,
            module,
            tool_usage,
        } = row;
        sqlx_core::query::query(
            "UPDATE activity.sessions
                SET outcome = $2::sensei.session_outcome, ftr = $3, turns = $4,
                    corrections = $5, duration = make_interval(secs => $6::float8 / 1000.0),
                    module = $7, analyzed_at = now(),
                    props = props || jsonb_build_object('tool_usage', $8::jsonb),
                    claude_time = make_interval(secs => $9::float8 / 1000.0),
                    user_time = make_interval(secs => $10::float8 / 1000.0),
                    active_by_hour = $11::jsonb
              WHERE id = $1",
        )
        .bind(session_id)
        .bind(outcome)
        .bind(ftr)
        .bind(turns)
        .bind(corrections)
        .bind(duration_ms)
        .bind(module)
        .bind(tool_usage)
        .bind(claude_ms)
        .bind(user_ms)
        .bind(active_by_hour)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Persist a session's retrospective summary — but only when the row has no
    /// summary yet (NULL or blank). `activity.sessions.summary` may be authored
    /// by the assistant at checkpoint time; this fills the (large) gap of empty
    /// summaries with the analyzer-derived narrative without ever clobbering an
    /// existing one. Idempotent and safe to re-run — a populated summary is left
    /// untouched. Called from `analyze::enrich_session` on each analysis pass.
    /// Write a session's derived `summary`, REFRESHING it when the facts changed
    /// (guarded by `IS DISTINCT FROM`, so a steady-state re-enrich is a no-op). The
    /// summary is derived from the session's own facts + a facts-hash-cached copy,
    /// so a re-derivation (e.g. the transcript-ground-truth backfill) must be able
    /// to correct a now-stale line — a session whose outcome flipped
    /// `abandoned → completed` can't keep an "abandoned" summary. Nothing else
    /// writes `summary`, so this never clobbers a non-sensei value.
    pub async fn set_session_summary(
        &self,
        session_id: &uuid::Uuid,
        summary: &str,
    ) -> Result<u64, String> {
        let res = sqlx_core::query::query(
            "UPDATE activity.sessions SET summary = $2
              WHERE id = $1 AND summary IS DISTINCT FROM $2",
        )
        .bind(session_id)
        .bind(summary)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// Replace a session's per-turn rows (#66). Deletes the session's existing
    /// turns and re-inserts from a JSON array `[{turn_number, segment,
    /// started_ms, ended_ms, duration_ms, is_correction, triage_signal,
    /// tool_calls}]` — ms epochs/durations are converted to timestamptz/interval
    /// here. Idempotent (delete + reinsert), so re-enrichment never duplicates.
    pub async fn replace_session_turns(
        &self,
        session_id: &uuid::Uuid,
        turns: &serde_json::Value,
    ) -> Result<(), String> {
        sqlx_core::query::query("DELETE FROM activity.turns WHERE session_id = $1")
            .bind(session_id)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        sqlx_core::query::query(
            "INSERT INTO activity.turns
               (session_id, turn_number, segment, started_at, ended_at, duration, is_correction, triage_signal, tool_calls, origin)
             SELECT $1, (t->>'turn_number')::int, (t->>'segment')::int,
                    to_timestamp((t->>'started_ms')::bigint / 1000.0),
                    to_timestamp((t->>'ended_ms')::bigint / 1000.0),
                    make_interval(secs => (t->>'duration_ms')::bigint / 1000.0),
                    (t->>'is_correction')::bool, t->>'triage_signal', (t->>'tool_calls')::int, t->>'origin'
             FROM jsonb_array_elements($2::jsonb) t"
        ).bind(session_id).bind(turns).execute(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(())
    }

    // ── Process-quality analyzer (spec 2026-08-20) ──────────────────────

    /// Measurable sessions for a workspace that still need the LLM process-quality
    /// pass — `process_analyzed_at IS NULL` (never scored, or cleared by a
    /// re-ingest). Returns `(session_uuid, client_session_id)`; a session with no
    /// `client_session_id` can't join its transcript turns, so it's excluded (the
    /// judgment has nothing to ground in — honest skip, not a fabricated score).
    /// `outcome IS NOT NULL AND <> 'empty'` restricts to the same measurable base
    /// the other session metrics use. Newest-first, capped at `limit` (the per-tick
    /// batch cap so one workspace can't dominate the queue).
    pub async fn sessions_needing_process_analysis(
        &self,
        workspace_id: &uuid::Uuid,
        limit: i64,
    ) -> Result<Vec<(uuid::Uuid, String)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT id, client_session_id
               FROM activity.sessions
              WHERE workspace_id = $1
                AND process_analyzed_at IS NULL
                AND client_session_id IS NOT NULL
                AND outcome IS NOT NULL AND outcome <> 'empty'::sensei.session_outcome
              ORDER BY started_at DESC
              LIMIT $2",
        )
        .bind(workspace_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    /// Persist one session's process-quality result in a single transaction:
    /// merge `judgments` into `sessions.props.process`, replace this session's
    /// `session_process_evidence` rows with `evidence`, and stamp
    /// `process_analyzed_at = now()` (the watermark). Evidence is keyed on the
    /// `client_session_id` (matches `transcript_turns.session_id`); the session
    /// row is keyed on the `id` uuid. Idempotent — a re-score overwrites props +
    /// evidence in place. `evidence` rows are `(signal, turn_index, quote, kind)`.
    /// Caller guarantees every evidence row cites a real turn (spec D5); this only
    /// persists what it's given.
    /// Record the stage a session was mostly doing, as INFERRED from its
    /// transcript (spec 2026-08-26-thematic-retrospectives).
    ///
    /// Upserts, because the facet row may not exist yet — the process analyzer
    /// runs before the fuller facet pass and may be the first thing to know
    /// anything about this session. Deliberately does NOT overwrite a stage
    /// whose source is `recorded`: a developer's declaration outranks a reading,
    /// and re-running the analyzer must not silently replace one with the other.
    pub async fn save_session_stage(
        &self,
        client_session_id: &str,
        stage: &str,
        source: &str,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "insert into activity.session_facets (session_id, stage, stage_source)
                  values ($1, $2::sensei.work_stage, $3::sensei.stage_source)
             on conflict (session_id) do update
                    set stage = excluded.stage
                      , stage_source = excluded.stage_source
                      , analyzed_at = now()
                  where activity.session_facets.stage_source is distinct from 'recorded'",
        )
        .bind(client_session_id)
        .bind(stage)
        .bind(source)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Persist one session's facet reading (B1, spec 2026-08-26): upsert the
    /// scalar facets and rewrite the tag multisets in place, in one
    /// transaction. Stage columns are NOT touched — `save_session_stage`
    /// (stage + source: `inferred` for a committed stage, `declined`
    /// for the explicit `unclear` bucket) owns
    /// them, and a facets write must neither clear a recorded stage nor
    /// downgrade one. Re-analysis rewrites both rows wholesale (idempotent
    /// like `save_session_process`). Caller guarantees grounding (D5):
    /// every field/tag here already survived evidence validation.
    pub async fn save_session_facets(
        &self,
        client_session_id: &str,
        draft: &SessionFacetDraft,
    ) -> Result<(), String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        sqlx_core::query::query(
            "insert into activity.session_facets
               (session_id, underlying_goal, goal_outcome, primary_success, friction_detail)
             values ($1, $2, $3::sensei.goal_outcome, $4, $5)
             on conflict (session_id) do update set
               underlying_goal = excluded.underlying_goal
             , goal_outcome = excluded.goal_outcome
             , primary_success = excluded.primary_success
             , friction_detail = excluded.friction_detail
             , analyzed_at = now()",
        )
        .bind(client_session_id)
        .bind(&draft.underlying_goal)
        .bind(&draft.goal_outcome)
        .bind(&draft.primary_success)
        .bind(&draft.friction_detail)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        sqlx_core::query::query("delete from activity.session_facet_tags where session_id = $1")
            .bind(client_session_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        for (kind, tags) in [("goal", &draft.goal_tags), ("friction", &draft.friction_tags)] {
            for (value, weight) in tags {
                sqlx_core::query::query(
                    "insert into activity.session_facet_tags (session_id, kind, value, weight) \
                     values ($1, $2::sensei.facet_tag_kind, $3, $4)",
                )
                .bind(client_session_id)
                .bind(kind)
                .bind(value)
                .bind(weight)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn save_session_process(
        &self,
        session_id: &uuid::Uuid,
        client_session_id: &str,
        judgments: &serde_json::Value,
        evidence: &[(String, i32, String, Option<String>)],
    ) -> Result<(), String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        // 1. Merge the judgment object under props.process (preserve other props).
        sqlx_core::query::query(
            "UPDATE activity.sessions
                SET props = coalesce(props, '{}'::jsonb) || jsonb_build_object('process', $2::jsonb),
                    process_analyzed_at = now()
              WHERE id = $1",
        )
        .bind(session_id)
        .bind(judgments)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        // 2. Replace this session's evidence rows (delete-then-insert = idempotent).
        sqlx_core::query::query(
            "DELETE FROM activity.session_process_evidence WHERE session_id = $1",
        )
        .bind(client_session_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        for (signal, turn_index, quote, kind) in evidence {
            sqlx_core::query::query(
                "INSERT INTO activity.session_process_evidence (session_id, signal, turn_index, quote, kind)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(client_session_id)
            .bind(signal)
            .bind(turn_index)
            .bind(quote)
            .bind(kind.as_deref())
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Scored sessions in a workspace as profile-aggregation episodes
    /// (B4a): only sessions carrying `props.process` judgements qualify —
    /// an unscored session is not evidence of anything. Facets/stage/tags
    /// join on `client_session_id` (their key); sessions without one
    /// cannot be referenced and are excluded.
    pub async fn skill_episodes(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<SkillEpisodeRow>, String> {
        let rows: Vec<(
            String,
            chrono::DateTime<chrono::Utc>,
            Option<String>,
            Option<serde_json::Value>,
            Vec<String>,
            Option<String>,
            i64,
            Vec<String>,
        )> = sqlx_core::query_as::query_as(
            "SELECT s.client_session_id, s.started_at, f.stage::text,
                    s.props->'process'->'facets',
                    (SELECT coalesce(array_agg(t.value ORDER BY t.value), ARRAY[]::text[])
                       FROM activity.session_facet_tags t
                      WHERE t.session_id = s.client_session_id
                        AND t.kind = 'friction'::sensei.facet_tag_kind),
                    f.goal_outcome::text,
                    (coalesce(s.tokens_in, 0) + coalesce(s.tokens_out, 0)),
                    (SELECT coalesce(array_agg(v ORDER BY v), ARRAY[]::text[])
                       FROM jsonb_array_elements_text(
                           s.props #> '{process,signals,files_edited}') v)
               FROM activity.sessions s
               LEFT JOIN activity.session_facets f ON f.session_id = s.client_session_id
              WHERE s.workspace_id = $1 AND s.props ? 'process'
                AND s.client_session_id IS NOT NULL
              ORDER BY s.started_at",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    session_ref,
                    started_at,
                    stage,
                    facets,
                    friction_tags,
                    outcome,
                    tokens,
                    files_edited,
                )| {
                    SkillEpisodeRow {
                        session_ref,
                        started_at,
                        stage,
                        facets: facets.unwrap_or_else(|| serde_json::json!({})),
                        friction_tags,
                        accepted: matches!(
                            outcome.as_deref(),
                            Some("completed" | "mostly_achieved")
                        ),
                        tokens,
                        files_edited,
                    }
                },
            )
            .collect())
    }

    /// Materialise a derived profile row (B4b): upsert by (subject,
    /// workspace), stamped with this derivation's generation time. The
    /// profile is the doc-02 export shape — levels, badges, counts and
    /// session refs; no transcript prose ever enters this table.
    pub async fn save_person_profile(
        &self,
        subject: &str,
        workspace_id: &uuid::Uuid,
        profile: &serde_json::Value,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "INSERT INTO activity.person_profiles (subject, workspace_id, profile)
             VALUES ($1, $2, $3::jsonb)
             ON CONFLICT (subject, workspace_id) DO UPDATE
                SET profile = EXCLUDED.profile, generated_at = now(), updated_at = now()",
        )
        .bind(subject)
        .bind(workspace_id)
        .bind(profile)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// The materialised profile for (subject, workspace) with its
    /// generation time, or `None` when none was ever derived (B4b).
    pub async fn get_person_profile(
        &self,
        subject: &str,
        workspace_id: &uuid::Uuid,
    ) -> Result<Option<(serde_json::Value, chrono::DateTime<chrono::Utc>)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT profile, generated_at FROM activity.person_profiles
              WHERE subject = $1 AND workspace_id = $2",
        )
        .bind(subject)
        .bind(workspace_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    /// The sync gate (B4b, doc 04): derived profile rows may leave the
    /// machine only when the person's resolved sharing stance is
    /// `derived`. No stance set resolves to the enum default (private)
    /// — refused. Scoring and persistence run either way; this gates
    /// only the sync read of the derived row.
    pub async fn derived_sync_allowed(
        &self,
        user_key: &str,
        folder_id: Option<&uuid::Uuid>,
    ) -> Result<bool, String> {
        Ok(self.resolve_stance(user_key, folder_id).await?.sharing == "derived")
    }

    // ── Workspaces ──────────────────────────────────────────────────────

    /// Recent sessions for a workspace with the folder role they ran in (the
    /// multi-repo membership chip). Newest first, capped at `limit`. Duration
    /// and relative time are formatted client-side from the ISO timestamps, the
    /// same as the shared RecentSessions component.
    pub async fn list_recent_workspace_sessions_with_role(
        &self,
        workspace_id: &uuid::Uuid,
        limit: i64,
    ) -> Result<Vec<serde_json::Value>, String> {
        #[allow(clippy::type_complexity)]
        let rows: Vec<(
            uuid::Uuid,
            Option<String>,
            Option<bool>,
            i32,
            chrono::DateTime<chrono::Utc>,
            Option<chrono::DateTime<chrono::Utc>>,
            Option<String>,
        )> = sqlx_core::query_as::query_as(
            "SELECT s.id, s.task, s.ftr, s.corrections, s.started_at, s.completed_at, f.role::text
                 FROM activity.sessions s
                 LEFT JOIN sensei.folders f ON f.id = s.folder_id
                 WHERE s.workspace_id = $1
                 ORDER BY s.started_at DESC LIMIT $2",
        )
        .bind(workspace_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "list_recent_workspace_sessions_with_role failed");
            e.to_string()
        })?;
        Ok(rows
            .into_iter()
            .map(|(id, task, ftr, corrections, started, completed, role)| {
                serde_json::json!({
                    "id": id,
                    "title": task,
                    "ftr": ftr,
                    "corrections": corrections,
                    "startedAt": started.to_rfc3339(),
                    "completedAt": completed.map(|t| t.to_rfc3339()),
                    "role": role,
                })
            })
            .collect())
    }

    /// Return the paired PreToolUse / PostToolUse timeline for an assistant
    /// session, ordered by call start. Each row carries the request payload,
    /// the response payload (null when the call is still in-flight, the
    /// PostToolUse was dropped, or the call carries no `tool_use_id`), the
    /// engine's duration_ms, and the subagent that made it. Backed by the
    /// `sensei.session_tool_calls` view, which pairs by `tool_use_id`.
    pub async fn get_session_tool_calls(
        &self,
        session_id: &str,
        limit: i32,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(
            i64,                                   // call_id
            String,                                // tool_name
            String,                                // family
            serde_json::Value,                     // request
            Option<serde_json::Value>,             // response
            Option<bool>,                          // success
            i64,                                   // started_at_ms
            Option<i64>,                           // completed_at_ms
            Option<i64>,                           // duration_ms
            chrono::DateTime<chrono::Utc>,         // started_at
            Option<chrono::DateTime<chrono::Utc>>, // completed_at
            Option<String>,                        // tool_use_id
            Option<String>,                        // agent_id
            Option<String>,                        // agent_type
        )> = sqlx_core::query_as::query_as(
            "SELECT call_id, tool_name, family::text, request, response, success,
                    started_at_ms, completed_at_ms, duration_ms,
                    started_at, completed_at, tool_use_id, agent_id, agent_type
               FROM sensei.session_tool_calls
              WHERE session_id = $1
              ORDER BY started_at_ms ASC
              LIMIT $2",
        )
        .bind(session_id)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    call_id,
                    tool_name,
                    family,
                    request,
                    response,
                    success,
                    started_at_ms,
                    completed_at_ms,
                    duration_ms,
                    started_at,
                    completed_at,
                    tool_use_id,
                    agent_id,
                    agent_type,
                )| {
                    serde_json::json!({
                        "callId":         call_id,
                        // The engine's id for the call, the subagent that made
                        // it (null for the main loop), and its kind (#238).
                        "toolUseId":      tool_use_id,
                        "agentId":        agent_id,
                        "agentType":      agent_type,
                        "toolName":       tool_name,
                        "family":         family,
                        "request":        request,
                        "response":       response,
                        "success":        success,
                        "startedAtMs":    started_at_ms,
                        "completedAtMs":  completed_at_ms,
                        "durationMs":     duration_ms,
                        "startedAt":      started_at.to_rfc3339(),
                        "completedAt":    completed_at.map(|t| t.to_rfc3339()),
                        "inFlight":       completed_at_ms.is_none(),
                    })
                },
            )
            .collect())
    }

    pub async fn list_sessions_by_workspace(
        &self,
        workspace_id: &uuid::Uuid,
        limit: i64,
    ) -> Result<Vec<serde_json::Value>, String> {
        // Extended shape (T3 Slice 1.4): the Sessions screen needs model,
        // provider, turns, corrections, and completed_at so the row can
        // render date / model / turns / corrections / FTR / outcome
        // side-by-side per the mockup. `outcome` is nullable while a
        // session is still in-flight — decode it Option to keep the query
        // resilient.
        #[allow(clippy::type_complexity)]
        let rows: Vec<(
            uuid::Uuid,                            // id
            String,                                // task
            Option<bool>,                          // ftr
            Option<String>,                        // outcome
            chrono::DateTime<chrono::Utc>,         // started_at
            Option<chrono::DateTime<chrono::Utc>>, // completed_at
            i32,                                   // turns
            i32,                                   // corrections
            Option<String>,                        // provider
            Option<String>,                        // model
        )> = sqlx_core::query_as::query_as(
            "SELECT id, task, ftr, outcome::text, started_at, completed_at,
                        turns, corrections, provider, model
                 FROM activity.sessions WHERE workspace_id = $1
                 ORDER BY started_at DESC LIMIT $2",
        )
        .bind(workspace_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    id,
                    task,
                    ftr,
                    outcome,
                    started,
                    completed,
                    turns,
                    corrections,
                    provider,
                    model,
                )| {
                    serde_json::json!({
                        "id":           id,
                        "task":         task,
                        "ftr":          ftr,
                        "outcome":      outcome,
                        "startedAt":    started.to_rfc3339(),
                        "completedAt":  completed.map(|t| t.to_rfc3339()),
                        "turns":        turns,
                        "corrections":  corrections,
                        "provider":     provider,
                        "model":        model,
                    })
                },
            )
            .collect())
    }
}
