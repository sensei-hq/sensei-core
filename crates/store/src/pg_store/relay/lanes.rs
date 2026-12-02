use super::*;

/// An editor's name is short: a longer host is prose, not a name (#396).
const HOST_MAX_CHARS: usize = 64;

/// The violated constraint's name, when the error names one.
fn violated_constraint(e: &sqlx_core::Error) -> Option<&str> {
    match e {
        sqlx_core::Error::Database(d) => d.constraint(),
        _ => None,
    }
}

/// The next free lane code for a crew: `L1` on an empty crew, else one past
/// the highest `L<n>` suffix. `None` when a code does not parse (the daemon
/// mints `L<n>` only — anything else is corruption, failed closed).
fn next_code(codes: &[String]) -> Option<String> {
    if codes.is_empty() {
        return Some("L1".to_string());
    }
    let mut max: Option<i64> = None;
    for code in codes {
        let n = code.strip_prefix('L').and_then(|n| n.parse::<i64>().ok())?;
        max = Some(max.map_or(n, |m| m.max(n)));
    }
    max.map(|m| format!("L{}", m + 1))
}

impl PgStore {
    /// Mint-or-join a lane (Q6). Mints the crew, the lane (next free code),
    /// its lease (granted, `now` + 300 s) and the lane token (returned raw
    /// once; stored hashed) in one transaction.
    pub async fn relay_register(
        &self,
        user_id: Uuid,
        input: RelayRegisterInput,
        now: DateTime<Utc>,
    ) -> Result<RelayRegisterOutput, RelayError> {
        let mode = register_mode(input.role, input.crew_id.map(|_| "present"));
        // #396/#455: a host is an editor's name, not prose — reported or detected.
        for value in [&input.host, &input.host_detected] {
            if value.as_deref().is_some_and(|h| h.trim().chars().count() > HOST_MAX_CHARS) {
                return Err(RelayError::Validation(format!(
                    "host names the editor in at most {HOST_MAX_CHARS} characters"
                )));
            }
        }
        // The catalogue says whether a detection is an editor; read only when one came.
        let detected = sensei_relay::host::given(input.host_detected.as_deref());
        let names = match detected {
            Some(_) => self.relay_catalogue_names().await?,
            None => sensei_model::model::catalogue::CatalogueNames::default(),
        };
        let token = Uuid::new_v4().simple().to_string();
        let token_hash = hash_lane_token(&token);
        let expires = now + Duration::seconds(LANE_LEASE_TTL_SECS as i64);
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        let crew_id = match mode {
            RegisterMode::Mint => {
                let crew_id = new_id();
                sqlx_core::query::query(
                    "insert into relay.crews (user_id, id, workspace_id, repo_key, goal, status)
                     values ($1, $2, $3, $4, $5, 'active')",
                )
                .bind(user_id)
                .bind(crew_id)
                .bind(input.workspace_id)
                .bind(input.repo_key.as_deref())
                .bind(input.goal.as_deref())
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                crew_id
            }
            RegisterMode::Join => {
                let crew_id = input.crew_id.unwrap_or_else(Uuid::nil);
                let exists: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
                    "select id from relay.crews where user_id = $1 and id = $2",
                )
                .bind(user_id)
                .bind(crew_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_err)?;
                if exists.is_none() {
                    // An archived crew is closed, not missing (#393).
                    let archived: bool = sqlx_core::query_scalar::query_scalar(
                        "select exists (select 1 from relay_archive.crews where user_id = $1 and id = $2)",
                    )
                    .bind(user_id)
                    .bind(crew_id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(db_err)?;
                    if archived {
                        return Err(RelayError::Conflict("crew is closed".into()));
                    }
                    return Err(RelayError::NotFound("crew not found".into()));
                }
                Self::relay_require_crew_open(&mut tx, user_id, crew_id).await?;
                crew_id
            }
            // #402: a contributor without crew_id joins the single active crew.
            RegisterMode::JoinActive => Self::relay_single_active_crew(&mut tx, user_id).await?.0,
        };
        let codes: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "select code from relay.lanes where user_id = $1 and crew_id = $2",
        )
        .bind(user_id)
        .bind(crew_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let lane_id = new_id();
        let code = next_code(&codes)
            .ok_or_else(|| RelayError::Internal("crew has unparseable lane codes".into()))?;
        // F2: the lane title is minted here, never null — the assistant's
        // own name when it offered one (queue cutover), else code + family
        // (`L4 · Muse`), else the bare code when the family is empty.
        let offered =
            input.suggested_name.as_deref().map(str::trim).filter(|name| !name.is_empty());
        // #455: the detected editor wins; the session's own word is the fallback.
        let resolved = sensei_relay::host::resolve_host(input.host.as_deref(), detected, &names);
        match &resolved.note {
            Some(sensei_relay::host::HostNote::Mismatch { reported, detected }) => {
                tracing::warn!(
                    lane = %code,
                    "relay: lane {code} reported host {reported}, detected {detected}; using {detected}"
                );
            }
            Some(sensei_relay::host::HostNote::IgnoredDetection { detected }) => {
                tracing::warn!(
                    lane = %code,
                    "relay: lane {code} detected host {detected} is not an editor the catalogue knows; ignored"
                );
            }
            None => {}
        }
        let host = resolved.host.as_deref();
        let title = match offered {
            Some(name) => name.to_string(),
            None if input.family.is_empty() => code.clone(),
            None => format!("{} · {}", code, input.family),
        };
        // #419 (lanes.md §16): a lane that offers no name gets a codename,
        // unique in its crew; the title stays as minted above.
        let suggested_name = match offered {
            Some(name) => Some(name.to_string()),
            None => {
                let taken: Vec<String> = sqlx_core::query_scalar::query_scalar(
                    "select suggested_name from relay.lanes
                     where user_id = $1 and crew_id = $2 and suggested_name is not null",
                )
                .bind(user_id)
                .bind(crew_id)
                .fetch_all(&mut *tx)
                .await
                .map_err(db_err)?;
                let minted = sensei_relay::mint_codename(lane_id.as_u64_pair().1, &taken);
                if minted.is_none() {
                    tracing::warn!(%crew_id, "relay register: every codename is taken; lane goes unnamed");
                }
                minted
            }
        };
        let insert_lane = sqlx_core::query::query(
            "insert into relay.lanes
               (user_id, id, crew_id, code, role, family, version, model,
                capabilities, repo, worktree, token_hash, title, suggested_name, host)
             values ($1, $2, $3, $4, $5::relay.lane_role, $6, $7, $8, $9, $10, $11, $12, $13,
                     $14, $15)",
        )
        .bind(user_id)
        .bind(lane_id)
        .bind(crew_id)
        .bind(code.as_str())
        .bind(word(input.role))
        .bind(input.family.as_str())
        .bind(input.version.as_deref())
        .bind(input.model.as_deref())
        .bind(input.capabilities.clone())
        .bind(input.repo.as_deref())
        .bind(input.worktree.as_deref())
        .bind(token_hash.as_str())
        .bind(title.as_str())
        .bind(suggested_name.as_deref())
        .bind(host)
        .execute(&mut *tx)
        .await;
        if let Err(e) = insert_lane {
            if is_unique_violation(&e) {
                // A code race (two registers minting one code) is not a
                // second coordinator: name what actually collided.
                let message = match violated_constraint(&e) {
                    Some("lanes_code_per_crew") => "crew register raced; retry".to_string(),
                    _ => "crew already has a coordinator".to_string(),
                };
                return Err(RelayError::Conflict(message));
            }
            return Err(db_err(e));
        }
        sqlx_core::query::query(
            "insert into relay.leases
               (user_id, id, crew_id, lane_id, kind, state, expires_at, granted_at)
             values ($1, $2, $3, $4, 'lane'::relay.lease_kind, 'granted'::relay.lease_state, $5, $6)",
        )
        .bind(user_id)
        .bind(new_id())
        .bind(crew_id)
        .bind(lane_id)
        .bind(expires)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        let guidance = relay_guidance_for(&input.family, input.model.as_deref());
        Ok(RelayRegisterOutput {
            lane_token: token,
            lane_id,
            lane_title: Some(title),
            suggested_name,
            crew_id,
            guidance,
        })
    }

    /// Resolve a lane caller's identity: token hash → lane. Unknown token is
    /// `Unauthorized`; an unregistered lane is `Gone` (`reregister` resumes).
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    pub async fn relay_auth_lane(
        &self,
        lane_id: Uuid,
        token: &str,
    ) -> Result<RelayLaneSession, RelayError> {
        // Live first, then the archive (#393): a closed crew's token still
        // authenticates (the credentials are valid; the crew is closed), so
        // downstream checks answer 409/410 instead of 401, and a re-close
        // stays a 200 no-op.
        let row: Option<(Uuid, Uuid, String, String, Option<DateTime<Utc>>)> =
            sqlx_core::query_as::query_as(
                "select user_id, crew_id, role::text, token_hash, unregistered_at
                 from relay.lanes_all where id = $1",
            )
            .bind(lane_id)
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?;
        let Some((user_id, crew_id, role, token_hash, unregistered_at)) = row else {
            return Err(RelayError::Unauthorized("unknown lane".into()));
        };
        if hash_lane_token(token) != token_hash {
            return Err(RelayError::Unauthorized("bad lane token".into()));
        }
        if unregistered_at.is_some() {
            return Err(RelayError::Gone("lane unregistered; reregister to resume".into()));
        }
        Ok(RelayLaneSession { user_id, crew_id, role: parse_role(&role)? })
    }

    /// Renew the lane's lease (`now` + 300 s).
    pub async fn relay_heartbeat(
        &self,
        lane_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<RelayHeartbeatOutput, RelayError> {
        let lane: Option<(Uuid, Uuid, Option<DateTime<Utc>>, bool)> =
            sqlx_core::query_as::query_as(
                "select user_id, crew_id, unregistered_at, false from relay.lanes where id = $1
                 union all
                 select user_id, crew_id, unregistered_at, true from relay_archive.lanes where id = $1",
            )
            .bind(lane_id)
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?;
        let Some((user_id, crew_id, unregistered_at, archived)) = lane else {
            return Err(RelayError::NotFound("lane not found".into()));
        };
        if unregistered_at.is_some() {
            return Err(RelayError::Gone("lane unregistered; reregister to resume".into()));
        }
        if archived {
            // The crew closed under a registered lane: gone, with the reason.
            return Err(RelayError::Gone("crew is closed".into()));
        }
        let expires = now + Duration::seconds(LANE_LEASE_TTL_SECS as i64);
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        // Lock order matches the closes: the crew row, then the lane, then
        // its leases. A close that released this lane while the heartbeat
        // waited is seen here, so a released lane is not regranted.
        sqlx_core::query::query(
            "update relay.crews set heartbeat_at = $1 where user_id = $2 and id = $3",
        )
        .bind(now)
        .bind(user_id)
        .bind(crew_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        let unregistered: Option<DateTime<Utc>> = sqlx_core::query_scalar::query_scalar(
            "select unregistered_at from relay.lanes where id = $1 for share",
        )
        .bind(lane_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_err)?;
        if unregistered.is_some() {
            return Err(RelayError::Gone("lane unregistered; reregister to resume".into()));
        }
        // Renew the current granted lease; a lane whose lease lapsed or was
        // released gets a fresh granted row (history is kept, not rewritten).
        let renewed = sqlx_core::query::query(
            "update relay.leases set expires_at = $1 where id = (
               select id from relay.leases
               where lane_id = $2 and kind = 'lane' and state = 'granted'
               order by granted_at desc nulls last, id desc limit 1)",
        )
        .bind(expires)
        .bind(lane_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        let regranted = renewed.rows_affected() == 0;
        if regranted {
            sqlx_core::query::query(
                "insert into relay.leases
                   (user_id, id, crew_id, lane_id, kind, state, expires_at, granted_at)
                 values ($1, $2, $3, $4, 'lane'::relay.lease_kind,
                         'granted'::relay.lease_state, $5, $6)",
            )
            .bind(user_id)
            .bind(new_id())
            .bind(crew_id)
            .bind(lane_id)
            .bind(expires)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
        }
        // Item 3 (Q4): the heartbeat renews the lane's held resource
        // grants alongside its lane lease. Queued rows claim no grant,
        // so they are untouched.
        sqlx_core::query::query(
            "update relay.leases set expires_at = $1
             where lane_id = $2 and kind = 'resource' and state = 'granted'",
        )
        .bind(now + Duration::seconds(RESOURCE_LEASE_TTL_SECS as i64))
        .bind(lane_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(RelayHeartbeatOutput { expires_at: expires, regranted })
    }

    /// Record a lane's quota exhaustion (re-pausable: a later report
    /// overwrites). The lease is untouched — heartbeat alone renews —
    /// and the sweep suspends the held task without expiring the lane.
    pub async fn relay_report_limit_pause(
        &self,
        lane_id: Uuid,
        input: RelayLimitPauseInput,
        now: DateTime<Utc>,
    ) -> Result<RelayLimitPauseOutput, RelayError> {
        let lane: Option<Option<DateTime<Utc>>> = sqlx_core::query_scalar::query_scalar(
            "select unregistered_at from relay.lanes where id = $1",
        )
        .bind(lane_id)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some(unregistered_at) = lane else {
            return Err(RelayError::NotFound("lane not found".into()));
        };
        if unregistered_at.is_some() {
            return Err(RelayError::Gone("lane unregistered; reregister to resume".into()));
        }
        if let Some(note) = input.note.as_deref() {
            check_summary(note, "note")?;
        }
        sqlx_core::query::query(
            "update relay.lanes set limit_paused_at = $1, limit_scope = $2::relay.limit_scope,
                    limit_resumes_at = $3, limit_note = $4
             where id = $5",
        )
        .bind(now)
        .bind(word(input.scope))
        .bind(input.resumes_at)
        .bind(input.note.as_deref())
        .bind(lane_id)
        .execute(self.pool())
        .await
        .map_err(db_err)?;
        Ok(RelayLimitPauseOutput { scope: input.scope, resumes_at: input.resumes_at })
    }

    /// Resume an unregistered (or lapsed) lane: a fresh lease plus the
    /// stored checkpoint. The token is the same one — minted once.
    pub async fn relay_reregister(
        &self,
        lane_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<RelayReregisterOutput, RelayError> {
        // The handler verifies the token first: `relay_auth_lane` answers
        // `Gone` (valid token, unregistered lane) exactly for this resume.
        let lane: Option<(Uuid, Uuid, Option<serde_json::Value>)> = sqlx_core::query_as::query_as(
            "select user_id, crew_id, checkpoint from relay.lanes_all where id = $1",
        )
        .bind(lane_id)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some((user_id, crew_id, checkpoint)) = lane else {
            return Err(RelayError::NotFound("lane not found".into()));
        };
        let expires = now + Duration::seconds(LANE_LEASE_TTL_SECS as i64);
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        Self::relay_require_crew_open(&mut tx, user_id, crew_id).await?;
        // Resuming returns the lane to live duty: no stale limit pause
        // survives the round trip.
        sqlx_core::query::query(&format!(
            "update relay.lanes set unregistered_at = null, {LIMIT_PAUSE_CLEAR} where id = $1"
        ))
        .bind(lane_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        sqlx_core::query::query(
            "insert into relay.leases
               (user_id, id, crew_id, lane_id, kind, state, expires_at, granted_at)
             values ($1, $2, $3, $4, 'lane'::relay.lease_kind,
                     'granted'::relay.lease_state, $5, $6)",
        )
        .bind(user_id)
        .bind(new_id())
        .bind(crew_id)
        .bind(lane_id)
        .bind(expires)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        // F05: interrupted work resumes where it was — a new turn, one
        // `started` row per task.
        let interrupted: Vec<(Uuid, i32, String)> = sqlx_core::query_as::query_as(
            "select id, round, phase::text from relay.tasks
             where user_id = $1 and lane_id = $2 and state = 'interrupted'
             order by id for update",
        )
        .bind(user_id)
        .bind(lane_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let mut resumed_tasks = Vec::with_capacity(interrupted.len());
        for (task_id, round, phase) in interrupted {
            let next = transition(RelayTaskState::Interrupted, TaskEvent::Resumed)
                .map_err(|_| RelayError::Conflict("task cannot resume".into()))?;
            sqlx_core::query::query(
                "update relay.tasks set state = $1::relay.task_state, state_changed_at = $2
                 where user_id = $3 and id = $4",
            )
            .bind(word(next))
            .bind(now)
            .bind(user_id)
            .bind(task_id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
            sqlx_core::query::query(
                "insert into relay.actions
                   (user_id, id, crew_id, task_id, lane_id, kind, round, phase, props, created_at)
                 values ($1, $2, $3, $4, $5, 'started'::relay.action_kind, $6,
                         $7::relay.task_phase, '{}', $8)",
            )
            .bind(user_id)
            .bind(new_id())
            .bind(crew_id)
            .bind(task_id)
            .bind(lane_id)
            .bind(round)
            .bind(phase.as_str())
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
            resumed_tasks.push(task_id);
        }
        tx.commit().await.map_err(db_err)?;
        Ok(RelayReregisterOutput {
            lane_id,
            crew_id,
            checkpoint,
            expires_at: expires,
            resumed_tasks,
        })
    }

    /// Leave: stamp `unregistered_at`, release the lane lease, and interrupt
    /// the lane's active task (a voluntary leave suspends work like a lost
    /// lease) — all in one transaction.
    pub async fn relay_unregister(
        &self,
        lane_id: Uuid,
    ) -> Result<RelayUnregisterOutput, RelayError> {
        let lane: Option<(Uuid, Uuid, Option<DateTime<Utc>>, bool)> =
            sqlx_core::query_as::query_as(
                "select user_id, crew_id, unregistered_at, false from relay.lanes where id = $1
                 union all
                 select user_id, crew_id, unregistered_at, true from relay_archive.lanes where id = $1",
            )
            .bind(lane_id)
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?;
        let Some((user_id, crew_id, unregistered_at, archived)) = lane else {
            return Err(RelayError::NotFound("lane not found".into()));
        };
        if unregistered_at.is_some() {
            return Err(RelayError::Gone("lane already unregistered".into()));
        }
        if archived {
            // The crew closed under it: already gone with the crew (#393).
            return Err(RelayError::Gone("crew is closed".into()));
        }
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        // The crew row first, like every lane task write: a close holds it,
        // then the lane; a leave that took the lane and its task first and
        // then waited on the crew for its action's key would deadlock it.
        // A close that released the lane meanwhile answers `410`.
        Self::relay_hold_lane_crew(&mut tx, user_id, lane_id).await.map_err(|e| match e {
            RelayError::Gone(_) => RelayError::Gone("lane already unregistered".into()),
            e => e,
        })?;
        let interrupted = Self::relay_unregister_tx(&mut tx, user_id, crew_id, lane_id).await?;
        tx.commit().await.map_err(db_err)?;
        Ok(RelayUnregisterOutput { interrupted })
    }

    /// End a limit pause early (F03): the lane says it is back. Returns
    /// whether a pause actually ended (false on an unpaused lane: a no-op,
    /// not an error).
    pub async fn relay_limit_resume(&self, lane_id: Uuid) -> Result<bool, RelayError> {
        let lane: Option<Option<DateTime<Utc>>> = sqlx_core::query_scalar::query_scalar(
            "select unregistered_at from relay.lanes where id = $1",
        )
        .bind(lane_id)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some(unregistered_at) = lane else {
            return Err(RelayError::NotFound("lane not found".into()));
        };
        if unregistered_at.is_some() {
            return Err(RelayError::Gone("lane unregistered; reregister to resume".into()));
        }
        let ended = sqlx_core::query::query(&format!(
            "update relay.lanes set {LIMIT_PAUSE_CLEAR} where id = $1 and limit_paused_at is not null"
        ))
        .bind(lane_id)
        .execute(self.pool())
        .await
        .map_err(db_err)?
        .rows_affected()
            > 0;
        Ok(ended)
    }

    /// Close a crew (coordinator only, F3): the crew's work is over when
    /// its lanes are gone. "Zero live lanes" counts beside the caller —
    /// the coordinator closes, then unregisters (a strict zero is
    /// uncallable: closing needs a live lane to auth). A lane is live by
    /// its lease, not its flag (#398): a registered lane with no live lane
    /// lease does not block, and close releases it through the shared
    /// unregister path (lease released, held task interrupted, resource
    /// grants freed), so a revived session finds `410`, then `409 crew is
    /// closed`. Idempotent: closing a closed crew re-asserts the state.
    /// Closed crews refuse register/reregister/plan/assign
    /// (`relay_require_crew_open`).
    pub async fn relay_close_crew(
        &self,
        user_id: Uuid,
        caller_lane: Uuid,
        crew_id: Uuid,
    ) -> Result<RelayCloseOutput, RelayError> {
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        // Lock order matches the person close: the crew, then its lanes.
        let status: Option<String> = sqlx_core::query_scalar::query_scalar(
            "select status from relay.crews where user_id = $1 and id = $2 for update",
        )
        .bind(user_id)
        .bind(crew_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        let Some(status) = status else {
            // No live row: an archived crew is already closed, not missing —
            // a re-close stays a 200 no-op, but only its coordinator lane
            // may ask (#393). Anything else is not found.
            let was_coordinator: bool = sqlx_core::query_scalar::query_scalar(
                "select exists (select 1 from relay_archive.crews c
                                 join relay_archive.lanes l
                                   on l.user_id = c.user_id and l.crew_id = c.id
                                where c.user_id = $1 and c.id = $2
                                  and l.id = $3 and l.role = 'coordinator')",
            )
            .bind(user_id)
            .bind(crew_id)
            .bind(caller_lane)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_err)?;
            if was_coordinator {
                tx.commit().await.map_err(db_err)?;
                return Ok(RelayCloseOutput {
                    crew_id,
                    status: "closed".to_string(),
                    released: vec![],
                });
            }
            return Err(RelayError::NotFound("crew not found".into()));
        };
        let own_crew = self.relay_crew_of_coordinator(user_id, caller_lane).await?;
        if own_crew != crew_id {
            return Err(RelayError::NotFound("crew not found".into()));
        }
        let mut released = Vec::new();
        if status != "closed" {
            let live = Self::relay_crew_has_live_lane(
                &mut tx,
                LiveLaneQuery { user_id, crew_id, at: None, except: Some(caller_lane) },
            )
            .await?;
            if live {
                return Err(RelayError::Conflict("crew has live lanes".into()));
            }
            let dead: Vec<Uuid> = sqlx_core::query_scalar::query_scalar(
                "select id from relay.lanes
                 where user_id = $1 and crew_id = $2 and unregistered_at is null and id <> $3
                 order by id for update",
            )
            .bind(user_id)
            .bind(crew_id)
            .bind(caller_lane)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_err)?;
            for lane_id in dead {
                let interrupted =
                    Self::relay_unregister_tx(&mut tx, user_id, crew_id, lane_id).await?;
                released.push((lane_id, interrupted));
            }
            sqlx_core::query::query(
                "update relay.crews set status = 'closed',
                        completed_at = current_timestamp
                 where user_id = $1 and id = $2",
            )
            .bind(user_id)
            .bind(crew_id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
            // The closed crew leaves the live schema for the archive (#393).
            Self::relay_archive_crew(&mut tx, user_id, crew_id, chrono::Utc::now()).await?;
        }
        tx.commit().await.map_err(db_err)?;
        Ok(RelayCloseOutput { crew_id, status: "closed".to_string(), released })
    }

    /// `POST /relay/crews/{id}/close` (#419; CONTRACT §3k): the person
    /// closes the crew and releases its lanes — each live lane unregisters
    /// (its session stays open and takes no work) — in one transaction.
    /// A crew with an open run is refused: the person cancels the run
    /// first. A closed crew closes again as a no-op.
    pub async fn relay_person_close_crew(
        &self,
        user_id: Uuid,
        crew_id: Uuid,
    ) -> Result<RelayPersonCloseOutput, RelayError> {
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        let status: Option<String> = sqlx_core::query_scalar::query_scalar(
            "select status from relay.crews where user_id = $1 and id = $2 for update",
        )
        .bind(user_id)
        .bind(crew_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        let Some(status) = status else {
            // No live row: an archived crew is already closed, not missing (#393).
            let archived: bool = sqlx_core::query_scalar::query_scalar(
                "select exists (select 1 from relay_archive.crews where user_id = $1 and id = $2)",
            )
            .bind(user_id)
            .bind(crew_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_err)?;
            if archived {
                tx.commit().await.map_err(db_err)?;
                return Ok(RelayPersonCloseOutput { crew_id, closed_now: false, released: vec![] });
            }
            return Err(RelayError::NotFound("crew not found".into()));
        };
        let mut released = Vec::new();
        if status != "closed" {
            let open_run: bool = sqlx_core::query_scalar::query_scalar(
                "select exists (
                   select 1 from relay.runs
                   where user_id = $1 and crew_id = $2 and state in ('planning', 'active'))",
            )
            .bind(user_id)
            .bind(crew_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_err)?;
            if open_run {
                return Err(RelayError::Conflict(
                    "the crew has an open run: cancel it first".into(),
                ));
            }
            let lanes: Vec<Uuid> = sqlx_core::query_scalar::query_scalar(
                "select id from relay.lanes
                 where user_id = $1 and crew_id = $2 and unregistered_at is null
                 order by id for update",
            )
            .bind(user_id)
            .bind(crew_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_err)?;
            for lane_id in lanes {
                let interrupted =
                    Self::relay_unregister_tx(&mut tx, user_id, crew_id, lane_id).await?;
                released.push((lane_id, interrupted));
            }
            sqlx_core::query::query(
                "update relay.crews set status = 'closed', completed_at = current_timestamp
                 where user_id = $1 and id = $2",
            )
            .bind(user_id)
            .bind(crew_id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
            // The closed crew leaves the live schema for the archive (#393).
            Self::relay_archive_crew(&mut tx, user_id, crew_id, chrono::Utc::now()).await?;
        }
        tx.commit().await.map_err(db_err)?;
        Ok(RelayPersonCloseOutput { crew_id, closed_now: status != "closed", released })
    }

    /// The daemon user behind person reads and register (local identity,
    /// user ruling 2026-11-09; Q19 superseded): the stable machine-local id
    /// from `relay.daemon_user`, minted once on first use. Persona and
    /// principal state never affect it — no precedence, no fallback, no
    /// 401. Sync maps local→principal at the dōjō boundary; this id never
    /// changes, so relay rows are never re-keyed.
    pub async fn relay_current_user(&self) -> Result<Uuid, RelayError> {
        // Steady state is one indexed read; the mint runs once per machine.
        // Two racing first calls both fall through to the insert, the loser
        // no-ops on the singleton PK, and both read back the winner's row.
        let id: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
            "select user_id from relay.daemon_user where singleton",
        )
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        if let Some(id) = id {
            return Ok(id);
        }
        sqlx_core::query::query(
            "insert into relay.daemon_user (singleton, user_id) values (true, $1)
             on conflict (singleton) do nothing",
        )
        .bind(new_id())
        .execute(self.pool())
        .await
        .map_err(db_err)?;
        sqlx_core::query_scalar::query_scalar(
            "select user_id from relay.daemon_user where singleton",
        )
        .fetch_one(self.pool())
        .await
        .map_err(db_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pg_store::relay::test_support::{
        ActionFx, archived_task_state, close_commits, close_holding_crew, count, fx_action,
        fx_crew, fx_floating_review, fx_lane, fx_lease, fx_run, fx_task, fx_two_crews, fxid, h,
        kind_count, lane_is_paused, some_session_waits_on_a_lock, t0, task_state, u1, v7,
        write_racing_a_task_move,
    };
    use serde_json::json;

    // ── register ──

    fn register_input(role: RelayRole, crew_id: Option<Uuid>) -> RelayRegisterInput {
        RelayRegisterInput {
            role,
            family: "claude-code".into(),
            version: None,
            model: None,
            capabilities: vec!["rust".into()],
            repo: None,
            worktree: None,
            crew_id,
            goal: None,
            repo_key: None,
            workspace_id: None,
            suggested_name: None,
            host: None,
            host_detected: None,
        }
    }

    #[tokio::test]
    async fn register_defaults_to_contributor_and_joins_the_single_active_crew() {
        // #402 (queue cutover): a contributor naming no crew joins the
        // user's single active crew; the suggested name becomes the title
        // and stays on the lane; none or several active crews are 409s
        // with their own codes. A coordinator without a crew still mints.
        let pg = PgStore::test_store().await;
        let (c1, _, _, _, _, _) = fx_two_crews(&pg).await;
        let mut input = register_input(RelayRole::Contributor, None);
        input.suggested_name = Some("worker-alpha".into());
        let out = pg.relay_register(u1(), input, t0()).await.unwrap();
        assert_eq!(out.crew_id, c1);
        assert_eq!(out.lane_title.as_deref(), Some("worker-alpha"));
        let (role, title, suggested): (String, Option<String>, Option<String>) =
            sqlx_core::query_as::query_as(
                "select role::text, title, suggested_name from relay.lanes where id = $1",
            )
            .bind(out.lane_id)
            .fetch_one(pg.pool())
            .await
            .unwrap();
        assert_eq!(role, "contributor");
        assert_eq!(title.as_deref(), Some("worker-alpha"));
        assert_eq!(suggested.as_deref(), Some("worker-alpha"));
        // No name offered: the code + family title as before.
        let out = pg
            .relay_register(u1(), register_input(RelayRole::Contributor, None), t0())
            .await
            .unwrap();
        assert!(out.lane_title.as_deref().unwrap().contains("claude-code"), "{:?}", out.lane_title);
        // Two active crews: ambiguous. None: no active crew.
        fx_crew(&pg, u1(), v7(0xc6)).await;
        let err = pg
            .relay_register(u1(), register_input(RelayRole::Contributor, None), t0())
            .await
            .unwrap_err();
        assert_eq!(err, RelayError::CrewAmbiguous);
        let err = pg
            .relay_register(
                uuid::Uuid::now_v7(),
                register_input(RelayRole::Contributor, None),
                t0(),
            )
            .await
            .unwrap_err();
        assert_eq!(err, RelayError::NoActiveCrew);
    }

    #[tokio::test]
    async fn register_coordinator_without_crew_mints_crew_q16rec() {
        let pg = PgStore::test_store().await;
        let mut input = register_input(RelayRole::Coordinator, None);
        input.goal = Some("Dogfood".into());
        let out = pg.relay_register(u1(), input, t0()).await.unwrap();
        // Q16-REC: the mint response carries the crew (the paste line needs it)…
        let crew_id: Uuid =
            sqlx_core::query_scalar::query_scalar("select id from relay.crews where user_id = $1")
                .bind(u1())
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(out.crew_id, crew_id);
        // …the lane joins it as L1 with a granted lease and its minted
        // title (F2: code + family, persisted on the row)…
        let (code, role, title): (String, String, Option<String>) = sqlx_core::query_as::query_as(
            "select code, role::text, title from relay.lanes where id = $1",
        )
        .bind(out.lane_id)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(
            (code.as_str(), role.as_str(), title.as_deref()),
            ("L1", "coordinator", Some("L1 · claude-code"))
        );
        let (state, expires): (String, DateTime<Utc>) = sqlx_core::query_as::query_as(
            "select state::text, expires_at from relay.leases where lane_id = $1 order by id desc limit 1",
        )
        .bind(out.lane_id)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(state, "granted");
        assert_eq!(expires, t0() + chrono::Duration::seconds(300));
        // …and the token is hashed: stored ≠ raw, and it matches this oracle.
        let stored: String = sqlx_core::query_scalar::query_scalar(
            "select token_hash from relay.lanes where id = $1",
        )
        .bind(out.lane_id)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_ne!(stored, out.lane_token);
        assert_eq!(stored, h(&out.lane_token));
        assert_eq!(out.lane_title.as_deref(), Some("L1 · claude-code"));
    }

    #[tokio::test]
    async fn register_contributor_joins_takes_next_code() {
        let pg = PgStore::test_store().await;
        let (c1, ..) = fx_two_crews(&pg).await;
        let out = pg
            .relay_register(u1(), register_input(RelayRole::Contributor, Some(c1)), t0())
            .await
            .unwrap();
        assert_eq!(out.crew_id, c1);
        let code: String =
            sqlx_core::query_scalar::query_scalar("select code from relay.lanes where id = $1")
                .bind(out.lane_id)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(code, "L3");
        // Codes are per crew: the other crew still mints L1/L2 freely.
        assert_eq!(count(&pg, "crews").await, 2);
    }

    #[tokio::test]
    async fn register_contributor_without_an_active_crew_is_refused_and_atomic() {
        // #402: nothing to join — refused with its own code, nothing written.
        let pg = PgStore::test_store().await;
        let err = pg
            .relay_register(u1(), register_input(RelayRole::Contributor, None), t0())
            .await
            .unwrap_err();
        assert_eq!(err, RelayError::NoActiveCrew);
        assert_eq!(count(&pg, "crews").await, 0);
        assert_eq!(count(&pg, "lanes").await, 0);
        assert_eq!(count(&pg, "leases").await, 0);
    }

    #[tokio::test]
    async fn register_second_coordinator_conflicts() {
        let pg = PgStore::test_store().await;
        let (c1, ..) = fx_two_crews(&pg).await;
        let err = pg
            .relay_register(u1(), register_input(RelayRole::Coordinator, Some(c1)), t0())
            .await
            .unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        assert_eq!(count(&pg, "lanes").await, 3);
    }

    #[tokio::test]
    async fn register_unknown_crew_is_not_found() {
        let pg = PgStore::test_store().await;
        let err = pg
            .relay_register(u1(), register_input(RelayRole::Contributor, Some(v7(9))), t0())
            .await
            .unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
        assert_eq!(count(&pg, "lanes").await, 0);
    }

    #[tokio::test]
    async fn register_tokens_are_unique_per_lane() {
        let pg = PgStore::test_store().await;
        let (c1, ..) = fx_two_crews(&pg).await;
        let a = pg
            .relay_register(u1(), register_input(RelayRole::Contributor, Some(c1)), t0())
            .await
            .unwrap();
        let b = pg
            .relay_register(u1(), register_input(RelayRole::Contributor, Some(c1)), t0())
            .await
            .unwrap();
        assert_ne!(a.lane_token, b.lane_token);
        // Distinct values hash distinctly (the no-secret oracle).
        assert_ne!(h(&a.lane_token), h(&b.lane_token));
    }

    // ── auth / heartbeat / reregister / unregister ──

    #[tokio::test]
    async fn auth_lane_resolves_session_rejects_unknown() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, _, _, _) = fx_two_crews(&pg).await;
        let s = pg.relay_auth_lane(a1, "tok-a1").await.unwrap();
        assert_eq!((s.user_id, s.crew_id, s.role), (u1(), c1, RelayRole::Coordinator));
        let err = pg.relay_auth_lane(a1, "tok-wrong").await.unwrap_err();
        assert!(matches!(err, RelayError::Unauthorized(_)), "{err:?}");
        let err = pg.relay_auth_lane(v7(0x99), "tok-a1").await.unwrap_err();
        assert!(matches!(err, RelayError::Unauthorized(_)), "{err:?}");
    }

    #[tokio::test]
    async fn heartbeat_renews_lease() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, _, _, _) = fx_two_crews(&pg).await;
        let later = t0() + chrono::Duration::seconds(60);
        let out = pg.relay_heartbeat(a1, later).await.unwrap();
        assert_eq!(out.expires_at, later + chrono::Duration::seconds(300));
        // …and stamps the crew's heartbeat (last proof any lane is alive).
        let hb: Option<DateTime<Utc>> = sqlx_core::query_scalar::query_scalar(
            "select heartbeat_at from relay.crews where id = $1",
        )
        .bind(c1)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert!(hb.is_some());
    }

    #[tokio::test]
    async fn auth_unregistered_lane_is_gone() {
        let pg = PgStore::test_store().await;
        let (_, _, a1, _, _, _) = fx_two_crews(&pg).await;
        pg.relay_unregister(a1).await.unwrap();
        let err = pg.relay_auth_lane(a1, "tok-a1").await.unwrap_err();
        assert!(matches!(err, RelayError::Gone(_)), "{err:?}");
    }

    #[tokio::test]
    async fn reregister_resumes_with_checkpoint_same_token() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, _, _, _) = fx_two_crews(&pg).await;
        sqlx_core::query::query("update relay.lanes set checkpoint = $1 where id = $2")
            .bind(json!({"at": "step-3"}))
            .bind(a1)
            .execute(pg.pool())
            .await
            .unwrap();
        pg.relay_unregister(a1).await.unwrap();
        let out = pg.relay_reregister(a1, t0()).await.unwrap();
        assert_eq!((out.lane_id, out.crew_id), (a1, c1));
        assert_eq!(out.checkpoint, Some(json!({"at": "step-3"})));
        assert_eq!(out.expires_at, t0() + chrono::Duration::seconds(300));
        // The old token still authenticates: minted once, never rotated here.
        assert!(pg.relay_auth_lane(a1, "tok-a1").await.is_ok());
    }

    #[tokio::test]
    async fn unregister_releases_lease_interrupts_task_atomically() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x71);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "impl", 1).await;
        pg.relay_unregister(a2).await.unwrap();
        let unreg: Option<DateTime<Utc>> = sqlx_core::query_scalar::query_scalar(
            "select unregistered_at from relay.lanes where id = $1",
        )
        .bind(a2)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert!(unreg.is_some());
        let lease: String = sqlx_core::query_scalar::query_scalar(
            "select state::text from relay.leases where lane_id = $1 order by id desc limit 1",
        )
        .bind(a2)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(lease, "released");
        assert_eq!(task_state(&pg, t).await, "interrupted");
        assert_eq!(count(&pg, "actions").await, 1);
        let kind: String =
            sqlx_core::query_scalar::query_scalar("select kind::text from relay.actions limit 1")
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(kind, "interrupted");
        let _ = (a1,);
    }

    #[tokio::test]
    async fn unregister_twice_is_gone() {
        let pg = PgStore::test_store().await;
        let (_, _, _, a2, _, _) = fx_two_crews(&pg).await;
        pg.relay_unregister(a2).await.unwrap();
        let err = pg.relay_unregister(a2).await.unwrap_err();
        assert!(matches!(err, RelayError::Gone(_)), "{err:?}");
    }

    #[tokio::test]
    async fn limit_resume_clears_the_pause() {
        let pg = PgStore::test_store().await;
        let (_, _, _, a2, _, _) = fx_two_crews(&pg).await;
        pg.relay_report_limit_pause(
            a2,
            RelayLimitPauseInput {
                scope: RelayLimitScope::Weekly,
                resumes_at: Some(t0() + chrono::Duration::hours(10)),
                note: Some("weekly cap".into()),
            },
            t0(),
        )
        .await
        .unwrap();
        assert!(pg.relay_limit_resume(a2).await.unwrap(), "a pause ended");
        let n: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.lanes where id = $1 and limit_paused_at is null
               and limit_scope is null and limit_resumes_at is null and limit_note is null",
        )
        .bind(a2)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(n, 1);
        // A no-op on an unpaused lane (nothing ended); gone after
        // unregister; unknown is not found.
        assert!(!pg.relay_limit_resume(a2).await.unwrap(), "nothing to end");
        pg.relay_unregister(a2).await.unwrap();
        let err = pg.relay_limit_resume(a2).await.unwrap_err();
        assert!(matches!(err, RelayError::Gone(_)), "{err:?}");
        let err = pg.relay_limit_resume(v7(0x99)).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
    }

    #[tokio::test]
    async fn heartbeat_preserves_a_limit_pause_with_unknown_resume() {
        // F03: a beat renews the lease and never ends a pause — not with an
        // unknown resume time, not past a known one (the sweeper ends it,
        // or the lane says so with limit_resume).
        let pg = PgStore::test_store().await;
        let (_, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let paused = lane_is_paused;
        pg.relay_report_limit_pause(
            a2,
            RelayLimitPauseInput { scope: RelayLimitScope::Daily, resumes_at: None, note: None },
            t0(),
        )
        .await
        .unwrap();
        pg.relay_heartbeat(a2, t0() + chrono::Duration::seconds(60)).await.unwrap();
        assert!(paused(&pg, a2).await, "an unknown resume survives a beat");
        pg.relay_report_limit_pause(
            a2,
            RelayLimitPauseInput {
                scope: RelayLimitScope::Daily,
                resumes_at: Some(t0() + chrono::Duration::seconds(60)),
                note: None,
            },
            t0(),
        )
        .await
        .unwrap();
        pg.relay_heartbeat(a2, t0() + chrono::Duration::seconds(3600)).await.unwrap();
        assert!(paused(&pg, a2).await, "a beat past resumes_at still does not end the pause");
    }

    #[tokio::test]
    async fn reregister_resumes_an_interrupted_task_to_working() {
        // F05: a lane that leaves and comes back resumes its interrupted
        // task where it was, with a `started` row for the new turn.
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xe9);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let left = pg.relay_unregister(a2).await.unwrap();
        assert_eq!(left.interrupted, Some(t));
        assert_eq!(task_state(&pg, t).await, "interrupted");
        let back = pg.relay_reregister(a2, t0()).await.unwrap();
        assert_eq!(back.resumed_tasks, vec![t]);
        assert_eq!(task_state(&pg, t).await, "working");
        let kinds: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "select kind::text from relay.actions where task_id = $1 order by id",
        )
        .bind(t)
        .fetch_all(pg.pool())
        .await
        .unwrap();
        assert_eq!(kinds, vec!["interrupted".to_string(), "started".into()]);
    }

    #[tokio::test]
    async fn unregister_leaves_a_floating_review_alone() {
        // A report floats on the review queue: it is no longer the lane's
        // to lose when the lane leaves.
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xea);
        fx_floating_review(&pg, c1, a2, t).await;
        let left = pg.relay_unregister(a2).await.unwrap();
        assert_eq!(left.interrupted, None);
        assert_eq!(task_state(&pg, t).await, "in_review");
    }

    #[tokio::test]
    async fn current_user_is_stable_q19rec() {
        // Q19-REC amended (local identity, user ruling 2026-11-09; Q19
        // superseded): the daemon user is a stable machine-local id minted
        // once — never the dōjō principal, never an error. Zero personas
        // rows: same id across calls.
        let pg = PgStore::test_store().await;
        let a = pg.relay_current_user().await.unwrap();
        let b = pg.relay_current_user().await.unwrap();
        assert_eq!(a, b);
    }

    #[tokio::test]
    async fn current_user_ignores_persona_state_q19rec() {
        // Q19-REC failure pin amended (local identity, user ruling
        // 2026-11-09; Q19 superseded; was
        // current_user_never_signed_in_is_sign_in_required_q19rec): no
        // default persona, an unlinked default, or a linked one — the
        // local id is the same in all three states, and never the
        // principal. No precedence: there is none to test.
        let pg = PgStore::test_store().await;
        let bare = pg.relay_current_user().await.unwrap();
        sqlx_core::query::query(
            "insert into sensei.personas (label, is_chosen_default) values ('default', true)",
        )
        .execute(pg.pool())
        .await
        .unwrap();
        assert_eq!(pg.relay_current_user().await.unwrap(), bare);
        let principal = v7(0x90);
        sqlx_core::query::query("update sensei.personas set principal_id = $1")
            .bind(principal)
            .execute(pg.pool())
            .await
            .unwrap();
        let linked = pg.relay_current_user().await.unwrap();
        assert_eq!(linked, bare);
        assert_ne!(linked, principal);
    }

    #[tokio::test]
    async fn current_user_survives_restart_q19rec() {
        // Q19-REC amendment (local identity, user ruling 2026-11-09): the
        // id is a persisted row, so a new pool on the same database — a
        // daemon restart — resolves the same user. (Same test thread, so
        // the second connect reuses this test's clone.)
        let pg = PgStore::test_store().await;
        let before = pg.relay_current_user().await.unwrap();
        pg.close().await;
        drop(pg);
        let pg2 = PgStore::test_store().await;
        let after = pg2.relay_current_user().await.unwrap();
        assert_eq!(before, after);
    }

    #[tokio::test]
    async fn close_crew_stamps_completed_at() {
        // The census crew row carries no completed_at, so the stamp is
        // pinned here: close means done.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        sqlx_core::query::query(
            "update relay.lanes set unregistered_at = current_timestamp where id = $1",
        )
        .bind(a2)
        .execute(pg.pool())
        .await
        .unwrap();
        let out = pg.relay_close_crew(u1(), a1, c1).await.unwrap();
        assert_eq!(out.crew_id, c1);
        assert_eq!(out.status, "closed");
        let row: (String, Option<DateTime<Utc>>) = sqlx_core::query_as::query_as(
            "select status, completed_at from relay_archive.crews where id = $1",
        )
        .bind(c1)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(row.0, "closed");
        assert!(row.1.is_some());
    }

    /// #393: closing a crew archives everything of it — its open runs via
    /// the run archiver, pool tasks, lanes, leases and waiters — and leaves
    /// zero of its rows live.
    ///
    /// MUTATION: drop the archive call from the close — rows stay live.
    #[tokio::test]
    async fn closing_a_crew_archives_everything_of_it() {
        let pg = PgStore::test_store().await;
        // A crew of this test's own: zero-counts on shared fixed ids would
        // race concurrent tests.
        let (c9, a9, a8) = (fxid(), fxid(), fxid());
        fx_crew(&pg, u1(), c9).await;
        fx_lane(&pg, u1(), a9, c9, "L1", "coordinator", "tok-a9").await;
        fx_lane(&pg, u1(), a8, c9, "L2", "contributor", "tok-a8").await;
        fx_lease(&pg, u1(), c9, a8, "granted", Some(t0() + chrono::Duration::seconds(300))).await;
        let r1 = fxid();
        fx_run(&pg, u1(), r1, c9, "active").await;
        let t1 = fxid();
        fx_task(&pg, u1(), t1, c9, None, "ready", "impl", 1).await;
        let _seeded = (r1, t1);
        sqlx_core::query::query(
            "update relay.lanes set unregistered_at = current_timestamp where id = $1",
        )
        .bind(a8)
        .execute(pg.pool())
        .await
        .unwrap();
        sqlx_core::query::query(
            "insert into relay.lane_waiters (user_id, lane_id, crew_id) values ($1, $2, $3)",
        )
        .bind(u1())
        .bind(a9)
        .bind(c9)
        .execute(pg.pool())
        .await
        .unwrap();

        pg.relay_close_crew(u1(), a9, c9).await.unwrap();
        let c1 = c9;

        for (table, col, id) in [
            ("crews", "id", c1),
            ("lanes", "crew_id", c1),
            ("leases", "crew_id", c1),
            ("lane_waiters", "crew_id", c1),
            ("runs", "crew_id", c1),
            ("tasks", "crew_id", c1),
        ] {
            let live: (i64,) = sqlx_core::query_as::query_as(&format!(
                "select count(*) from relay.{table} where user_id = $1 and {col} = $2"
            ))
            .bind(u1())
            .bind(id)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            assert_eq!(live.0, 0, "{table} left live");
        }
        for (table, col, id) in [
            ("crews", "id", c1),
            ("lanes", "crew_id", c1),
            ("leases", "crew_id", c1),
            ("runs", "crew_id", c1),
            ("tasks", "crew_id", c1),
        ] {
            let kept: (i64,) = sqlx_core::query_as::query_as(&format!(
                "select count(*) from relay_archive.{table} where user_id = $1 and {col} = $2"
            ))
            .bind(u1())
            .bind(id)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            assert!(kept.0 >= 1, "{table} archived");
        }
        // Token hashes are copied, not nulled: a re-close must still
        // authenticate its caller lane for its 200 no-op.
        let hashed: (i64,) = sqlx_core::query_as::query_as(
            "select count(*) from relay_archive.lanes where user_id = $1 and crew_id = $2 and token_hash is not null",
        )
        .bind(u1())
        .bind(c1)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(hashed.0, 2, "both lanes keep their hashes");

        for table in ["crews", "lanes", "leases", "runs", "tasks"] {
            let col = if table == "crews" { "id" } else { "crew_id" };
            sqlx_core::query::query(&format!(
                "delete from relay_archive.{table} where user_id = $1 and {col} = $2"
            ))
            .bind(u1())
            .bind(c1)
            .execute(pg.pool())
            .await
            .unwrap();
        }
    }

    // ── #398: the lane close passes over dead-lease lanes and releases them ──

    /// A lane lease good for five minutes by the DB clock (close reads the
    /// transaction's clock, so the fixture's `t0()` lease is already dead).
    async fn fx_live_lease(pg: &PgStore, lane: Uuid) {
        sqlx_core::query::query(
            "update relay.leases set expires_at = current_timestamp + interval '5 minutes'
             where lane_id = $1 and kind = 'lane' and state = 'granted'",
        )
        .bind(lane)
        .execute(pg.pool())
        .await
        .unwrap();
    }

    async fn lane_gone(pg: &PgStore, lane: Uuid) -> (bool, String) {
        sqlx_core::query_as::query_as(
            "select l.unregistered_at is not null,
                    (select state::text from relay.leases
                     where lane_id = l.id and kind = 'lane'
                     order by granted_at desc nulls last, id desc limit 1)
             from relay.lanes l where l.id = $1",
        )
        .bind(lane)
        .fetch_one(pg.pool())
        .await
        .unwrap()
    }

    /// `lane_gone` for a closed crew (#393): close archives the lanes, so the
    /// release evidence reads from the archive.
    async fn archived_lane_gone(pg: &PgStore, lane: Uuid) -> (bool, String) {
        sqlx_core::query_as::query_as(
            "select l.unregistered_at is not null,
                    (select state::text from relay_archive.leases
                     where lane_id = l.id and kind = 'lane'
                     order by granted_at desc nulls last, id desc limit 1)
             from relay_archive.lanes l where l.id = $1",
        )
        .bind(lane)
        .fetch_one(pg.pool())
        .await
        .unwrap()
    }

    /// C1 with a second contributor A3 whose lease is dead (fixture time).
    async fn fx_dead_second_contributor(pg: &PgStore, c1: Uuid) -> Uuid {
        let a3 = v7(0x14);
        fx_lane(pg, u1(), a3, c1, "L3", "contributor", "tok-a3").await;
        fx_lease(pg, u1(), c1, a3, "granted", Some(t0() + chrono::Duration::seconds(300))).await;
        a3
    }

    #[tokio::test]
    async fn close_crew_passes_over_dead_lease_lanes() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let a3 = fx_dead_second_contributor(&pg, c1).await;
        let out = pg.relay_close_crew(u1(), a1, c1).await.unwrap();
        assert_eq!(out.status, "closed");
        let mut released: Vec<Uuid> = out.released.iter().map(|(lane, _)| *lane).collect();
        released.sort();
        assert_eq!(released, vec![a2, a3]);
        assert!(out.released.iter().all(|(_, task)| task.is_none()));
        for lane in [a2, a3] {
            assert_eq!(archived_lane_gone(&pg, lane).await, (true, "released".to_string()));
        }
        // The caller is not released by close: it unregisters next itself.
        assert!(!archived_lane_gone(&pg, a1).await.0);
        let status: String = sqlx_core::query_scalar::query_scalar(
            "select status from relay_archive.crews where id = $1",
        )
        .bind(c1)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(status, "closed");
    }

    #[tokio::test]
    async fn close_crew_refuses_a_live_lease_lane() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let a3 = fx_dead_second_contributor(&pg, c1).await;
        fx_live_lease(&pg, a2).await;
        let err = pg.relay_close_crew(u1(), a1, c1).await.unwrap_err();
        assert!(matches!(&err, RelayError::Conflict(m) if m == "crew has live lanes"), "{err:?}");
        // The refusal wrote nothing: the dead lane is still registered.
        assert_eq!(lane_gone(&pg, a3).await, (false, "granted".to_string()));
        assert_eq!(lane_gone(&pg, a2).await, (false, "granted".to_string()));
        let status: String =
            sqlx_core::query_scalar::query_scalar("select status from relay.crews where id = $1")
                .bind(c1)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(status, "active");
    }

    #[tokio::test]
    async fn close_crew_interrupts_a_dead_lanes_task() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xfa);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let out = pg.relay_close_crew(u1(), a1, c1).await.unwrap();
        assert_eq!(out.released, vec![(a2, Some(t))]);
        // Close archives the crew (#393): the interrupt evidence reads back
        // from the archive.
        assert_eq!(archived_task_state(&pg, t).await, "interrupted");
        let actions: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay_archive.actions
             where task_id = $1 and lane_id = $2 and kind = 'interrupted'",
        )
        .bind(t)
        .bind(a2)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(actions, 1);
    }

    /// Close holds the crew row, then releases a dead lane's lease. A
    /// heartbeat racing it must take the crew row first too, so it waits
    /// behind close instead of holding the lease close needs (a 40P01
    /// deadlock), and once close commits it answers `410`, not a fresh
    /// lease on a released lane.
    #[tokio::test]
    async fn close_and_heartbeat_take_the_crew_row_first() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        // Close's first step: the crew row, held.
        let mut close = pg.pool().begin().await.unwrap();
        sqlx_core::query::query("set local lock_timeout = '500ms'")
            .execute(&mut *close)
            .await
            .unwrap();
        sqlx_core::query_scalar::query_scalar::<_, String>(
            "select status from relay.crews where user_id = $1 and id = $2 for update",
        )
        .bind(u1())
        .bind(c1)
        .fetch_one(&mut *close)
        .await
        .unwrap();
        let hb_store = pg.clone();
        let heartbeat = tokio::spawn(async move {
            hb_store.relay_heartbeat(a2, t0() + chrono::Duration::seconds(3600)).await
        });
        // Wait until the heartbeat is blocked on a lock.
        let mut blocked = false;
        for _ in 0..100 {
            let waiting: i64 = sqlx_core::query_scalar::query_scalar(
                "select count(*) from pg_locks l join pg_stat_activity a on a.pid = l.pid
                 where not l.granted and a.datname = current_database()",
            )
            .fetch_one(pg.pool())
            .await
            .unwrap();
            if waiting > 0 {
                blocked = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(blocked, "the heartbeat never waited on close's crew lock");
        // Close's next step: release the dead lane (its lease included).
        let released = PgStore::relay_unregister_tx(&mut close, u1(), c1, a2).await;
        assert!(released.is_ok(), "close blocked on the heartbeat's lease lock: {released:?}");
        close.commit().await.unwrap();
        let hb = heartbeat.await.unwrap();
        assert!(matches!(&hb, Err(RelayError::Gone(_))), "{hb:?}");
        let granted: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.leases
             where lane_id = $1 and kind = 'lane' and state = 'granted'",
        )
        .bind(a2)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(granted, 0, "a released lane was regranted a lease");
    }

    /// A register joining a crew while a close holds it waits for the
    /// close, then sees the crew closed: `409 crew is closed`, and the
    /// closed crew gains no lane.
    #[tokio::test]
    async fn register_racing_a_close_is_refused_once_the_crew_closes() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, _, _, _) = fx_two_crews(&pg).await;
        let close = close_holding_crew(&pg, c1).await;
        let store = pg.clone();
        let register = tokio::spawn(async move {
            store.relay_register(u1(), register_input(RelayRole::Contributor, Some(c1)), t0()).await
        });
        assert!(some_session_waits_on_a_lock(&pg).await, "register never waited on the close");
        close_commits(close, c1).await;
        let out = register.await.unwrap();
        assert!(
            matches!(&out, Err(RelayError::Conflict(m)) if m == "crew is closed"),
            "{:?}",
            out.as_ref().map(|o| o.lane_id)
        );
        let lanes: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.lanes where crew_id = $1",
        )
        .bind(c1)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(lanes, 2, "a lane joined the closed crew");
    }

    /// A reregister racing a close waits for it, then is refused: the
    /// lane stays unregistered and gains no lease in the closed crew.
    #[tokio::test]
    async fn reregister_racing_a_close_is_refused_once_the_crew_closes() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        pg.relay_unregister(a2).await.unwrap();
        let close = close_holding_crew(&pg, c1).await;
        let store = pg.clone();
        let reregister = tokio::spawn(async move { store.relay_reregister(a2, t0()).await });
        assert!(some_session_waits_on_a_lock(&pg).await, "reregister never waited on the close");
        close_commits(close, c1).await;
        let out = reregister.await.unwrap();
        assert!(
            matches!(&out, Err(RelayError::Conflict(m)) if m == "crew is closed"),
            "{:?}",
            out.as_ref().map(|o| o.lane_id)
        );
        let (unregistered, granted): (bool, i64) = sqlx_core::query_as::query_as(
            "select l.unregistered_at is not null,
                    (select count(*) from relay.leases s
                     where s.lane_id = l.id and s.kind = 'lane' and s.state = 'granted')
             from relay.lanes l where l.id = $1",
        )
        .bind(a2)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert!(unregistered, "the lane came back live in a closed crew");
        assert_eq!(granted, 0, "the lane was granted a lease in a closed crew");
    }

    /// A contributor naming no crew joins the single active one (#402).
    /// When a close holds that crew, the register waits for it and then
    /// finds no active crew: the closed crew gains no lane.
    #[tokio::test]
    async fn register_joining_the_active_crew_racing_a_close_finds_none() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, _, _, _) = fx_two_crews(&pg).await;
        let close = close_holding_crew(&pg, c1).await;
        let store = pg.clone();
        let register = tokio::spawn(async move {
            store.relay_register(u1(), register_input(RelayRole::Contributor, None), t0()).await
        });
        assert!(some_session_waits_on_a_lock(&pg).await, "register never waited on the close");
        close_commits(close, c1).await;
        let out = register.await.unwrap();
        assert!(
            matches!(&out, Err(RelayError::NoActiveCrew)),
            "{:?}",
            out.as_ref().map(|o| o.lane_id)
        );
        let lanes: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.lanes where crew_id = $1",
        )
        .bind(c1)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(lanes, 2, "a lane joined the closed crew");
    }

    /// The lane's own unregister racing a close: it takes the crew row
    /// first like every other lane write, so it waits behind the close
    /// (which holds the crew, then the lane) instead of holding the lane
    /// and the task while it waits on the crew for its `relay.actions`
    /// foreign key (a 40P01 deadlock). Once close commits it answers `410`
    /// and the task is interrupted once, by the close.
    #[tokio::test]
    async fn unregister_racing_a_close_waits_for_the_crew() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xd7);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let mut close = close_holding_crew(&pg, c1).await;
        let store = pg.clone();
        let leave = tokio::spawn(async move { store.relay_unregister(a2).await });
        assert!(
            some_session_waits_on_a_lock(&pg).await,
            "the unregister never waited on the close"
        );
        // Close's next steps: its dead lanes `for update`, then release them.
        let dead = sqlx_core::query_scalar::query_scalar::<_, Uuid>(
            "select id from relay.lanes
             where user_id = $1 and crew_id = $2 and unregistered_at is null and id <> $3
             order by id for update",
        )
        .bind(u1())
        .bind(c1)
        .bind(a1)
        .fetch_all(&mut *close)
        .await;
        assert!(dead.is_ok(), "close deadlocked with the unregister: {dead:?}");
        let released = PgStore::relay_unregister_tx(&mut close, u1(), c1, a2).await;
        assert!(released.is_ok(), "close deadlocked with the unregister: {released:?}");
        close_commits(close, c1).await;
        let left = leave.await.unwrap();
        assert!(matches!(&left, Err(RelayError::Gone(_))), "{:?}", left.map(|o| o.interrupted));
        assert_eq!(task_state(&pg, t).await, "interrupted");
        assert_eq!(kind_count(&pg, t, "interrupted").await, 1);
    }

    /// A person cancels the run while the lane close releases the dead
    /// lane holding its task: close interrupts only a task still active
    /// once it holds it, so the cancel stands and no `interrupted` row
    /// lands (the sweeper would re-offer a cancelled run's task).
    #[tokio::test]
    async fn close_racing_a_cancel_leaves_the_task_cancelled() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xd8);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let out = write_racing_a_task_move(&pg, t, "cancelled", pg.relay_close_crew(u1(), a1, c1))
            .await
            .unwrap();
        assert_eq!(out.released, vec![(a2, None)]);
        // Close archives the crew (#393): the cancelled task reads back from
        // the archive, and no interrupt was written anywhere.
        assert_eq!(archived_task_state(&pg, t).await, "cancelled");
        assert_eq!(kind_count(&pg, t, "interrupted").await, 0);
    }

    // ── #589: the person close archives a crew whose tasks carry actions ──

    async fn live_crew_rows(pg: &PgStore, crew: Uuid) -> (i64, i64, i64) {
        let tasks: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.tasks where crew_id = $1",
        )
        .bind(crew)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        let actions: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.actions where crew_id = $1",
        )
        .bind(crew)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        let runs: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.runs where crew_id = $1",
        )
        .bind(crew)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        (tasks, actions, runs)
    }

    async fn archived_crew_rows(pg: &PgStore, crew: Uuid) -> (i64, i64, i64) {
        let tasks: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay_archive.tasks where crew_id = $1",
        )
        .bind(crew)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        let actions: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay_archive.actions where crew_id = $1",
        )
        .bind(crew)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        let runs: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay_archive.runs where crew_id = $1",
        )
        .bind(crew)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        (tasks, actions, runs)
    }

    /// The person closes a crew whose pool task carries a report action:
    /// the close succeeds and the archive holds the task and its action.
    #[tokio::test]
    async fn person_close_archives_pool_tasks_and_their_actions() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xe1);
        fx_task(&pg, u1(), t, c1, None, "ready", "impl", 1).await;
        fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t),
                lane: Some(a2),
                kind: "reported",
                round: Some(1),
                phase: Some("impl"),
                ..Default::default()
            },
        )
        .await;
        let out = pg.relay_person_close_crew(u1(), c1).await.unwrap();
        assert!(out.closed_now);
        assert_eq!(out.crew_id, c1);
        assert_eq!(out.released, vec![(a1, None), (a2, None)]);
        assert_eq!(live_crew_rows(&pg, c1).await, (0, 0, 0));
        assert_eq!(archived_crew_rows(&pg, c1).await, (1, 1, 0));
    }

    /// The person closes a crew with a completed run whose tasks carry
    /// actions: the run archiver takes the run's rows first, then the
    /// crew's, and nothing live is left behind.
    #[tokio::test]
    async fn person_close_archives_a_run_whose_tasks_carry_actions() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let r = v7(0xe2);
        fx_run(&pg, u1(), r, c1, "completed").await;
        let t = v7(0xe3);
        fx_task(&pg, u1(), t, c1, Some(a2), "done", "impl", 2).await;
        sqlx_core::query::query("update relay.tasks set run_id = $1 where id = $2")
            .bind(r)
            .bind(t)
            .execute(pg.pool())
            .await
            .unwrap();
        for round in [1, 2] {
            fx_action(
                &pg,
                u1(),
                c1,
                ActionFx {
                    task: Some(t),
                    lane: Some(a2),
                    kind: "reported",
                    round: Some(round),
                    phase: Some("impl"),
                    ..Default::default()
                },
            )
            .await;
        }
        let out = pg.relay_person_close_crew(u1(), c1).await.unwrap();
        assert!(out.closed_now);
        assert_eq!(live_crew_rows(&pg, c1).await, (0, 0, 0));
        assert_eq!(archived_crew_rows(&pg, c1).await, (1, 2, 1));
    }
}
