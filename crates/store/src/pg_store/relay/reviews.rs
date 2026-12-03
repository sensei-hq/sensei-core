use super::*;

impl PgStore {
    /// A review turn (the lane holding the review claim only): approved →
    /// approved, or changes_requested → rework with the round incremented,
    /// plus the `reviewed` action replying to the latest report — one
    /// transaction. The verdict ends the claim either way.
    pub async fn relay_submit_review(
        &self,
        user_id: Uuid,
        caller_lane: Uuid,
        task_id: Uuid,
        input: RelayReviewInput,
    ) -> Result<RelayReviewOutput, RelayError> {
        let caller: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
            "select id from relay.lanes where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(caller_lane)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        if caller.is_none() {
            return Err(RelayError::NotFound("lane not found".into()));
        }
        check_summary(&input.summary, "summary")?;
        for finding in &input.findings {
            // F04: finding texts are guarded too — kinds only.
            guard_markdown(&finding.text).map_err(|kinds| {
                RelayError::Validation(format!(
                    "a finding looks like a secret ({})",
                    kinds.join(", ")
                ))
            })?;
            let known: Option<String> = sqlx_core::query_scalar::query_scalar(
                "select code from relay.finding_classes where code = $1",
            )
            .bind(finding.class.as_str())
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?;
            if known.is_none() {
                return Err(RelayError::Validation(format!(
                    "unknown finding class {}",
                    finding.class
                )));
            }
        }
        let telemetry = input
            .telemetry
            .as_object()
            .ok_or_else(|| RelayError::Validation("telemetry must be an object".into()))?;
        for key in ["verdict", "findings", "probes"] {
            if telemetry.get(key).is_some_and(|v| !v.is_null()) {
                return Err(RelayError::Validation(format!(
                    "telemetry key `{key}` collides with the review field"
                )));
            }
        }
        let mut props = serde_json::Map::new();
        props.insert("verdict".into(), serde_json::Value::String(word(input.verdict)));
        let findings: Vec<serde_json::Value> = input
            .findings
            .iter()
            .map(|f| {
                let mut finding = serde_json::Map::from_iter([
                    ("severity".to_owned(), serde_json::Value::String(word(f.severity))),
                    ("class".to_owned(), serde_json::Value::String(f.class.clone())),
                    ("text".to_owned(), serde_json::Value::String(f.text.clone())),
                ]);
                if let Some(file) = &f.file {
                    finding.insert("file".into(), serde_json::Value::String(file.clone()));
                }
                if let Some(line) = f.line {
                    finding.insert("line".into(), serde_json::Value::from(line));
                }
                serde_json::Value::Object(finding)
            })
            .collect();
        props.insert("findings".into(), serde_json::Value::Array(findings));
        if let Some(probes) = input.probes {
            props.insert("probes".into(), serde_json::Value::from(probes));
        }
        for (k, v) in telemetry {
            props.insert(k.clone(), v.clone());
        }
        let props = serde_json::Value::Object(props);
        validate_props(RelayActionKind::Reviewed, &props)
            .map_err(|e| RelayError::Validation(e.message))?;
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        Self::relay_hold_lane_crew(&mut tx, user_id, caller_lane).await?;
        let task: Option<(Uuid, String, i32, String, Option<Uuid>)> =
            sqlx_core::query_as::query_as(
                "select crew_id, state::text, round, phase::text, review_claimed_by
                 from relay.tasks where user_id = $1 and id = $2 for update",
            )
            .bind(user_id)
            .bind(task_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
        let Some((crew_id, state, round, phase, claimed_by)) = task else {
            return Err(RelayError::NotFound("task not found".into()));
        };
        if claimed_by != Some(caller_lane) {
            return Err(RelayError::Forbidden(
                "only the lane holding the review claim reviews".into(),
            ));
        }
        let cur = parse_state(&state)?;
        if cur != RelayTaskState::InReview {
            return Err(RelayError::Conflict(format!("cannot review a {} task", word(cur))));
        }
        // Task 0 (queue cutover): an approval must carry a plan that unpacks.
        // Parsed and validated before any write, so a refusal leaves the
        // review and its claim untouched for a `changes_requested` instead.
        let plan = if input.verdict == ReviewVerdict::Approved
            && parse_phase(&phase)? == RelayTaskPhase::Planning
        {
            let report_md: Option<Option<String>> = sqlx_core::query_scalar::query_scalar(
                "select report_md from relay.actions
                 where user_id = $1 and task_id = $2 and kind = 'reported'
                   and (props->>'partial') is distinct from 'true'
                 order by created_at desc, id desc limit 1",
            )
            .bind(user_id)
            .bind(task_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
            let Some(Some(report_md)) = report_md else {
                return Err(RelayError::PlanInvalid("the plan report carries no report_md".into()));
            };
            let spec = parse_plan(&report_md).map_err(|e| RelayError::PlanInvalid(e.message()))?;
            validate_plan(&spec).map_err(|e| RelayError::PlanInvalid(e.message()))?;
            Some(spec)
        } else {
            None
        };
        let (event, new_round) = match input.verdict {
            ReviewVerdict::Approved => (TaskEvent::ReviewApproved, round),
            ReviewVerdict::ChangesRequested => (TaskEvent::ReviewChangesRequested, round + 1),
        };
        let next = transition(cur, event)
            .map_err(|_| RelayError::Conflict("task cannot leave review".into()))?;
        sqlx_core::query::query(
            "update relay.tasks set state = $1::relay.task_state, round = $2,
                    review_claimed_by = null, review_claimed_at = null,
                    state_changed_at = current_timestamp
             where user_id = $3 and id = $4",
        )
        .bind(word(next))
        .bind(new_round)
        .bind(user_id)
        .bind(task_id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        let reply_to: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
            "select id from relay.actions
             where user_id = $1 and task_id = $2 and kind = 'reported'
             order by created_at desc, id desc limit 1",
        )
        .bind(user_id)
        .bind(task_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        sqlx_core::query::query(
            "insert into relay.actions
               (user_id, id, crew_id, task_id, lane_id, kind, round, phase,
                body_md, props, reply_to)
             values ($1, $2, $3, $4, $5, 'reviewed'::relay.action_kind, $6,
                     $7::relay.task_phase, $8, $9, $10)",
        )
        .bind(user_id)
        .bind(new_id())
        .bind(crew_id)
        .bind(task_id)
        .bind(caller_lane)
        .bind(new_round)
        .bind(phase)
        .bind(input.summary.as_str())
        .bind(props)
        .bind(reply_to)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        // An approved plan unpacks here, in the same transaction: Task 0
        // ends done and the run turns active.
        let mut run_activated = None;
        let next = match plan {
            Some(spec) => {
                let run_id: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
                    "select run_id from relay.tasks where user_id = $1 and id = $2",
                )
                .bind(user_id)
                .bind(task_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(db_err)?;
                let Some(run_id) = run_id else {
                    return Err(RelayError::Internal("a planning task has no run".into()));
                };
                let now: DateTime<Utc> =
                    sqlx_core::query_scalar::query_scalar("select current_timestamp")
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(db_err)?;
                Self::relay_unpack_plan(
                    &mut tx,
                    RelayUnpackInput { user_id, run_id, task0_id: task_id, spec: &spec, now },
                )
                .await?;
                run_activated = Some(run_id);
                RelayTaskState::Done
            }
            // Nothing to merge (the latest full report names no branch — a
            // mockup, an analysis): approval ends the task at once. With a
            // branch it stays approved for the merge.
            None if next == RelayTaskState::Approved => {
                let branch: Option<Option<String>> = sqlx_core::query_scalar::query_scalar(
                    "select props->>'branch' from relay.actions
                     where user_id = $1 and task_id = $2 and kind = 'reported'
                       and (props->>'partial') is distinct from 'true'
                     order by created_at desc, id desc limit 1",
                )
                .bind(user_id)
                .bind(task_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_err)?;
                match branch {
                    Some(Some(branch)) => {
                        // A gated run merges it by the broker (2.8); else
                        // the person merges by hand.
                        Self::relay_mint_gate_task(&mut tx, user_id, task_id, &branch).await?;
                        RelayTaskState::Approved
                    }
                    _ => {
                        let done = transition(RelayTaskState::Approved, TaskEvent::Merged)
                            .map_err(|_| RelayError::Conflict("task cannot end".into()))?;
                        sqlx_core::query::query(
                            "update relay.tasks set state = $1::relay.task_state,
                                    completed_at = current_timestamp,
                                    state_changed_at = current_timestamp
                             where user_id = $2 and id = $3",
                        )
                        .bind(word(done))
                        .bind(user_id)
                        .bind(task_id)
                        .execute(&mut *tx)
                        .await
                        .map_err(db_err)?;
                        done
                    }
                }
            }
            None => next,
        };
        tx.commit().await.map_err(db_err)?;
        Ok(RelayReviewOutput { state: next, round: new_round, run_activated })
    }

    /// Mint the broker gate task beside an approved task whose report names
    /// `branch` (2.8): only in a run whose config names `base_checkout` and
    /// `base_branch` and does not set `auto_merge: false`. No deps — the
    /// precondition (approval) is met at the mint; `deterministic.task_id`
    /// names the task. Returns the gate task's id, or none when the task
    /// is the person's to merge by hand.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    async fn relay_mint_gate_task(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        user_id: Uuid,
        task_id: Uuid,
        branch: &str,
    ) -> Result<Option<Uuid>, RelayError> {
        let task: Option<(Uuid, Option<Uuid>, String, String, Option<Uuid>, String)> =
            sqlx_core::query_as::query_as(
                "select crew_id, run_id, title, repo_key, workspace_id, phase::text
                 from relay.tasks where user_id = $1 and id = $2",
            )
            .bind(user_id)
            .bind(task_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db_err)?;
        let Some((crew_id, Some(run_id), title, repo_key, workspace_id, phase)) = task else {
            return Ok(None);
        };
        let config: Option<serde_json::Value> = sqlx_core::query_scalar::query_scalar(
            "select config from relay.runs where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(run_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_err)?;
        let Some(config) = config else {
            return Err(RelayError::Internal("a task's run is missing".into()));
        };
        if config.get("auto_merge").and_then(|v| v.as_bool()) == Some(false) {
            return Ok(None);
        }
        let text = |key: &str| {
            config.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty())
        };
        let (Some(base_checkout), Some(base_branch)) = (text("base_checkout"), text("base_branch"))
        else {
            return Ok(None);
        };
        let spec = GateSpec {
            action: "gate".into(),
            task_id,
            branch: branch.to_owned(),
            base_checkout: std::path::PathBuf::from(base_checkout),
            base_branch: base_branch.to_owned(),
            verify_cmd: text("verify_cmd").map(str::to_owned),
            timeout_seconds: None,
        };
        let deterministic = serde_json::to_value(&spec)
            .map_err(|e| RelayError::Internal(format!("gate spec: {e}")))?;
        let gate_id = new_id();
        sqlx_core::query::query(
            "insert into relay.tasks
               (user_id, id, crew_id, run_id, repo_key, workspace_id, title, phase, state,
                round, executor, deterministic, state_changed_at)
             values ($1, $2, $3, $4, $5, $6, $7, $8::relay.task_phase, 'ready'::relay.task_state,
                     1, 'broker'::relay.task_executor, $9, current_timestamp)",
        )
        .bind(user_id)
        .bind(gate_id)
        .bind(crew_id)
        .bind(run_id)
        .bind(repo_key.as_str())
        .bind(workspace_id)
        .bind(format!("gate: {title}"))
        .bind(phase.as_str())
        .bind(deterministic)
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        Ok(Some(gate_id))
    }

    /// Claim a floating review (queue cutover): the caller takes the review
    /// of a task sitting `in_review` with no claimant. The caller must be a
    /// live, unpaused lane of the task's crew and not the author; one claim
    /// per lane at a time (the review-claim unique). Writes the claim and a
    /// `review_claimed` action replying to the latest report — one
    /// transaction — and returns what the reviewer needs to start. A lane
    /// re-claiming its own claim is a no-op, not a conflict.
    pub async fn relay_claim_review(
        &self,
        user_id: Uuid,
        caller_lane: Uuid,
        task_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<RelayClaimedReview, RelayError> {
        let crew_id = self.relay_require_claimable_lane(user_id, caller_lane, now).await?;
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        Self::relay_require_crew_open(&mut tx, user_id, crew_id).await?;
        let claimed = Self::relay_claim_review_in_tx(
            &mut tx,
            RelayClaimInput { user_id, crew_id, lane_id: caller_lane, task_id, now },
        )
        .await?;
        tx.commit().await.map_err(db_err)?;
        Ok(claimed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pg_store::relay::test_support::{
        ActionFx, count, fx_action, fx_floating_review, fx_lane, fx_lease, fx_task, fx_two_crews,
        report_input, review_input, secret_summary, t0, task_state, u1, v7,
        write_racing_a_task_move,
    };
    use serde_json::json;

    // ── claim_review (queue cutover) ──

    #[tokio::test]
    async fn claim_review_takes_a_floating_review_and_hands_the_report() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x8f);
        fx_task(&pg, u1(), t, c1, Some(a2), "in_review", "tests", 1).await;
        let rep = fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t),
                lane: Some(a2),
                kind: "reported",
                body: Some("Wired it."),
                report_md: Some("# Report"),
                props: json!({"branch": "lane/x", "files": [{"path": "a.ts", "added": 1, "removed": 0, "outside_owned": false}], "commits": [], "gates": []}),
                round: Some(1),
                phase: Some("tests"),
                ..Default::default()
            },
        )
        .await;
        let out = pg.relay_claim_review(u1(), a1, t, t0()).await.unwrap();
        assert_eq!((out.task_id, out.round, out.phase), (t, 1, RelayTaskPhase::Tests));
        assert_eq!(out.author_lane_code, "L2");
        assert_eq!(out.summary, "Wired it.");
        assert_eq!(out.report_md.as_deref(), Some("# Report"));
        assert_eq!(out.branch.as_deref(), Some("lane/x"));
        assert_eq!(out.files[0]["path"], "a.ts");
        let (claimed_by, claimed_at): (Option<Uuid>, Option<DateTime<Utc>>) =
            sqlx_core::query_as::query_as(
                "select review_claimed_by, review_claimed_at from relay.tasks where id = $1",
            )
            .bind(t)
            .fetch_one(pg.pool())
            .await
            .unwrap();
        assert_eq!((claimed_by, claimed_at), (Some(a1), Some(t0())));
        // The claim is a history row replying to the report.
        let (lane, reply_to): (Option<Uuid>, Option<Uuid>) = sqlx_core::query_as::query_as(
            "select lane_id, reply_to from relay.actions where kind = 'review_claimed'",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!((lane, reply_to), (Some(a1), Some(rep)));
        // Re-claiming your own claim is a no-op, not a conflict.
        pg.relay_claim_review(u1(), a1, t, t0()).await.unwrap();
        assert_eq!(count(&pg, "actions").await, 2);
    }

    #[tokio::test]
    async fn claim_review_refuses_author_taken_busy_dead_and_wrong_state() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let a3 = v7(0x19);
        fx_lane(&pg, u1(), a3, c1, "L3", "contributor", "tok-a3").await;
        fx_lease(&pg, u1(), c1, a3, "granted", Some(t0() + chrono::Duration::seconds(300))).await;
        let t = v7(0x90);
        fx_task(&pg, u1(), t, c1, Some(a2), "in_review", "tests", 1).await;
        // The report that put it in review (a claim hands it to the reviewer).
        fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t),
                lane: Some(a2),
                kind: "reported",
                body: Some("Done."),
                round: Some(1),
                phase: Some("tests"),
                ..Default::default()
            },
        )
        .await;
        // The author never reviews its own task.
        let err = pg.relay_claim_review(u1(), a2, t, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Validation(_)), "{err:?}");
        // Taken by A1: A3 finds it claimed.
        pg.relay_claim_review(u1(), a1, t, t0()).await.unwrap();
        let err = pg.relay_claim_review(u1(), a3, t, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        // A1 already holds a review: a second one is refused (the index).
        let t2 = v7(0x91);
        fx_task(&pg, u1(), t2, c1, Some(a3), "in_review", "tests", 1).await;
        let err = pg.relay_claim_review(u1(), a1, t2, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        // A lapsed lease cannot claim.
        sqlx_core::query::query("update relay.leases set expires_at = $1 where lane_id = $2")
            .bind(t0() - chrono::Duration::seconds(1))
            .bind(a3)
            .execute(pg.pool())
            .await
            .unwrap();
        let err = pg.relay_claim_review(u1(), a3, t, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        // Not in review.
        let t3 = v7(0x92);
        fx_task(&pg, u1(), t3, c1, Some(a2), "working", "tests", 1).await;
        let err = pg.relay_claim_review(u1(), a1, t3, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        // A stranger lane.
        let err = pg.relay_claim_review(u1(), v7(0x99), t, t0()).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
        // One claim row was written in all of that (beside the report).
        assert_eq!(count(&pg, "actions").await, 2);
    }

    #[tokio::test]
    async fn review_finding_text_with_a_secret_is_refused() {
        // F04: finding texts are guarded too.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xe4);
        fx_floating_review(&pg, c1, a2, t).await;
        pg.relay_claim_review(u1(), a1, t, t0()).await.unwrap();
        let mut input = review_input();
        input.verdict = ReviewVerdict::ChangesRequested;
        input.findings = vec![RelayFindingInput {
            severity: RelayFindingSeverity::High,
            class: "secret_leak".into(),
            text: format!("the diff carries {}", secret_summary()),
            file: None,
            line: None,
        }];
        let err = pg.relay_submit_review(u1(), a1, t, input).await.unwrap_err();
        assert!(matches!(err, RelayError::Validation(_)), "{err:?}");
        assert_eq!(task_state(&pg, t).await, "in_review");
    }

    #[tokio::test]
    async fn approving_a_task_with_nothing_to_merge_ends_it_done() {
        // A report that names no branch has nothing for a gate to merge
        // (a mockup, an analysis): approval ends the task done at once. A
        // report with a branch stays approved for the merge.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let plain = v7(0xe5);
        fx_task(&pg, u1(), plain, c1, Some(a2), "working", "mockup", 1).await;
        let mut report = report_input();
        report.phase = RelayTaskPhase::Mockup;
        pg.relay_report_task(u1(), a2, plain, report).await.unwrap();
        pg.relay_claim_review(u1(), a1, plain, t0()).await.unwrap();
        let out = pg.relay_submit_review(u1(), a1, plain, review_input()).await.unwrap();
        assert_eq!(out.state, RelayTaskState::Done);
        let completed: Option<DateTime<Utc>> = sqlx_core::query_scalar::query_scalar(
            "select completed_at from relay.tasks where id = $1",
        )
        .bind(plain)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert!(completed.is_some());
        let branched = v7(0xe6);
        fx_task(&pg, u1(), branched, c1, Some(a2), "working", "tests", 1).await;
        let mut report = report_input();
        report.branch = Some("lane/x".into());
        report.commits = vec!["abc".into()];
        pg.relay_report_task(u1(), a2, branched, report).await.unwrap();
        pg.relay_claim_review(u1(), a1, branched, t0()).await.unwrap();
        let out = pg.relay_submit_review(u1(), a1, branched, review_input()).await.unwrap();
        assert_eq!(out.state, RelayTaskState::Approved);
    }

    #[tokio::test]
    async fn review_approved_holds_for_merge() {
        // A report naming a branch has something to merge: approval holds.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x8b);
        fx_task(&pg, u1(), t, c1, Some(a2), "in_review", "tests", 1).await;
        sqlx_core::query::query("update relay.tasks set review_claimed_by = $1 where id = $2")
            .bind(a1)
            .bind(t)
            .execute(pg.pool())
            .await
            .unwrap();
        let rep = fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t),
                lane: Some(a2),
                kind: "reported",
                round: Some(1),
                props: json!({"branch": "lane/x"}),
                ..Default::default()
            },
        )
        .await;
        let out = pg.relay_submit_review(u1(), a1, t, review_input()).await.unwrap();
        assert_eq!((out.state, out.round), (RelayTaskState::Approved, 1));
        // The review replies to the latest report; approval stamps no completion.
        let (reply_to, verdict): (Option<Uuid>, String) = sqlx_core::query_as::query_as(
            "select reply_to, props->>'verdict' from relay.actions where kind = 'reviewed'",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(reply_to, Some(rep));
        assert_eq!(verdict, "approved");
        let completed: Option<DateTime<Utc>> = sqlx_core::query_scalar::query_scalar(
            "select completed_at from relay.tasks where id = $1",
        )
        .bind(t)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(completed, None);
    }

    #[tokio::test]
    async fn review_changes_requested_reworks_bumps_round() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x8c);
        fx_task(&pg, u1(), t, c1, Some(a2), "in_review", "tests", 1).await;
        sqlx_core::query::query("update relay.tasks set review_claimed_by = $1 where id = $2")
            .bind(a1)
            .bind(t)
            .execute(pg.pool())
            .await
            .unwrap();
        let mut input = review_input();
        input.verdict = ReviewVerdict::ChangesRequested;
        input.findings = vec![RelayFindingInput {
            severity: RelayFindingSeverity::High,
            class: "silent_drop".into(),
            text: "Dropped the error.".into(),
            file: Some("a.ts".into()),
            line: Some(3),
        }];
        let out = pg.relay_submit_review(u1(), a1, t, input).await.unwrap();
        assert_eq!((out.state, out.round), (RelayTaskState::Rework, 2));
        let findings: serde_json::Value = sqlx_core::query_scalar::query_scalar(
            "select props->'findings' from relay.actions where kind = 'reviewed'",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(findings[0]["class"], "silent_drop");
    }

    #[tokio::test]
    async fn review_requires_the_claim() {
        // Queue cutover: the lane holding the review claim reviews; the
        // author and a lane that never claimed are refused, however live.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let a3 = v7(0x18);
        fx_lane(&pg, u1(), a3, c1, "L3", "contributor", "tok-a3").await;
        fx_lease(&pg, u1(), c1, a3, "granted", Some(t0() + chrono::Duration::seconds(300))).await;
        let t = v7(0x8e);
        fx_task(&pg, u1(), t, c1, Some(a2), "in_review", "tests", 1).await;
        fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t),
                lane: Some(a2),
                kind: "reported",
                round: Some(1),
                props: json!({"branch": "lane/x"}),
                ..Default::default()
            },
        )
        .await;
        sqlx_core::query::query(
            "update relay.tasks set review_claimed_by = $1, review_claimed_at = $2 where id = $3",
        )
        .bind(a1)
        .bind(t0())
        .bind(t)
        .execute(pg.pool())
        .await
        .unwrap();
        for caller in [a2, a3] {
            let err = pg.relay_submit_review(u1(), caller, t, review_input()).await.unwrap_err();
            assert!(matches!(err, RelayError::Forbidden(_)), "{err:?}");
        }
        let out = pg.relay_submit_review(u1(), a1, t, review_input()).await.unwrap();
        assert_eq!(out.state, RelayTaskState::Approved);
        // The verdict ends the claim.
        let claimed_by: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
            "select review_claimed_by from relay.tasks where id = $1",
        )
        .bind(t)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(claimed_by, None);
    }

    #[tokio::test]
    async fn review_refuses_strangers_bad_states_unknown_classes() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0x8d);
        fx_task(&pg, u1(), t, c1, Some(a2), "in_review", "tests", 1).await;
        sqlx_core::query::query("update relay.tasks set review_claimed_by = $1 where id = $2")
            .bind(a1)
            .bind(t)
            .execute(pg.pool())
            .await
            .unwrap();
        // Not the claimant — not even the author.
        for caller in [a2, v7(0x99)] {
            let err = pg.relay_submit_review(u1(), caller, t, review_input()).await.unwrap_err();
            assert!(matches!(err, RelayError::Forbidden(_) | RelayError::NotFound(_)), "{err:?}");
        }
        // Unknown finding class (the seed is the vocabulary).
        let mut input = review_input();
        input.verdict = ReviewVerdict::ChangesRequested;
        input.findings = vec![RelayFindingInput {
            severity: RelayFindingSeverity::Low,
            class: "nope-not-a-class".into(),
            text: "x".into(),
            file: None,
            line: None,
        }];
        let err = pg.relay_submit_review(u1(), a1, t, input).await.unwrap_err();
        assert!(matches!(err, RelayError::Validation(_)), "{err:?}");
        // Not under review.
        sqlx_core::query::query("update relay.tasks set state = 'working' where id = $1")
            .bind(t)
            .execute(pg.pool())
            .await
            .unwrap();
        let err = pg.relay_submit_review(u1(), a1, t, review_input()).await.unwrap_err();
        assert!(matches!(err, RelayError::Conflict(_)), "{err:?}");
        assert_eq!(count(&pg, "actions").await, 0);
    }

    /// A review racing a cancel is refused (`409`); the task stays
    /// cancelled, not approved.
    #[tokio::test]
    async fn review_racing_a_cancel_is_refused() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xdd);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        pg.relay_report_task(u1(), a2, t, report_input()).await.unwrap();
        pg.relay_claim_review(u1(), a1, t, t0()).await.unwrap();
        let out = write_racing_a_task_move(
            &pg,
            t,
            "cancelled",
            pg.relay_submit_review(u1(), a1, t, review_input()),
        )
        .await;
        assert!(matches!(&out, Err(RelayError::Conflict(_))), "{:?}", out.map(|o| o.state));
        assert_eq!(task_state(&pg, t).await, "cancelled");
    }
}
