use super::*;

/// One open person decision as Needs you shows it: the `relay.now`
/// `open_asked` payload, shaped. `relay_now` lists them;
/// `relay_decision_row` reads one for the stream (#418).
fn now_decision_json(id: &Uuid, crew_id: &Uuid, payload: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "id": id.to_string(),
        "crew_id": crew_id.to_string(),
        "task_id": payload.get("task_id"),
        "task_title": payload.get("task_title"),
        "question": payload.get("question"),
        "context": payload.get("context"),
        "options": decision_options_json(payload),
        "recommended": payload.get("recommended"),
        "response": payload.get("response").cloned().unwrap_or(serde_json::Value::Null),
        "asked_at": payload.get("asked_at"),
    })
}

/// One crew → person message as Needs you shows it: the `relay.now`
/// `person_message` payload, shaped. `relay_now` lists them;
/// `relay_person_message_row` reads one for the stream (#418).
fn now_person_message_json(
    id: &Uuid,
    crew_id: &Uuid,
    payload: &serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "id": id.to_string(),
        "crew_id": crew_id.to_string(),
        "task_id": payload.get("task_id"),
        "task_title": payload.get("task_title"),
        "from_lane_code": payload.get("from_lane_code"),
        "text": payload
            .get("text")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or(serde_json::Value::String(String::new())),
        "sent_at": payload.get("sent_at"),
    })
}

/// One open run as the sprint band shows it: the `relay.now`
/// `sprint_summary` payload with its crew. `relay_now` lists them;
/// `relay_run_row` reads one for the stream (#418).
fn now_run_json(crew_id: &Uuid, mut payload: serde_json::Value) -> serde_json::Value {
    payload["crew_id"] = serde_json::Value::String(crew_id.to_string());
    payload
}

/// One lane as the Now screen shows it: the `relay.now` lane payload,
/// shaped. `relay_now` lists them; `relay_lane_row` reads one for the
/// stream (#418), so the event and the read never disagree.
fn now_lane_json(
    id: &Uuid,
    crew_id: &Uuid,
    payload: &serde_json::Value,
    names: &sensei_model::model::catalogue::CatalogueNames,
) -> serde_json::Value {
    let family = payload.get("family").and_then(|v| v.as_str());
    let host = payload.get("host").and_then(|v| v.as_str());
    let lease_state = payload
        .get("lease")
        .and_then(|l| l.get("state"))
        .and_then(|v| v.as_str())
        .unwrap_or("queued");
    let lease_expires_at = payload
        .get("lease")
        .and_then(|l| l.get("expires_at"))
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    serde_json::json!({
        "id": id.to_string(),
        "crew_id": crew_id.to_string(),
        "code": payload.get("code"),
        "title": payload.get("title"),
        "role": payload.get("role"),
        "family": payload.get("family"),
        // #455: the catalogue names and classifies the family and the host; a
        // word it does not list reads as its own words, kind `unknown`.
        "family_name": family.map(|f| names.name(f)),
        "family_kind": family.map(|f| names.kind(f)),
        "version": payload.get("version"),
        "model": payload.get("model"),
        "lease_state": lease_state,
        "lease_expires_at": lease_expires_at,
        "limit_scope": payload.get("limit_scope"),
        "limit_resumes_at": payload.get("limit_resumes_at"),
        "limit_note": payload.get("limit_note"),
        "task": payload.get("task"),
        // Queue cutover: the name the assistant offered and the
        // review the lane holds (both the view's keys).
        "suggested_name": payload.get("suggested_name"),
        // #396: the editor the session runs in, as it said; null when it said none.
        "host": payload.get("host"),
        "host_name": host.map(|h| names.name(h)),
        "host_kind": host.map(|h| names.kind(h)),
        "reviewing": payload.get("reviewing"),
        "presence": payload.get("presence"),
    })
}

/// Add the catalogue's name for a run-task lane's family (#455), in place; a
/// null lane stays null.
fn name_family(
    lane: &mut serde_json::Value,
    names: &sensei_model::model::catalogue::CatalogueNames,
) {
    let Some(family) = lane.get("family").and_then(|f| f.as_str()).map(str::to_owned) else {
        return;
    };
    lane["family_name"] = names.name(&family).into();
}

impl PgStore {
    /// A transaction in the Mac's zone, so timestamps the views render read
    /// as the screen's day. Fail-closed: without the zone the day is undefined.
    async fn begin_local_zone(
        &self,
    ) -> Result<sqlx_core::transaction::Transaction<'static, sqlx_postgres::Postgres>, RelayError>
    {
        let tz = sensei_relay::system_timezone().map_err(RelayError::Internal)?;
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        // `system_timezone` allows `[A-Za-z0-9_/+-]` only, so the name cannot
        // break out of the quotes (`SET` takes no binds).
        sqlx_core::query::query(&format!("SET LOCAL TIME ZONE '{tz}'"))
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
        Ok(tx)
    }

    /// One open person decision's Needs-you row, for the stream (#418);
    /// `None` when it is answered or was asked of a lane.
    pub async fn relay_decision_row(
        &self,
        decision_id: Uuid,
    ) -> Result<Option<serde_json::Value>, RelayError> {
        let mut tx = self.begin_local_zone().await?;
        let row: Option<(Uuid, Uuid, serde_json::Value)> = sqlx_core::query_as::query_as(
            "select v.id, v.crew_id, v.payload from relay.now v
             where v.section = 'open_asked' and v.id = $1",
        )
        .bind(decision_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(row.map(|(id, crew_id, payload)| now_decision_json(&id, &crew_id, &payload)))
    }

    /// One unread crew → person message's Needs-you row, for the stream
    /// (#418); `None` when it is read or was not to the person. Reading it
    /// here writes no receipt: only the person's own Now read does.
    pub async fn relay_person_message_row(
        &self,
        message_id: Uuid,
    ) -> Result<Option<serde_json::Value>, RelayError> {
        let mut tx = self.begin_local_zone().await?;
        let row: Option<(Uuid, Uuid, serde_json::Value)> = sqlx_core::query_as::query_as(
            "select v.id, v.crew_id, v.payload from relay.now v
             where v.section = 'person_message' and v.id = $1",
        )
        .bind(message_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(row.map(|(id, crew_id, payload)| now_person_message_json(&id, &crew_id, &payload)))
    }

    /// One item's queue row for the stream (#418): where it stands, the id
    /// the screen keys it by, and the row; `None` once it left the queue
    /// (planned, done) or never was.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    pub async fn relay_item_row(
        &self,
        item_id: Uuid,
    ) -> Result<Option<(QueueStage, String, serde_json::Value)>, RelayError> {
        let row: Option<(
            String,
            Uuid,
            Option<String>,
            Option<Uuid>,
            String,
            String,
            Option<Vec<String>>,
            Option<Uuid>,
            Option<String>,
            Option<String>,
            Option<i32>,
        )> = sqlx_core::query_as::query_as(
            "select state::text, id, repo_key, workspace_id, kind::text, title, tags, added_by,
                        ticket_provider, ticket_key, position
                 from relay.items where id = $1 and state in ('triage', 'backlog')",
        )
        .bind(item_id)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some((
            state,
            id,
            repo_key,
            workspace_id,
            kind,
            title,
            tags,
            added_by,
            provider,
            key,
            position,
        )) = row
        else {
            return Ok(None);
        };
        let stage = if state == "triage" { QueueStage::Triage } else { QueueStage::Backlog };
        let position = if stage == QueueStage::Triage { None } else { position };
        let cols =
            (id, repo_key, workspace_id, kind, title, tags, added_by, provider, key, position);
        let (screen_id, row) = queue_item_json(stage, cols)?;
        Ok(Some((stage, screen_id, row)))
    }

    /// One task's header as the task view serves it, for the stream
    /// (#418); `None` when the task is not there.
    pub async fn relay_task_row(
        &self,
        task_id: Uuid,
    ) -> Result<Option<serde_json::Value>, RelayError> {
        let owner: Option<(Uuid, Uuid)> =
            sqlx_core::query_as::query_as("select user_id, crew_id from relay.tasks where id = $1")
                .bind(task_id)
                .fetch_optional(self.pool())
                .await
                .map_err(db_err)?;
        let Some((user_id, crew_id)) = owner else {
            return Ok(None);
        };
        let mut view = self.relay_task_view(user_id, crew_id, task_id).await?;
        Ok(Some(view["task"].take()))
    }

    /// One open run's band row, for the stream (#418); `None` once the run
    /// left the band (completed, archived, deleted) or was never there.
    pub async fn relay_run_row(
        &self,
        run_id: Uuid,
    ) -> Result<Option<serde_json::Value>, RelayError> {
        let mut tx = self.begin_local_zone().await?;
        let row: Option<(Uuid, serde_json::Value)> = sqlx_core::query_as::query_as(
            "select v.crew_id, v.payload from relay.now v
             where v.section = 'sprint_summary' and v.id = $1",
        )
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        // No archived fallback: an ended run's events go id-only by design —
        // the app re-reads Now (which no longer lists it) and the run list
        // (which spans live and archive), dropping the band and keeping
        // Past runs. Attaching an archived row would merge it into the live
        // entity state instead (#393).
        tx.commit().await.map_err(db_err)?;
        Ok(row.map(|(crew_id, payload)| now_run_json(&crew_id, payload)))
    }

    /// One lane's Now row, for the stream (#418); `None` when the lane is
    /// not there. Keyed by the lane alone: the relay socket is this
    /// machine's, like every relay event on it.
    pub async fn relay_lane_row(
        &self,
        lane_id: Uuid,
    ) -> Result<Option<serde_json::Value>, RelayError> {
        let mut tx = self.begin_local_zone().await?;
        let row: Option<(Uuid, Uuid, serde_json::Value)> = sqlx_core::query_as::query_as(
            "select v.id, v.crew_id, v.payload from relay.now v
             where v.section = 'lane' and v.id = $1",
        )
        .bind(lane_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        let names = self.relay_catalogue_names().await?;
        Ok(row.map(|(id, crew_id, payload)| now_lane_json(&id, &crew_id, &payload, &names)))
    }

    /// `RelayNow`, exactly per `relay-api.ts` — crews, facets, lanes,
    /// decisions, triage, today's completions, today counts, resources.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    pub async fn relay_now(
        &self,
        user_id: Uuid,
        filter: RelayReadFilter,
    ) -> Result<serde_json::Value, RelayError> {
        // The completed window is the session-local day, and this is the one
        // relay read with a day window — so the transaction sets the Mac zone
        // locally (the pool stays UTC for metrics; L0 ruling 2026-11-06).
        let mut tx = self.begin_local_zone().await?;
        // The filter selects crews; lanes/decisions/completed/today follow
        // theirs. Facets stay global (the band's choices, not its result).
        let crews: Vec<(
            Uuid,
            Option<String>,
            Option<Uuid>,
            Option<String>,
            String,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
        )> = sqlx_core::query_as::query_as(
            "select id, repo_key, workspace_id, goal, status, started_at, heartbeat_at
             from relay.crews
             where user_id = $1
               and ($2::text is null or repo_key = $2)
               and ($3::uuid is null or workspace_id = $3)
             order by coalesce(heartbeat_at, started_at) desc, started_at desc, id",
        )
        .bind(user_id)
        .bind(filter.repo_key.as_deref())
        .bind(filter.workspace_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let crew_ids: Vec<Uuid> = crews.iter().map(|c| c.0).collect();
        // What waits on the person — questions, messages — is an open crew's only: a
        // closed crew's would sit in Needs you with no one to answer (#426).
        let open_ids: Vec<Uuid> = crews.iter().filter(|c| c.4 != "closed").map(|c| c.0).collect();
        // A closed crew still scopes what it did today (completed, today's counts),
        // but it is not a crew on the screen (#426): the screen takes the first crew
        // as its own, and a closed one would take runs it can never start. First
        // is most-recently-active (#589): the select orders by last activity,
        // so a crew left open never hides the live one.
        let crews_json: Vec<serde_json::Value> = crews
            .iter()
            .filter(|c| c.4 != "closed")
            .map(|(id, repo_key, workspace_id, goal, status, started_at, heartbeat_at)| {
                serde_json::json!({
                    "id": id.to_string(),
                    "repo_key": repo_key,
                    "workspace_id": workspace_id.map(|id| id.to_string()),
                    "goal": goal,
                    "status": status,
                    "started_at": iso(*started_at),
                    "heartbeat_at": heartbeat_at.map(iso),
                })
            })
            .collect();
        let repos: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "select distinct repo_key from relay.crews
             where user_id = $1 and repo_key is not null order by 1",
        )
        .bind(user_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let workspaces: Vec<(Uuid, String)> = sqlx_core::query_as::query_as(
            "select distinct w.id, w.name from relay.crews c
             join published.workspaces w on w.id = c.workspace_id
             where c.user_id = $1 and c.workspace_id is not null order by w.name",
        )
        .bind(user_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        // Lane rows come from the `relay.now` view (needs_answer is its
        // rule); the row id/crew are the view's columns.
        let mut lanes: Vec<(Uuid, Uuid, serde_json::Value)> = sqlx_core::query_as::query_as(
            "select v.id, v.crew_id, v.payload from relay.now v
                 where v.user_id = $1 and v.section = 'lane' and v.crew_id = any($2)",
        )
        .bind(user_id)
        .bind(crew_ids.clone())
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        lanes.sort_by(|a, b| {
            let rank = |id: &Uuid| crew_ids.iter().position(|c| c == id).unwrap_or(usize::MAX);
            let code = |p: &serde_json::Value| {
                p.get("code").and_then(|v| v.as_str()).unwrap_or_default().to_owned()
            };
            (rank(&a.1), code_rank(&code(&a.2))).cmp(&(rank(&b.1), code_rank(&code(&b.2))))
        });
        let names = self.relay_catalogue_names().await?;
        let lanes_json: Vec<serde_json::Value> = lanes
            .iter()
            .map(|(id, crew_id, payload)| now_lane_json(id, crew_id, payload, &names))
            .collect();
        // The sprint band: one row per open run with its counts, in the
        // order the person created them (the view's `sprint_summary`).
        let runs: Vec<(Uuid, serde_json::Value)> = sqlx_core::query_as::query_as(
            "select v.crew_id, v.payload from relay.now v
             where v.user_id = $1 and v.section = 'sprint_summary' and v.crew_id = any($2)
             order by v.payload->>'created_at', v.id",
        )
        .bind(user_id)
        .bind(crew_ids.clone())
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let runs_json: Vec<serde_json::Value> =
            runs.into_iter().map(|(crew_id, payload)| now_run_json(&crew_id, payload)).collect();
        // #422: every task of an open run, so Now groups its lanes by run — waiting
        // tasks by priority (Task 0, then the item's backlog position), done ones in
        // the order they ran — attributed to the implementing lane and the lane whose
        // review came last. Minted order (uuid v7) is the plan's order. A value
        // nobody reported stays null (D83).
        let run_task_rows: Vec<(serde_json::Value, Option<DateTime<Utc>>, Option<DateTime<Utc>>)> =
            sqlx_core::query_as::query_as(
            "select jsonb_build_object(
                 'task_id', t.id, 'run_id', t.run_id, 'crew_id', t.crew_id,
                 'title', t.title, 'phase', t.phase, 'state', t.state, 'round', t.round,
                 'position', i.position,
                 'step', (select s->>'title' from jsonb_array_elements(t.steps) with ordinality e(s, n)
                          where s->>'state' = 'open' order by n limit 1),
                 'lane', case when l.id is null then null else jsonb_build_object(
                     'id', l.id, 'code', l.code, 'suggested_name', l.suggested_name,
                     'family', l.family, 'version', l.version, 'model', l.model) end,
                 'reviewer', case when rv.id is null then null else jsonb_build_object(
                     'id', rv.id, 'code', rv.code, 'suggested_name', rv.suggested_name,
                     'family', rv.family, 'version', rv.version, 'model', rv.model) end),
                 t.assigned_at, t.completed_at
             from relay.tasks t
             join relay.runs r on r.user_id = t.user_id and r.id = t.run_id
                              and r.state in ('planning', 'active')
             left join relay.items i on i.user_id = t.user_id and i.id = t.item_id
             left join relay.lanes l on l.user_id = t.user_id and l.id = t.lane_id
             left join lateral (
                 select a.lane_id from relay.actions a
                 where a.user_id = t.user_id and a.task_id = t.id and a.kind = 'reviewed'
                 order by a.created_at desc, a.id desc limit 1) ra on true
             left join relay.lanes rv on rv.user_id = t.user_id and rv.id = ra.lane_id
             where t.user_id = $1 and t.crew_id = any($2) and t.state <> 'cancelled'
             order by t.id",
        )
        .bind(user_id)
        .bind(crew_ids.clone())
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let run_tasks: Vec<serde_json::Value> = run_task_rows
            .into_iter()
            .map(|(mut row, claimed_at, completed_at)| {
                row["claimed_at"] = claimed_at.map(iso).into();
                row["completed_at"] = completed_at.map(iso).into();
                for who in ["lane", "reviewer"] {
                    name_family(&mut row[who], &names);
                }
                row
            })
            .collect();
        // The review queue's head: every report waiting for a reviewer,
        // oldest first (the view's `floating_review`).
        let floating: Vec<(Uuid, serde_json::Value)> = sqlx_core::query_as::query_as(
            "select v.crew_id, v.payload from relay.now v
             where v.user_id = $1 and v.section = 'floating_review' and v.crew_id = any($2)
             order by v.payload->>'reported_at', v.id",
        )
        .bind(user_id)
        .bind(crew_ids.clone())
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let floating_json: Vec<serde_json::Value> = floating
            .into_iter()
            .map(|(crew_id, mut payload)| {
                payload["crew_id"] = serde_json::Value::String(crew_id.to_string());
                payload
            })
            .collect();
        let decisions: Vec<(Uuid, Uuid, serde_json::Value)> = sqlx_core::query_as::query_as(
            "select v.id, v.crew_id, v.payload from relay.now v
             where v.user_id = $1 and v.section = 'open_asked' and v.crew_id = any($2)
             order by v.payload->>'asked_at' desc, v.id desc",
        )
        .bind(user_id)
        .bind(open_ids.clone())
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let decisions_json: Vec<serde_json::Value> = decisions
            .iter()
            .map(|(id, crew_id, payload)| now_decision_json(id, crew_id, payload))
            .collect();
        // Q2 part 2: crew → person mail for Needs-you, newest first.
        // Reading walks the envelope's receipt ladder for the person
        // reader (who is no lane, so the receipts' lane is null):
        // inclusion delivers, a later fetch reads, and the view retires
        // read rows — one transaction with the read, no ack tool.
        let person_rows: Vec<(Uuid, Uuid, serde_json::Value)> = sqlx_core::query_as::query_as(
            "select v.id, v.crew_id, v.payload from relay.now v
                 where v.user_id = $1 and v.section = 'person_message' and v.crew_id = any($2)
                 order by v.payload->>'sent_at' desc, v.id desc",
        )
        .bind(user_id)
        .bind(open_ids.clone())
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let mut person_json = Vec::with_capacity(person_rows.len());
        for (id, crew_id, payload) in &person_rows {
            person_json.push(now_person_message_json(id, crew_id, payload));
            let kinds: Vec<String> = sqlx_core::query_scalar::query_scalar(
                "select kind::text from relay.actions
                 where user_id = $1 and lane_id is null and reply_to = $2
                   and kind in ('delivered', 'read')",
            )
            .bind(user_id)
            .bind(id)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_err)?;
            let receipt = if !kinds.iter().any(|k| k == "delivered") {
                "delivered"
            } else if !kinds.iter().any(|k| k == "read") {
                "read"
            } else {
                continue;
            };
            let receipt_task: Option<Uuid> =
                payload.get("task_id").and_then(|v| v.as_str()).and_then(|s| s.parse().ok());
            sqlx_core::query::query(
                "insert into relay.actions
                   (user_id, id, crew_id, task_id, lane_id, kind, reply_to, props)
                 values ($1, $2, $3, $4, $5, $6::relay.action_kind, $7, '{}')",
            )
            .bind(user_id)
            .bind(new_id())
            .bind(crew_id)
            .bind(receipt_task)
            .bind(None::<Uuid>)
            .bind(receipt)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
        }
        // Triage counts are computed in SQL (the view's `triage_count` row
        // cannot take the item-side filter): manual rows plus one row per
        // tracker provider, sprints null until slice 2's pull.
        let manual: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.items
             where user_id = $1 and state = 'triage' and ticket_provider is null
               and ($2::text is null or repo_key = $2)
               and ($3::uuid is null or workspace_id = $3)",
        )
        .bind(user_id)
        .bind(filter.repo_key.as_deref())
        .bind(filter.workspace_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_err)?;
        let providers: Vec<(String, i64)> = sqlx_core::query_as::query_as(
            "select ticket_provider, count(*) from relay.items
             where user_id = $1 and state = 'triage' and ticket_provider is not null
               and ($2::text is null or repo_key = $2)
               and ($3::uuid is null or workspace_id = $3)
             group by ticket_provider",
        )
        .bind(user_id)
        .bind(filter.repo_key.as_deref())
        .bind(filter.workspace_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let mut triage_json = Vec::new();
        if manual > 0 {
            triage_json.push(serde_json::json!({
                "provider": "manual",
                "sprint": serde_json::Value::Null,
                "count": manual,
            }));
        }
        let mut providers = providers;
        providers.sort_by(|a, b| a.0.cmp(&b.0));
        for (provider, count) in providers {
            parse_provider(&provider)?;
            triage_json.push(serde_json::json!({
                "provider": provider,
                "sprint": serde_json::Value::Null,
                "count": count,
            }));
        }
        // F3: planned-but-unassigned crew work (run-01's M2/M3 sat
        // `assigned` with NULL lane and appeared nowhere). One trailing
        // bucket, additive: existing provider entries keep their shape,
        // and readers of {provider, sprint, count} see an "Unassigned"
        // intake row. Done/cancelled stay out (complete or dead); a
        // coordinator polling census + its lane pull accounts for every
        // other crew task. Closed crews' leftovers stay visible: the
        // coordinator sees the crew is closed in `crews` and judges.
        let unassigned: Vec<(Uuid, Uuid, String, String, String, i32, String, Option<Uuid>)> =
            sqlx_core::query_as::query_as(
                "select t.id, t.crew_id, t.title, t.phase::text, t.state::text,
                    t.round, t.repo_key, t.item_id
             from relay.tasks t
             where t.user_id = $1 and t.crew_id = any($2) and t.lane_id is null
               and t.state not in ('done', 'cancelled')
               and ($3::text is null or t.repo_key = $3)
               and ($4::uuid is null or t.workspace_id = $4)
             order by t.state_changed_at, t.id",
            )
            .bind(user_id)
            .bind(crew_ids.clone())
            .bind(filter.repo_key.as_deref())
            .bind(filter.workspace_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_err)?;
        if !unassigned.is_empty() {
            triage_json.push(serde_json::json!({
                "provider": "unassigned",
                "sprint": serde_json::Value::Null,
                "count": unassigned.len(),
                "tasks": unassigned
                    .iter()
                    .map(
                        |(id, crew_id, title, phase, state, round, repo_key, item_id)| {
                            serde_json::json!({
                                "id": id.to_string(),
                                "crew_id": crew_id.to_string(),
                                "title": title,
                                "phase": phase,
                                "state": state,
                                "round": round,
                                "repo_key": repo_key,
                                "item_id": item_id.map(|i| i.to_string()),
                            })
                        }
                    )
                    .collect::<Vec<_>>(),
            }));
        }
        // Completions are the view's payloads, passed through untouched
        // (outcome + the session-local window are its contract).
        let completed: Vec<serde_json::Value> = sqlx_core::query_scalar::query_scalar(
            "select v.payload from relay.now v
             where v.user_id = $1 and v.section = 'completed_today' and v.crew_id = any($2)
             order by v.payload->>'completed_at' desc, v.id desc",
        )
        .bind(user_id)
        .bind(crew_ids.clone())
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let reviewed: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.actions
             where user_id = $1 and kind = 'reviewed' and crew_id = any($2)
               and created_at >= date_trunc('day', current_timestamp)",
        )
        .bind(user_id)
        .bind(crew_ids.clone())
        .fetch_one(&mut *tx)
        .await
        .map_err(db_err)?;
        let first_pass: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.actions
             where user_id = $1 and kind = 'reviewed' and crew_id = any($2)
               and round = 1 and props->>'verdict' = 'approved'
               and created_at >= date_trunc('day', current_timestamp)",
        )
        .bind(user_id)
        .bind(crew_ids.clone())
        .fetch_one(&mut *tx)
        .await
        .map_err(db_err)?;
        // A granted build lease reads if one exists (nothing in slice 1
        // writes them; the read stays honest for hand-held rows).
        let build: Option<(String, String, DateTime<Utc>)> = sqlx_core::query_as::query_as(
            "select s.resource, l.code, s.granted_at from relay.leases s
             join relay.lanes l on l.user_id = s.user_id and l.id = s.lane_id
             where s.user_id = $1 and s.kind = 'resource' and s.state = 'granted'
             order by s.granted_at desc nulls last, s.id desc limit 1",
        )
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(serde_json::json!({
            "crews": crews_json,
            "facets": {
                "repos": repos,
                "workspaces": workspaces
                    .iter()
                    .map(|(id, name)| serde_json::json!({"id": id.to_string(), "name": name}))
                    .collect::<Vec<_>>(),
            },
            "lanes": lanes_json,
            "runs": runs_json,
            "run_tasks": run_tasks,
            "floating_reviews": floating_json,
            "decisions": decisions_json,
            "person_messages": person_json,
            "triage": triage_json,
            "completed_today": completed,
            "today": {
                "completed": completed.len(),
                "reviewed": if reviewed > 0 { serde_json::json!(reviewed) } else { serde_json::Value::Null },
                "first_pass_approved": if first_pass > 0 { serde_json::json!(first_pass) } else { serde_json::Value::Null },
            },
            "resources": {
                "build_lease": build.map(|(resource, lane_code, granted_at)| serde_json::json!({
                    "resource": resource,
                    "lane_code": lane_code,
                    "granted_at": iso(granted_at),
                })),
                "disk_free_gb": disk_free_gb(),
                "disk_floor_gb": DISK_FLOOR_GB,
                "swap_free_gb": swap_free_gb(),
                "swap_floor_gb": SWAP_FLOOR_GB,
            },
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pg_store::relay::test_support::{
        ActionFx, close_holding_crew, fx_action, fx_crew, fx_floating_review, fx_item,
        fx_live_lane, fx_run, fx_second_crew, fx_task, fx_two_crews, no_filter,
        some_session_waits_on_a_lock, t0, u1, v7,
    };
    use serde_json::json;

    /// A Now fixture: U1's crew C1 on repo R with workspace W (lane A2 live,
    /// task T blocked on an open person ask), a manual triage item, and a
    /// just-merged task. Returns (crew, lane, task, workspace).
    async fn fx_now(pg: &PgStore) -> (Uuid, Uuid, Uuid, Uuid) {
        let (c1, _, _, a2, _, _) = fx_two_crews(pg).await;
        let ws = pg.create_workspace("_test:relay-now", None, None).await.unwrap();
        sqlx_core::query::query(
            "update relay.crews set repo_key = 'github.com/o/r', workspace_id = $1, goal = 'Ship' where id = $2",
        )
        .bind(ws)
        .bind(c1)
        .execute(pg.pool())
        .await
        .unwrap();
        let t = v7(0xe1);
        fx_task(pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        sqlx_core::query::query(
            "update relay.tasks set state = 'blocked', blocked_from_state = 'working', workspace_id = $1 where id = $2",
        )
        .bind(ws)
        .bind(t)
        .execute(pg.pool())
        .await
        .unwrap();
        fx_action(
            pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t),
                lane: None,
                kind: "asked",
                body: Some("Where?"),
                props: json!({
                    "context": "T waits on this.",
                    "options": [{"id": "db", "label": "Db", "detail": null}],
                    "recommended": "db",
                    "blocks": [t.to_string()],
                    "asked_of": "person",
                }),
                ..Default::default()
            },
        )
        .await;
        fx_item(pg, u1(), v7(0xe2), "triage", None, None).await;
        let done = v7(0xe3);
        fx_task(pg, u1(), done, c1, Some(a2), "done", "tests", 1).await;
        sqlx_core::query::query(
            "update relay.tasks set completed_at = current_timestamp, workspace_id = $1 where id = $2",
        )
        .bind(ws)
        .bind(done)
        .execute(pg.pool())
        .await
        .unwrap();
        fx_action(
            pg,
            u1(),
            c1,
            ActionFx {
                task: Some(done),
                lane: Some(v7(0x11)),
                kind: "merged",
                body: Some("Merged."),
                props: json!({"commits": ["abc"], "into": "develop", "gates": []}),
                ..Default::default()
            },
        )
        .await;
        (c1, a2, t, ws)
    }

    #[tokio::test]
    async fn now_serves_relay_api_shape_exactly() {
        let pg = PgStore::test_store().await;
        let (c1, a2, t, ws) = fx_now(&pg).await;
        // A repo-less crew (Q6): Q18-REC reads repo_key null, honestly.
        let c2 = v7(0xe4);
        fx_crew(&pg, u1(), c2).await;
        // Pinned starts: the founded crew is older, neither ever beat.
        for (crew, at) in [(c1, t0()), (c2, t0() + chrono::Duration::hours(1))] {
            sqlx_core::query::query("update relay.crews set started_at = $1 where id = $2")
                .bind(at)
                .bind(crew)
                .execute(pg.pool())
                .await
                .unwrap();
        }
        let now = pg.relay_now(u1(), no_filter()).await.unwrap();
        // Crews: most-recently-active first (#589) — the repo-less crew was
        // founded last and neither ever beat, so it reads first…
        let crews = now["crews"].as_array().unwrap();
        assert_eq!(crews.len(), 2);
        assert_eq!(crews[0]["id"], c2.to_string());
        assert_eq!(crews[0]["repo_key"], serde_json::Value::Null, "Q18-REC");
        let crew = &crews[1];
        assert_eq!(crew["id"], c1.to_string());
        assert_eq!(crew["repo_key"], "github.com/o/r");
        assert_eq!(crew["workspace_id"], ws.to_string());
        assert_eq!(crew["goal"], "Ship");
        assert_eq!(crew["status"], "active");
        assert!(crew["started_at"].is_string());
        assert!(crew["heartbeat_at"].is_null());
        // …facets name the filter band…
        assert_eq!(now["facets"]["repos"], json!(["github.com/o/r"]));
        assert_eq!(now["facets"]["workspaces"][0]["name"], "_test:relay-now");
        // …the lanes read by code: L1 idle, L2 with its lease and blocked task…
        assert_eq!(now["lanes"][0]["code"], "L1");
        assert_eq!(now["lanes"][0]["task"], serde_json::Value::Null);
        let lane = &now["lanes"][1];
        assert_eq!(lane["id"], a2.to_string());
        assert_eq!(lane["crew_id"], c1.to_string());
        assert_eq!(lane["code"], "L2");
        assert_eq!(lane["title"], serde_json::Value::Null);
        assert_eq!(lane["role"], "contributor");
        assert_eq!(lane["lease_state"], "granted");
        assert!(lane["lease_expires_at"].is_string());
        assert_eq!(lane["task"]["id"], t.to_string());
        assert_eq!(lane["task"]["state"], "blocked");
        assert_eq!(lane["task"]["needs_answer"], true);
        // …the open ask reads as a decision…
        let d = &now["decisions"][0];
        assert_eq!(d["task_id"], t.to_string());
        assert_eq!(d["question"], "Where?");
        assert_eq!(d["context"], "T waits on this.");
        assert_eq!(d["options"][0]["id"], "db");
        assert_eq!(d["recommended"], "db");
        assert_eq!(d.get("response"), Some(&serde_json::Value::Null), "an options decision (#389)");
        // …manual triage counts, the merged task completes today…
        assert_eq!(now["triage"], json!([{"provider": "manual", "sprint": null, "count": 1}]));
        let done = &now["completed_today"][0];
        assert_eq!(done["outcome"], "merged");
        assert_eq!(done["crew_id"], c1.to_string());
        assert_eq!(now["today"]["completed"], 1);
        assert_eq!(now["today"]["reviewed"], serde_json::Value::Null);
        assert_eq!(now["today"]["first_pass_approved"], serde_json::Value::Null);
        // …and resources read nulls with the lanes.md floors (slice 1: no
        // leases yet, so no holder).
        assert_eq!(now["resources"]["build_lease"], serde_json::Value::Null);
        assert_eq!(now["resources"]["disk_floor_gb"], 25);
        assert_eq!(now["resources"]["swap_floor_gb"], 1);
        assert!(
            now["resources"]["disk_free_gb"].is_u64() || now["resources"]["disk_free_gb"].is_null()
        );
    }

    #[tokio::test]
    async fn now_serves_runs_floating_reviews_and_the_reviewing_lane() {
        // Phase 4 reads the band and the review queue off Now: open runs
        // with their counts, floating reviews by report time, and on each
        // lane the review it holds and the name it offered. A completed
        // run leaves the band.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let a3 = v7(0x1c);
        fx_live_lane(&pg, c1, a3, "L3").await;
        sqlx_core::query::query(
            "update relay.lanes set suggested_name = 'worker-alpha' where id = $1",
        )
        .bind(a2)
        .execute(pg.pool())
        .await
        .unwrap();
        let (planning, active, done_run) = (v7(0xd1), v7(0xd2), v7(0xd3));
        fx_run(&pg, u1(), planning, c1, "planning").await;
        fx_run(&pg, u1(), active, c1, "active").await;
        fx_run(&pg, u1(), done_run, c1, "completed").await;
        let (task0, ready, floating_a, floating_b) = (v7(0xe1), v7(0xe2), v7(0xe3), v7(0xe4));
        fx_task(&pg, u1(), task0, c1, None, "ready", "planning", 1).await;
        fx_task(&pg, u1(), ready, c1, None, "ready", "impl", 1).await;
        fx_floating_review(&pg, c1, a2, floating_a).await;
        fx_floating_review(&pg, c1, a3, floating_b).await;
        for (task, run) in
            [(task0, planning), (ready, active), (floating_a, active), (floating_b, active)]
        {
            sqlx_core::query::query("update relay.tasks set run_id = $1 where id = $2")
                .bind(run)
                .bind(task)
                .execute(pg.pool())
                .await
                .unwrap();
        }
        // floating_a reported first; A1 holds floating_b's review.
        sqlx_core::query::query("update relay.tasks set state_changed_at = $1 where id = $2")
            .bind(t0() - chrono::Duration::seconds(600))
            .bind(floating_a)
            .execute(pg.pool())
            .await
            .unwrap();
        let claimed = v7(0xe5);
        fx_floating_review(&pg, c1, a3, claimed).await;
        sqlx_core::query::query(
            "update relay.tasks set review_claimed_by = $1, review_claimed_at = $2, run_id = $3
             where id = $4",
        )
        .bind(a1)
        .bind(t0())
        .bind(active)
        .bind(claimed)
        .execute(pg.pool())
        .await
        .unwrap();
        let now = pg.relay_now(u1(), no_filter()).await.unwrap();
        let runs = now["runs"].as_array().unwrap_or_else(|| panic!("{now}"));
        let ids: Vec<&str> = runs.iter().map(|r| r["run_id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec![planning.to_string(), active.to_string()], "open runs, created order");
        assert_eq!(runs[0]["state"], "planning");
        assert_eq!(runs[0]["total_tasks"], 1);
        assert_eq!(runs[1]["state"], "active");
        assert_eq!(runs[1]["total_tasks"], 4);
        assert_eq!(runs[1]["ready_tasks"], 1);
        assert_eq!(runs[1]["in_review_tasks"], 3);
        assert_eq!(runs[1]["floating_reviews"], 2);
        assert_eq!(runs[1]["title"], "Sprint");
        assert_eq!(runs[1]["crew_id"], c1.to_string());
        let floating = now["floating_reviews"].as_array().unwrap_or_else(|| panic!("{now}"));
        let ids: Vec<&str> = floating.iter().map(|f| f["task_id"].as_str().unwrap()).collect();
        assert_eq!(
            ids,
            vec![floating_a.to_string(), floating_b.to_string()],
            "oldest report first"
        );
        assert_eq!(floating[0]["author_lane_code"], "L2");
        assert_eq!(floating[0]["run_id"], active.to_string());
        assert_eq!(floating[0]["phase"], "tests");
        assert!(floating[0]["reported_at"].is_string(), "{:?}", floating[0]);
        let lanes = now["lanes"].as_array().unwrap();
        let lane = |id: Uuid| lanes.iter().find(|l| l["id"] == id.to_string()).unwrap();
        assert_eq!(lane(a1)["reviewing"]["id"], claimed.to_string());
        assert_eq!(lane(a1)["reviewing"]["phase"], "tests");
        assert_eq!(lane(a1)["reviewing"]["round"], 1);
        assert!(lane(a1)["reviewing"]["claimed_at"].is_string());
        assert_eq!(lane(a2)["reviewing"], serde_json::Value::Null);
        assert_eq!(lane(a2)["suggested_name"], "worker-alpha");
        assert_eq!(lane(a1)["suggested_name"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn now_scopes_to_user_and_filter() {
        let pg = PgStore::test_store().await;
        let (c1, ..) = fx_now(&pg).await;
        // U2's crew never leaks into U1's read (isolation: two users)…
        let now = pg.relay_now(u1(), no_filter()).await.unwrap();
        for lane in now["lanes"].as_array().unwrap() {
            assert_eq!(lane["crew_id"], c1.to_string());
        }
        // …and the filter narrows to the matching crew (derived: the filter
        // selects crews; lanes/decisions/completed follow theirs).
        let filtered = pg
            .relay_now(
                u1(),
                RelayReadFilter { workspace_id: None, repo_key: Some("github.com/other".into()) },
            )
            .await
            .unwrap();
        assert_eq!(filtered["crews"], json!([]));
        assert_eq!(filtered["lanes"], json!([]));
        let matched = pg
            .relay_now(
                u1(),
                RelayReadFilter { workspace_id: None, repo_key: Some("github.com/o/r".into()) },
            )
            .await
            .unwrap();
        assert_eq!(matched["crews"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn now_completed_midnight_pair_is_session_local() {
        let pg = PgStore::test_store().await;
        let (c1, _, a2, _, _, _) = fx_two_crews(&pg).await;
        // Midnight-sharp (in) vs a second before (out), computed in the Mac
        // zone the read runs under ((B) ruling: the pool is UTC, relay_now's
        // txn is local) — deterministic in any zone.
        let tz = sensei_relay::system_timezone().unwrap();
        for (n, off) in [(0xe5, "0 seconds"), (0xe6, "-1 seconds")] {
            let t = v7(n);
            fx_task(&pg, u1(), t, c1, Some(a2), "done", "tests", 1).await;
            sqlx_core::query::query(
                "update relay.tasks set completed_at =
                   (date_trunc('day', current_timestamp at time zone $1) at time zone $1)
                   + $2::interval where id = $3",
            )
            .bind(tz.clone())
            .bind(off)
            .bind(t)
            .execute(pg.pool())
            .await
            .unwrap();
        }
        let now = pg.relay_now(u1(), no_filter()).await.unwrap();
        let ids: Vec<&str> = now["completed_today"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["task_id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&v7(0xe5).to_string().as_str()), "{ids:?}");
        assert!(!ids.contains(&v7(0xe6).to_string().as_str()), "{ids:?}");
    }

    #[tokio::test]
    async fn now_without_crews_is_empty_not_failure() {
        let pg = PgStore::test_store().await;
        let now = pg.relay_now(v7(0xa9), no_filter()).await.unwrap();
        assert_eq!(now["crews"], json!([]));
        assert_eq!(now["today"]["completed"], 0);
    }

    /// #422: Now carries every task of an open run, with what the run groups order
    /// and attribute by — Task 0, the item's backlog position, when it was claimed
    /// and completed, the step, and the implementing and reviewing lanes.
    #[tokio::test]
    async fn now_serves_open_runs_tasks_with_priority_and_attribution() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let (run, draft) = (v7(0x5a0), v7(0x5a1));
        fx_run(&pg, u1(), run, c1, "active").await;
        fx_run(&pg, u1(), draft, c1, "draft").await;
        let (i_low, i_high) = (v7(0x5a2), v7(0x5a3));
        fx_item(&pg, u1(), i_low, "backlog", Some("github.com/o/r"), Some(3)).await;
        fx_item(&pg, u1(), i_high, "backlog", Some("github.com/o/r"), Some(1)).await;
        let (t0, done, w_low, w_high, gone, other) =
            (v7(0x5b0), v7(0x5b1), v7(0x5b2), v7(0x5b3), v7(0x5b4), v7(0x5b5));
        fx_task(&pg, u1(), t0, c1, Some(a1), "done", "planning", 1).await;
        fx_task(&pg, u1(), done, c1, Some(a2), "done", "impl", 1).await;
        fx_task(&pg, u1(), w_low, c1, None, "ready", "impl", 1).await;
        fx_task(&pg, u1(), w_high, c1, None, "ready", "impl", 1).await;
        fx_task(&pg, u1(), gone, c1, None, "cancelled", "impl", 1).await;
        fx_task(&pg, u1(), other, c1, None, "ready", "impl", 1).await;
        let set = |sql: &'static str, t: Uuid| {
            let pg = &pg;
            async move {
                sqlx_core::query::query(sql).bind(t).execute(pg.pool()).await.unwrap();
            }
        };
        for t in [t0, done, w_low, w_high, gone] {
            sqlx_core::query::query("update relay.tasks set run_id = $1 where id = $2")
                .bind(run)
                .bind(t)
                .execute(pg.pool())
                .await
                .unwrap();
        }
        sqlx_core::query::query("update relay.tasks set run_id = $1 where id = $2")
            .bind(draft)
            .bind(other)
            .execute(pg.pool())
            .await
            .unwrap();
        for (t, item) in [(w_low, i_low), (w_high, i_high)] {
            sqlx_core::query::query("update relay.tasks set item_id = $1 where id = $2")
                .bind(item)
                .bind(t)
                .execute(pg.pool())
                .await
                .unwrap();
        }
        set(
            "update relay.tasks set assigned_at = '2026-11-16T10:00:00Z',
                 completed_at = '2026-11-16T10:30:00Z',
                 steps = '[{\"key\":\"a\",\"title\":\"Write it\",\"state\":\"done\"}]' where id = $1",
            done,
        )
        .await;
        set("update relay.lanes set suggested_name = 'cobalt-lyra', model = 'claude-opus-5-5', version = '2.1' where id = $1", a2)
            .await;
        fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(done),
                lane: Some(a1),
                kind: "reviewed",
                props: json!({"verdict": "approved", "findings": []}),
                round: Some(1),
                ..Default::default()
            },
        )
        .await;

        let now = pg.relay_now(u1(), no_filter()).await.unwrap();
        let rows = now["run_tasks"].as_array().unwrap_or_else(|| panic!("{now}"));
        let ids: Vec<&str> = rows.iter().map(|r| r["task_id"].as_str().unwrap()).collect();
        // The open run's tasks in the plan's order (minted order); the cancelled one
        // and the draft run's are not on Now.
        assert_eq!(
            ids,
            vec![t0.to_string(), done.to_string(), w_low.to_string(), w_high.to_string()]
        );
        let row = |t: Uuid| rows.iter().find(|r| r["task_id"] == t.to_string()).unwrap();
        assert_eq!(row(t0)["phase"], "planning");
        assert_eq!(row(t0)["run_id"], run.to_string());
        assert_eq!(row(t0)["crew_id"], c1.to_string());
        assert_eq!(row(w_low)["position"], 3);
        assert_eq!(row(w_high)["position"], 1);
        assert_eq!(row(t0)["position"], serde_json::Value::Null);
        let d = row(done);
        assert_eq!(d["state"], "done");
        assert_eq!(d["claimed_at"], "2026-11-16T10:00:00Z");
        assert_eq!(d["completed_at"], "2026-11-16T10:30:00Z");
        assert_eq!(d["step"], serde_json::Value::Null);
        assert_eq!(d["lane"]["code"], "L2");
        assert_eq!(d["lane"]["suggested_name"], "cobalt-lyra");
        assert_eq!(d["lane"]["family"], "claude-code");
        assert_eq!(d["lane"]["version"], "2.1");
        assert_eq!(d["lane"]["model"], "claude-opus-5-5");
        assert_eq!(d["reviewer"]["code"], "L1");
        // Not reported stays null, never a default (D83).
        assert_eq!(d["reviewer"]["model"], serde_json::Value::Null);
        assert_eq!(row(w_low)["lane"], serde_json::Value::Null);
        assert_eq!(row(w_low)["reviewer"], serde_json::Value::Null);
    }

    /// #422: a held task names its current step: the first one still open.
    #[tokio::test]
    async fn now_run_task_step_is_the_first_open_step() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let run = v7(0x5c0);
        fx_run(&pg, u1(), run, c1, "active").await;
        let t = v7(0x5c1);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "impl", 1).await;
        sqlx_core::query::query("update relay.tasks set run_id = $1, steps = $2 where id = $3")
            .bind(run)
            .bind(json!([
                {"key": "a", "title": "Scaffold", "state": "done"},
                {"key": "b", "title": "Wire it up", "state": "open"},
                {"key": "c", "title": "Docs", "state": "open"},
            ]))
            .bind(t)
            .execute(pg.pool())
            .await
            .unwrap();
        let now = pg.relay_now(u1(), no_filter()).await.unwrap();
        assert_eq!(now["run_tasks"][0]["step"], "Wire it up");
    }

    #[tokio::test]
    async fn today_counts_reviews_and_first_pass() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        for (n, verdict, round, holder) in
            [(0xf7, "approved", 1, a2), (0xf8, "changes_requested", 2, a1)]
        {
            let t = v7(n);
            fx_task(&pg, u1(), t, c1, Some(holder), "in_review", "tests", round).await;
            fx_action(
                &pg,
                u1(),
                c1,
                ActionFx {
                    task: Some(t),
                    lane: Some(a1),
                    kind: "reviewed",
                    body: Some("R."),
                    props: json!({"verdict": verdict, "findings": []}),
                    round: Some(round),
                    ..Default::default()
                },
            )
            .await;
        }
        // Derived: reviewed = today's reviewed actions; first_pass_approved =
        // today's approvals at round 1. Both null when no review reported.
        let now = pg.relay_now(u1(), no_filter()).await.unwrap();
        assert_eq!(now["today"]["reviewed"], 2);
        assert_eq!(now["today"]["first_pass_approved"], 1);
    }

    // ── failure paths ──

    #[tokio::test]
    async fn relay_read_failure_is_internal_never_empty() {
        let pg = PgStore::test_store().await;
        pg.pool().close().await;
        let err = pg.relay_now(u1(), no_filter()).await.unwrap_err();
        assert!(matches!(err, RelayError::Internal(_)), "{err:?}");
    }

    #[tokio::test]
    async fn pool_default_stays_utc_for_metrics_days() {
        // (B) ruling 2026-11-06: the pool keeps the server default (UTC) —
        // metrics days are UTC and billing-adjacent. Relay's one
        // day-windowed read sets the Mac zone per-transaction instead.
        // `extract(timezone)` is 0 east of UTC only for UTC itself (any US
        // zone is hours west, DST or not), so this pins UTC-ness robustly.
        let pg = PgStore::test_store().await;
        let off: i32 =
            sqlx_core::query_scalar::query_scalar("select extract(timezone from now())::int")
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(off, 0);
    }

    #[tokio::test]
    async fn relay_now_reads_in_the_mac_zone() {
        // (B) ruling 2026-11-06 (amends `pool_timezone_is_the_mac_zone`):
        // relay_now's transaction reads under the Mac zone. Two divergence
        // instants — constructible any hour, DST-safe (PG knows tzdb):
        // Chicago-evening is in Chicago-today but UTC-tomorrow (included);
        // UTC-morning is in UTC-today but Chicago-yesterday (excluded).
        let pg = PgStore::test_store().await;
        let (c1, _, a1, _, _, _) = fx_two_crews(&pg).await;
        let tz = sensei_relay::system_timezone().unwrap();
        let evening: chrono::DateTime<chrono::Utc> = sqlx_core::query_scalar::query_scalar(
            "select (date_trunc('day', now() at time zone $1) + interval '23 hours 30 minutes')
                    at time zone $1",
        )
        .bind(tz.clone())
        .bind(tz.clone())
        .fetch_one(pg.pool())
        .await
        .unwrap();
        let morning: chrono::DateTime<chrono::Utc> = sqlx_core::query_scalar::query_scalar(
            "select (date_trunc('day', now() at time zone $1) - interval '30 minutes')
                    at time zone $1",
        )
        .bind(tz.clone())
        .bind(tz.clone())
        .fetch_one(pg.pool())
        .await
        .unwrap();
        let (t_in, t_out) = (v7(0xd4), v7(0xd5));
        fx_task(&pg, u1(), t_in, c1, Some(a1), "done", "tests", 1).await;
        fx_task(&pg, u1(), t_out, c1, Some(a1), "done", "tests", 1).await;
        // NOTE: two done tasks on one lane is legal (done is terminal).
        for (t, at) in [(t_in, evening), (t_out, morning)] {
            sqlx_core::query::query("update relay.tasks set completed_at = $1 where id = $2")
                .bind(at)
                .bind(t)
                .execute(pg.pool())
                .await
                .unwrap();
        }
        let now = pg.relay_now(u1(), no_filter()).await.unwrap();
        let done: Vec<&str> = now["completed_today"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["task_id"].as_str())
            .collect();
        assert!(done.contains(&t_in.to_string().as_str()), "{done:?}");
        assert!(!done.contains(&t_out.to_string().as_str()), "{done:?}");
    }

    // ── #589: the Now read holds the crew rows first ──

    /// A Now read racing a close waits on the crew row: reading writes
    /// delivered receipts for the person's unread messages, and a receipt
    /// for a task message would 500 the close the same way a send does.
    /// Once the close lets go, the read lands with its receipt, and the
    /// real close archives both with everything else.
    #[tokio::test]
    async fn now_racing_a_close_waits_and_receipts_archive() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xf4);
        fx_task(&pg, u1(), t, c1, None, "ready", "impl", 1).await;
        pg.relay_send_message(
            u1(),
            RelayCaller::Lane { lane_id: a2 },
            RelayMessageInput {
                to: RelayMessageTo::Person,
                task_id: Some(t),
                text: "Look".into(),
                nudge: None,
            },
        )
        .await
        .unwrap();
        let close = close_holding_crew(&pg, c1).await;
        let store = pg.clone();
        let read = tokio::spawn(async move { store.relay_now(u1(), no_filter()).await });
        assert!(some_session_waits_on_a_lock(&pg).await, "the now read never waited on the close");
        drop(close);
        let now = read.await.unwrap().unwrap();
        assert_eq!(now["crews"].as_array().unwrap().len(), 1);
        let out = pg.relay_person_close_crew(u1(), c1).await.unwrap();
        assert!(out.closed_now);
        let (live, archived): (i64, i64) = sqlx_core::query_as::query_as(
            "select (select count(*) from relay.actions where task_id = $1),
                    (select count(*) from relay_archive.actions where task_id = $1)",
        )
        .bind(t)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!((live, archived), (0, 2));
    }

    // ── #589: Now lists crews most-recently-active first ──

    /// The screen opens `crews[0]`, so Now orders crews by last activity —
    /// latest heartbeat, else latest start — and a crew left open never
    /// hides the live one.
    #[tokio::test]
    async fn now_lists_crews_most_recently_active_first() {
        let pg = PgStore::test_store().await;
        let (stale, _, _, _, _, _) = fx_two_crews(&pg).await;
        let (fresh, _) = fx_second_crew(&pg).await;
        let live = v7(0xe9);
        fx_crew(&pg, u1(), live).await;
        for (crew, started, beaten) in [
            (stale, t0(), Some(t0() + chrono::Duration::minutes(10))),
            (fresh, t0() + chrono::Duration::hours(1), None),
            (live, t0(), Some(t0() + chrono::Duration::hours(2))),
        ] {
            sqlx_core::query::query(
                "update relay.crews set started_at = $1, heartbeat_at = $2 where id = $3",
            )
            .bind(started)
            .bind(beaten)
            .bind(crew)
            .execute(pg.pool())
            .await
            .unwrap();
        }
        let now = pg.relay_now(u1(), no_filter()).await.unwrap();
        let ids: Vec<&str> =
            now["crews"].as_array().unwrap().iter().filter_map(|c| c["id"].as_str()).collect();
        assert_eq!(
            ids,
            vec![live.to_string(), fresh.to_string(), stale.to_string()],
            "latest heartbeat first, then latest start"
        );
    }
}
