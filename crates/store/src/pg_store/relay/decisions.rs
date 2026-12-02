use super::*;

impl PgStore {
    /// Ask a decision and block its tasks — one transaction.
    pub async fn relay_ask_decision(
        &self,
        user_id: Uuid,
        caller_lane: Uuid,
        input: RelayAskInput,
    ) -> Result<RelayAskOutput, RelayError> {
        let lane_crew: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
            "select crew_id from relay.lanes where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(caller_lane)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some(crew_id) = lane_crew else {
            return Err(RelayError::NotFound("lane not found".into()));
        };
        check_summary(&input.question, "question")?;
        // The ask's own task, when named, stamps the round/phase.
        let task_stamp: Option<(i32, String)> = match input.task_id {
            Some(task_id) => {
                let row: Option<(Uuid, i32, String)> = sqlx_core::query_as::query_as(
                    "select crew_id, round, phase::text from relay.tasks
                     where user_id = $1 and id = $2",
                )
                .bind(user_id)
                .bind(task_id)
                .fetch_optional(self.pool())
                .await
                .map_err(db_err)?;
                let Some((task_crew, round, phase)) = row else {
                    return Err(RelayError::NotFound("task not found".into()));
                };
                if task_crew != crew_id {
                    return Err(RelayError::NotFound("task not found".into()));
                }
                Some((round, phase))
            }
            None => None,
        };
        if let RelayAskedOf::Lane(lane_id) = input.asked_of {
            let asked: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
                "select id from relay.lanes where user_id = $1 and crew_id = $2 and id = $3",
            )
            .bind(user_id)
            .bind(crew_id)
            .bind(lane_id)
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?;
            if asked.is_none() {
                return Err(RelayError::NotFound("lane not found".into()));
            }
        }
        if let Some(recommended) = &input.recommended
            && !input.options.iter().any(|o| &o.id == recommended)
        {
            return Err(RelayError::Validation("recommended is not one of the options".into()));
        }
        // Every blocked task resolves and blocks — validated before a
        // single write, so one bad ref refuses the whole ask.
        let mut blocked = Vec::with_capacity(input.blocks.len());
        for blocked_id in &input.blocks {
            let row: Option<(Uuid, String)> = sqlx_core::query_as::query_as(
                "select crew_id, state::text from relay.tasks where user_id = $1 and id = $2",
            )
            .bind(user_id)
            .bind(blocked_id)
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?;
            let Some((task_crew, state)) = row else {
                return Err(RelayError::NotFound("task not found".into()));
            };
            if task_crew != crew_id {
                return Err(RelayError::NotFound("task not found".into()));
            }
            let cur = parse_state(&state)?;
            transition(cur, TaskEvent::Blocked)
                .map_err(|_| RelayError::Conflict(format!("a {} task cannot block", word(cur))))?;
            blocked.push((*blocked_id, cur));
        }
        let options: Vec<serde_json::Value> = input
            .options
            .iter()
            .map(|o| {
                let mut option = serde_json::Map::from_iter([
                    ("id".to_owned(), serde_json::Value::String(o.id.clone())),
                    ("label".to_owned(), serde_json::Value::String(o.label.clone())),
                ]);
                if let Some(detail) = &o.detail {
                    option.insert("detail".into(), serde_json::Value::String(detail.clone()));
                }
                serde_json::Value::Object(option)
            })
            .collect();
        let mut props = serde_json::Map::from_iter([
            (
                "blocks".to_owned(),
                serde_json::Value::Array(
                    input
                        .blocks
                        .iter()
                        .map(|id| serde_json::Value::String(id.to_string()))
                        .collect(),
                ),
            ),
            (
                "asked_of".to_owned(),
                serde_json::Value::String(match input.asked_of {
                    RelayAskedOf::Person => "person".to_owned(),
                    RelayAskedOf::Lane(lane_id) => lane_id.to_string(),
                }),
            ),
        ]);
        // Buttons or a form (#389 D2): `validate_props` refuses both, neither,
        // and a response outside the subset, before any write.
        if !options.is_empty() {
            props.insert("options".into(), serde_json::Value::Array(options));
        }
        if let Some(response) = &input.response {
            // jsonb reorders `properties`; the layout keeps the lane's order.
            props.insert("response".into(), with_lane_order(response.clone()));
        }
        if let Some(context) = &input.context {
            props.insert("context".into(), serde_json::Value::String(context.clone()));
        }
        if let Some(recommended) = &input.recommended {
            props.insert("recommended".into(), serde_json::Value::String(recommended.clone()));
        }
        let props = serde_json::Value::Object(props);
        validate_props(RelayActionKind::Asked, &props)
            .map_err(|e| RelayError::Validation(e.message))?;
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        Self::relay_hold_lane_crew(&mut tx, user_id, caller_lane).await?;
        for (blocked_id, cur) in &blocked {
            // The state was read before the crew row was held: a task a
            // close interrupted meanwhile is refused, not blocked over.
            let blocked_now = sqlx_core::query::query(
                "update relay.tasks set state = 'blocked'::relay.task_state,
                        blocked_from_state = $1::relay.task_state,
                        state_changed_at = current_timestamp
                 where user_id = $2 and id = $3 and state = $1::relay.task_state",
            )
            .bind(word(*cur))
            .bind(user_id)
            .bind(blocked_id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
            if blocked_now.rows_affected() == 0 {
                return Err(RelayError::Conflict("a blocked task changed state; ask again".into()));
            }
        }
        let decision_id = new_id();
        sqlx_core::query::query(
            "insert into relay.actions
               (user_id, id, crew_id, task_id, lane_id, kind, round, phase,
                body_md, props)
             values ($1, $2, $3, $4, $5, 'asked'::relay.action_kind, $6,
                     $7::relay.task_phase, $8, $9)",
        )
        .bind(user_id)
        .bind(decision_id)
        .bind(crew_id)
        .bind(input.task_id)
        .bind(caller_lane)
        .bind(task_stamp.as_ref().map(|(round, _)| *round))
        .bind(task_stamp.as_ref().map(|(_, phase)| phase.clone()))
        .bind(input.question.as_str())
        .bind(props)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(RelayAskOutput { decision_id })
    }

    /// Answer a decision (the asked-of party only) and resume its tasks —
    /// one transaction.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    pub async fn relay_answer_decision(
        &self,
        user_id: Uuid,
        caller: RelayCaller,
        decision_id: Uuid,
        input: RelayAnswerInput,
    ) -> Result<RelayAnswerOutput, RelayError> {
        let ask: Option<(Uuid, Option<Uuid>, serde_json::Value, Option<i32>, Option<String>)> =
            sqlx_core::query_as::query_as(
                "select crew_id, task_id, props, round, phase::text from relay.actions
                 where user_id = $1 and id = $2 and kind = 'asked'",
            )
            .bind(user_id)
            .bind(decision_id)
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?;
        let Some((crew_id, task_id, props, ask_round, ask_phase)) = ask else {
            return Err(RelayError::NotFound("decision not found".into()));
        };
        let answered: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
            "select id from relay.actions
             where user_id = $1 and reply_to = $2 and kind = 'answered'",
        )
        .bind(user_id)
        .bind(decision_id)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        if answered.is_some() {
            return Err(RelayError::Conflict("decision is already answered".into()));
        }
        let asked_of = props
            .get("asked_of")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RelayError::Internal("ask has no asked_of".into()))?;
        let (lane_id, surface) = match &caller {
            RelayCaller::Person { surface } if asked_of == "person" => (
                None,
                resolve_surface(Caller::Person, Some(*surface))
                    .map_err(|e| RelayError::Validation(e.message))?,
            ),
            RelayCaller::Lane { lane_id } if asked_of == lane_id.to_string() => {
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
            _ => {
                return Err(RelayError::Forbidden("only the asked-of party answers".into()));
            }
        };
        // An options decision takes a pick; a form takes values, checked
        // against the stored schema before anything is written (#389 D3).
        let chosen = match props.get("response").filter(|v| !v.is_null()) {
            Some(response) => {
                if input.option.is_some() {
                    return Err(RelayError::Validation(
                        "this decision is a form: answer with values, not option".into(),
                    ));
                }
                let values = input.values.as_ref().ok_or_else(|| {
                    RelayError::Validation("values is required to answer a form".into())
                })?;
                validate_values(response, values).map_err(RelayError::Validation)?;
                ("values", values.clone())
            }
            None => {
                if input.values.is_some() {
                    return Err(RelayError::Validation(
                        "this decision takes an option, not values".into(),
                    ));
                }
                let option = input
                    .option
                    .as_deref()
                    .ok_or_else(|| RelayError::Validation("option is required".into()))?;
                let options = props
                    .get("options")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| RelayError::Internal("ask has no options".into()))?;
                if !options.iter().any(|o| o.get("id").and_then(|v| v.as_str()) == Some(option)) {
                    return Err(RelayError::Validation(format!("unknown option {option}")));
                }
                ("option", serde_json::Value::String(option.to_owned()))
            }
        };
        if let Some(note) = &input.note {
            check_summary(note, "note")?;
        }
        let mut answer_props = serde_json::json!({"surface": word(surface)});
        answer_props[chosen.0] = chosen.1;
        validate_props(RelayActionKind::Answered, &answer_props)
            .map_err(|e| RelayError::Validation(e.message))?;
        let ask_blocks: Vec<Uuid> = props
            .get("blocks")
            .and_then(|v| v.as_array())
            .map(|blocks| {
                blocks
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .and_then(|s| Uuid::parse_str(s).ok())
                            .ok_or_else(|| RelayError::Internal("ask blocks are corrupt".into()))
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?
            .unwrap_or_default();
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        Self::relay_hold_crew(&mut tx, user_id, crew_id).await?;
        let answer_id = new_id();
        sqlx_core::query::query(
            "insert into relay.actions
               (user_id, id, crew_id, task_id, lane_id, kind, round, phase,
                body_md, props, reply_to)
             values ($1, $2, $3, $4, $5, 'answered'::relay.action_kind, $6,
                     $7::relay.task_phase, $8, $9, $10)",
        )
        .bind(user_id)
        .bind(answer_id)
        .bind(crew_id)
        .bind(task_id)
        .bind(lane_id)
        .bind(ask_round)
        .bind(ask_phase)
        .bind(input.note.as_deref())
        .bind(answer_props)
        .bind(decision_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        // Resume what the ask blocked. A task that moved on meanwhile
        // (merged, cancelled, re-planned) is left alone — the answer still
        // records; the resume is best-effort per task (derived).
        for blocked_id in &ask_blocks {
            let row: Option<(String, Option<String>, String)> = sqlx_core::query_as::query_as(
                "select state::text, blocked_from_state::text, executor::text from relay.tasks
                 where user_id = $1 and id = $2 for update",
            )
            .bind(user_id)
            .bind(blocked_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
            let Some((state, blocked_from, executor)) = row else {
                continue;
            };
            if state != "blocked" {
                continue;
            }
            // The gate's ask (2.8): `skip_gate` cancels the broker task and
            // leaves the gated task approved for a manual merge; `retry`
            // resumes it to the pool like any other answer.
            if executor == "broker" && input.option.as_deref() == Some(GATE_SKIP_OPTION) {
                let cancelled = transition(RelayTaskState::Blocked, TaskEvent::Cancelled)
                    .map_err(|_| RelayError::Internal("blocked task cannot cancel".into()))?;
                sqlx_core::query::query(
                    "update relay.tasks set state = $1::relay.task_state,
                            blocked_from_state = null, state_changed_at = current_timestamp
                     where user_id = $2 and id = $3",
                )
                .bind(word(cancelled))
                .bind(user_id)
                .bind(blocked_id)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                continue;
            }
            let from =
                blocked_from.as_deref().map(parse_state).transpose()?.ok_or_else(|| {
                    RelayError::Internal("blocked task has no blocked_from".into())
                })?;
            let next =
                transition(RelayTaskState::Blocked, TaskEvent::Unblocked { blocked_from: from })
                    .map_err(|_| RelayError::Internal("blocked task cannot resume".into()))?;
            sqlx_core::query::query(
                "update relay.tasks set state = $1::relay.task_state,
                        blocked_from_state = null, state_changed_at = current_timestamp
                 where user_id = $2 and id = $3",
            )
            .bind(word(next))
            .bind(user_id)
            .bind(blocked_id)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
        }
        tx.commit().await.map_err(db_err)?;
        Ok(RelayAnswerOutput { action_id: answer_id, task_id, crew_id })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pg_store::relay::test_support::{
        ask_input, count, form_response, fx_lane, fx_task, fx_two_crews, lane_write_racing_a_close,
        no_filter, task_state, u1, v7, write_racing_a_task_move,
    };
    use serde_json::json;

    #[tokio::test]
    async fn ask_blocks_tasks_remembering_where() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let w = v7(0x91);
        fx_task(&pg, u1(), w, c1, Some(a2), "working", "tests", 1).await;
        let r = v7(0x92);
        fx_task(&pg, u1(), r, c1, Some(a1), "in_review", "tests", 1).await;
        let out = pg.relay_ask_decision(u1(), a1, ask_input(vec![w, r])).await.unwrap();
        for (t, from) in [(w, "working"), (r, "in_review")] {
            let (state, mem): (String, Option<String>) = sqlx_core::query_as::query_as(
                "select state::text, blocked_from_state::text from relay.tasks where id = $1",
            )
            .bind(t)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            assert_eq!((state.as_str(), mem.as_deref()), ("blocked", Some(from)));
        }
        let (asked_of, blocks): (String, serde_json::Value) = sqlx_core::query_as::query_as(
            "select props->>'asked_of', props->'blocks' from relay.actions where id = $1",
        )
        .bind(out.decision_id)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(asked_of, "person");
        // Blocks are task-id strings (the view's contract).
        assert_eq!(blocks, json!([w.to_string(), r.to_string()]));
    }

    #[tokio::test]
    async fn ask_unknown_block_refused_atomically() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let w = v7(0x93);
        fx_task(&pg, u1(), w, c1, Some(a2), "working", "tests", 1).await;
        let err = pg.relay_ask_decision(u1(), a1, ask_input(vec![w, v7(0x99)])).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
        assert_eq!(task_state(&pg, w).await, "working");
        assert_eq!(count(&pg, "actions").await, 0);
    }

    #[tokio::test]
    async fn answer_unblocks_to_blocked_from() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let w = v7(0x94);
        fx_task(&pg, u1(), w, c1, Some(a2), "working", "tests", 1).await;
        let ask = pg.relay_ask_decision(u1(), a1, ask_input(vec![w])).await.unwrap();
        let answer = RelayAnswerInput { option: Some("db".into()), values: None, note: None };
        let action = pg
            .relay_answer_decision(
                u1(),
                RelayCaller::Person { surface: RelaySurface::Desktop },
                ask.decision_id,
                answer,
            )
            .await
            .unwrap();
        assert_eq!(task_state(&pg, w).await, "working");
        let (mem, reply_to, surface): (Option<String>, Option<Uuid>, String) =
            sqlx_core::query_as::query_as(
                "select t.blocked_from_state::text, a.reply_to, a.props->>'surface' \
             from relay.actions a join relay.tasks t on t.id = $1 where a.id = $2",
            )
            .bind(w)
            .bind(action.action_id)
            .fetch_one(pg.pool())
            .await
            .unwrap();
        assert_eq!(mem, None, "resume clears the memory (Q5)");
        assert_eq!(reply_to, Some(ask.decision_id));
        assert_eq!(surface, "desktop");
    }

    #[tokio::test]
    async fn answer_refuses_wrong_party_and_repeats() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let w = v7(0x95);
        fx_task(&pg, u1(), w, c1, Some(a2), "working", "tests", 1).await;
        // Asked of the lane: the person can't answer for it.
        let mut lane_ask = ask_input(vec![w]);
        lane_ask.asked_of = RelayAskedOf::Lane(a2);
        let ask = pg.relay_ask_decision(u1(), a1, lane_ask).await.unwrap();
        let answer = || RelayAnswerInput { option: Some("db".into()), values: None, note: None };
        let err = pg
            .relay_answer_decision(
                u1(),
                RelayCaller::Person { surface: RelaySurface::Desktop },
                ask.decision_id,
                answer(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, RelayError::Forbidden(_)), "{err:?}");
        // The lane answers (daemon stamps `lane`, Q12)…
        pg.relay_answer_decision(
            u1(),
            RelayCaller::Lane { lane_id: a2 },
            ask.decision_id,
            answer(),
        )
        .await
        .unwrap();
        // …once: a second answer conflicts.
        let err = pg
            .relay_answer_decision(
                u1(),
                RelayCaller::Lane { lane_id: a2 },
                ask.decision_id,
                answer(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
    }

    /// `form_response` as the daemon stores it: with the layout it adds, in the lane's order.
    fn stored_form_response() -> serde_json::Value {
        let mut stored = form_response();
        stored["layout"] =
            json!({"type": "vertical", "elements": [{"scope": "#/path"}, {"scope": "#/count"}]});
        stored
    }

    fn form_ask(blocks: Vec<Uuid>) -> RelayAskInput {
        RelayAskInput {
            options: vec![],
            recommended: None,
            response: Some(form_response()),
            ..ask_input(blocks)
        }
    }

    fn values_answer(values: serde_json::Value) -> RelayAnswerInput {
        RelayAnswerInput { option: None, values: Some(values), note: None }
    }

    async fn answered_count(pg: &PgStore) -> i64 {
        sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.actions where kind = 'answered'",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn ask_with_a_response_stores_it_and_no_options() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let w = v7(0x96);
        fx_task(&pg, u1(), w, c1, Some(a2), "working", "tests", 1).await;
        let out = pg.relay_ask_decision(u1(), a1, form_ask(vec![w])).await.unwrap();
        let props: serde_json::Value =
            sqlx_core::query_scalar::query_scalar("select props from relay.actions where id = $1")
                .bind(out.decision_id)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(props["response"], stored_form_response());
        assert!(props.get("options").is_none(), "a form carries no options: {props}");
        assert_eq!(task_state(&pg, w).await, "blocked");
    }

    #[tokio::test]
    async fn ask_without_a_layout_keeps_the_lanes_field_order() {
        // jsonb stores object keys shorter-first, so `properties` comes back as
        // ship, count, target; the order the lane wrote survives only as an array.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let w = v7(0x9c);
        fx_task(&pg, u1(), w, c1, Some(a2), "working", "tests", 1).await;
        let mut ask = form_ask(vec![w]);
        ask.response = Some(
            serde_json::from_str(
                r#"{"schema": {"type": "object", "properties": {
                    "target": {"type": "string", "enum": ["develop", "main"]},
                    "count": {"type": "integer"},
                    "ship": {"type": "boolean"}}}}"#,
            )
            .unwrap(),
        );
        let out = pg.relay_ask_decision(u1(), a1, ask).await.unwrap();
        let props: serde_json::Value =
            sqlx_core::query_scalar::query_scalar("select props from relay.actions where id = $1")
                .bind(out.decision_id)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(
            props["response"]["layout"],
            json!({"type": "vertical", "elements": [
                {"scope": "#/target"}, {"scope": "#/count"}, {"scope": "#/ship"}]}),
            "{props}"
        );
        // A lane's own layout is stored as sent.
        let mut ask = form_ask(vec![]);
        let layout = json!({"type": "vertical", "elements": [
            {"scope": "#/count", "label": "How many"}, {"scope": "#/path"}]});
        ask.response.as_mut().unwrap()["layout"] = layout.clone();
        let out = pg.relay_ask_decision(u1(), a1, ask).await.unwrap();
        let now = pg.relay_now(u1(), no_filter()).await.unwrap();
        let d = now["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == json!(out.decision_id))
            .unwrap()
            .clone();
        assert_eq!(d["response"]["layout"], layout);
    }

    #[tokio::test]
    async fn ask_out_of_the_subset_is_refused_and_writes_nothing() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let w = v7(0x97);
        fx_task(&pg, u1(), w, c1, Some(a2), "working", "tests", 1).await;
        let mut ask = form_ask(vec![w]);
        ask.response = Some(json!({"schema": {"type": "object", "properties": {
            "files": {"type": "array", "items": {"type": "string"}}}}}));
        let err = pg.relay_ask_decision(u1(), a1, ask).await.unwrap_err();
        match err {
            RelayError::Validation(m) => assert!(m.contains("files") && m.contains("array"), "{m}"),
            other => panic!("{other:?}"),
        }
        // Options and response together: refused the same way.
        let mut both = form_ask(vec![w]);
        both.options = ask_input(vec![]).options;
        let err = pg.relay_ask_decision(u1(), a1, both).await.unwrap_err();
        assert!(matches!(err, RelayError::Validation(_)), "{err:?}");
        assert_eq!(task_state(&pg, w).await, "working");
        assert_eq!(count(&pg, "actions").await, 0);
    }

    #[tokio::test]
    async fn answer_with_values_stores_them_and_resumes() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let w = v7(0x98);
        fx_task(&pg, u1(), w, c1, Some(a2), "working", "tests", 1).await;
        let ask = pg.relay_ask_decision(u1(), a1, form_ask(vec![w])).await.unwrap();
        let values = json!({"path": "src/relay", "count": 2});
        let action = pg
            .relay_answer_decision(
                u1(),
                RelayCaller::Person { surface: RelaySurface::Desktop },
                ask.decision_id,
                values_answer(values.clone()),
            )
            .await
            .unwrap();
        let props: serde_json::Value =
            sqlx_core::query_scalar::query_scalar("select props from relay.actions where id = $1")
                .bind(action.action_id)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(props, json!({"values": values, "surface": "desktop"}));
        assert_eq!(task_state(&pg, w).await, "working");
    }

    #[tokio::test]
    async fn answer_must_fit_the_decision_and_its_schema() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let w = v7(0x9a);
        fx_task(&pg, u1(), w, c1, Some(a2), "working", "tests", 1).await;
        let form = pg.relay_ask_decision(u1(), a1, form_ask(vec![w])).await.unwrap();
        let pick = pg.relay_ask_decision(u1(), a1, ask_input(vec![])).await.unwrap();
        let person = || RelayCaller::Person { surface: RelaySurface::Desktop };
        let refused = |r: Result<RelayAnswerOutput, RelayError>, needle: &str| match r {
            Err(RelayError::Validation(m)) => assert!(m.contains(needle), "`{m}` lacks `{needle}`"),
            other => panic!("{other:?}"),
        };
        let option = RelayAnswerInput { option: Some("db".into()), values: None, note: None };
        refused(pg.relay_answer_decision(u1(), person(), form.decision_id, option).await, "values");
        refused(
            pg.relay_answer_decision(
                u1(),
                person(),
                pick.decision_id,
                values_answer(json!({"a": 1})),
            )
            .await,
            "option",
        );
        for (values, needle) in [
            (json!({"count": 2}), "values.path is required"),
            (json!({"path": "lib/x"}), "values.path"),
            (json!({"path": "src/x", "count": 9}), "values.count"),
            (json!({"path": "src/x", "bogus": true}), "values.bogus"),
        ] {
            refused(
                pg.relay_answer_decision(u1(), person(), form.decision_id, values_answer(values))
                    .await,
                needle,
            );
        }
        assert_eq!(answered_count(&pg).await, 0, "a refused answer records nothing");
        assert_eq!(task_state(&pg, w).await, "blocked", "the decision stays open");
    }

    #[tokio::test]
    async fn form_decision_reads_carry_response_and_values() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let w = v7(0x9b);
        fx_task(&pg, u1(), w, c1, Some(a2), "working", "tests", 1).await;
        let mut ask = form_ask(vec![w]);
        ask.task_id = Some(w);
        let decision = pg.relay_ask_decision(u1(), a2, ask).await.unwrap();
        // Needs you, the stream's row, and the task view all carry the response.
        let now = pg.relay_now(u1(), no_filter()).await.unwrap();
        let d = now["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == decision.decision_id.to_string())
            .cloned()
            .unwrap_or_else(|| panic!("not on Now: {now}"));
        assert_eq!(d["response"], stored_form_response());
        assert_eq!(d["options"], json!([]));
        let row = pg.relay_decision_row(decision.decision_id).await.unwrap().unwrap();
        assert_eq!(row["response"], stored_form_response());
        let view = pg.relay_task_view(u1(), c1, w).await.unwrap();
        assert_eq!(view["decision"]["response"], stored_form_response());
        assert_eq!(view["decision"]["options"], json!([]));
        // Answered: the asking lane's envelope reads the values, option null.
        let values = json!({"path": "src/x"});
        pg.relay_answer_decision(
            u1(),
            RelayCaller::Person { surface: RelaySurface::Desktop },
            decision.decision_id,
            values_answer(values.clone()),
        )
        .await
        .unwrap();
        let env = pg.relay_envelope(u1(), a2).await.unwrap();
        assert_eq!(env.answers.len(), 1);
        assert_eq!(env.answers[0].option, None);
        assert_eq!(env.answers[0].values, Some(values));
    }

    /// An ask that blocks the dead lane's task races the close: `410`,
    /// and the task stays interrupted, not blocked.
    #[tokio::test]
    async fn ask_racing_a_close_waits_for_the_crew() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xd5);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let out = lane_write_racing_a_close(
            &pg,
            c1,
            a2,
            pg.relay_ask_decision(u1(), a2, ask_input(vec![t])),
        )
        .await;
        assert!(matches!(&out, Err(RelayError::Gone(_))), "{:?}", out.err());
        assert_eq!(task_state(&pg, t).await, "interrupted");
    }

    /// A live lane asks, blocking the dead lane's task, while a close
    /// releases the dead lane: the ask waits for the crew row, then finds
    /// the task interrupted (`409`) instead of blocking over the close.
    #[tokio::test]
    async fn ask_blocking_a_task_a_close_interrupts_is_refused() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let a3 = v7(0x14);
        fx_lane(&pg, u1(), a3, c1, "L3", "contributor", "tok-a3").await;
        let t = v7(0xd7);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let out = lane_write_racing_a_close(
            &pg,
            c1,
            a2,
            pg.relay_ask_decision(u1(), a3, ask_input(vec![t])),
        )
        .await;
        assert!(matches!(&out, Err(RelayError::Conflict(_))), "{:?}", out.err());
        assert_eq!(task_state(&pg, t).await, "interrupted");
    }

    /// An answer racing a cancel of a task its ask blocked records the
    /// answer but leaves the task cancelled, not resumed.
    #[tokio::test]
    async fn answer_racing_a_cancel_leaves_the_task_cancelled() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xde);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let ask = pg.relay_ask_decision(u1(), a1, ask_input(vec![t])).await.unwrap();
        let answer = RelayAnswerInput { option: Some("db".into()), values: None, note: None };
        let out = write_racing_a_task_move(
            &pg,
            t,
            "cancelled",
            pg.relay_answer_decision(
                u1(),
                RelayCaller::Person { surface: RelaySurface::Desktop },
                ask.decision_id,
                answer,
            ),
        )
        .await;
        assert!(out.is_ok(), "{:?}", out.err());
        assert_eq!(task_state(&pg, t).await, "cancelled");
    }
}
