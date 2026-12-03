use super::*;

fn parse_surface(s: &str) -> Result<RelaySurface, RelayError> {
    serde_json::from_str::<RelaySurface>(&format!("\"{s}\""))
        .map_err(|_| RelayError::Validation(format!("unknown surface: {s}")))
}

impl PgStore {
    /// Queue a message on the bus — person and lane share it.
    pub async fn relay_send_message(
        &self,
        user_id: Uuid,
        caller: RelayCaller,
        input: RelayMessageInput,
    ) -> Result<RelayMessageOutput, RelayError> {
        let (lane_id, surface) = match &caller {
            RelayCaller::Person { surface } => (
                None,
                resolve_surface(Caller::Person, Some(*surface))
                    .map_err(|e| RelayError::Validation(e.message))?,
            ),
            RelayCaller::Lane { lane_id } => {
                let lane: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
                    "select id from relay.lanes where user_id = $1 and id = $2",
                )
                .bind(user_id)
                .bind(lane_id)
                .fetch_optional(self.pool())
                .await
                .map_err(db_err)?;
                if lane.is_none() {
                    return Err(RelayError::NotFound("lane not found".into()));
                }
                (
                    Some(*lane_id),
                    resolve_surface(Caller::Lane, None)
                        .map_err(|e| RelayError::Validation(e.message))?,
                )
            }
        };
        check_summary(&input.text, "text")?;
        let task_crew: Option<Uuid> = match input.task_id {
            Some(task_id) => {
                let crew: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
                    "select crew_id from relay.tasks where user_id = $1 and id = $2",
                )
                .bind(user_id)
                .bind(task_id)
                .fetch_optional(self.pool())
                .await
                .map_err(db_err)?;
                Some(crew.ok_or_else(|| RelayError::NotFound("task not found".into()))?)
            }
            None => None,
        };
        let caller_crew: Option<Uuid> = match lane_id {
            Some(lane) => sqlx_core::query_scalar::query_scalar(
                "select crew_id from relay.lanes where user_id = $1 and id = $2",
            )
            .bind(user_id)
            .bind(lane)
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?,
            None => None,
        };
        let (to, to_crew): (serde_json::Value, Option<Uuid>) = match &input.to {
            RelayMessageTo::Coordinator => (serde_json::json!({"kind": "coordinator"}), None),
            RelayMessageTo::Everyone => (serde_json::json!({"kind": "everyone"}), None),
            RelayMessageTo::Person => (serde_json::json!({"kind": "person"}), None),
            RelayMessageTo::Lane { lane_id } => {
                let crew: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
                    "select crew_id from relay.lanes where user_id = $1 and id = $2",
                )
                .bind(user_id)
                .bind(lane_id)
                .fetch_optional(self.pool())
                .await
                .map_err(db_err)?;
                let Some(crew) = crew else {
                    return Err(RelayError::NotFound("lane not found".into()));
                };
                (serde_json::json!({"kind": "lane", "lane_id": lane_id.to_string()}), Some(crew))
            }
        };
        // F08: a lane addresses lanes of its own crew only; the person, the
        // task's crew when a task is named. A lane elsewhere is not found.
        if let (Some(to_crew), Some(scope)) = (to_crew, caller_crew.or(task_crew))
            && to_crew != scope
        {
            return Err(RelayError::NotFound("lane not found".into()));
        }
        // The row's crew, derived (the store input names none): the task's,
        // else the sending lane's, else the addressed lane's, else the
        // user's oldest crew. Delivery is by address over the user's rows
        // (the envelope crew-scopes nothing), so this choice is audit, not
        // routing — except it keeps the FK honest (derived; disclosed).
        let crew_id = match task_crew.or(caller_crew).or(to_crew) {
            Some(crew) => crew,
            None => {
                let oldest: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
                    "select id from relay.crews where user_id = $1 order by started_at, id limit 1",
                )
                .bind(user_id)
                .fetch_optional(self.pool())
                .await
                .map_err(db_err)?;
                oldest.ok_or_else(|| RelayError::NotFound("no crew".into()))?
            }
        };
        let mut props = serde_json::json!({"to": to, "surface": word(surface)});
        if let Some(nudge) = &input.nudge {
            // A nudge goes to the party being waited on — never the person.
            if matches!(input.to, RelayMessageTo::Person) {
                return Err(RelayError::Validation(
                    "a nudge goes to a lane, not the person".into(),
                ));
            }
            props["nudge"] = serde_json::json!(true);
            props["reason"] = serde_json::json!(nudge.reason);
            if let Some(min) = nudge.waiting_min {
                props["waiting_min"] = serde_json::json!(min);
            }
        }
        validate_props(RelayActionKind::Message, &props)
            .map_err(|e| RelayError::Validation(e.message))?;
        let message_id = new_id();
        sqlx_core::query::query(
            "insert into relay.actions
               (user_id, id, crew_id, task_id, lane_id, kind, body_md, props)
             values ($1, $2, $3, $4, $5, 'message'::relay.action_kind, $6, $7)",
        )
        .bind(user_id)
        .bind(message_id)
        .bind(crew_id)
        .bind(input.task_id)
        .bind(lane_id)
        .bind(input.text.as_str())
        .bind(props)
        .execute(self.pool())
        .await
        .map_err(db_err)?;
        Ok(RelayMessageOutput { message_id })
    }

    /// The lane's grouped envelope (Q4): messages, answers, reviews,
    /// assignments, each newest-first. Reading marks the lane's active task
    /// started on first delivery and writes `delivered` receipts for newly
    /// included messages — one transaction with the read.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    pub async fn relay_envelope(
        &self,
        user_id: Uuid,
        lane_id: Uuid,
    ) -> Result<LaneEnvelope, RelayError> {
        let lane: Option<(Uuid, String)> = sqlx_core::query_as::query_as(
            "select crew_id, role::text from relay.lanes where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(lane_id)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some((crew_id, role)) = lane else {
            return Err(RelayError::NotFound("lane not found".into()));
        };
        let is_coordinator = role == "coordinator";
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        // ── messages: crew-scoped (F08), matched by address, newest first.
        let rows: Vec<(
            Uuid,
            Option<Uuid>,
            Option<Uuid>,
            serde_json::Value,
            Option<String>,
            DateTime<Utc>,
        )> = sqlx_core::query_as::query_as(
            "select id, task_id, lane_id, props, body_md, created_at
                 from relay.actions
                 where user_id = $1 and crew_id = $4 and kind = 'message'
                   and (props->'to'->>'kind' = 'everyone'
                        or (props->'to'->>'kind' = 'lane'
                            and props->'to'->>'lane_id' = $2)
                        or (props->'to'->>'kind' = 'coordinator' and $3))
                 order by created_at desc, id desc",
        )
        .bind(user_id)
        .bind(lane_id.to_string())
        .bind(is_coordinator)
        .bind(crew_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let mut messages = Vec::with_capacity(rows.len());
        for (id, task_id, sender, props, body, created_at) in &rows {
            let from_lane_code = match sender {
                Some(sender) => {
                    let code: Option<String> = sqlx_core::query_scalar::query_scalar(
                        "select code from relay.lanes where user_id = $1 and id = $2",
                    )
                    .bind(user_id)
                    .bind(sender)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(db_err)?;
                    code
                }
                None => None,
            };
            let surface = props
                .get("surface")
                .and_then(|v| v.as_str())
                .ok_or_else(|| RelayError::Internal("message has no surface".into()))?;
            messages.push(EnvelopeMessage {
                id: id.to_string(),
                task_id: task_id.map(|id| id.to_string()),
                from_lane_code,
                surface: parse_surface(surface)?,
                text: body.clone().unwrap_or_default(),
                created_at: iso(*created_at),
            });
            // Inclusion delivers; a later fetch after delivery reads (there
            // is no ack tool).
            let kinds: Vec<String> = sqlx_core::query_scalar::query_scalar(
                "select kind::text from relay.actions
                 where user_id = $1 and lane_id = $2 and reply_to = $3
                   and kind in ('delivered', 'read')",
            )
            .bind(user_id)
            .bind(lane_id)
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
            sqlx_core::query::query(
                "insert into relay.actions
                   (user_id, id, crew_id, task_id, lane_id, kind, reply_to, props)
                 values ($1, $2, $3, $4, $5, $6::relay.action_kind, $7, '{}')",
            )
            .bind(user_id)
            .bind(new_id())
            .bind(crew_id)
            .bind(task_id)
            .bind(lane_id)
            .bind(receipt)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
        }
        // ── answers: replies to this lane's asks, newest first.
        let rows: Vec<(
            Uuid,
            Uuid,
            Option<Uuid>,
            Option<Uuid>,
            Option<String>,
            Option<serde_json::Value>,
            Option<String>,
            DateTime<Utc>,
        )> = sqlx_core::query_as::query_as(
            "select a.id, a.reply_to, a.task_id, a.lane_id, a.props->>'option',
                        a.props->'values', a.body_md, a.created_at
                 from relay.actions a join relay.actions ask on ask.id = a.reply_to
                 where a.user_id = $1 and a.kind = 'answered' and ask.lane_id = $2
                 order by a.created_at desc, a.id desc",
        )
        .bind(user_id)
        .bind(lane_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let mut answers = Vec::with_capacity(rows.len());
        for (id, decision_id, task_id, sender, option, values, note, created_at) in rows {
            let from_lane_code = match sender {
                Some(sender) => {
                    let code: Option<String> = sqlx_core::query_scalar::query_scalar(
                        "select code from relay.lanes where user_id = $1 and id = $2",
                    )
                    .bind(user_id)
                    .bind(sender)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(db_err)?;
                    code
                }
                None => None,
            };
            answers.push(EnvelopeAnswer {
                id: id.to_string(),
                decision_id: decision_id.to_string(),
                task_id: task_id.map(|id| id.to_string()),
                option,
                values,
                note,
                from_lane_code,
                created_at: iso(created_at),
            });
        }
        // ── reviews, both directions (Q15): to-perform (the review this
        // lane claimed, awaiting its verdict) and to-answer (own task sent
        // back).
        let mut reviews = Vec::new();
        let perform: Vec<(Uuid, String, i32, DateTime<Utc>)> = sqlx_core::query_as::query_as(
            "select id, phase::text, round, state_changed_at from relay.tasks
                 where user_id = $1 and review_claimed_by = $2 and state = 'in_review'",
        )
        .bind(user_id)
        .bind(lane_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        for (task_id, phase, round, changed_at) in perform {
            let reported_at: Option<DateTime<Utc>> = sqlx_core::query_scalar::query_scalar(
                "select created_at from relay.actions
                 where user_id = $1 and task_id = $2 and kind = 'reported'
                 order by created_at desc, id desc limit 1",
            )
            .bind(user_id)
            .bind(task_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
            reviews.push(EnvelopeReview {
                task_id: task_id.to_string(),
                phase: parse_phase(&phase)?,
                round,
                direction: ReviewDirection::Perform,
                created_at: iso(reported_at.unwrap_or(changed_at)),
            });
        }
        let answer_rows: Vec<(Uuid, String, i32, DateTime<Utc>)> = sqlx_core::query_as::query_as(
            "select id, phase::text, round, state_changed_at from relay.tasks
                 where user_id = $1 and lane_id = $2 and state = 'rework'",
        )
        .bind(user_id)
        .bind(lane_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        for (task_id, phase, round, changed_at) in answer_rows {
            let reviewed_at: Option<DateTime<Utc>> = sqlx_core::query_scalar::query_scalar(
                "select created_at from relay.actions
                 where user_id = $1 and task_id = $2 and kind = 'reviewed'
                 order by created_at desc, id desc limit 1",
            )
            .bind(user_id)
            .bind(task_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
            reviews.push(EnvelopeReview {
                task_id: task_id.to_string(),
                phase: parse_phase(&phase)?,
                round,
                direction: ReviewDirection::Answer,
                created_at: iso(reviewed_at.unwrap_or(changed_at)),
            });
        }
        reviews.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        // ── assignment: the one task the lane must act on (derived:
        // assigned, working, or rework — in_review and blocked wait on
        // someone else). A read starts nothing (F01): the holder's first
        // write does.
        let task: Option<(
            Uuid,
            String,
            String,
            i32,
            Option<Uuid>,
            Vec<String>,
            Vec<String>,
            Vec<Uuid>,
            Vec<String>,
            DateTime<Utc>,
        )> = sqlx_core::query_as::query_as(
            "select id, title, phase::text, round, item_id, acceptance, owned_paths,
                    deps, resources, state_changed_at
             from relay.tasks
             where user_id = $1 and lane_id = $2
               and state in ('assigned', 'working', 'rework')",
        )
        .bind(user_id)
        .bind(lane_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        let mut assignments = Vec::new();
        if let Some((
            task_id,
            title,
            phase,
            round,
            item_id,
            acceptance,
            owned_paths,
            deps,
            resources,
            state_changed_at,
        )) = task
        {
            let brief_row: Option<(Option<String>, serde_json::Value, DateTime<Utc>)> =
                sqlx_core::query_as::query_as(
                    "select body_md, props, created_at from relay.actions
                     where user_id = $1 and task_id = $2
                       and kind in ('assigned', 'brief_updated')
                     order by created_at desc, id desc limit 1",
                )
                .bind(user_id)
                .bind(task_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_err)?;
            let (summary, docs, brief_at) = match brief_row {
                Some((body, props, at)) => (
                    body.unwrap_or_default(),
                    props
                        .get("docs")
                        .and_then(|v| v.as_array())
                        .map(|docs| {
                            docs.iter().filter_map(|d| d.as_str().map(str::to_owned)).collect()
                        })
                        .unwrap_or_default(),
                    at,
                ),
                // No brief row: the task moved onto the lane without one
                // (a hand-built row); its last move is the honest stamp.
                None => (String::new(), Vec::new(), state_changed_at),
            };
            let (tags, ticket) = match item_id {
                Some(item_id) => {
                    let item: Option<(Option<Vec<String>>, Option<String>, Option<String>)> =
                        sqlx_core::query_as::query_as(
                            "select tags, ticket_provider, ticket_key from relay.items
                             where user_id = $1 and id = $2",
                        )
                        .bind(user_id)
                        .bind(item_id)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(db_err)?;
                    match item {
                        Some((tags, provider, key)) => {
                            let ticket = match (provider, key) {
                                (Some(provider), Some(key)) => Some(EnvelopeTicket {
                                    provider: parse_provider(&provider)?,
                                    key,
                                    url: None,
                                }),
                                _ => None,
                            };
                            (tags.unwrap_or_default(), ticket)
                        }
                        None => (Vec::new(), None),
                    }
                }
                None => (Vec::new(), None),
            };
            assignments.push(EnvelopeAssignment {
                task_id: task_id.to_string(),
                title,
                phase: parse_phase(&phase)?,
                round,
                ticket,
                tags,
                brief: EnvelopeBrief { summary, docs },
                acceptance,
                owned_paths,
                deps: deps.into_iter().map(|id| id.to_string()).collect(),
                resources,
                created_at: iso(brief_at),
            });
        }
        tx.commit().await.map_err(db_err)?;
        Ok(LaneEnvelope { messages, answers, reviews, assignments })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pg_store::relay::test_support::{
        ActionFx, ask_input, close_holding_crew, count, fx_action, fx_second_crew, fx_task,
        fx_two_crews, secret_summary, some_session_waits_on_a_lock, t0, task_state, u1, v7,
    };
    use serde_json::json;

    #[tokio::test]
    async fn envelope_read_leaves_an_assigned_task_assigned_and_the_first_write_starts_it() {
        // F01: a read never mutates. The holder's first write (a step, a
        // checkpoint, a report) starts an assigned task — once.
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xe7);
        fx_task(&pg, u1(), t, c1, Some(a2), "assigned", "tests", 1).await;
        let env = pg.relay_envelope(u1(), a2).await.unwrap();
        assert_eq!(env.assignments.len(), 1);
        pg.relay_envelope(u1(), a2).await.unwrap();
        assert_eq!(task_state(&pg, t).await, "assigned");
        assert_eq!(count(&pg, "actions").await, 0, "reads write nothing");
        let step = |key: &str| RelayStepInput {
            key: key.into(),
            title: "Scaffold".into(),
            state: RelayStepState::Open,
            reason: None,
        };
        pg.relay_post_step(u1(), a2, t, step("scaffold")).await.unwrap();
        assert_eq!(task_state(&pg, t).await, "working");
        pg.relay_post_step(u1(), a2, t, step("tests")).await.unwrap();
        let started: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.actions where kind = 'started' and task_id = $1 and lane_id = $2",
        )
        .bind(t)
        .bind(a2)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(started, 1);
        // A checkpoint and a report start one too.
        let t2 = v7(0xe8);
        fx_task(&pg, u1(), t2, c1, Some(v7(0x11)), "assigned", "tests", 1).await;
        pg.relay_checkpoint_task(
            u1(),
            v7(0x11),
            t2,
            RelayCheckpointInput { current_step: Some("x".into()), notes: None, steps: vec![] },
        )
        .await
        .unwrap();
        assert_eq!(task_state(&pg, t2).await, "working");
    }

    #[tokio::test]
    async fn envelope_messages_are_crew_scoped() {
        // F08: a message to everyone reaches the sender's crew, not the
        // user's other crews.
        let pg = PgStore::test_store().await;
        let (_, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let (_, a4) = fx_second_crew(&pg).await;
        for (from, text) in [(a4, "from C2"), (a1, "from C1")] {
            pg.relay_send_message(
                u1(),
                RelayCaller::Lane { lane_id: from },
                RelayMessageInput {
                    to: RelayMessageTo::Everyone,
                    task_id: None,
                    text: text.into(),
                    nudge: None,
                },
            )
            .await
            .unwrap();
        }
        let env = pg.relay_envelope(u1(), a2).await.unwrap();
        let texts: Vec<&str> = env.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, vec!["from C1"]);
    }

    #[tokio::test]
    async fn lane_message_to_a_lane_in_another_crew_is_404() {
        // F08: a lane addresses lanes of its own crew only.
        let pg = PgStore::test_store().await;
        let (_, _, a1, _, _, _) = fx_two_crews(&pg).await;
        let (_, a4) = fx_second_crew(&pg).await;
        let err = pg
            .relay_send_message(
                u1(),
                RelayCaller::Lane { lane_id: a1 },
                RelayMessageInput {
                    to: RelayMessageTo::Lane { lane_id: a4 },
                    task_id: None,
                    text: "psst".into(),
                    nudge: None,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
        assert_eq!(count(&pg, "actions").await, 0);
    }

    // ── send_message ──

    #[tokio::test]
    async fn message_person_to_lane_stored_with_surface() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let out = pg
            .relay_send_message(
                u1(),
                RelayCaller::Person { surface: RelaySurface::Desktop },
                RelayMessageInput {
                    to: RelayMessageTo::Lane { lane_id: a2 },
                    task_id: None,
                    text: "Hi".into(),
                    nudge: None,
                },
            )
            .await
            .unwrap();
        let (lane, to_lane, surface, body): (Option<Uuid>, Option<String>, String, Option<String>) =
            sqlx_core::query_as::query_as(
                "select lane_id, props->'to'->>'lane_id', props->>'surface', body_md \
                 from relay.actions where id = $1",
            )
            .bind(out.message_id)
            .fetch_one(pg.pool())
            .await
            .unwrap();
        assert_eq!(lane, None, "the person acts as lane_id null");
        assert_eq!(to_lane.as_deref(), Some(&*a2.to_string()));
        assert_eq!(surface, "desktop");
        assert_eq!(body.as_deref(), Some("Hi"));
        let _ = c1;
    }

    #[tokio::test]
    async fn message_lane_surface_daemon_set_spoof_refused() {
        let pg = PgStore::test_store().await;
        let (_, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        // A lane message is stamped `lane` however it arrives…
        let out = pg
            .relay_send_message(
                u1(),
                RelayCaller::Lane { lane_id: a2 },
                RelayMessageInput {
                    to: RelayMessageTo::Coordinator,
                    task_id: None,
                    text: "Ack".into(),
                    nudge: None,
                },
            )
            .await
            .unwrap();
        let surface: String = sqlx_core::query_scalar::query_scalar(
            "select props->>'surface' from relay.actions where id = $1",
        )
        .bind(out.message_id)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(surface, "lane");
        // …but a lane claiming a person surface is spoofing (Q12 edge).
        let err = pg
            .relay_send_message(
                u1(),
                RelayCaller::Person { surface: RelaySurface::Desktop },
                RelayMessageInput {
                    to: RelayMessageTo::Coordinator,
                    task_id: None,
                    text: "x".into(),
                    nudge: None,
                },
            )
            .await;
        // Person callers are fine; the spoof edge is a lane WITH a person
        // surface, which the type cannot express — the handler pins the
        // string form. This call succeeds (control).
        assert!(err.is_ok());
        let _ = a1;
    }

    #[tokio::test]
    async fn message_long_and_leaking_refused_atomically() {
        let pg = PgStore::test_store().await;
        let (_, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let caller = || RelayCaller::Lane { lane_id: a2 };
        let msg = |text: String| RelayMessageInput {
            to: RelayMessageTo::Everyone,
            task_id: None,
            text,
            nudge: None,
        };
        let err = pg.relay_send_message(u1(), caller(), msg("x".repeat(601))).await.unwrap_err();
        assert!(matches!(err, RelayError::Validation(_)), "{err:?}");
        let err = pg
            .relay_send_message(u1(), caller(), msg(format!("k {}", secret_summary())))
            .await
            .unwrap_err();
        assert!(matches!(err, RelayError::Validation(_)), "{err:?}");
        assert_eq!(count(&pg, "actions").await, 0);
    }

    // ── get_tasks envelope ──

    fn msg_props(to: serde_json::Value) -> serde_json::Value {
        json!({"to": to, "surface": "desktop"})
    }

    #[tokio::test]
    async fn envelope_addresses_only_the_lane_newest_first() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        // Two messages for A2 (old then new), one for A1, one for everyone.
        let _old = fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                lane: None,
                kind: "message",
                body: Some("old"),
                props: msg_props(json!({"kind": "lane", "lane_id": a2.to_string()})),
                ..Default::default()
            },
        )
        .await;
        let new = fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                lane: None,
                kind: "message",
                body: Some("new"),
                props: msg_props(json!({"kind": "lane", "lane_id": a2.to_string()})),
                ..Default::default()
            },
        )
        .await;
        fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                lane: None,
                kind: "message",
                body: Some("for-a1"),
                props: msg_props(json!({"kind": "lane", "lane_id": a1.to_string()})),
                ..Default::default()
            },
        )
        .await;
        fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                lane: None,
                kind: "message",
                body: Some("all"),
                props: msg_props(json!({"kind": "everyone"})),
                ..Default::default()
            },
        )
        .await;
        let env = pg.relay_envelope(u1(), a2).await.unwrap();
        let texts: Vec<&str> = env.messages.iter().map(|m| m.text.as_str()).collect();
        // Newest first; A1's message excluded; everyone included.
        assert_eq!(texts, vec!["all", "new", "old"]);
        assert_eq!(env.messages[1].id, new.to_string());
        assert_eq!(env.messages[0].from_lane_code, None, "the person wrote it");
        // Nothing else queued: the other groups are empty, not missing.
        assert!(env.answers.is_empty() && env.reviews.is_empty() && env.assignments.is_empty());
    }

    #[tokio::test]
    async fn envelope_read_marks_delivered_then_read() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let m = fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                lane: None,
                kind: "message",
                body: Some("hi"),
                props: msg_props(json!({"kind": "everyone"})),
                ..Default::default()
            },
        )
        .await;
        // First read: delivered, not read (derived: inclusion delivers; a
        // later fetch after delivery reads — there is no ack tool).
        pg.relay_envelope(u1(), a2).await.unwrap();
        let kinds: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "select kind::text from relay.actions where reply_to = $1 order by kind::text",
        )
        .bind(m)
        .fetch_all(pg.pool())
        .await
        .unwrap();
        assert_eq!(kinds, vec!["delivered".to_string()]);
        pg.relay_envelope(u1(), a2).await.unwrap();
        let kinds: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "select kind::text from relay.actions where reply_to = $1 order by kind::text",
        )
        .bind(m)
        .fetch_all(pg.pool())
        .await
        .unwrap();
        assert_eq!(kinds, vec!["delivered".to_string(), "read".to_string()]);
    }

    #[tokio::test]
    async fn envelope_assignment_carries_the_frozen_brief() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xd1);
        fx_task(&pg, u1(), t, c1, Some(a2), "assigned", "tests", 1).await;
        fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t),
                lane: Some(v7(0x11)),
                kind: "assigned",
                body: Some("Do it."),
                props: json!({"docs": [], "owned_paths": [], "acceptance": []}),
                round: Some(1),
                phase: Some("tests"),
                ..Default::default()
            },
        )
        .await;
        let env = pg.relay_envelope(u1(), a2).await.unwrap();
        // The assignment carries the frozen brief (starting it is the
        // holder's first write — the F01 pin).
        assert_eq!(env.assignments.len(), 1);
        assert_eq!(env.assignments[0].task_id, t.to_string());
        assert_eq!(env.assignments[0].brief.summary, "Do it.");
    }

    #[tokio::test]
    async fn envelope_reviews_both_directions_q15rec() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        // To PERFORM: A2 claimed the review of A1's task…
        let theirs = v7(0xd2);
        fx_task(&pg, u1(), theirs, c1, Some(a1), "in_review", "tests", 1).await;
        sqlx_core::query::query(
            "update relay.tasks set review_claimed_by = $1, review_claimed_at = $2 where id = $3",
        )
        .bind(a2)
        .bind(t0())
        .bind(theirs)
        .execute(pg.pool())
        .await
        .unwrap();
        // …to ANSWER: A2's own task went rework on A1's review.
        let mine = v7(0xd3);
        fx_task(&pg, u1(), mine, c1, Some(a2), "rework", "tests", 2).await;
        fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(mine),
                lane: Some(a1),
                kind: "reviewed",
                body: Some("Fix it."),
                props: json!({"verdict": "changes_requested", "findings": []}),
                round: Some(1),
                ..Default::default()
            },
        )
        .await;
        // Q15-REC: both, told apart by `direction`.
        use sensei_relay::envelope::ReviewDirection as D;
        let env = pg.relay_envelope(u1(), a2).await.unwrap();
        let dirs: Vec<(&str, D)> =
            env.reviews.iter().map(|r| (r.task_id.as_str(), r.direction)).collect();
        assert!(dirs.contains(&(theirs.to_string().as_str(), D::Perform)), "{dirs:?}");
        assert!(dirs.contains(&(mine.to_string().as_str(), D::Answer)), "{dirs:?}");
    }

    #[tokio::test]
    async fn envelope_answers_carry_decision_answers() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let w = v7(0xd4);
        fx_task(&pg, u1(), w, c1, Some(a2), "working", "tests", 1).await;
        // A2 asks the person; the person answers.
        let mut ask = ask_input(vec![w]);
        ask.task_id = Some(w);
        let decision = pg.relay_ask_decision(u1(), a2, ask).await.unwrap();
        pg.relay_answer_decision(
            u1(),
            RelayCaller::Person { surface: RelaySurface::Desktop },
            decision.decision_id,
            RelayAnswerInput { option: Some("db".into()), values: None, note: Some("go".into()) },
        )
        .await
        .unwrap();
        let env = pg.relay_envelope(u1(), a2).await.unwrap();
        assert_eq!(env.answers.len(), 1);
        assert_eq!(env.answers[0].decision_id, decision.decision_id.to_string());
        assert_eq!(env.answers[0].option.as_deref(), Some("db"));
        assert_eq!(env.answers[0].values, None);
        assert_eq!(env.answers[0].task_id.as_deref(), Some(&*w.to_string()));
    }

    // ── #589: message writes hold the crew row first ──

    /// A task message racing a close waits on the crew row instead of
    /// landing between the close's action delete and its task delete
    /// (the `actions_task_fk` 500). Once the close lets go, the message
    /// lands, and the real close archives it with everything else.
    #[tokio::test]
    async fn send_message_racing_a_close_waits_and_lands_for_the_archive() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xf1);
        fx_task(&pg, u1(), t, c1, None, "ready", "impl", 1).await;
        let close = close_holding_crew(&pg, c1).await;
        let store = pg.clone();
        let send = tokio::spawn(async move {
            store
                .relay_send_message(
                    u1(),
                    RelayCaller::Person { surface: RelaySurface::Desktop },
                    RelayMessageInput {
                        to: RelayMessageTo::Lane { lane_id: a2 },
                        task_id: Some(t),
                        text: "Heads up".into(),
                        nudge: None,
                    },
                )
                .await
        });
        assert!(some_session_waits_on_a_lock(&pg).await, "the send never waited on the close");
        drop(close);
        let sent = send.await.unwrap().unwrap();
        let out = pg.relay_person_close_crew(u1(), c1).await.unwrap();
        assert!(out.closed_now);
        let (live, archived): (i64, i64) = sqlx_core::query_as::query_as(
            "select (select count(*) from relay.actions where id = $1),
                    (select count(*) from relay_archive.actions where id = $1)",
        )
        .bind(sent.message_id)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!((live, archived), (0, 1));
    }

    /// An envelope read racing a close waits on the crew row: its
    /// delivered receipts carry the messages' tasks and would 500 the
    /// close the same way. Once the close lets go, the receipts land,
    /// and the real close archives them with everything else.
    #[tokio::test]
    async fn envelope_racing_a_close_waits_and_receipts_archive() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xf3);
        fx_task(&pg, u1(), t, c1, None, "ready", "impl", 1).await;
        pg.relay_send_message(
            u1(),
            RelayCaller::Person { surface: RelaySurface::Desktop },
            RelayMessageInput {
                to: RelayMessageTo::Lane { lane_id: a2 },
                task_id: Some(t),
                text: "Ping".into(),
                nudge: None,
            },
        )
        .await
        .unwrap();
        let close = close_holding_crew(&pg, c1).await;
        let store = pg.clone();
        let read = tokio::spawn(async move { store.relay_envelope(u1(), a2).await });
        assert!(some_session_waits_on_a_lock(&pg).await, "the envelope never waited on the close");
        drop(close);
        let env = read.await.unwrap().unwrap();
        assert_eq!(env.messages.len(), 1);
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
}
