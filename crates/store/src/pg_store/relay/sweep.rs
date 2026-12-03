use super::*;

impl PgStore {
    /// One sweeper pass at a fed `now`, one transaction, in order: expire
    /// lapsed lane leases and suspend their lanes' work (the worker task →
    /// interrupted with its checkpoint; a floating review is not the lane's
    /// to lose); suspend limit-paused lanes' work; end limit pauses at
    /// their resume time (F03); re-offer tasks past the grace (measured
    /// from the `interrupted` action) back to the pool; release review
    /// claims whose reviewer lapsed past `REVIEW_CLAIM_GRACE_SECS` or
    /// unregistered; evict dead lanes' `tasks/wait` holds (F06); nudge
    /// everyone about reviews floating past `NUDGE_AFTER_SECS` (F07);
    /// expire and cascade resource leases; hand the oldest ready broker
    /// task with its deps done to the gate; complete sprint runs.
    pub async fn relay_sweep_leases(
        &self,
        now: DateTime<Utc>,
    ) -> Result<RelaySweepReport, RelayError> {
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        // The sweep acts at the fed `now`: its writes are stamped then, so
        // the pass is a pure function of (database, now) — a task it
        // interrupts is never due for re-offer in the same pass.
        //
        // Lock order matches the closes (#398): the crew rows first, then
        // lanes and leases. A close holds its crew `for update` while it
        // releases dead lanes; a sweep that took their leases first and
        // then waited on a lane row close holds would deadlock. `key
        // share` waits only for a close — heartbeats and the open-crew
        // gate pass. A closed crew cannot close again, so open ones do.
        sqlx_core::query_scalar::query_scalar::<_, Uuid>(
            "select id from relay.crews where status <> 'closed' order by id for key share",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        // Then the lanes this pass writes or expires, before their leases:
        // heartbeat (lane `for share`, then its lease) and unregister (the
        // lane, then its lease) take the same order. Expiring a lease first
        // and then ending the lane's limit pause would hold the lease they
        // wait on while waiting on the lane they hold (40P01).
        sqlx_core::query_scalar::query_scalar::<_, Uuid>(
            "select l.id from relay.lanes l
             where (l.limit_paused_at is not null and l.limit_resumes_at is not null
                    and l.limit_resumes_at <= $1)
                or exists (
                    select 1 from relay.leases s
                    where s.lane_id = l.id and s.kind = 'lane'
                      and s.state = 'granted' and s.expires_at <= $1)
             order by l.id for no key update",
        )
        .bind(now)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let expired: Vec<(Uuid, Uuid, Uuid)> = sqlx_core::query_as::query_as(
            "update relay.leases set state = 'expired'::relay.lease_state
             where kind = 'lane' and state = 'granted' and expires_at <= $1
             returning user_id, crew_id, lane_id",
        )
        .bind(now)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let expired_leases = expired.len() as u64;
        let expired_lanes =
            expired.iter().map(|(_, crew_id, lane_id)| (*crew_id, *lane_id)).collect();
        let mut task_changes = Vec::new();
        let mut interrupted_tasks = 0u64;
        for (user_id, crew_id, lane_id) in &expired {
            // `for update`: a task a racing writer moved on drops out.
            let tasks: Vec<(Uuid, String, i32, String)> = sqlx_core::query_as::query_as(
                "select id, state::text, round, phase::text from relay.tasks
                 where user_id = $1 and lane_id = $2
                   and state in ('assigned', 'working', 'rework', 'blocked')
                 order by id for update",
            )
            .bind(user_id)
            .bind(lane_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_err)?;
            for (task_id, state, round, phase) in tasks {
                let next = transition(parse_state(&state)?, TaskEvent::LeaseLost)
                    .map_err(|_| RelayError::Conflict("task cannot be suspended".into()))?;
                // Block memory clears with the suspend: only a blocked task
                // remembers where it was (the tasks_blocked_memory check;
                // cancel/unregister precedent) — without it the write
                // violates the check and rolls back the whole pass.
                sqlx_core::query::query(
                    "update relay.tasks set state = $1::relay.task_state,
                            blocked_from_state = null,
                            state_changed_at = $2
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
                       (user_id, id, crew_id, task_id, lane_id, kind, round, phase,
                        props, created_at)
                     values ($1, $2, $3, $4, $5, 'interrupted'::relay.action_kind, $6,
                             $7::relay.task_phase, '{}', $8)",
                )
                .bind(user_id)
                .bind(new_id())
                .bind(crew_id)
                .bind(task_id)
                .bind(lane_id)
                .bind(round)
                .bind(phase)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                interrupted_tasks += 1;
                task_changes.push((task_id, RelaySweptTask::Interrupted));
            }
        }
        // Limit-paused lanes keep their leases but cannot work: suspend
        // their active set for re-offer elsewhere WITHOUT expiring them —
        // the lane is paused, not dead, and never lands in expired_leases.
        // Same writes as the expiry branch (fed `now`, block memory
        // cleared), distinct event; already-suspended lanes no-op.
        let paused: Vec<(Uuid, Uuid, Uuid)> = sqlx_core::query_as::query_as(
            "select l.user_id, l.crew_id, l.id from relay.lanes l
             where l.limit_paused_at is not null
               and exists (
                 select 1 from relay.leases s
                 where s.lane_id = l.id and s.kind = 'lane'
                   and s.state = 'granted' and s.expires_at > $1)",
        )
        .bind(now)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        for (user_id, crew_id, lane_id) in &paused {
            // `for update`: a task a racing writer moved on drops out.
            let tasks: Vec<(Uuid, String, i32, String)> = sqlx_core::query_as::query_as(
                "select id, state::text, round, phase::text from relay.tasks
                 where user_id = $1 and lane_id = $2
                   and state in ('assigned', 'working', 'rework', 'blocked')
                 order by id for update",
            )
            .bind(user_id)
            .bind(lane_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_err)?;
            for (task_id, state, round, phase) in tasks {
                let next = transition(parse_state(&state)?, TaskEvent::LimitPaused)
                    .map_err(|_| RelayError::Conflict("task cannot be suspended".into()))?;
                sqlx_core::query::query(
                    "update relay.tasks set state = $1::relay.task_state,
                            blocked_from_state = null,
                            state_changed_at = $2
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
                       (user_id, id, crew_id, task_id, lane_id, kind, round, phase,
                        props, created_at)
                     values ($1, $2, $3, $4, $5, 'interrupted'::relay.action_kind, $6,
                             $7::relay.task_phase, '{}', $8)",
                )
                .bind(user_id)
                .bind(new_id())
                .bind(crew_id)
                .bind(task_id)
                .bind(lane_id)
                .bind(round)
                .bind(phase)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                interrupted_tasks += 1;
                task_changes.push((task_id, RelaySweptTask::Interrupted));
            }
        }
        // F03: a limit pause ends at its resume time here, never on a beat;
        // an unknown resume ends only by limit_resume.
        let resumed_lanes: Vec<(Uuid, Uuid)> = sqlx_core::query_as::query_as(&format!(
            "update relay.lanes set {LIMIT_PAUSE_CLEAR}
             where limit_paused_at is not null and limit_resumes_at is not null
               and limit_resumes_at <= $1
             returning crew_id, id"
        ))
        .bind(now)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        // Re-offer tasks past the grace, measured from the latest
        // `interrupted` action. Tasks without one are left alone (the grace
        // has nothing to measure from), and so are a closed crew's: no lane
        // can claim there (#398), so its task stays `interrupted`.
        let cutoff = now - Duration::seconds(REOFFER_GRACE_SECS as i64);
        let due: Vec<(Uuid, Uuid, Uuid, Option<Uuid>, i32, String)> =
            sqlx_core::query_as::query_as(
                "select t.user_id, t.crew_id, t.id, t.lane_id, t.round, t.phase::text
                 from relay.tasks t
                 join relay.crews c on c.user_id = t.user_id and c.id = t.crew_id
                 where t.state = 'interrupted' and c.status <> 'closed'
                   and (select max(a.created_at) from relay.actions a
                        where a.user_id = t.user_id and a.task_id = t.id
                          and a.kind = 'interrupted') <= $1
                 order by t.id for update of t",
            )
            .bind(cutoff)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_err)?;
        let mut reoffered_tasks = 0u64;
        for (user_id, crew_id, task_id, lane_id, round, phase) in due {
            let next = transition(RelayTaskState::Interrupted, TaskEvent::Reoffered)
                .map_err(|_| RelayError::Conflict("task cannot be re-offered".into()))?;
            sqlx_core::query::query(
                "update relay.tasks set state = $1::relay.task_state, lane_id = null,
                        state_changed_at = $2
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
                   (user_id, id, crew_id, task_id, lane_id, kind, round, phase,
                    props, created_at)
                 values ($1, $2, $3, $4, $5, 'reoffered'::relay.action_kind, $6,
                         $7::relay.task_phase, '{}', $8)",
            )
            .bind(user_id)
            .bind(new_id())
            .bind(crew_id)
            .bind(task_id)
            .bind(lane_id)
            .bind(round)
            .bind(phase)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
            reoffered_tasks += 1;
            task_changes.push((task_id, RelaySweptTask::Reoffered));
        }
        // Review claims whose reviewer is gone — lease lapsed past the
        // grace (a beat may still regrant inside it) or lane unregistered:
        // the report floats again, the lapsed reviewer named on the row.
        let claim_cutoff = now - Duration::seconds(REVIEW_CLAIM_GRACE_SECS as i64);
        let abandoned: Vec<(Uuid, Uuid, Uuid, Uuid, i32, String)> = sqlx_core::query_as::query_as(
            "update relay.tasks t set review_claimed_by = null, review_claimed_at = null
             from relay.lanes l
             where t.state = 'in_review' and t.review_claimed_by is not null
               and l.user_id = t.user_id and l.id = t.review_claimed_by
               and (l.unregistered_at is not null
                    or not exists (
                      select 1 from relay.leases s
                      where s.lane_id = l.id and s.kind = 'lane' and s.expires_at > $1))
             returning t.user_id, t.crew_id, t.id, l.id, t.round, t.phase::text",
        )
        .bind(claim_cutoff)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let released_reviews = abandoned.len() as u64;
        for (user_id, crew_id, task_id, reviewer, round, phase) in abandoned {
            sqlx_core::query::query(
                "insert into relay.actions
                   (user_id, id, crew_id, task_id, lane_id, kind, round, phase, props, created_at)
                 values ($1, $2, $3, $4, $5, 'released'::relay.action_kind, $6,
                         $7::relay.task_phase, $8, $9)",
            )
            .bind(user_id)
            .bind(new_id())
            .bind(crew_id)
            .bind(task_id)
            .bind(reviewer)
            .bind(round)
            .bind(phase.as_str())
            .bind(serde_json::json!({"kind": word(ReleaseKind::Review), "reason": "lease lapsed"}))
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
            task_changes.push((task_id, RelaySweptTask::ReviewReleased));
        }
        // F06: a tasks/wait hold belongs to a live lane — unregistered or
        // lapsed, its row goes (the hold itself ends on its own timeout).
        let evicted_waiters = sqlx_core::query::query(
            "delete from relay.lane_waiters w
             using relay.lanes l
             where l.user_id = w.user_id and l.id = w.lane_id
               and (l.unregistered_at is not null
                    or not exists (
                      select 1 from relay.leases s
                      where s.lane_id = l.id and s.kind = 'lane' and s.expires_at > $1))",
        )
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?
        .rows_affected();
        // F07: a review floating past the window gets one nudge to everyone
        // in its crew per window — the newest nudge about it dates the next.
        // A closed crew has nobody left to claim it (#398): no nudge.
        let nudge_cutoff = now - Duration::seconds(NUDGE_AFTER_SECS as i64);
        let stale: Vec<(Uuid, Uuid, Uuid, String, DateTime<Utc>)> = sqlx_core::query_as::query_as(
            "select t.user_id, t.crew_id, t.id, t.title, t.state_changed_at
             from relay.tasks t
             join relay.crews c on c.user_id = t.user_id and c.id = t.crew_id
             where t.state = 'in_review' and t.review_claimed_by is null
               and c.status <> 'closed'
               and t.state_changed_at <= $1
               and not exists (
                 select 1 from relay.actions a
                 where a.user_id = t.user_id and a.task_id = t.id and a.kind = 'message'
                   and a.props->>'nudge' = 'true' and a.props->>'task_id' = t.id::text
                   and a.created_at > $1)
             order by t.state_changed_at, t.id",
        )
        .bind(nudge_cutoff)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let nudged = stale.len() as u64;
        for (user_id, crew_id, task_id, title, since) in stale {
            let waiting_min = (now - since).num_minutes();
            let props = serde_json::json!({
                "to": {"kind": "everyone"},
                "surface": word(RelaySurface::Lane),
                "nudge": true,
                "reason": "review_floating",
                "waiting_min": waiting_min,
                "task_id": task_id.to_string(),
            });
            // The daemon's own props: a shape error here is a bug, not input.
            validate_props(RelayActionKind::Message, &props)
                .map_err(|e| RelayError::Internal(format!("nudge props: {}", e.message)))?;
            let body = format!(
                "Review of \"{title}\" has been waiting {waiting_min} min; nobody has claimed it."
            );
            sqlx_core::query::query(
                "insert into relay.actions
                   (user_id, id, crew_id, task_id, lane_id, kind, body_md, props, created_at)
                 values ($1, $2, $3, $4, null, 'message'::relay.action_kind, $5, $6, $7)",
            )
            .bind(user_id)
            .bind(new_id())
            .bind(crew_id)
            .bind(task_id)
            .bind(body.as_str())
            .bind(props)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
        }
        // Item 3: expire stale resource grants (the same `<=` comparison
        // as lane leases), then release grants held by lanes with no live
        // lease (the lane-death cascade, Q7 — a release, not an expiry).
        let freed_expired: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "update relay.leases set state = 'expired'::relay.lease_state
             where kind = 'resource' and state = 'granted' and expires_at <= $1
             returning resource",
        )
        .bind(now)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let expired_resource_leases = freed_expired.len() as u64;
        let freed_dead: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "update relay.leases r set state = 'released'::relay.lease_state, released_at = $1
             where r.kind = 'resource' and r.state = 'granted'
               and not exists (
                 select 1 from relay.leases l
                 where l.lane_id = r.lane_id and l.kind = 'lane'
                   and l.state = 'granted' and l.expires_at > $1)
             returning resource",
        )
        .bind(now)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        // Every freed slot auto-grants its first waiter (floors
        // re-checked); an expiry and a cascade never free the same slot
        // (a grant is either stale or live).
        let mut granted_from_queue = 0u64;
        for resource in freed_expired.iter().chain(freed_dead.iter()) {
            if grant_next_waiter(&mut tx, resource, now).await?.is_some() {
                granted_from_queue += 1;
            }
        }
        // The broker's own queue: the oldest ready broker task whose deps
        // are all done goes to the gate (2.8) after the commit, one per
        // pass. Selection moves nothing — a daemon lost mid-gate leaves no
        // stuck task, the next pass selects it again.
        let gate_tasks: Vec<Uuid> = sqlx_core::query_scalar::query_scalar(
            "select t.id from relay.tasks t
             where t.executor = 'broker' and t.state = 'ready'
               and not exists (
                 select 1 from relay.tasks_all d
                 where d.user_id = t.user_id and d.id = any (t.deps) and d.state <> 'done')
             order by t.state_changed_at, t.id
             for update of t skip locked
             limit 1",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        // Sprint runs complete themselves once every task is done.
        let completed_runs = Self::relay_complete_runs(&mut tx, now).await?;
        // Ended work leaves the live schema for the archive (#393): every
        // completed or cancelled run still live (not only this pass's —
        // backfill for runs that ended before this deployed), every closed
        // crew still live, and archive rows past 30 days go. All ride this
        // transaction.
        let archived_runs = Self::relay_archive_ended_runs(&mut tx, now).await?;
        let archived_crews = Self::relay_archive_closed_crews(&mut tx, now).await?;
        let (_purged_rows, deleted_runs) = Self::relay_purge_archive(&mut tx, now, 1000).await?;
        tx.commit().await.map_err(db_err)?;
        Ok(RelaySweepReport {
            expired_leases,
            interrupted_tasks,
            reoffered_tasks,
            expired_resource_leases,
            granted_from_queue,
            expired_lanes,
            resumed_lanes,
            released_reviews,
            evicted_waiters,
            nudged,
            task_changes,
            completed_runs,
            archived_runs,
            deleted_runs,
            archived_crews: archived_crews.len() as u64,
            gate_tasks,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pg_store::relay::test_support::{
        ActionFx, archived_task_state, close_commits, close_holding_crew, fx_action,
        fx_floating_review, fx_live_lane, fx_task, fx_two_crews, kind_count, lane_is_paused,
        lane_tx, some_session_waits_on_a_lock, t0, task_state, u1, v7, write_racing_a_task_move,
    };

    /// Pause `lane` an hour before t0 with the given resume time.
    async fn lane_pause(pg: &PgStore, lane: Uuid, resumes_at: Option<DateTime<Utc>>) {
        pg.relay_report_limit_pause(
            lane,
            RelayLimitPauseInput { scope: RelayLimitScope::Daily, resumes_at, note: None },
            t0() - chrono::Duration::seconds(3600),
        )
        .await
        .unwrap();
    }

    // ── sweep_leases ──

    #[tokio::test]
    async fn sweep_expires_lapsed_lease_interrupts_task() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        sqlx_core::query::query("update relay.leases set expires_at = $1 where lane_id = $2")
            .bind(t0() - chrono::Duration::seconds(1))
            .bind(a2)
            .execute(pg.pool())
            .await
            .unwrap();
        let t = v7(0xb1);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!((rep.expired_leases, rep.interrupted_tasks, rep.reoffered_tasks), (1, 1, 0));
        assert_eq!(task_state(&pg, t).await, "interrupted");
        let kinds: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "select kind::text from relay.actions where task_id = $1",
        )
        .bind(t)
        .fetch_all(pg.pool())
        .await
        .unwrap();
        assert_eq!(kinds, vec!["interrupted".to_string()]);
    }

    // ── Follow-up: sweep clears block memory (unregister-follow-up finding) ──

    #[tokio::test]
    async fn sweep_blocked_task_holder_clears_block_memory() {
        // The sweep suspends expired-lease holders via LeaseLost; a BLOCKED
        // holder must land interrupted with its block memory cleared —
        // without the clear the suspend write violates
        // tasks_blocked_memory and rolls back the WHOLE pass (one
        // transaction: expiry, re-offers, reviewer re-picks — a liveness
        // wedge, not a single 500).
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        sqlx_core::query::query("update relay.leases set expires_at = $1 where lane_id = $2")
            .bind(t0() - chrono::Duration::seconds(1))
            .bind(a2)
            .execute(pg.pool())
            .await
            .unwrap();
        let t = v7(0xb9);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        sqlx_core::query::query(
            "update relay.tasks set state = 'blocked', blocked_from_state = 'working'
             where id = $1",
        )
        .bind(t)
        .execute(pg.pool())
        .await
        .unwrap();
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!((rep.expired_leases, rep.interrupted_tasks, rep.reoffered_tasks), (1, 1, 0));
        assert_eq!(task_state(&pg, t).await, "interrupted");
        let memory: Option<String> = sqlx_core::query_scalar::query_scalar(
            "select blocked_from_state::text from relay.tasks where id = $1",
        )
        .bind(t)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(memory, None);
    }

    #[tokio::test]
    async fn sweep_reoffers_after_grace_not_before() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        // Interrupted long ago (grace run out) vs just now — plus the
        // boundary: 899 s (one inside the 900 s grace) stays (N2).
        for (n, ago_secs) in [(0xb2, 901), (0xb3, 100), (0xb7, 899)] {
            let t = v7(n);
            fx_task(&pg, u1(), t, c1, Some(a2), "interrupted", "tests", 1).await;
            let a = fx_action(
                &pg,
                u1(),
                c1,
                ActionFx { task: Some(t), kind: "interrupted", ..Default::default() },
            )
            .await;
            sqlx_core::query::query("update relay.actions set created_at = $1 where id = $2")
                .bind(t0() - chrono::Duration::seconds(ago_secs))
                .bind(a)
                .execute(pg.pool())
                .await
                .unwrap();
        }
        // A2's lease is live: only the grace decides.
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!(rep.reoffered_tasks, 1);
        let (old_state, old_lane): (String, Option<Uuid>) = sqlx_core::query_as::query_as(
            "select state::text, lane_id from relay.tasks where id = $1",
        )
        .bind(v7(0xb2))
        .fetch_one(pg.pool())
        .await
        .unwrap();
        // Queue cutover: the pool is `ready` (a laneless `assigned` no
        // longer exists).
        assert_eq!(old_state, "ready");
        assert_eq!(old_lane, None, "back to the pool, off the lane");
        assert_eq!(task_state(&pg, v7(0xb3)).await, "interrupted");
        assert_eq!(task_state(&pg, v7(0xb7)).await, "interrupted");
    }

    #[tokio::test]
    async fn sweep_leaves_a_floating_review_alone_when_the_author_lapses() {
        // Queue cutover: a report floats on the review queue and no longer
        // holds its author's lane, so the author's lease lapsing interrupts
        // nothing — the review stays claimable, the report intact.
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        sqlx_core::query::query("update relay.leases set expires_at = $1 where lane_id = $2")
            .bind(t0() - chrono::Duration::seconds(1))
            .bind(a2)
            .execute(pg.pool())
            .await
            .unwrap();
        let t = v7(0xba);
        fx_task(&pg, u1(), t, c1, Some(a2), "in_review", "tests", 1).await;
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!((rep.expired_leases, rep.interrupted_tasks), (1, 0));
        assert_eq!(task_state(&pg, t).await, "in_review");
    }

    #[tokio::test]
    async fn sweep_leaves_live_lanes_alone() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xb6);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!((rep.expired_leases, rep.interrupted_tasks, rep.reoffered_tasks), (0, 0, 0));
        assert_eq!(task_state(&pg, t).await, "working");
    }

    // ── queue cutover (2.7): the sweeper's queue duties ──

    #[tokio::test]
    async fn sweep_ends_a_pause_at_resumes_at_not_before() {
        // F03: a limit pause ends at its resume time by the sweeper (a beat
        // never ends one); an unknown resume waits for limit_resume.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let a3 = v7(0x1c);
        fx_live_lane(&pg, c1, a3, "L3").await;
        lane_pause(&pg, a1, Some(t0())).await;
        lane_pause(&pg, a2, Some(t0() + chrono::Duration::seconds(1))).await;
        lane_pause(&pg, a3, None).await;
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!(rep.resumed_lanes, vec![(c1, a1)]);
        assert!(!lane_is_paused(&pg, a1).await);
        assert!(lane_is_paused(&pg, a2).await, "not yet due");
        assert!(lane_is_paused(&pg, a3).await, "unknown resume: only limit_resume ends it");
        let cleared: (Option<String>, Option<DateTime<Utc>>, Option<String>) =
            sqlx_core::query_as::query_as(
                "select limit_scope::text, limit_resumes_at, limit_note from relay.lanes
                 where id = $1",
            )
            .bind(a1)
            .fetch_one(pg.pool())
            .await
            .unwrap();
        assert_eq!(cleared, (None, None, None), "the pause leaves no trace");
        // A second pass announces nothing again.
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert!(rep.resumed_lanes.is_empty());
    }

    #[tokio::test]
    async fn sweep_releases_an_abandoned_review_claim_after_the_grace() {
        // A claim whose reviewer's lease lapsed REVIEW_CLAIM_GRACE_SECS ago,
        // or whose reviewer unregistered, floats again with a `released
        // {kind: review}` row on the reviewer's lane; a lapse inside the
        // grace keeps the claim (a beat may still regrant).
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let (a3, a4, a5) = (v7(0x1c), v7(0x1d), v7(0x1e));
        for (lane, code) in [(a3, "L3"), (a4, "L4"), (a5, "L5")] {
            fx_live_lane(&pg, c1, lane, code).await;
        }
        let (lapsed, inside, left) = (v7(0xf1), v7(0xf2), v7(0xf3));
        // Authors A2/A3/A4; reviewers A1 (lapsed 61 s), A5 (lapsed 59 s), A3
        // (unregistered, lease live).
        for (task, author, reviewer) in [(lapsed, a2, a1), (inside, a3, a5), (left, a4, a3)] {
            fx_floating_review(&pg, c1, author, task).await;
            sqlx_core::query::query(
                "update relay.tasks set review_claimed_by = $1, review_claimed_at = $2
                 where id = $3",
            )
            .bind(reviewer)
            .bind(t0() - chrono::Duration::seconds(120))
            .bind(task)
            .execute(pg.pool())
            .await
            .unwrap();
        }
        for (lane, ago) in [(a1, 61), (a5, 59)] {
            sqlx_core::query::query(
                "update relay.leases set expires_at = $1 where lane_id = $2 and kind = 'lane'",
            )
            .bind(t0() - chrono::Duration::seconds(ago))
            .bind(lane)
            .execute(pg.pool())
            .await
            .unwrap();
        }
        sqlx_core::query::query("update relay.lanes set unregistered_at = $1 where id = $2")
            .bind(t0() - chrono::Duration::seconds(1))
            .bind(a3)
            .execute(pg.pool())
            .await
            .unwrap();
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!(rep.released_reviews, 2);
        let mut released: Vec<Uuid> = rep
            .task_changes
            .iter()
            .filter(|(_, c)| *c == RelaySweptTask::ReviewReleased)
            .map(|(id, _)| *id)
            .collect();
        released.sort();
        assert_eq!(released, vec![lapsed, left]);
        for (task, expect) in [(lapsed, None), (inside, Some(a5)), (left, None)] {
            let (by, at): (Option<Uuid>, Option<DateTime<Utc>>) = sqlx_core::query_as::query_as(
                "select review_claimed_by, review_claimed_at from relay.tasks where id = $1",
            )
            .bind(task)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            assert_eq!(by, expect, "{task}");
            assert_eq!(at.is_some(), expect.is_some(), "{task}");
            assert_eq!(task_state(&pg, task).await, "in_review");
        }
        let rows: Vec<(Uuid, Option<Uuid>, serde_json::Value, DateTime<Utc>)> =
            sqlx_core::query_as::query_as(
                "select task_id, lane_id, props, created_at from relay.actions
                 where kind = 'released' order by task_id",
            )
            .fetch_all(pg.pool())
            .await
            .unwrap();
        let mut expect = vec![(lapsed, a1), (left, a3)];
        expect.sort();
        assert_eq!(rows.len(), 2);
        for ((task, lane, props, at), (want_task, want_lane)) in rows.iter().zip(expect) {
            assert_eq!(*task, want_task);
            assert_eq!(*lane, Some(want_lane), "the lapsed reviewer is named");
            assert_eq!(props["kind"], "review");
            assert_eq!(props["reason"], "lease lapsed");
            assert_eq!(*at, t0(), "stamped at the fed now");
        }
        // The pass is idempotent.
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!(rep.released_reviews, 0);
    }

    #[tokio::test]
    async fn sweep_evicts_waiters_of_dead_lanes() {
        // F06: a tasks/wait hold whose lane lease lapsed or whose lane
        // unregistered is dropped; live holds stay.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let a3 = v7(0x1c);
        fx_live_lane(&pg, c1, a3, "L3").await;
        for lane in [a1, a2, a3] {
            sqlx_core::query::query(
                "insert into relay.lane_waiters (user_id, lane_id, crew_id) values ($1, $2, $3)",
            )
            .bind(u1())
            .bind(lane)
            .bind(c1)
            .execute(pg.pool())
            .await
            .unwrap();
        }
        sqlx_core::query::query(
            "update relay.leases set expires_at = $1 where lane_id = $2 and kind = 'lane'",
        )
        .bind(t0() - chrono::Duration::seconds(1))
        .bind(a2)
        .execute(pg.pool())
        .await
        .unwrap();
        sqlx_core::query::query("update relay.lanes set unregistered_at = $1 where id = $2")
            .bind(t0() - chrono::Duration::seconds(1))
            .bind(a3)
            .execute(pg.pool())
            .await
            .unwrap();
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!(rep.evicted_waiters, 2);
        let left: Vec<Uuid> =
            sqlx_core::query_scalar::query_scalar("select lane_id from relay.lane_waiters")
                .fetch_all(pg.pool())
                .await
                .unwrap();
        assert_eq!(left, vec![a1]);
    }

    #[tokio::test]
    // Wide rows are inherent to the read: one round trip, destructured at
    // the use site.
    #[allow(clippy::type_complexity)]
    async fn sweep_nudges_everyone_about_a_floating_review_once_per_window() {
        // F07: a review floating past NUDGE_AFTER_SECS gets one message to
        // everyone in its crew per window; a claimed or young review none.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let (old, young, claimed) = (v7(0xf4), v7(0xf5), v7(0xf6));
        for task in [old, young, claimed] {
            fx_floating_review(&pg, c1, a2, task).await;
        }
        sqlx_core::query::query("update relay.tasks set state_changed_at = $1 where id = any ($2)")
            .bind(t0() - chrono::Duration::seconds(901))
            .bind(vec![old, claimed])
            .execute(pg.pool())
            .await
            .unwrap();
        sqlx_core::query::query("update relay.tasks set state_changed_at = $1 where id = $2")
            .bind(t0() - chrono::Duration::seconds(100))
            .bind(young)
            .execute(pg.pool())
            .await
            .unwrap();
        sqlx_core::query::query(
            "update relay.tasks set review_claimed_by = $1, review_claimed_at = $2 where id = $3",
        )
        .bind(a1)
        .bind(t0())
        .bind(claimed)
        .execute(pg.pool())
        .await
        .unwrap();
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!(rep.nudged, 1);
        let rows: Vec<(Option<Uuid>, Option<Uuid>, Uuid, serde_json::Value, Option<String>)> =
            sqlx_core::query_as::query_as(
                "select task_id, lane_id, crew_id, props, body_md from relay.actions
                 where kind = 'message'",
            )
            .fetch_all(pg.pool())
            .await
            .unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        let (task, lane, crew, props, body) = &rows[0];
        assert_eq!(*task, Some(old));
        assert_eq!(*lane, None, "the daemon speaks: no lane");
        assert_eq!(*crew, c1);
        assert_eq!(props["to"]["kind"], "everyone");
        assert_eq!(props["surface"], "lane");
        assert_eq!(props["nudge"], true);
        assert_eq!(props["reason"], "review_floating");
        assert_eq!(props["waiting_min"], 15);
        assert_eq!(props["task_id"], old.to_string());
        let body = body.as_deref().unwrap();
        assert!(body.contains("15 min"), "{body}");
        // Everyone in the crew reads it.
        let env = pg.relay_envelope(u1(), a1).await.unwrap();
        assert!(env.messages.iter().any(|m| m.task_id.as_deref() == Some(&old.to_string())));
        // Inside the window: no second nudge. Past it: one more — with the
        // young review re-floated by a fresh report and A1's lease kept
        // live, so neither becomes stale or abandoned by then.
        let rep = pg.relay_sweep_leases(t0() + chrono::Duration::seconds(60)).await.unwrap();
        assert_eq!(rep.nudged, 0);
        sqlx_core::query::query("update relay.tasks set state_changed_at = $1 where id = $2")
            .bind(t0() + chrono::Duration::seconds(500))
            .bind(young)
            .execute(pg.pool())
            .await
            .unwrap();
        sqlx_core::query::query(
            "update relay.leases set expires_at = $1 where lane_id = $2 and kind = 'lane'",
        )
        .bind(t0() + chrono::Duration::seconds(2000))
        .bind(a1)
        .execute(pg.pool())
        .await
        .unwrap();
        let rep = pg.relay_sweep_leases(t0() + chrono::Duration::seconds(901)).await.unwrap();
        assert_eq!(rep.nudged, 1);
        let n: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.actions where kind = 'message' and task_id = $1",
        )
        .bind(old)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(n, 2);
    }

    #[tokio::test]
    async fn sweep_reports_a_ready_broker_task_whose_deps_are_done_one_per_pass() {
        // The broker's own queue: a ready broker task whose deps are all
        // done is handed to the gate (2.8), oldest first, one per pass; a
        // task with an open dep and an agent task never are. The pass
        // itself moves nothing.
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let (done_dep, open_dep, g1, g2, gated, agent) =
            (v7(0xf7), v7(0xf8), v7(0xf9), v7(0xfa), v7(0xfb), v7(0xfc));
        fx_task(&pg, u1(), done_dep, c1, Some(a2), "done", "tests", 1).await;
        fx_task(&pg, u1(), open_dep, c1, None, "ready", "tests", 1).await;
        fx_task(&pg, u1(), agent, c1, None, "ready", "tests", 1).await;
        for (task, deps, ago) in
            [(g1, vec![done_dep], 200), (g2, vec![], 100), (gated, vec![open_dep], 300)]
        {
            fx_task(&pg, u1(), task, c1, None, "ready", "tests", 1).await;
            sqlx_core::query::query(
                "update relay.tasks set executor = 'broker', deterministic = '{\"action\": \"gate\"}',
                        deps = $1, state_changed_at = $2
                 where id = $3",
            )
            .bind(deps)
            .bind(t0() - chrono::Duration::seconds(ago))
            .bind(task)
            .execute(pg.pool())
            .await
            .unwrap();
        }
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!(rep.gate_tasks, vec![g1], "oldest ready broker task with its deps done");
        assert_eq!(task_state(&pg, g1).await, "ready", "selection moves nothing");
        // The gate ends g1 (2.8); the next pass hands over g2, then nothing.
        sqlx_core::query::query("update relay.tasks set state = 'done' where id = $1")
            .bind(g1)
            .execute(pg.pool())
            .await
            .unwrap();
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!(rep.gate_tasks, vec![g2]);
        sqlx_core::query::query("update relay.tasks set state = 'done' where id = $1")
            .bind(g2)
            .execute(pg.pool())
            .await
            .unwrap();
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert!(rep.gate_tasks.is_empty(), "{:?}", rep.gate_tasks);
    }

    /// PR #502 review: a task a close interrupted stays `interrupted` —
    /// the sweep never re-offers it past the grace into the closed crew,
    /// where no lane can claim it (`crew is closed`).
    #[tokio::test]
    async fn sweep_never_reoffers_a_closed_crews_task() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xfb);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let out = pg.relay_close_crew(u1(), a1, c1).await.unwrap();
        assert_eq!(out.released, vec![(a2, Some(t))]);
        // The grace has run out on close's `interrupted` action (in the
        // archive now — close moves the crew, #393).
        sqlx_core::query::query(
            "update relay_archive.actions set created_at = $1
             where task_id = $2 and kind = 'interrupted'",
        )
        .bind(t0() - chrono::Duration::seconds(REOFFER_GRACE_SECS as i64 + 1))
        .bind(t)
        .execute(pg.pool())
        .await
        .unwrap();
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!(rep.reoffered_tasks, 0, "{:?}", rep.task_changes);
        assert_eq!(archived_task_state(&pg, t).await, "interrupted");
        let reoffers: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.actions where task_id = $1 and kind = 'reoffered'",
        )
        .bind(t)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(reoffers, 0);
    }

    /// Same class: a review left floating in a closed crew has nobody to
    /// claim it, so the sweep never nudges the crew about it.
    #[tokio::test]
    async fn sweep_never_nudges_a_closed_crew() {
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xfc);
        fx_floating_review(&pg, c1, a2, t).await;
        pg.relay_close_crew(u1(), a1, c1).await.unwrap();
        sqlx_core::query::query("update relay.tasks set state_changed_at = $1 where id = $2")
            .bind(t0() - chrono::Duration::seconds(NUDGE_AFTER_SECS as i64 + 1))
            .bind(t)
            .execute(pg.pool())
            .await
            .unwrap();
        let rep = pg.relay_sweep_leases(t0()).await.unwrap();
        assert_eq!(rep.nudged, 0);
        let nudges: i64 = sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.actions where crew_id = $1 and kind = 'message'",
        )
        .bind(c1)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(nudges, 0);
    }

    /// The sweeper and a close both act on a dead lane: the sweeper
    /// expires its lease and ends its limit pause, close releases its
    /// lease. Both take the crew row first, so the sweep waits behind the
    /// close instead of holding the lease close needs while it waits on
    /// the lane close holds (a 40P01 deadlock that fails one of them).
    #[tokio::test]
    async fn sweep_racing_a_close_waits_for_the_crew() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        // A2 hit its quota, then died: its pause is due to end.
        sqlx_core::query::query(
            "update relay.lanes set limit_paused_at = $1, limit_scope = 'daily',
                    limit_resumes_at = $2
             where id = $3",
        )
        .bind(t0())
        .bind(t0() + chrono::Duration::seconds(60))
        .bind(a2)
        .execute(pg.pool())
        .await
        .unwrap();
        // Close's first steps: the crew row, then the dead lane, held.
        let mut close = close_holding_crew(&pg, c1).await;
        sqlx_core::query_scalar::query_scalar::<_, Uuid>(
            "select id from relay.lanes
             where crew_id = $1 and unregistered_at is null and id <> $2
             order by id for update",
        )
        .bind(c1)
        .bind(v7(0x11))
        .fetch_all(&mut *close)
        .await
        .unwrap();
        let store = pg.clone();
        let sweep = tokio::spawn(async move {
            store.relay_sweep_leases(t0() + chrono::Duration::seconds(3600)).await
        });
        assert!(some_session_waits_on_a_lock(&pg).await, "the sweep never waited on the close");
        // Close's next step: release the dead lane (its lease included).
        let released = PgStore::relay_unregister_tx(&mut close, u1(), c1, a2).await;
        assert!(released.is_ok(), "close deadlocked with the sweep: {released:?}");
        close_commits(close, c1).await;
        let swept = sweep.await.unwrap();
        assert!(swept.is_ok(), "the sweep deadlocked with the close: {:?}", swept.err());
    }

    /// Lane A2 hit its quota (pause due to end) and its lease lapsed; the
    /// sweep will expire the lease and end the pause.
    async fn fx_due_pause_and_lapsed_lease(pg: &PgStore, lane: Uuid) {
        sqlx_core::query::query(
            "update relay.lanes set limit_paused_at = $1, limit_scope = 'daily',
                    limit_resumes_at = $2
             where id = $3",
        )
        .bind(t0())
        .bind(t0() + chrono::Duration::seconds(60))
        .bind(lane)
        .execute(pg.pool())
        .await
        .unwrap();
    }

    /// A heartbeat holds its lane `for share` before it renews the lease.
    /// The sweep takes lanes before leases too, so it waits behind the
    /// heartbeat instead of holding the lease the heartbeat renews while
    /// it waits on the lane (a 40P01 deadlock that fails one of them).
    #[tokio::test]
    async fn sweep_racing_a_heartbeat_takes_the_lane_before_the_lease() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        fx_due_pause_and_lapsed_lease(&pg, a2).await;
        let sweep_at = t0() + chrono::Duration::seconds(3600);
        // The heartbeat's first steps: the crew row, then the lane, held.
        let mut hb = lane_tx(&pg).await;
        sqlx_core::query::query("update relay.crews set heartbeat_at = $1 where id = $2")
            .bind(sweep_at)
            .bind(c1)
            .execute(&mut *hb)
            .await
            .unwrap();
        sqlx_core::query::query("select unregistered_at from relay.lanes where id = $1 for share")
            .bind(a2)
            .execute(&mut *hb)
            .await
            .unwrap();
        let store = pg.clone();
        let sweep = tokio::spawn(async move { store.relay_sweep_leases(sweep_at).await });
        assert!(some_session_waits_on_a_lock(&pg).await, "the sweep never waited on the heartbeat");
        // The heartbeat's next step: renew the lane lease.
        let renewed = sqlx_core::query::query(
            "update relay.leases set expires_at = $1 where id = (
               select id from relay.leases
               where lane_id = $2 and kind = 'lane' and state = 'granted'
               order by granted_at desc nulls last, id desc limit 1)",
        )
        .bind(sweep_at + chrono::Duration::seconds(300))
        .bind(a2)
        .execute(&mut *hb)
        .await;
        assert!(renewed.is_ok(), "the heartbeat deadlocked with the sweep: {renewed:?}");
        hb.commit().await.unwrap();
        let swept = sweep.await.unwrap();
        assert!(swept.is_ok(), "the sweep deadlocked with the heartbeat: {:?}", swept.err());
    }

    /// A lane's own unregister takes its lane row, then its lease. The
    /// sweep takes the lane first too, so the two serialize instead of
    /// deadlocking over a lapsed lease whose pause is due to end.
    #[tokio::test]
    async fn sweep_racing_an_unregister_takes_the_lane_before_the_lease() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        fx_due_pause_and_lapsed_lease(&pg, a2).await;
        // The unregister's first step: the lane row, held.
        let mut leave = lane_tx(&pg).await;
        sqlx_core::query::query(
            "update relay.lanes set unregistered_at = current_timestamp where id = $1",
        )
        .bind(a2)
        .execute(&mut *leave)
        .await
        .unwrap();
        let store = pg.clone();
        let sweep = tokio::spawn(async move {
            store.relay_sweep_leases(t0() + chrono::Duration::seconds(3600)).await
        });
        assert!(
            some_session_waits_on_a_lock(&pg).await,
            "the sweep never waited on the unregister"
        );
        // The unregister's next steps: release its lease, interrupt its task.
        let left = PgStore::relay_unregister_tx(&mut leave, u1(), c1, a2).await;
        assert!(left.is_ok(), "the unregister deadlocked with the sweep: {left:?}");
        leave.commit().await.unwrap();
        let swept = sweep.await.unwrap();
        assert!(swept.is_ok(), "the sweep deadlocked with the unregister: {:?}", swept.err());
    }

    /// The sweep expiring a lapsed lane racing a cancel leaves the task
    /// cancelled.
    #[tokio::test]
    async fn sweep_expiry_racing_a_cancel_leaves_the_task_cancelled() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xd9);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let out = write_racing_a_task_move(
            &pg,
            t,
            "cancelled",
            pg.relay_sweep_leases(t0() + chrono::Duration::seconds(3600)),
        )
        .await;
        assert!(out.is_ok(), "{:?}", out.err());
        assert_eq!(task_state(&pg, t).await, "cancelled");
        assert_eq!(kind_count(&pg, t, "interrupted").await, 0);
    }

    /// The sweep suspending a limit-paused lane's work racing a cancel
    /// leaves the task cancelled.
    #[tokio::test]
    async fn sweep_pause_racing_a_cancel_leaves_the_task_cancelled() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        sqlx_core::query::query(
            "update relay.lanes set limit_paused_at = $1, limit_scope = 'daily',
                    limit_resumes_at = $2
             where id = $3",
        )
        .bind(t0())
        .bind(t0() + chrono::Duration::days(1))
        .bind(a2)
        .execute(pg.pool())
        .await
        .unwrap();
        let t = v7(0xda);
        fx_task(&pg, u1(), t, c1, Some(a2), "working", "tests", 1).await;
        let out = write_racing_a_task_move(
            &pg,
            t,
            "cancelled",
            pg.relay_sweep_leases(t0() + chrono::Duration::seconds(100)),
        )
        .await;
        assert!(out.is_ok(), "{:?}", out.err());
        assert_eq!(task_state(&pg, t).await, "cancelled");
        assert_eq!(kind_count(&pg, t, "interrupted").await, 0);
    }

    /// The sweep re-offering an interrupted task racing a cancel leaves
    /// the task cancelled: a cancelled run's task never returns to the
    /// pool.
    #[tokio::test]
    async fn sweep_reoffer_racing_a_cancel_leaves_the_task_cancelled() {
        let pg = PgStore::test_store().await;
        let (c1, _, _, a2, _, _) = fx_two_crews(&pg).await;
        let t = v7(0xdb);
        fx_task(&pg, u1(), t, c1, Some(a2), "interrupted", "tests", 1).await;
        fx_action(
            &pg,
            u1(),
            c1,
            ActionFx {
                task: Some(t),
                lane: Some(a2),
                kind: "interrupted",
                round: Some(1),
                phase: Some("tests"),
                ..Default::default()
            },
        )
        .await;
        let out = write_racing_a_task_move(
            &pg,
            t,
            "cancelled",
            pg.relay_sweep_leases(Utc::now() + chrono::Duration::days(1)),
        )
        .await;
        assert!(out.is_ok(), "{:?}", out.err());
        assert_eq!(task_state(&pg, t).await, "cancelled");
        assert_eq!(kind_count(&pg, t, "reoffered").await, 0);
    }
}
