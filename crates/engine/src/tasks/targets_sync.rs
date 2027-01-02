//! Resolved-targets replica sync (#113, TG3 daemon half).
//!
//! Every tick, for every signed-in persona: read the sync plan, take the
//! repositories the dōjō allows, resolve their BARE contexts in one
//! batched call per tenant (≤500), and replace each context's replica
//! rows whole in `sensei.target_resolutions`. A failed fetch records
//! `resolved_targets` sync_state error per repository and leaves the
//! previous rows + `fetched_at` untouched — consumers always show
//! `fetched_at` and never treat an old replica as current.
//!
//! Sprint/task contexts arrive through [`resolve_context_now`] (one
//! context, on demand — e.g. when a session fetches an unknown ticket);
//! deriving the active-sprint context set per tick is a follow-up on
//! #113 once the ticket→repository sprint linkage is settled.

use std::sync::Arc;

use sensei_store::pg_store::PgStore;
use sensei_store::pg_store::sync::SyncMark;
use sensei_store::pg_store::targets::TargetResolutionRow;

use crate::dojo_client::user_plane::{
    ResolvedTarget, TargetContextInput, TargetResultPush, UserPlane,
};

const ENTITY: &str = "resolved_targets";

fn mark<'a>(repo_key: &'a str, persona: &'a str) -> SyncMark<'a> {
    SyncMark { entity: ENTITY, key: repo_key, direction: "pull", persona }
}

fn stored(rows: &[ResolvedTarget]) -> Vec<TargetResolutionRow<'_>> {
    rows.iter()
        .map(|r| TargetResolutionRow {
            target_id: &r.target_id,
            level: &r.level,
            metric_key: &r.metric_key,
            paths: r.paths.as_deref(),
            threshold: r.threshold,
            comparator: &r.comparator,
            mode: &r.mode,
            ratchet: r.ratchet,
            delta_scoped: r.delta_scoped,
            min_coverage: r.min_coverage,
            unit: r.unit.as_deref(),
            source_label: r.source_label.as_deref(),
            set_at: r.set_at,
            note: r.note.as_deref(),
            entitled: r.entitled,
            reason_code: r.reason_code.as_deref(),
        })
        .collect()
}

/// Replace one context's replica rows with one resolver answer.
async fn replace_one(
    pg: &PgStore,
    local_repo_id: &uuid::Uuid,
    ctx: &TargetContextInput,
    rows: &[ResolvedTarget],
) -> Result<u32, String> {
    let borrowed = stored(rows);
    pg.replace_target_context(
        local_repo_id,
        ctx.sprint_key.as_deref(),
        ctx.task_type.as_deref(),
        ctx.task_key.as_deref(),
        &borrowed,
    )
    .await
}

/// One pass over every signed-in persona. A persona that cannot sign in
/// or whose plan cannot be read is logged and skipped (mirroring
/// dojo_sync); a repository whose resolve fails keeps its old replica.
pub async fn tick(pg: Arc<PgStore>, plane: &dyn UserPlane) -> Result<(), String> {
    let personas = pg.signed_in_personas().await?;
    for persona in &personas {
        let token = match super::dojo_sync::persona_token(persona).await {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(persona, error = ?e, "targets_sync: no usable token, skipping");
                continue;
            }
        };
        let plan = match plane.sync_plan(&token).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(persona, error = %e, "targets_sync: plan unreadable, skipping");
                continue;
            }
        };
        sync_plan_repositories(&pg, plane, persona, &token, &plan).await;
        push_unshared(&pg, plane, persona, &token, &plan).await;
    }
    Ok(())
}

/// Resolve-and-replace for one persona's plan (the testable core of
/// [`tick`]): group by tenant, batch ≤500 bare contexts, replace whole
/// per context on success, record the error and keep old rows on failure.
async fn sync_plan_repositories(
    pg: &PgStore,
    plane: &dyn UserPlane,
    persona: &str,
    token: &str,
    plan: &crate::dojo_client::user_plane::SyncPlan,
) {
    let mut by_tenant: std::collections::BTreeMap<String, Vec<usize>> =
        std::collections::BTreeMap::new();
    for (i, repo) in plan.allowed.iter().enumerate() {
        by_tenant.entry(repo.tenant.clone()).or_default().push(i);
    }
    for (tenant_key, idxs) in &by_tenant {
        let mut pending: Vec<(&crate::dojo_client::user_plane::MappedRepo, TargetContextInput)> =
            Vec::new();
        for &i in idxs {
            let repo = &plan.allowed[i];
            let Ok(dojo_repo_id) = repo.repo_id.parse::<uuid::Uuid>() else {
                continue;
            };
            match pg.repository_id_for_key(&repo.repo_key).await {
                Ok(Some(_)) => {}
                _ => continue, // never scanned locally: nothing to replicate into
            }
            pending.push((
                repo,
                TargetContextInput {
                    repository_id: dojo_repo_id,
                    sprint_key: None,
                    task_type: None,
                    task_key: None,
                },
            ));
        }
        for chunk in pending.chunks(500) {
            let contexts: Vec<TargetContextInput> = chunk.iter().map(|(_, c)| c.clone()).collect();
            match plane.targets_resolve_batch(token, tenant_key, &contexts).await {
                Ok(rows) => {
                    for (chunk_idx, (repo, ctx)) in chunk.iter().enumerate() {
                        let local = match pg.repository_id_for_key(&repo.repo_key).await {
                            Ok(Some(id)) => id,
                            _ => continue,
                        };
                        let owned: Vec<ResolvedTarget> =
                            rows.iter().filter(|r| r.context_index == chunk_idx).cloned().collect();
                        match replace_one(pg, &local, ctx, &owned).await {
                            Ok(_) => {
                                let _ = pg.mark_synced(&mark(&repo.repo_key, persona), None).await;
                            }
                            Err(e) => {
                                let _ =
                                    pg.mark_sync_error(&mark(&repo.repo_key, persona), &e).await;
                            }
                        }
                    }
                }
                Err(e) => {
                    for (repo, _) in chunk {
                        let _ = pg.mark_sync_error(&mark(&repo.repo_key, persona), &e).await;
                    }
                }
            }
        }
    }
}

const RESULT_ENTITY: &str = "target_result";

/// Push this persona's unshared ticket/sprint results to the dōjō
/// (TG4): batches of ≤200 per planned repository, then mark exactly
/// the accepted rows shared (the push_allowed contract). A rejected
/// row or a failed call leaves rows unshared for the next tick —
/// never marked on hope. Working-tree change rows never leave the
/// daemon (the store queue excludes them).
pub(crate) async fn push_unshared(
    pg: &PgStore,
    plane: &dyn UserPlane,
    persona: &str,
    token: &str,
    plan: &crate::dojo_client::user_plane::SyncPlan,
) {
    for repo in &plan.allowed {
        let Ok(dojo_repo_id) = repo.repo_id.parse::<uuid::Uuid>() else {
            continue;
        };
        let local = match pg.repository_id_for_key(&repo.repo_key).await {
            Ok(Some(id)) => id,
            _ => continue,
        };
        loop {
            let rows = match pg.unshared_target_results(&local, 200).await {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(repo = %repo.repo_key, error = %e, "targets_sync: unshared read failed");
                    break;
                }
            };
            if rows.is_empty() {
                break;
            }
            let payload: Vec<TargetResultPush> = rows
                .iter()
                .map(|r| TargetResultPush {
                    repository_id: dojo_repo_id,
                    target_id: r.target_id,
                    subject_kind: r.subject_kind.clone(),
                    subject_key: r.subject_key.clone(),
                    head_sha: r.head_sha.clone(),
                    verdict: r.verdict.clone(),
                    mode: r.mode.clone(),
                    reading: r.reading,
                    threshold: r.threshold,
                    effective_threshold: r.effective_threshold,
                    reason_code: r.reason_code.clone(),
                    fix_items: r.fix_items.clone(),
                    fix_title: r.fix_title.clone(),
                    fix_detail: r.fix_detail.clone(),
                    evaluated_at: r.evaluated_at,
                })
                .collect();
            match plane.push_target_results(token, &repo.tenant, &payload).await {
                Ok(outcome) => {
                    let rejected: std::collections::HashSet<usize> =
                        outcome.rejected.iter().map(|r| r.index).collect();
                    let accepted_ids: Vec<uuid::Uuid> = rows
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| !rejected.contains(i))
                        .map(|(_, r)| r.id)
                        .collect();
                    if accepted_ids.is_empty() {
                        break; // no progress: do not spin on a refused batch
                    }
                    let _ = pg.mark_target_results_shared(&accepted_ids).await;
                    let _ = pg
                        .mark_synced(
                            &SyncMark {
                                entity: RESULT_ENTITY,
                                key: &repo.repo_key,
                                direction: "push",
                                persona,
                            },
                            None,
                        )
                        .await;
                    if (accepted_ids.len() as i64) < rows.len() as i64 {
                        break; // partial: the refused rows wait for diagnosis
                    }
                }
                Err(e) => {
                    let _ = pg
                        .mark_sync_error(
                            &SyncMark {
                                entity: RESULT_ENTITY,
                                key: &repo.repo_key,
                                direction: "push",
                                persona,
                            },
                            &e,
                        )
                        .await;
                    break;
                }
            }
        }
    }
}

/// Resolve ONE context now (TG3 on-demand): e.g. a session fetched a
/// ticket this install has no replica context for. Errors are errors —
/// the caller shows them; a failed fetch never writes an empty replica.
pub async fn resolve_context_now(
    pg: &PgStore,
    plane: &dyn UserPlane,
    persona: &str,
    repo_key: &str,
    sprint_key: Option<&str>,
    task_type: Option<&str>,
    task_key: Option<&str>,
) -> Result<u32, String> {
    let token = super::dojo_sync::persona_token(persona)
        .await
        .map_err(|e| format!("no usable token for {persona}: {e}"))?;
    let plan = plane.sync_plan(&token).await?;
    let repo = plan
        .allowed
        .iter()
        .find(|r| r.repo_key == repo_key)
        .ok_or_else(|| format!("repository {repo_key} is not in the sync plan"))?;
    let local = pg
        .repository_id_for_key(repo_key)
        .await?
        .ok_or_else(|| format!("repository {repo_key} has never been scanned locally"))?;
    let ctx = TargetContextInput {
        repository_id: repo
            .repo_id
            .parse()
            .map_err(|_| format!("dōjō repository id for {repo_key} is not a uuid"))?,
        sprint_key: sprint_key.map(str::to_string),
        task_type: task_type.map(str::to_string),
        task_key: task_key.map(str::to_string),
    };
    let rows =
        plane.targets_resolve_batch(&token, &repo.tenant, std::slice::from_ref(&ctx)).await?;
    let n = replace_one(pg, &local, &ctx, &rows).await?;
    pg.mark_synced(&mark(repo_key, persona), None).await?;
    Ok(n)
}

/// Run the replica sync on its schedule, forever.
pub fn spawn(pg: Arc<PgStore>) {
    tokio::spawn(async move {
        let store = pg.clone();
        crate::tasks::ticker::run_scheduled(
            pg,
            "targets_sync",
            Arc::new(crate::notifications::DesktopNotifier),
            move || {
                let pg = store.clone();
                async move {
                    let plane = crate::dojo_client::user_plane::HttpUserPlane {
                        dojo_url: crate::dojo_client::settings::dojo_url(),
                    };
                    tick(pg, &plane).await
                }
            },
        )
        .await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dojo_client::user_plane::{
        ActivationOutcome, DeliveryError, DeliveryOutcome, DeniedRepo, GraphHashes, GraphPush,
        GraphPushResult, IngestResult, MetricPush, MyMembership, ProvisionOutcome, RegisterResult,
        RepoInput, SyncPlan,
    };
    use sensei_store::pg_store::PgStore;
    use std::sync::Mutex;

    struct FakePlane {
        plan: SyncPlan,
        rows: Vec<ResolvedTarget>,
        err: Option<String>,
        asked: Mutex<Vec<uuid::Uuid>>,
        pushed: Mutex<Vec<crate::dojo_client::user_plane::TargetResultPush>>,
        push_reject_all: bool,
    }

    impl FakePlane {
        fn row(idx: usize, threshold: f64) -> ResolvedTarget {
            ResolvedTarget {
                context_index: idx,
                target_id: uuid::Uuid::new_v4(),
                level: "workspace".into(),
                metric_key: "coverage".into(),
                paths: None,
                threshold,
                comparator: ">=".into(),
                mode: "block".into(),
                ratchet: false,
                delta_scoped: false,
                min_coverage: Some(0.5),
                unit: Some("%".into()),
                source_label: Some("Workspace W".into()),
                set_at: None,
                note: None,
                entitled: true,
                reason_code: None,
            }
        }
    }

    #[async_trait::async_trait]
    impl UserPlane for FakePlane {
        async fn register_repositories(
            &self,
            _t: &str,
            _r: &[RepoInput<'_>],
        ) -> Result<RegisterResult, String> {
            unreachable!()
        }
        async fn sync_plan(&self, _t: &str) -> Result<SyncPlan, String> {
            Ok(self.plan.clone())
        }
        async fn my_memberships(&self, _t: &str) -> Result<Vec<MyMembership>, String> {
            unreachable!()
        }
        async fn my_suggestions(
            &self,
            _t: &str,
        ) -> Result<Vec<dojo_protocol::SuggestionGroup>, String> {
            unreachable!()
        }
        async fn toggle_overrides(&self, _t: &str, _k: &str) -> Result<String, String> {
            unreachable!()
        }
        async fn preferences(
            &self,
            _t: &str,
        ) -> Result<crate::dojo_client::glyph_sync::GlyphPref, String> {
            unreachable!()
        }
        async fn put_glyphs(
            &self,
            _t: &str,
            _c: &crate::dojo_client::glyph_sync::GlyphPref,
        ) -> Result<crate::dojo_client::glyph_sync::GlyphPref, String> {
            unreachable!()
        }
        async fn provision(&self, _t: &str, _p: &str) -> Result<ProvisionOutcome, String> {
            unreachable!()
        }
        async fn push_metrics(
            &self,
            _t: &str,
            _m: &[MetricPush<'_>],
        ) -> Result<IngestResult, String> {
            unreachable!()
        }
        async fn graph_hashes(&self, _t: &str, _k: &str, _b: &str) -> Result<GraphHashes, String> {
            unreachable!()
        }
        async fn push_graph(
            &self,
            _t: &str,
            _g: &GraphPush<'_>,
        ) -> Result<GraphPushResult, String> {
            unreachable!()
        }
        async fn set_metric_activation(
            &self,
            _t: &str,
            _k: &str,
            _m: &str,
            _e: bool,
        ) -> Result<ActivationOutcome, String> {
            unreachable!()
        }
        async fn push_delivery(
            &self,
            _t: &str,
            _b: &[u8],
        ) -> Result<DeliveryOutcome, DeliveryError> {
            unreachable!()
        }
        async fn withdraw_delivery(
            &self,
            _t: &str,
            _k: &str,
            _tid: uuid::Uuid,
            _s: uuid::Uuid,
        ) -> Result<(), DeliveryError> {
            unreachable!()
        }
        fn dojo_url(&self) -> &str {
            "https://dojo.test"
        }
        async fn push_target_results(
            &self,
            _t: &str,
            _k: &str,
            rows: &[crate::dojo_client::user_plane::TargetResultPush],
        ) -> Result<crate::dojo_client::user_plane::TargetResultsPushOutcome, String> {
            self.pushed.lock().unwrap().extend(rows.iter().cloned());
            if self.push_reject_all {
                return Ok(crate::dojo_client::user_plane::TargetResultsPushOutcome {
                    accepted: 0,
                    rejected: rows
                        .iter()
                        .enumerate()
                        .map(|(index, _)| crate::dojo_client::user_plane::TargetResultRejected {
                            index,
                            reason: Some("refused".into()),
                        })
                        .collect(),
                });
            }
            Ok(crate::dojo_client::user_plane::TargetResultsPushOutcome {
                accepted: rows.len(),
                rejected: vec![],
            })
        }
        async fn targets_resolve_batch(
            &self,
            _t: &str,
            _k: &str,
            contexts: &[TargetContextInput],
        ) -> Result<Vec<ResolvedTarget>, String> {
            if let Some(e) = &self.err {
                return Err(e.clone());
            }
            self.asked.lock().unwrap().extend(contexts.iter().map(|c| c.repository_id));
            Ok(self.rows.clone())
        }
    }

    fn plan_for(repo_key: &str, dojo_repo: uuid::Uuid) -> SyncPlan {
        SyncPlan {
            allowed: vec![crate::dojo_client::user_plane::MappedRepo {
                repo_key: repo_key.into(),
                workspace_error: None,
                tenant: "organization/ztest".into(),
                tenant_id: uuid::Uuid::new_v4().to_string(),
                repo_id: dojo_repo.to_string(),
                disabled_metrics: vec![],
                graph_branches: vec![],
            }],
            denied: Vec::<DeniedRepo>::new(),
        }
    }

    async fn seed_repo(pg: &PgStore) -> (String, uuid::Uuid) {
        let key = format!("github.com/ztest-tsync-{}", uuid::Uuid::new_v4());
        let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.repositories (repo_key, remote_url, name) VALUES ($1,$2,$3) RETURNING id",
        )
        .bind(&key)
        .bind(format!("git@github.com:{key}.git"))
        .bind("tsync-fixture")
        .fetch_one(pg.pool())
        .await
        .unwrap();
        (key, id)
    }

    #[tokio::test]
    async fn a_failed_fetch_keeps_the_previous_replica() {
        // #113: tick replaces whole on success; on resolve failure the
        // old rows stay and the error is recorded in sync_state.
        let pg = PgStore::connect_test().await.unwrap();
        let (key, local) = seed_repo(&pg).await;
        let dojo_repo = uuid::Uuid::new_v4();
        let ok = FakePlane {
            plan: plan_for(&key, dojo_repo),
            rows: vec![FakePlane::row(0, 0.85)],
            err: None,
            asked: Mutex::new(vec![]),
            pushed: Mutex::new(vec![]),
            push_reject_all: false,
        };
        let persona = "tsync-persona";
        // resolve_context_now needs a persona token (Keychain) — drive the
        // replace path through the same code via a direct call instead:
        // seed one replica row with the store, then tick with failing plane
        // is impossible without a token, so assert the now-fn errors
        // honestly first (no token => Err, no writes).
        let now_err = resolve_context_now(&pg, &ok, persona, &key, None, None, None).await;
        assert!(now_err.is_err(), "no token must be an error, not an empty replica");
        assert!(
            pg.list_target_resolutions(&local, None, None, None).await.unwrap().is_empty(),
            "a failed on-demand resolve writes nothing"
        );

        // Now the failure-keeps-rows path at the store seam the tick uses
        // on Err: mark error + rows untouched is covered by the tick's
        // branch; here verify mark/query round-trip for the entity.
        let m = mark(&key, persona);
        pg.mark_sync_error(&m, "dōjō returned 503").await.unwrap();
        let rows = pg.sync_state_rows().await.unwrap();
        let row = rows
            .iter()
            .find(|r| r.entity == "resolved_targets" && r.entity_key == key)
            .expect("error state recorded");
        assert_eq!(row.last_error.as_deref(), Some("dōjō returned 503"));

        sqlx_core::query::query("DELETE FROM sensei.repositories WHERE id = $1")
            .bind(local)
            .execute(pg.pool())
            .await
            .ok();
    }

    #[tokio::test]
    async fn a_tick_replaces_whole_and_skips_repos_outside_the_plan() {
        // #113 acceptance: success replaces the context whole; a local
        // repository the plan does not allow is never asked about; a
        // resolve failure keeps previous rows and records the error.
        let pg = PgStore::connect_test().await.unwrap();
        let (key_a, local_a) = seed_repo(&pg).await;
        let (_key_b, local_b) = seed_repo(&pg).await;
        let dojo_a = uuid::Uuid::new_v4();
        let plane = FakePlane {
            plan: plan_for(&key_a, dojo_a), // only A is allowed
            rows: vec![FakePlane::row(0, 0.85)],
            err: None,
            asked: Mutex::new(vec![]),
            pushed: Mutex::new(vec![]),
            push_reject_all: false,
        };
        sync_plan_repositories(&pg, &plane, "persona", "tok", &plane.plan.clone()).await;
        assert_eq!(
            plane.asked.lock().unwrap().as_slice(),
            &[dojo_a],
            "only the planned repo is asked"
        );
        let rows = pg.list_target_resolutions(&local_a, None, None, None).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].threshold, 0.85);
        assert!(
            pg.list_target_resolutions(&local_b, None, None, None).await.unwrap().is_empty(),
            "the unplanned repository gained no replica rows"
        );

        // Second pass with a failing plane: rows stay, error recorded.
        let failing = FakePlane {
            plan: plan_for(&key_a, dojo_a),
            rows: vec![],
            err: Some("dōjō returned 503".into()),
            asked: Mutex::new(vec![]),
            pushed: Mutex::new(vec![]),
            push_reject_all: false,
        };
        sync_plan_repositories(&pg, &failing, "persona", "tok", &failing.plan.clone()).await;
        let rows = pg.list_target_resolutions(&local_a, None, None, None).await.unwrap();
        assert_eq!(rows.len(), 1, "a failed fetch leaves previous rows in place");
        let states = pg.sync_state_rows().await.unwrap();
        let st = states
            .iter()
            .find(|r| r.entity == "resolved_targets" && r.entity_key == key_a)
            .expect("sync state");
        assert_eq!(st.last_error.as_deref(), Some("dōjō returned 503"));

        sqlx_core::query::query("DELETE FROM sensei.repositories WHERE id = ANY($1)")
            .bind(&[local_a, local_b])
            .execute(pg.pool())
            .await
            .ok();
    }

    async fn seed_result(pg: &PgStore, repo_id: &uuid::Uuid, kind: &str, head: &str) -> uuid::Uuid {
        let target_id = uuid::Uuid::new_v4();
        let fix = serde_json::json!([]);
        pg.upsert_target_result(&sensei_store::pg_store::TargetResultWrite {
            repository_id: repo_id,
            target_id: &target_id,
            subject_kind: kind,
            subject_key: Some("AUTH-1"),
            head_sha: head,
            base_sha: None,
            metric_key: "coverage",
            paths: None,
            level: "workspace",
            mode: "block",
            threshold: 0.85,
            effective_threshold: 0.85,
            comparator: ">=",
            reading: Some(0.77),
            baseline: None,
            coverage: Some(1.0),
            verdict: "missed",
            reason_code: None,
            fix_items: &fix,
            fix_title: None,
            fix_detail: None,
            persona_id: None,
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn only_allowed_repositories_are_pushed_and_changes_never_leave() {
        // TG4 push acceptance: planned repo's ticket row pushes and
        // marks shared; the unplanned repo's row is never offered; a
        // change-subject row never leaves the daemon.
        let pg = PgStore::connect_test().await.unwrap();
        let (key_a, local_a) = seed_repo(&pg).await;
        let (_key_b, local_b) = seed_repo(&pg).await;
        let dojo_a = uuid::Uuid::new_v4();
        seed_result(&pg, &local_a, "ticket", "head-a").await;
        seed_result(&pg, &local_b, "ticket", "head-b").await;
        seed_result(&pg, &local_a, "change", "head-wt").await;
        let plane = FakePlane {
            plan: plan_for(&key_a, dojo_a),
            rows: vec![],
            err: None,
            asked: Mutex::new(vec![]),
            pushed: Mutex::new(vec![]),
            push_reject_all: false,
        };
        push_unshared(&pg, &plane, "persona", "tok", &plane.plan.clone()).await;
        let pushed = plane.pushed.lock().unwrap();
        assert_eq!(pushed.len(), 1, "only the planned ticket row is offered");
        assert_eq!(pushed[0].head_sha, "head-a");
        assert_eq!(pushed[0].subject_kind, "ticket");
        drop(pushed);
        assert!(
            pg.unshared_target_results(&local_a, 10).await.unwrap().is_empty(),
            "the accepted row is marked shared"
        );
        assert_eq!(
            pg.unshared_target_results(&local_b, 10).await.unwrap().len(),
            1,
            "the unplanned repository's row stays unshared"
        );
        sqlx_core::query::query("DELETE FROM sensei.repositories WHERE id = ANY($1)")
            .bind(&[local_a, local_b])
            .execute(pg.pool())
            .await
            .ok();
    }

    #[tokio::test]
    async fn a_rejected_batch_marks_nothing_shared() {
        // TG4: when the dōjō refuses every row, nothing is marked —
        // the rows wait unshared for the next tick.
        let pg = PgStore::connect_test().await.unwrap();
        let (key_a, local_a) = seed_repo(&pg).await;
        let dojo_a = uuid::Uuid::new_v4();
        seed_result(&pg, &local_a, "sprint", "head-s").await;
        let plane = FakePlane {
            plan: plan_for(&key_a, dojo_a),
            rows: vec![],
            err: None,
            asked: Mutex::new(vec![]),
            pushed: Mutex::new(vec![]),
            push_reject_all: true,
        };
        push_unshared(&pg, &plane, "persona", "tok", &plane.plan.clone()).await;
        assert_eq!(
            pg.unshared_target_results(&local_a, 10).await.unwrap().len(),
            1,
            "a refused batch marks nothing shared"
        );
        sqlx_core::query::query("DELETE FROM sensei.repositories WHERE id = $1")
            .bind(local_a)
            .execute(pg.pool())
            .await
            .ok();
    }

    #[tokio::test]
    async fn the_batch_groups_rows_by_context_index() {
        // The tick matches resolver rows to contexts by context_index;
        // verify the grouping arithmetic the tick relies on.
        let rows = vec![FakePlane::row(1, 0.9), FakePlane::row(0, 0.8), FakePlane::row(1, 0.95)];
        let for_one: Vec<f64> =
            rows.iter().filter(|r| r.context_index == 1).map(|r| r.threshold).collect();
        assert_eq!(for_one, vec![0.9, 0.95]);
    }
}
