//! Targets (docs/spec/dojo/targets-and-gates.md): the store side of the target
//! catalogue, resolution and evaluation. All target SQL lives here.

use super::PgStore;

/// One catalogue metric's gating eligibility (TG1): whether it may be a target,
/// how it is read, and when its reading is too thin. `comparator` comes from the
/// metric's own `direction` (`higher_better → ">="`, `lower_better → "<="`);
/// `None` for a `neutral` metric, which is never eligible. `unit` is the
/// catalogue's, never copied into the gating row.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct GatingRow {
    pub metric_key: String,
    pub eligible: bool,
    pub delta_scoped: bool,
    pub min_coverage: f64,
    pub comparator: Option<String>,
    pub unit: Option<String>,
}

/// A gating row as the read returns it, before it becomes a [`GatingRow`].
type GatingTuple = (String, bool, bool, f64, Option<String>, Option<String>);

impl PgStore {
    /// Every catalogue metric that has a gating row, with its comparator. A
    /// metric with no gating row is not in the list: it is not eligible, and no
    /// default row is invented for it. A failed read is an error, never an empty
    /// list (TG4 reads this as "which targets exist"). A neutral metric is never
    /// eligible here, even if a row written outside the import says so.
    pub async fn metric_gating(&self) -> Result<Vec<GatingRow>, String> {
        let rows: Vec<GatingTuple> = sqlx_core::query_as::query_as(
            "SELECT m.key,
                        g.eligible AND m.direction <> 'neutral',
                        g.delta_scoped,
                        g.min_coverage::float8,
                        CASE m.direction WHEN 'higher_better' THEN '>='
                                         WHEN 'lower_better'  THEN '<=' END,
                        m.unit
                   FROM sensei.metric_gating g
                   JOIN sensei.metrics m ON m.id = g.metric_id
                  ORDER BY m.key",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("metric_gating read failed: {e}"))?;
        Ok(rows
            .into_iter()
            .map(|(metric_key, eligible, delta_scoped, min_coverage, comparator, unit)| GatingRow {
                metric_key,
                eligible,
                delta_scoped,
                min_coverage,
                comparator,
                unit,
            })
            .collect())
    }
}

/// What recording a fetch link did (TG5, D63).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchStart {
    /// The first fetch of this ticket in this session: work starts now.
    Recorded,
    /// The session had already fetched it; work started then, and nothing changed.
    AlreadyStarted(chrono::DateTime<chrono::Utc>),
}

impl PgStore {
    /// Every workspace a folder belongs to (`sensei.folder_workspaces`): none, one,
    /// or — when its repository serves several — more than one. Read here rather
    /// than `sole_workspace_of`, whose NULL conflates "none" with "several".
    pub async fn workspaces_of_folder(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<Vec<uuid::Uuid>, String> {
        let rows: Vec<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT DISTINCT workspace_id FROM sensei.folder_workspaces
              WHERE folder_id = $1 AND workspace_id IS NOT NULL ORDER BY 1",
        )
        .bind(folder_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("folder workspaces read failed: {e}"))?;
        Ok(rows.into_iter().map(|(w,)| w).collect())
    }

    /// The session an assistant knows by its own id (`activity.sessions.client_session_id`),
    /// or `None` when no such session has been ingested.
    pub async fn session_for_client_id(
        &self,
        client_session_id: &str,
    ) -> Result<Option<uuid::Uuid>, String> {
        let row: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT id FROM activity.sessions WHERE client_session_id = $1 ORDER BY started_at DESC LIMIT 1",
        )
        .bind(client_session_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("session read failed: {e}"))?;
        Ok(row.map(|(id,)| id))
    }

    /// Record that a session started work on a ticket: a `fetch` link with
    /// `started_at = now()`. A second fetch changes nothing and says when work
    /// started.
    pub async fn record_fetch_link(
        &self,
        session_id: &uuid::Uuid,
        task_id: &uuid::Uuid,
        key: &str,
    ) -> Result<FetchStart, String> {
        let inserted: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.session_task_links
                    (session_id, task_id, source, matched_key, mentions, started_at)
             VALUES ($1, $2, 'fetch', $3, 1, now())
             ON CONFLICT (session_id, task_id, source) DO NOTHING
             RETURNING session_id",
        )
        .bind(session_id)
        .bind(task_id)
        .bind(key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("fetch link write failed: {e}"))?;
        if inserted.is_some() {
            return Ok(FetchStart::Recorded);
        }
        let (started,): (Option<chrono::DateTime<chrono::Utc>>,) = sqlx_core::query_as::query_as(
            "SELECT started_at FROM sensei.session_task_links
              WHERE session_id = $1 AND task_id = $2 AND source = 'fetch'",
        )
        .bind(session_id)
        .bind(task_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| format!("fetch link read failed: {e}"))?;
        started
            .map(FetchStart::AlreadyStarted)
            .ok_or_else(|| "fetch link without started_at".to_string())
    }
}

/// One resolved-target row as the dōjō resolver returns it, for storage
/// in the daemon replica (`sensei.target_resolutions`, #113).
#[derive(Debug, Clone)]
pub struct TargetResolutionRow<'a> {
    pub target_id: &'a uuid::Uuid,
    pub level: &'a str,
    pub metric_key: &'a str,
    pub paths: Option<&'a [String]>,
    pub threshold: f64,
    pub comparator: &'a str,
    pub mode: &'a str,
    pub ratchet: bool,
    pub delta_scoped: bool,
    pub min_coverage: Option<f64>,
    pub unit: Option<&'a str>,
    pub source_label: Option<&'a str>,
    pub set_at: Option<chrono::DateTime<chrono::Utc>>,
    pub note: Option<&'a str>,
    pub entitled: bool,
    pub reason_code: Option<&'a str>,
}

/// A stored replica row read back (owned).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct StoredResolution {
    pub target_id: uuid::Uuid,
    pub level: String,
    pub metric_key: String,
    pub paths: Option<Vec<String>>,
    pub threshold: f64,
    pub comparator: String,
    pub mode: String,
    pub ratchet: bool,
    pub delta_scoped: bool,
    pub min_coverage: Option<f64>,
    pub unit: Option<String>,
    pub source_label: Option<String>,
    pub set_at: Option<chrono::DateTime<chrono::Utc>>,
    pub note: Option<String>,
    pub entitled: bool,
    pub reason_code: Option<String>,
    pub fetched_at: chrono::DateTime<chrono::Utc>,
}

impl PgStore {
    /// Replace one context's replica rows WHOLE, in one transaction
    /// (#113): delete the context's rows, insert the resolver answer.
    /// A target removed in the dōjō disappears locally. Callers only
    /// invoke this after a SUCCESSFUL fetch — a failed fetch must leave
    /// previous rows and `fetched_at` untouched (the sync records the
    /// error separately). Returns rows inserted.
    #[allow(clippy::too_many_arguments)]
    pub async fn replace_target_context(
        &self,
        repository_id: &uuid::Uuid,
        sprint_key: Option<&str>,
        task_type: Option<&str>,
        task_key: Option<&str>,
        rows: &[TargetResolutionRow<'_>],
    ) -> Result<u32, String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        sqlx_core::query::query(
            "DELETE FROM sensei.target_resolutions
              WHERE repository_id = $1
                AND sprint_key IS NOT DISTINCT FROM $2
                AND task_type IS NOT DISTINCT FROM $3
                AND task_key IS NOT DISTINCT FROM $4",
        )
        .bind(repository_id)
        .bind(sprint_key)
        .bind(task_type)
        .bind(task_key)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        for row in rows {
            sqlx_core::query::query(
                "INSERT INTO sensei.target_resolutions (
                    repository_id, sprint_key, task_type, task_key, target_id, level,
                    metric_key, paths, threshold, comparator, mode, ratchet,
                    delta_scoped, min_coverage, unit, source_label, set_at, note,
                    entitled, reason_code, fetched_at)
                 VALUES ($1,$2,$3,$4,$5,$6::sensei.target_level,$7,$8,$9,$10,$11::sensei.target_mode,$12,$13,$14,$15,$16,$17,$18,$19,$20, now())",
            )
            .bind(repository_id)
            .bind(sprint_key)
            .bind(task_type)
            .bind(task_key)
            .bind(row.target_id)
            .bind(row.level)
            .bind(row.metric_key)
            .bind(row.paths)
            .bind(row.threshold)
            .bind(row.comparator)
            .bind(row.mode)
            .bind(row.ratchet)
            .bind(row.delta_scoped)
            .bind(row.min_coverage)
            .bind(row.unit)
            .bind(row.source_label)
            .bind(row.set_at)
            .bind(row.note)
            .bind(row.entitled)
            .bind(row.reason_code)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(rows.len() as u32)
    }

    /// The replica rows for exactly one context (NULL components match
    /// NULL context keys — the bare context is its own context).
    pub async fn list_target_resolutions(
        &self,
        repository_id: &uuid::Uuid,
        sprint_key: Option<&str>,
        task_type: Option<&str>,
        task_key: Option<&str>,
    ) -> Result<Vec<StoredResolution>, String> {
        use sqlx_core::row::Row;
        // Named-column mapping, not a 17-wide tuple: sqlx's FromRow stops
        // at 16 fields (house idiom, cf. metrics.rs).
        let rows = sqlx_core::query::query(
            "SELECT target_id, level::text AS level, metric_key, paths,
                    threshold::float8 AS threshold, comparator, mode::text AS mode,
                    ratchet, delta_scoped, min_coverage::float8 AS min_coverage,
                    unit, source_label, set_at, note, entitled, reason_code, fetched_at
               FROM sensei.target_resolutions
              WHERE repository_id = $1
                AND sprint_key IS NOT DISTINCT FROM $2
                AND task_type IS NOT DISTINCT FROM $3
                AND task_key IS NOT DISTINCT FROM $4
              ORDER BY metric_key, paths",
        )
        .bind(repository_id)
        .bind(sprint_key)
        .bind(task_type)
        .bind(task_key)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            out.push(StoredResolution {
                target_id: r.try_get("target_id").map_err(|e| e.to_string())?,
                level: r.try_get("level").map_err(|e| e.to_string())?,
                metric_key: r.try_get("metric_key").map_err(|e| e.to_string())?,
                paths: r.try_get("paths").map_err(|e| e.to_string())?,
                threshold: r.try_get("threshold").map_err(|e| e.to_string())?,
                comparator: r.try_get("comparator").map_err(|e| e.to_string())?,
                mode: r.try_get("mode").map_err(|e| e.to_string())?,
                ratchet: r.try_get("ratchet").map_err(|e| e.to_string())?,
                delta_scoped: r.try_get("delta_scoped").map_err(|e| e.to_string())?,
                min_coverage: r.try_get("min_coverage").map_err(|e| e.to_string())?,
                unit: r.try_get("unit").map_err(|e| e.to_string())?,
                source_label: r.try_get("source_label").map_err(|e| e.to_string())?,
                set_at: r.try_get("set_at").map_err(|e| e.to_string())?,
                note: r.try_get("note").map_err(|e| e.to_string())?,
                entitled: r.try_get("entitled").map_err(|e| e.to_string())?,
                reason_code: r.try_get("reason_code").map_err(|e| e.to_string())?,
                fetched_at: r.try_get("fetched_at").map_err(|e| e.to_string())?,
            });
        }
        Ok(out)
    }
}

/// One evaluation result as the evaluator writes it (borrowed).
#[derive(Debug, Clone)]
pub struct TargetResultWrite<'a> {
    pub repository_id: &'a uuid::Uuid,
    pub target_id: &'a uuid::Uuid,
    pub subject_kind: &'a str,
    pub subject_key: Option<&'a str>,
    pub head_sha: &'a str,
    pub base_sha: Option<&'a str>,
    pub metric_key: &'a str,
    pub paths: Option<&'a [String]>,
    pub level: &'a str,
    pub mode: &'a str,
    pub threshold: f64,
    pub effective_threshold: f64,
    pub comparator: &'a str,
    pub reading: Option<f64>,
    pub baseline: Option<f64>,
    pub coverage: Option<f64>,
    pub verdict: &'a str,
    pub reason_code: Option<&'a str>,
    pub fix_items: &'a serde_json::Value,
    pub fix_title: Option<&'a str>,
    pub fix_detail: Option<&'a str>,
    pub persona_id: Option<&'a uuid::Uuid>,
}

/// One stored result read back (owned).
#[derive(Debug, Clone, PartialEq)]
pub struct TargetResultRecord {
    pub id: uuid::Uuid,
    pub repository_id: uuid::Uuid,
    pub target_id: uuid::Uuid,
    pub subject_kind: String,
    pub subject_key: Option<String>,
    pub head_sha: String,
    pub metric_key: String,
    pub mode: String,
    pub reading: Option<f64>,
    pub threshold: f64,
    pub effective_threshold: f64,
    pub verdict: String,
    pub reason_code: Option<String>,
    pub fix_items: serde_json::Value,
    pub fix_title: Option<String>,
    pub fix_detail: Option<String>,
    pub evaluated_at: chrono::DateTime<chrono::Utc>,
    pub shared_at: Option<chrono::DateTime<chrono::Utc>>,
}

const RESULT_COLUMNS: &str = "id, repository_id, target_id, subject_kind, subject_key,
    head_sha, metric_key, mode::text AS mode, reading::float8 AS reading,
    threshold::float8 AS threshold, effective_threshold::float8 AS effective_threshold,
    verdict::text AS verdict, reason_code, fix_items,
    fix_title, fix_detail, evaluated_at, shared_at";

fn result_row(r: &sqlx_postgres::PgRow) -> Result<TargetResultRecord, String> {
    use sqlx_core::row::Row;
    Ok(TargetResultRecord {
        id: r.try_get("id").map_err(|e| e.to_string())?,
        repository_id: r.try_get("repository_id").map_err(|e| e.to_string())?,
        target_id: r.try_get("target_id").map_err(|e| e.to_string())?,
        subject_kind: r.try_get("subject_kind").map_err(|e| e.to_string())?,
        subject_key: r.try_get("subject_key").map_err(|e| e.to_string())?,
        head_sha: r.try_get("head_sha").map_err(|e| e.to_string())?,
        metric_key: r.try_get("metric_key").map_err(|e| e.to_string())?,
        mode: r.try_get("mode").map_err(|e| e.to_string())?,
        reading: r.try_get("reading").map_err(|e| e.to_string())?,
        threshold: r.try_get("threshold").map_err(|e| e.to_string())?,
        effective_threshold: r.try_get("effective_threshold").map_err(|e| e.to_string())?,
        verdict: r.try_get("verdict").map_err(|e| e.to_string())?,
        reason_code: r.try_get("reason_code").map_err(|e| e.to_string())?,
        fix_items: r.try_get("fix_items").map_err(|e| e.to_string())?,
        fix_title: r.try_get("fix_title").map_err(|e| e.to_string())?,
        fix_detail: r.try_get("fix_detail").map_err(|e| e.to_string())?,
        evaluated_at: r.try_get("evaluated_at").map_err(|e| e.to_string())?,
        shared_at: r.try_get("shared_at").map_err(|e| e.to_string())?,
    })
}

impl PgStore {
    /// Record one evaluation result, replacing any row for the same
    /// (target, repository, subject, head): a re-evaluation of a head
    /// is one row whose verdict/fix copy is current. A replacement
    /// resets `shared_at` — the dōjō's copy is stale until re-pushed.
    pub async fn upsert_target_result(
        &self,
        w: &TargetResultWrite<'_>,
    ) -> Result<uuid::Uuid, String> {
        let base_sha = w.base_sha;
        let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.target_results (
                repository_id, target_id, subject_kind, subject_key, head_sha, base_sha,
                metric_key, paths, level, mode, threshold, effective_threshold, comparator,
                reading, baseline, coverage, verdict, reason_code, fix_items, fix_title,
                fix_detail, persona_id)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9::sensei.target_level,$10::sensei.target_mode,
                     $11,$12,$13,$14,$15,$16,$17::sensei.target_verdict,$18,$19,$20,$21,$22)
             ON CONFLICT ON CONSTRAINT target_results_one_per_head DO UPDATE SET
                base_sha = EXCLUDED.base_sha,
                metric_key = EXCLUDED.metric_key,
                paths = EXCLUDED.paths,
                level = EXCLUDED.level,
                mode = EXCLUDED.mode,
                threshold = EXCLUDED.threshold,
                effective_threshold = EXCLUDED.effective_threshold,
                comparator = EXCLUDED.comparator,
                reading = EXCLUDED.reading,
                baseline = EXCLUDED.baseline,
                coverage = EXCLUDED.coverage,
                verdict = EXCLUDED.verdict,
                reason_code = EXCLUDED.reason_code,
                fix_items = EXCLUDED.fix_items,
                fix_title = EXCLUDED.fix_title,
                fix_detail = EXCLUDED.fix_detail,
                persona_id = EXCLUDED.persona_id,
                evaluated_at = now(),
                shared_at = NULL
             RETURNING id",
        )
        .bind(w.repository_id)
        .bind(w.target_id)
        .bind(w.subject_kind)
        .bind(w.subject_key)
        .bind(w.head_sha)
        .bind(base_sha)
        .bind(w.metric_key)
        .bind(w.paths)
        .bind(w.level)
        .bind(w.mode)
        .bind(w.threshold)
        .bind(w.effective_threshold)
        .bind(w.comparator)
        .bind(w.reading)
        .bind(w.baseline)
        .bind(w.coverage)
        .bind(w.verdict)
        .bind(w.reason_code)
        .bind(w.fix_items)
        .bind(w.fix_title)
        .bind(w.fix_detail)
        .bind(w.persona_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// Ticket/sprint results of one repository not yet accepted by the
    /// dōjō (the push queue), oldest first, capped.
    pub async fn unshared_target_results(
        &self,
        repository_id: &uuid::Uuid,
        limit: i64,
    ) -> Result<Vec<TargetResultRecord>, String> {
        let rows = sqlx_core::query::query(&format!(
            "SELECT {RESULT_COLUMNS} FROM sensei.target_results
              WHERE repository_id = $1 AND shared_at IS NULL
                AND subject_kind IN ('ticket','sprint')
              ORDER BY evaluated_at, id LIMIT $2"
        ))
        .bind(repository_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        rows.iter().map(result_row).collect()
    }

    /// Mark exactly the rows the dōjō accepted as shared (the
    /// push_allowed contract: a rejected batch marks nothing).
    pub async fn mark_target_results_shared(&self, ids: &[uuid::Uuid]) -> Result<u64, String> {
        if ids.is_empty() {
            return Ok(0);
        }
        let done = sqlx_core::query::query(
            "UPDATE sensei.target_results SET shared_at = now() WHERE id = ANY($1)",
        )
        .bind(ids)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(done.rows_affected())
    }

    /// The ratchet baseline for one (repository, metric, paths) series.
    pub async fn target_baseline(
        &self,
        repository_id: &uuid::Uuid,
        metric_key: &str,
        paths: Option<&[String]>,
    ) -> Result<Option<f64>, String> {
        let row: Option<(f64,)> = sqlx_core::query_as::query_as(
            "SELECT baseline::float8 FROM sensei.target_baselines
              WHERE repository_id = $1 AND metric_key = $2
                AND paths IS NOT DISTINCT FROM $3",
        )
        .bind(repository_id)
        .bind(metric_key)
        .bind(paths)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|r| r.0))
    }

    /// Store (or advance) a ratchet baseline and its sprint count.
    pub async fn set_target_baseline(
        &self,
        repository_id: &uuid::Uuid,
        metric_key: &str,
        paths: Option<&[String]>,
        baseline: f64,
        sprints_seen: i32,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "INSERT INTO sensei.target_baselines (repository_id, metric_key, paths, baseline, sprints_seen, advanced_at)
             VALUES ($1,$2,$3,$4,$5, now())
             ON CONFLICT ON CONSTRAINT target_baselines_one_per_series DO UPDATE SET
                baseline = EXCLUDED.baseline,
                sprints_seen = EXCLUDED.sprints_seen,
                advanced_at = now()",
        )
        .bind(repository_id)
        .bind(metric_key)
        .bind(paths)
        .bind(baseline)
        .bind(sprints_seen)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }
}

impl PgStore {
    /// Whether the repository's root folder(s) are subtree-complete in
    /// `sensei.folder_completeness` (TG4 graph readers): the index
    /// beneath a graph reading either covers the whole tree or the
    /// reading is `index_incomplete`, never a partial count. A
    /// repository with no root folder row has never been walked —
    /// incomplete, honestly.
    pub async fn repository_subtree_complete(
        &self,
        repository_id: &uuid::Uuid,
    ) -> Result<bool, String> {
        let row: Option<(bool,)> = sqlx_core::query_as::query_as(
            "SELECT bool_and(c.subtree_complete) FROM sensei.folders f
               JOIN sensei.folder_completeness c ON c.id = f.id
              WHERE f.repository_id = $1 AND f.parent_id IS NULL",
        )
        .bind(repository_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.and_then(|(b,)| b.then_some(true)).unwrap_or(false))
    }

    /// The latest stored value + props for one repository metric
    /// (TG4 graph readers read the architecture family from
    /// `sensei.metric_facts`). `None` when the metric has never been
    /// computed for this repository — absence, never a fabricated 0.
    pub async fn latest_repository_metric(
        &self,
        repository_id: &uuid::Uuid,
        metric_key: &str,
    ) -> Result<Option<(f64, serde_json::Value)>, String> {
        let row: Option<(f64, serde_json::Value)> = sqlx_core::query_as::query_as(
            "SELECT value::float8, props FROM sensei.metric_facts
              WHERE repository_id = $1 AND metric = $2
              ORDER BY computed_on DESC, identity LIMIT 1",
        )
        .bind(repository_id)
        .bind(metric_key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row)
    }
}
