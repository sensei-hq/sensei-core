use super::*;

/// Does `path` fall outside every owned glob? Owned entries are exact paths
/// or `prefix/**` globs (the only shapes the coordinator writes).
fn outside_owned(path: &str, owned: &[String]) -> bool {
    !owned.iter().any(|o| {
        path == o
            || o.strip_suffix("/**").is_some_and(|prefix| {
                path.starts_with(prefix) && path[prefix.len()..].starts_with('/')
            })
    })
}

impl PgStore {
    /// A closed crew refuses new work (F3): register-join, reregister, plan
    /// and assign all pass through here inside their write transaction. A
    /// missing crew is not this gate's verdict — each caller rules
    /// existence its own way. The crew row is held `for share` to the end
    /// of the caller's transaction: a close (`for update`) racing it
    /// serializes, so the gate reads the status the close committed and a
    /// closed crew never gains a lane, lease or task.
    /// True when the crew is closed: live with status closed, or archived
    /// away (#393). For writes that look up live rows before they open the
    /// transaction `relay_require_crew_open` needs — they refuse 409 here
    /// instead of 404ing on the moved rows. Errors surface (D83): a failed
    /// read never reads as open.
    async fn relay_crew_closed(
        pool: &sqlx_postgres::PgPool,
        user_id: Uuid,
        crew_id: Uuid,
    ) -> Result<bool, RelayError> {
        let live: Option<String> = sqlx_core::query_scalar::query_scalar(
            "select status from relay.crews where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(crew_id)
        .fetch_optional(pool)
        .await
        .map_err(db_err)?;
        if live.as_deref() == Some("closed") {
            return Ok(true);
        }
        if live.is_some() {
            return Ok(false);
        }
        sqlx_core::query_scalar::query_scalar(
            "select exists (select 1 from relay_archive.crews where user_id = $1 and id = $2)",
        )
        .bind(user_id)
        .bind(crew_id)
        .fetch_one(pool)
        .await
        .map_err(db_err)
    }

    pub async fn relay_plan_item(
        &self,
        user_id: Uuid,
        caller_lane: Uuid,
        input: RelayPlanInput,
    ) -> Result<RelayPlanOutput, RelayError> {
        let crew_id = self.relay_crew_of_coordinator(user_id, caller_lane).await?;
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        Self::relay_require_crew_open(&mut tx, user_id, crew_id).await?;
        // F2: an explicit empty repo_key is always a caller bug — reject
        // it outright, even when the item names a repository (an empty
        // string must never silently inherit over, nor be stored).
        if input.repo_key.as_deref().is_some_and(|s| s.trim().is_empty()) {
            return Err(RelayError::Validation("repo_key must not be empty".into()));
        }
        let (item_id, title, repo_key, workspace_id) = match input.item_id {
            Some(item_id) => {
                let row: Option<(String, String, Option<String>, Option<Uuid>)> =
                    sqlx_core::query_as::query_as(
                        "select title, state::text, repo_key, workspace_id
                         from relay.items where user_id = $1 and id = $2",
                    )
                    .bind(user_id)
                    .bind(item_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(db_err)?;
                let Some((item_title, item_state, item_repo, item_ws)) = row else {
                    return Err(RelayError::NotFound("item not found".into()));
                };
                if item_state == "closed" {
                    return Err(RelayError::Conflict("item is closed".into()));
                }
                let repo_key = input
                    .repo_key
                    .or(item_repo)
                    .ok_or_else(|| RelayError::Validation("a task needs a repository".into()))?;
                sqlx_core::query::query(
                    "update relay.items set state = 'planned'::relay.item_state
                     where user_id = $1 and id = $2",
                )
                .bind(user_id)
                .bind(item_id)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                (
                    Some(item_id),
                    input.title.unwrap_or(item_title),
                    repo_key,
                    input.workspace_id.or(item_ws),
                )
            }
            None => {
                let title = input.title.ok_or_else(|| {
                    RelayError::Validation("a manual plan names its title".into())
                })?;
                let repo_key = input
                    .repo_key
                    .ok_or_else(|| RelayError::Validation("a task needs a repository".into()))?;
                (None, title, repo_key, input.workspace_id)
            }
        };
        let task_id = new_id();
        sqlx_core::query::query(
            "insert into relay.tasks
               (user_id, id, crew_id, item_id, repo_key, workspace_id, title,
                phase, state, round)
             values ($1, $2, $3, $4, $5, $6, $7, $8::relay.task_phase,
                     'ready'::relay.task_state, 1)",
        )
        .bind(user_id)
        .bind(task_id)
        .bind(crew_id)
        .bind(item_id)
        .bind(repo_key.as_str())
        .bind(workspace_id)
        .bind(title.as_str())
        .bind(word(input.phase))
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(RelayPlanOutput { task_id })
    }

    /// Hand a task to a lane (coordinator only): the brief freezes into the
    /// `assigned` action in the same transaction as the state write.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    pub async fn relay_assign_task(
        &self,
        user_id: Uuid,
        caller_lane: Uuid,
        task_id: Uuid,
        input: RelayAssignInput,
    ) -> Result<RelayAssignOutput, RelayError> {
        let crew_id = self.relay_crew_of_coordinator(user_id, caller_lane).await?;
        if Self::relay_crew_closed(self.pool(), user_id, crew_id).await? {
            return Err(RelayError::Conflict("crew is closed".into()));
        }
        let to_lane: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
            "select id from relay.lanes where user_id = $1 and crew_id = $2 and id = $3",
        )
        .bind(user_id)
        .bind(crew_id)
        .bind(input.to_lane)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        if to_lane.is_none() {
            return Err(RelayError::NotFound("lane not found".into()));
        }
        // F5: the assignee must hold a live lease (granted, unexpired) —
        // assigning onto a dead lease strands the task where no sweep,
        // cancel, or re-assign frees it. Same liveness shape as the
        // reviewer pick; wake the lane first, then assign.
        let live: bool = sqlx_core::query_scalar::query_scalar(
            "select exists (
               select 1 from relay.leases
               where lane_id = $1 and kind = 'lane' and state = 'granted'
                 and expires_at > $2)",
        )
        .bind(input.to_lane)
        .bind(input.now)
        .fetch_one(self.pool())
        .await
        .map_err(db_err)?;
        if !live {
            return Err(RelayError::Conflict("lane has no live lease".into()));
        }
        check_summary(&input.brief_summary, "brief")?;
        if let Some(ticket) = &input.ticket {
            if ticket.key.trim().is_empty() {
                return Err(RelayError::Validation("ticket key is empty".into()));
            }
            if !input.tags.is_empty() {
                return Err(RelayError::Validation("a ticketed hand-off carries no tags".into()));
            }
        }
        let task: Option<(
            Uuid,
            Option<Uuid>,
            String,
            i32,
            String,
            Option<Uuid>,
            String,
            Option<Uuid>,
        )> = sqlx_core::query_as::query_as(
            "select crew_id, lane_id, state::text, round, phase::text, item_id,
                        repo_key, workspace_id
                 from relay.tasks where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(task_id)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some((task_crew, task_lane, state, round, phase, task_item, task_repo, task_ws)) = task
        else {
            return Err(RelayError::NotFound("task not found".into()));
        };
        if task_crew != crew_id {
            return Err(RelayError::NotFound("task not found".into()));
        }
        let cur = parse_state(&state)?;
        let cur_phase = parse_phase(&phase)?;
        let active = matches!(
            cur,
            RelayTaskState::Assigned
                | RelayTaskState::Working
                | RelayTaskState::InReview
                | RelayTaskState::Rework
                | RelayTaskState::Blocked
        );
        let (next, new_round) = if cur == RelayTaskState::Approved {
            if input.phase == cur_phase {
                return Err(RelayError::Conflict("task is already approved in this phase".into()));
            }
            let next = transition(cur, TaskEvent::Reassigned)
                .map_err(|_| RelayError::Conflict("task cannot advance".into()))?;
            (next, round + 1)
        } else if task_lane.is_some() && active {
            return Err(RelayError::Conflict("task is already running".into()));
        } else if task_lane.is_none() && cur == RelayTaskState::Ready {
            // Queue cutover: the coordinator takes a pool task onto a lane.
            (RelayTaskState::Assigned, round)
        } else {
            return Err(RelayError::Conflict(format!("cannot assign a {} task", word(cur))));
        };
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        Self::relay_require_crew_open(&mut tx, user_id, crew_id).await?;
        // The hand-off's ticket/tags ride the task's item (derived: tasks
        // carry neither column; the item is their home).
        let item_id = match (&input.ticket, task_item) {
            (Some(ticket), Some(item)) => {
                sqlx_core::query::query(
                    "update relay.items set ticket_provider = $1, ticket_key = $2, tags = null
                     where user_id = $3 and id = $4",
                )
                .bind(word(ticket.provider))
                .bind(ticket.key.as_str())
                .bind(user_id)
                .bind(item)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                Some(item)
            }
            (Some(ticket), None) => {
                let provider = word(ticket.provider);
                let existing: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
                    "select id from relay.items
                     where user_id = $1 and ticket_provider = $2 and ticket_key = $3",
                )
                .bind(user_id)
                .bind(provider.as_str())
                .bind(ticket.key.as_str())
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_err)?;
                match existing {
                    Some(item) => {
                        sqlx_core::query::query(
                            "update relay.items set state = 'planned'::relay.item_state
                             where user_id = $1 and id = $2",
                        )
                        .bind(user_id)
                        .bind(item)
                        .execute(&mut *tx)
                        .await
                        .map_err(db_err)?;
                        Some(item)
                    }
                    None => {
                        let item = new_id();
                        sqlx_core::query::query(
                            "insert into relay.items
                               (user_id, id, workspace_id, repo_key, ticket_provider,
                                ticket_key, title, kind, state, added_by)
                             values ($1, $2, $3, $4, $5, $6, $7,
                                     'issue'::relay.item_kind,
                                     'planned'::relay.item_state, $8)",
                        )
                        .bind(user_id)
                        .bind(item)
                        .bind(task_ws)
                        .bind(task_repo.as_str())
                        .bind(provider.as_str())
                        .bind(ticket.key.as_str())
                        .bind(input.title.as_str())
                        .bind(caller_lane)
                        .execute(&mut *tx)
                        .await
                        .map_err(db_err)?;
                        Some(item)
                    }
                }
            }
            (None, Some(item)) => {
                if !input.tags.is_empty() {
                    let provider: Option<Option<String>> = sqlx_core::query_scalar::query_scalar(
                        "select ticket_provider from relay.items where user_id = $1 and id = $2",
                    )
                    .bind(user_id)
                    .bind(item)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(db_err)?;
                    if provider.flatten().is_some() {
                        return Err(RelayError::Validation("ticketed items carry no tags".into()));
                    }
                    sqlx_core::query::query(
                        "update relay.items set tags = $1 where user_id = $2 and id = $3",
                    )
                    .bind(input.tags.clone())
                    .bind(user_id)
                    .bind(item)
                    .execute(&mut *tx)
                    .await
                    .map_err(db_err)?;
                }
                Some(item)
            }
            (None, None) => {
                if input.tags.is_empty() {
                    None
                } else {
                    let item = new_id();
                    sqlx_core::query::query(
                        "insert into relay.items
                           (user_id, id, workspace_id, repo_key, title, kind, tags,
                            state, added_by)
                         values ($1, $2, $3, $4, $5, 'issue'::relay.item_kind, $6,
                                 'planned'::relay.item_state, $7)",
                    )
                    .bind(user_id)
                    .bind(item)
                    .bind(task_ws)
                    .bind(task_repo.as_str())
                    .bind(input.title.as_str())
                    .bind(input.tags.clone())
                    .bind(caller_lane)
                    .execute(&mut *tx)
                    .await
                    .map_err(db_err)?;
                    Some(item)
                }
            }
        };
        // The assign stamps assigned_at (null in the pool); a review claim
        // left from an earlier round clears with the new round.
        let task_update = sqlx_core::query::query(
            "update relay.tasks set lane_id = $1, title = $2, phase = $3::relay.task_phase,
                    state = $4::relay.task_state, round = $5,
                    owned_paths = $6, acceptance = $7, resources = $8, deps = $9,
                    item_id = $10, review_claimed_by = null, review_claimed_at = null,
                    assigned_at = current_timestamp, state_changed_at = current_timestamp
             where user_id = $11 and id = $12
               and state = $13::relay.task_state and lane_id is not distinct from $14",
        )
        .bind(input.to_lane)
        .bind(input.title.as_str())
        .bind(word(input.phase))
        .bind(word(next))
        .bind(new_round)
        .bind(input.owned_paths.clone())
        .bind(input.acceptance.clone())
        .bind(input.resources.clone())
        .bind(input.deps.clone())
        .bind(item_id)
        .bind(user_id)
        .bind(task_id)
        .bind(word(cur))
        .bind(task_lane)
        .execute(&mut *tx)
        .await;
        // Only from the state and holder it read: a task a racing writer
        // moved on (a person's cancel_run) is refused, not handed out.
        match task_update {
            Err(e) if is_unique_violation(&e) => {
                return Err(RelayError::Conflict("lane is already busy".into()));
            }
            Err(e) => return Err(db_err(e)),
            Ok(moved) if moved.rows_affected() == 0 => {
                return Err(RelayError::Conflict("task changed state; assign again".into()));
            }
            Ok(_) => {}
        }
        let props = serde_json::json!({
            "docs": input.brief_docs,
            "owned_paths": input.owned_paths,
            "acceptance": input.acceptance,
        });
        validate_props(RelayActionKind::Assigned, &props)
            .map_err(|e| RelayError::Internal(format!("assign props: {}", e.message)))?;
        sqlx_core::query::query(
            "insert into relay.actions
               (user_id, id, crew_id, task_id, lane_id, kind, round, phase,
                body_md, props)
             values ($1, $2, $3, $4, $5, 'assigned'::relay.action_kind, $6,
                     $7::relay.task_phase, $8, $9)",
        )
        .bind(user_id)
        .bind(new_id())
        .bind(crew_id)
        .bind(task_id)
        .bind(caller_lane)
        .bind(new_round)
        .bind(word(input.phase))
        .bind(input.brief_summary.as_str())
        .bind(props)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        if let Some(lane_title) = input.lane_title.as_deref() {
            sqlx_core::query::query("update relay.lanes set title = $1 where id = $2")
                .bind(lane_title)
                .bind(input.to_lane)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
        }
        tx.commit().await.map_err(db_err)?;
        Ok(RelayAssignOutput { task_id, round: new_round, state: next })
    }

    /// F01 (queue cutover): reads never start a task; the holder's first
    /// write does. Step, checkpoint and report call this before their own
    /// state check: an `assigned` task held by `lane_id` lands `working`
    /// with one `started` row (the state guard makes a race a no-op). Any
    /// other task or caller is left for the caller's own verdict.
    async fn relay_start_if_assigned(
        &self,
        user_id: Uuid,
        lane_id: Uuid,
        task_id: Uuid,
    ) -> Result<(), RelayError> {
        let task: Option<(Uuid, Option<Uuid>, String, i32, String)> =
            sqlx_core::query_as::query_as(
                "select crew_id, lane_id, state::text, round, phase::text
                 from relay.tasks where user_id = $1 and id = $2",
            )
            .bind(user_id)
            .bind(task_id)
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?;
        let Some((crew_id, holder, state, round, phase)) = task else {
            return Ok(());
        };
        if holder != Some(lane_id) || parse_state(&state)? != RelayTaskState::Assigned {
            return Ok(());
        }
        let next = transition(RelayTaskState::Assigned, TaskEvent::Started)
            .map_err(|_| RelayError::Conflict("task cannot start".into()))?;
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        Self::relay_hold_lane_crew(&mut tx, user_id, lane_id).await?;
        let started = sqlx_core::query::query(
            "update relay.tasks set state = $1::relay.task_state,
                    state_changed_at = current_timestamp
             where user_id = $2 and id = $3 and state = 'assigned'",
        )
        .bind(word(next))
        .bind(user_id)
        .bind(task_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        if started.rows_affected() == 0 {
            return Ok(());
        }
        sqlx_core::query::query(
            "insert into relay.actions
               (user_id, id, crew_id, task_id, lane_id, kind, round, phase, props)
             values ($1, $2, $3, $4, $5, 'started'::relay.action_kind, $6,
                     $7::relay.task_phase, '{}')",
        )
        .bind(user_id)
        .bind(new_id())
        .bind(crew_id)
        .bind(task_id)
        .bind(lane_id)
        .bind(round)
        .bind(phase.as_str())
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(())
    }

    /// A work/rework turn: validate (props, length, leak guard over the
    /// summary and `report_md`, finding classes need none here), gate a
    /// full report on every upstream dep being done
    /// (`relay_upstream_deps_unmet`), move working/rework → in_review and
    /// float the review on the queue (queue cutover: any claim from the
    /// previous round clears — nobody is picked), write the `reported`
    /// action — one transaction, or nothing at all. A partial turn
    /// (`input.partial`) writes the action with `props.partial = true` and
    /// moves nothing. The holder's first report starts an assigned task.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    pub async fn relay_report_task(
        &self,
        user_id: Uuid,
        caller_lane: Uuid,
        task_id: Uuid,
        input: RelayReportInput,
    ) -> Result<RelayReportOutput, RelayError> {
        self.relay_start_if_assigned(user_id, caller_lane, task_id).await?;
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        Self::relay_hold_lane_crew(&mut tx, user_id, caller_lane).await?;
        let task: Option<(Uuid, Option<Uuid>, String, i32, String, Vec<String>, Vec<Uuid>)> =
            sqlx_core::query_as::query_as(
                "select crew_id, lane_id, state::text, round, phase::text, owned_paths, deps
                 from relay.tasks where user_id = $1 and id = $2 for update",
            )
            .bind(user_id)
            .bind(task_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
        let Some((crew_id, task_lane, state, round, phase, owned_paths, deps)) = task else {
            return Err(RelayError::NotFound("task not found".into()));
        };
        if task_lane != Some(caller_lane) {
            return Err(RelayError::Forbidden("only the assignee reports".into()));
        }
        let cur = parse_state(&state)?;
        if !matches!(cur, RelayTaskState::Working | RelayTaskState::Rework) {
            return Err(RelayError::Conflict(format!("cannot report a {} task", word(cur))));
        }
        if input.round != round {
            return Err(RelayError::Conflict(format!("stale round: task is on round {round}")));
        }
        if input.phase != parse_phase(&phase)? {
            return Err(RelayError::Conflict("report names the wrong phase".into()));
        }
        check_summary(&input.changed, "changed")?;
        // F04: the full report text is guarded like every other field —
        // kinds only, never the value.
        if let Some(report_md) = input.report_md.as_deref() {
            guard_markdown(report_md).map_err(|kinds| {
                RelayError::Validation(format!(
                    "report_md looks like a secret ({})",
                    kinds.join(", ")
                ))
            })?;
        }
        // A full report on a claim-early task waits for its upstream deps.
        if !input.partial {
            let unmet = unmet_deps(&mut *tx, user_id, &deps).await?;
            if !unmet.is_empty() {
                let ids: Vec<String> = unmet.iter().map(|id| id.to_string()).collect();
                return Err(RelayError::DepsUnmet(format!(
                    "upstream {} not done: {}",
                    if ids.len() == 1 { "task" } else { "tasks" },
                    ids.join(", ")
                )));
            }
        }
        let telemetry = input
            .telemetry
            .as_object()
            .ok_or_else(|| RelayError::Validation("telemetry must be an object".into()))?;
        for key in ["look_at", "flags", "base", "branch", "commits", "files", "gates"] {
            if telemetry.get(key).is_some_and(|v| !v.is_null()) {
                return Err(RelayError::Validation(format!(
                    "telemetry key `{key}` collides with the report field"
                )));
            }
        }
        let mut props = serde_json::Map::new();
        if let Some(v) = &input.look_at {
            props.insert("look_at".into(), serde_json::Value::String(v.clone()));
        }
        if let Some(v) = &input.flags {
            props.insert("flags".into(), serde_json::Value::String(v.clone()));
        }
        if let Some(v) = &input.base {
            props.insert("base".into(), serde_json::Value::String(v.clone()));
        }
        if let Some(v) = &input.branch {
            props.insert("branch".into(), serde_json::Value::String(v.clone()));
        }
        props.insert("commits".into(), serde_json::to_value(&input.commits).unwrap_or_default());
        let files: Vec<serde_json::Value> = input
            .files
            .iter()
            .map(|f| {
                serde_json::json!({
                    "path": f.path,
                    "added": f.added,
                    "removed": f.removed,
                    "outside_owned": outside_owned(&f.path, &owned_paths),
                })
            })
            .collect();
        props.insert("files".into(), serde_json::Value::Array(files));
        let gates: Vec<serde_json::Value> = input
            .gates
            .iter()
            .map(|g| {
                let mut gate = serde_json::Map::from_iter([
                    ("cmd".to_owned(), serde_json::Value::String(g.cmd.clone())),
                    ("exit".to_owned(), serde_json::Value::from(g.exit)),
                ]);
                if let Some(counts) = &g.counts {
                    gate.insert("counts".into(), serde_json::Value::String(counts.clone()));
                }
                serde_json::Value::Object(gate)
            })
            .collect();
        props.insert("gates".into(), serde_json::Value::Array(gates));
        for (k, v) in telemetry {
            props.insert(k.clone(), v.clone());
        }
        if input.partial {
            props.insert("partial".into(), serde_json::Value::Bool(true));
        }
        let props = serde_json::Value::Object(props);
        validate_props(RelayActionKind::Reported, &props)
            .map_err(|e| RelayError::Validation(e.message))?;
        let next = if input.partial {
            // F1: a partial turn records progress only — the task keeps
            // working, the row untouched.
            cur
        } else {
            let next = transition(cur, TaskEvent::Reported)
                .map_err(|_| RelayError::Conflict("task cannot move to review".into()))?;
            sqlx_core::query::query(
                "update relay.tasks set state = $1::relay.task_state,
                        review_claimed_by = null, review_claimed_at = null,
                        state_changed_at = current_timestamp
                 where user_id = $2 and id = $3",
            )
            .bind(word(next))
            .bind(user_id)
            .bind(task_id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
            next
        };
        sqlx_core::query::query(
            "insert into relay.actions
               (user_id, id, crew_id, task_id, lane_id, kind, round, phase,
                body_md, report_md, props)
             values ($1, $2, $3, $4, $5, 'reported'::relay.action_kind, $6,
                     $7::relay.task_phase, $8, $9, $10)",
        )
        .bind(user_id)
        .bind(new_id())
        .bind(crew_id)
        .bind(task_id)
        .bind(caller_lane)
        .bind(input.round)
        .bind(word(input.phase))
        .bind(input.changed.as_str())
        .bind(input.report_md.as_deref())
        .bind(props)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(RelayReportOutput { state: next, round })
    }

    /// Whether the lane holds a worker task (the set the worker unique
    /// guards): a busy lane claims no task from the pool.
    async fn relay_lane_holds_worker_task(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        user_id: Uuid,
        lane_id: Uuid,
    ) -> Result<bool, RelayError> {
        sqlx_core::query_scalar::query_scalar(
            "select exists (
               select 1 from relay.tasks
               where user_id = $1 and lane_id = $2
                 and state in ('assigned', 'working', 'rework', 'blocked'))",
        )
        .bind(user_id)
        .bind(lane_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db_err)
    }

    /// The task-claim write, inside the caller's transaction: the task
    /// (locked here) must be `ready` in `crew_id`; it lands `working` on the
    /// lane at `now` with `assigned_at` stamped, and a `claimed` action
    /// records the dependency status (claim-early lists the unmet deps). The
    /// worker unique catches a busy lane under the race.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    async fn relay_claim_task_in_tx(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        input: RelayClaimInput,
    ) -> Result<RelayClaimedTask, RelayError> {
        let RelayClaimInput { user_id, crew_id, lane_id, task_id, now } = input;
        let task: Option<(
            Uuid,
            Option<Uuid>,
            String,
            String,
            i32,
            String,
            Vec<String>,
            Vec<String>,
            Vec<Uuid>,
            serde_json::Value,
            String,
        )> = sqlx_core::query_as::query_as(
            "select crew_id, run_id, title, phase::text, round, repo_key, owned_paths,
                    acceptance, deps, checkpoint, state::text
             from relay.tasks where user_id = $1 and id = $2 for update",
        )
        .bind(user_id)
        .bind(task_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_err)?;
        let Some((
            task_crew,
            run_id,
            title,
            phase,
            round,
            repo_key,
            owned_paths,
            acceptance,
            deps,
            checkpoint,
            state,
        )) = task
        else {
            return Err(RelayError::NotFound("task not found".into()));
        };
        if task_crew != crew_id {
            return Err(RelayError::NotFound("task not found".into()));
        }
        let cur = parse_state(&state)?;
        let next = transition(cur, TaskEvent::Claimed)
            .map_err(|_| RelayError::Conflict(format!("cannot claim a {} task", word(cur))))?;
        let unmet_deps: Vec<Uuid> = sqlx_core::query_scalar::query_scalar(
            "select id from relay.tasks_all
             where user_id = $1 and id = any ($2) and state <> 'done'
             order by id",
        )
        .bind(user_id)
        .bind(&deps)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_err)?;
        let deps_status =
            if unmet_deps.is_empty() { DepsStatus::Satisfied } else { DepsStatus::EarlyClaimGated };
        let claimed = sqlx_core::query::query(
            "update relay.tasks set lane_id = $1, state = $2::relay.task_state,
                    assigned_at = $3, state_changed_at = $3
             where user_id = $4 and id = $5",
        )
        .bind(lane_id)
        .bind(word(next))
        .bind(now)
        .bind(user_id)
        .bind(task_id)
        .execute(&mut **tx)
        .await;
        if let Err(e) = claimed {
            if is_unique_violation(&e) {
                return Err(RelayError::Conflict("lane is already busy".into()));
            }
            return Err(db_err(e));
        }
        let props = json!({
            "claim_type": "task",
            "deps_status": word(deps_status),
            "unmet_deps": unmet_deps.iter().map(|id| id.to_string()).collect::<Vec<_>>(),
        });
        validate_props(RelayActionKind::Claimed, &props)
            .map_err(|e| RelayError::Internal(format!("claim props: {}", e.message)))?;
        sqlx_core::query::query(
            "insert into relay.actions
               (user_id, id, crew_id, task_id, lane_id, kind, round, phase, props, created_at)
             values ($1, $2, $3, $4, $5, 'claimed'::relay.action_kind, $6,
                     $7::relay.task_phase, $8, $9)",
        )
        .bind(user_id)
        .bind(new_id())
        .bind(task_crew)
        .bind(task_id)
        .bind(lane_id)
        .bind(round)
        .bind(phase.as_str())
        .bind(props)
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        Ok(RelayClaimedTask {
            task_id,
            run_id,
            title,
            phase: parse_phase(&phase)?,
            round,
            repo_key,
            owned_paths,
            acceptance,
            deps_status,
            unmet_deps,
            checkpoint,
        })
    }

    /// The self-service pull (queue cutover): a floating review first (never
    /// the lane's own, and none while the lane already holds a review), else
    /// — when the lane holds no worker task — the oldest ready task,
    /// unblocked before claim-early, else nothing. One transaction; `for
    /// update skip locked` so two lanes never take one row.
    pub async fn relay_claim_next(
        &self,
        user_id: Uuid,
        lane_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<RelayClaim, RelayError> {
        let crew_id = self.relay_require_claimable_lane(user_id, lane_id, now).await?;
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        Self::relay_require_crew_open(&mut tx, user_id, crew_id).await?;
        let holds_review: bool = sqlx_core::query_scalar::query_scalar(
            "select exists (
               select 1 from relay.tasks
               where user_id = $1 and review_claimed_by = $2 and state = 'in_review')",
        )
        .bind(user_id)
        .bind(lane_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_err)?;
        if !holds_review {
            let review: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
                "select id from relay.tasks
                 where user_id = $1 and crew_id = $2 and executor = 'agent'
                   and state = 'in_review' and review_claimed_by is null and lane_id <> $3
                 order by state_changed_at, id
                 for update skip locked limit 1",
            )
            .bind(user_id)
            .bind(crew_id)
            .bind(lane_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
            if let Some(task_id) = review {
                let claimed = Self::relay_claim_review_in_tx(
                    &mut tx,
                    RelayClaimInput { user_id, crew_id, lane_id, task_id, now },
                )
                .await?;
                tx.commit().await.map_err(db_err)?;
                return Ok(RelayClaim::Review(claimed));
            }
        }
        if !Self::relay_lane_holds_worker_task(&mut tx, user_id, lane_id).await? {
            let ready: Option<(Uuid, bool)> = sqlx_core::query_as::query_as(
                "select t.id, not exists (
                          select 1 from relay.tasks_all d
                           where d.user_id = t.user_id and d.id = any (t.deps) and d.state <> 'done')
                        as unblocked
                   from relay.tasks t
                  where t.user_id = $1 and t.crew_id = $2 and t.executor = 'agent'
                    and t.state = 'ready'
                  order by unblocked desc, t.state_changed_at, t.id
                  for update of t skip locked limit 1",
            )
            .bind(user_id)
            .bind(crew_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
            if let Some((task_id, _)) = ready {
                let claimed = Self::relay_claim_task_in_tx(
                    &mut tx,
                    RelayClaimInput { user_id, crew_id, lane_id, task_id, now },
                )
                .await?;
                tx.commit().await.map_err(db_err)?;
                return Ok(RelayClaim::Task(claimed));
            }
        }
        tx.commit().await.map_err(db_err)?;
        Ok(RelayClaim::None)
    }

    /// Claim one named ready task (queue cutover): the same guards and
    /// writes as a task claim through `claim_next`; a busy lane is refused.
    pub async fn relay_claim_task(
        &self,
        user_id: Uuid,
        lane_id: Uuid,
        task_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<RelayClaimedTask, RelayError> {
        let crew_id = self.relay_require_claimable_lane(user_id, lane_id, now).await?;
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        Self::relay_require_crew_open(&mut tx, user_id, crew_id).await?;
        if Self::relay_lane_holds_worker_task(&mut tx, user_id, lane_id).await? {
            return Err(RelayError::Conflict("lane is already busy".into()));
        }
        let claimed = Self::relay_claim_task_in_tx(
            &mut tx,
            RelayClaimInput { user_id, crew_id, lane_id, task_id, now },
        )
        .await?;
        tx.commit().await.map_err(db_err)?;
        Ok(claimed)
    }

    /// Give a claim back (queue cutover): the holder of an assigned or
    /// working task returns it to the pool (checkpoint kept, lane and
    /// assigned_at cleared); the lane holding a review claim returns the
    /// review to the float. Anyone else is refused. A `released` action
    /// names which, with the lane's reason.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    pub async fn relay_release_task(
        &self,
        input: RelayReleaseInput,
    ) -> Result<RelayReleaseOutput, RelayError> {
        let RelayReleaseInput { user_id, lane_id, task_id, reason, now } = input;
        let lane: Option<(Uuid, Option<DateTime<Utc>>)> = sqlx_core::query_as::query_as(
            "select crew_id, unregistered_at from relay.lanes where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(lane_id)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some((lane_crew, unregistered_at)) = lane else {
            return Err(RelayError::NotFound("lane not found".into()));
        };
        if unregistered_at.is_some() {
            return Err(RelayError::Gone("lane unregistered".into()));
        }
        if let Some(reason) = reason.as_deref() {
            check_summary(reason, "reason")?;
        }
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        Self::relay_hold_lane_crew(&mut tx, user_id, lane_id).await?;
        let task: Option<(Uuid, Option<Uuid>, String, Option<Uuid>, i32, String)> =
            sqlx_core::query_as::query_as(
                "select crew_id, lane_id, state::text, review_claimed_by, round, phase::text
                 from relay.tasks where user_id = $1 and id = $2 for update",
            )
            .bind(user_id)
            .bind(task_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
        let Some((task_crew, holder, state, claimed_by, round, phase)) = task else {
            return Err(RelayError::NotFound("task not found".into()));
        };
        if task_crew != lane_crew {
            return Err(RelayError::NotFound("task not found".into()));
        }
        let cur = parse_state(&state)?;
        let (kind, next) = if holder == Some(lane_id) {
            let next = transition(cur, TaskEvent::Released).map_err(|_| {
                RelayError::Conflict(format!("cannot release a {} task", word(cur)))
            })?;
            sqlx_core::query::query(
                "update relay.tasks set state = $1::relay.task_state, lane_id = null,
                        assigned_at = null, state_changed_at = $2
                 where user_id = $3 and id = $4",
            )
            .bind(word(next))
            .bind(now)
            .bind(user_id)
            .bind(task_id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
            (ReleaseKind::Task, next)
        } else if claimed_by == Some(lane_id) {
            if cur != RelayTaskState::InReview {
                return Err(RelayError::Conflict(format!(
                    "cannot release the review of a {} task",
                    word(cur)
                )));
            }
            sqlx_core::query::query(
                "update relay.tasks set review_claimed_by = null, review_claimed_at = null
                 where user_id = $1 and id = $2",
            )
            .bind(user_id)
            .bind(task_id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
            (ReleaseKind::Review, cur)
        } else {
            return Err(RelayError::Forbidden(
                "only the holder releases a task, only the claimant a review".into(),
            ));
        };
        let mut props = serde_json::Map::new();
        props.insert("kind".into(), serde_json::Value::String(word(kind)));
        if let Some(reason) = reason {
            props.insert("reason".into(), serde_json::Value::String(reason));
        }
        let props = serde_json::Value::Object(props);
        validate_props(RelayActionKind::Released, &props)
            .map_err(|e| RelayError::Internal(format!("release props: {}", e.message)))?;
        sqlx_core::query::query(
            "insert into relay.actions
               (user_id, id, crew_id, task_id, lane_id, kind, round, phase, props, created_at)
             values ($1, $2, $3, $4, $5, 'released'::relay.action_kind, $6,
                     $7::relay.task_phase, $8, $9)",
        )
        .bind(user_id)
        .bind(new_id())
        .bind(task_crew)
        .bind(task_id)
        .bind(lane_id)
        .bind(round)
        .bind(phase.as_str())
        .bind(props)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(RelayReleaseOutput { task_id, kind, state: next })
    }

    /// Save an in-turn checkpoint (F07): the holder of a working or rework
    /// task merges `current_step`/`notes` into `tasks.checkpoint`, posts
    /// each step through the F8 path, and writes a `checkpointed` action.
    /// Nothing moves. Steps go first: a bad step refuses the whole save
    /// before anything merges. Returns the stamp.
    pub async fn relay_checkpoint_task(
        &self,
        user_id: Uuid,
        lane_id: Uuid,
        task_id: Uuid,
        input: RelayCheckpointInput,
    ) -> Result<RelayCheckpointOutput, RelayError> {
        if let Some(step) = input.current_step.as_deref() {
            check_summary(step, "current_step")?;
        }
        if let Some(notes) = input.notes.as_deref() {
            check_summary(notes, "notes")?;
        }
        self.relay_start_if_assigned(user_id, lane_id, task_id).await?;
        let task: Option<(Uuid, Option<Uuid>, String, i32, String)> =
            sqlx_core::query_as::query_as(
                "select crew_id, lane_id, state::text, round, phase::text
                 from relay.tasks where user_id = $1 and id = $2",
            )
            .bind(user_id)
            .bind(task_id)
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?;
        let Some((crew_id, holder, state, round, phase)) = task else {
            return Err(RelayError::NotFound("task not found".into()));
        };
        if holder != Some(lane_id) {
            return Err(RelayError::Forbidden("only the holder checkpoints".into()));
        }
        let cur = parse_state(&state)?;
        if !matches!(cur, RelayTaskState::Working | RelayTaskState::Rework) {
            return Err(RelayError::Conflict(format!("cannot checkpoint a {} task", word(cur))));
        }
        let mut steps = Vec::with_capacity(input.steps.len());
        for step in input.steps {
            steps.push(self.relay_post_step(user_id, lane_id, task_id, step).await?);
        }
        let mut patch = serde_json::Map::new();
        if let Some(step) = input.current_step {
            patch.insert("current_step".into(), serde_json::Value::String(step));
        }
        if let Some(notes) = input.notes {
            patch.insert("notes".into(), serde_json::Value::String(notes));
        }
        let patch = serde_json::Value::Object(patch);
        validate_props(RelayActionKind::Checkpointed, &patch)
            .map_err(|e| RelayError::Internal(format!("checkpoint props: {}", e.message)))?;
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        Self::relay_hold_lane_crew(&mut tx, user_id, lane_id).await?;
        let stamp: DateTime<Utc> = sqlx_core::query_scalar::query_scalar(
            "update relay.tasks set checkpoint = checkpoint || $1
             where user_id = $2 and id = $3
             returning current_timestamp",
        )
        .bind(&patch)
        .bind(user_id)
        .bind(task_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_err)?;
        sqlx_core::query::query(
            "insert into relay.actions
               (user_id, id, crew_id, task_id, lane_id, kind, round, phase, props, created_at)
             values ($1, $2, $3, $4, $5, 'checkpointed'::relay.action_kind, $6,
                     $7::relay.task_phase, $8, $9)",
        )
        .bind(user_id)
        .bind(new_id())
        .bind(crew_id)
        .bind(task_id)
        .bind(lane_id)
        .bind(round)
        .bind(phase.as_str())
        .bind(patch)
        .bind(stamp)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(RelayCheckpointOutput { checkpointed_at: stamp, steps })
    }

    /// Merge an approved task (coordinator only): approved → done with the
    /// `merged` action and `completed_at` — one transaction.
    pub async fn relay_merge_task(
        &self,
        user_id: Uuid,
        caller_lane: Uuid,
        task_id: Uuid,
        input: RelayMergeInput,
    ) -> Result<(), RelayError> {
        let crew_id = self.relay_crew_of_coordinator(user_id, caller_lane).await?;
        let task: Option<(Uuid, String, i32, String)> = sqlx_core::query_as::query_as(
            "select crew_id, state::text, round, phase::text from relay.tasks
             where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(task_id)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some((task_crew, state, round, phase)) = task else {
            return Err(RelayError::NotFound("task not found".into()));
        };
        if task_crew != crew_id {
            return Err(RelayError::NotFound("task not found".into()));
        }
        let cur = parse_state(&state)?;
        if cur != RelayTaskState::Approved {
            return Err(RelayError::Conflict(format!(
                "only approved tasks merge, not {}",
                word(cur)
            )));
        }
        check_summary(&input.note, "note")?;
        let gates: Vec<serde_json::Value> = input
            .gates
            .iter()
            .map(|g| {
                let mut gate = serde_json::Map::from_iter([
                    ("cmd".to_owned(), serde_json::Value::String(g.cmd.clone())),
                    ("exit".to_owned(), serde_json::Value::from(g.exit)),
                ]);
                if let Some(counts) = &g.counts {
                    gate.insert("counts".into(), serde_json::Value::String(counts.clone()));
                }
                serde_json::Value::Object(gate)
            })
            .collect();
        let props = serde_json::json!({
            "commits": input.commits,
            "into": input.into,
            "gates": gates,
        });
        validate_props(RelayActionKind::Merged, &props)
            .map_err(|e| RelayError::Validation(e.message))?;
        let next = transition(cur, TaskEvent::Merged)
            .map_err(|_| RelayError::Conflict("task cannot merge".into()))?;
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        // Only from the state it read: a task a racing writer moved on (a
        // person's cancel_run) is refused, not overwritten.
        let merged = sqlx_core::query::query(
            "update relay.tasks set state = $1::relay.task_state,
                    completed_at = current_timestamp,
                    state_changed_at = current_timestamp
             where user_id = $2 and id = $3 and state = $4::relay.task_state",
        )
        .bind(word(next))
        .bind(user_id)
        .bind(task_id)
        .bind(word(cur))
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        if merged.rows_affected() == 0 {
            return Err(RelayError::Conflict("task changed state; merge again".into()));
        }
        sqlx_core::query::query(
            "insert into relay.actions
               (user_id, id, crew_id, task_id, lane_id, kind, round, phase,
                body_md, props)
             values ($1, $2, $3, $4, $5, 'merged'::relay.action_kind, $6,
                     $7::relay.task_phase, $8, $9)",
        )
        .bind(user_id)
        .bind(new_id())
        .bind(crew_id)
        .bind(task_id)
        .bind(caller_lane)
        .bind(round)
        .bind(phase)
        .bind(input.note.as_str())
        .bind(props)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(())
    }

    /// Cancel a task (coordinator only, F3): the run-01 orphans — planned
    /// tasks sitting `assigned` with NULL lane, and interrupted tasks whose
    /// holder unregistered — leave the board instead of lingering. Cancels
    /// from anything but done/cancelled (the machine's `Cancelled` event);
    /// a live holder is a 409. The lane id stays on the task (merge's
    /// precedent) and no action row is written: one coordinator per crew,
    /// so the canceller is implicit, and `state_changed_at` stamps the
    /// when (plan's precedent). Cancelled tasks never re-offer: assign's
    /// state gate and the sweeper's predicates exclude them by
    /// construction.
    pub async fn relay_cancel_task(
        &self,
        user_id: Uuid,
        caller_lane: Uuid,
        task_id: Uuid,
    ) -> Result<RelayCancelOutput, RelayError> {
        let crew_id = self.relay_crew_of_coordinator(user_id, caller_lane).await?;
        let task: Option<(Uuid, Option<Uuid>, String)> = sqlx_core::query_as::query_as(
            "select crew_id, lane_id, state::text from relay.tasks
             where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(task_id)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some((task_crew, task_lane, state)) = task else {
            return Err(RelayError::NotFound("task not found".into()));
        };
        if task_crew != crew_id {
            return Err(RelayError::NotFound("task not found".into()));
        }
        let cur = parse_state(&state)?;
        let next = transition(cur, TaskEvent::Cancelled)
            .map_err(|_| RelayError::Conflict(format!("cannot cancel a {} task", word(cur))))?;
        if let Some(holder) = task_lane {
            let unregistered: Option<Option<DateTime<Utc>>> =
                sqlx_core::query_scalar::query_scalar(
                    "select unregistered_at from relay.lanes where id = $1",
                )
                .bind(holder)
                .fetch_optional(self.pool())
                .await
                .map_err(db_err)?;
            // A missing holder row is unreachable (the task FK holds it),
            // but an orphan cancels rather than wedges: only a live lane
            // blocks.
            if matches!(unregistered, Some(None)) {
                return Err(RelayError::Conflict("task is held by a live lane".into()));
            }
        }
        // Only from the state and holder it read: a task a racing writer
        // moved on (a merge that ended it) is refused, not overwritten.
        let cancelled = sqlx_core::query::query(
            "update relay.tasks set state = $1::relay.task_state,
                    blocked_from_state = null,
                    state_changed_at = current_timestamp
             where user_id = $2 and id = $3 and state = $4::relay.task_state
               and lane_id is not distinct from $5",
        )
        .bind(word(next))
        .bind(user_id)
        .bind(task_id)
        .bind(word(cur))
        .bind(task_lane)
        .execute(self.pool())
        .await
        .map_err(db_err)?;
        if cancelled.rows_affected() == 0 {
            return Err(RelayError::Conflict("task changed state; cancel again".into()));
        }
        Ok(RelayCancelOutput { task_id, state: next })
    }

    /// Hand a held task to another lane (coordinator only, F1): a task
    /// sitting `working`, `in_review`, or `rework` leaves its holder
    /// `assigned` on the new lane with a fresh round. The new round
    /// re-briefs from the prior `assigned` action (the ownership and
    /// acceptance of the pickle jar travel with the task, not the lane),
    /// and a `handed_over` event names both lanes so the timeline shows
    /// the move. Everything else is a 409: states outside the held three
    /// (terminal included — handover pulls force mid-turn, it is not a
    /// resurrection route), the current holder, a dead or foreign lane,
    /// a lane reviewing this task, and a busy lane (assign's unique
    /// catches the race).
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site (assign's precedent).
    #[allow(clippy::type_complexity)]
    pub async fn relay_handover_task(
        &self,
        user_id: Uuid,
        caller_lane: Uuid,
        task_id: Uuid,
        input: RelayHandoverInput,
    ) -> Result<RelayHandoverOutput, RelayError> {
        let crew_id = self.relay_crew_of_coordinator(user_id, caller_lane).await?;
        check_summary(&input.note, "note")?;
        let to_lane = input.to_lane;
        let note = input.note.as_str();
        // owned_paths/acceptance read nullable: assign always writes them,
        // but a hand-built row heals with empties instead of wedging.
        let task: Option<(
            Uuid,
            Option<Uuid>,
            String,
            i32,
            String,
            String,
            Option<Vec<String>>,
            Option<Vec<String>>,
            Option<Uuid>,
        )> = sqlx_core::query_as::query_as(
            "select crew_id, lane_id, state::text, round, title, phase::text,
                        owned_paths, acceptance, review_claimed_by
                 from relay.tasks where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(task_id)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some((task_crew, task_lane, state, round, title, phase, owned, accept, reviewer)) =
            task
        else {
            return Err(RelayError::NotFound("task not found".into()));
        };
        let (owned, accept) = (owned.unwrap_or_default(), accept.unwrap_or_default());
        if task_crew != crew_id {
            return Err(RelayError::NotFound("task not found".into()));
        }
        let from_lane = task_lane
            .ok_or_else(|| RelayError::Conflict("task has no holder to hand over from".into()))?;
        if to_lane == from_lane {
            return Err(RelayError::Conflict("task is already on that lane".into()));
        }
        let cur = parse_state(&state)?;
        // Interrupted stays the sweeper's re-offer job (brief §B): the
        // machine would 409 anyway, but the message names the way out.
        if cur == RelayTaskState::Interrupted {
            return Err(RelayError::Conflict(
                "cannot hand over an interrupted task (the sweeper re-offers it)".into(),
            ));
        }
        let next = transition(cur, TaskEvent::HandedOver)
            .map_err(|_| RelayError::Conflict(format!("cannot hand over a {state} task")))?;
        // The destination lane: foreign lanes are a 404-shaped 409 (the
        // crew is the caller's own; the task side already 404s), and a
        // dead or lapsed lease refuses.
        let dest: Option<(String, Uuid)> = sqlx_core::query_as::query_as(
            "select code, crew_id from relay.lanes where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(to_lane)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some((to_code, dest_crew)) = dest else {
            return Err(RelayError::Conflict("destination lane not found".into()));
        };
        if dest_crew != crew_id {
            return Err(RelayError::Conflict("destination lane is in another crew".into()));
        }
        // Liveness is the lease row's call (the picker's precedent): a
        // granted lane lease past now.
        let live: bool = sqlx_core::query_scalar::query_scalar(
            "select exists(select 1 from relay.leases
             where lane_id = $1 and kind = 'lane' and state = 'granted'
               and expires_at > current_timestamp)",
        )
        .bind(to_lane)
        .fetch_one(self.pool())
        .await
        .map_err(db_err)?;
        if !live {
            return Err(RelayError::Conflict("destination lane lease is not live".into()));
        }
        // The lane holding the review claim: handing a task to its own
        // reviewer collapses the two ends of the review (the claim clears
        // on the move, so only the current claim guards).
        if reviewer == Some(to_lane) {
            return Err(RelayError::Conflict("destination lane is reviewing this task".into()));
        }
        // The prior brief: the latest `assigned` action's body plus its
        // docs (a held task was assigned once, but a hand-built row heals
        // instead of wedging).
        let prior: Option<(String, serde_json::Value)> = sqlx_core::query_as::query_as(
            "select body_md, props from relay.actions
             where user_id = $1 and task_id = $2 and kind = 'assigned'::relay.action_kind
             order by created_at desc limit 1",
        )
        .bind(user_id)
        .bind(task_id)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let (prior_brief, prior_docs) = match prior {
            Some((body, props)) => {
                let docs =
                    props.get("docs").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                (body, serde_json::Value::Array(docs))
            }
            None => (
                format!("Task: {title} ({phase}, round {})", round + 1),
                serde_json::Value::Array(vec![]),
            ),
        };
        let from_code: Option<String> = sqlx_core::query_scalar::query_scalar(
            "select code from relay.lanes where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(from_lane)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let from_code = from_code.unwrap_or_else(|| from_lane.to_string());
        let new_round = round + 1;
        // An absent note defaults to the move itself (the route's `note`
        // is optional; the event body always says what happened).
        let header = format!("Handed over from {from_code} ({state}, round {round}) to {to_code}.");
        let note_text = if note.trim().is_empty() { header.clone() } else { note.to_string() };
        let brief = format!("{header}\n\n{note_text}\n\n{prior_brief}");
        // The re-brief carries the task's own ownership plus the prior
        // round's docs (validated before the write: a hand-built row with
        // unshaped columns fails fast instead of half-moving).
        let props = serde_json::json!({
            "docs": prior_docs,
            "owned_paths": owned.clone(),
            "acceptance": accept.clone(),
        });
        validate_props(RelayActionKind::Assigned, &props)
            .map_err(|e| RelayError::Internal(format!("handover props: {}", e.message)))?;
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        Self::relay_hold_lane_crew(&mut tx, user_id, caller_lane).await?;
        // The holder and state were read before the crew row was held: a
        // task a close interrupted meanwhile is refused, not moved.
        let task_update = sqlx_core::query::query(
            "update relay.tasks set lane_id = $1, phase = $2::relay.task_phase,
                    state = $3::relay.task_state, round = $4,
                    review_claimed_by = null, review_claimed_at = null,
                    owned_paths = $5, acceptance = $6,
                    assigned_at = current_timestamp, state_changed_at = current_timestamp
             where user_id = $7 and id = $8 and lane_id = $9 and state = $10::relay.task_state",
        )
        .bind(to_lane)
        .bind(phase.as_str())
        .bind(word(next))
        .bind(new_round)
        .bind(owned)
        .bind(accept)
        .bind(user_id)
        .bind(task_id)
        .bind(from_lane)
        .bind(state.as_str())
        .execute(&mut *tx)
        .await;
        match task_update {
            Err(e) if is_unique_violation(&e) => {
                return Err(RelayError::Conflict("lane is already busy".into()));
            }
            Err(e) => return Err(db_err(e)),
            Ok(moved) if moved.rows_affected() == 0 => {
                return Err(RelayError::Conflict("task changed state; hand over again".into()));
            }
            Ok(_) => {}
        }
        sqlx_core::query::query(
            "insert into relay.actions
               (user_id, id, crew_id, task_id, lane_id, kind, round, phase,
                body_md, props)
             values ($1, $2, $3, $4, $5, 'assigned'::relay.action_kind, $6,
                     $7::relay.task_phase, $8, $9)",
        )
        .bind(user_id)
        .bind(new_id())
        .bind(crew_id)
        .bind(task_id)
        .bind(to_lane)
        .bind(new_round)
        .bind(phase.as_str())
        .bind(brief.as_str())
        .bind(props)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        let event = serde_json::json!({
            "from_lane": from_lane.to_string(),
            "from_state": state,
            "to_lane": to_lane.to_string(),
        });
        validate_props(RelayActionKind::HandedOver, &event)
            .map_err(|e| RelayError::Internal(format!("handover event: {}", e.message)))?;
        sqlx_core::query::query(
            "insert into relay.actions
               (user_id, id, crew_id, task_id, lane_id, kind, round, phase,
                body_md, props)
             values ($1, $2, $3, $4, $5, 'handed_over'::relay.action_kind, $6,
                     $7::relay.task_phase, $8, $9)",
        )
        .bind(user_id)
        .bind(new_id())
        .bind(crew_id)
        .bind(task_id)
        .bind(to_lane)
        .bind(new_round)
        .bind(phase.as_str())
        .bind(note_text.as_str())
        .bind(event)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(RelayHandoverOutput { task_id, state: next, round: new_round })
    }

    /// Post a checklist-step update (holder only, F8): the lane narrates
    /// its turn step by step (`open` → `done`, or `skipped` with a
    /// reason). Steps live on the task as a flat jsonb checklist in
    /// insertion order; the task view serves them as-is and the screen
    /// renders the checklist. Only the holding lane posts, only while
    /// `working` or `rework` (steps describe the work turn — reporting
    /// moves on). Done/skipped never reopen (re-posting the same state
    /// is a no-op); a new turn posts a new key.
    pub async fn relay_post_step(
        &self,
        user_id: Uuid,
        caller_lane: Uuid,
        task_id: Uuid,
        input: RelayStepInput,
    ) -> Result<RelayStepOutput, RelayError> {
        let key = input.key.trim();
        if key.is_empty() {
            return Err(RelayError::Validation("step key is empty".into()));
        }
        if key.len() > 120 {
            return Err(RelayError::Validation(format!(
                "step key too long: {} > 120 chars",
                key.len()
            )));
        }
        if input.title.trim().is_empty() {
            return Err(RelayError::Validation("step title is empty".into()));
        }
        check_summary(&input.title, "title")?;
        let reason = match (&input.state, input.reason.as_deref()) {
            (RelayStepState::Skipped, Some(r)) if !r.trim().is_empty() => {
                check_summary(r, "reason")?;
                Some(r.to_string())
            }
            (RelayStepState::Skipped, _) => {
                return Err(RelayError::Validation("a skipped step needs a reason".into()));
            }
            (_, Some(r)) if !r.trim().is_empty() => {
                return Err(RelayError::Validation("only a skipped step carries a reason".into()));
            }
            _ => None,
        };
        self.relay_start_if_assigned(user_id, caller_lane, task_id).await?;
        let task: Option<(Option<Uuid>, String, serde_json::Value)> =
            sqlx_core::query_as::query_as(
                "select lane_id, state::text, steps from relay.tasks
                 where user_id = $1 and id = $2",
            )
            .bind(user_id)
            .bind(task_id)
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?;
        let Some((task_lane, state, stored)) = task else {
            return Err(RelayError::NotFound("task not found".into()));
        };
        if task_lane != Some(caller_lane) {
            return Err(RelayError::Forbidden("only the holder posts steps".into()));
        }
        let cur = parse_state(&state)?;
        if !matches!(cur, RelayTaskState::Working | RelayTaskState::Rework) {
            return Err(RelayError::Conflict(format!("cannot post steps to a {state} task")));
        }
        let next = word(input.state);
        let now: DateTime<Utc> = sqlx_core::query_scalar::query_scalar("select current_timestamp")
            .fetch_one(self.pool())
            .await
            .map_err(db_err)?;
        let stamp = iso(now);
        let stored_reason =
            reason.clone().map(serde_json::Value::String).unwrap_or(serde_json::Value::Null);
        let mut steps = stored.as_array().cloned().unwrap_or_default();
        let created = !steps.iter().any(|s| s.get("key").and_then(|v| v.as_str()) == Some(key));
        if let Some(existing) =
            steps.iter_mut().find(|s| s.get("key").and_then(|v| v.as_str()) == Some(key))
        {
            let prev = existing.get("state").and_then(|v| v.as_str()).unwrap_or("open");
            if prev != next && prev != "open" {
                return Err(RelayError::Conflict(format!("step '{key}' is already {prev}")));
            }
            existing["title"] = serde_json::Value::String(input.title.clone());
            existing["state"] = serde_json::Value::String(next);
            existing["reason"] = stored_reason;
            existing["updated_at"] = serde_json::Value::String(stamp.clone());
        } else {
            steps.push(serde_json::json!({
                "key": key,
                "title": input.title.clone(),
                "state": next,
                "reason": stored_reason,
                "updated_at": stamp.clone(),
            }));
        }
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        sqlx_core::query::query("update relay.tasks set steps = $1 where user_id = $2 and id = $3")
            .bind(serde_json::Value::Array(steps))
            .bind(user_id)
            .bind(task_id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(RelayStepOutput {
            key: key.to_string(),
            title: input.title,
            state: input.state,
            reason,
            updated_at: stamp,
            created,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pg_store::relay::test_support::{
        close_holding_crew, count, fx_floating_review, fx_item, fx_lane, fx_lease, fx_task,
        fx_two_crews, kind_count, lane_write_racing_a_close, release, report_input, secret_summary,
        some_session_waits_on_a_lock, t0, task_state, u1, u2, v7, write_racing_a_task_move,
    };
    use serde_json::json;

    // ── plan_item ──

    fn plan_input(item_id: Option<Uuid>) -> RelayPlanInput {
        RelayPlanInput {
            item_id,
            title: None,
            phase: RelayTaskPhase::Tests,
            repo_key: None,
            workspace_id: None,
        }
    }

    #[tokio::test]
    async fn plan_from_backlog_item_mints_a_ready_task() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, _, _, _) = fx_two_crews(&pg).await;
        let item = v7(0x51);
        fx_item(&pg, u1(), item, "backlog", Some("github.com/o/r"), Some(1)).await;
        let out = pg.relay_plan_item(u1(), a1, plan_input(Some(item))).await.unwrap();
        let (lane, state, round, title, repo, crew): (
            Option<Uuid>,
            String,
            i32,
            String,
            String,
            Uuid,
        ) = sqlx_core::query_as::query_as(
            "select lane_id, state::text, round, title, repo_key, crew_id from relay.tasks where id = $1",
        )
        .bind(out.task_id)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        // The task joins the caller lane's crew (items aren't crew-scoped)
        // and lands in the pool: ready, no lane.
        assert_eq!(crew, c1);
        assert_eq!(lane, None);
        assert_eq!(state, "ready");
        assert_eq!(round, 1);
        assert_eq!(title, "Item");
        assert_eq!(repo, "github.com/o/r");
        let item_state: String = sqlx_core::query_scalar::query_scalar(
            "select state::text from relay.items where id = $1",
        )
        .bind(item)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(item_state, "planned");
    }

    #[tokio::test]
    async fn plan_repo_less_item_needs_repo_key() {
        let pg = PgStore::test_store().await;
        let (_, _, a1, _, _, _) = fx_two_crews(&pg).await;
        let item = v7(0x52);
        fx_item(&pg, u1(), item, "triage", None, None).await;
        // A manual item may name no repository; a task may not.
        let err = pg.relay_plan_item(u1(), a1, plan_input(Some(item))).await.unwrap_err();
        assert!(matches!(err, RelayError::Validation(_)), "{err:?}");
        assert_eq!(count(&pg, "tasks").await, 0);
        let mut input = plan_input(Some(item));
        input.repo_key = Some("github.com/o/r".into());
        let out = pg.relay_plan_item(u1(), a1, input).await.unwrap();
        let repo: String =
            sqlx_core::query_scalar::query_scalar("select repo_key from relay.tasks where id = $1")
                .bind(out.task_id)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(repo, "github.com/o/r");
    }

    // ── Fix gate F2: repo_key is required (empty rejected) ──

    #[tokio::test]
    async fn plan_empty_repo_key_rejected() {
        // An explicit empty repo_key is always a caller bug: rejected
        // even when the item names a repository (never silently
        // inherited over, never stored).
        let pg = PgStore::test_store().await;
        let (_, _, a1, _, _, _) = fx_two_crews(&pg).await;
        let mut input = plan_input(None);
        input.title = Some("Manual".into());
        input.repo_key = Some("".into());
        let err = pg.relay_plan_item(u1(), a1, input).await.unwrap_err();
        match err {
            RelayError::Validation(m) => assert_eq!(m, "repo_key must not be empty"),
            other => panic!("wrong error: {other:?}"),
        }
        let item = v7(0x54);
        fx_item(&pg, u1(), item, "backlog", Some("github.com/o/r"), None).await;
        let mut input = plan_input(Some(item));
        input.repo_key = Some("   ".into());
        let err = pg.relay_plan_item(u1(), a1, input).await.unwrap_err();
        match err {
            RelayError::Validation(m) => assert_eq!(m, "repo_key must not be empty"),
            other => panic!("wrong error: {other:?}"),
        }
        assert_eq!(count(&pg, "tasks").await, 0);
    }

    #[tokio::test]
    async fn plan_manual_task_without_item() {
        let pg = PgStore::test_store().await;
        let (_, _, a1, _, _, _) = fx_two_crews(&pg).await;
        let mut input = plan_input(None);
        input.title = Some("Manual".into());
        input.repo_key = Some("github.com/o/r".into());
        let out = pg.relay_plan_item(u1(), a1, input).await.unwrap();
        assert_eq!(task_state(&pg, out.task_id).await, "ready");
    }

    #[tokio::test]
    async fn plan_refuses_contributor_unknown_and_closed() {
        let pg = PgStore::test_store().await;
        let (_, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let item = v7(0x53);
        fx_item(&pg, u1(), item, "backlog", Some("github.com/o/r"), None).await;
        // Contributors don't plan.
        let mut input = plan_input(Some(item));
        input.title = Some("X".into());
        input.repo_key = Some("github.com/o/r".into());
        let err = pg.relay_plan_item(u1(), a2, input).await.unwrap_err();
        assert!(matches!(err, RelayError::Forbidden(_)), "{err:?}");
        // Unknown item.
        let err = pg.relay_plan_item(u1(), a1, plan_input(Some(v7(0x99)))).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
        // A closed item is done being planned.
        sqlx_core::query::query("update relay.items set state = 'closed' where id = $1")
            .bind(item)
            .execute(pg.pool())
            .await
            .unwrap();
        let err = pg.relay_plan_item(u1(), a1, plan_input(Some(item))).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        assert_eq!(count(&pg, "tasks").await, 0);
    }

    // ── assign_task ──

    fn assign_input(to_lane: Uuid) -> RelayAssignInput {
        RelayAssignInput {
            to_lane,
            title: "Diagrams header".into(),
            phase: RelayTaskPhase::Tests,
            ticket: None,
            tags: vec![],
            brief_summary: "Do the header.".into(),
            brief_docs: vec![],
            acceptance: vec!["green".into()],
            owned_paths: vec!["app/**".into()],
            deps: vec![],
            resources: vec![],
            lane_title: None,
            now: t0(),
        }
    }

    #[tokio::test]
    async fn assign_hands_task_freezes_brief_sets_lane_title() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x71);
        fx_task(&pg, u1(), t, c1, None, "ready", "tests", 1).await;
        let mut input = assign_input(a2);
        input.lane_title = Some("Diagrams".into());
        let out = pg.relay_assign_task(u1(), a1, t, input).await.unwrap();
        assert_eq!((out.task_id, out.round, out.state), (t, 1, RelayTaskState::Assigned));
        let lane: Uuid =
            sqlx_core::query_scalar::query_scalar("select lane_id from relay.tasks where id = $1")
                .bind(t)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(lane, a2);
        // The brief freezes into the assigned action, props carry the lists.
        let (body, props): (Option<String>, serde_json::Value) = sqlx_core::query_as::query_as(
            "select body_md, props from relay.actions where kind = 'assigned'",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(body.as_deref(), Some("Do the header."));
        assert_eq!(props["acceptance"], json!(["green"]));
        assert_eq!(props["owned_paths"], json!(["app/**"]));
        // First assign names the lane's objective.
        let title: Option<String> =
            sqlx_core::query_scalar::query_scalar("select title from relay.lanes where id = $1")
                .bind(a2)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(title.as_deref(), Some("Diagrams"));
    }

    #[tokio::test]
    async fn assign_refuses_busy_terminal_and_strangers() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let busy = v7(0x72);
        fx_task(&pg, u1(), busy, c1, Some(a2), "working", "tests", 1).await;
        // Already on a lane: re-assigning elsewhere is a conflict…
        let err = pg.relay_assign_task(u1(), a1, busy, assign_input(a1)).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        // …unknown lanes and tasks are not found…
        let free = v7(0x73);
        fx_task(&pg, u1(), free, c1, None, "ready", "tests", 1).await;
        let err = pg.relay_assign_task(u1(), a1, free, assign_input(v7(0x99))).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
        let err = pg.relay_assign_task(u1(), a1, v7(0x98), assign_input(a2)).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
        // …a contributor can't assign…
        let err = pg.relay_assign_task(u1(), a2, free, assign_input(a2)).await.unwrap_err();
        assert!(matches!(err, RelayError::Forbidden(_)), "{err:?}");
        // …and a terminal task stays terminal (cancelled: the one terminal
        // state a pool task can reach without a lane).
        sqlx_core::query::query("update relay.tasks set state = 'cancelled' where id = $1")
            .bind(free)
            .execute(pg.pool())
            .await
            .unwrap();
        let err = pg.relay_assign_task(u1(), a1, free, assign_input(a2)).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        // Nothing assigned anything: no assigned actions anywhere.
        assert_eq!(count(&pg, "actions").await, 0);
    }

    // ── F5: assign needs a live lease ──

    #[tokio::test]
    async fn assign_refuses_dead_lease() {
        // Assigning onto an expired lease strands the task: the sweep only
        // interrupts leases it sees expire, and cancel/re-assign both refuse
        // while the lane row reads held — so the bar is at assign (F5).
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        sqlx_core::query::query("update relay.leases set expires_at = $1 where lane_id = $2")
            .bind(t0() - chrono::Duration::seconds(1))
            .bind(a2)
            .execute(pg.pool())
            .await
            .unwrap();
        let t = v7(0x76);
        fx_task(&pg, u1(), t, c1, None, "ready", "tests", 1).await;
        let err = pg.relay_assign_task(u1(), a1, t, assign_input(a2)).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        let lane: Option<Uuid> =
            sqlx_core::query_scalar::query_scalar("select lane_id from relay.tasks where id = $1")
                .bind(t)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(lane, None);
    }

    #[tokio::test]
    async fn assign_refuses_unregistered_lane() {
        // A lane that left holds no live lease either (released on the way
        // out): same bar, same conflict.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        pg.relay_unregister(a2).await.unwrap();
        let t = v7(0x77);
        fx_task(&pg, u1(), t, c1, None, "ready", "tests", 1).await;
        let err = pg.relay_assign_task(u1(), a1, t, assign_input(a2)).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
    }

    #[tokio::test]
    async fn assign_accepts_a_ready_task_and_stamps_assigned_at() {
        // Queue cutover: plan mints `ready` (the pool); the coordinator's
        // assign takes a pool task onto a lane (ready → assigned) and stamps
        // assigned_at, which is null until then.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x78);
        fx_task(&pg, u1(), t, c1, None, "ready", "tests", 1).await;
        let out = pg.relay_assign_task(u1(), a1, t, assign_input(a2)).await.unwrap();
        assert_eq!((out.task_id, out.round, out.state), (t, 1, RelayTaskState::Assigned));
        let (lane, assigned_at): (Option<Uuid>, Option<DateTime<Utc>>) =
            sqlx_core::query_as::query_as(
                "select lane_id, assigned_at from relay.tasks where id = $1",
            )
            .bind(t)
            .fetch_one(pg.pool())
            .await
            .unwrap();
        assert_eq!(lane, Some(a2));
        assert!(assigned_at.is_some(), "assign stamps assigned_at");
    }

    #[tokio::test]
    async fn assign_second_active_task_conflicts_not_500() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let first = v7(0x74);
        fx_task(&pg, u1(), first, c1, Some(a2), "working", "tests", 1).await;
        let second = v7(0x75);
        fx_task(&pg, u1(), second, c1, None, "ready", "tests", 1).await;
        // One active task per lane: the DB unique surfaces as 409, never 500.
        let err = pg.relay_assign_task(u1(), a1, second, assign_input(a2)).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        let lane: Option<Uuid> =
            sqlx_core::query_scalar::query_scalar("select lane_id from relay.tasks where id = $1")
                .bind(second)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(lane, None);
    }

    #[tokio::test]
    async fn assign_approved_new_phase_advances_q11() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x77);
        fx_task(&pg, u1(), t, c1, Some(a2), "approved", "tests", 2).await;
        // Same phase: nothing to advance.
        let err = pg.relay_assign_task(u1(), a1, t, assign_input(a2)).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        // Next phase: back to working, new round.
        let mut input = assign_input(a2);
        input.phase = RelayTaskPhase::Impl;
        let out = pg.relay_assign_task(u1(), a1, t, input).await.unwrap();
        assert_eq!(out.state, RelayTaskState::Working);
        assert_eq!(out.round, 3);
        let round: i32 =
            sqlx_core::query_scalar::query_scalar("select round from relay.tasks where id = $1")
                .bind(t)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(round, 3);
    }

    #[tokio::test]
    async fn report_moves_to_in_review_and_floats() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x83);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let out = pg.relay_report_task(u1(), a2, t, report_input()).await.unwrap();
        assert_eq!((out.state, out.round), (RelayTaskState::InReview, 1));
        // Queue cutover: nobody is picked — the review floats until a
        // lane claims it.
        let claimed_by: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
            "select review_claimed_by from relay.tasks where id = $1",
        )
        .bind(t)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(claimed_by, None);
        // The reported action: body is the summary, look_at rides props.
        let (body, props): (Option<String>, serde_json::Value) = sqlx_core::query_as::query_as(
            "select body_md, props from relay.actions where kind = 'reported'",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(body.as_deref(), Some("Wired the header."));
        assert_eq!(props["look_at"], "app/header");
    }

    #[tokio::test]
    async fn report_floats_the_review_and_clears_the_claim() {
        // Queue cutover: a full report moves the task to in_review with NO
        // reviewer named — the review floats on the queue for any non-author
        // lane to claim. A claim left over from the previous round (the
        // reviewer who sent it back) is cleared: the new round floats fresh.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x88);
        fx_task(&pg, u1(), t, c1, Some(a2), "rework", "tests", 2).await;
        sqlx_core::query::query(
            "update relay.tasks set review_claimed_by = $1, review_claimed_at = $2 where id = $3",
        )
        .bind(a1)
        .bind(t0())
        .bind(t)
        .execute(pg.pool())
        .await
        .unwrap();
        let mut input = report_input();
        input.round = 2;
        let out = pg.relay_report_task(u1(), a2, t, input).await.unwrap();
        assert_eq!((out.state, out.round), (RelayTaskState::InReview, 2));
        let (claimed_by, claimed_at): (Option<Uuid>, Option<DateTime<Utc>>) =
            sqlx_core::query_as::query_as(
                "select review_claimed_by, review_claimed_at from relay.tasks where id = $1",
            )
            .bind(t)
            .fetch_one(pg.pool())
            .await
            .unwrap();
        assert_eq!((claimed_by, claimed_at), (None, None), "the report floats");
    }

    #[tokio::test]
    async fn report_refuses_strangers_stale_and_turn_over() {
        let pg = PgStore::test_store().await;
        let (c1, c3, a1, a2, b1, _) = fx_two_crews(&pg).await;
        let t = v7(0x86);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        // Another lane's task (even the coordinator's own lane).
        let err = pg.relay_report_task(u1(), a1, t, report_input()).await.unwrap_err();
        assert!(matches!(err, RelayError::Forbidden(_)), "{err:?}");
        // Another user's task entirely.
        let tb = v7(0x87);
        fx_task(&pg, u2(), tb, c3, Some(b1), "working", "tests", 1).await;
        let err = pg.relay_report_task(u1(), a2, tb, report_input()).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
        // Stale round, wrong phase.
        let mut stale = report_input();
        stale.round = 2;
        let err = pg.relay_report_task(u1(), a2, t, stale).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        let mut phase = report_input();
        phase.phase = RelayTaskPhase::Impl;
        let err = pg.relay_report_task(u1(), a2, t, phase).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        // The turn is over (in review): a second report is refused. (`over`
        // sits on A1, which holds nothing — the one-active-worker unique
        // forbids a second active task on A2. An assigned task takes the
        // holder's report as its first write — the F01 pin.)
        let over = v7(0x88);
        fx_task(&pg, u1(), over, c1, Some(a1), "in_review", "tests", 1).await;
        let err = pg.relay_report_task(u1(), a1, over, report_input()).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        assert_eq!(count(&pg, "actions").await, 0);
    }

    #[tokio::test]
    async fn report_computes_outside_owned_and_keeps_nulls() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x89);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        sqlx_core::query::query("update relay.tasks set owned_paths = $1 where id = $2")
            .bind(vec!["app/**"])
            .bind(t)
            .execute(pg.pool())
            .await
            .unwrap();
        let mut input = report_input();
        input.files = vec![
            RelayFileInput { path: "app/a.ts".into(), added: 3, removed: 0 },
            RelayFileInput { path: "elsewhere/b.ts".into(), added: 1, removed: 1 },
        ];
        input.telemetry = json!({"tokens_in": 900000, "tokens_out": null, "compactions": null});
        pg.relay_report_task(u1(), a2, t, input).await.unwrap();
        let props: serde_json::Value = sqlx_core::query_scalar::query_scalar(
            "select props from relay.actions where kind = 'reported'",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(props["files"][0]["outside_owned"], false);
        assert_eq!(props["files"][1]["outside_owned"], true);
        // Telemetry nulls stay null — never 0, never dropped silently.
        assert_eq!(props["tokens_in"], 900000);
        assert_eq!(props["tokens_out"], serde_json::Value::Null);
        assert_eq!(props["compactions"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn report_rejects_long_and_leaking_summaries_atomically() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x8a);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let mut long = report_input();
        long.changed = "x".repeat(601);
        let err = pg.relay_report_task(u1(), a2, t, long).await.unwrap_err();
        assert!(matches!(err, RelayError::Validation(_)), "{err:?}");
        let mut leaked = report_input();
        leaked.changed = format!("see {}", secret_summary());
        let err = pg.relay_report_task(u1(), a2, t, leaked).await.unwrap_err();
        match err {
            RelayError::Validation(msg) => {
                assert!(msg.contains("github"), "{msg}");
                assert!(!msg.contains(&"a".repeat(40)), "kinds only: {msg}");
            }
            other => panic!("{other:?}"),
        }
        // Atomic: no action, no state change, no reviewer.
        assert_eq!(task_state(&pg, t).await, "working");
        assert_eq!(count(&pg, "actions").await, 0);
    }

    async fn task_row(pg: &PgStore, id: Uuid) -> (String, Option<Uuid>, Option<DateTime<Utc>>) {
        sqlx_core::query_as::query_as(
            "select state::text, lane_id, assigned_at from relay.tasks where id = $1",
        )
        .bind(id)
        .fetch_one(pg.pool())
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn claim_next_prioritizes_floating_reviews_over_ready_tasks() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let ready = v7(0xa1);
        fx_task(&pg, u1(), ready, c1, None, "ready", "tests", 1).await;
        let review = v7(0xa2);
        fx_floating_review(&pg, c1, a2, review).await;
        // A1: the review first (someone is waiting on it)…
        match pg.relay_claim_next(u1(), a1, t0()).await.unwrap() {
            RelayClaim::Review(r) => {
                assert_eq!(r.task_id, review);
                assert_eq!(r.author_lane_code, "L2");
                assert_eq!(r.summary, "Done.");
            }
            other => panic!("{other:?}"),
        }
        // …then the task (a review claim leaves the worker slot free)…
        match pg.relay_claim_next(u1(), a1, t0()).await.unwrap() {
            RelayClaim::Task(t) => {
                assert_eq!(t.task_id, ready);
                assert_eq!(t.deps_status, DepsStatus::Satisfied);
                assert!(t.unmet_deps.is_empty());
                assert_eq!(t.checkpoint, json!({}));
                assert_eq!(t.phase, RelayTaskPhase::Tests);
            }
            other => panic!("{other:?}"),
        }
        // …then nothing, which is not an error.
        assert!(matches!(pg.relay_claim_next(u1(), a1, t0()).await.unwrap(), RelayClaim::None));
        // The claim landed the task working on A1 at the fed clock; the
        // history holds both claims in order, the task claim with its props.
        assert_eq!(task_row(&pg, ready).await, ("working".into(), Some(a1), Some(t0())));
        let kinds: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "select kind::text from relay.actions where lane_id = $1 order by id",
        )
        .bind(a1)
        .fetch_all(pg.pool())
        .await
        .unwrap();
        assert_eq!(kinds, vec!["review_claimed".to_string(), "claimed".into()]);
        let props: serde_json::Value = sqlx_core::query_scalar::query_scalar(
            "select props from relay.actions where kind = 'claimed'",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(props["claim_type"], "task");
        assert_eq!(props["deps_status"], "satisfied");
    }

    #[tokio::test]
    async fn claim_next_never_offers_an_author_its_own_review() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let review = v7(0xa3);
        fx_floating_review(&pg, c1, a2, review).await;
        assert!(matches!(pg.relay_claim_next(u1(), a2, t0()).await.unwrap(), RelayClaim::None));
        assert!(matches!(
            pg.relay_claim_next(u1(), a1, t0()).await.unwrap(),
            RelayClaim::Review(_)
        ));
    }

    #[tokio::test]
    async fn claim_next_offers_unblocked_before_claim_early() {
        // Q2 is older but waits on Q1; Q1 goes first. Q2 then goes as an
        // early claim that names Q1 as unmet.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let (q1, q2) = (v7(0xa4), v7(0xa5));
        fx_task(&pg, u1(), q2, c1, None, "ready", "tests", 1).await;
        fx_task(&pg, u1(), q1, c1, None, "ready", "tests", 1).await;
        sqlx_core::query::query(
            "update relay.tasks set deps = array[$1]::uuid[], state_changed_at = $2 where id = $3",
        )
        .bind(q1)
        .bind(t0() - chrono::Duration::seconds(60))
        .bind(q2)
        .execute(pg.pool())
        .await
        .unwrap();
        match pg.relay_claim_next(u1(), a1, t0()).await.unwrap() {
            RelayClaim::Task(t) => assert_eq!(t.task_id, q1),
            other => panic!("{other:?}"),
        }
        match pg.relay_claim_next(u1(), a2, t0()).await.unwrap() {
            RelayClaim::Task(t) => {
                assert_eq!(t.task_id, q2);
                assert_eq!(t.deps_status, DepsStatus::EarlyClaimGated);
                assert_eq!(t.unmet_deps, vec![q1]);
            }
            other => panic!("{other:?}"),
        }
        let props: serde_json::Value = sqlx_core::query_scalar::query_scalar(
            "select props from relay.actions where kind = 'claimed' and task_id = $1",
        )
        .bind(q2)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(props["deps_status"], "early_claim_gated");
        assert_eq!(props["unmet_deps"][0], q1.to_string());
    }

    #[tokio::test]
    async fn claim_next_skips_locked_rows_under_two_concurrent_claims() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let only = v7(0xa6);
        fx_task(&pg, u1(), only, c1, None, "ready", "tests", 1).await;
        let (x, y) =
            tokio::join!(pg.relay_claim_next(u1(), a1, t0()), pg.relay_claim_next(u1(), a2, t0()));
        let wins =
            [x.unwrap(), y.unwrap()].iter().filter(|c| matches!(c, RelayClaim::Task(_))).count();
        assert_eq!(wins, 1, "exactly one lane takes the row");
        assert_eq!(count(&pg, "actions").await, 1);
    }

    #[tokio::test]
    async fn claim_next_skips_the_pool_for_a_busy_lane_but_still_offers_a_review() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let busy = v7(0xa7);
        fx_task(&pg, u1(), busy, c1, Some(a1), "working", "tests", 1).await;
        let ready = v7(0xa8);
        fx_task(&pg, u1(), ready, c1, None, "ready", "tests", 1).await;
        let review = v7(0xa9);
        fx_floating_review(&pg, c1, a2, review).await;
        assert!(matches!(
            pg.relay_claim_next(u1(), a1, t0()).await.unwrap(),
            RelayClaim::Review(_)
        ));
        assert!(matches!(pg.relay_claim_next(u1(), a1, t0()).await.unwrap(), RelayClaim::None));
        assert_eq!(task_state(&pg, ready).await, "ready");
    }

    #[tokio::test]
    async fn claim_next_refuses_a_paused_dead_or_unregistered_lane() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        fx_task(&pg, u1(), v7(0xaa), c1, None, "ready", "tests", 1).await;
        // Paused.
        pg.relay_report_limit_pause(
            a2,
            RelayLimitPauseInput { scope: RelayLimitScope::Daily, resumes_at: None, note: None },
            t0(),
        )
        .await
        .unwrap();
        let err = pg.relay_claim_next(u1(), a2, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        // Lapsed lease.
        sqlx_core::query::query("update relay.leases set expires_at = $1 where lane_id = $2")
            .bind(t0() - chrono::Duration::seconds(1))
            .bind(a1)
            .execute(pg.pool())
            .await
            .unwrap();
        let err = pg.relay_claim_next(u1(), a1, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        // Unregistered, and a stranger.
        pg.relay_unregister(a1).await.unwrap();
        let err = pg.relay_claim_next(u1(), a1, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Gone(_)), "{err:?}");
        let err = pg.relay_claim_next(u1(), v7(0x99), t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
        assert_eq!(count(&pg, "actions").await, 0, "nothing was claimed");
    }

    #[tokio::test]
    async fn claim_task_takes_a_named_ready_task_and_refuses_busy_and_non_ready() {
        let pg = PgStore::test_store().await;
        let (c1, c3, a1, a2, _, _) = fx_two_crews(&pg).await;
        let (q1, q2) = (v7(0xab), v7(0xac));
        fx_task(&pg, u1(), q1, c1, None, "ready", "tests", 1).await;
        fx_task(&pg, u1(), q2, c1, None, "ready", "impl", 1).await;
        let t = pg.relay_claim_task(u1(), a1, q1, t0()).await.unwrap();
        assert_eq!(
            (t.task_id, t.phase, t.deps_status),
            (q1, RelayTaskPhase::Tests, DepsStatus::Satisfied)
        );
        assert_eq!(task_row(&pg, q1).await, ("working".into(), Some(a1), Some(t0())));
        // Taken: no longer ready.
        let err = pg.relay_claim_task(u1(), a2, q1, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        // A1 is busy now.
        let err = pg.relay_claim_task(u1(), a1, q2, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        // Another crew's task is not found.
        let theirs = v7(0xad);
        fx_task(&pg, u2(), theirs, c3, None, "ready", "tests", 1).await;
        let err = pg.relay_claim_task(u1(), a2, theirs, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
    }

    #[tokio::test]
    async fn release_returns_a_task_to_the_pool_and_a_review_to_the_float() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xae);
        fx_task(&pg, u1(), t, c1, None, "ready", "tests", 1).await;
        pg.relay_claim_task(u1(), a1, t, t0()).await.unwrap();
        sqlx_core::query::query(
            "update relay.tasks set checkpoint = '{\"current_step\": \"clippy\"}' where id = $1",
        )
        .bind(t)
        .execute(pg.pool())
        .await
        .unwrap();
        // Not the holder: refused.
        let err = pg.relay_release_task(release(a2, t, None)).await.unwrap_err();
        assert!(matches!(err, RelayError::Forbidden(_)), "{err:?}");
        // The holder gives it back: ready, off the lane (assigned_at goes
        // with the lane), checkpoint kept.
        let out = pg.relay_release_task(release(a1, t, Some("context full"))).await.unwrap();
        assert_eq!(
            (out.task_id, out.kind, out.state),
            (t, ReleaseKind::Task, RelayTaskState::Ready)
        );
        assert_eq!(task_row(&pg, t).await, ("ready".into(), None, None));
        let checkpoint: serde_json::Value = sqlx_core::query_scalar::query_scalar(
            "select checkpoint from relay.tasks where id = $1",
        )
        .bind(t)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(checkpoint["current_step"], "clippy");
        let props: serde_json::Value = sqlx_core::query_scalar::query_scalar(
            "select props from relay.actions where kind = 'released' and task_id = $1",
        )
        .bind(t)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(props, json!({"kind": "task", "reason": "context full"}));
        // A review claim goes back to the float.
        let review = v7(0xaf);
        fx_floating_review(&pg, c1, a2, review).await;
        pg.relay_claim_review(u1(), a1, review, t0()).await.unwrap();
        let out = pg.relay_release_task(release(a1, review, None)).await.unwrap();
        assert_eq!((out.kind, out.state), (ReleaseKind::Review, RelayTaskState::InReview));
        let claimed_by: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
            "select review_claimed_by from relay.tasks where id = $1",
        )
        .bind(review)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(claimed_by, None);
        // Nobody holds a pool task: releasing it is refused.
        let err = pg.relay_release_task(release(a1, t, None)).await.unwrap_err();
        assert!(matches!(err, RelayError::Forbidden(_)), "{err:?}");
    }

    #[tokio::test]
    async fn checkpoint_merges_into_the_task_and_moves_nothing() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xb0);
        fx_task(&pg, u1(), t, c1, Some(a1), "working", "tests", 1).await;
        sqlx_core::query::query(
            "update relay.tasks set checkpoint = '{\"files\": [\"a.rs\"]}' where id = $1",
        )
        .bind(t)
        .execute(pg.pool())
        .await
        .unwrap();
        let input = RelayCheckpointInput {
            current_step: Some("clippy".into()),
            notes: Some("3 warnings left".into()),
            steps: vec![RelayStepInput {
                key: "ddl".into(),
                title: "Apply DDL".into(),
                state: RelayStepState::Done,
                reason: None,
            }],
        };
        // Not the holder: refused, nothing written.
        let err = pg.relay_checkpoint_task(u1(), a2, t, input.clone()).await.unwrap_err();
        assert!(matches!(err, RelayError::Forbidden(_)), "{err:?}");
        let out = pg.relay_checkpoint_task(u1(), a1, t, input.clone()).await.unwrap();
        assert!(out.checkpointed_at <= Utc::now());
        let (state, checkpoint, steps): (String, serde_json::Value, serde_json::Value) =
            sqlx_core::query_as::query_as(
                "select state::text, checkpoint, steps from relay.tasks where id = $1",
            )
            .bind(t)
            .fetch_one(pg.pool())
            .await
            .unwrap();
        assert_eq!(state, "working");
        assert_eq!(
            checkpoint,
            json!({"files": ["a.rs"], "current_step": "clippy", "notes": "3 warnings left"})
        );
        assert_eq!(steps[0]["key"], "ddl");
        assert_eq!(steps[0]["state"], "done");
        let props: serde_json::Value = sqlx_core::query_scalar::query_scalar(
            "select props from relay.actions where kind = 'checkpointed'",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(props, json!({"current_step": "clippy", "notes": "3 warnings left"}));
        // A task in review takes no checkpoint.
        sqlx_core::query::query("update relay.tasks set state = 'in_review' where id = $1")
            .bind(t)
            .execute(pg.pool())
            .await
            .unwrap();
        let err = pg.relay_checkpoint_task(u1(), a1, t, input).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
    }

    // ── 2.6: report gate, F04 guards, F01 read-only envelope, F08 crew scope,
    //        F03 heartbeat, F05 reregister, F10 dead waiters, unregister ──

    #[tokio::test]
    async fn report_is_gated_until_upstream_deps_are_done() {
        // A claim-early task may be worked but not reported while a dep is
        // open (409 relay_upstream_deps_unmet naming it); a partial report
        // is progress, not completion, and passes.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let (t1, t2) = (v7(0xe1), v7(0xe2));
        fx_task(&pg, u1(), t1, c1, Some(a1), "working", "tests", 1).await;
        fx_task(&pg, u1(), t2, c1, None, "ready", "tests", 1).await;
        sqlx_core::query::query("update relay.tasks set deps = array[$1]::uuid[] where id = $2")
            .bind(t1)
            .bind(t2)
            .execute(pg.pool())
            .await
            .unwrap();
        let claimed = pg.relay_claim_task(u1(), a2, t2, t0()).await.unwrap();
        assert_eq!(claimed.deps_status, DepsStatus::EarlyClaimGated);
        let err = pg.relay_report_task(u1(), a2, t2, report_input()).await.unwrap_err();
        match err {
            RelayError::DepsUnmet(msg) => assert!(msg.contains(&t1.to_string()), "{msg}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(task_state(&pg, t2).await, "working");
        let mut partial = report_input();
        partial.partial = true;
        pg.relay_report_task(u1(), a2, t2, partial).await.unwrap();
        sqlx_core::query::query("update relay.tasks set state = 'done' where id = $1")
            .bind(t1)
            .execute(pg.pool())
            .await
            .unwrap();
        let out = pg.relay_report_task(u1(), a2, t2, report_input()).await.unwrap();
        assert_eq!(out.state, RelayTaskState::InReview);
    }

    #[tokio::test]
    async fn report_md_with_a_secret_is_refused_kinds_only() {
        // F04: report_md goes through the leak guard like every other text.
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xe3);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let mut leaked = report_input();
        leaked.report_md = Some(format!("# Report\n\ntoken: {}", secret_summary()));
        let err = pg.relay_report_task(u1(), a2, t, leaked).await.unwrap_err();
        match err {
            RelayError::Validation(msg) => {
                assert!(msg.contains("github"), "{msg}");
                assert!(!msg.contains(&"a".repeat(40)), "kinds only: {msg}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(task_state(&pg, t).await, "working");
        assert_eq!(count(&pg, "actions").await, 0);
    }

    // ── merge_task ──

    fn merge_input() -> RelayMergeInput {
        RelayMergeInput {
            commits: vec!["abc".into()],
            into: "develop".into(),
            gates: vec![RelayGateInput { cmd: "make test-fast".into(), exit: 0, counts: None }],
            note: "Merged.".into(),
        }
    }

    #[tokio::test]
    async fn merge_approved_to_done_stamps_completed() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x96);
        fx_task(&pg, u1(), t, c1, Some(a2), "approved", "tests", 1).await;
        pg.relay_merge_task(u1(), a1, t, merge_input()).await.unwrap();
        assert_eq!(task_state(&pg, t).await, "done");
        let completed: Option<DateTime<Utc>> = sqlx_core::query_scalar::query_scalar(
            "select completed_at from relay.tasks where id = $1",
        )
        .bind(t)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert!(completed.is_some());
        let (into, body): (String, Option<String>) = sqlx_core::query_as::query_as(
            "select props->>'into', body_md from relay.actions where kind = 'merged'",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(into, "develop");
        assert_eq!(body.as_deref(), Some("Merged."));
    }

    #[tokio::test]
    async fn merge_empty_commits_means_nothing_to_merge() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x97);
        fx_task(&pg, u1(), t, c1, Some(a2), "approved", "mockup", 1).await;
        let mut input = merge_input();
        input.commits = vec![];
        pg.relay_merge_task(u1(), a1, t, input).await.unwrap();
        assert_eq!(task_state(&pg, t).await, "done");
    }

    #[tokio::test]
    async fn merge_refuses_unapproved_and_contributors() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x98);
        fx_task(&pg, u1(), t, c1, Some(a2), "in_review", "tests", 1).await;
        let err = pg.relay_merge_task(u1(), a1, t, merge_input()).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        sqlx_core::query::query("update relay.tasks set state = 'approved' where id = $1")
            .bind(t)
            .execute(pg.pool())
            .await
            .unwrap();
        let err = pg.relay_merge_task(u1(), a2, t, merge_input()).await.unwrap_err();
        assert!(matches!(err, RelayError::Forbidden(_)), "{err:?}");
        assert_eq!(task_state(&pg, t).await, "approved");
        assert_eq!(count(&pg, "actions").await, 0);
    }

    // ── F3: cancel / close ──

    #[tokio::test]
    async fn cancel_blocked_task_clears_block_memory() {
        // Without the clear, the blocked-memory check fails the write: the
        // cancel is the proof the memory cleared. Store level: reaching a
        // blocked task with a dead holder over HTTP needs unregister,
        // which suspends first.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xf9);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        sqlx_core::query::query(
            "update relay.tasks set state = 'blocked', blocked_from_state = 'working'
             where id = $1",
        )
        .bind(t)
        .execute(pg.pool())
        .await
        .unwrap();
        sqlx_core::query::query(
            "update relay.lanes set unregistered_at = current_timestamp where id = $1",
        )
        .bind(a2)
        .execute(pg.pool())
        .await
        .unwrap();
        let out = pg.relay_cancel_task(u1(), a1, t).await.unwrap();
        assert_eq!(out.task_id, t);
        assert_eq!(out.state, RelayTaskState::Cancelled);
        let memory: Option<String> = sqlx_core::query_scalar::query_scalar(
            "select blocked_from_state::text from relay.tasks where id = $1",
        )
        .bind(t)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(memory, None);
    }

    /// The lane whose lease lapsed checkpoints while close releases it:
    /// the checkpoint waits for the crew row, then answers `410`; the task
    /// stays interrupted and no `checkpointed` row lands.
    #[tokio::test]
    async fn checkpoint_racing_a_close_waits_for_the_crew() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xd1);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let input = RelayCheckpointInput {
            current_step: Some("clippy".into()),
            notes: None,
            steps: vec![],
        };
        let out =
            lane_write_racing_a_close(&pg, c1, a2, pg.relay_checkpoint_task(u1(), a2, t, input))
                .await;
        assert!(matches!(&out, Err(RelayError::Gone(_))), "{:?}", out.err());
        assert_eq!(task_state(&pg, t).await, "interrupted");
        let rows: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.actions where task_id = $1 and kind = 'checkpointed'",
        )
        .bind(t)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(rows, 0, "a released lane's checkpoint landed");
    }

    /// A report racing the close waits for the crew row, then answers
    /// `410`: the interrupted task does not float into review.
    #[tokio::test]
    async fn report_racing_a_close_waits_for_the_crew() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xd2);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let out = lane_write_racing_a_close(
            &pg,
            c1,
            a2,
            pg.relay_report_task(u1(), a2, t, report_input()),
        )
        .await;
        assert!(matches!(&out, Err(RelayError::Gone(_))), "{:?}", out.err());
        assert_eq!(task_state(&pg, t).await, "interrupted");
    }

    /// The holder's first write starts an assigned task: that start races
    /// the close like any task write, and the report answers `410`.
    #[tokio::test]
    async fn starting_an_assigned_task_racing_a_close_waits_for_the_crew() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xd3);
        fx_task(&pg, u1(), t, c1, Some(a2), "assigned", "tests", 1).await;
        let out = lane_write_racing_a_close(
            &pg,
            c1,
            a2,
            pg.relay_report_task(u1(), a2, t, report_input()),
        )
        .await;
        assert!(matches!(&out, Err(RelayError::Gone(_))), "{:?}", out.err());
        assert_eq!(task_state(&pg, t).await, "interrupted");
    }

    /// Giving a task back races the close too: `410`, and the task stays
    /// interrupted on its lane rather than floating back to the pool.
    #[tokio::test]
    async fn release_racing_a_close_waits_for_the_crew() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xd4);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let out =
            lane_write_racing_a_close(&pg, c1, a2, pg.relay_release_task(release(a2, t, None)))
                .await;
        assert!(matches!(&out, Err(RelayError::Gone(_))), "{:?}", out.map(|o| o.state));
        assert_eq!(task_state(&pg, t).await, "interrupted");
    }

    /// The coordinator hands the dead lane's task to a live lane while a
    /// close releases the dead lane: the hand-over waits for the crew row,
    /// then finds the task interrupted (`409`), which stays the sweeper's
    /// to re-offer.
    #[tokio::test]
    async fn handover_racing_a_close_waits_for_the_crew() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let a3 = v7(0x14);
        fx_lane(&pg, u1(), a3, c1, "L3", "contributor", "tok-a3").await;
        fx_lease(&pg, u1(), c1, a3, "granted", Some(Utc::now() + chrono::Duration::hours(1))).await;
        let t = v7(0xd6);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let input = RelayHandoverInput { to_lane: a3, note: String::new() };
        let out =
            lane_write_racing_a_close(&pg, c1, a2, pg.relay_handover_task(u1(), a1, t, input))
                .await;
        assert!(matches!(&out, Err(RelayError::Conflict(_))), "{:?}", out.map(|o| o.state));
        assert_eq!(task_state(&pg, t).await, "interrupted");
    }

    /// A report racing a cancel is refused (`409`); the task stays
    /// cancelled, not floated into review.
    #[tokio::test]
    async fn report_racing_a_cancel_is_refused() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xdc);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let out = write_racing_a_task_move(
            &pg,
            t,
            "cancelled",
            pg.relay_report_task(u1(), a2, t, report_input()),
        )
        .await;
        assert!(matches!(&out, Err(RelayError::Conflict(_))), "{:?}", out.map(|o| o.state));
        assert_eq!(task_state(&pg, t).await, "cancelled");
        assert_eq!(kind_count(&pg, t, "reported").await, 0);
    }

    /// A merge racing a cancel is refused (`409`); the task stays
    /// cancelled, not done.
    #[tokio::test]
    async fn merge_racing_a_cancel_is_refused() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xdf);
        fx_task(&pg, u1(), t, c1, Some(a2), "approved", "tests", 1).await;
        let out = write_racing_a_task_move(
            &pg,
            t,
            "cancelled",
            pg.relay_merge_task(u1(), a1, t, merge_input()),
        )
        .await;
        assert!(matches!(&out, Err(RelayError::Conflict(_))), "{out:?}");
        assert_eq!(task_state(&pg, t).await, "cancelled");
        assert_eq!(kind_count(&pg, t, "merged").await, 0);
    }

    /// A task cancel racing a merge is refused (`409`); the merged task
    /// stays done.
    #[tokio::test]
    async fn cancel_racing_a_merge_is_refused() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xe0);
        fx_task(&pg, u1(), t, c1, Some(a2), "approved", "tests", 1).await;
        // The holder left: only a live holder refuses a cancel.
        sqlx_core::query::query("update relay.lanes set unregistered_at = $1 where id = $2")
            .bind(t0())
            .bind(a2)
            .execute(pg.pool())
            .await
            .unwrap();
        let out = write_racing_a_task_move(&pg, t, "done", pg.relay_cancel_task(u1(), a1, t)).await;
        assert!(matches!(&out, Err(RelayError::Conflict(_))), "{:?}", out.map(|o| o.state));
        assert_eq!(task_state(&pg, t).await, "done");
    }

    /// An assign racing a cancel is refused (`409`); the pool task stays
    /// cancelled, not handed to a lane.
    #[tokio::test]
    async fn assign_racing_a_cancel_is_refused() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xe1);
        fx_task(&pg, u1(), t, c1, None, "ready", "tests", 1).await;
        let out = write_racing_a_task_move(
            &pg,
            t,
            "cancelled",
            pg.relay_assign_task(u1(), a1, t, assign_input(a2)),
        )
        .await;
        assert!(matches!(&out, Err(RelayError::Conflict(_))), "{:?}", out.map(|_| ()));
        assert_eq!(task_state(&pg, t).await, "cancelled");
        assert_eq!(kind_count(&pg, t, "assigned").await, 0);
    }

    // ── #589: the merge holds the crew row first ──

    /// A merge racing a close waits on the crew row instead of writing
    /// its merged row between the close's action delete and its task
    /// delete (the `actions_task_fk` 500). Once the close lets go, the
    /// merge lands, and the real close archives it with everything else.
    #[tokio::test]
    async fn merge_racing_a_close_waits_and_lands_for_the_archive() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xf9);
        fx_task(&pg, u1(), t, c1, Some(a2), "approved", "tests", 1).await;
        let close = close_holding_crew(&pg, c1).await;
        let store = pg.clone();
        let input = merge_input();
        let merge = tokio::spawn(async move { store.relay_merge_task(u1(), a1, t, input).await });
        assert!(some_session_waits_on_a_lock(&pg).await, "the merge never waited on the close");
        drop(close);
        merge.await.unwrap().unwrap();
        let out = pg.relay_person_close_crew(u1(), c1).await.unwrap();
        assert!(out.closed_now);
        let (live, archived): (i64, i64) = sqlx_core::query_as::query_as(
            "select (select count(*) from relay.actions where task_id = $1 and kind = 'merged'),
                    (select count(*) from relay_archive.actions where task_id = $1 and kind = 'merged')",
        )
        .bind(t)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!((live, archived), (0, 1));
    }
}
