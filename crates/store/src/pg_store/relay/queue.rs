use super::*;

const TELEMETRY_KEYS: &[&str] = &[
    "family",
    "version",
    "model",
    "tokens_in",
    "tokens_out",
    "tokens_cache",
    "started_at",
    "ended_at",
    "context_tokens",
    "compactions",
    "peak_memory_mb",
    "subagents",
    "working_secs",
    "waiting_secs",
];

/// Shape stored props for the task history: the `RelayActionProps` interface
/// per kind, required-nullable keys filled (absent = null, never missing).
/// Unknown kinds pass through untouched (forward-compat for new kinds).
fn history_props(kind: &str, props: &serde_json::Value) -> serde_json::Value {
    let null = serde_json::Value::Null;
    let get = |key: &str| props.get(key).cloned().unwrap_or(null.clone());
    let arr = |key: &str| props.get(key).and_then(|v| v.as_array()).cloned().unwrap_or_default();
    match kind {
        "assigned" => serde_json::json!({
            "docs": arr("docs"),
            "owned_paths": arr("owned_paths"),
            "acceptance": arr("acceptance"),
        }),
        "brief_updated" => serde_json::json!({ "docs": arr("docs") }),
        "started" | "delivered" | "read" => serde_json::json!({}),
        "reported" => {
            let mut out = props.as_object().cloned().unwrap_or_default();
            out.insert(
                "files".into(),
                arr("files")
                    .iter()
                    .map(|f| {
                        serde_json::json!({
                            "path": f.get("path"),
                            "added": f.get("added"),
                            "removed": f.get("removed"),
                            // Fail closed: an unmarked file reads as outside.
                            "outside_owned": f.get("outside_owned").and_then(|v| v.as_bool()).unwrap_or(true),
                        })
                    })
                    .collect(),
            );
            out.insert(
                "gates".into(),
                arr("gates")
                    .iter()
                    .map(|g| {
                        serde_json::json!({
                            "cmd": g.get("cmd"),
                            "exit": g.get("exit"),
                            "counts": g.get("counts").cloned().unwrap_or(null.clone()),
                        })
                    })
                    .collect(),
            );
            serde_json::Value::Object(out)
        }
        "reviewed" => {
            let mut out = props.as_object().cloned().unwrap_or_default();
            out.insert(
                "findings".into(),
                arr("findings")
                    .iter()
                    .map(|f| {
                        serde_json::json!({
                            "severity": f.get("severity"),
                            "class": f.get("class"),
                            "text": f.get("text"),
                            "file": f.get("file").cloned().unwrap_or(null.clone()),
                            "line": f.get("line").cloned().unwrap_or(null.clone()),
                        })
                    })
                    .collect(),
            );
            serde_json::Value::Object(out)
        }
        "asked" => {
            serde_json::json!({
                "context": get("context"),
                "options": decision_options_json(props),
                "recommended": get("recommended"),
                "response": get("response"),
                "blocks": arr("blocks"),
                "asked_of": get("asked_of"),
            })
        }
        "answered" => serde_json::json!({
            "option": get("option"),
            "values": get("values"),
            "surface": get("surface"),
        }),
        "message" => {
            let mut out = serde_json::json!({ "to": get("to"), "surface": get("surface") });
            // A nudge shows as one in the history ("Nudge · to … · from you").
            for key in ["nudge", "reason", "waiting_min"] {
                if let Some(v) = props.get(key) {
                    out[key] = v.clone();
                }
            }
            out
        }
        "merged" => {
            let gates = arr("gates")
                .iter()
                .map(|g| {
                    serde_json::json!({
                        "cmd": g.get("cmd"),
                        "exit": g.get("exit"),
                        "counts": g.get("counts").cloned().unwrap_or(null.clone()),
                    })
                })
                .collect::<Vec<_>>();
            serde_json::json!({ "commits": arr("commits"), "into": get("into"), "gates": gates })
        }
        "interrupted" | "compacted" => props.clone(),
        "reoffered" => {
            let mut out = props.as_object().cloned().unwrap_or_default();
            out.entry("to_lane".to_owned()).or_insert(null.clone());
            serde_json::Value::Object(out)
        }
        // F1: the handover names both lanes plus the state left (the
        // screen reads uuids as codes via the crew's lanes).
        "handed_over" => serde_json::json!({
            "from_lane": get("from_lane"),
            "from_state": get("from_state"),
            "to_lane": get("to_lane"),
        }),
        _ => props.clone(),
    }
}

/// Canonical phase order for the header's rounds.
fn phase_rank(phase: &str) -> usize {
    match phase {
        "analysis" => 0,
        "tests" => 1,
        "impl" => 2,
        "docs" => 3,
        "mockup" => 4,
        _ => 5,
    }
}

impl PgStore {
    /// The crew's claim queue (2.9): `relay.task_queue` for `crew_id`,
    /// floating reviews first, then the ready pool oldest first. A read
    /// never claims.
    // Wide rows are inherent to the read: one round trip, destructured at
    // the use site.
    #[allow(clippy::type_complexity)]
    pub async fn relay_lane_queue(
        &self,
        user_id: Uuid,
        crew_id: Uuid,
    ) -> Result<Vec<RelayQueueEntry>, RelayError> {
        let rows: Vec<(
            Uuid,
            Option<Uuid>,
            String,
            String,
            String,
            i32,
            String,
            Vec<String>,
            Vec<String>,
            Option<Uuid>,
            Option<Uuid>,
            String,
            Vec<Uuid>,
            DateTime<Utc>,
        )> = sqlx_core::query_as::query_as(
            "select task_id, run_id, title, phase::text, state::text, round, repo_key,
                    owned_paths, acceptance, author_lane_id, review_claimed_by,
                    claim_eligibility, unmet_deps, state_changed_at
             from relay.task_queue
             where user_id = $1 and crew_id = $2
             order by (state = 'in_review') desc, state_changed_at, task_id",
        )
        .bind(user_id)
        .bind(crew_id)
        .fetch_all(self.pool())
        .await
        .map_err(db_err)?;
        rows.into_iter()
            .map(
                |(
                    task_id,
                    run_id,
                    title,
                    phase,
                    state,
                    round,
                    repo_key,
                    owned_paths,
                    acceptance,
                    author_lane_id,
                    review_claimed_by,
                    claim_eligibility,
                    unmet_deps,
                    state_changed_at,
                )| {
                    Ok(RelayQueueEntry {
                        task_id,
                        run_id,
                        title,
                        phase: parse_phase(&phase)?,
                        state: parse_state(&state)?,
                        round,
                        repo_key,
                        owned_paths,
                        acceptance,
                        author_lane_id,
                        review_claimed_by,
                        claim_eligibility,
                        unmet_deps,
                        state_changed_at,
                    })
                },
            )
            .collect()
    }

    /// A `tasks/wait` hold opened (F06): one row per lane, `waiting_since`
    /// kept across consecutive empty holds, `last_poll_at` stamped now.
    pub async fn relay_waiter_hold(
        &self,
        user_id: Uuid,
        lane_id: Uuid,
        crew_id: Uuid,
    ) -> Result<(), RelayError> {
        sqlx_core::query::query(
            "insert into relay.lane_waiters (user_id, lane_id, crew_id)
             values ($1, $2, $3)
             on conflict (user_id, lane_id) do update set last_poll_at = current_timestamp",
        )
        .bind(user_id)
        .bind(lane_id)
        .bind(crew_id)
        .execute(self.pool())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    /// The hold ended (answered, timed out, or failed): the row goes.
    /// Idempotent.
    pub async fn relay_waiter_release(
        &self,
        user_id: Uuid,
        lane_id: Uuid,
    ) -> Result<(), RelayError> {
        sqlx_core::query::query(
            "delete from relay.lane_waiters where user_id = $1 and lane_id = $2",
        )
        .bind(user_id)
        .bind(lane_id)
        .execute(self.pool())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    /// `RelayQueue`: manual triage rows (the tracker pull is slice 2) and
    /// the backlog in position order.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    pub async fn relay_queue(
        &self,
        user_id: Uuid,
        filter: RelayReadFilter,
    ) -> Result<serde_json::Value, RelayError> {
        // Items are crew-global: the filter narrows their own columns.
        let triage: Vec<QueueItemCols> = sqlx_core::query_as::query_as(
            "select id, repo_key, workspace_id, kind::text, title, tags, added_by,
                    ticket_provider, ticket_key, null::int as position
             from relay.items
             where user_id = $1 and state = 'triage'
               and ($2::text is null or repo_key = $2)
               and ($3::uuid is null or workspace_id = $3)
             order by added_at, id",
        )
        .bind(user_id)
        .bind(filter.repo_key.as_deref())
        .bind(filter.workspace_id)
        .fetch_all(self.pool())
        .await
        .map_err(db_err)?;
        let triage_json = triage
            .into_iter()
            .map(|cols| queue_item_json(QueueStage::Triage, cols).map(|(_, row)| row))
            .collect::<Result<Vec<_>, _>>()?;
        let backlog: Vec<QueueItemCols> = sqlx_core::query_as::query_as(
            "select id, repo_key, workspace_id, kind::text, title, tags, added_by,
                    ticket_provider, ticket_key, position
             from relay.items
             where user_id = $1 and state = 'backlog'
               and ($2::text is null or repo_key = $2)
               and ($3::uuid is null or workspace_id = $3)
             order by position nulls last, id",
        )
        .bind(user_id)
        .bind(filter.repo_key.as_deref())
        .bind(filter.workspace_id)
        .fetch_all(self.pool())
        .await
        .map_err(db_err)?;
        let backlog_json = backlog
            .into_iter()
            .map(|cols| queue_item_json(QueueStage::Backlog, cols).map(|(_, row)| row))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(serde_json::json!({"triage": triage_json, "backlog": backlog_json}))
    }

    /// `RelayTaskView` for (user, crew, task): anything else is `NotFound`.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    pub async fn relay_task_view(
        &self,
        user_id: Uuid,
        crew_id: Uuid,
        task_id: Uuid,
    ) -> Result<serde_json::Value, RelayError> {
        let names = self.relay_catalogue_names().await?;
        let task: Option<(
            String,
            String,
            String,
            Option<Uuid>,
            String,
            i32,
            Option<Uuid>,
            Option<Uuid>,
            Option<DateTime<Utc>>,
            Option<DateTime<Utc>>,
            DateTime<Utc>,
            serde_json::Value,
            Option<Uuid>,
            Option<Uuid>,
            Vec<Uuid>,
        )> = sqlx_core::query_as::query_as(
            "select title, repo_key, phase::text, workspace_id, state::text, round,
                    item_id, lane_id, assigned_at, completed_at, state_changed_at, steps,
                    review_claimed_by, run_id, deps
             from relay.tasks_all t
             where user_id = $1 and crew_id = $2 and id = $3",
        )
        .bind(user_id)
        .bind(crew_id)
        .bind(task_id)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some((
            title,
            repo_key,
            phase,
            workspace_id,
            state,
            round,
            item_id,
            lane_id,
            assigned_at,
            completed_at,
            state_changed_at,
            steps,
            review_claimed_by,
            run_id,
            deps,
        )) = task
        else {
            return Err(RelayError::NotFound("task not found".into()));
        };
        // The header classes its deps the way the queue does (2.11).
        let unmet = unmet_deps(self.pool(), user_id, &deps).await?;
        let deps_status =
            if unmet.is_empty() { DepsStatus::Satisfied } else { DepsStatus::EarlyClaimGated };
        // The reviewer is the lane holding the review claim (queue
        // cutover); its row is FK-held, so a miss is a real error.
        let reviewer_json = match review_claimed_by {
            Some(reviewer_id) => {
                let code: String = sqlx_core::query_scalar::query_scalar(
                    "select code from relay.lanes_all where user_id = $1 and id = $2",
                )
                .bind(user_id)
                .bind(reviewer_id)
                .fetch_one(self.pool())
                .await
                .map_err(db_err)?;
                serde_json::json!({ "id": reviewer_id.to_string(), "code": code })
            }
            None => serde_json::Value::Null,
        };
        let ticket = match item_id {
            Some(item_id) => {
                let item: Option<(Option<String>, Option<String>)> = sqlx_core::query_as::query_as(
                    "select ticket_provider, ticket_key from relay.items
                         where user_id = $1 and id = $2",
                )
                .bind(user_id)
                .bind(item_id)
                .fetch_optional(self.pool())
                .await
                .map_err(db_err)?;
                match item {
                    Some((Some(provider), Some(key))) => serde_json::json!({
                        "provider": word(parse_provider(&provider)?),
                        "key": key,
                        "url": serde_json::Value::Null,
                    }),
                    _ => serde_json::Value::Null,
                }
            }
            None => serde_json::Value::Null,
        };
        let lane_json = match lane_id {
            Some(lane_id) => {
                let lane: Option<(
                    String,
                    Option<String>,
                    String,
                    Option<String>,
                    Option<String>,
                    Option<String>,
                    Option<DateTime<Utc>>,
                    Option<String>,
                    Option<String>,
                )> = sqlx_core::query_as::query_as(
                    "select code, title, family, version, model, limit_scope::text,
                            limit_resumes_at, limit_note, suggested_name
                     from relay.lanes_all
                     where user_id = $1 and id = $2",
                )
                .bind(user_id)
                .bind(lane_id)
                .fetch_optional(self.pool())
                .await
                .map_err(db_err)?;
                lane.map(
                    |(
                        code,
                        title,
                        family,
                        version,
                        model,
                        limit_scope,
                        limit_resumes_at,
                        limit_note,
                        suggested_name,
                    )| {
                        serde_json::json!({
                            "id": lane_id.to_string(),
                            "code": code,
                            "title": title,
                            "suggested_name": suggested_name,
                            "family_name": names.name(&family),
                            "family": family,
                            "version": version,
                            "model": model,
                            "limit_scope": limit_scope,
                            "limit_resumes_at": limit_resumes_at.map(iso),
                            "limit_note": limit_note,
                        })
                    },
                )
                .unwrap_or(serde_json::Value::Null)
            }
            None => serde_json::Value::Null,
        };
        // Rounds group reported turns by phase (canonical order); a turn
        // without its own phase reads under the task's.
        let mut rounds: Vec<(String, i64)> = sqlx_core::query_as::query_as(
            "select coalesce(a.phase::text, $1), count(*) from relay.actions_all a
             where a.user_id = $2 and a.task_id = $3 and a.kind = 'reported'
             group by coalesce(a.phase::text, $1)",
        )
        .bind(phase.clone())
        .bind(user_id)
        .bind(task_id)
        .fetch_all(self.pool())
        .await
        .map_err(db_err)?;
        rounds.sort_by_key(|r| phase_rank(&r.0));
        // The header's `needs_answer` is the `relay.now` rule: an open
        // person ask on the task or blocking it.
        let needs_answer: bool = sqlx_core::query_scalar::query_scalar(
            "select exists (
               select 1 from relay.actions_all a
               where a.user_id = $1 and a.kind = 'asked' and a.props->>'asked_of' = 'person'
                 and (a.task_id = $2 or a.props->'blocks' @> to_jsonb($3::text))
                 and not exists (
                   select 1 from relay.actions_all an
                   where an.user_id = $1 and an.kind = 'answered' and an.reply_to = a.id))",
        )
        .bind(user_id)
        .bind(task_id)
        .bind(task_id.to_string())
        .fetch_one(self.pool())
        .await
        .map_err(db_err)?;
        // ── run totals, over the task's turns (the screen adds nothing up).
        let reported: Vec<(serde_json::Value, DateTime<Utc>, Option<i32>)> =
            sqlx_core::query_as::query_as(
                "select props, created_at, round from relay.actions_all
                 where user_id = $1 and task_id = $2 and kind = 'reported'
                 order by created_at desc, id desc",
            )
            .bind(user_id)
            .bind(task_id)
            .fetch_all(self.pool())
            .await
            .map_err(db_err)?;
        let reviewed: Vec<(DateTime<Utc>, Option<i32>)> = sqlx_core::query_as::query_as(
            "select created_at, round from relay.actions_all
             where user_id = $1 and task_id = $2 and kind = 'reviewed'",
        )
        .bind(user_id)
        .bind(task_id)
        .fetch_all(self.pool())
        .await
        .map_err(db_err)?;
        let num = |props: &serde_json::Value, key: &str| -> Option<i64> {
            props.get(key).and_then(|v| v.as_i64())
        };
        let sum = |key: &str| -> Option<i64> {
            let mut total = None;
            for (props, _, _) in &reported {
                if let Some(n) = num(props, key) {
                    total = Some(total.unwrap_or(0) + n);
                }
            }
            total
        };
        let reported_turns = reported
            .iter()
            .filter(|(props, _, _)| {
                TELEMETRY_KEYS.iter().any(|k| props.get(k).is_some_and(|v| !v.is_null()))
            })
            .count();
        let mut files_changed = None;
        let mut files_outside_owned = None;
        let mut files_seen = false;
        for (props, _, _) in &reported {
            if let Some(files) = props.get("files").and_then(|v| v.as_array()) {
                files_seen = true;
                for f in files {
                    let added = f.get("added").and_then(|v| v.as_i64()).unwrap_or(0);
                    let removed = f.get("removed").and_then(|v| v.as_i64()).unwrap_or(0);
                    files_changed = Some(files_changed.unwrap_or(0) + added + removed);
                    if f.get("outside_owned").and_then(|v| v.as_bool()).unwrap_or(true) {
                        files_outside_owned = Some(files_outside_owned.unwrap_or(0) + 1);
                    }
                }
            }
        }
        if !files_seen {
            files_changed = None;
            files_outside_owned = None;
        }
        let mut gates_run = None;
        let mut gates_seen = false;
        for (props, _, _) in &reported {
            if let Some(gates) = props.get("gates").and_then(|v| v.as_array()) {
                gates_seen = true;
                gates_run = Some(gates_run.unwrap_or(0) + gates.len() as i64);
            }
        }
        if !gates_seen {
            gates_run = None;
        }
        // Working time prefers the turn's own stamps, else its key.
        let mut working_secs = None;
        for (props, _, _) in &reported {
            let pair = || -> Option<i64> {
                let start = props.get("started_at")?.as_str()?;
                let end = props.get("ended_at")?.as_str()?;
                let start = chrono::DateTime::parse_from_rfc3339(start).ok()?;
                let end = chrono::DateTime::parse_from_rfc3339(end).ok()?;
                Some((end - start).num_seconds().max(0))
            };
            if let Some(secs) = pair().or_else(|| num(props, "working_secs").map(|n| n.max(0))) {
                working_secs = Some(working_secs.unwrap_or(0) + secs);
            }
        }
        // Waiting time is the broker's measurement: per round, the first
        // review minus the first report, where both exist. A lane-reported
        // `waiting_secs` key is stored and shown, never totaled.
        let mut waiting_secs = None;
        let mut rounds_seen = std::collections::HashSet::new();
        for (_, _, round) in &reported {
            rounds_seen.insert(*round);
        }
        for (_, round) in &reviewed {
            rounds_seen.insert(*round);
        }
        for round in rounds_seen {
            let first_report =
                reported.iter().filter(|(_, _, r)| *r == round).map(|(_, at, _)| *at).min();
            let first_review =
                reviewed.iter().filter(|(_, r)| *r == round).map(|(at, _)| *at).min();
            if let (Some(rep), Some(rev)) = (first_report, first_review) {
                let secs = (rev - rep).num_seconds().max(0);
                waiting_secs = Some(waiting_secs.unwrap_or(0) + secs);
            }
        }
        // The run's current branch/commits/model: the newest turn carrying
        // the key wins (a bare turn wipes nothing).
        let mut branch = serde_json::Value::Null;
        let mut commits = serde_json::Value::Null;
        let mut model = serde_json::Value::Null;
        for (props, _, _) in &reported {
            if branch.is_null()
                && let Some(v) = props.get("branch").filter(|v| !v.is_null())
            {
                branch = v.clone();
            }
            if commits.is_null()
                && let Some(v) = props.get("commits").filter(|v| v.is_array())
            {
                commits = v.clone();
            }
            if model.is_null()
                && let Some(v) = props.get("model").filter(|v| !v.is_null())
            {
                model = v.clone();
            }
        }
        let mut subagents = None;
        let mut subagents_seen = false;
        for (props, _, _) in &reported {
            match props.get("subagents") {
                Some(v) if v.is_i64() => {
                    subagents_seen = true;
                    subagents = Some(subagents.unwrap_or(0) + v.as_i64().unwrap_or(0));
                }
                Some(v) if v.is_array() => {
                    subagents_seen = true;
                    subagents = Some(
                        subagents.unwrap_or(0) + v.as_array().map(|a| a.len() as i64).unwrap_or(0),
                    );
                }
                _ => {}
            }
        }
        if !subagents_seen {
            subagents = None;
        }
        let decision: Option<(
            Uuid,
            Option<Uuid>,
            Option<String>,
            serde_json::Value,
            DateTime<Utc>,
        )> = sqlx_core::query_as::query_as(
            "select a.id, a.task_id, a.body_md, a.props, a.created_at from relay.actions_all a
                 where a.user_id = $1 and a.task_id = $2 and a.kind = 'asked'
                   and a.props->>'asked_of' = 'person'
                   and not exists (
                     select 1 from relay.actions_all an
                     where an.user_id = $1 and an.kind = 'answered' and an.reply_to = a.id)
                 order by a.created_at desc, a.id desc limit 1",
        )
        .bind(user_id)
        .bind(task_id)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let decision_json = match decision {
            Some((id, ask_task, body, props, asked_at)) => {
                serde_json::json!({
                    "id": id.to_string(),
                    "crew_id": crew_id.to_string(),
                    "task_id": ask_task.map(|id| id.to_string()),
                    "task_title": title,
                    "question": body,
                    "context": props.get("context"),
                    "options": decision_options_json(&props),
                    "recommended": props.get("recommended"),
                    "response": props.get("response").cloned().unwrap_or(serde_json::Value::Null),
                    "asked_at": iso(asked_at),
                })
            }
            None => serde_json::Value::Null,
        };
        let handoff_row: Option<(Option<String>, serde_json::Value, DateTime<Utc>, Option<Uuid>)> =
            sqlx_core::query_as::query_as(
                "select body_md, props, created_at, lane_id from relay.actions_all
                 where user_id = $1 and task_id = $2 and kind in ('assigned', 'brief_updated')
                 order by created_at desc, id desc limit 1",
            )
            .bind(user_id)
            .bind(task_id)
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?;
        let handoff_json = match handoff_row {
            Some((body, props, at, writer)) => {
                // Who handed it off, and to whom (#425). A handover writes its brief
                // stamped with the lane that took the task, beside a `handed_over` row
                // at the same moment that names both lanes; any other brief was written
                // by the lane that handed it off, to the lane holding the task now.
                let over: Option<serde_json::Value> = sqlx_core::query_scalar::query_scalar(
                    "select props from relay.actions_all
                     where user_id = $1 and task_id = $2 and kind = 'handed_over'
                       and created_at >= $3
                     order by created_at desc, id desc limit 1",
                )
                .bind(user_id)
                .bind(task_id)
                .bind(at)
                .fetch_optional(self.pool())
                .await
                .map_err(db_err)?;
                let lane_ref = |id: Option<Uuid>| {
                    id.map_or(serde_json::Value::Null, |id| id.to_string().into())
                };
                let (by_lane, to_lane) = match over {
                    Some(p) => (
                        p.get("from_lane").cloned().unwrap_or(serde_json::Value::Null),
                        p.get("to_lane").cloned().unwrap_or(serde_json::Value::Null),
                    ),
                    None => (lane_ref(writer), lane_ref(lane_id)),
                };
                serde_json::json!({
                    "body_md": body.unwrap_or_default(),
                    "docs": props.get("docs").and_then(|v| v.as_array()).cloned().unwrap_or_default(),
                    "at": iso(at),
                    "by_lane": by_lane,
                    "to_lane": to_lane,
                })
            }
            None => serde_json::Value::Null,
        };
        let history: Vec<(
            Uuid,
            Option<String>,
            String,
            Option<i32>,
            Option<String>,
            Option<String>,
            Option<Uuid>,
            DateTime<Utc>,
            serde_json::Value,
        )> = sqlx_core::query_as::query_as(
            "select action_id, lane_code, kind::text, round, phase::text, body_md,
                    reply_to, created_at, props
             from relay.task_history where user_id = $1 and task_id = $2
             order by created_at desc, action_id desc",
        )
        .bind(user_id)
        .bind(task_id)
        .fetch_all(self.pool())
        .await
        .map_err(db_err)?;
        let history_json: Vec<serde_json::Value> = history
            .iter()
            .map(|(id, lane_code, kind, round, phase, body, reply_to, created_at, props)| {
                serde_json::json!({
                    "id": id.to_string(),
                    "lane_code": lane_code,
                    "kind": kind,
                    "round": round,
                    "phase": phase,
                    "body_md": body,
                    "reply_to": reply_to.map(|id| id.to_string()),
                    "created_at": iso(*created_at),
                    "props": history_props(kind, props),
                })
            })
            .collect();
        let mut lane_refs: Vec<(Uuid, String, Option<String>, Option<String>)> =
            sqlx_core::query_as::query_as(
                "select id, code, title, suggested_name from relay.lanes_all
             where user_id = $1 and crew_id = $2",
            )
            .bind(user_id)
            .bind(crew_id)
            .fetch_all(self.pool())
            .await
            .map_err(db_err)?;
        lane_refs.sort_by(|a, b| code_rank(&a.1).cmp(&code_rank(&b.1)));
        Ok(serde_json::json!({
            "task": {
                "id": task_id.to_string(),
                "crew_id": crew_id.to_string(),
                "title": title,
                "repo_key": repo_key,
                "workspace_id": workspace_id.map(|id| id.to_string()),
                "phase": phase,
                "state": state,
                "round": round,
                "ticket": ticket,
                "lane": lane_json,
                "reviewer": reviewer_json,
                "run_id": run_id.map(|id| id.to_string()),
                "deps_status": word(deps_status),
                "unmet_deps": unmet.iter().map(|id| id.to_string()).collect::<Vec<_>>(),
                "assigned_at": assigned_at.map(iso),
                "completed_at": completed_at.map(iso),
                // F8: the timeline stamps its derived terminal row from
                // this (a cancel writes no action).
                "state_changed_at": iso(state_changed_at),
                "rounds": rounds
                    .iter()
                    .map(|(phase, count)| serde_json::json!({"phase": phase, "count": count}))
                    .collect::<Vec<_>>(),
                "needs_answer": needs_answer,
            },
            "run": {
                "repository": repo_key,
                "branch": branch,
                "commits": commits,
                "model": model,
                "tokens_in": sum("tokens_in"),
                "tokens_out": sum("tokens_out"),
                "tokens_cache": sum("tokens_cache"),
                "context_tokens": sum("context_tokens"),
                "compactions": sum("compactions"),
                "peak_memory_mb": sum("peak_memory_mb"),
                "subagents": subagents,
                "working_secs": working_secs,
                "waiting_secs": waiting_secs,
                "files_changed": files_changed,
                "files_outside_owned": files_outside_owned,
                "gates_run": gates_run,
                "reported_turns": reported_turns,
                "turns": reported.len(),
            },
            "decision": decision_json,
            "handoff": handoff_json,
            "history": history_json,
            // F8: the flat checklist, stored insertion order, served as-is.
            "steps": steps,
            "lanes": lane_refs
                .iter()
                .map(|(id, code, title, suggested_name)| serde_json::json!({
                    "id": id.to_string(),
                    "code": code,
                    "title": title,
                    "suggested_name": suggested_name,
                }))
                .collect::<Vec<_>>(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pg_store::relay::test_support::{
        ActionFx, form_response, fx_action, fx_crew, fx_floating_review, fx_item, fx_run,
        fx_second_crew, fx_task, fx_two_crews, no_filter, task_state, u1, u2, v7,
    };
    use serde_json::json;

    #[test]
    fn history_carries_response_and_values() {
        let asked = history_props(
            "asked",
            &json!({"response": form_response(), "blocks": [], "asked_of": "person"}),
        );
        assert_eq!(asked["response"], form_response());
        assert_eq!(asked["options"], json!([]));
        let options = history_props(
            "asked",
            &json!({"options": [{"id": "db", "label": "Db"}], "blocks": [], "asked_of": "person"}),
        );
        assert_eq!(options.get("response"), Some(&serde_json::Value::Null));
        let answered =
            history_props("answered", &json!({"values": {"path": "src/"}, "surface": "desktop"}));
        assert_eq!(
            answered,
            json!({"option": null, "values": {"path": "src/"}, "surface": "desktop"})
        );
        let picked = history_props("answered", &json!({"option": "db", "surface": "desktop"}));
        assert_eq!(picked, json!({"option": "db", "values": null, "surface": "desktop"}));
    }

    // ── queue cutover (2.9): the lane queue read, waiters, run activation ──

    #[tokio::test]
    async fn lane_queue_reads_the_task_queue_view_for_the_crew() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let (c2, _) = fx_second_crew(&pg).await;
        let (ready, early, floating, elsewhere) = (v7(0xd4), v7(0xd5), v7(0xd6), v7(0xd7));
        fx_task(&pg, u1(), ready, c1, None, "ready", "tests", 1).await;
        fx_task(&pg, u1(), early, c1, None, "ready", "impl", 1).await;
        sqlx_core::query::query("update relay.tasks set deps = $1 where id = $2")
            .bind(vec![ready])
            .bind(early)
            .execute(pg.pool())
            .await
            .unwrap();
        fx_floating_review(&pg, c1, a2, floating).await;
        fx_task(&pg, u1(), elsewhere, c2, None, "ready", "tests", 1).await;
        let queue = pg.relay_lane_queue(u1(), c1).await.unwrap();
        let ids: Vec<Uuid> = queue.iter().map(|q| q.task_id).collect();
        assert_eq!(ids.len(), 3, "{ids:?}");
        assert_eq!(ids[0], floating, "reviews first");
        assert!(ids.contains(&ready) && ids.contains(&early));
        let by = |id: Uuid| queue.iter().find(|q| q.task_id == id).unwrap();
        assert_eq!(by(floating).claim_eligibility, "review_floating");
        assert_eq!(by(floating).author_lane_id, Some(a2));
        assert_eq!(by(floating).state, RelayTaskState::InReview);
        assert_eq!(by(ready).claim_eligibility, "ready_unblocked");
        assert!(by(ready).unmet_deps.is_empty());
        assert_eq!(by(early).claim_eligibility, "ready_claim_early");
        assert_eq!(by(early).unmet_deps, vec![ready]);
        assert_eq!(by(early).phase, RelayTaskPhase::Impl);
        assert_eq!(by(ready).repo_key, "github.com/o/r");
        // The read claimed nothing.
        assert_eq!(task_state(&pg, ready).await, "ready");
        assert!(
            pg.relay_lane_queue(u1(), c2).await.unwrap().iter().all(|q| q.task_id == elsewhere)
        );
    }

    #[tokio::test]
    async fn waiter_hold_upserts_and_release_deletes() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, _, _, _) = fx_two_crews(&pg).await;
        pg.relay_waiter_hold(u1(), a1, c1).await.unwrap();
        async fn row(pg: &PgStore, lane: Uuid) -> Option<(Uuid, DateTime<Utc>, DateTime<Utc>)> {
            sqlx_core::query_as::query_as(
                "select crew_id, waiting_since, last_poll_at from relay.lane_waiters
                 where lane_id = $1",
            )
            .bind(lane)
            .fetch_optional(pg.pool())
            .await
            .unwrap()
        }
        let (crew, since, poll) = row(&pg, a1).await.expect("the hold is a row");
        assert_eq!(crew, c1);
        sqlx_core::query::query("select pg_sleep(0.012)").execute(pg.pool()).await.unwrap();
        // A re-poll that still finds nothing keeps waiting_since.
        pg.relay_waiter_hold(u1(), a1, c1).await.unwrap();
        let (_, since2, poll2) = row(&pg, a1).await.unwrap();
        assert_eq!(since2, since);
        assert!(poll2 > poll);
        pg.relay_waiter_release(u1(), a1).await.unwrap();
        assert!(row(&pg, a1).await.is_none());
        pg.relay_waiter_release(u1(), a1).await.unwrap();
    }

    #[tokio::test]
    async fn task_view_serves_run_id_and_deps_status() {
        // The task header names its run and classes its deps the way the
        // queue does: early while a dep is open, satisfied once done.
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let run = v7(0xd1);
        fx_run(&pg, u1(), run, c1, "active").await;
        let (dep, t, loose) = (v7(0xe6), v7(0xe7), v7(0xe8));
        fx_task(&pg, u1(), dep, c1, None, "ready", "impl", 1).await;
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "impl", 1).await;
        fx_task(&pg, u1(), loose, c1, None, "ready", "tests", 1).await;
        sqlx_core::query::query("update relay.tasks set run_id = $1, deps = $2 where id = $3")
            .bind(run)
            .bind(vec![dep])
            .bind(t)
            .execute(pg.pool())
            .await
            .unwrap();
        let v = pg.relay_task_view(u1(), c1, t).await.unwrap();
        assert_eq!(v["task"]["run_id"], run.to_string(), "{}", v["task"]);
        assert_eq!(v["task"]["deps_status"], "early_claim_gated");
        assert_eq!(v["task"]["unmet_deps"], json!([dep.to_string()]));
        sqlx_core::query::query("update relay.tasks set state = 'cancelled' where id = $1")
            .bind(dep)
            .execute(pg.pool())
            .await
            .unwrap();
        let v = pg.relay_task_view(u1(), c1, t).await.unwrap();
        assert_eq!(v["task"]["deps_status"], "early_claim_gated", "cancelled is not done");
        sqlx_core::query::query(
            "update relay.tasks set state = 'done', lane_id = $1, completed_at = current_timestamp
             where id = $2",
        )
        .bind(a2)
        .bind(dep)
        .execute(pg.pool())
        .await
        .unwrap();
        let v = pg.relay_task_view(u1(), c1, t).await.unwrap();
        assert_eq!(v["task"]["deps_status"], "satisfied");
        assert_eq!(v["task"]["unmet_deps"], json!([]));
        let v = pg.relay_task_view(u1(), c1, loose).await.unwrap();
        assert_eq!(v["task"]["run_id"], serde_json::Value::Null);
        assert_eq!(v["task"]["deps_status"], "satisfied");
        assert_eq!(v["task"]["unmet_deps"], json!([]));
    }

    #[tokio::test]
    async fn queue_serves_triage_and_positioned_backlog() {
        let pg = PgStore::test_store().await;
        fx_two_crews(&pg).await;
        // Triage: one manual item (tracker rows are slice 2 — absent here).
        let tri = v7(0xf1);
        fx_item(&pg, u1(), tri, "triage", None, None).await;
        sqlx_core::query::query("update relay.items set tags = $1 where id = $2")
            .bind(vec!["sprint 47"])
            .bind(tri)
            .execute(pg.pool())
            .await
            .unwrap();
        // Backlog out of insertion order: position decides.
        fx_item(&pg, u1(), v7(0xf2), "backlog", Some("github.com/o/r"), Some(2)).await;
        fx_item(&pg, u1(), v7(0xf3), "backlog", Some("github.com/o/r"), Some(1)).await;
        let q = pg.relay_queue(u1(), no_filter()).await.unwrap();
        assert_eq!(q["triage"].as_array().unwrap().len(), 1);
        let row = &q["triage"][0];
        assert_eq!(row["item_id"], tri.to_string());
        assert_eq!(row["ticket"], serde_json::Value::Null);
        assert_eq!(row["tags"], json!(["sprint 47"]));
        assert_eq!(row["added_by_you"], true, "added_by null = the person");
        let positions: Vec<i64> = q["backlog"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["position"].as_i64().unwrap())
            .collect();
        assert_eq!(positions, vec![1, 2]);
    }

    /// #425: a handover's brief is stamped with the lane that took the task; who
    /// handed it off is the handover's from-lane, and it went to its to-lane.
    #[tokio::test]
    async fn task_view_handoff_names_a_handovers_lanes() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xf6);
        fx_task(&pg, u1(), t, c1, Some(a1), "working", "tests", 2).await;
        let stamp = |id: Uuid, at: &'static str| {
            let pg = &pg;
            async move {
                sqlx_core::query::query(
                    "update relay.actions set created_at = $1::timestamptz where id = $2",
                )
                .bind(at)
                .bind(id)
                .execute(pg.pool())
                .await
                .unwrap();
            }
        };
        let first = fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t),
                lane: Some(a1),
                kind: "assigned",
                body: Some("First."),
                props: json!({}),
                round: Some(1),
                ..Default::default()
            },
        )
        .await;
        stamp(first, "2026-11-06T10:00:00Z").await;
        // The handover: its brief (stamped with the taker, as `relay_handover_task` writes
        // it) and the handed_over row beside it, at the same moment.
        let brief = fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t),
                lane: Some(a1),
                kind: "assigned",
                body: Some("Over to you."),
                props: json!({}),
                round: Some(2),
                ..Default::default()
            },
        )
        .await;
        stamp(brief, "2026-11-06T10:42:00Z").await;
        let over = fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t),
                lane: Some(a1),
                kind: "handed_over",
                props: json!({"from_lane": a2.to_string(), "from_state": "working", "to_lane": a1.to_string()}),
                round: Some(2),
                ..Default::default()
            },
        )
        .await;
        stamp(over, "2026-11-06T10:42:00Z").await;
        let v = pg.relay_task_view(u1(), c1, t).await.unwrap();
        assert_eq!(v["handoff"]["body_md"], "Over to you.");
        assert_eq!(v["handoff"]["by_lane"], a2.to_string());
        assert_eq!(v["handoff"]["to_lane"], a1.to_string());
    }

    /// #425: a brief no lane has taken yet names who wrote it and no taker.
    #[tokio::test]
    async fn task_view_handoff_with_no_taker() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, _, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xf7);
        fx_task(&pg, u1(), t, c1, None, "ready", "tests", 1).await;
        fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t),
                lane: Some(a1),
                kind: "assigned",
                body: Some("Pick me up."),
                props: json!({}),
                round: Some(1),
                ..Default::default()
            },
        )
        .await;
        let v = pg.relay_task_view(u1(), c1, t).await.unwrap();
        assert_eq!(v["handoff"]["by_lane"], a1.to_string());
        assert_eq!(v["handoff"]["to_lane"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn task_view_serves_header_run_handoff_history() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xf4);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        sqlx_core::query::query(
            "update relay.tasks set assigned_at = '2026-11-06T10:00:00Z', owned_paths = $1 where id = $2",
        )
        .bind(vec!["app/**"])
        .bind(t)
        .execute(pg.pool())
        .await
        .unwrap();
        // Assigned, then a brief update: the handoff is the latest. Explicit
        // stamps keep history order deterministic (insertion order is not).
        for (body, at) in [("First.", "2026-11-06T10:00:00Z"), ("Second.", "2026-11-06T10:01:00Z")]
        {
            let kind = if body == "First." { "assigned" } else { "brief_updated" };
            let a = fx_action(
                &pg,
                u1(),
                c1,
                ActionFx {
                    task: Some(t),
                    lane: Some(a1),
                    kind,
                    body: Some(body),
                    props: json!({"docs": ["d.md"]}),
                    round: Some(1),
                    ..Default::default()
                },
            )
            .await;
            sqlx_core::query::query(
                "update relay.actions set created_at = $1::timestamptz where id = $2",
            )
            .bind(at)
            .bind(a)
            .execute(pg.pool())
            .await
            .unwrap();
        }
        // Two turns: one fully reported, one bare.
        let r1 = fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t),
                lane: Some(a2),
                kind: "reported",
                body: Some("Turn one."),
                props: json!({
                    "tokens_in": 100, "started_at": "2026-11-06T10:00:00Z",
                    "ended_at": "2026-11-06T10:01:00Z",
                    "files": [{"path": "app/a.ts", "added": 3, "removed": 1, "outside_owned": false}],
                }),
                round: Some(1),
                ..Default::default()
            },
        )
        .await;
        sqlx_core::query::query(
            "update relay.actions set created_at = '2026-11-06T10:02:00Z' where id = $1",
        )
        .bind(r1)
        .execute(pg.pool())
        .await
        .unwrap();
        let r2 = fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t),
                lane: Some(a2),
                kind: "reported",
                body: Some("Turn two."),
                props: json!({}),
                round: Some(1),
                ..Default::default()
            },
        )
        .await;
        sqlx_core::query::query(
            "update relay.actions set created_at = '2026-11-06T10:03:00Z' where id = $1",
        )
        .bind(r2)
        .execute(pg.pool())
        .await
        .unwrap();
        let v = pg.relay_task_view(u1(), c1, t).await.unwrap();
        assert_eq!(v["task"]["id"], t.to_string());
        assert_eq!(v["task"]["rounds"], json!([{"phase": "tests", "count": 2}]));
        assert_eq!(v["task"]["needs_answer"], false);
        assert_eq!(v["handoff"]["body_md"], "Second.");
        // #425: who handed it off (the lane that wrote the brief) and who holds it now.
        assert_eq!(v["handoff"]["by_lane"], a1.to_string());
        assert_eq!(v["handoff"]["to_lane"], a2.to_string());
        // Run totals skip nulls and say how many reported (derived: a turn
        // reports when its props carry any telemetry key).
        assert_eq!(v["run"]["tokens_in"], 100);
        assert_eq!(v["run"]["tokens_out"], serde_json::Value::Null);
        assert_eq!(v["run"]["reported_turns"], 1);
        assert_eq!(v["run"]["turns"], 2);
        assert_eq!(v["run"]["files_changed"], 4);
        assert_eq!(v["run"]["working_secs"], 60);
        // History newest-first down to assigned, lane codes behind uuids.
        let kinds: Vec<&str> =
            v["history"].as_array().unwrap().iter().map(|a| a["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, vec!["reported", "reported", "brief_updated", "assigned"]);
        assert_eq!(v["history"][0]["lane_code"], "L2");
        assert_eq!(v["lanes"][0]["code"], "L1");
        assert_eq!(v["decision"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn task_view_serves_state_changed_at() {
        // F8: the timeline stamps its derived terminal row (a cancel writes
        // no action) from the header's state_changed_at.
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xf2);
        fx_task(&pg, u1(), t, c1, Some(a2), "cancelled", "tests", 1).await;
        sqlx_core::query::query(
            "update relay.tasks set state_changed_at = '2026-11-06T10:05:00Z' where id = $1",
        )
        .bind(t)
        .execute(pg.pool())
        .await
        .unwrap();
        let v = pg.relay_task_view(u1(), c1, t).await.unwrap();
        assert_eq!(v["task"]["state"], "cancelled");
        assert_eq!(v["task"]["state_changed_at"], "2026-11-06T10:05:00Z");
    }

    #[tokio::test]
    async fn task_view_404s_across_users_crews_and_unknown() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xf5);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        // Another user's read…
        let err = pg.relay_task_view(u2(), c1, t).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
        // …another crew's id…
        let c2 = v7(0xf6);
        fx_crew(&pg, u1(), c2).await;
        let err = pg.relay_task_view(u1(), c2, t).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
        // …and an unknown task.
        let err = pg.relay_task_view(u1(), c1, v7(0x99)).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
    }
}
