use super::*;

/// A run's start (#419): the crew it bound and Task 0 it minted.
/// Starting a run, inside the caller's transaction (#161: typed inputs, not five
/// positional ones): whose, which run, the crew to bind (None = the one active),
/// and the clock.
struct RunStart {
    user_id: Uuid,
    run_id: Uuid,
    crew_id: Option<Uuid>,
    now: DateTime<Utc>,
}

/// One `relay.run_list` row (#419).
#[derive(Debug, Clone)]
struct RunListRow {
    id: Uuid,
    crew_id: Option<Uuid>,
    title: String,
    goal: String,
    state: String,
    repo_key: Option<String>,
    workspace_id: Option<Uuid>,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
    delete_after: Option<DateTime<Utc>>,
    total_tasks: i64,
    done_tasks: i64,
    members: i64,
}

impl<'r> sqlx_core::from_row::FromRow<'r, sqlx_postgres::PgRow> for RunListRow {
    fn from_row(r: &'r sqlx_postgres::PgRow) -> Result<Self, sqlx_core::Error> {
        use sqlx_core::row::Row;
        Ok(RunListRow {
            id: r.try_get("id")?,
            crew_id: r.try_get("crew_id")?,
            title: r.try_get("title")?,
            goal: r.try_get("goal")?,
            state: r.try_get("state")?,
            repo_key: r.try_get("repo_key")?,
            workspace_id: r.try_get("workspace_id")?,
            created_at: r.try_get("created_at")?,
            started_at: r.try_get("started_at")?,
            completed_at: r.try_get("completed_at")?,
            delete_after: r.try_get("delete_after")?,
            total_tasks: r.try_get("total_tasks")?,
            done_tasks: r.try_get("done_tasks")?,
            members: r.try_get("members")?,
        })
    }
}

const RUN_LIST_SELECT_ALL: &str = "select id, crew_id, title, goal, state::text as state, repo_key,
        workspace_id, created_at, started_at, completed_at, delete_after, total_tasks,
        done_tasks, members
   from relay.run_list where user_id = $1 order by created_at, id";

fn run_list_json(row: &RunListRow) -> serde_json::Value {
    serde_json::json!({
        "id": row.id.to_string(),
        "crew_id": row.crew_id.map(|id| id.to_string()),
        "title": row.title,
        "goal": row.goal,
        "state": row.state,
        "repo_key": row.repo_key,
        "workspace_id": row.workspace_id.map(|id| id.to_string()),
        "created_at": iso(row.created_at),
        "started_at": row.started_at.map(iso),
        "completed_at": row.completed_at.map(iso),
        "delete_after": row.delete_after.map(iso),
        "total_tasks": row.total_tasks,
        "done_tasks": row.done_tasks,
        "members": row.members,
    })
}

impl PgStore {
    /// Mint a sprint run (person): the crew is the named one or the user's
    /// single active crew; every item must be triage|backlog and turns
    /// `planned`; `run_items` keeps the pick order; Task 0 (phase planning)
    /// lands ready in the pool with the plan acceptance lines. One
    /// transaction.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    pub async fn relay_create_run(
        &self,
        user_id: Uuid,
        input: RelayCreateRunInput,
        now: DateTime<Utc>,
    ) -> Result<RelayCreateRunOutput, RelayError> {
        check_summary(&input.title, "title")?;
        check_summary(&input.goal, "goal")?;
        // F2: an explicit empty repo_key is a caller bug, never an inherit.
        if input.repo_key.as_deref().is_some_and(|s| s.trim().is_empty()) {
            return Err(RelayError::Validation("repo_key must not be empty".into()));
        }
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        // Every item exists and is still open (triage|backlog); the first
        // repository and workspace among them are the run's fallback.
        let mut item_repo: Option<String> = None;
        let mut item_ws: Option<Uuid> = None;
        for item_id in &input.item_ids {
            let row: Option<(String, Option<String>, Option<Uuid>)> =
                sqlx_core::query_as::query_as(
                    "select state::text, repo_key, workspace_id from relay.items
                     where user_id = $1 and id = $2 for update",
                )
                .bind(user_id)
                .bind(item_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_err)?;
            let Some((state, repo, ws)) = row else {
                return Err(RelayError::NotFound(format!("item {item_id} not found")));
            };
            if state != "triage" && state != "backlog" {
                return Err(RelayError::Conflict(format!("item {item_id} is {state}")));
            }
            item_repo = item_repo.or(repo);
            item_ws = item_ws.or(ws);
        }
        let run_id = new_id();
        sqlx_core::query::query(
            "insert into relay.runs
               (user_id, id, crew_id, title, goal, state, config, repo_key, workspace_id, created_at)
             values ($1, $2, null, $3, $4, 'draft'::relay.run_state, $5, $6, $7, $8)",
        )
        .bind(user_id)
        .bind(run_id)
        .bind(input.title.as_str())
        .bind(input.goal.as_str())
        .bind(&input.config)
        .bind(input.repo_key.or(item_repo))
        .bind(input.workspace_id.or(item_ws))
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        for (position, item_id) in input.item_ids.iter().enumerate() {
            sqlx_core::query::query(
                "insert into relay.run_items (user_id, run_id, item_id, position, added_at)
                 values ($1, $2, $3, $4, $5)",
            )
            .bind(user_id)
            .bind(run_id)
            .bind(item_id)
            .bind(position as i32)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
            sqlx_core::query::query(
                "update relay.items set state = 'planned'::relay.item_state
                 where user_id = $1 and id = $2",
            )
            .bind(user_id)
            .bind(item_id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
        }
        let started = if input.start {
            Some(
                Self::relay_start_run_tx(
                    &mut tx,
                    RunStart { user_id, run_id, crew_id: input.crew_id, now },
                )
                .await?,
            )
        } else {
            None
        };
        tx.commit().await.map_err(db_err)?;
        Ok(RelayCreateRunOutput { run_id, started })
    }

    /// `POST /relay/runs/{id}/start` (#419): a draft binds its crew (the
    /// named one, else the single active crew), which must hold a live lane,
    /// and mints Task 0. Anything but a draft is a conflict.
    pub async fn relay_start_run(
        &self,
        user_id: Uuid,
        run_id: Uuid,
        crew_id: Option<Uuid>,
        now: DateTime<Utc>,
    ) -> Result<RelayStartedRun, RelayError> {
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        let started =
            Self::relay_start_run_tx(&mut tx, RunStart { user_id, run_id, crew_id, now }).await?;
        tx.commit().await.map_err(db_err)?;
        Ok(started)
    }

    async fn relay_start_run_tx(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        start: RunStart,
    ) -> Result<RelayStartedRun, RelayError> {
        let RunStart { user_id, run_id, crew_id, now } = start;
        let run: Option<(String, String, Option<String>, Option<Uuid>)> =
            sqlx_core::query_as::query_as(
                "select state::text, title, repo_key, workspace_id from relay.runs
                 where user_id = $1 and id = $2 for update",
            )
            .bind(user_id)
            .bind(run_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db_err)?;
        let Some((state, title, run_repo, run_ws)) = run else {
            return Err(RelayError::NotFound("run not found".into()));
        };
        if state != "draft" {
            return Err(RelayError::Conflict(format!("run is {state}, not a draft")));
        }
        // The crew: the named one, else the user's single active crew.
        let (crew_id, crew_repo, crew_ws) = match crew_id {
            Some(crew_id) => {
                let row: Option<(Option<String>, Option<Uuid>)> = sqlx_core::query_as::query_as(
                    "select repo_key, workspace_id from relay.crews
                     where user_id = $1 and id = $2",
                )
                .bind(user_id)
                .bind(crew_id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(db_err)?;
                let Some((repo, ws)) = row else {
                    return Err(RelayError::NotFound("crew not found".into()));
                };
                (crew_id, repo, ws)
            }
            None => Self::relay_single_active_crew(tx, user_id).await?,
        };
        Self::relay_require_crew_open(tx, user_id, crew_id).await?;
        // A crew with nobody answering cannot take Task 0: one live lane at
        // least (registered, its lease granted and not past its end).
        let live = Self::relay_crew_has_live_lane(
            tx,
            LiveLaneQuery { user_id, crew_id, at: Some(now), except: None },
        )
        .await?;
        if !live {
            return Err(RelayError::Conflict("the crew has no live lane to start the run".into()));
        }
        let repo_key = run_repo
            .or(crew_repo)
            .ok_or_else(|| RelayError::Validation("a run needs a repository".into()))?;
        let workspace_id = run_ws.or(crew_ws);
        sqlx_core::query::query(
            "update relay.runs set crew_id = $1, state = 'planning'::relay.run_state,
                    repo_key = $2, workspace_id = $3
             where user_id = $4 and id = $5",
        )
        .bind(crew_id)
        .bind(repo_key.as_str())
        .bind(workspace_id)
        .bind(user_id)
        .bind(run_id)
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        // Task 0: the plan, ready in the pool for any lane to claim.
        let planning_task_id = new_id();
        let acceptance: Vec<String> =
            RELAY_TASK0_ACCEPTANCE.iter().map(|line| line.to_string()).collect();
        sqlx_core::query::query(
            "insert into relay.tasks
               (user_id, id, crew_id, run_id, repo_key, workspace_id, title, phase, state,
                round, acceptance, state_changed_at)
             values ($1, $2, $3, $4, $5, $6, $7, 'planning'::relay.task_phase,
                     'ready'::relay.task_state, 1, $8, $9)",
        )
        .bind(user_id)
        .bind(planning_task_id)
        .bind(crew_id)
        .bind(run_id)
        .bind(repo_key.as_str())
        .bind(workspace_id)
        .bind(format!("Plan: {title}"))
        .bind(acceptance)
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        Ok(RelayStartedRun { run_id, crew_id, planning_task_id })
    }

    /// `POST /relay/runs/{id}/cancel` (#419): the person stops a draft,
    /// planning or active run, lanes on its tasks or not. Every task the
    /// state machine lets cancel is cancelled (its lane is freed); the
    /// run's items still planned go back to the backlog. Finished or
    /// cancelled runs are a conflict.
    pub async fn relay_cancel_run(
        &self,
        user_id: Uuid,
        run_id: Uuid,
    ) -> Result<RelayCancelledRun, RelayError> {
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        let run: Option<(String, Option<Uuid>)> = sqlx_core::query_as::query_as(
            "select state::text, crew_id from relay.runs where user_id = $1 and id = $2 for update",
        )
        .bind(user_id)
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        let Some((state, crew_id)) = run else {
            return Err(RelayError::NotFound("run not found".into()));
        };
        if !matches!(state.as_str(), "draft" | "planning" | "active") {
            return Err(RelayError::Conflict(format!("run is {state}")));
        }
        let tasks: Vec<(Uuid, String)> = sqlx_core::query_as::query_as(
            "select id, state::text from relay.tasks where user_id = $1 and run_id = $2 for update",
        )
        .bind(user_id)
        .bind(run_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let mut cancelled_tasks = Vec::new();
        for (task_id, task_state) in tasks {
            let Ok(next) = transition(parse_state(&task_state)?, TaskEvent::Cancelled) else {
                continue; // done, or already cancelled: it stays as it is
            };
            sqlx_core::query::query(
                "update relay.tasks set state = $1::relay.task_state,
                        blocked_from_state = null,
                        state_changed_at = current_timestamp
                 where user_id = $2 and id = $3",
            )
            .bind(word(next))
            .bind(user_id)
            .bind(task_id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
            cancelled_tasks.push(task_id);
        }
        let returned_items: Vec<Uuid> = sqlx_core::query_scalar::query_scalar(
            "update relay.items i set state = 'backlog'::relay.item_state
              from relay.run_items ri
             where ri.user_id = $1 and ri.run_id = $2
               and i.user_id = ri.user_id and i.id = ri.item_id and i.state = 'planned'
             returning i.id",
        )
        .bind(user_id)
        .bind(run_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        // When it ended: the past runs list it, deleted 30 days on (#419).
        sqlx_core::query::query(
            "update relay.runs set state = 'cancelled'::relay.run_state,
                    completed_at = current_timestamp
             where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(run_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(RelayCancelledRun { run_id, crew_id, cancelled_tasks, returned_items })
    }

    /// `GET /relay/runs` (#419): the open runs (draft, planning, active),
    /// oldest first, and the ended ones (completed, cancelled), newest
    /// first, each with `delete_after`.
    pub async fn relay_runs(&self, user_id: Uuid) -> Result<serde_json::Value, RelayError> {
        let rows: Vec<RunListRow> = sqlx_core::query_as::query_as(RUN_LIST_SELECT_ALL)
            .bind(user_id)
            .fetch_all(self.pool())
            .await
            .map_err(db_err)?;
        let (mut active, mut archived) = (Vec::new(), Vec::new());
        for row in &rows {
            if matches!(row.state.as_str(), "completed" | "cancelled") {
                archived.push(run_list_json(row));
            } else {
                active.push(run_list_json(row));
            }
        }
        // The query orders by creation; the archive reads newest first.
        archived.reverse();
        Ok(serde_json::json!({ "active": active, "archived": archived }))
    }

    /// `GET /relay/runs/{id}` (#419): the run's row, its tasks grouped by
    /// state (each with its lane and step counters; only states that hold
    /// a task appear), and its members — every lane that wrote on its tasks,
    /// and while it is open the crew's live lanes.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    pub async fn relay_run_detail(
        &self,
        user_id: Uuid,
        run_id: Uuid,
    ) -> Result<serde_json::Value, RelayError> {
        let names = self.relay_catalogue_names().await?;
        let row: Option<RunListRow> =
            sqlx_core::query_as::query_as(&format!("{RUN_LIST_SELECT} and id = $2"))
                .bind(user_id)
                .bind(run_id)
                .fetch_optional(self.pool())
                .await
                .map_err(db_err)?;
        let Some(row) = row else {
            return Err(RelayError::NotFound("run not found".into()));
        };
        let tasks: Vec<(
            Uuid,
            String,
            String,
            String,
            i32,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
            Option<String>,
            i64,
            i64,
            Option<Uuid>,
            Option<String>,
            Option<String>,
        )> = sqlx_core::query_as::query_as(
            "select t.id, t.title, t.phase::text, t.state::text, t.round, t.state_changed_at,
                    t.completed_at, t.checkpoint->>'current_step',
                    (select count(*) from jsonb_array_elements(t.steps) st
                      where st->>'state' in ('done', 'skipped')),
                    jsonb_array_length(t.steps)::bigint,
                    l.id, l.code, l.suggested_name
               from relay.tasks_all t
               left join relay.lanes_all l on l.user_id = t.user_id and l.id = t.lane_id
              where t.user_id = $1 and t.run_id = $2
              order by t.state_changed_at, t.id",
        )
        .bind(user_id)
        .bind(run_id)
        .fetch_all(self.pool())
        .await
        .map_err(db_err)?;
        let mut by_state = serde_json::Map::new();
        for (
            id,
            title,
            phase,
            state,
            round,
            changed,
            completed,
            current_step,
            steps_done,
            steps_total,
            lane_id,
            lane_code,
            lane_name,
        ) in tasks
        {
            let lane = match (lane_id, lane_code) {
                (Some(id), Some(code)) => serde_json::json!({
                    "id": id.to_string(), "code": code, "suggested_name": lane_name,
                }),
                _ => serde_json::Value::Null,
            };
            let entry = serde_json::json!({
                "id": id.to_string(),
                "title": title,
                "phase": phase,
                "state": state,
                "round": round,
                "state_changed_at": iso(changed),
                "completed_at": completed.map(iso),
                "current_step": current_step,
                "steps_done": steps_done,
                "steps_total": steps_total,
                "lane": lane,
            });
            match by_state.entry(state).or_insert_with(|| serde_json::json!([])) {
                serde_json::Value::Array(list) => list.push(entry),
                _ => unreachable!("tasks_by_state holds arrays only"),
            }
        }
        let open = !matches!(row.state.as_str(), "completed" | "cancelled");
        let members: Vec<(
            Uuid,
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            Option<String>,
        )> = sqlx_core::query_as::query_as(
            "select l.id, l.code, l.role::text, l.title, l.suggested_name, l.family, l.model
                   from relay.lanes_all l
                  where l.user_id = $1
                    and (exists (
                           select 1 from relay.actions_all a
                             join relay.tasks_all t on t.user_id = a.user_id and t.id = a.task_id
                            where a.user_id = l.user_id and a.lane_id = l.id and t.run_id = $2)
                         or ($3 and l.crew_id = $4 and l.unregistered_at is null))",
        )
        .bind(user_id)
        .bind(run_id)
        .bind(open)
        .bind(row.crew_id)
        .fetch_all(self.pool())
        .await
        .map_err(db_err)?;
        let mut members = members;
        members.sort_by(|a, b| code_rank(&a.1).cmp(&code_rank(&b.1)));
        Ok(serde_json::json!({
            "run": run_list_json(&row),
            "tasks_by_state": by_state,
            "members": members
                .iter()
                .map(|(id, code, role, title, name, family, model)| serde_json::json!({
                    "id": id.to_string(),
                    "code": code,
                    "role": role,
                    "title": title,
                    "suggested_name": name,
                    "family": family,
                    "family_name": names.name(family),
                    "model": model,
                }))
                .collect::<Vec<_>>(),
        }))
    }

    /// Unpack a validated plan into the queue, inside the caller's
    /// transaction: one `ready` task per entry in topo order (deps mapped
    /// key → uuid, repo_key the entry's or the run's), Task 0 → done, the
    /// run → active. Returns the new task ids in insertion order.
    pub async fn relay_unpack_plan(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        input: RelayUnpackInput<'_>,
    ) -> Result<Vec<Uuid>, RelayError> {
        let RelayUnpackInput { user_id, run_id, task0_id, spec, now } = input;
        let run: Option<(Uuid, String)> = sqlx_core::query_as::query_as(
            "select crew_id, state::text from relay.runs where user_id = $1 and id = $2 for update",
        )
        .bind(user_id)
        .bind(run_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_err)?;
        let Some((crew_id, run_state)) = run else {
            return Err(RelayError::NotFound("run not found".into()));
        };
        if run_state != "planning" {
            return Err(RelayError::Conflict(format!("run is {run_state}, not planning")));
        }
        // Task 0's repository and workspace carry into every unpacked task
        // (an entry may name its own repository).
        let task0: Option<(String, Option<Uuid>, String)> = sqlx_core::query_as::query_as(
            "select repo_key, workspace_id, state::text from relay.tasks
             where user_id = $1 and id = $2 for update",
        )
        .bind(user_id)
        .bind(task0_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_err)?;
        let Some((run_repo, run_ws, task0_state)) = task0 else {
            return Err(RelayError::NotFound("task not found".into()));
        };
        let done = transition(parse_state(&task0_state)?, TaskEvent::Unpacked)
            .map_err(|_| RelayError::Conflict("only an approved plan unpacks".into()))?;
        let mut ids: std::collections::HashMap<&str, Uuid> =
            std::collections::HashMap::with_capacity(spec.tasks.len());
        let mut inserted = Vec::with_capacity(spec.tasks.len());
        for i in topo_order(spec) {
            let entry = &spec.tasks[i];
            let deps = entry
                .deps
                .iter()
                .map(|key| {
                    ids.get(key.as_str()).copied().ok_or_else(|| {
                        RelayError::Internal(format!("plan dep {key} precedes its task"))
                    })
                })
                .collect::<Result<Vec<Uuid>, RelayError>>()?;
            let id = new_id();
            sqlx_core::query::query(
                "insert into relay.tasks
                   (user_id, id, crew_id, run_id, repo_key, workspace_id, title, phase, state,
                    round, owned_paths, acceptance, resources, deps, state_changed_at)
                 values ($1, $2, $3, $4, $5, $6, $7, $8::relay.task_phase,
                         'ready'::relay.task_state, 1, $9, $10, $11, $12, $13)",
            )
            .bind(user_id)
            .bind(id)
            .bind(crew_id)
            .bind(run_id)
            .bind(entry.repo_key.as_deref().unwrap_or(run_repo.as_str()))
            .bind(run_ws)
            .bind(entry.title.as_str())
            .bind(word(entry.phase))
            .bind(&entry.owned_paths)
            .bind(&entry.acceptance)
            .bind(&entry.resources)
            .bind(&deps)
            .bind(now)
            .execute(&mut **tx)
            .await
            .map_err(db_err)?;
            ids.insert(entry.key.as_str(), id);
            inserted.push(id);
        }
        sqlx_core::query::query(
            "update relay.tasks set state = $1::relay.task_state, completed_at = $2,
                    state_changed_at = $2
             where user_id = $3 and id = $4",
        )
        .bind(word(done))
        .bind(now)
        .bind(user_id)
        .bind(task0_id)
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        sqlx_core::query::query(
            "update relay.runs set state = 'active'::relay.run_state, started_at = $1
             where user_id = $2 and id = $3",
        )
        .bind(now)
        .bind(user_id)
        .bind(run_id)
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        Ok(inserted)
    }

    /// Move completed runs out of the live schema (#393): for each run, its
    /// row, its tasks, its run_items and its tasks' actions go to
    /// `relay_archive` (same columns + `archived_at`), then the live rows go.
    /// Queue items stay live — they are the person's backlog, not the run's.
    /// Idempotent: re-archiving moves nothing (the archive insert skips
    /// present rows, the live deletes match nothing). Runs in the sweep's
    /// transaction, right after [`Self::relay_complete_runs`].
    pub async fn relay_archive_runs(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        run_ids: &[Uuid],
        now: DateTime<Utc>,
    ) -> Result<(), RelayError> {
        for run_id in run_ids {
            let user: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
                "select user_id from relay.runs where id = $1",
            )
            .bind(run_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db_err)?;
            let Some(user_id) = user else { continue };
            Self::relay_archive_one_run(tx, user_id, *run_id, now).await?;
        }
        Ok(())
    }

    /// Move one run's rows. Children first on the way out (the live FKs);
    /// the archive has none, so insert order is free.
    async fn relay_archive_one_run(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        user_id: Uuid,
        run_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<(), RelayError> {
        for sql in [
            "insert into relay_archive.runs (user_id, id, crew_id, title, goal, state, repo_key, \
                    workspace_id, config, created_at, started_at, completed_at, archived_at) \
             select user_id, id, crew_id, title, goal, state, repo_key, \
                    workspace_id, config, created_at, started_at, completed_at, $3 \
               from relay.runs where user_id = $1 and id = $2 \
               on conflict (user_id, id) do nothing",
            "insert into relay_archive.tasks (user_id, id, crew_id, run_id, item_id, repo_key, \
                    workspace_id, lane_id, review_claimed_by, review_claimed_at, title, phase, \
                    state, round, executor, deterministic, owned_paths, acceptance, resources, \
                    deps, blocked_from_state, assigned_at, state_changed_at, completed_at, \
                    checkpoint, steps, archived_at) \
             select user_id, id, crew_id, run_id, item_id, repo_key, \
                    workspace_id, lane_id, review_claimed_by, review_claimed_at, title, phase, \
                    state, round, executor, deterministic, owned_paths, acceptance, resources, \
                    deps, blocked_from_state, assigned_at, state_changed_at, completed_at, \
                    checkpoint, steps, $3 \
               from relay.tasks where user_id = $1 and run_id = $2 \
               on conflict (user_id, id) do nothing",
            "insert into relay_archive.run_items (user_id, run_id, item_id, position, added_at, archived_at) \
             select user_id, run_id, item_id, position, added_at, $3 \
               from relay.run_items where user_id = $1 and run_id = $2 \
               on conflict (user_id, run_id, item_id) do nothing",
            "insert into relay_archive.actions (user_id, id, crew_id, task_id, lane_id, kind, round, \
                    phase, body_md, report_md, props, reply_to, created_at, archived_at) \
             select user_id, id, crew_id, task_id, lane_id, kind, round, \
                    phase, body_md, report_md, props, reply_to, created_at, $3 \
               from relay.actions \
              where user_id = $1 and task_id in \
                    (select id from relay.tasks where user_id = $1 and run_id = $2) \
               on conflict (user_id, id) do nothing",
        ] {
            sqlx_core::query::query(sql)
                .bind(user_id)
                .bind(run_id)
                .bind(now)
                .execute(&mut **tx)
                .await
                .map_err(db_err)?;
        }
        for sql in [
            "delete from relay.actions where user_id = $1 and task_id in \
                    (select id from relay.tasks where user_id = $1 and run_id = $2)",
            "delete from relay.run_items where user_id = $1 and run_id = $2",
            "delete from relay.tasks where user_id = $1 and run_id = $2",
            "delete from relay.runs where user_id = $1 and id = $2",
        ] {
            sqlx_core::query::query(sql)
                .bind(user_id)
                .bind(run_id)
                .execute(&mut **tx)
                .await
                .map_err(db_err)?;
        }
        Ok(())
    }

    /// Move a closing crew's rows (#393): every run still live in it (via the
    /// run archiver — an open run of a closing crew ends by the close), then
    /// pool tasks and crew actions, lanes and leases, then the crew. Waiters
    /// are ephemeral holds, dropped, never archived. Token hashes are
    /// copied, not nulled: a re-close must still authenticate its caller
    /// lane to answer its documented 200 no-op, and UUID-v4 preimages make
    /// a retained hash useless to anyone holding it. Runs in the close's
    /// transaction, after the status flip. Idempotent.
    pub async fn relay_archive_crew(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        user_id: Uuid,
        crew_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<(), RelayError> {
        let runs: Vec<Uuid> = sqlx_core::query_scalar::query_scalar(
            "select id from relay.runs where user_id = $1 and crew_id = $2",
        )
        .bind(user_id)
        .bind(crew_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_err)?;
        for run_id in runs {
            Self::relay_archive_one_run(tx, user_id, run_id, now).await?;
        }
        for sql in [
            "insert into relay_archive.tasks (user_id, id, crew_id, run_id, item_id, repo_key, \
                    workspace_id, lane_id, review_claimed_by, review_claimed_at, title, phase, \
                    state, round, executor, deterministic, owned_paths, acceptance, resources, \
                    deps, blocked_from_state, assigned_at, state_changed_at, completed_at, \
                    checkpoint, steps, archived_at) \
             select user_id, id, crew_id, run_id, item_id, repo_key, \
                    workspace_id, lane_id, review_claimed_by, review_claimed_at, title, phase, \
                    state, round, executor, deterministic, owned_paths, acceptance, resources, \
                    deps, blocked_from_state, assigned_at, state_changed_at, completed_at, \
                    checkpoint, steps, $3 \
               from relay.tasks where user_id = $1 and crew_id = $2 \
               on conflict (user_id, id) do nothing",
            "insert into relay_archive.actions (user_id, id, crew_id, task_id, lane_id, kind, round, \
                    phase, body_md, report_md, props, reply_to, created_at, archived_at) \
             select user_id, id, crew_id, task_id, lane_id, kind, round, \
                    phase, body_md, report_md, props, reply_to, created_at, $3 \
               from relay.actions where user_id = $1 and crew_id = $2 \
               on conflict (user_id, id) do nothing",
            "insert into relay_archive.leases (user_id, id, crew_id, lane_id, kind, resource, state, \
                    expires_at, granted_at, released_at, props, archived_at) \
             select user_id, id, crew_id, lane_id, kind, resource, state, \
                    expires_at, granted_at, released_at, props, $3 \
               from relay.leases where user_id = $1 and crew_id = $2 \
               on conflict (user_id, id) do nothing",
            "insert into relay_archive.lanes (user_id, id, crew_id, code, title, suggested_name, role, \
                    family, version, model, host, capabilities, repo, worktree, token_hash, \
                    checkpoint, registered_at, unregistered_at, limit_paused_at, limit_scope, \
                    limit_resumes_at, limit_note, archived_at) \
             select user_id, id, crew_id, code, title, suggested_name, role, \
                    family, version, model, host, capabilities, repo, worktree, token_hash, \
                    checkpoint, registered_at, unregistered_at, limit_paused_at, limit_scope, \
                    limit_resumes_at, limit_note, $3 \
               from relay.lanes where user_id = $1 and crew_id = $2 \
               on conflict (user_id, id) do nothing",
            "insert into relay_archive.crews (user_id, id, workspace_id, repo_key, goal, status, \
                    heartbeat_at, started_at, completed_at, archived_at) \
             select user_id, id, workspace_id, repo_key, goal, status, \
                    heartbeat_at, started_at, completed_at, $3 \
               from relay.crews where user_id = $1 and id = $2 \
               on conflict (user_id, id) do nothing",
        ] {
            sqlx_core::query::query(sql)
                .bind(user_id)
                .bind(crew_id)
                .bind(now)
                .execute(&mut **tx)
                .await
                .map_err(db_err)?;
        }
        for sql in [
            "delete from relay.lane_waiters where user_id = $1 and crew_id = $2",
            "delete from relay.leases where user_id = $1 and crew_id = $2",
            "delete from relay.actions where user_id = $1 and crew_id = $2",
            "delete from relay.tasks where user_id = $1 and crew_id = $2",
            "delete from relay.lanes where user_id = $1 and crew_id = $2",
            "delete from relay.crews where user_id = $1 and id = $2",
        ] {
            sqlx_core::query::query(sql)
                .bind(user_id)
                .bind(crew_id)
                .execute(&mut **tx)
                .await
                .map_err(db_err)?;
        }
        Ok(())
    }

    /// Archive ended runs still live (#393): completed or cancelled, whether
    /// they ended this pass or before this deployed — ten per pass, so a
    /// big backfill drains over passes instead of one long transaction.
    /// Drafts never archive (live user content, even crewless). Returns
    /// `(run, crew)` per run moved, for the `run.archived` events.
    pub async fn relay_archive_ended_runs(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        now: DateTime<Utc>,
    ) -> Result<Vec<(Uuid, Uuid)>, RelayError> {
        let ended: Vec<(Uuid, Option<Uuid>)> = sqlx_core::query_as::query_as(
            "select id, crew_id from relay.runs where state in ('completed', 'cancelled') \
             order by completed_at nulls last, id limit 10",
        )
        .fetch_all(&mut **tx)
        .await
        .map_err(db_err)?;
        let ids: Vec<Uuid> = ended.iter().map(|(id, _)| *id).collect();
        Self::relay_archive_runs(tx, &ids, now).await?;
        Ok(ended.into_iter().filter_map(|(id, crew)| crew.map(|c| (id, c))).collect())
    }

    /// Archive closed crews still live (#393): backfill for crews that closed
    /// before this deployed (live closes archive in their own transaction).
    /// Ten per pass, like runs. Returns crew ids moved.
    pub async fn relay_archive_closed_crews(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        now: DateTime<Utc>,
    ) -> Result<Vec<Uuid>, RelayError> {
        let crews: Vec<(Uuid, Uuid)> = sqlx_core::query_as::query_as(
            "select user_id, id from relay.crews where status = 'closed' \
             order by completed_at nulls last, id limit 10",
        )
        .fetch_all(&mut **tx)
        .await
        .map_err(db_err)?;
        for (user_id, crew_id) in &crews {
            Self::relay_archive_crew(tx, *user_id, *crew_id, now).await?;
        }
        Ok(crews.into_iter().map(|(_, id)| id).collect())
    }

    /// Purge archived rows past 30 days (#393): at most `batch` per table per
    /// call, children before parents. Live rows are never touched. Returns
    /// (rows purged, purged run ids for the `run.deleted` events). Runs in
    /// the sweep's transaction.
    pub async fn relay_purge_archive(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        now: DateTime<Utc>,
        batch: i64,
    ) -> Result<(u64, Vec<Uuid>), RelayError> {
        let mut purged = 0u64;
        for table in ["actions", "run_items", "tasks", "leases", "lanes", "crews"] {
            let done = sqlx_core::query::query(&format!(
                "delete from relay_archive.{table} where ctid in \
                    (select ctid from relay_archive.{table} \
                      where archived_at < $1 order by archived_at limit $2)"
            ))
            .bind(now - chrono::Duration::days(30))
            .bind(batch)
            .execute(&mut **tx)
            .await
            .map_err(db_err)?;
            purged += done.rows_affected();
        }
        let deleted_runs: Vec<Uuid> = sqlx_core::query_scalar::query_scalar(
            "delete from relay_archive.runs where ctid in \
                (select ctid from relay_archive.runs \
                  where archived_at < $1 order by archived_at limit $2) \
             returning id",
        )
        .bind(now - chrono::Duration::days(30))
        .bind(batch)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_err)?;
        purged += deleted_runs.len() as u64;
        Ok((purged, deleted_runs))
    }

    /// Complete every active run whose tasks are all done or cancelled (and
    /// that has tasks at all), inside the caller's transaction — the
    /// sweeper's call. Returns `(run_id, crew_id)` per completed run.
    pub async fn relay_complete_runs(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        now: DateTime<Utc>,
    ) -> Result<Vec<(Uuid, Uuid)>, RelayError> {
        sqlx_core::query_as::query_as(
            "update relay.runs r set state = 'completed'::relay.run_state, completed_at = $1
             where r.state = 'active'
               and not exists (
                 select 1 from relay.tasks t
                 where t.user_id = r.user_id and t.run_id = r.id
                   and t.state not in ('done', 'cancelled'))
               and exists (
                 select 1 from relay.tasks t
                 where t.user_id = r.user_id and t.run_id = r.id)
             returning r.id, r.crew_id",
        )
        .bind(now)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pg_store::relay::test_support::{
        ActionFx, count, fx_action, fx_branched_review, fx_crew, fx_item, fx_run, fx_task,
        fx_two_crews, fxid, release, review_input, t0, u1, v7,
    };
    use serde_json::json;

    fn run_input(crew_id: Option<Uuid>, item_ids: Vec<Uuid>) -> RelayCreateRunInput {
        RelayCreateRunInput {
            crew_id,
            start: true,
            title: "Sprint 1".into(),
            goal: "Ship the queue".into(),
            item_ids,
            repo_key: None,
            workspace_id: None,
            config: json!({"auto_merge": false}),
        }
    }

    /// The design's §7.2 plan as a Task 0 report body.
    fn plan_report(t2_deps: &[&str]) -> String {
        let plan = json!({"tasks": [
            {"key": "t1", "title": "Apply schema deltas", "phase": "impl",
             "owned_paths": ["database/ddl/table/relay/runs.ddl"],
             "acceptance": ["psql -f runs.ddl succeeds"], "deps": []},
            {"key": "t2", "title": "Add claim handlers", "phase": "impl",
             "owned_paths": ["crates/senseid/src/api/handlers/relay.rs"],
             "acceptance": ["cargo check succeeds"], "deps": t2_deps}
        ]});
        format!("Plan:\n\n```json\n{plan}\n```\n")
    }

    fn task0_report(report_md: String) -> RelayReportInput {
        RelayReportInput {
            phase: RelayTaskPhase::Planning,
            round: 1,
            partial: false,
            changed: "Planned the sprint.".into(),
            look_at: None,
            flags: None,
            report_md: Some(report_md),
            base: None,
            branch: None,
            commits: vec![],
            files: vec![],
            gates: vec![],
            telemetry: json!({}),
        }
    }

    /// A run minted on C1 from two backlog items, its Task 0 claimed by A2,
    /// reported with `report_md`, and the review claimed by A1 — ready for
    /// A1's verdict. Returns (run, task0).
    async fn fx_task0_under_review(
        pg: &PgStore,
        c1: Uuid,
        a1: Uuid,
        a2: Uuid,
        report_md: String,
    ) -> (Uuid, Uuid) {
        let (i1, i2) = (v7(0xc1), v7(0xc2));
        fx_item(pg, u1(), i1, "backlog", Some("github.com/o/r"), Some(1)).await;
        fx_item(pg, u1(), i2, "triage", Some("github.com/o/r"), None).await;
        let out = pg.relay_create_run(u1(), run_input(Some(c1), vec![i1, i2]), t0()).await.unwrap();
        pg.relay_claim_task(u1(), a2, out.started.as_ref().unwrap().planning_task_id, t0())
            .await
            .unwrap();
        pg.relay_report_task(
            u1(),
            a2,
            out.started.as_ref().unwrap().planning_task_id,
            task0_report(report_md),
        )
        .await
        .unwrap();
        pg.relay_claim_review(u1(), a1, out.started.as_ref().unwrap().planning_task_id, t0())
            .await
            .unwrap();
        (out.run_id, out.started.as_ref().unwrap().planning_task_id)
    }

    #[tokio::test]
    #[allow(clippy::type_complexity)]
    async fn create_run_mints_task0_in_the_pool_and_plans_its_items() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, _, _, _) = fx_two_crews(&pg).await;
        let (i1, i2) = (v7(0xc1), v7(0xc2));
        fx_item(&pg, u1(), i1, "backlog", Some("github.com/o/r"), Some(1)).await;
        fx_item(&pg, u1(), i2, "triage", None, None).await;
        // No crew named: U1's single active crew is C1.
        let out = pg.relay_create_run(u1(), run_input(None, vec![i1, i2]), t0()).await.unwrap();
        assert_eq!(out.started.as_ref().unwrap().crew_id, c1);
        let (state, title, goal, config, started): (
            String,
            String,
            String,
            serde_json::Value,
            Option<DateTime<Utc>>,
        ) = sqlx_core::query_as::query_as(
            "select state::text, title, goal, config, started_at from relay.runs where id = $1",
        )
        .bind(out.run_id)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(
            (state.as_str(), title.as_str(), goal.as_str()),
            ("planning", "Sprint 1", "Ship the queue")
        );
        assert_eq!(config, json!({"auto_merge": false}));
        assert_eq!(started, None);
        // The items are on the run in pick order and planned.
        let items: Vec<(Uuid, i32)> = sqlx_core::query_as::query_as(
            "select item_id, position from relay.run_items where run_id = $1 order by position",
        )
        .bind(out.run_id)
        .fetch_all(pg.pool())
        .await
        .unwrap();
        assert_eq!(items, vec![(i1, 0), (i2, 1)]);
        let planned: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.items where id in ($1, $2) and state = 'planned'",
        )
        .bind(i1)
        .bind(i2)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(planned, 2);
        // Task 0: planning, ready in the pool, on the run, repo from the
        // first item (the crew names none), the plan acceptance lines.
        let (phase, state, lane, run_id, title, repo, acceptance, deps): (
            String,
            String,
            Option<Uuid>,
            Option<Uuid>,
            String,
            String,
            Vec<String>,
            Vec<Uuid>,
        ) = sqlx_core::query_as::query_as(
            "select phase::text, state::text, lane_id, run_id, title, repo_key, acceptance, deps
             from relay.tasks where id = $1",
        )
        .bind(out.started.as_ref().unwrap().planning_task_id)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(
            (phase.as_str(), state.as_str(), lane, run_id),
            ("planning", "ready", None, Some(out.run_id))
        );
        assert_eq!(title, "Plan: Sprint 1");
        assert_eq!(repo, "github.com/o/r");
        assert_eq!(acceptance.len(), 3);
        assert!(acceptance[0].contains("```json"), "{acceptance:?}");
        assert!(deps.is_empty());
    }

    #[tokio::test]
    async fn create_run_refuses_bad_crews_items_and_a_run_without_a_repo() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, _, _, _) = fx_two_crews(&pg).await;
        // A user with no crew at all.
        let err = pg
            .relay_create_run(uuid::Uuid::now_v7(), run_input(None, vec![]), t0())
            .await
            .unwrap_err();
        assert_eq!(err, RelayError::NoActiveCrew);
        // An unknown crew.
        let err =
            pg.relay_create_run(u1(), run_input(Some(v7(0x99)), vec![]), t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
        // A run needs a repository from somewhere: C1 has none, no items.
        let err = pg.relay_create_run(u1(), run_input(Some(c1), vec![]), t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Validation(_)), "{err:?}");
        // The crew's repo carries a run with no items.
        sqlx_core::query::query("update relay.crews set repo_key = 'github.com/o/r' where id = $1")
            .bind(c1)
            .execute(pg.pool())
            .await
            .unwrap();
        pg.relay_create_run(u1(), run_input(Some(c1), vec![]), t0()).await.unwrap();
        // A closed item, an unknown item: refused, nothing minted.
        let closed = v7(0xc3);
        fx_item(&pg, u1(), closed, "closed", Some("github.com/o/r"), None).await;
        let err =
            pg.relay_create_run(u1(), run_input(Some(c1), vec![closed]), t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        let err =
            pg.relay_create_run(u1(), run_input(Some(c1), vec![v7(0xc9)]), t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
        assert_eq!(count(&pg, "runs").await, 1);
        // Two active crews and no crew named: ambiguous.
        fx_crew(&pg, u1(), v7(0xc4)).await;
        let err = pg.relay_create_run(u1(), run_input(None, vec![]), t0()).await.unwrap_err();
        assert_eq!(err, RelayError::CrewAmbiguous);
        // A closed crew refuses.
        sqlx_core::query::query("update relay.crews set status = 'closed' where id = $1")
            .bind(c1)
            .execute(pg.pool())
            .await
            .unwrap();
        let err = pg.relay_create_run(u1(), run_input(Some(c1), vec![]), t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        // The title is a checked summary.
        let mut long = run_input(Some(v7(0xc4)), vec![]);
        long.repo_key = Some("github.com/o/r".into());
        long.title = "x".repeat(601);
        let err = pg.relay_create_run(u1(), long, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Validation(_)), "{err:?}");
    }

    #[tokio::test]
    #[allow(clippy::type_complexity)]
    async fn approving_task0_unpacks_the_plan_and_activates_the_run() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let (run, task0) = fx_task0_under_review(&pg, c1, a1, a2, plan_report(&["t1"])).await;
        let out = pg.relay_submit_review(u1(), a1, task0, review_input()).await.unwrap();
        assert_eq!(out.state, RelayTaskState::Done, "Task 0 unpacks straight to done");
        let (state, completed): (String, Option<DateTime<Utc>>) = sqlx_core::query_as::query_as(
            "select state::text, completed_at from relay.tasks where id = $1",
        )
        .bind(task0)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(state, "done");
        assert!(completed.is_some());
        let (run_state, started): (String, Option<DateTime<Utc>>) = sqlx_core::query_as::query_as(
            "select state::text, started_at from relay.runs where id = $1",
        )
        .bind(run)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(run_state, "active");
        assert!(started.is_some());
        // Two ready tasks on the run, deps mapped to ids, the run's repo.
        let tasks: Vec<(Uuid, String, String, Vec<Uuid>, String, Option<Uuid>)> =
            sqlx_core::query_as::query_as(
                "select id, title, state::text, deps, repo_key, lane_id from relay.tasks
                 where run_id = $1 and phase <> 'planning' order by id",
            )
            .bind(run)
            .fetch_all(pg.pool())
            .await
            .unwrap();
        assert_eq!(tasks.len(), 2);
        let t1 = tasks.iter().find(|t| t.1 == "Apply schema deltas").unwrap();
        let t2 = tasks.iter().find(|t| t.1 == "Add claim handlers").unwrap();
        assert_eq!((t1.2.as_str(), t1.4.as_str(), t1.5), ("ready", "github.com/o/r", None));
        assert!(t1.3.is_empty());
        assert_eq!(t2.3, vec![t1.0]);
        // The pool now offers t1 first (unblocked), then t2 as an early claim.
        match pg.relay_claim_next(u1(), a2, t0()).await.unwrap() {
            RelayClaim::Task(t) => assert_eq!(t.task_id, t1.0),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn rejecting_task0_sends_it_to_rework_with_the_critique() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let (run, task0) = fx_task0_under_review(&pg, c1, a1, a2, plan_report(&["t1"])).await;
        let mut input = review_input();
        input.verdict = ReviewVerdict::ChangesRequested;
        input.findings = vec![RelayFindingInput {
            severity: RelayFindingSeverity::High,
            class: "unverified_claim".into(),
            text: "t2's acceptance is not executable".into(),
            file: None,
            line: None,
        }];
        let out = pg.relay_submit_review(u1(), a1, task0, input).await.unwrap();
        assert_eq!((out.state, out.round), (RelayTaskState::Rework, 2));
        // The run stays planning with Task 0 alone; the critique is on record.
        let (run_state, n_tasks): (String, i64) = sqlx_core::query_as::query_as(
            "select r.state::text, (select count(*) from relay.tasks t where t.run_id = r.id)
             from relay.runs r where r.id = $1",
        )
        .bind(run)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!((run_state.as_str(), n_tasks), ("planning", 1));
        let findings: serde_json::Value = sqlx_core::query_scalar::query_scalar(
            "select props->'findings' from relay.actions where kind = 'reviewed'",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(findings[0]["class"], "unverified_claim");
    }

    #[tokio::test]
    async fn approving_task0_with_an_invalid_plan_is_refused_and_leaves_the_review_open() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        // t2 depends on itself: a cycle.
        let (run, task0) = fx_task0_under_review(&pg, c1, a1, a2, plan_report(&["t2"])).await;
        let err = pg.relay_submit_review(u1(), a1, task0, review_input()).await.unwrap_err();
        match err {
            RelayError::PlanInvalid(msg) => assert!(msg.contains("t2"), "{msg}"),
            other => panic!("{other:?}"),
        }
        // Nothing moved: still in review, the claim intact, no verdict row,
        // the run still planning, no tasks unpacked.
        let (state, claimed_by): (String, Option<Uuid>) = sqlx_core::query_as::query_as(
            "select state::text, review_claimed_by from relay.tasks where id = $1",
        )
        .bind(task0)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!((state.as_str(), claimed_by), ("in_review", Some(a1)));
        let reviewed: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.actions where kind = 'reviewed'",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(reviewed, 0);
        let (run_state, n_tasks): (String, i64) = sqlx_core::query_as::query_as(
            "select r.state::text, (select count(*) from relay.tasks t where t.run_id = r.id)
             from relay.runs r where r.id = $1",
        )
        .bind(run)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!((run_state.as_str(), n_tasks), ("planning", 1));
        // A report with no plan block at all is refused the same way.
        let (_, task0b) = {
            let (i3,) = (v7(0xc5),);
            fx_item(&pg, u1(), i3, "backlog", Some("github.com/o/r"), None).await;
            let out = pg.relay_create_run(u1(), run_input(Some(c1), vec![i3]), t0()).await.unwrap();
            // A2 still holds Task 0 (working → in_review floats it): release the review claim on the first so A1 can claim this one.
            pg.relay_release_task(release(a1, task0, None)).await.unwrap();
            pg.relay_claim_task(u1(), a2, out.started.as_ref().unwrap().planning_task_id, t0())
                .await
                .unwrap();
            pg.relay_report_task(
                u1(),
                a2,
                out.started.as_ref().unwrap().planning_task_id,
                task0_report("I planned it in prose.".into()),
            )
            .await
            .unwrap();
            pg.relay_claim_review(u1(), a1, out.started.as_ref().unwrap().planning_task_id, t0())
                .await
                .unwrap();
            (out.run_id, out.started.as_ref().unwrap().planning_task_id)
        };
        let err = pg.relay_submit_review(u1(), a1, task0b, review_input()).await.unwrap_err();
        assert!(matches!(err, RelayError::PlanInvalid(_)), "{err:?}");
    }

    #[tokio::test]
    async fn run_completes_when_every_task_is_done() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        // R1: both tasks finished (one done, one cancelled). R2: one still
        // working. R3: active with no tasks at all. R4: planning.
        let (r1, r2, r3, r4) = (v7(0xd1), v7(0xd2), v7(0xd3), v7(0xd4));
        fx_run(&pg, u1(), r1, c1, "active").await;
        fx_run(&pg, u1(), r2, c1, "active").await;
        fx_run(&pg, u1(), r3, c1, "active").await;
        fx_run(&pg, u1(), r4, c1, "planning").await;
        for (n, run, lane, state) in [
            (0xd5, r1, Some(a2), "done"),
            (0xd6, r1, None, "cancelled"),
            (0xd7, r2, Some(a2), "working"),
            (0xd8, r2, None, "ready"),
        ] {
            let t = v7(n);
            fx_task(&pg, u1(), t, c1, lane, state, "impl", 1).await;
            sqlx_core::query::query("update relay.tasks set run_id = $1 where id = $2")
                .bind(run)
                .bind(t)
                .execute(pg.pool())
                .await
                .unwrap();
        }
        let mut tx = pg.pool().begin().await.unwrap();
        let completed = PgStore::relay_complete_runs(&mut tx, t0()).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(completed, vec![(r1, c1)]);
        let rows: Vec<(Uuid, String, Option<DateTime<Utc>>)> = sqlx_core::query_as::query_as(
            "select id, state::text, completed_at from relay.runs where user_id = $1 order by id",
        )
        .bind(u1())
        .fetch_all(pg.pool())
        .await
        .unwrap();
        let by_id = |id: Uuid| rows.iter().find(|r| r.0 == id).unwrap();
        assert_eq!((by_id(r1).1.as_str(), by_id(r1).2), ("completed", Some(t0())));
        assert_eq!(by_id(r2).1, "active");
        assert_eq!(by_id(r3).1, "active");
        assert_eq!(by_id(r4).1, "planning");
        // A second pass finds nothing new.
        let mut tx = pg.pool().begin().await.unwrap();
        assert!(PgStore::relay_complete_runs(&mut tx, t0()).await.unwrap().is_empty());
        tx.commit().await.unwrap();
    }

    /// #393: completing a run archives its rows — the run, its tasks, its
    /// run_items, its tasks' actions — and the queue items stay live.
    ///
    /// MUTATION: drop the archive call from the sweep — rows stay live.
    #[tokio::test]
    async fn completing_a_run_archives_its_rows_and_keeps_items_live() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let r1 = fxid();
        fx_run(&pg, u1(), r1, c1, "active").await;
        let t1 = fxid();
        fx_task(&pg, u1(), t1, c1, Some(a2), "done", "impl", 1).await;
        sqlx_core::query::query("update relay.tasks set run_id = $1 where id = $2")
            .bind(r1)
            .bind(t1)
            .execute(pg.pool())
            .await
            .unwrap();
        let item = fxid();
        fx_item(&pg, u1(), item, "backlog", Some("github.com/o/r"), Some(0)).await;
        sqlx_core::query::query(
            "insert into relay.run_items (user_id, run_id, item_id, position) values ($1, $2, $3, 0)",
        )
        .bind(u1())
        .bind(r1)
        .bind(item)
        .execute(pg.pool())
        .await
        .unwrap();
        let action = fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t1),
                lane: Some(a2),
                kind: "reported",
                body: Some("did it"),
                report_md: None,
                props: serde_json::json!({}),
                reply_to: None,
                round: Some(1),
                phase: Some("impl"),
            },
        )
        .await;

        let mut tx = pg.pool().begin().await.unwrap();
        let completed = PgStore::relay_complete_runs(&mut tx, t0()).await.unwrap();
        assert!(completed.iter().any(|(id, _)| *id == r1));
        // Only this test's run: another test's completed run is not ours to move.
        PgStore::relay_archive_runs(&mut tx, &[r1], t0()).await.unwrap();
        tx.commit().await.unwrap();

        let live: (i64,) =
            sqlx_core::query_as::query_as("select count(*) from relay.runs where id = $1")
                .bind(r1)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(live.0, 0, "the run left the live schema");
        let archived: (i64,) = sqlx_core::query_as::query_as(
            "select count(*) from relay_archive.runs where id = $1 and archived_at is not null",
        )
        .bind(r1)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(archived.0, 1, "the run sits in the archive");
        for (table, col, id) in
            [("tasks", "id", t1), ("run_items", "run_id", r1), ("actions", "id", action)]
        {
            let live: (i64,) = sqlx_core::query_as::query_as(&format!(
                "select count(*) from relay.{table} where {col} = $1"
            ))
            .bind(id)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            assert_eq!(live.0, 0, "{table} left live");
            let kept: (i64,) = sqlx_core::query_as::query_as(&format!(
                "select count(*) from relay_archive.{table} where {col} = $1"
            ))
            .bind(id)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            assert_eq!(kept.0, 1, "{table} archived");
        }
        let item_live: (i64,) =
            sqlx_core::query_as::query_as("select count(*) from relay.items where id = $1")
                .bind(item)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(item_live.0, 1, "the queue item stays live");

        // Scrub the archive rows so later runs start clean.
        for (table, col, id) in [
            ("runs", "id", r1),
            ("tasks", "id", t1),
            ("run_items", "run_id", r1),
            ("actions", "id", action),
        ] {
            sqlx_core::query::query(&format!("delete from relay_archive.{table} where {col} = $1"))
                .bind(id)
                .execute(pg.pool())
                .await
                .unwrap();
        }
        sqlx_core::query::query("delete from relay.items where id = $1")
            .bind(item)
            .execute(pg.pool())
            .await
            .unwrap();
    }

    /// #393: the sweep archives every ended run still live — including a
    /// cancelled run that ended before archival deployed — and reports it.
    ///
    /// MUTATION: archive only newly completed runs — the old cancelled run stays live.
    #[tokio::test]
    async fn sweep_archives_cancelled_runs_left_live() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, _, _, _) = fx_two_crews(&pg).await;
        let r1 = fxid();
        fx_run(&pg, u1(), r1, c1, "cancelled").await;
        sqlx_core::query::query("update relay.runs set completed_at = $1 where id = $2")
            .bind(t0())
            .bind(r1)
            .execute(pg.pool())
            .await
            .unwrap();
        let r2 = fxid();
        fx_run(&pg, u1(), r2, c1, "active").await;

        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert!(rep.archived_runs.iter().any(|(id, _)| *id == r1));

        let live: (i64,) =
            sqlx_core::query_as::query_as("select count(*) from relay.runs where id = $1")
                .bind(r1)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(live.0, 0);
        let open: (i64,) =
            sqlx_core::query_as::query_as("select count(*) from relay.runs where id = $1")
                .bind(r2)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(open.0, 1, "active runs stay live");
        sqlx_core::query::query("delete from relay_archive.runs where id = $1")
            .bind(r1)
            .execute(pg.pool())
            .await
            .unwrap();
        sqlx_core::query::query("delete from relay.runs where id = $1")
            .bind(r2)
            .execute(pg.pool())
            .await
            .unwrap();
    }

    /// #393: the sweep purges archive rows past 30 days and keeps younger
    /// ones; live rows are never purged.
    ///
    /// MUTATION: drop the purge call from the sweep — old rows stay.
    #[tokio::test]
    async fn sweep_purges_archive_rows_past_30_days() {
        let pg = PgStore::test_store().await;
        let (old, young, live) = (fxid(), fxid(), fxid());
        for (id, days) in [(old, 31), (young, 29)] {
            sqlx_core::query::query(
                "insert into relay_archive.runs (user_id, id, title, goal, state, archived_at) \
                 values ($1, $2, 'R', 'G', 'completed', $3)",
            )
            .bind(u1())
            .bind(id)
            .bind(t0() - chrono::Duration::days(days))
            .execute(pg.pool())
            .await
            .unwrap();
        }
        sqlx_core::query::query(
            "insert into relay_archive.tasks (user_id, id, crew_id, run_id, repo_key, title, phase, \
                    state, archived_at) \
             values ($1, $2, $3, $4, 'github.com/o/r', 'T', 'impl', 'cancelled', $5)",
        )
        .bind(u1())
        .bind(live)
        .bind(v7(0xc1))
        .bind(old)
        .bind(t0() - chrono::Duration::days(31))
        .execute(pg.pool())
        .await
        .unwrap();

        let mut tx = pg.pool().begin().await.unwrap();
        let (purged, deleted) = PgStore::relay_purge_archive(&mut tx, t0(), 1000).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(purged, 2, "the old run and its task");
        assert_eq!(deleted, vec![old]);

        for (table, id, want) in [("runs", old, 0), ("runs", young, 1), ("tasks", live, 0)] {
            let n: (i64,) = sqlx_core::query_as::query_as(&format!(
                "select count(*) from relay_archive.{table} where id = $1"
            ))
            .bind(id)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            assert_eq!(n.0, want, "{table} {id}");
        }
        sqlx_core::query::query("delete from relay_archive.runs where id = $1")
            .bind(young)
            .execute(pg.pool())
            .await
            .unwrap();
    }

    /// #393: PastRuns survives archival — an archived run still lists with
    /// its task counts and delete_after.
    ///
    /// MUTATION: read run_list from live only — the archived run vanishes.
    #[tokio::test]
    async fn archived_runs_still_list_with_counts_and_delete_after() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let r1 = fxid();
        fx_run(&pg, u1(), r1, c1, "active").await;
        let t1 = fxid();
        fx_task(&pg, u1(), t1, c1, Some(a2), "done", "impl", 1).await;
        sqlx_core::query::query("update relay.tasks set run_id = $1 where id = $2")
            .bind(r1)
            .bind(t1)
            .execute(pg.pool())
            .await
            .unwrap();
        let mut tx = pg.pool().begin().await.unwrap();
        let completed = PgStore::relay_complete_runs(&mut tx, t0()).await.unwrap();
        assert!(completed.iter().any(|(id, _)| *id == r1));
        PgStore::relay_archive_runs(&mut tx, &[r1], t0()).await.unwrap();
        tx.commit().await.unwrap();

        let runs = pg.relay_runs(u1()).await.unwrap();
        let hit = runs["archived"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == r1.to_string())
            .unwrap_or_else(|| panic!("archived run missing: {runs}"))
            .clone();
        assert_eq!(hit["total_tasks"], 1);
        assert_eq!(hit["done_tasks"], 1);
        assert!(hit["delete_after"].is_string(), "{hit}");

        let detail = pg.relay_run_detail(u1(), r1).await.unwrap();
        assert_eq!(detail["tasks_by_state"]["done"].as_array().unwrap().len(), 1);
        assert_eq!(detail["tasks_by_state"]["done"][0]["id"], t1.to_string());
        let task = pg.relay_task_view(u1(), c1, t1).await.unwrap();
        assert_eq!(task["task"]["title"], "T");
        assert_eq!(task["task"]["state"], "done");

        // An archived run's events go id-only: the app re-reads Now
        // (band drops) and the run list (Past runs keeps it).
        let row = pg.relay_run_row(r1).await.unwrap();
        assert!(row.is_none());

        // A live task depending on the archived done task reads unblocked.
        let t2 = fxid();
        fx_task(&pg, u1(), t2, c1, None, "ready", "impl", 1).await;
        sqlx_core::query::query("update relay.tasks set deps = $1 where id = $2")
            .bind(vec![t1])
            .bind(t2)
            .execute(pg.pool())
            .await
            .unwrap();
        let unmet: (i64,) = sqlx_core::query_as::query_as(
            "select count(*) from relay.task_queue where task_id = $1 and claim_eligibility = 'ready_unblocked'",
        )
        .bind(t2)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(unmet.0, 1, "dep on archived done task is met");
        sqlx_core::query::query("delete from relay.tasks where id = $1")
            .bind(t2)
            .execute(pg.pool())
            .await
            .unwrap();

        // Cancelled is not done, archived or not.
        let tc = fxid();
        sqlx_core::query::query(
            "insert into relay_archive.tasks (user_id, id, crew_id, repo_key, title, phase, state) \
             values ($1, $2, $3, 'github.com/o/r', 'T', 'impl', 'cancelled')",
        )
        .bind(u1())
        .bind(tc)
        .bind(c1)
        .execute(pg.pool())
        .await
        .unwrap();
        let unmet = unmet_deps(pg.pool(), u1(), &[t1, tc]).await.unwrap();
        assert_eq!(unmet, vec![tc], "only the cancelled dep is unmet");
        sqlx_core::query::query("delete from relay_archive.tasks where id = $1")
            .bind(tc)
            .execute(pg.pool())
            .await
            .unwrap();

        // An archived task is read-only: a lane write on it answers 404.
        let err = pg.relay_claim_task(u1(), a2, t1, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");

        for (table, col, id) in [("runs", "id", r1), ("tasks", "id", t1)] {
            sqlx_core::query::query(&format!("delete from relay_archive.{table} where {col} = $1"))
                .bind(id)
                .execute(pg.pool())
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn approving_task0_reports_the_activated_run() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let (run_id, task0) = fx_task0_under_review(&pg, c1, a1, a2, plan_report(&["t1"])).await;
        let out = pg.relay_submit_review(u1(), a1, task0, review_input()).await.unwrap();
        assert_eq!(out.run_activated, Some(run_id));
        // A plain approval activates nothing.
        let t = v7(0xd8);
        fx_branched_review(&pg, c1, a2, a1, t, None).await;
        let out = pg.relay_submit_review(u1(), a1, t, review_input()).await.unwrap();
        assert_eq!(out.run_activated, None);
    }
}
