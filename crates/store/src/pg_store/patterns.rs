use super::*;

#[allow(dead_code, clippy::type_complexity)]
impl PgStore {
    /// Cache read for the narration-cache pipeline. Returns the persisted
    /// `(title, detail)` for `(kind, facts_hash)` and bumps `last_used_at`
    /// in the same statement so hot copy stays warm. `None` on cache miss or
    /// DB error (the caller then generates fresh or falls back to a static
    /// template). DB errors are logged, never swallowed silently.
    pub async fn get_narration_cache(
        &self,
        kind: &str,
        facts_hash: &str,
    ) -> Option<(String, String)> {
        let row: Result<Option<(String, String)>, _> = sqlx_core::query_as::query_as(
            "UPDATE sensei.narration_cache SET last_used_at = now() \
             WHERE kind = $1 AND facts_hash = $2 RETURNING title, detail",
        )
        .bind(kind)
        .bind(facts_hash)
        .fetch_optional(&self.pool)
        .await;
        match row {
            Ok(hit) => hit,
            Err(e) => {
                tracing::warn!(error = %e, kind, "get_narration_cache: DB error — treating as cache miss");
                None
            }
        }
    }

    /// [`Self::get_narration_cache`] for many keys in ONE statement: each hit's
    /// `(title, detail)` keyed by `(kind, facts_hash)`, `last_used_at` bumped;
    /// a miss is absent. A DB error reads as every key missing, logged — the
    /// same contract as the single read (the caller warms copy on a miss).
    pub async fn get_narration_cache_many(
        &self,
        keys: &[(&str, &str)],
    ) -> std::collections::HashMap<(String, String), (String, String)> {
        if keys.is_empty() {
            return Default::default();
        }
        let kinds: Vec<&str> = keys.iter().map(|(k, _)| *k).collect();
        let hashes: Vec<&str> = keys.iter().map(|(_, h)| *h).collect();
        let rows: Result<Vec<(String, String, String, String)>, _> = sqlx_core::query_as::query_as(
            "UPDATE sensei.narration_cache nc SET last_used_at = now() \
               FROM unnest($1::text[], $2::text[]) AS k(kind, facts_hash) \
              WHERE nc.kind = k.kind AND nc.facts_hash = k.facts_hash \
             RETURNING nc.kind, nc.facts_hash, nc.title, nc.detail",
        )
        .bind(kinds)
        .bind(hashes)
        .fetch_all(&self.pool)
        .await;
        match rows {
            Ok(rows) => rows.into_iter().map(|(k, h, t, d)| ((k, h), (t, d))).collect(),
            Err(e) => {
                tracing::warn!(error = %e, "get_narration_cache_many: DB error — treating as cache misses");
                Default::default()
            }
        }
    }

    /// Cache write for the narration-cache pipeline. Upserts the generated copy
    /// for `(kind, facts_hash)`; a newer generation wins on conflict and both
    /// timestamps reset. DB errors are logged and swallowed (the caller has
    /// already returned copy to the user — a failed cache write is not fatal).
    pub async fn upsert_narration_cache(&self, entry: &NarrationRow<'_>) {
        let &NarrationRow { kind, facts_hash, title, detail, model_provider, model_id } = entry;
        let res = sqlx_core::query::query(
            "INSERT INTO sensei.narration_cache \
               (kind, facts_hash, title, detail, model_provider, model_id) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (kind, facts_hash) DO UPDATE SET \
               title = EXCLUDED.title, detail = EXCLUDED.detail, \
               model_provider = EXCLUDED.model_provider, model_id = EXCLUDED.model_id, \
               generated_at = now(), last_used_at = now()",
        )
        .bind(kind)
        .bind(facts_hash)
        .bind(title)
        .bind(detail)
        .bind(model_provider)
        .bind(model_id)
        .execute(&self.pool)
        .await;
        if let Err(e) = res {
            tracing::warn!(error = %e, kind, "upsert_narration_cache: DB error — copy not cached");
        }
    }

    // ── Tags (controlled vocabulary) ──────────────────────────────────

    /// Accept a `pending` recommendation and carry out the action it stands for.
    ///
    /// Guards the transition to `accepted` at the `pending` state so a
    /// double-click / stale UI can't push an already-decided rec back to
    /// accepted — errors (verbatim) when the row is missing or already decided,
    /// which the HTTP handler maps to 409. Because the guard fires at most once,
    /// the action side effect below runs at most once too.
    ///
    /// A `promote_pattern` rec advances its source pattern's lifecycle to `rule`
    /// (`based_on.patterns[0]`), which the Patterns read path then renders as an
    /// `adopted` pattern. Non-atomic by design: the status flip and the
    /// lifecycle advance are two autocommit statements rather than one
    /// transaction, because reusing `promote_pattern` (DRY) precludes enrolling
    /// it in a caller-side tx without duplicating its SQL. The pending-guard
    /// already makes re-promotion impossible, so the only failure window —
    /// status flipped, promote failed — is a logged inconsistency (surfaced at
    /// error level), never a double-write.
    pub async fn accept_recommendation(&self, id: &uuid::Uuid) -> Result<(), String> {
        let row: Option<(String, String)> = sqlx_core::query_as::query_as(
            "UPDATE inference.recommendations
                SET status = 'accepted'::sensei.recommendation_status,
                    acted_at = now()
              WHERE id = $1 AND status = 'pending'
          RETURNING action_type, based_on::text",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let Some((action_type, based_on)) = row else {
            return Err("recommendation not found or already decided".into());
        };

        // A missing/empty/non-uuid `based_on.patterns[0]` yields None here, so a
        // promote_pattern rec with no provenance short-circuits to a no-op.
        if action_type == "promote_pattern"
            && let Some(pattern_id) = Self::based_on_first_pattern(&based_on)
            && let Err(e) = self.promote_pattern(&pattern_id, "rule").await
        {
            // The status flip already committed; the guard blocks a
            // retry-promotion, so log loudly rather than swallow — the
            // rec IS accepted, only the lifecycle advance was lost.
            tracing::error!(
                error = %e, recommendation = %id, pattern = %pattern_id,
                "accept_recommendation: pattern promotion failed after status flip"
            );
        }
        Ok(())
    }

    /// The `action_type`s that materialize a governance RULE on accept (spec
    /// 2026-08-20 insight-acceptance-materialization, P-A). Everything else falls
    /// back to the plain [`Self::accept_recommendation`] status flip.
    pub fn is_rule_class_action(action_type: &str) -> bool {
        matches!(action_type, "revise_rule" | "promote_pattern" | "enrich_memory")
    }

    /// Read a pending recommendation's fields for a materialization preview WITHOUT
    /// deciding it: `(action_type, title, why, impact, workspace_id, based_on)`.
    /// `None` when the rec is absent or already decided (so a stale UI previews
    /// nothing rather than a fabricated artifact).
    pub async fn recommendation_for_materialize(
        &self,
        id: &uuid::Uuid,
    ) -> Result<Option<(String, String, String, Option<String>, uuid::Uuid, String)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT action_type, title, why, impact, workspace_id, based_on::text
               FROM inference.recommendations
              WHERE id = $1 AND status = 'pending'",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    /// The `prompt` (ready-to-send instruction; for `create_agent` it's a full agent
    /// system-prompt) of a recommendation — the body seed a file materialization
    /// (P-B) renders into a SKILL.md / agent `.md`. `None` when absent or unset.
    pub async fn recommendation_prompt(&self, id: &uuid::Uuid) -> Result<Option<String>, String> {
        let row: Option<(Option<String>,)> = sqlx_core::query_as::query_as(
            "SELECT prompt FROM inference.recommendations WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.and_then(|(p,)| p))
    }

    /// Accept a rule-class recommendation AND materialize it into a durable
    /// governance rule — a `sensei.memories` row at `namespace_id` (the resolved
    /// scope; `None` = the always-on general/user rung) with `enforcement`
    /// (default `recommended`), which immediately enters live rule resolution
    /// (`get_rules` / the SessionStart push). `title`/`content` default to the
    /// rec's `title`/`why`; callers may override (the review-before-apply edit).
    /// Records `materialized_ref` on the rec so the effect can be measured + undone.
    ///
    /// Order mirrors [`Self::accept_recommendation`]'s documented tradeoff: flip the
    /// status under the pending-guard FIRST (idempotent — a double click 409s), then
    /// materialize. A materialize failure AFTER the flip is logged loudly (the rec
    /// is accepted, the rule write is lost + recoverable), never a silent swallow —
    /// and never a fabricated rule. Returns the `materialized_ref` written, or
    /// `Err("... not rule-class")` when the caller mis-routed a non-rule action.
    pub async fn accept_recommendation_as_rule(
        &self,
        id: &uuid::Uuid,
        accept: &RuleAcceptance<'_>,
    ) -> Result<serde_json::Value, String> {
        let &RuleAcceptance { namespace_id, enforcement, gov_scope, title_override, body_override } =
            accept;
        let row: Option<(String, String, String, Option<String>, uuid::Uuid, String)> =
            sqlx_core::query_as::query_as(
                "UPDATE inference.recommendations
                    SET status = 'accepted'::sensei.recommendation_status, acted_at = now()
                  WHERE id = $1 AND status = 'pending'
              RETURNING action_type, title, why, impact, workspace_id, based_on::text",
            )
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        let Some((action_type, title, why, impact, workspace_id, based_on)) = row else {
            return Err("recommendation not found or already decided".into());
        };
        if !Self::is_rule_class_action(&action_type) {
            // The caller should have routed this to the plain accept; the status is
            // already flipped, so surface the mis-route rather than fabricate a rule.
            return Err(format!("recommendation action_type '{action_type}' is not rule-class"));
        }

        // A rule needs a body. Recs always carry a non-empty `why`; an override wins.
        let content = body_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| why.trim().to_string());
        let rule_title = title_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(title.trim())
            .to_string();
        // Legacy memory_scope mirrors the governance scope for the older read paths;
        // the real binding is namespace_id + enforcement.
        let mem_scope = match gov_scope {
            "organization" => "stack",
            "general" | "user" => "global",
            _ => "workspace",
        };

        let mem = crate::pg_store::InsertMemory {
            workspace_id: Some(workspace_id),
            scope: mem_scope.to_string(),
            scope_filter: None,
            mtype: "convention".to_string(),
            title: rule_title,
            content,
            impact,
            tags: vec!["accepted-recommendation".to_string()],
            triage_signal: None,
            status: "active".to_string(), // an accepted rule is live immediately
            namespace_id: namespace_id.copied(),
            enforcement: enforcement.map(str::to_string),
            origin: Some("authored".to_string()), // the user accepted → authored
            source_id: None,
            spine_slot: None,
            feature: None,
        };
        let memory_id = self.insert_memory(&mem).await.map_err(|e| {
            tracing::error!(error = %e, recommendation = %id, "accept_recommendation_as_rule: memory insert failed AFTER status flip — rec accepted, rule lost");
            e
        })?;

        // promote_pattern also advances the source pattern's lifecycle (preserve the
        // legacy side-effect) — best-effort, never blocks the rule write.
        if action_type == "promote_pattern"
            && let Some(pattern_id) = Self::based_on_first_pattern(&based_on)
            && let Err(e) = self.promote_pattern(&pattern_id, "rule").await
        {
            tracing::error!(error = %e, recommendation = %id, pattern = %pattern_id, "accept_recommendation_as_rule: pattern lifecycle advance failed (rule still written)");
        }

        let materialized = serde_json::json!({
            "kind": "rule",
            "memory_id": memory_id,
            "namespace_id": namespace_id,
            "scope": gov_scope,
            "enforcement": enforcement.unwrap_or("recommended"),
        });
        sqlx_core::query::query(
            "UPDATE inference.recommendations SET materialized_ref = $2 WHERE id = $1",
        )
        .bind(id)
        .bind(&materialized)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(materialized)
    }

    /// Flip a pending recommendation to `accepted` (guarded, idempotent) and RETURN
    /// the seed a file-materializer (P-B skill/agent) needs: `(action_type, title,
    /// why, prompt)`. The file write + `materialized_ref` happen in the handler
    /// (I/O lives outside the store); [`Self::set_recommendation_materialized`]
    /// records the ref after the file lands. Mirrors the accept-then-side-effect
    /// tradeoff of [`Self::accept_recommendation`]. `None` ⇒ absent/already decided.
    pub async fn begin_file_materialization(
        &self,
        id: &uuid::Uuid,
    ) -> Result<Option<(String, String, String, Option<String>)>, String> {
        sqlx_core::query_as::query_as(
            "UPDATE inference.recommendations
                SET status = 'accepted'::sensei.recommendation_status, acted_at = now()
              WHERE id = $1 AND status = 'pending'
          RETURNING action_type, title, why, prompt",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    /// Record what an accept materialized (the `materialized_ref` provenance) on an
    /// already-accepted recommendation. Called after a file write (P-B) so the ref
    /// points at the written path. Idempotent set.
    pub async fn set_recommendation_materialized(
        &self,
        id: &uuid::Uuid,
        materialized: &serde_json::Value,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE inference.recommendations SET materialized_ref = $2 WHERE id = $1",
        )
        .bind(id)
        .bind(materialized)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Move a `pending` recommendation to `dismissed` (the reject terminal —
    /// the enum uses `dismissed`, not `rejected`). Same shape as accept:
    /// idempotency-guarded so a stale UI can't clobber a real decision.
    pub async fn reject_recommendation(&self, id: &uuid::Uuid) -> Result<(), String> {
        let result = sqlx_core::query::query(
            "UPDATE inference.recommendations
                SET status = 'dismissed'::sensei.recommendation_status,
                    acted_at = now()
              WHERE id = $1 AND status = 'pending'",
        )
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        if result.rows_affected() == 0 {
            return Err("recommendation not found or already decided".into());
        }
        Ok(())
    }

    /// Hide one of `workspace_id`'s PENDING recommendations from the pending read
    /// for `days`, returning when it wakes. A re-snooze replaces the wake time.
    /// A snoozed rec stops being the focal pick at once. `None` when that
    /// workspace has no pending recommendation with this id.
    pub async fn snooze_recommendation(
        &self,
        workspace_id: &uuid::Uuid,
        id: &uuid::Uuid,
        days: i32,
    ) -> Result<Option<chrono::DateTime<chrono::Utc>>, String> {
        let row: Option<(chrono::DateTime<chrono::Utc>,)> = sqlx_core::query_as::query_as(
            "UPDATE inference.recommendations
                SET snoozed_until = now() + make_interval(days => $3), focal = false
              WHERE id = $2 AND workspace_id = $1 AND status = 'pending'
          RETURNING snoozed_until",
        )
        .bind(workspace_id)
        .bind(id)
        .bind(days)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|(t,)| t))
    }

    /// The workspace a recommendation belongs to, or `None` when no
    /// recommendation has this id. The handlers act on a rec only through its
    /// own workspace's URL.
    pub async fn recommendation_workspace(
        &self,
        id: &uuid::Uuid,
    ) -> Result<Option<uuid::Uuid>, String> {
        let row: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT workspace_id FROM inference.recommendations WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|(w,)| w))
    }

    pub async fn measure_recommendation(
        &self,
        id: &uuid::Uuid,
        verdict: &str,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE inference.recommendations SET verdict = $2::sensei.recommendation_verdict, measured_at = now() WHERE id = $1"
        ).bind(id).bind(verdict).execute(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn list_recommendations(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, String, String, String, String)> = sqlx_core::query_as::query_as(
            "SELECT id, title, why, urgency::text, status::text, verdict::text FROM inference.recommendations WHERE workspace_id = $1 ORDER BY urgency::text"
        ).bind(workspace_id).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, title, why, urg, status, verdict)| {
            serde_json::json!({ "id": id, "title": title, "why": why, "urgency": urg, "status": status, "verdict": verdict })
        }).collect())
    }

    /// Insert a recommendation with provenance (#69 L2 generator). `based_on`
    /// links the L1/L2 artifacts reasoned over (`{patterns,memories,corrections}`),
    /// distinct from raw session/file `evidence`. Used for idempotency.
    pub async fn create_recommendation_full(
        &self,
        row: &RecommendationRow<'_>,
    ) -> Result<uuid::Uuid, String> {
        // EXHAUSTIVE (#161): a field added to `RecommendationRow` stops this
        // compiling until someone binds it.
        let RecommendationRow {
            workspace_id,
            title,
            why,
            impact,
            action_type,
            urgency,
            based_on,
            reasoning_trace_id,
            prompt,
        } = row;
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO inference.recommendations(workspace_id, title, why, impact, action_type, urgency, based_on, reasoning_trace_id, prompt)
             VALUES($1, $2, $3, $4, $5, $6::sensei.recommendation_urgency, $7::jsonb, $8, $9) RETURNING id"
        ).bind(workspace_id).bind(title).bind(why).bind(impact).bind(action_type).bind(urgency)
            .bind(based_on.to_string()).bind(reasoning_trace_id).bind(prompt)
            .fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// True if any recommendation for `workspace_id` already cites `pattern_id` in
    /// `based_on.patterns`. The L2 generator's idempotency guard.
    pub async fn recommendation_exists_for_memory(
        &self,
        workspace_id: &uuid::Uuid,
        memory_id: &uuid::Uuid,
    ) -> Result<bool, String> {
        let row: (bool,) = sqlx_core::query_as::query_as(
            "SELECT EXISTS(
               SELECT 1 FROM inference.recommendations
                WHERE workspace_id = $1 AND based_on->'memories' @> to_jsonb($2::text)
             )",
        )
        .bind(workspace_id)
        .bind(memory_id.to_string())
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    pub async fn recommendation_exists_for_pattern(
        &self,
        workspace_id: &uuid::Uuid,
        pattern_id: &uuid::Uuid,
    ) -> Result<bool, String> {
        let row: (bool,) = sqlx_core::query_as::query_as(
            "SELECT EXISTS(
               SELECT 1 FROM inference.recommendations
                WHERE workspace_id = $1 AND based_on->'patterns' @> to_jsonb($2::text)
             )",
        )
        .bind(workspace_id)
        .bind(pattern_id.to_string())
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    // ── Recommendation ranking (ranking.rs) ──────────────────────────

    /// Pending recs for a workspace with the scoring factors joined from their
    /// source patterns (`based_on.patterns` → `detected_patterns`): returns
    /// `(id, action_type, urgency, avg_confidence, max_recurrence)`. A rec with
    /// no joinable pattern yields `avg_confidence = None`, `max_recurrence = 0`.
    pub async fn get_pending_recs_for_ranking(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<(uuid::Uuid, String, String, Option<f64>, i32)>, String> {
        let rows: Vec<(uuid::Uuid, String, String, Option<f64>, i32)> =
            sqlx_core::query_as::query_as(
                "SELECT r.id, r.action_type, r.urgency::text,
                    avg(dp.confidence)::float8 AS avg_conf,
                    COALESCE(max(dp.instance_count), 0)::int4 AS max_recur
               FROM inference.recommendations r
               LEFT JOIN LATERAL jsonb_array_elements_text(
                     CASE WHEN jsonb_typeof(r.based_on->'patterns') = 'array'
                          THEN r.based_on->'patterns' ELSE '[]'::jsonb END
                   ) AS pid(v) ON true
               LEFT JOIN inference.detected_patterns dp ON dp.id = pid.v::uuid
              WHERE r.workspace_id = $1 AND r.status = 'pending'
                AND (r.snoozed_until IS NULL OR r.snoozed_until <= now())
              GROUP BY r.id, r.action_type, r.urgency",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// Clear the focal flag across a workspace (before a fresh ranking pass marks a
    /// new one) so a previously-focal rec that has since been acted on or
    /// out-scored never stays flagged.
    pub async fn clear_workspace_focal(&self, workspace_id: &uuid::Uuid) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE inference.recommendations SET focal = false WHERE workspace_id = $1 AND focal",
        )
        .bind(workspace_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Persist a rec's computed `score` + `focal`, mirroring the factor
    /// breakdown into `based_on.score_factors` for explainability.
    pub async fn set_recommendation_rank(
        &self,
        id: &uuid::Uuid,
        score: f64,
        focal: bool,
        factors: &serde_json::Value,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE inference.recommendations
                SET score = $2::float8::numeric(5,2),
                    focal = $3,
                    based_on = jsonb_set(based_on, '{score_factors}', $4::jsonb, true)
              WHERE id = $1",
        )
        .bind(id)
        .bind(score)
        .bind(focal)
        .bind(factors.to_string())
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ── Communities (inference) ───────────────────────────────────────

    pub async fn insert_reasoning_trace(
        &self,
        trace: &ReasoningTraceRow<'_>,
    ) -> Result<uuid::Uuid, String> {
        let &ReasoningTraceRow {
            workspace_id,
            trigger_event,
            trigger_detail,
            models_used,
            exchanges,
            consensus,
        } = trace;
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO inference.reasoning_traces(workspace_id, trigger_event, trigger_detail, models_used, exchanges, consensus) VALUES($1, $2, $3, $4, $5, $6) RETURNING id"
        ).bind(workspace_id).bind(trigger_event).bind(trigger_detail).bind(models_used).bind(exchanges).bind(consensus)
            .fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// True if a reasoning trace for `workspace_id` already carries this
    /// finding-set `signature` (in `trigger_detail`). The consolidation tier's
    /// idempotency guard — keeps the LLM call from re-firing on the same signals.
    pub async fn reasoning_trace_exists_with_signature(
        &self,
        workspace_id: &uuid::Uuid,
        signature: &str,
    ) -> Result<bool, String> {
        let row: (bool,) = sqlx_core::query_as::query_as(
            "SELECT EXISTS(SELECT 1 FROM inference.reasoning_traces WHERE workspace_id = $1 AND trigger_detail->>'signature' = $2)"
        ).bind(workspace_id).bind(signature).fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Impact reports (#70 read-path): recommendations that have been acted on
    /// or carry a consolidation trace, joined to that trace. Powers the
    /// Observatory Impact view (before/after FTR + the MOE-style reasoning).
    pub async fn get_workspace_impact(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, String, String, String, Option<f64>, Option<f64>, serde_json::Value, Option<Vec<String>>, Option<serde_json::Value>)> =
            sqlx_core::query_as::query_as(
                "SELECT r.id, r.title, r.action_type, r.status::text, r.verdict::text,
                        r.baseline_ftr::float8, r.current_ftr::float8, r.props,
                        t.models_used, t.consensus
                   FROM inference.recommendations r
                   LEFT JOIN inference.reasoning_traces t ON t.id = r.reasoning_trace_id
                  WHERE r.workspace_id = $1
                    AND (r.reasoning_trace_id IS NOT NULL OR r.verdict <> 'pending'::sensei.recommendation_verdict)
                  ORDER BY r.measured_at DESC NULLS LAST"
            ).bind(workspace_id).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, title, action_type, status, verdict, baseline, current, props, models, consensus)| {
            // The reasoning field carries the honest single-verdict JSON to the
            // UI: `{headline, body, modelsUsed: string[], suggestedRevision}`
            // when measure has populated it, or null when the rec has no trace
            // yet. HONEST SINGLE VERDICT (#109 audit): no fabricated consensus
            // tally or per-model panelist verdicts — there is one FTR-delta
            // verdict, and `modelsUsed` lists the models that actually ran.
            let reasoning = consensus.map(|synth| {
                // The honest synth is marked by `headline` — flow it straight through.
                if synth.get("headline").is_some() {
                    synth
                } else {
                    // Legacy/old-shape trace (e.g. `{conclusion}` from the retired
                    // consensus path). Surface the REAL model names from the trace;
                    // never fabricate per-model roles/notes/verdicts.
                    let conclusion = synth.get("conclusion")
                        .and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let names = models.clone().unwrap_or_default();
                    serde_json::json!({
                        "headline":          if conclusion.is_empty() { "Reasoning captured (no narrative)".into() } else { conclusion },
                        "body":              serde_json::Value::Null,
                        "modelsUsed":        names,
                        "suggestedRevision": serde_json::Value::Null,
                    })
                }
            });

            serde_json::json!({
                "id": id, "title": title, "actionType": action_type, "status": status,
                "verdict": verdict, "baselineFtr": baseline, "currentFtr": current,
                "ftrDelta": match (current, baseline) { (Some(c), Some(b)) => Some(((c - b) * 1000.0).round() / 1000.0), _ => None },
                "props": props,
                "reasoning": reasoning,
            })
        }).collect())
    }

    // ── Tool insights cache (T2 Slice D) ─────────────────────────────────

    /// Append a snapshot row for one tool. Called by the
    /// `AggregateToolInsights` task once per tool per tick. Historical rows
    /// stay in place so a follow-up trend chart can walk `computed_at` back
    /// in time.
    pub async fn insert_tool_insight(
        &self,
        tool_name: &str,
        metrics: &serde_json::Value,
        signal: Option<&sensei_model::model::tool_signals::Signal>,
    ) -> Result<(), String> {
        use sensei_model::model::tool_signals::variant_str;
        let (variant, title, detail) = match signal {
            Some(s) => {
                (Some(variant_str(s.variant)), Some(s.title.as_str()), Some(s.detail.as_str()))
            }
            None => (None, None, None),
        };
        sqlx_core::query::query(
            "INSERT INTO sensei.tool_insights
                (tool_name, metrics, signal_variant, signal_title, signal_detail)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(tool_name)
        .bind(metrics)
        .bind(variant)
        .bind(title)
        .bind(detail)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Read the latest cached insight per tool. Returns `(tool_name,
    /// computed_at, metrics, signal_variant, signal_title, signal_detail)`
    /// tuples ordered by variant priority (warn > opportunity > unused >
    /// win > null) so the caller can render them straight through.
    pub async fn get_latest_tool_insights(&self) -> Result<Vec<serde_json::Value>, String> {
        // DISTINCT ON (tool_name) with ORDER BY tool_name, computed_at DESC
        // is the compact "latest row per tool" trick — Postgres picks the
        // first tuple per group. Wrapped in an outer SELECT so we can add
        // the variant-priority ordering the endpoint expects.
        #[allow(clippy::type_complexity)]
        let rows: Vec<(
            String,                        // tool_name
            chrono::DateTime<chrono::Utc>, // computed_at
            serde_json::Value,             // metrics
            Option<String>,                // variant
            Option<String>,                // title
            Option<String>,                // detail
        )> = sqlx_core::query_as::query_as(
            "SELECT tool_name, computed_at, metrics,
                    signal_variant, signal_title, signal_detail
               FROM (
                 SELECT DISTINCT ON (tool_name)
                        tool_name, computed_at, metrics,
                        signal_variant, signal_title, signal_detail
                   FROM sensei.tool_insights
                  ORDER BY tool_name, computed_at DESC
               ) latest
              ORDER BY CASE signal_variant
                         WHEN 'warn'        THEN 0
                         WHEN 'opportunity' THEN 1
                         WHEN 'unused'      THEN 2
                         WHEN 'win'         THEN 3
                         ELSE 4
                       END,
                       computed_at DESC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        Ok(rows
            .into_iter()
            .map(|(tool_name, computed_at, metrics, variant, title, detail)| {
                serde_json::json!({
                    "toolName":   tool_name,
                    "computedAt": computed_at.to_rfc3339(),
                    "metrics":    metrics,
                    "variant":    variant,
                    "title":      title,
                    "detail":     detail,
                })
            })
            .collect())
    }

    // ── Doc-drift scan (T3 Slice 2.3) ────────────────────────────────────

    /// List manual impact-verdict entries for a workspace, newest first.
    /// Optional `verdict` filter narrows to one lifecycle stage (`pending`,
    /// `success`, `mixed`, `failure`).
    pub async fn list_impact_verdicts(
        &self,
        workspace_id: &uuid::Uuid,
        verdict: Option<&str>,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(
            uuid::Uuid,
            Option<uuid::Uuid>,
            Option<uuid::Uuid>,
            String,
            Option<String>,
            String,
            chrono::DateTime<chrono::Utc>,
            Option<chrono::DateTime<chrono::Utc>>,
        )> = sqlx_core::query_as::query_as(
            "SELECT id, session_id, memory_id, title, note, verdict::text, created_at, decided_at
                   FROM sensei.impact_verdicts
                  WHERE workspace_id = $1
                    AND ($2::text IS NULL OR verdict::text = $2)
                  ORDER BY created_at DESC
                  LIMIT 200",
        )
        .bind(workspace_id)
        .bind(verdict)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        Ok(rows
            .into_iter()
            .map(|(id, session_id, memory_id, title, note, verdict, created_at, decided_at)| {
                // D74: a mixed verdict keeps the memory and offers retire.
                let suggested_action = match verdict.as_str() {
                    "mixed" if memory_id.is_some() => Some("retire"),
                    _ => None,
                };
                serde_json::json!({
                    "id":         id,
                    "sessionId":  session_id,
                    "memoryId":   memory_id,
                    "title":      title,
                    "note":       note,
                    "verdict":    verdict,
                    "createdAt":  created_at.to_rfc3339(),
                    "decidedAt":  decided_at.map(|t| t.to_rfc3339()),
                    "suggestedAction": suggested_action,
                })
            })
            .collect())
    }

    /// Log a new impact entry. Verdict defaults to `pending`; the caller
    /// hits `set_impact_verdict_outcome` later to record the outcome.
    pub async fn create_impact_verdict(
        &self,
        v: &NewImpactVerdict<'_>,
    ) -> Result<uuid::Uuid, String> {
        // Destructured exhaustively (#161): a field added to the row fails
        // the build here until it is bound below.
        let &NewImpactVerdict { workspace_id, title, note, session_id, memory_id } = v;
        if title.trim().is_empty() {
            return Err("title required".into());
        }
        let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.impact_verdicts (workspace_id, title, note, session_id, memory_id)
             VALUES ($1, $2, $3, $4, $5) RETURNING id",
        )
        .bind(workspace_id)
        .bind(title)
        .bind(note)
        .bind(session_id)
        .bind(memory_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// Assign a terminal verdict (`success` | `mixed` | `failure`) to a
    /// pending impact log entry. Stamps `decided_at = now()`. Errors when
    /// the entry doesn't exist or has already been decided.
    ///
    /// D65/D74 (#569): a verdict linked to a memory drives it — success
    /// reinforces, failure retires (archives), mixed keeps (the read offers
    /// retire instead). An unlinked verdict just records.
    pub async fn set_impact_verdict_outcome(
        &self,
        verdict_id: &uuid::Uuid,
        outcome: &str,
        note: Option<&str>,
    ) -> Result<(), String> {
        if !matches!(outcome, "success" | "mixed" | "failure") {
            return Err(format!("invalid verdict {outcome}"));
        }
        let row: Option<(Option<uuid::Uuid>,)> = sqlx_core::query_as::query_as(
            "SELECT memory_id FROM sensei.impact_verdicts WHERE id = $1",
        )
        .bind(verdict_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let linked = row.and_then(|(m,)| m);
        let result = sqlx_core::query::query(
            "UPDATE sensei.impact_verdicts
                SET verdict = $1::sensei.impact_verdict,
                    note = COALESCE($2, note),
                    decided_at = now()
              WHERE id = $3
                AND verdict = 'pending'",
        )
        .bind(outcome)
        .bind(note)
        .bind(verdict_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        if result.rows_affected() == 0 {
            return Err("verdict not found or already decided".into());
        }
        match (linked, outcome) {
            (Some(mid), "success") => self.reinforce_memory(&mid, super::REINFORCE_AMOUNT).await?,
            (Some(mid), "failure") => self.archive_memory(&mid).await?,
            _ => {}
        }
        Ok(())
    }

    pub async fn get_reasoning_traces_by_workspace(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, Vec<String>, serde_json::Value, serde_json::Value)> = sqlx_core::query_as::query_as(
            "SELECT id, trigger_event, models_used, exchanges, consensus FROM inference.reasoning_traces WHERE workspace_id = $1"
        ).bind(workspace_id).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, trigger, models, exchanges, consensus)| {
            serde_json::json!({ "id": id, "trigger_event": trigger, "models_used": models, "exchanges": exchanges, "consensus": consensus })
        }).collect())
    }

    // ── Folders to Watch ───────────────────────────────────────────────

    /// Upsert a detected pattern at WORKSPACE scope (#82). `folder_id` is
    /// preserved as an optional locus pointer for file/folder-scoped signals
    /// (churn); it is not part of the uniqueness key. Passing the same
    /// (workspace_id, name, is_anti_pattern) with a different folder_id
    /// updates the same row and overwrites the locus — that's the desired
    /// merge behaviour when a single file's pattern shows up across sibling
    /// folders inside the workspace.
    pub async fn upsert_pattern(&self, pattern: &PatternRow<'_>) -> Result<uuid::Uuid, String> {
        let &PatternRow { workspace_id, folder_id, name, is_anti, confidence, instances } = pattern;
        let count = instances.as_array().map(|a| a.len() as i32).unwrap_or(0);
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO inference.detected_patterns(workspace_id, folder_id, name, is_anti_pattern, confidence, instance_count, instances)
             VALUES($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT(workspace_id, name, is_anti_pattern) DO UPDATE SET
               folder_id = COALESCE(EXCLUDED.folder_id, detected_patterns.folder_id),
               confidence = COALESCE(EXCLUDED.confidence, detected_patterns.confidence),
               instance_count = EXCLUDED.instance_count,
               instances = EXCLUDED.instances,
               modified_at = now()
             RETURNING id"
        ).bind(workspace_id).bind(folder_id).bind(name).bind(is_anti).bind(confidence).bind(count).bind(instances)
            .fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Remove a workspace's unreviewed rework rows before a re-derive writes the
    /// current set (#287) — the upsert alone never removes a file that stopped
    /// qualifying, so rows from an earlier, wrong derive lingered. Only
    /// `suggested` rows: one a user promoted stays.
    pub async fn prune_suggested_rework(&self, workspace_id: &uuid::Uuid) -> Result<u64, String> {
        let done = sqlx_core::query::query(
            "DELETE FROM inference.detected_patterns
              WHERE workspace_id = $1
                AND is_anti_pattern
                AND name LIKE 'rework: %'
                AND lifecycle = 'suggested'",
        )
        .bind(workspace_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(done.rows_affected())
    }

    /// Auto-promote consistently-used derived patterns: `suggested`
    /// rows at or over `min_instances` become `rule` (M10, #103). Rows a
    /// user overrode to `gap` are never touched — the fundraiser's
    /// override wins over the threshold. Returns the promoted count.
    pub async fn auto_promote_derived_patterns(
        &self,
        workspace_id: &uuid::Uuid,
        min_instances: i32,
    ) -> Result<u32, String> {
        let updated = sqlx_core::query::query(
            "UPDATE inference.detected_patterns
                SET lifecycle = 'rule'::sensei.pattern_lifecycle, modified_at = now()
              WHERE workspace_id = $1
                AND lifecycle = 'suggested'::sensei.pattern_lifecycle
                AND instance_count >= $2",
        )
        .bind(workspace_id)
        .bind(min_instances)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(updated.rows_affected() as u32)
    }

    /// Record (or replace) a user's architectural-option choice
    /// (M10, sensei-core#112). One row per (workspace, decision_key):
    /// a new choice updates the existing row in place.
    pub async fn record_pattern_choice(
        &self,
        workspace_id: &uuid::Uuid,
        decision_key: &str,
        choice: &str,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "INSERT INTO sensei.pattern_choices (workspace_id, decision_key, choice)
             VALUES ($1, $2, $3)
             ON CONFLICT (workspace_id, decision_key)
             DO UPDATE SET choice = EXCLUDED.choice, chosen_at = now()",
        )
        .bind(workspace_id)
        .bind(decision_key)
        .bind(choice)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Read back a recorded architectural-option choice, if any — the
    /// read-back a new session performs instead of re-asking.
    pub async fn pattern_choice(
        &self,
        workspace_id: &uuid::Uuid,
        decision_key: &str,
    ) -> Result<Option<String>, String> {
        let row: Option<(String,)> = sqlx_core::query_as::query_as(
            "SELECT choice FROM sensei.pattern_choices
              WHERE workspace_id = $1 AND decision_key = $2",
        )
        .bind(workspace_id)
        .bind(decision_key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|(c,)| c))
    }

    pub async fn promote_pattern(&self, id: &uuid::Uuid, lifecycle: &str) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE inference.detected_patterns SET lifecycle = $2::sensei.pattern_lifecycle, modified_at = now() WHERE id = $1"
        ).bind(id).bind(lifecycle)
            .execute(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn list_patterns_by_folder(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, Option<String>, String, bool, Option<f64>, i32, chrono::DateTime<chrono::Utc>)> =
            sqlx_core::query_as::query_as(
                "SELECT id, name, family, lifecycle::text, is_anti_pattern, confidence::float8, instance_count, modified_at
                 FROM inference.detected_patterns WHERE folder_id = $1 ORDER BY instance_count DESC"
            ).bind(folder_id).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;

        Ok(rows
            .into_iter()
            .map(|(id, name, family, lc, anti, conf, count, modified)| {
                serde_json::json!({
                    "id": id, "name": name, "family": family, "lifecycle": lc,
                    "is_anti_pattern": anti, "confidence": conf, "instance_count": count,
                    "modified_at": modified.to_rfc3339(),
                })
            })
            .collect())
    }

    /// Patterns a symbol participates in — FILE-level membership. `detected_patterns`
    /// records file `instances`, not per-symbol members, so we match the symbol's
    /// file: resolve nodes named `symbol` in the workspace's folders, then return the
    /// workspace's patterns whose `instances[].file` is that node's file. The path
    /// is repo-RELATIVE and `instances[].file` is ABSOLUTE, so the match is an
    /// equality-or-path-suffix. `[]` when the symbol's file is in no pattern
    /// (honest-empty, NOT the old always-null mask that read a nonexistent `members`).
    pub async fn patterns_for_symbol(
        &self,
        workspace_id: &uuid::Uuid,
        folder_ids: &[uuid::Uuid],
        symbol: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        if folder_ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<(uuid::Uuid, String, Option<String>, String, bool, Option<f64>, i32)> =
            sqlx_core::query_as::query_as(
                "SELECT DISTINCT p.id, p.name, p.family, p.lifecycle::text, p.is_anti_pattern, p.confidence::float8, p.instance_count
                   FROM inference.detected_patterns p
                  WHERE p.workspace_id = $1
                    AND EXISTS (
                        SELECT 1 FROM sensei.nodes n
                        JOIN sensei.node_paths np ON np.node_id = n.id
                        JOIN jsonb_array_elements(p.instances) e
                          ON (e->>'file' = np.file_path OR e->>'file' LIKE '%/' || np.file_path)
                        WHERE n.folder_id = ANY($2::uuid[]) AND n.name = $3 AND np.file_path <> ''
                    )
                  ORDER BY p.instance_count DESC",
            )
            .bind(workspace_id).bind(folder_ids).bind(symbol)
            .fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(id, name, family, lc, anti, conf, count)| {
                serde_json::json!({
                    "id": id, "name": name, "family": family, "lifecycle": lc,
                    "is_anti_pattern": anti, "confidence": conf, "instance_count": count,
                })
            })
            .collect())
    }

    /// Read a workspace's detected patterns for the L2 generator: `(id, folder_id,
    /// folder_label, name, is_anti_pattern, instance_count, instances_json_text)`.
    /// `instances` is returned as text (parsed by the caller) to avoid a sqlx
    /// json-feature dependency.
    ///
    /// Attribution matches L1 (`derive_signals`): patterns belong to a workspace
    /// via the **folders that have sessions for that workspace** (`sessions.workspace_id`),
    /// not `folders.workspace_id` — the two can diverge, and L1 keys off the
    /// session path, so the generator must read the same set.
    pub async fn get_patterns_for_generation(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<(uuid::Uuid, uuid::Uuid, String, String, bool, i32, String)>, String> {
        let rows: Vec<(uuid::Uuid, uuid::Uuid, String, String, bool, i32, String)> =
            sqlx_core::query_as::query_as(
                "SELECT dp.id, dp.folder_id, COALESCE(f.name, ''), dp.name, dp.is_anti_pattern, dp.instance_count, dp.instances::text
                   FROM inference.detected_patterns dp
                   JOIN sensei.folders f ON f.id = dp.folder_id
                  WHERE dp.folder_id IN (
                          SELECT DISTINCT folder_id FROM activity.sessions
                           WHERE workspace_id = $1 AND folder_id IS NOT NULL
                        )
                  ORDER BY dp.instance_count DESC, dp.id"
            ).bind(workspace_id).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows)
    }

    // ── Corrections aggregation (#65 step 5) ─────────────────────────────────

    /// All captured user prompts across every workspace, each with its intent label
    /// (#447). Ordered by ts so the handler's clustering seeds on the earliest
    /// member. The handler filters to corrections.
    pub async fn get_all_user_prompts(&self) -> Result<Vec<UserPromptRow>, String> {
        #[allow(clippy::type_complexity)]
        let rows: Vec<(uuid::Uuid, String, i64, String, Option<String>, Option<String>, Option<bool>)> =
            sqlx_core::query_as::query_as(
            "SELECT s.workspace_id, ae.session_id, ae.ts, ae.payload->>'prompt', l.intent, l.source, l.answers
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
              WHERE ae.event_type = 'UserPromptSubmit'
                AND ae.payload->>'prompt' IS NOT NULL
                AND s.workspace_id IS NOT NULL
              ORDER BY ae.ts",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(workspace_id, session_id, ts, text, intent, source, answers_reply)| {
                UserPromptRow {
                    workspace_id,
                    session_id,
                    ts,
                    prompt: LabelledPrompt {
                        text,
                        intent: transcript::stored_intent(intent.as_deref(), source.as_deref()),
                        answers_reply,
                    },
                }
            })
            .collect())
    }

    /// Upsert one aggregated correction, keyed by its stable `signature` (so `id`
    /// stays constant across re-derivations).
    pub async fn upsert_correction(
        &self,
        row: &sensei_model::corrections::CorrectionRow,
    ) -> Result<uuid::Uuid, String> {
        let r: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO inference.corrections
                (signature, text, suggestion, count, workspace_ids, last_seen, memory_id, instances, modified_at)
             VALUES($1, $2, $3, $4, $5, $6, $7, $8, now())
             ON CONFLICT(signature) DO UPDATE SET
               text = EXCLUDED.text,
               suggestion = EXCLUDED.suggestion,
               count = EXCLUDED.count,
               workspace_ids = EXCLUDED.workspace_ids,
               last_seen = EXCLUDED.last_seen,
               memory_id = EXCLUDED.memory_id,
               instances = EXCLUDED.instances,
               modified_at = now()
             RETURNING id",
        )
        .bind(&row.signature)
        .bind(&row.text)
        .bind(&row.suggestion)
        .bind(row.count)
        .bind(&row.workspace_ids)
        .bind(row.last_seen)
        .bind(row.memory_id)
        .bind(&row.instances)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(r.0)
    }

    /// Delete corrections whose signature is not in `keep`. With an empty slice
    /// this clears the table (no corrections currently recur). Returns row count.
    pub async fn delete_corrections_not_in(&self, keep: &[String]) -> Result<u64, String> {
        let res =
            sqlx_core::query::query("DELETE FROM inference.corrections WHERE signature <> ALL($1)")
                .bind(keep)
                .execute(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// Global corrections list (camelCase, workspaces resolved to {id, name}).
    pub async fn list_corrections(&self) -> Result<serde_json::Value, String> {
        self.query_corrections(None).await
    }

    /// Corrections touching a specific workspace.
    pub async fn list_corrections_for_workspace(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<serde_json::Value, String> {
        self.query_corrections(Some(workspace_id)).await
    }

    pub async fn get_pending_recommendations(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, String, String, Option<String>, serde_json::Value)> =
            sqlx_core::query_as::query_as(
                "SELECT id, urgency::text, title, why, impact, evidence
             FROM inference.recommendations
             WHERE workspace_id = $1 AND status = 'pending'
             ORDER BY CASE urgency WHEN 'high' THEN 0 WHEN 'medium' THEN 1 ELSE 2 END, id
             LIMIT 10",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(id, urgency, title, why, impact, evidence)| {
                serde_json::json!({ "id": id, "urgency": urgency, "title": title,
                                "why": why, "impact": impact, "evidence": evidence })
            })
            .collect())
    }

    /// Highest-priority pending recommendations across all workspaces — powers the
    /// Observatory · Today hero + insight strip. Mirrors
    /// [`Self::get_pending_recommendations`] without the workspace filter.
    pub async fn get_pending_recommendations_global(
        &self,
        limit: i64,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, String, String, Option<String>, serde_json::Value)> =
            sqlx_core::query_as::query_as(
                "SELECT id, urgency::text, title, why, impact, evidence
             FROM inference.recommendations
             WHERE status = 'pending'
             ORDER BY CASE urgency WHEN 'high' THEN 0 WHEN 'medium' THEN 1 ELSE 2 END, id
             LIMIT $1",
            )
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(id, urgency, title, why, impact, evidence)| {
                serde_json::json!({ "id": id, "urgency": urgency, "title": title,
                                "why": why, "impact": impact, "evidence": evidence })
            })
            .collect())
    }

    // ── Insights (Learnings Triage) aggregator sources (#Slot 5) ──────────
    // Each carries `workspace_id` so the UI can call the per-workspace
    // accept/reject action; `workspace` is None for the cross-workspace view.

    /// Pending recommendations + their workspace name, ordered high→low urgency.
    /// Capped: the triage screen shows the highest-urgency first (Now/Soon are
    /// complete; low-urgency Settled recs beyond the cap fall off the shelf).
    pub async fn get_insights_recommendations(
        &self,
        workspace: Option<&uuid::Uuid>,
    ) -> Result<Vec<serde_json::Value>, String> {
        #[allow(clippy::type_complexity)]
        let rows: Vec<(uuid::Uuid, String, String, String, Option<String>, serde_json::Value, Option<uuid::Uuid>, Option<String>)> =
            sqlx_core::query_as::query_as(
                "SELECT r.id, r.urgency::text, r.title, r.why, r.impact, r.evidence, r.workspace_id, p.name
                 FROM inference.recommendations r
                 LEFT JOIN sensei.workspaces p ON p.id = r.workspace_id
                 WHERE r.status = 'pending' AND ($1::uuid IS NULL OR r.workspace_id = $1)
                 ORDER BY CASE r.urgency WHEN 'high' THEN 0 WHEN 'medium' THEN 1 ELSE 2 END, r.id
                 LIMIT 200"
            ).bind(workspace).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        // No silent caps: the Insights board shows the top-200 pending recs by
        // urgency; if the cap is hit, lower-urgency recs are not surfaced. Log it
        // so the truncation is observable (a "showing N of M" UI hint is a follow-up).
        if rows.len() >= 200 {
            tracing::warn!(
                returned = rows.len(),
                "get_insights_recommendations hit the 200-row cap — lower-urgency pending recs are not surfaced on the triage board"
            );
        }
        Ok(rows
            .into_iter()
            .map(|(id, urgency, title, why, impact, evidence, workspace_id, name)| {
                serde_json::json!({ "id": id, "urgency": urgency, "title": title, "why": why,
                                "impact": impact, "evidence": evidence,
                                "workspace_id": workspace_id, "name": name })
            })
            .collect())
    }

    /// Memories eligible for the triage screen: proposed, in-force, or violated
    /// (non-archived). Column assignment happens in `crate::insights`.
    pub async fn get_insights_memories(
        &self,
        workspace: Option<&uuid::Uuid>,
    ) -> Result<Vec<serde_json::Value>, String> {
        #[allow(clippy::type_complexity)]
        let rows: Vec<(uuid::Uuid, String, String, Option<String>, i32, Option<f64>, String, Option<uuid::Uuid>)> =
            sqlx_core::query_as::query_as(
                "SELECT id, status::text, title, content, violated_count, strength::float8, scope::text, workspace_id
                 FROM sensei.memories
                 WHERE ($1::uuid IS NULL OR workspace_id = $1)
                   AND ( status IN ('proposed','active','reinforced','battle_tested')
                         OR (violated_count > 0 AND status != 'archived') )
                 ORDER BY strength DESC NULLS LAST
                 LIMIT 100"
            ).bind(workspace).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(id, status, title, content, violated_count, strength, scope, workspace_id)| {
                serde_json::json!({ "id": id, "status": status, "title": title, "content": content,
                                "violated_count": violated_count, "strength": strength,
                                "scope": scope, "workspace_id": workspace_id })
            })
            .collect())
    }

    /// Suggested + rule patterns for the triage screen (anti-patterns excluded).
    pub async fn get_insights_patterns(
        &self,
        workspace: Option<&uuid::Uuid>,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, Option<String>, String, i32, Option<uuid::Uuid>)> =
            sqlx_core::query_as::query_as(
                "SELECT dp.id, dp.name, dp.family, dp.lifecycle::text, dp.instance_count,
                        sensei.sole_workspace_of(f.id)
                 FROM inference.detected_patterns dp
                 JOIN sensei.folders f ON f.id = dp.folder_id
                 WHERE dp.lifecycle IN ('suggested','rule') AND NOT dp.is_anti_pattern
                   AND ($1::uuid IS NULL
                        OR EXISTS (SELECT 1 FROM sensei.folder_workspaces fp
                                    WHERE fp.folder_id = f.id AND fp.workspace_id = $1))
                 ORDER BY dp.instance_count DESC
                 LIMIT 100",
            )
            .bind(workspace)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, name, family, lifecycle, instance_count, workspace_id)| {
            serde_json::json!({ "id": id, "name": name, "family": family, "lifecycle": lifecycle,
                                "instance_count": instance_count, "workspace_id": workspace_id })
        }).collect())
    }

    /// Top recurring corrections by count → the Now column. `workspace` scopes via
    /// the `workspace_ids` array membership.
    pub async fn get_insights_corrections(
        &self,
        workspace: Option<&uuid::Uuid>,
        limit: i64,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, Option<String>, i32)> = sqlx_core::query_as::query_as(
            "SELECT id, text, suggestion, count
             FROM inference.corrections
             WHERE ($1::uuid IS NULL OR $1 = ANY(workspace_ids))
             ORDER BY count DESC LIMIT $2",
        )
        .bind(workspace)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, text, suggestion, count)| {
            serde_json::json!({ "id": id, "text": text, "suggestion": suggestion, "count": count })
        }).collect())
    }

    pub async fn get_adopted_teachings(
        &self,
        workspace_id: &uuid::Uuid,
        limit: i64,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, Option<String>, i32, chrono::DateTime<chrono::Utc>)> =
            sqlx_core::query_as::query_as(
                "SELECT dp.id, dp.name, dp.family, dp.instance_count, dp.modified_at
             FROM inference.detected_patterns dp
             JOIN sensei.folders f ON f.id = dp.folder_id
             WHERE EXISTS (SELECT 1 FROM sensei.folder_workspaces fp
                            WHERE fp.folder_id = f.id AND fp.workspace_id = $1)
               AND dp.lifecycle = 'rule' AND NOT dp.is_anti_pattern
             ORDER BY dp.modified_at DESC LIMIT $2",
            )
            .bind(workspace_id)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(id, name, family, count, modified)| {
                serde_json::json!({ "id": id, "name": name, "family": family,
                                "instance_count": count, "modified_at": modified.to_rfc3339() })
            })
            .collect())
    }

    // ── Sessions (activity) ────────────────────────────────────────────

    /// True if a pending recommendation already proposes `model` for this workspace
    /// (the model-insight generator's idempotency guard).
    pub async fn model_recommendation_exists(
        &self,
        workspace_id: &uuid::Uuid,
        model: &str,
    ) -> Result<bool, String> {
        let row: (bool,) = sqlx_core::query_as::query_as(
            "SELECT EXISTS(
               SELECT 1 FROM inference.recommendations
                WHERE workspace_id = $1 AND status = 'pending'
                  AND based_on->>'recommended_model' = $2
             )",
        )
        .bind(workspace_id)
        .bind(model)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Top pending recommendation for a workspace — highest urgency, then id —
    /// including `default_acp` for the Overview hero's "send to {acp}" action.
    /// `None` when the workspace has no pending recommendation.
    pub async fn get_top_recommendation(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Option<serde_json::Value>, String> {
        let row: Option<(uuid::Uuid, String, String, serde_json::Value, Option<String>)> =
            sqlx_core::query_as::query_as(
                "SELECT id, title, why, evidence, default_acp
             FROM inference.recommendations
             WHERE workspace_id = $1 AND status = 'pending'
             ORDER BY CASE urgency WHEN 'high' THEN 0 WHEN 'medium' THEN 1 ELSE 2 END, id
             LIMIT 1",
            )
            .bind(workspace_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "get_top_recommendation failed");
                e.to_string()
            })?;
        Ok(row.map(|(id, title, why, evidence, default_acp)| serde_json::json!({
            "id": id, "title": title, "why": why, "evidence": evidence, "defaultAcp": default_acp,
        })))
    }

    pub async fn get_workspace_patterns(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<serde_json::Value, String> {
        // Workspace baseline FTR — average First-Try-Right across the workspace's
        // FTR-scored sessions. `ftrDelta` per pattern is its folder's FTR minus this.
        let workspace_ftr_row: (Option<f64>,) = sqlx_core::query_as::query_as(
            "SELECT avg(CASE WHEN ftr THEN 1.0 ELSE 0.0 END)::float8
             FROM activity.sessions WHERE workspace_id = $1 AND ftr IS NOT NULL",
        )
        .bind(workspace_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let workspace_ftr: Option<f64> = workspace_ftr_row.0;

        // Each pattern + its folder's average FTR (locus signal).
        // confidence is nullable (correction-prone / rule-candidate patterns set
        // no confidence) — decode as Option to avoid a NULL→f64 decode failure.
        // description / example / enforcement are exposed here (previously
        // dropped) so the Patterns screen can render the guidance the analyzer
        // captured with each pattern (T3 Slice 2.1).
        #[allow(clippy::type_complexity)]
        let rows: Vec<(
            uuid::Uuid,     // id
            String,         // name
            Option<String>, // family
            bool,           // is_anti_pattern
            String,         // lifecycle
            Option<f64>,    // confidence
            i32,            // instance_count
            Option<f64>,    // folder_ftr
            Option<String>, // description
            Option<String>, // example
            Option<String>, // enforcement
            Option<i64>,    // rework: the busiest session's re-edits
        )> = sqlx_core::query_as::query_as(
            "SELECT pp.id, pp.name, pp.family, pp.is_anti_pattern, pp.lifecycle::text,
                        pp.confidence::float8, pp.instance_count,
                        (SELECT avg(CASE WHEN s.ftr THEN 1.0 ELSE 0.0 END)::float8
                           FROM activity.sessions s
                          WHERE s.folder_id = pp.folder_id AND s.ftr IS NOT NULL
                            AND s.outcome <> 'empty'::sensei.session_outcome) AS folder_ftr,
                        pp.description, pp.example, pp.enforcement,
                        (pp.instances->0->>'max_session_edits')::int8
                 FROM sensei.workspace_patterns pp WHERE pp.workspace_id = $1
                 ORDER BY pp.is_anti_pattern, pp.name",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        let (followed, anti): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| !r.3);
        let map_row = |(
            id,
            name,
            family,
            is_anti,
            lifecycle,
            confidence,
            count,
            folder_ftr,
            description,
            example,
            enforcement,
            _peak_edits,
        ): (
            uuid::Uuid,
            String,
            Option<String>,
            bool,
            String,
            Option<f64>,
            i32,
            Option<f64>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
        )| {
            let kind = sensei_model::pattern_effectiveness::pattern_kind(is_anti, &lifecycle);
            let ftr_delta =
                sensei_model::pattern_effectiveness::ftr_delta(folder_ftr, workspace_ftr);
            serde_json::json!({
                "id":            id,
                "name":          name,
                "family":        family,
                "isAntiPattern": is_anti,
                "lifecycle":     lifecycle,
                "confidence":    confidence,
                "instanceCount": count,
                "kind":          kind,
                "ftrDelta":      ftr_delta,
                "description":   description,
                "example":       example,
                "enforcement":   enforcement,
            })
        };
        // Unreviewed rework rows fold into one "rework hotspots" anti-pattern
        // (#287) — one row per file flooded the view. A promoted one reads as
        // itself: the user reviewed that file.
        let (rework, anti): (Vec<_>, Vec<_>) = anti.into_iter().partition(|r| {
            r.4 == "suggested" && sensei_model::rework_hotspots::rework_file(&r.1).is_some()
        });
        let files: Vec<sensei_model::rework_hotspots::Hotspot> = rework
            .iter()
            .filter_map(|r| {
                sensei_model::rework_hotspots::rework_file(&r.1).map(|f| {
                    sensei_model::rework_hotspots::Hotspot {
                        file: f.to_string(),
                        confidence: r.5,
                        peak_edits: r.11,
                    }
                })
            })
            .collect();
        let mut anti_patterns: Vec<serde_json::Value> = anti.into_iter().map(map_row).collect();
        anti_patterns.extend(sensei_model::rework_hotspots::hotspots(&files));
        Ok(serde_json::json!({
            "followed": followed.into_iter().map(map_row).collect::<Vec<_>>(),
            "antiPatterns": anti_patterns,
        }))
    }

    /// A workspace's recommendations, ranked. With `status = "pending"` a snoozed
    /// rec is left out until its `snoozed_until` passes; every other read keeps
    /// it. Each row carries `file`: the absolute path of the file its source
    /// pattern is about (a rework hotspot) when that file is still on disk, or
    /// null — see [`rework_file_path`].
    pub async fn get_workspace_recommendations(
        &self,
        workspace_id: &uuid::Uuid,
        status: Option<&str>,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(
            uuid::Uuid,
            String,
            String,
            String,
            Option<String>,
            String,
            Option<String>,
            Option<f64>,
            Option<f64>,
            Option<chrono::DateTime<chrono::Utc>>,
            Option<chrono::DateTime<chrono::Utc>>,
            Option<f64>,
            bool,
            String,
            Option<String>,
            Option<String>,
        )> = sqlx_core::query_as::query_as(
            // `action_type` powers the Upgrades screen's installable filter; it is
            // `not null` on the table and mirrors the impact serializer's `actionType`.
            // The source pattern is `based_on.patterns[0]`, cast only when it is a
            // uuid (a malformed provenance is no pattern, never a failed read).
            "SELECT r.id, r.title, r.urgency::text, r.status::text, r.verdict::text, r.why, r.impact,
                        r.baseline_ftr::float8, r.current_ftr::float8, r.acted_at, r.measured_at,
                        r.score::float8, r.focal, r.action_type, dp.name, f.abs_path
                 FROM inference.recommendations r
                 LEFT JOIN inference.detected_patterns dp
                        ON dp.id = CASE WHEN r.based_on->'patterns'->>0
                                             ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                                        THEN (r.based_on->'patterns'->>0)::uuid END
                 LEFT JOIN sensei.folders f ON f.id = dp.folder_id
                 WHERE r.workspace_id = $1
                   AND ($2::text IS NULL OR r.status::text = $2)
                   AND ($2::text IS DISTINCT FROM 'pending'
                        OR r.snoozed_until IS NULL OR r.snoozed_until <= now())
                 ORDER BY r.focal DESC, r.score DESC NULLS LAST,
                          CASE r.urgency WHEN 'high' THEN 0 WHEN 'medium' THEN 1 ELSE 2 END, r.id
                 LIMIT 50",
        )
        .bind(workspace_id)
        .bind(status)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        Ok(rows.into_iter().map(|(id, title, urgency, status, verdict, why, impact, baseline, current, acted, measured, score, focal, action_type, pattern, folder)| {
            // Only a file still on disk and still inside the repository: a hotspot
            // whose file was since moved or deleted, or that a symlink carries out
            // of the repository, offers nothing to open.
            let file = pattern.as_deref().and_then(|p| {
                let root = folder.as_deref()?;
                rework_file_path(p, Some(root)).filter(|f| rework_file_on_disk(f, root))
            });
            serde_json::json!({
                "id": id, "title": title, "urgency": urgency, "status": status, "verdict": verdict,
                "why": why, "impact": impact, "actionType": action_type,
                "baseline_ftr": baseline, "current_ftr": current,
                "acted_at": acted.map(|t| t.to_rfc3339()), "measured_at": measured.map(|t| t.to_rfc3339()),
                "score": score, "focal": focal, "file": file,
            })
        }).collect())
    }

    // ── Index Errors ──────────────────────────────────────────────────
}

/// The absolute path of the file a rework-hotspot pattern is about, from the
/// pattern's name (`rework: <file>`, as the session saw the file) and its folder's
/// absolute path. `None` when the pattern is not a rework hotspot, names no file,
/// has no folder to place it in, climbs out with a `..` segment, or names an
/// absolute path outside the folder (a session can edit `~/.zshrc` or another
/// repository's file; that is not this repository's to offer): a path the action
/// opens is never guessed. Lexical only: the read also confines it on disk,
/// through symlinks (see `rework_file_on_disk`).
fn rework_file_path(pattern_name: &str, folder_abs_path: Option<&str>) -> Option<String> {
    let file =
        sensei_model::rework_hotspots::rework_file(pattern_name).filter(|f| !f.is_empty())?;
    if std::path::Path::new(file).components().any(|c| c == std::path::Component::ParentDir) {
        return None;
    }
    let root = folder_abs_path?.trim_end_matches('/');
    if std::path::Path::new(file).is_absolute() {
        // Components, not a string prefix: `/rx/a.rs` is not inside `/r`.
        return std::path::Path::new(file)
            .starts_with(if root.is_empty() { "/" } else { root })
            .then(|| file.to_string());
    }
    Some(format!("{root}/{file}"))
}

/// Whether `file` is a file on disk inside `root` once symlinks are followed.
/// Both sides are canonicalised: a symlink inside the repository can point out
/// of it, and on macOS a temp or home path can itself sit behind one (`/var` →
/// `/private/var`). A path that cannot be resolved is not offered.
fn rework_file_on_disk(file: &str, root: &str) -> bool {
    let (Ok(file), Ok(root)) = (std::fs::canonicalize(file), std::fs::canonicalize(root)) else {
        return false;
    };
    file.is_file() && file.starts_with(root)
}

#[cfg(test)]
mod rework_file_path_tests {
    use super::rework_file_path;

    #[test]
    fn resolves_relative_against_the_folder_and_keeps_absolute_inside_it() {
        assert_eq!(
            rework_file_path("rework: src/a.rs", Some("/r/")).as_deref(),
            Some("/r/src/a.rs")
        );
        // An absolute path is kept only inside its folder (actionitems-lows LOW-1).
        assert_eq!(rework_file_path("rework: /r/b.rs", Some("/r")).as_deref(), Some("/r/b.rs"));
        assert_eq!(rework_file_path("rework: /x/b.rs", None), None);
    }

    #[test]
    fn never_guesses() {
        assert_eq!(rework_file_path("correction-prone", Some("/r")), None);
        assert_eq!(rework_file_path("rework: ", Some("/r")), None);
        assert_eq!(rework_file_path("rework: src/a.rs", None), None);
        assert_eq!(rework_file_path("rework: ../../etc/passwd", Some("/r")), None);
        assert_eq!(rework_file_path("rework: /r/../etc/passwd", Some("/r")), None);
    }

    /// ActionItems review r1 LOW-1: a session can edit a file outside its
    /// repository (`~/.zshrc`, another repository); that path is not this
    /// repository's to offer. An absolute path counts only under the folder.
    #[test]
    fn an_absolute_path_is_offered_only_inside_its_folder() {
        assert_eq!(
            rework_file_path("rework: /r/src/a.rs", Some("/r")).as_deref(),
            Some("/r/src/a.rs")
        );
        assert_eq!(
            rework_file_path("rework: /r/src/a.rs", Some("/r/")).as_deref(),
            Some("/r/src/a.rs")
        );
        assert_eq!(rework_file_path("rework: /etc/hosts", Some("/r")), None);
        assert_eq!(
            rework_file_path("rework: /rx/a.rs", Some("/r")),
            None,
            "a sibling, not a child"
        );
        assert_eq!(rework_file_path("rework: /x/b.rs", None), None, "no folder to confine it to");
        assert_eq!(
            rework_file_path("rework: /r/../etc/passwd", Some("/r")),
            None,
            "`..` climbs out of the folder"
        );
    }
}
