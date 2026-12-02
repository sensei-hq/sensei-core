use super::*;

impl PgStore {
    /// A gate task's own end: done at `now`, whatever its verdict was.
    async fn relay_end_gate_task(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        user_id: Uuid,
        gate_task_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<(), RelayError> {
        sqlx_core::query::query(
            "update relay.tasks set state = 'done'::relay.task_state, completed_at = $1,
                    state_changed_at = $1
             where user_id = $2 and id = $3",
        )
        .bind(now)
        .bind(user_id)
        .bind(gate_task_id)
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    /// A ready gate task's owner and spec, for the runner (2.8). A task that
    /// is not a broker gate task, or is not `ready`, is not found.
    pub async fn relay_gate_task(&self, gate_task_id: Uuid) -> Result<RelayGateTask, RelayError> {
        let row: Option<(Uuid, Uuid, String, String, serde_json::Value)> =
            sqlx_core::query_as::query_as(
                "select user_id, crew_id, executor::text, state::text, deterministic
                 from relay.tasks where id = $1",
            )
            .bind(gate_task_id)
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?;
        match row {
            Some((user_id, crew_id, executor, state, deterministic))
                if executor == "broker" && state == "ready" =>
            {
                let spec = GateSpec::parse(&deterministic)
                    .map_err(|e| RelayError::Internal(format!("gate task {gate_task_id}: {e}")))?;
                Ok(RelayGateTask { user_id, crew_id, spec })
            }
            _ => Err(RelayError::NotFound("gate task not found".into())),
        }
    }

    /// Write a gate's outcome, one transaction (2.8): `Merged` ends the
    /// agent task done with a `merged` row (no lane) and the gate task done;
    /// `Conflict`/`VerifyFailed` rework the agent task (round + 1) with a
    /// `reviewed` row (no lane; one high finding of class `merge_conflict`
    /// or `build_failure`, the tail in `body_md`) and end the gate task
    /// done; `Error` blocks the gate task behind an `asked` to the person
    /// (`retry` | `skip_gate`) and leaves the agent task approved.
    pub async fn relay_gate_outcome(
        &self,
        gate_task_id: Uuid,
        outcome: &GateOutcome,
        now: DateTime<Utc>,
    ) -> Result<RelayGateReport, RelayError> {
        let mut asked = None;
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        let gate: Option<(Uuid, Uuid, String, String, serde_json::Value)> =
            sqlx_core::query_as::query_as(
                "select user_id, crew_id, executor::text, state::text, deterministic
                 from relay.tasks where id = $1 for update",
            )
            .bind(gate_task_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
        let Some((user_id, crew_id, executor, gate_state, deterministic)) = gate else {
            return Err(RelayError::NotFound("gate task not found".into()));
        };
        if executor != "broker" {
            return Err(RelayError::NotFound("gate task not found".into()));
        }
        if gate_state != "ready" {
            return Err(RelayError::Conflict(format!("gate task is {gate_state}, not ready")));
        }
        let spec = GateSpec::parse(&deterministic)
            .map_err(|e| RelayError::Internal(format!("gate task {gate_task_id}: {e}")))?;
        let task: Option<(String, i32, String, String)> = sqlx_core::query_as::query_as(
            "select state::text, round, phase::text, title from relay.tasks
             where user_id = $1 and id = $2 for update",
        )
        .bind(user_id)
        .bind(spec.task_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        let Some((task_state, round, phase, title)) = task else {
            return Err(RelayError::Internal("gate task names a missing task".into()));
        };
        let cur = parse_state(&task_state)?;
        if cur != RelayTaskState::Approved {
            return Err(RelayError::Conflict(format!("gated task is {}, not approved", word(cur))));
        }
        let state = match outcome {
            GateOutcome::Merged { sha } => {
                let next = transition(cur, TaskEvent::Merged)
                    .map_err(|_| RelayError::Conflict("task cannot merge".into()))?;
                sqlx_core::query::query(
                    "update relay.tasks set state = $1::relay.task_state, completed_at = $2,
                            state_changed_at = $2
                     where user_id = $3 and id = $4",
                )
                .bind(word(next))
                .bind(now)
                .bind(user_id)
                .bind(spec.task_id)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                let gates = match spec.verify_cmd.as_deref() {
                    Some(cmd) => serde_json::json!([{"cmd": cmd, "exit": 0}]),
                    None => serde_json::json!([]),
                };
                let props = serde_json::json!({
                    "commits": [sha],
                    "into": spec.base_branch,
                    "gates": gates,
                });
                validate_props(RelayActionKind::Merged, &props)
                    .map_err(|e| RelayError::Internal(format!("merged props: {}", e.message)))?;
                sqlx_core::query::query(
                    "insert into relay.actions
                       (user_id, id, crew_id, task_id, lane_id, kind, round, phase,
                        body_md, props, created_at)
                     values ($1, $2, $3, $4, null, 'merged'::relay.action_kind, $5,
                             $6::relay.task_phase, $7, $8, $9)",
                )
                .bind(user_id)
                .bind(new_id())
                .bind(crew_id)
                .bind(spec.task_id)
                .bind(round)
                .bind(phase.as_str())
                .bind(format!("Merged by the gate into {}.", spec.base_branch))
                .bind(props)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                Self::relay_end_gate_task(&mut tx, user_id, gate_task_id, now).await?;
                next
            }
            GateOutcome::Conflict { .. } | GateOutcome::VerifyFailed { .. } => {
                let (class, text, detail) = match outcome {
                    GateOutcome::Conflict { detail } => (
                        "merge_conflict",
                        format!(
                            "{} does not merge clean into {}: a merge conflict",
                            spec.branch, spec.base_branch
                        ),
                        detail.as_str(),
                    ),
                    GateOutcome::VerifyFailed { cmd, exit, tail } => (
                        "build_failure",
                        format!("`{cmd}` exited {exit} on the merged tree"),
                        tail.as_str(),
                    ),
                    _ => unreachable!("matched above"),
                };
                let next = transition(cur, TaskEvent::GateFailed)
                    .map_err(|_| RelayError::Conflict("task cannot rework".into()))?;
                let new_round = round + 1;
                sqlx_core::query::query(
                    "update relay.tasks set state = $1::relay.task_state, round = $2,
                            state_changed_at = $3
                     where user_id = $4 and id = $5",
                )
                .bind(word(next))
                .bind(new_round)
                .bind(now)
                .bind(user_id)
                .bind(spec.task_id)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                let props = serde_json::json!({
                    "verdict": word(ReviewVerdict::ChangesRequested),
                    "findings": [{
                        "severity": word(RelayFindingSeverity::High),
                        "class": class,
                        "text": text,
                    }],
                });
                validate_props(RelayActionKind::Reviewed, &props).map_err(|e| {
                    RelayError::Internal(format!("gate review props: {}", e.message))
                })?;
                let reply_to: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
                    "select id from relay.actions
                     where user_id = $1 and task_id = $2 and kind = 'reported'
                     order by created_at desc, id desc limit 1",
                )
                .bind(user_id)
                .bind(spec.task_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_err)?;
                sqlx_core::query::query(
                    "insert into relay.actions
                       (user_id, id, crew_id, task_id, lane_id, kind, round, phase,
                        body_md, props, reply_to, created_at)
                     values ($1, $2, $3, $4, null, 'reviewed'::relay.action_kind, $5,
                             $6::relay.task_phase, $7, $8, $9, $10)",
                )
                .bind(user_id)
                .bind(new_id())
                .bind(crew_id)
                .bind(spec.task_id)
                .bind(new_round)
                .bind(phase.as_str())
                .bind(detail)
                .bind(props)
                .bind(reply_to)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                Self::relay_end_gate_task(&mut tx, user_id, gate_task_id, now).await?;
                next
            }
            GateOutcome::Error(why) => {
                let blocked = transition(RelayTaskState::Ready, TaskEvent::Blocked)
                    .map_err(|_| RelayError::Internal("gate task cannot block".into()))?;
                sqlx_core::query::query(
                    "update relay.tasks set state = $1::relay.task_state,
                            blocked_from_state = 'ready'::relay.task_state, state_changed_at = $2
                     where user_id = $3 and id = $4",
                )
                .bind(word(blocked))
                .bind(now)
                .bind(user_id)
                .bind(gate_task_id)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                let props = serde_json::json!({
                    "options": [
                        {"id": GATE_RETRY_OPTION, "label": "Retry the gate"},
                        {"id": GATE_SKIP_OPTION, "label": "Skip the gate and merge by hand"},
                    ],
                    "blocks": [gate_task_id.to_string()],
                    "asked_of": "person",
                });
                validate_props(RelayActionKind::Asked, &props)
                    .map_err(|e| RelayError::Internal(format!("gate ask props: {}", e.message)))?;
                let ask_id = new_id();
                asked = Some(ask_id);
                sqlx_core::query::query(
                    "insert into relay.actions
                       (user_id, id, crew_id, task_id, lane_id, kind, round, phase,
                        body_md, props, created_at)
                     values ($1, $2, $3, $4, null, 'asked'::relay.action_kind, 1,
                             $5::relay.task_phase, $6, $7, $8)",
                )
                .bind(user_id)
                .bind(ask_id)
                .bind(crew_id)
                .bind(gate_task_id)
                .bind(phase.as_str())
                .bind(format!("The merge gate for \"{title}\" could not run: {why}"))
                .bind(props)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                cur
            }
        };
        tx.commit().await.map_err(db_err)?;
        Ok(RelayGateReport { task_id: spec.task_id, state, asked, crew_id })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pg_store::relay::test_support::{
        close_holding_crew, fx_branched_review, fx_gate, fx_run, fx_two_crews, review_input,
        some_session_waits_on_a_lock, t0, task_state, u1, v7,
    };
    use serde_json::json;

    // ── queue cutover (2.8): the deterministic gate ──

    fn gate_config() -> serde_json::Value {
        json!({"base_checkout": "/tmp/base", "base_branch": "develop", "verify_cmd": "make test-fast"})
    }

    async fn fx_run_config(pg: &PgStore, run: Uuid, config: serde_json::Value) {
        sqlx_core::query::query("update relay.runs set config = $1 where id = $2")
            .bind(config)
            .bind(run)
            .execute(pg.pool())
            .await
            .unwrap();
    }

    async fn state_round_completed(pg: &PgStore, id: Uuid) -> (String, i32, Option<DateTime<Utc>>) {
        sqlx_core::query_as::query_as(
            "select state::text, round, completed_at from relay.tasks where id = $1",
        )
        .bind(id)
        .fetch_one(pg.pool())
        .await
        .unwrap()
    }

    /// The one action of `kind` about `task`: (lane_id, round, props, body_md).
    async fn action_about(
        pg: &PgStore,
        task: Uuid,
        kind: &str,
    ) -> (Option<Uuid>, Option<i32>, serde_json::Value, Option<String>) {
        sqlx_core::query_as::query_as(
            "select lane_id, round, props, body_md from relay.actions
             where task_id = $1 and kind = $2::relay.action_kind
             order by created_at desc, id desc limit 1",
        )
        .bind(task)
        .bind(kind)
        .fetch_one(pg.pool())
        .await
        .unwrap()
    }

    #[tokio::test]
    #[allow(clippy::type_complexity)]
    async fn approving_a_branched_task_in_a_gated_run_mints_the_gate_task() {
        // An approval whose report names a branch, in a run whose config
        // names the base: the task holds approved and a ready broker gate
        // task is minted beside it — no deps (its precondition is met), the
        // spec from the report and the config — which the sweeper hands over.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let (run, t) = (v7(0xd1), v7(0xe1));
        fx_run(&pg, u1(), run, c1, "active").await;
        fx_run_config(&pg, run, gate_config()).await;
        fx_branched_review(&pg, c1, a2, a1, t, Some(run)).await;
        let out = pg.relay_submit_review(u1(), a1, t, review_input()).await.unwrap();
        assert_eq!(out.state, RelayTaskState::Approved);
        let gates: Vec<(Uuid, String, serde_json::Value, Vec<Uuid>, Option<Uuid>, String, String)> =
            sqlx_core::query_as::query_as(
                "select id, state::text, deterministic, deps, run_id, title, repo_key
                 from relay.tasks where executor = 'broker'",
            )
            .fetch_all(pg.pool())
            .await
            .unwrap();
        assert_eq!(gates.len(), 1, "{gates:?}");
        let (gate_id, state, det, deps, run_id, title, repo) = &gates[0];
        assert_eq!(state, "ready");
        assert!(deps.is_empty(), "the precondition is met at the mint");
        assert_eq!(*run_id, Some(run));
        assert_eq!(title, "gate: T");
        assert_eq!(repo, "github.com/o/r");
        let spec = GateSpec::parse(det).unwrap();
        assert_eq!(spec.task_id, t);
        assert_eq!(spec.branch, "lane/x");
        assert_eq!(spec.base_checkout, std::path::PathBuf::from("/tmp/base"));
        assert_eq!(spec.base_branch, "develop");
        assert_eq!(spec.verify_cmd.as_deref(), Some("make test-fast"));
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!(rep.gate_tasks, vec![*gate_id]);
        let handed = pg.relay_gate_task(*gate_id).await.unwrap();
        assert_eq!((handed.user_id, handed.crew_id, handed.spec), (u1(), c1, spec));
    }

    #[tokio::test]
    async fn approval_mints_no_gate_without_a_run_config_or_with_auto_merge_off() {
        // No run; a run with no gate config; a run with auto_merge false:
        // the task stays approved for a manual merge, no broker task.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let (bare, off) = (v7(0xd2), v7(0xd3));
        fx_run(&pg, u1(), bare, c1, "active").await;
        fx_run(&pg, u1(), off, c1, "active").await;
        let mut config = gate_config();
        config["auto_merge"] = json!(false);
        fx_run_config(&pg, off, config).await;
        for (n, run) in [(0xe2, None), (0xe3, Some(bare)), (0xe4, Some(off))] {
            let t = v7(n);
            fx_branched_review(&pg, c1, a2, a1, t, run).await;
            let out = pg.relay_submit_review(u1(), a1, t, review_input()).await.unwrap();
            assert_eq!(out.state, RelayTaskState::Approved, "{t}");
        }
        let brokers: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.tasks where executor = 'broker'",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(brokers, 0);
    }

    #[tokio::test]
    async fn gate_merged_ends_the_task_done_with_a_merged_row() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let (t, g) = (v7(0xe5), v7(0xe6));
        fx_gate(&pg, c1, a2, t, g).await;
        let merged = GateOutcome::Merged { sha: "abc123".into() };
        let rep = pg.relay_gate_outcome(g, &merged, t0()).await.unwrap();
        assert_eq!(
            rep,
            RelayGateReport { task_id: t, state: RelayTaskState::Done, asked: None, crew_id: c1 }
        );
        for id in [t, g] {
            let (state, _, completed) = state_round_completed(&pg, id).await;
            assert_eq!(state, "done", "{id}");
            assert_eq!(completed, Some(t0()), "{id}");
        }
        let (lane, round, props, body) = action_about(&pg, t, "merged").await;
        assert_eq!(lane, None, "the gate merges: no lane");
        assert_eq!(round, Some(1));
        assert_eq!(props["commits"], json!(["abc123"]));
        assert_eq!(props["into"], "develop");
        assert_eq!(props["gates"], json!([{"cmd": "make test-fast", "exit": 0}]));
        assert!(body.unwrap().contains("gate"));
        // A gate task that already ended takes no second outcome.
        let err = pg.relay_gate_outcome(g, &merged, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
    }

    #[tokio::test]
    async fn gate_conflict_reworks_with_a_merge_conflict_finding() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let (t, g) = (v7(0xe7), v7(0xe8));
        fx_gate(&pg, c1, a2, t, g).await;
        let conflict = GateOutcome::Conflict { detail: "CONFLICT (content): README".into() };
        let rep = pg.relay_gate_outcome(g, &conflict, t0()).await.unwrap();
        assert_eq!(
            rep,
            RelayGateReport { task_id: t, state: RelayTaskState::Rework, asked: None, crew_id: c1 }
        );
        let (state, round, _) = state_round_completed(&pg, t).await;
        assert_eq!((state.as_str(), round), ("rework", 2));
        assert_eq!(task_state(&pg, g).await, "done");
        let (lane, round, props, body) = action_about(&pg, t, "reviewed").await;
        assert_eq!(lane, None);
        assert_eq!(round, Some(2));
        assert_eq!(props["verdict"], "changes_requested");
        let findings = props["findings"].as_array().unwrap();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0]["severity"], "high");
        assert_eq!(findings[0]["class"], "merge_conflict");
        assert!(findings[0]["text"].as_str().unwrap().contains("conflict"), "{findings:?}");
        assert!(body.unwrap().contains("CONFLICT (content): README"));
    }

    #[tokio::test]
    async fn gate_verify_failure_reworks_with_a_build_failure_finding() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let (t, g) = (v7(0xe9), v7(0xea));
        fx_gate(&pg, c1, a2, t, g).await;
        let failed = GateOutcome::VerifyFailed {
            cmd: "make test-fast".into(),
            exit: 3,
            tail: "boom".into(),
        };
        let rep = pg.relay_gate_outcome(g, &failed, t0()).await.unwrap();
        assert_eq!(
            rep,
            RelayGateReport { task_id: t, state: RelayTaskState::Rework, asked: None, crew_id: c1 }
        );
        let (state, round, _) = state_round_completed(&pg, t).await;
        assert_eq!((state.as_str(), round), ("rework", 2));
        assert_eq!(task_state(&pg, g).await, "done");
        let (lane, _, props, body) = action_about(&pg, t, "reviewed").await;
        assert_eq!(lane, None);
        let finding = &props["findings"][0];
        assert_eq!(finding["class"], "build_failure");
        let text = finding["text"].as_str().unwrap();
        assert!(text.contains("make test-fast") && text.contains('3'), "{text}");
        assert!(body.unwrap().contains("boom"));
    }

    #[tokio::test]
    async fn gate_error_blocks_the_gate_task_and_asks_the_person() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let (t, g) = (v7(0xeb), v7(0xec));
        fx_gate(&pg, c1, a2, t, g).await;
        let error = GateOutcome::Error("git not installed".into());
        let rep = pg.relay_gate_outcome(g, &error, t0()).await.unwrap();
        assert_eq!((rep.task_id, rep.state, rep.crew_id), (t, RelayTaskState::Approved, c1));
        assert!(rep.asked.is_some(), "the ask is reported");
        assert_eq!(task_state(&pg, t).await, "approved");
        let (state, from): (String, Option<String>) = sqlx_core::query_as::query_as(
            "select state::text, blocked_from_state::text from relay.tasks where id = $1",
        )
        .bind(g)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!((state.as_str(), from.as_deref()), ("blocked", Some("ready")));
        let (lane, _, props, body) = action_about(&pg, g, "asked").await;
        assert_eq!(lane, None);
        assert_eq!(props["asked_of"], "person");
        let ids: Vec<&str> = props["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec![GATE_RETRY_OPTION, GATE_SKIP_OPTION]);
        assert_eq!(props["blocks"], json!([g.to_string()]));
        assert!(body.unwrap().contains("git not installed"));
        // Blocked, it is neither handed over nor readable as a gate task.
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert!(rep.gate_tasks.is_empty());
        let err = pg.relay_gate_task(g).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
    }

    #[tokio::test]
    async fn answering_retry_reoffers_and_skip_gate_cancels_the_gate_task() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let (t, g) = (v7(0xed), v7(0xee));
        fx_gate(&pg, c1, a2, t, g).await;
        let error = GateOutcome::Error("git not installed".into());
        let person = RelayCaller::Person { surface: RelaySurface::Desktop };
        async fn decision(pg: &PgStore, gate: Uuid) -> Uuid {
            sqlx_core::query_scalar::query_scalar(
                "select id from relay.actions where kind = 'asked' and task_id = $1
                 order by created_at desc, id desc limit 1",
            )
            .bind(gate)
            .fetch_one(pg.pool())
            .await
            .unwrap()
        }
        // retry: the gate task is ready again and handed over on the next pass.
        pg.relay_gate_outcome(g, &error, t0()).await.unwrap();
        let answer =
            RelayAnswerInput { option: Some(GATE_RETRY_OPTION.into()), values: None, note: None };
        pg.relay_answer_decision(u1(), person.clone(), decision(&pg, g).await, answer)
            .await
            .unwrap();
        assert_eq!(task_state(&pg, g).await, "ready");
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!(rep.gate_tasks, vec![g]);
        // skip_gate: the gate task is cancelled; the task stays approved for
        // a manual merge.
        pg.relay_gate_outcome(g, &error, t0()).await.unwrap();
        let answer =
            RelayAnswerInput { option: Some(GATE_SKIP_OPTION.into()), values: None, note: None };
        pg.relay_answer_decision(u1(), person, decision(&pg, g).await, answer).await.unwrap();
        assert_eq!(task_state(&pg, g).await, "cancelled");
        assert_eq!(task_state(&pg, t).await, "approved");
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert!(rep.gate_tasks.is_empty());
    }

    // ── #589: the gate outcome holds the crew row first ──

    /// A gate outcome racing a close waits on the crew row instead of
    /// writing its merged row between the close's action delete and its
    /// task delete (the `actions_task_fk` 500). Once the close lets go,
    /// the outcome lands, and the real close archives it with the task.
    #[tokio::test]
    async fn gate_outcome_racing_a_close_waits_and_lands_for_the_archive() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let (t, g) = (v7(0xf5), v7(0xf6));
        fx_gate(&pg, c1, a2, t, g).await;
        let close = close_holding_crew(&pg, c1).await;
        let store = pg.clone();
        let merged = GateOutcome::Merged { sha: "abc123".into() };
        let write = tokio::spawn(async move { store.relay_gate_outcome(g, &merged, t0()).await });
        assert!(some_session_waits_on_a_lock(&pg).await, "the outcome never waited on the close");
        drop(close);
        write.await.unwrap().unwrap();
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
