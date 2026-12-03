use super::*;

/// A live resource row for the idempotent re-request path (Q3): id,
/// state, props, and the stamp pair.
type LiveResourceRow =
    (Uuid, String, serde_json::Value, Option<DateTime<Utc>>, Option<DateTime<Utc>>);

/// The grant-time numbers a row persists (`None` each on a queued row —
/// unjudged, Q9 — or when the reading was unknown, Q6).
fn numbers_from_props(props: &serde_json::Value) -> (Option<u64>, Option<u64>) {
    (
        props.get("disk_free_gb").and_then(serde_json::Value::as_u64),
        props.get("swap_free_gb").and_then(serde_json::Value::as_u64),
    )
}

/// A queued row's props: the persisted override only (no numbers — the
/// floors gate the grant, never the queue).
fn queued_resource_props(floors: Option<RelayFloors>) -> serde_json::Value {
    let mut props = serde_json::Map::new();
    if let Some(f) = floors {
        props.insert("floors".into(), json!({"disk_gb": f.disk_gb, "swap_gb": f.swap_gb}));
    }
    serde_json::Value::Object(props)
}

/// A waiter's 1-based position among the slot's queued rows, FIFO by
/// broker-minted id (Q1).
async fn queue_position(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    resource: &str,
    id: Uuid,
) -> Result<u64, RelayError> {
    let rank: i64 = sqlx_core::query_scalar::query_scalar(
        "select count(*) + 1 from relay.leases
         where kind = 'resource' and resource = $1 and state = 'queued' and id < $2",
    )
    .bind(resource)
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(db_err)?;
    Ok(rank as u64)
}

impl PgStore {
    /// Request a resource lease (item 3, Q1–Q3/Q5/Q6): the lane's live
    /// row comes back as-is (Q3), else a free slot grants when the floors
    /// pass and refuses below them, and a held slot queues (floors gate
    /// the grant, never the queue — the re-check runs at auto-grant).
    pub async fn relay_request_resource(
        &self,
        user_id: Uuid,
        caller_lane: Uuid,
        input: RelayResourceRequest,
        now: DateTime<Utc>,
    ) -> Result<RelayResourceGrant, RelayError> {
        let resource = input.resource.trim();
        if resource.is_empty() {
            return Err(RelayError::Validation("resource names the slot".into()));
        }
        let lane: Option<(Uuid, Uuid, Option<DateTime<Utc>>)> = sqlx_core::query_as::query_as(
            "select user_id, crew_id, unregistered_at from relay.lanes where id = $1",
        )
        .bind(caller_lane)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some((_, crew_id, unregistered_at)) = lane else {
            return Err(RelayError::NotFound("lane not found".into()));
        };
        if unregistered_at.is_some() {
            return Err(RelayError::Gone("lane unregistered; reregister to resume".into()));
        }
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        // One broker per slot: concurrent requests for the same resource
        // serialize here, so the loser queues instead of racing the
        // one-grant-per-resource unique.
        sqlx_core::query::query("select pg_advisory_xact_lock(hashtext($1))")
            .bind(resource)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
        // The lane's live row comes back as-is (Q3); terminal rows do not
        // match, so a post-terminal re-request mints below.
        let mine: Option<LiveResourceRow> = sqlx_core::query_as::query_as(
            "select id, state::text, props, granted_at, expires_at from relay.leases
                 where user_id = $1 and lane_id = $2 and kind = 'resource' and resource = $3
                   and state in ('queued', 'granted')
                 order by id limit 1",
        )
        .bind(user_id)
        .bind(caller_lane)
        .bind(resource)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        let out = if let Some((id, state, props, granted_at, expires_at)) = mine {
            let floors = floors_from_props(&props).unwrap_or_else(ruled_floors);
            let (disk, swap) = numbers_from_props(&props);
            let position = if state == "granted" {
                None
            } else {
                Some(queue_position(&mut tx, resource, id).await?)
            };
            RelayResourceGrant {
                lease_id: id,
                state: if state == "granted" {
                    RelayLeaseState::Granted
                } else {
                    RelayLeaseState::Queued
                },
                resource: resource.to_string(),
                disk_free_gb: disk,
                swap_free_gb: swap,
                disk_floor_gb: floors.disk_gb,
                swap_floor_gb: floors.swap_gb,
                granted_at,
                expires_at,
                position,
            }
        } else {
            // The slot is machine-wide: any crew's grant blocks (Q1).
            let held: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
                "select id from relay.leases
                 where kind = 'resource' and resource = $1 and state = 'granted' limit 1",
            )
            .bind(resource)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
            if held.is_some() {
                let id = new_id();
                sqlx_core::query::query(
                    "insert into relay.leases
                       (user_id, id, crew_id, lane_id, kind, resource, state, props)
                     values ($1, $2, $3, $4, 'resource'::relay.lease_kind, $5,
                             'queued'::relay.lease_state, $6)",
                )
                .bind(user_id)
                .bind(id)
                .bind(crew_id)
                .bind(caller_lane)
                .bind(resource)
                .bind(queued_resource_props(input.floors))
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                let position = queue_position(&mut tx, resource, id).await?;
                let floors = input.floors.unwrap_or_else(ruled_floors);
                RelayResourceGrant {
                    lease_id: id,
                    state: RelayLeaseState::Queued,
                    resource: resource.to_string(),
                    disk_free_gb: None,
                    swap_free_gb: None,
                    disk_floor_gb: floors.disk_gb,
                    swap_floor_gb: floors.swap_gb,
                    granted_at: None,
                    expires_at: None,
                    position: Some(position),
                }
            } else {
                let disk = disk_free_gb();
                let swap = swap_free_gb();
                let floors = input.floors.unwrap_or_else(ruled_floors);
                let id = new_id();
                match decide_resource_grant(disk, swap, &floors) {
                    ResourceGrant::Granted => {
                        let expires = now + Duration::seconds(RESOURCE_LEASE_TTL_SECS as i64);
                        sqlx_core::query::query(
                            "insert into relay.leases
                               (user_id, id, crew_id, lane_id, kind, resource, state, props,
                                granted_at, expires_at)
                             values ($1, $2, $3, $4, 'resource'::relay.lease_kind, $5,
                                     'granted'::relay.lease_state, $6, $7, $8)",
                        )
                        .bind(user_id)
                        .bind(id)
                        .bind(crew_id)
                        .bind(caller_lane)
                        .bind(resource)
                        .bind(judged_resource_props(input.floors, disk, swap, None))
                        .bind(now)
                        .bind(expires)
                        .execute(&mut *tx)
                        .await
                        .map_err(db_err)?;
                        RelayResourceGrant {
                            lease_id: id,
                            state: RelayLeaseState::Granted,
                            resource: resource.to_string(),
                            disk_free_gb: disk,
                            swap_free_gb: swap,
                            disk_floor_gb: floors.disk_gb,
                            swap_floor_gb: floors.swap_gb,
                            granted_at: Some(now),
                            expires_at: Some(expires),
                            position: None,
                        }
                    }
                    ResourceGrant::Refused { reason } => {
                        sqlx_core::query::query(
                            "insert into relay.leases
                               (user_id, id, crew_id, lane_id, kind, resource, state, props)
                             values ($1, $2, $3, $4, 'resource'::relay.lease_kind, $5,
                                     'refused'::relay.lease_state, $6)",
                        )
                        .bind(user_id)
                        .bind(id)
                        .bind(crew_id)
                        .bind(caller_lane)
                        .bind(resource)
                        .bind(judged_resource_props(input.floors, disk, swap, Some(&reason)))
                        .execute(&mut *tx)
                        .await
                        .map_err(db_err)?;
                        RelayResourceGrant {
                            lease_id: id,
                            state: RelayLeaseState::Refused,
                            resource: resource.to_string(),
                            disk_free_gb: disk,
                            swap_free_gb: swap,
                            disk_floor_gb: floors.disk_gb,
                            swap_floor_gb: floors.swap_gb,
                            granted_at: None,
                            expires_at: None,
                            position: None,
                        }
                    }
                }
            }
        };
        tx.commit().await.map_err(db_err)?;
        Ok(out)
    }

    /// Release a held resource lease (item 3, Q7): the holder's release
    /// auto-grants the next queued request (floors re-checked). Only a
    /// granted row releases — a queued waiter holds no grant.
    pub async fn relay_release_resource(
        &self,
        _user_id: Uuid,
        caller_lane: Uuid,
        resource: &str,
        now: DateTime<Utc>,
    ) -> Result<RelayResourceRelease, RelayError> {
        // `_user_id` is auth-bound but unused: the grant is machine-wide,
        // so the lane alone identifies the holder.
        let resource = resource.trim();
        let mut tx = self.pool().begin().await.map_err(db_err)?;
        sqlx_core::query::query("select pg_advisory_xact_lock(hashtext($1))")
            .bind(resource)
            .execute(&mut *tx)
            .await
            .map_err(db_err)?;
        let live: Option<(Uuid, Uuid)> = sqlx_core::query_as::query_as(
            "select id, lane_id from relay.leases
             where kind = 'resource' and resource = $1 and state = 'granted' limit 1",
        )
        .bind(resource)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        let Some((id, holder)) = live else {
            return Err(RelayError::NotFound("no live grant for resource".into()));
        };
        if holder != caller_lane {
            return Err(RelayError::Forbidden("only the holder releases".into()));
        }
        sqlx_core::query::query(
            "update relay.leases set state = 'released'::relay.lease_state, released_at = $1
             where id = $2",
        )
        .bind(now)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        let granted_next = grant_next_waiter(&mut tx, resource, now).await?;
        tx.commit().await.map_err(db_err)?;
        Ok(RelayResourceRelease { lease_id: id, resource: resource.to_string(), granted_next })
    }

    /// #444 §10.3: the lane's live `shared-build` claim — `Granted` runs
    /// now, `Queued` waits for the release, anything else (or no row)
    /// refuses. A grant wins over a stale queue row for the same lane.
    pub async fn relay_resource_claim(
        &self,
        resource: &str,
        lane: Uuid,
    ) -> Result<Option<RelayLeaseState>, RelayError> {
        let row: Option<(String,)> = sqlx_core::query_as::query_as(
            "select state::text from relay.leases
             where kind = 'resource' and resource = $1 and lane_id = $2
               and state in ('granted', 'queued')
             order by case state when 'granted' then 0 else 1 end limit 1",
        )
        .bind(resource.trim())
        .bind(lane)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        Ok(row.and_then(|(state,)| match state.as_str() {
            "granted" => Some(RelayLeaseState::Granted),
            "queued" => Some(RelayLeaseState::Queued),
            _ => None,
        }))
    }

    /// #444 §10.3: the finished build lands in the grant's `props`
    /// (`last_build`) — output, memory, duration. A lapsed grant (the
    /// sweeper reaped the hour-long TTL mid-build) is `NotFound`: the
    /// record has nowhere to land and the caller must know.
    pub async fn relay_record_build(
        &self,
        resource: &str,
        lane: Uuid,
        build: &serde_json::Value,
    ) -> Result<(), RelayError> {
        let hit = sqlx_core::query::query(
            "update relay.leases set props = props || jsonb_build_object('last_build', $1::jsonb)
             where kind = 'resource' and resource = $2 and lane_id = $3 and state = 'granted'",
        )
        .bind(build)
        .bind(resource.trim())
        .bind(lane)
        .execute(self.pool())
        .await
        .map_err(db_err)?;
        if hit.rows_affected() == 0 {
            return Err(RelayError::NotFound("grant lapsed before the build landed".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pg_store::relay::test_support::{
        fx_lane, fx_lease, fx_two_crews, fxid, t0, u1, u2, v7,
    };
    use serde_json::json;

    #[allow(clippy::too_many_arguments)]
    async fn fx_resource_lease(
        pg: &PgStore,
        user: Uuid,
        crew: Uuid,
        lane: Uuid,
        resource: &str,
        state: &str,
        granted_at: Option<DateTime<Utc>>,
        expires_at: Option<DateTime<Utc>>,
    ) -> Uuid {
        let id = fxid();
        sqlx_core::query::query(
            "insert into relay.leases (user_id, id, crew_id, lane_id, kind, resource, state, granted_at, expires_at) \
             values ($1, $2, $3, $4, 'resource', $5, $6::relay.lease_state, $7, $8)",
        )
        .bind(user)
        .bind(id)
        .bind(crew)
        .bind(lane)
        .bind(resource)
        .bind(state)
        .bind(granted_at)
        .bind(expires_at)
        .execute(pg.pool())
        .await
        .unwrap();
        id
    }

    /// A queued waiter fixture with explicit floors: the sweep's auto-grant
    /// re-checks waiters, so judged waiters carry zero floors (deterministic
    /// grant on any machine) instead of the ambient consts path.
    async fn fx_queued_waiter(
        pg: &PgStore,
        user: Uuid,
        crew: Uuid,
        lane: Uuid,
        resource: &str,
        floors: RelayFloors,
    ) -> Uuid {
        let id = fxid();
        sqlx_core::query::query(
            "insert into relay.leases (user_id, id, crew_id, lane_id, kind, resource, state, props) \
             values ($1, $2, $3, $4, 'resource', $5, 'queued'::relay.lease_state, $6)",
        )
        .bind(user)
        .bind(id)
        .bind(crew)
        .bind(lane)
        .bind(resource)
        .bind(json!({"floors": {"disk_gb": floors.disk_gb, "swap_gb": floors.swap_gb}}))
        .execute(pg.pool())
        .await
        .unwrap();
        id
    }

    async fn resource_row(
        pg: &PgStore,
        user: Uuid,
        id: Uuid,
    ) -> (
        String,
        Option<String>,
        serde_json::Value,
        Option<DateTime<Utc>>,
        Option<DateTime<Utc>>,
        Option<DateTime<Utc>>,
    ) {
        sqlx_core::query_as::query_as(
            "select state::text, resource, props, granted_at, expires_at, released_at \
             from relay.leases where user_id = $1 and id = $2",
        )
        .bind(user)
        .bind(id)
        .fetch_one(pg.pool())
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn grant_next_waiter_skips_a_dead_lane() {
        // F10: a queued waiter whose lane lease lapsed is refused
        // (lane_dead) and the next live waiter inherits the slot.
        let pg = PgStore::test_store().await;
        let (c1, _, a1, a2, _, _) = fx_two_crews(&pg).await;
        let a3 = v7(0x1b);
        fx_lane(&pg, u1(), a3, c1, "L3", "contributor", "tok-a3").await;
        fx_lease(&pg, u1(), c1, a3, "granted", Some(t0() + chrono::Duration::seconds(300))).await;
        let now = t0();
        fx_resource_lease(
            &pg,
            u1(),
            c1,
            a1,
            "rust-build",
            "granted",
            Some(now - chrono::Duration::seconds(3700)),
            Some(now - chrono::Duration::seconds(100)),
        )
        .await;
        let dead = fx_queued_waiter(
            &pg,
            u1(),
            c1,
            a2,
            "rust-build",
            RelayFloors { disk_gb: 0, swap_gb: 0 },
        )
        .await;
        sqlx_core::query::query("select pg_sleep(0.012)").execute(pg.pool()).await.unwrap();
        let live = fx_queued_waiter(
            &pg,
            u1(),
            c1,
            a3,
            "rust-build",
            RelayFloors { disk_gb: 0, swap_gb: 0 },
        )
        .await;
        // A2's lane lease lapsed before the sweep.
        sqlx_core::query::query(
            "update relay.leases set expires_at = $1 where lane_id = $2 and kind = 'lane'",
        )
        .bind(now - chrono::Duration::seconds(1))
        .bind(a2)
        .execute(pg.pool())
        .await
        .unwrap();
        let rep = pg.relay_sweep_leases(now).await.unwrap();
        assert_eq!(rep.granted_from_queue, 1);
        let (state, _, props, _, _, _) = resource_row(&pg, u1(), dead).await;
        assert_eq!(state, "refused");
        assert_eq!(props["reason"], "lane_dead", "{props}");
        let (state, _, _, _, _, _) = resource_row(&pg, u1(), live).await;
        assert_eq!(state, "granted");
    }

    #[tokio::test]
    async fn resource_request_grants_first_come_reports_numbers() {
        let pg = PgStore::test_store().await;
        let (_c1, _c3, a1, _a2, _b1, u1) = fx_two_crews(&pg).await;
        let now = t0();
        let out = pg
            .relay_request_resource(
                u1,
                a1,
                RelayResourceRequest {
                    resource: "rust-build".into(),
                    // Zero floors: the grant is deterministic on any machine
                    // (no ambient reading can sit below zero); the None path
                    // is pinned separately below.
                    floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
                },
                now,
            )
            .await
            .unwrap();
        assert_eq!(out.state, RelayLeaseState::Granted);
        assert_eq!(out.resource, "rust-build");
        // The broker mints the id (L0 note 1): v7, position 15 reads `7`.
        assert_eq!(&out.lease_id.to_string()[14..15], "7");
        assert_eq!(out.disk_floor_gb, 0);
        assert_eq!(out.swap_floor_gb, 0);
        assert!(out.disk_free_gb.is_some(), "disk always reads");
        assert_eq!(out.granted_at, Some(now));
        assert_eq!(out.expires_at, Some(now + chrono::Duration::seconds(3600)));
        assert_eq!(out.position, None);
        let (state, resource, props, granted_at, expires_at, _) =
            resource_row(&pg, u1, out.lease_id).await;
        assert_eq!(state, "granted");
        assert_eq!(resource.as_deref(), Some("rust-build"));
        // The carried override persists (decision 8).
        assert_eq!(props["floors"]["disk_gb"].as_u64(), Some(0));
        assert_eq!(props["floors"]["swap_gb"].as_u64(), Some(0));
        assert_eq!(props.get("disk_free_gb"), Some(&json!(out.disk_free_gb)));
        assert_eq!(props.get("swap_free_gb"), Some(&json!(out.swap_free_gb)));
        assert_eq!(granted_at, Some(now));
        assert_eq!(expires_at, out.expires_at);
    }

    #[tokio::test]
    async fn resource_request_without_override_echoes_ruled_floors() {
        // The None path: the verdict follows the machine (ambient readings
        // vs the ruled floors), so the test pins everything around it — the
        // ruled-floors echo, the v7 mint, the absence of a floors key, and
        // the row shape matching whichever verdict came back.
        let pg = PgStore::test_store().await;
        let (_c1, _c3, a1, _a2, _b1, u1) = fx_two_crews(&pg).await;
        let now = t0();
        let out = pg
            .relay_request_resource(
                u1,
                a1,
                RelayResourceRequest { resource: "rust-build".into(), floors: None },
                now,
            )
            .await
            .unwrap();
        assert!(matches!(out.state, RelayLeaseState::Granted | RelayLeaseState::Refused));
        assert_eq!(out.disk_floor_gb, 25);
        assert_eq!(out.swap_floor_gb, 1);
        // The broker mints the id (L0 note 1): v7, position 15 reads `7`.
        assert_eq!(&out.lease_id.to_string()[14..15], "7");
        let (state, resource, props, granted_at, expires_at, _) =
            resource_row(&pg, u1, out.lease_id).await;
        assert_eq!(resource.as_deref(), Some("rust-build"));
        // N3: no override carried, so no floors key persists (decision 8).
        assert!(props.get("floors").is_none(), "floors absent: {props}");
        assert_eq!(props.get("disk_free_gb"), Some(&json!(out.disk_free_gb)));
        assert_eq!(props.get("swap_free_gb"), Some(&json!(out.swap_free_gb)));
        match out.state {
            RelayLeaseState::Granted => {
                assert_eq!(state, "granted");
                assert_eq!(out.granted_at, Some(now));
                assert_eq!(out.expires_at, Some(now + chrono::Duration::seconds(3600)));
                assert_eq!(granted_at, Some(now));
                assert_eq!(expires_at, out.expires_at);
            }
            RelayLeaseState::Refused => {
                assert_eq!(state, "refused");
                assert_eq!(out.granted_at, None);
                assert_eq!(out.expires_at, None);
                assert!(!props.get("reason").and_then(|r| r.as_str()).unwrap_or("").is_empty());
            }
            _ => panic!("a free slot never queues: {:?}", out.state),
        }
    }

    #[tokio::test]
    async fn resource_request_while_held_queues_fifo() {
        let pg = PgStore::test_store().await;
        let (c1, _c3, a1, a2, _b1, u1) = fx_two_crews(&pg).await;
        let a3 = v7(0x14);
        fx_lane(&pg, u1, a3, c1, "L3", "contributor", "tok-a3").await;
        fx_lease(&pg, u1, c1, a3, "granted", Some(t0() + chrono::Duration::seconds(300))).await;
        let now = t0();
        let req = RelayResourceRequest {
            resource: "rust-build".into(),
            floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
        };
        let held = pg.relay_request_resource(u1, a1, req.clone(), now).await.unwrap();
        assert_eq!(held.state, RelayLeaseState::Granted);
        let q1 = pg.relay_request_resource(u1, a2, req.clone(), now).await.unwrap();
        assert_eq!(q1.state, RelayLeaseState::Queued);
        assert_eq!(q1.position, Some(1));
        assert_eq!(q1.granted_at, None);
        assert_eq!(q1.expires_at, None);
        // v7 ids order by millisecond: separate the requests so FIFO-by-id
        // reads request order deterministically.
        sqlx_core::query::query("select pg_sleep(0.012)").execute(pg.pool()).await.unwrap();
        let q2 = pg.relay_request_resource(u1, a3, req.clone(), now).await.unwrap();
        assert_eq!(q2.state, RelayLeaseState::Queued);
        assert_eq!(q2.position, Some(2));
    }

    #[tokio::test]
    async fn resource_request_cross_crew_excludes_machine_wide() {
        let pg = PgStore::test_store().await;
        let (_c1, _c3, a1, _a2, b1, u1) = fx_two_crews(&pg).await;
        let now = t0();
        let held = pg
            .relay_request_resource(
                u1,
                a1,
                RelayResourceRequest {
                    resource: "e2e".into(),
                    floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
                },
                now,
            )
            .await
            .unwrap();
        assert_eq!(held.state, RelayLeaseState::Granted);
        // Another crew, another user: the slot is machine-wide, so this queues.
        let q = pg
            .relay_request_resource(
                u2(),
                b1,
                RelayResourceRequest { resource: "e2e".into(), floors: None },
                now,
            )
            .await
            .unwrap();
        assert_eq!(q.state, RelayLeaseState::Queued);
        assert_eq!(q.position, Some(1));
        let n: (i64,) = sqlx_core::query_as::query_as(
            "select count(*) from relay.leases \
             where kind = 'resource' and resource = 'e2e' and state = 'granted'",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(n.0, 1, "one granted row per slot, machine-wide");
    }

    #[tokio::test]
    async fn resource_request_same_lane_twice_returns_existing() {
        let pg = PgStore::test_store().await;
        let (_c1, _c3, a1, a2, _b1, u1) = fx_two_crews(&pg).await;
        let now = t0();
        let req = RelayResourceRequest {
            resource: "rust-build".into(),
            floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
        };
        let g1 = pg.relay_request_resource(u1, a1, req.clone(), now).await.unwrap();
        let g2 = pg.relay_request_resource(u1, a1, req.clone(), now).await.unwrap();
        assert_eq!(g2.lease_id, g1.lease_id);
        assert_eq!(g2.state, RelayLeaseState::Granted);
        let q1 = pg.relay_request_resource(u1, a2, req.clone(), now).await.unwrap();
        let q2 = pg.relay_request_resource(u1, a2, req.clone(), now).await.unwrap();
        assert_eq!(q2.lease_id, q1.lease_id);
        assert_eq!(q2.state, RelayLeaseState::Queued);
        assert_eq!(q2.position, Some(1));
        let n: (i64,) = sqlx_core::query_as::query_as(
            "select count(*) from relay.leases \
             where user_id = $1 and lane_id = $2 and kind = 'resource' and resource = 'rust-build'",
        )
        .bind(u1)
        .bind(a2)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(n.0, 1, "the re-request inserts no second row");
    }

    #[tokio::test]
    async fn resource_request_refused_below_floors_writes_row() {
        let pg = PgStore::test_store().await;
        let (_c1, _c3, a1, _a2, _b1, u1) = fx_two_crews(&pg).await;
        let now = t0();
        // Impossible floors: every real reading sits below them (Q5).
        let out = pg
            .relay_request_resource(
                u1,
                a1,
                RelayResourceRequest {
                    resource: "rust-build".into(),
                    floors: Some(RelayFloors { disk_gb: u64::MAX, swap_gb: u64::MAX }),
                },
                now,
            )
            .await
            .unwrap();
        assert_eq!(out.state, RelayLeaseState::Refused);
        // The output echoes the effective floors (the ones compared).
        assert_eq!(out.disk_floor_gb, u64::MAX);
        assert_eq!(out.granted_at, None);
        assert_eq!(out.expires_at, None);
        assert_eq!(out.position, None);
        let (state, _resource, props, _granted, _expires, _) =
            resource_row(&pg, u1, out.lease_id).await;
        assert_eq!(state, "refused");
        let reason = props.get("reason").and_then(|r| r.as_str()).unwrap_or("");
        assert!(!reason.is_empty(), "the refused row carries a reason");
        assert_eq!(props.get("disk_free_gb"), Some(&json!(out.disk_free_gb)));
        assert_eq!(props.get("swap_free_gb"), Some(&json!(out.swap_free_gb)));
    }

    #[tokio::test]
    async fn resource_request_empty_resource_is_validation() {
        let pg = PgStore::test_store().await;
        let (_c1, _c3, a1, _a2, _b1, u1) = fx_two_crews(&pg).await;
        let err = pg
            .relay_request_resource(
                u1,
                a1,
                RelayResourceRequest { resource: "  ".into(), floors: None },
                t0(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, RelayError::Validation(_)), "blank resource: {err:?}");
    }

    #[tokio::test]
    async fn resource_release_grants_next_queued_auto() {
        let pg = PgStore::test_store().await;
        let (c1, _c3, a1, a2, _b1, u1) = fx_two_crews(&pg).await;
        let a3 = v7(0x15);
        fx_lane(&pg, u1, a3, c1, "L3", "contributor", "tok-a3").await;
        fx_lease(&pg, u1, c1, a3, "granted", Some(t0() + chrono::Duration::seconds(300))).await;
        let now = t0();
        let req = RelayResourceRequest {
            resource: "rust-build".into(),
            floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
        };
        let held = pg.relay_request_resource(u1, a1, req.clone(), now).await.unwrap();
        let q1 = pg.relay_request_resource(u1, a2, req.clone(), now).await.unwrap();
        sqlx_core::query::query("select pg_sleep(0.012)").execute(pg.pool()).await.unwrap();
        let q2 = pg.relay_request_resource(u1, a3, req.clone(), now).await.unwrap();
        assert_eq!(q2.position, Some(2));
        let rel = pg.relay_release_resource(u1, a1, "rust-build", now).await.unwrap();
        assert_eq!(rel.lease_id, held.lease_id);
        assert_eq!(rel.resource, "rust-build");
        assert_eq!(rel.granted_next, Some(q1.lease_id));
        // The queued row flips in place: the waiter keeps its id.
        let (state, _, _, granted_at, expires_at, _) = resource_row(&pg, u1, q1.lease_id).await;
        assert_eq!(state, "granted");
        assert_eq!(granted_at, Some(now));
        assert_eq!(expires_at, Some(now + chrono::Duration::seconds(3600)));
        let (state, _, _, _, _, released_at) = resource_row(&pg, u1, held.lease_id).await;
        assert_eq!(state, "released");
        assert_eq!(released_at, Some(now));
        // And the next waiter moves up (observed through its idempotent re-request).
        let q2b = pg.relay_request_resource(u1, a3, req.clone(), now).await.unwrap();
        assert_eq!(q2b.lease_id, q2.lease_id);
        assert_eq!(q2b.position, Some(1));
    }

    #[tokio::test]
    async fn shared_build_claim_reports_granted_queued_and_none() {
        let pg = PgStore::test_store().await;
        let (_c1, _c3, a1, a2, _b1, u1) = fx_two_crews(&pg).await;
        let req = RelayResourceRequest {
            resource: "shared-build".into(),
            floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
        };
        let now = t0();
        pg.relay_request_resource(u1, a1, req.clone(), now).await.unwrap();
        pg.relay_request_resource(u1, a2, req.clone(), now).await.unwrap();
        assert_eq!(
            pg.relay_resource_claim("shared-build", a1).await.unwrap(),
            Some(RelayLeaseState::Granted)
        );
        assert_eq!(
            pg.relay_resource_claim("shared-build", a2).await.unwrap(),
            Some(RelayLeaseState::Queued)
        );
        assert_eq!(pg.relay_resource_claim("shared-build", v7(0x99)).await.unwrap(), None);
        assert_eq!(pg.relay_resource_claim("rust-build", a1).await.unwrap(), None);
    }

    #[tokio::test]
    async fn shared_build_record_lands_in_lease_props() {
        let pg = PgStore::test_store().await;
        let (_c1, _c3, a1, _a2, _b1, u1) = fx_two_crews(&pg).await;
        let req = RelayResourceRequest {
            resource: "shared-build".into(),
            floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
        };
        let held = pg.relay_request_resource(u1, a1, req, t0()).await.unwrap();
        assert_eq!(held.state, RelayLeaseState::Granted);
        pg.relay_record_build("shared-build", a1, &json!({"exit": 0, "peak_rss_mb": 7}))
            .await
            .unwrap();
        let (_, _, props, _, _, _) = resource_row(&pg, u1, held.lease_id).await;
        assert_eq!(props["last_build"]["exit"], 0);
        assert_eq!(props["last_build"]["peak_rss_mb"], 7);
        // The grant facts survive the merge: the record adds, never wipes.
        assert!(props.get("disk_free_gb").is_some(), "{props}");
        // A lane with no grant has nowhere to land: NotFound, not a write.
        let err =
            pg.relay_record_build("shared-build", v7(0x99), &json!({"exit": 0})).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "{err:?}");
    }

    #[tokio::test]
    async fn resource_release_rules_holder_only_and_unknown() {
        let pg = PgStore::test_store().await;
        let (_c1, _c3, a1, a2, _b1, u1) = fx_two_crews(&pg).await;
        let now = t0();
        let held = pg
            .relay_request_resource(
                u1,
                a1,
                RelayResourceRequest {
                    resource: "rust-build".into(),
                    floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
                },
                now,
            )
            .await
            .unwrap();
        assert_eq!(held.state, RelayLeaseState::Granted);
        // Held by another lane: the holder alone releases (Q7).
        let err = pg.relay_release_resource(u1, a2, "rust-build", now).await.unwrap_err();
        assert!(matches!(err, RelayError::Forbidden(_)), "non-holder: {err:?}");
        // Nothing live at all: not found.
        let err = pg.relay_release_resource(u1, a1, "e2e", now).await.unwrap_err();
        assert!(matches!(err, RelayError::NotFound(_)), "unknown: {err:?}");
    }

    #[tokio::test]
    async fn resource_heartbeat_renews_held_resource_leases() {
        let pg = PgStore::test_store().await;
        let (_c1, _c3, a1, a2, _b1, u1) = fx_two_crews(&pg).await;
        let now = t0();
        let held = pg
            .relay_request_resource(
                u1,
                a1,
                RelayResourceRequest {
                    resource: "rust-build".into(),
                    floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
                },
                now,
            )
            .await
            .unwrap();
        let q = pg
            .relay_request_resource(
                u1,
                a2,
                RelayResourceRequest { resource: "rust-build".into(), floors: None },
                now,
            )
            .await
            .unwrap();
        assert_eq!(q.state, RelayLeaseState::Queued);
        let later = now + chrono::Duration::seconds(60);
        pg.relay_heartbeat(a1, later).await.unwrap();
        let (_, _, _, _, expires_at, _) = resource_row(&pg, u1, held.lease_id).await;
        assert_eq!(expires_at, Some(later + chrono::Duration::seconds(3600)));
        // The queued row claims no grant: nothing to renew.
        let (_, _, _, granted_at, expires_at, _) = resource_row(&pg, u1, q.lease_id).await;
        assert_eq!(granted_at, None);
        assert_eq!(expires_at, None);
    }

    #[tokio::test]
    async fn resource_sweep_expires_and_grants_next() {
        let pg = PgStore::test_store().await;
        let (c1, _c3, a1, a2, _b1, u1) = fx_two_crews(&pg).await;
        let now = t0();
        // A stale grant with a waiter, and a stale grant with none.
        let stale = fx_resource_lease(
            &pg,
            u1,
            c1,
            a1,
            "rust-build",
            "granted",
            Some(now - chrono::Duration::seconds(3700)),
            Some(now - chrono::Duration::seconds(100)),
        )
        .await;
        let waiter =
            fx_queued_waiter(&pg, u1, c1, a2, "rust-build", RelayFloors { disk_gb: 0, swap_gb: 0 })
                .await;
        let solo = fx_resource_lease(
            &pg,
            u1,
            c1,
            a1,
            "e2e",
            "granted",
            Some(now - chrono::Duration::seconds(3700)),
            Some(now - chrono::Duration::seconds(100)),
        )
        .await;
        // F3 (r2): lane death cascades — a lane whose lease the sweep
        // expires releases its held (still-live) grant, and the waiter
        // inherits it. The grant's own TTL is unexpired, so only the
        // cascade can release it.
        let a5 = v7(0x16);
        fx_lane(&pg, u1, a5, c1, "L5", "contributor", "tok-a5").await;
        fx_lease(&pg, u1, c1, a5, "granted", Some(now - chrono::Duration::seconds(10))).await;
        let doomed = fx_resource_lease(
            &pg,
            u1,
            c1,
            a5,
            "gpu",
            "granted",
            Some(now - chrono::Duration::seconds(100)),
            Some(now + chrono::Duration::seconds(3500)),
        )
        .await;
        let heir =
            fx_queued_waiter(&pg, u1, c1, a2, "gpu", RelayFloors { disk_gb: 0, swap_gb: 0 }).await;
        let report = pg.relay_sweep_leases(now).await.unwrap();
        assert_eq!(report.expired_resource_leases, 2);
        assert_eq!(report.granted_from_queue, 2);
        assert_eq!(report.expired_leases, 1, "a5's stale lane lease, and only it");
        let (state, _, _, _, _, _) = resource_row(&pg, u1, stale).await;
        assert_eq!(state, "expired");
        let (state, _, _, granted_at, expires_at, _) = resource_row(&pg, u1, waiter).await;
        assert_eq!(state, "granted");
        assert_eq!(granted_at, Some(now));
        assert_eq!(expires_at, Some(now + chrono::Duration::seconds(3600)));
        let (state, _, _, _, _, _) = resource_row(&pg, u1, solo).await;
        assert_eq!(state, "expired");
        let (state, _, _, _, _, released_at) = resource_row(&pg, u1, doomed).await;
        assert_eq!(state, "released", "lane death releases the held grant");
        assert_eq!(released_at, Some(now));
        let (state, _, _, granted_at, expires_at, _) = resource_row(&pg, u1, heir).await;
        assert_eq!(state, "granted");
        assert_eq!(granted_at, Some(now));
        assert_eq!(expires_at, Some(now + chrono::Duration::seconds(3600)));
    }

    #[tokio::test]
    async fn resource_unregister_releases_held() {
        let pg = PgStore::test_store().await;
        let (_c1, _c3, a1, a2, _b1, u1) = fx_two_crews(&pg).await;
        let now = t0();
        let held = pg
            .relay_request_resource(
                u1,
                a1,
                RelayResourceRequest {
                    resource: "rust-build".into(),
                    floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
                },
                now,
            )
            .await
            .unwrap();
        let q = pg
            .relay_request_resource(
                u1,
                a2,
                RelayResourceRequest {
                    resource: "rust-build".into(),
                    floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
                },
                now,
            )
            .await
            .unwrap();
        // F10: the heir must be live at the grant, which unregister stamps
        // with the transaction clock — the fixture lease (t0 + 5 min) is past.
        sqlx_core::query::query(
            "update relay.leases set expires_at = current_timestamp + interval '5 minutes'
             where lane_id = $1 and kind = 'lane'",
        )
        .bind(a2)
        .execute(pg.pool())
        .await
        .unwrap();
        pg.relay_unregister(a1).await.unwrap();
        let (state, _, _, _, _, released_at) = resource_row(&pg, u1, held.lease_id).await;
        assert_eq!(state, "released");
        assert!(released_at.is_some(), "release stamps released_at");
        let (state, _, _, granted_at, _, _) = resource_row(&pg, u1, q.lease_id).await;
        assert_eq!(state, "granted", "the waiter inherits the slot");
        assert!(granted_at.is_some());
    }

    #[tokio::test]
    async fn resource_auto_grant_rechecks_floors_per_waiter() {
        let pg = PgStore::test_store().await;
        let (c1, _c3, a1, a2, _b1, u1) = fx_two_crews(&pg).await;
        let a3 = v7(0x14);
        fx_lane(&pg, u1, a3, c1, "L3", "contributor", "tok-a3").await;
        fx_lease(&pg, u1, c1, a3, "granted", Some(t0() + chrono::Duration::seconds(300))).await;
        let now = t0();
        let held = pg
            .relay_request_resource(
                u1,
                a1,
                RelayResourceRequest {
                    resource: "rust-build".into(),
                    floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
                },
                now,
            )
            .await
            .unwrap();
        assert_eq!(held.state, RelayLeaseState::Granted);
        // Waiter 1 carries an impossible override — but floors gate the
        // grant, not the queue, so it queues (decision 8: the override
        // persists on the row for the grant-time re-check).
        let w1 = pg
            .relay_request_resource(
                u1,
                a2,
                RelayResourceRequest {
                    resource: "rust-build".into(),
                    floors: Some(RelayFloors { disk_gb: u64::MAX, swap_gb: u64::MAX }),
                },
                now,
            )
            .await
            .unwrap();
        assert_eq!(w1.state, RelayLeaseState::Queued);
        assert_eq!(w1.position, Some(1));
        let (_, _, props, _, _, _) = resource_row(&pg, u1, w1.lease_id).await;
        assert_eq!(props["floors"]["disk_gb"].as_u64(), Some(u64::MAX));
        assert_eq!(props["floors"]["swap_gb"].as_u64(), Some(u64::MAX));
        sqlx_core::query::query("select pg_sleep(0.012)").execute(pg.pool()).await.unwrap();
        let w2 = pg
            .relay_request_resource(
                u1,
                a3,
                RelayResourceRequest {
                    resource: "rust-build".into(),
                    floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
                },
                now,
            )
            .await
            .unwrap();
        assert_eq!(w2.position, Some(2));
        // The release re-checks each waiter in turn: waiter 1 refuses into
        // the dropped floors, waiter 2 grants — one transaction.
        let rel = pg.relay_release_resource(u1, a1, "rust-build", now).await.unwrap();
        assert_eq!(rel.granted_next, Some(w2.lease_id));
        let (state, _, props, granted_at, expires_at, _) = resource_row(&pg, u1, w1.lease_id).await;
        assert_eq!(state, "refused");
        assert!(
            !props.get("reason").and_then(|r| r.as_str()).unwrap_or("").is_empty(),
            "the grant-time refusal carries a reason"
        );
        assert_eq!(granted_at, None);
        assert_eq!(expires_at, None);
        let (state, _, props, granted_at, expires_at, _) = resource_row(&pg, u1, w2.lease_id).await;
        assert_eq!(state, "granted");
        assert_eq!(granted_at, Some(now));
        assert_eq!(expires_at, Some(now + chrono::Duration::seconds(3600)));
        // Grant-time numbers persist on the row (fresh read, not the
        // queue-time output): the waiter's re-request reads them back.
        assert!(props["disk_free_gb"].is_number(), "fresh disk persisted");
        let w2b = pg
            .relay_request_resource(
                u1,
                a3,
                RelayResourceRequest { resource: "rust-build".into(), floors: None },
                now,
            )
            .await
            .unwrap();
        assert_eq!(w2b.lease_id, w2.lease_id);
        let granted_disk = w2b.disk_free_gb.expect("granted output carries disk");
        assert_eq!(props["disk_free_gb"].as_u64(), Some(granted_disk));
    }

    #[tokio::test]
    async fn resource_rerequest_after_terminal_mints_fresh() {
        let pg = PgStore::test_store().await;
        let (c1, _c3, a1, _a2, _b1, u1) = fx_two_crews(&pg).await;
        let now = t0();
        let req = RelayResourceRequest {
            resource: "rust-build".into(),
            floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
        };
        // Released → fresh.
        let g1 = pg.relay_request_resource(u1, a1, req.clone(), now).await.unwrap();
        let rel = pg.relay_release_resource(u1, a1, "rust-build", now).await.unwrap();
        assert_eq!(rel.granted_next, None, "no waiter behind the release");
        let g2 = pg.relay_request_resource(u1, a1, req.clone(), now).await.unwrap();
        assert_eq!(g2.state, RelayLeaseState::Granted);
        assert_ne!(g2.lease_id, g1.lease_id, "post-terminal re-request mints");
        let (state, _, _, _, _, _) = resource_row(&pg, u1, g1.lease_id).await;
        assert_eq!(state, "released", "history preserved");
        // Refused → fresh (impossible override refuses into a free slot).
        let r1 = pg
            .relay_request_resource(
                u1,
                a1,
                RelayResourceRequest {
                    resource: "e2e".into(),
                    floors: Some(RelayFloors { disk_gb: u64::MAX, swap_gb: u64::MAX }),
                },
                now,
            )
            .await
            .unwrap();
        assert_eq!(r1.state, RelayLeaseState::Refused);
        let g3 = pg
            .relay_request_resource(
                u1,
                a1,
                RelayResourceRequest {
                    resource: "e2e".into(),
                    floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
                },
                now,
            )
            .await
            .unwrap();
        assert_eq!(g3.state, RelayLeaseState::Granted);
        assert_ne!(g3.lease_id, r1.lease_id);
        let (state, _, _, _, _, _) = resource_row(&pg, u1, r1.lease_id).await;
        assert_eq!(state, "refused");
        // Expired → fresh.
        let stale = fx_resource_lease(
            &pg,
            u1,
            c1,
            a1,
            "gpu",
            "granted",
            Some(now - chrono::Duration::seconds(3700)),
            Some(now - chrono::Duration::seconds(100)),
        )
        .await;
        pg.relay_sweep_leases(now).await.unwrap();
        let (state, _, _, _, _, _) = resource_row(&pg, u1, stale).await;
        assert_eq!(state, "expired");
        let g4 = pg
            .relay_request_resource(
                u1,
                a1,
                RelayResourceRequest {
                    resource: "gpu".into(),
                    floors: Some(RelayFloors { disk_gb: 0, swap_gb: 0 }),
                },
                now,
            )
            .await
            .unwrap();
        assert_eq!(g4.state, RelayLeaseState::Granted);
        assert_ne!(g4.lease_id, stale);
    }
}
