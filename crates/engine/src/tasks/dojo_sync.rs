//! What the daemon does when the `dojo_sync` schedule fires.
//!
//! The first task with no bespoke worker: no ticker, no interval constant, no
//! `dojo_sync_scheduler` module. `main` hands this `tick` to
//! [`crate::tasks::ticker::run_scheduled`] and the cadence lives in
//! `sensei.schedules` like every other worker's. That is the whole point of
//! docs/spec/daemon/schedules.md step 5 — adding a scheduled task is now a row, a
//! registry entry and a `tick()`.
//!
//! # What one pass does
//!
//! ```text
//! for each persona that has signed in:            PgStore::signed_in_personas
//!     token = live access token                   skip this persona on failure
//!     offered = every CLONED repo with a repo_key the offer set, §8a
//!     POST /v1/you/repositories                   identity: which tenant?
//!         store tenant_id per repo                D2
//!         log unmapped[]                          D6
//!     GET  /v1/you/sync/plan                      may_share AND elected
//!         on failure: record and skip the persona D7
//!     POST /v1/you/metrics                        push the rows the plan allows
//!         mark shared_at ONLY if the whole batch landed  the re-push watermark
//! ```
//!
//! # Who decides that a repository syncs
//!
//! Two questions, not one (`docs/history/requirements/repository-sharing.md`):
//! **entitlement** — may it? — and **election** — did whoever holds authority
//! choose it? The dōjō answers both, in `dojo.all_my_repositories`, and hands the
//! daemon the conjunction as `plan.allowed`.
//!
//! The daemon's own gate 1 (`sensei.repositories.visibility = 'shared'`) used to
//! filter what was OFFERED. It no longer does, because authority is not always the
//! user's: an organization's private code is elected by the organization, and that
//! has no local representation the daemon could test. What bounds the disclosure
//! instead is the CLONE — `sensei.repositories` comes from the scanner, so
//! belonging to an org whose code is not on this machine discloses nothing.
//!
//! Stated plainly, because it narrows a promise: *"nothing leaves the machine
//! without local consent"* is now *"nothing leaves the machine without local
//! consent, or an organization's mandate on that organization's own private
//! code"*.
//!
//! # User-scoped rows
//!
//! **A user-scoped row leaves only when it is provably the signed-in person's**
//! (#240): a row with no identity — this machine's own session metric — when the
//! persona is the only signed-in one that elected the repository, or a row whose
//! author address the persona CLAIMED (verified by GitHub at sign-in). An
//! unverified `git` address proves nothing and a colleague's never travels; both
//! are held back, counted, and logged. The dōjō stamps the person from the
//! session, never from the row.
//!
//! # Not here yet
//!
//! Per-repo governance pull (D3).

use std::sync::Arc;

use crate::dojo::memberships::NewConnection;
use crate::dojo_client::dojo_auth;
use crate::dojo_client::live_session::{AuthError, live_access_token};
use crate::dojo_client::settings::dojo_url;
use crate::dojo_client::user_plane::{
    self, HttpUserPlane, MyMembership, RepoInput, RepoWorkspaceInput, UserPlane,
};
use sensei_store::pg_store::PgStore;
use sensei_store::pg_store::sync::{
    NewWorkspaceProposal, RepositoryVerdict, RepositoryVerdictState, SyncMark,
};

/// How many repositories one pass will offer for registration at a time.
///
/// Since §8a this bounds the CLONE set, not the elected subset, so it is roughly
/// two orders of magnitude closer to biting. `offerable_repositories` orders the
/// window so it stays a throughput bound rather than a ceiling.
const REGISTER_LIMIT: i64 = 500;

/// How many metric rows one pass will push. The dōjō caps a batch at 1000; the
/// daemon pages rather than sending an unbounded body, because a memory profile
/// set by the client is not a decision a client gets to make.
const PUSH_LIMIT: i64 = 500;

/// Reason codes that a fresh capture can actually resolve.
///
/// Kept as a list rather than a substring test: `forge_visibility_unknown` and
/// `forge_visibility_stale` are the two the dōjō emits for "nobody has asked the
/// forge lately", and a prefix match would silently adopt any future
/// `forge_visibility_*` code whose remedy is NOT a re-capture.
const CAPTURE_FIXES: [&str; 2] = ["forge_visibility_unknown", "forge_visibility_stale"];

/// Should this pass ask the dōjō to re-read forge visibility?
///
/// The dōjō captures visibility at SIGN-IN, but repositories keep registering
/// through this task — so a repo cloned afterwards is denied for want of an
/// answer nobody is going to ask for, and the remedy shown to the user is "sign
/// in again". The daemon holds the forge token, so it can ask instead.
///
/// Deliberately narrow. Every other denial — subscription, seat, election — is a
/// decision the forge cannot change, and re-capturing on those would be a
/// standing per-minute call to GitHub that could not move the verdict.
fn needs_forge_capture(denied: &[crate::dojo_client::user_plane::DeniedRepo]) -> bool {
    denied.iter().any(|d| CAPTURE_FIXES.contains(&d.reason.as_str()))
}

/// How often the dōjō re-mirrors a member's repository roles from their forge
/// token (#307 A2d). Sign-in mirrors too; this keeps a permission change on the
/// forge from waiting for the next sign-in.
const ROLE_MIRROR_EVERY: chrono::TimeDelta = chrono::TimeDelta::hours(6);

/// The `sensei.sync_entity` value the forge mirror is recorded against, keyed on
/// the persona's keychain slot.
const MIRROR_ENTITY: &str = "forge_mirror";

/// Whether the forge mirror is due: never attempted, or last ATTEMPTED at least
/// [`ROLE_MIRROR_EVERY`] ago. Keyed on the attempt, not the success, so a mirror
/// that keeps failing waits its interval instead of re-reading the forge every
/// cycle. Pure.
fn role_mirror_due(
    last_attempt: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    last_attempt.is_none_or(|t| now - t >= ROLE_MIRROR_EVERY)
}

/// Ask the dōjō to re-mirror this member's repository roles when it is due, and
/// record the outcome — the dōjō's own reason when it could not. Best-effort: it
/// never fails the cycle, but it is never silent either.
async fn refresh_role_mirror(pg: &PgStore, persona: &str, token: &str, plane: &dyn UserPlane) {
    let mark = SyncMark { entity: MIRROR_ENTITY, key: persona, direction: "pull", persona };
    let last = match pg.sync_attempted_at(&mark).await {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(persona, error = %e, "dojo_sync: could not read when roles were last mirrored");
            return;
        }
    };
    if !role_mirror_due(last, chrono::Utc::now()) {
        return;
    }
    let outcome = match forge_token_for(persona).await {
        Ok(provider) => plane
            .provision(token, &provider)
            .await
            .and_then(|o| crate::dojo_client::user_plane::mirror_verdict(&o)),
        Err(e) => Err(format!("no forge token to mirror roles with: {e}")),
    };
    let recorded = match outcome {
        Ok((tenants, repositories)) => {
            tracing::info!(persona, tenants, repositories, "dojo_sync: mirrored repository roles");
            pg.mark_synced(&mark, None).await
        }
        Err(e) => {
            tracing::warn!(persona, error = %e, "dojo_sync: repository roles not mirrored");
            pg.mark_sync_error(&mark, &e).await
        }
    };
    if let Err(e) = recorded {
        tracing::warn!(persona, error = %e, "dojo_sync: could not record the role mirror");
    }
}

/// The `sensei.sync_entity` value a whole-cycle plan fetch is recorded against.
/// Keyed on the persona's KEYCHAIN SLOT (`personas.session_slot`), so two personas'
/// failures stay distinguishable — never the label, which a sign-in rewrites.
const PLAN_ENTITY: &str = "dojo_sync_plan";

/// One pass of the dōjō sync cycle, for every signed-in persona.
///
/// Returns `Err` only when the pass could not be attempted at all (the persona
/// list could not be read). A persona that individually fails is logged and
/// skipped: one expired session must not stall the others, which is the failure
/// D1 exists to prevent.
pub async fn tick(
    pg: Arc<PgStore>,
    trackers: Arc<crate::tracker::runtime::TrackerRuntime>,
    tx: &tokio::sync::broadcast::Sender<sensei_model::model::task::progress::TaskEvent>,
    toggles: std::sync::Arc<crate::toggles::ToggleState>,
    key: ed25519_dalek::VerifyingKey,
) -> Result<(), String> {
    // Once: backfill props.authored_at onto per-commit user rows pushed before
    // the key existed, so the next pushes carry it. A failure retries on the
    // next tick; it never fails the pass.
    match pg.backfill_push_authored_at_once().await {
        Ok(0) => {}
        Ok(n) => tracing::info!(n, "dojo_sync: backfilled push authored_at once"),
        Err(e) => tracing::warn!(error = %e, "dojo_sync: authored_at backfill failed"),
    }
    let personas = pg.signed_in_personas().await?;
    run_pass(&pg, &trackers, tx, personas, &toggles, &key).await
}

/// One sync pass over an explicit persona list: wave totals up front, one
/// stage per persona per phase, and a terminal wave event at the end — so a
/// follower sees the pass live instead of polling sync rows. Split from
/// `tick` so tests drive it with fake personas (no Keychain entries, so
/// token lookup fails deterministically and each persona is skipped, never
/// run).
async fn run_pass(
    pg: &Arc<PgStore>,
    trackers: &Arc<crate::tracker::runtime::TrackerRuntime>,
    tx: &tokio::sync::broadcast::Sender<sensei_model::model::task::progress::TaskEvent>,
    personas: Vec<String>,
    toggles: &std::sync::Arc<crate::toggles::ToggleState>,
    key: &ed25519_dalek::VerifyingKey,
) -> Result<(), String> {
    use sensei_model::model::task::progress::{StageEvents, TaskEvent};
    let events = StageEvents::to(tx);
    let pass = uuid::Uuid::new_v4().to_string();
    let total = personas.len();
    let _ = tx.send(TaskEvent::WaveTotals {
        wave: "sync".into(),
        key: pass.clone(),
        total: total as u64,
        repaired: None,
    });
    crate::tasks::progress::open_wave(pg, "sync", &pass, None, total as u64).await;
    if personas.is_empty() {
        tracing::debug!("dojo_sync: no signed-in personas");
        let _ = tx.send(TaskEvent::WaveDone {
            wave: "sync".into(),
            key: pass.clone(),
            settled: 0,
            total: 0,
        });
        crate::tasks::progress::close_wave(pg, "sync", &pass, 0, 0).await;
        return Ok(());
    }

    let plane = HttpUserPlane { dojo_url: dojo_url() };
    let mut failures = Vec::new();

    // Plan EVERY persona before pushing any: a row with no identity is the
    // machine's own session metric, and it is a persona's only when no other
    // signed-in persona elected the same repository (#240).
    let mut planned = Vec::new();
    for persona in &personas {
        // The plan stage covers token resolution too: without a token there
        // is nothing to plan, and a separate token stage would double the
        // frames for a distinction no follower acts on.
        let stage = events.begin("sync_plan", persona);
        let outcome = match persona_token(persona).await {
            Ok(token) => {
                // The glyph choice (#133) syncs for every persona with a
                // session, with repositories or without; a failure is logged,
                // never a failed persona.
                if let Err(e) = crate::dojo_client::glyph_sync::sync(pg, &token, &plane).await {
                    tracing::warn!(persona, error = %e, "dojo_sync: glyph choice not synced");
                }
                plan_persona(pg, persona, &token, &plane, toggles, key)
                    .await
                    .map(|p| p.map(|p| (token, p)))
            }
            Err(e) => {
                // A refused credential is connection health `error`
                // (#582); transient failures write nothing and the last
                // settled status stands.
                if e.needs_sign_in() {
                    stamp_persona_sync_status(pg, persona, "error", false).await;
                }
                Err(token_failure(e))
            }
        };
        match outcome {
            Ok(Some((token, p))) => {
                stage.completed(1);
                planned.push((persona.clone(), token, p));
            }
            Ok(None) => {
                stamp_persona_sync_status(pg, persona, "healthy", true).await;
                stage.completed(0);
            }
            Err(e) => {
                tracing::warn!(persona, error = %e, "dojo_sync: persona skipped");
                stage.failed(&e);
                failures.push(format!("{persona}: {e}"));
            }
        }
    }
    let plans: Vec<(String, user_plane::SyncPlan)> =
        planned.iter().map(|(who, _, p)| (who.clone(), p.plan.clone())).collect();
    let mut exclusive = exclusive_repos(&plans);
    // Each board's facts are the same for every persona: built once, under its
    // tracker's lock (tracker-delivery-metrics D3).
    let boards = if planned.is_empty() {
        Ok(super::dojo_delivery::Boards::default())
    } else {
        super::dojo_delivery::build_boards(pg, &trackers.locks, chrono::Utc::now()).await
    };
    for (persona, token, p) in &planned {
        let stage = events.begin("sync_push", persona);
        let mine = exclusive.remove(persona).unwrap_or_default();
        match push_planned(pg, persona, token, &plane, p, &mine, &boards).await {
            Ok(()) => stage.completed(1),
            Err(e) => {
                tracing::warn!(persona, error = %e, "dojo_sync: persona skipped");
                stage.failed(&e);
                failures.push(format!("{persona}: {e}"));
            }
        }
    }
    let settled = (total - failures.len()) as u64;
    let _ = tx.send(TaskEvent::WaveDone {
        wave: "sync".into(),
        key: pass.clone(),
        settled,
        total: total as u64,
    });
    crate::tasks::progress::close_wave(pg, "sync", &pass, settled, total as u64).await;
    // A pass where EVERY persona failed is not a success. `run_scheduled` records
    // this return value as the schedule's `last_ok`, so swallowing it printed a
    // green worker over a cycle that moved nothing — the exact false report
    // observed live (plan rows 0, shared 0, last_ok = true). A PARTIAL failure
    // still returns Ok: D1's whole point is that one expired session must not
    // stall the others, and the survivors did work.
    if failures.len() >= total {
        return Err(format!("all {total} personas failed: {}", failures.join("; ")));
    }
    Ok(())
}

/// The persona's live access token.
///
/// Separate from the cycle so the cycle is reachable in a test: token resolution
/// needs the real Keychain, and everything after it does not.
pub(crate) async fn persona_token(persona: &str) -> Result<String, AuthError> {
    live_access_token(persona).await
}

/// Why a persona has no usable token, as the pass reports it. Distinguished
/// rather than collapsed: "sign in again" is worth saying out loud, a network
/// blip is not worth saying at all.
fn token_failure(e: AuthError) -> String {
    let needs_sign_in = e.needs_sign_in();
    match e {
        AuthError::SignedOut => "no stored session".to_string(),
        AuthError::Rejected(d) => format!("session rejected, sign in again: {d}"),
        AuthError::Unreachable(d) if !needs_sign_in => {
            format!("dōjō unreachable, session kept: {d}")
        }
        AuthError::Unreachable(d) => d,
        AuthError::CredentialUnreadable(d) => format!("stored session unreadable: {d}"),
        AuthError::MintedElsewhere { minted, current } => {
            format!("session minted elsewhere, sign in again: {minted} vs {current}")
        }
        AuthError::Unattributed { current } => {
            format!("legacy session, sign in again: {current}")
        }
    }
}

/// Join every dōjō membership the persona holding `slot` belongs to (#236 step
/// 4e): signing in is joining. A listed membership this machine lacks becomes a
/// local one — held to the same rules a connection always was
/// ([`NewConnection::validated`]) — at `registry_url`, the dōjō that issued the
/// session; an unbound local one is bound. Returns how many it joined or bound;
/// a list it could not read is an `Err`, never "you belong to nothing".
pub async fn join_memberships(
    pg: &PgStore,
    slot: &str,
    token: &str,
    plane: &dyn UserPlane,
    registry_url: &str,
    toggles: &std::sync::Arc<crate::toggles::ToggleState>,
    key: &ed25519_dalek::VerifyingKey,
) -> Result<usize, String> {
    let persona = pg
        .persona_id_for_slot(slot)
        .await?
        .ok_or_else(|| format!("no persona holds session slot {slot}"))?;
    let mut joined = 0;
    for m in &plane.my_memberships(token).await? {
        match pg.get_dojo_membership(&m.id).await? {
            Some(local) if local.persona.is_some() => continue,
            Some(_) => {}
            None => {
                crate::dojo::memberships::register(pg, connection_of(m, registry_url)?).await?;
            }
        }
        pg.set_membership_persona(&m.id, &persona).await?;
        refresh_tenant_overrides(pg, plane, token, &m.tenant_key, toggles, key).await;
        joined += 1;
    }
    if joined > 0 {
        tracing::info!(persona = slot, joined, "dojo_sync: memberships joined");
    }
    Ok(joined)
}

/// Fetch the persona's dōjō-detected workspace suggestions and persist
/// the new ones as local proposals (#19 phase 2.3). Failures are `Err`
/// for the caller to log: a dōjō that cannot answer suggestions yet
/// (the endpoint ships with the dōjō service), a transport fault, or a
/// group whose timestamp does not parse. Signature dedupe in the store
/// makes re-fetches and decided groups converge (a dismissed group is
/// never resurrected).
async fn fetch_suggestion_proposals(
    pg: &PgStore,
    persona: &str,
    token: &str,
    plane: &dyn UserPlane,
) -> Result<(), String> {
    let groups =
        plane.my_suggestions(token).await.map_err(|e| format!("suggestions fetch: {e}"))?;
    if groups.is_empty() {
        return Ok(());
    }
    let mut proposals = Vec::with_capacity(groups.len());
    for g in &groups {
        let last_activity_at = match &g.last_activity_at {
            None => None,
            Some(s) => Some(
                chrono::DateTime::parse_from_rfc3339(s)
                    .map_err(|e| {
                        format!(
                            "suggestion (owner={}): unparseable last_activity_at {s:?}: {e}",
                            g.owner
                        )
                    })?
                    .with_timezone(&chrono::Utc),
            ),
        };
        proposals.push(NewWorkspaceProposal {
            signature: g.signature(),
            owner: g.owner.clone(),
            provider: g.provider.clone(),
            repo_keys: g.repo_keys.clone(),
            active_repos: g.active_repos.min(i32::MAX as u32) as i32,
            last_activity_at,
        });
    }
    let inserted = pg
        .upsert_workspace_proposals(&proposals)
        .await
        .map_err(|e| format!("storing proposals: {e}"))?;
    if inserted > 0 {
        tracing::info!(persona, inserted, "dojo_sync: workspace proposals fetched");
    }
    Ok(())
}

/// Fetch one tenant's signed overrides and layer them over the manifest
/// states (#549 early access). Best-effort by design: any failure (fetch,
/// tenant mismatch, bad signature, expired) is logged and skipped — sync
/// must never fail, and the manifest stands alone, when push-down is down.
async fn refresh_tenant_overrides(
    pg: &PgStore,
    plane: &dyn UserPlane,
    token: &str,
    tenant_key: &str,
    toggles: &std::sync::Arc<crate::toggles::ToggleState>,
    key: &ed25519_dalek::VerifyingKey,
) {
    let blob = match plane.toggle_overrides(token, tenant_key).await {
        Ok(b) if b.trim().is_empty() => return,
        Ok(b) => b,
        Err(e) => return log_refresh_skip(tenant_key, &e),
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    match crate::toggles::verify_overrides(&blob, key, now) {
        Ok((tenant, modules)) if tenant == tenant_key => {
            if !modules.is_empty() {
                tracing::info!(
                    tenant = tenant_key,
                    n = modules.len(),
                    "toggles: applied tenant overrides"
                );
            }
            toggles.apply_overrides(&modules);
            store_pushed_blob(pg, tenant_key, &blob).await;
        }
        Ok((tenant, _)) => {
            tracing::warn!(want = tenant_key, got = tenant, "toggles: overrides tenant mismatch");
        }
        Err(e) => {
            tracing::warn!(error = %e, tenant = tenant_key, "toggles: overrides rejected");
        }
    }
}

/// File a verified blob under its tenant for the offline restore
/// (last-known-good). Best-effort: a store failure is logged and the
/// in-memory apply stands — sync must never fail for persistence.
async fn store_pushed_blob(pg: &PgStore, tenant_key: &str, blob: &str) {
    let mut map: std::collections::BTreeMap<String, String> =
        match pg.get_config(crate::toggles::PUSHED_OVERRIDES_KEY).await {
            Ok(Some(text)) => serde_json::from_str(&text).unwrap_or_else(|e| {
                tracing::warn!(error = %e, "toggles: stored push-down map corrupt — starting over");
                std::collections::BTreeMap::new()
            }),
            _ => std::collections::BTreeMap::new(),
        };
    map.insert(tenant_key.to_string(), blob.to_string());
    let text = serde_json::to_string(&map).unwrap_or_default();
    if let Err(e) = pg.set_config(crate::toggles::PUSHED_OVERRIDES_KEY, &text).await {
        tracing::warn!(error = %e, tenant = tenant_key, "toggles: pushed blob store failed");
    }
}

/// Record a skipped overrides refresh. A named action, never a silent
/// literal: push-down is best-effort (the manifest stands alone), but the
/// skip is always said, so a chronically dark tenant is diagnosable.
fn log_refresh_skip(tenant_key: &str, error: &str) {
    tracing::debug!(tenant = tenant_key, error, "toggles: overrides fetch failed");
}

/// A listed membership as the local connection it becomes. Pure.
fn connection_of(m: &MyMembership, registry_url: &str) -> Result<NewConnection, String> {
    NewConnection::validated(
        m.id,
        registry_url.to_string(),
        m.tenant_key.clone(),
        crate::dojo::memberships::derive_dojo_url(registry_url, &m.tenant_key),
        &m.kind,
        &m.org_slugs,
        &m.role,
        &m.authenticated_via,
        &m.attribution_default,
        // sync_status has no producer (see dojo_memberships.sync_status).
        "authenticating",
    )
    .map_err(|e| format!("membership {} cannot be joined: {e}", m.id))
}

/// Whether a user-plane failure is the dōjō refusing the CREDENTIAL itself.
///
/// Reuses `dojo_auth`'s classifier rather than matching on message text here.
/// That classifier already parsed this exact shape — `user_plane`'s errors begin
/// "dōjō returned {status} for the {what}" — but it had exactly ONE call site in
/// the workspace, the refresh leg. So a 401 or 403 from `/v1/you/*` was recorded
/// indistinguishably from a 500: the session was kept, nothing said "sign in
/// again", and the daemon re-sent into the same refusal every 60s forever.
///
/// Narrow on purpose. Only 401/403 are the server's verdict on the credential;
/// telling a user to re-authenticate over a 5xx sends them to fix an outage they
/// did not cause.
fn refuses_the_session(error: &str) -> bool {
    dojo_auth::status_of(error).is_some_and(dojo_auth::is_rejection)
}

/// Record a user-plane failure against every row it bears on, and return the
/// message.
///
/// One place for the two obligations that were previously applied unevenly:
///
/// - **Record it.** Without a row a failed cycle is indistinguishable from a
///   cycle with nothing to do. Registration had no such row at all.
/// - **Classify it.** A refusal names its remedy; a fault does not pretend to.
///
/// Stamp every membership bound to `persona` with a sync status (#582),
/// best-effort per row: a failed stamp never fails the cycle — the next
/// cycle re-stamps. `persona_memberships` names rows `id:tenant_key`.
async fn stamp_persona_sync_status(pg: &PgStore, persona: &str, status: &str, heartbeat: bool) {
    let joined = persona_memberships(pg, persona).await.unwrap_or_else(|e| {
        tracing::warn!(persona, error = %e, "dojo_sync: memberships unreadable for sync_status stamp");
        Vec::new()
    });
    for entry in &joined {
        let Some((id_str, _)) = entry.split_once(':') else {
            tracing::warn!(persona, entry, "dojo_sync: unparseable membership entry");
            continue;
        };
        let Ok(mid) = uuid::Uuid::parse_str(id_str) else {
            tracing::warn!(persona, entry, "dojo_sync: unparseable membership id");
            continue;
        };
        if let Err(e) = crate::dojo::memberships::set_sync_status(pg, &mid, status, heartbeat).await
        {
            tracing::warn!(persona, membership = %mid, error = %e, "dojo_sync: sync_status stamp failed");
        }
    }
}

/// Takes MARKS rather than one mark because the cycle's three network calls are
/// scoped differently: registration and the plan are per persona, the push is
/// per repository in the batch. The push previously kept its own recording loop
/// and so was the one site that never classified — the same 403 named its remedy
/// on two screens and read as an unexplained fault on the third.
///
/// The bookkeeping write is deliberately NOT `?`: a failed `sync_state` write
/// must not replace the real error with itself, which would report a storage
/// problem where the dōjō gave a perfectly clear answer.
async fn record_plane_failure(
    pg: &PgStore,
    marks: &[SyncMark<'_>],
    persona: &str,
    what: &str,
    error: String,
) -> String {
    let message = match refuses_the_session(&error) {
        true => {
            tracing::error!(persona, what, error = %error,
                            "dojo_sync: the dōjō refused this session — it will not recover on its own");
            // Connection health (#582): a credential refusal at ANY stage
            // is `error`, overwriting a same-cycle `healthy` stamp.
            stamp_persona_sync_status(pg, persona, "error", false).await;
            format!("sign in again — {error}")
        }
        false => error,
    };
    for mark in marks {
        if let Err(be) = pg.mark_sync_error(mark, &message).await {
            tracing::warn!(persona, what, key = mark.key, error = %be,
                           "dojo_sync: could not record the failure");
        }
    }
    message
}

/// One persona's cycle, with the credential and the transport handed in.
async fn plan_persona(
    pg: &PgStore,
    persona: &str,
    token: &str,
    plane: &dyn UserPlane,
    toggles: &std::sync::Arc<crate::toggles::ToggleState>,
    key: &ed25519_dalek::VerifyingKey,
) -> Result<Option<Planned>, String> {
    // #236 step 4e: join every dōjō this persona belongs to, so its tenant
    // calls present this session. A failure here leaves the memberships for the
    // next pass and does not stop the cycle — but it is said, never swallowed.
    if let Err(e) = join_memberships(pg, persona, token, plane, &dojo_url(), toggles, key).await {
        tracing::warn!(persona, error = %e, "dojo_sync: joining memberships skipped");
    }

    // #19 2.3: pull this persona's dōjō-detected workspace suggestions
    // into local proposals. Best-effort like the overrides refresh: a
    // dōjō that cannot answer suggestions yet (the endpoint ships with
    // the dōjō service) must not fail the cycle — the failure is logged
    // here and the proposals already held stand unchanged.
    if let Err(e) = fetch_suggestion_proposals(pg, persona, token, plane).await {
        tracing::warn!(persona, error = %e, "dojo_sync: suggestions skipped");
    }

    // #307 A2d: keep the member's repository roles current with the forge.
    refresh_role_mirror(pg, persona, token, plane).await;

    // THE OFFER SET (§8a, finding B1): every locally-scanned repository with a
    // `repo_key` — what the user CLONED — and NOT gate 1's subset.
    //
    // This used to be `shared_repositories`, and the early return below then fired
    // for a new employee whose only repository is the org-mandated private one:
    // nothing locally elected, so the pass returned before register, before the
    // plan, before any push, and the mandate was unreachable for exactly the
    // population it serves. The daemon holds no local fact that says "this one is
    // mandated" — only the plan does — so it must ask FIRST and filter after.
    //
    // What bounds the disclosure is the CLONE. `sensei.repositories` is populated
    // by the scanner, never by a forge listing, so this is what the user actually
    // works on; membership of an org whose code is not on this machine discloses
    // nothing.
    //
    // This comment used to end "Gate 1 has not been discarded — it moved to the
    // push, below." That is NOT true of the current code and is contradicted
    // twelve lines into `push_allowed`, which says `sensei.repositories
    // .visibility` is "deliberately NOT re-tested here or in the query".
    // `shared_repositories` — the function that applies gate 1 — has zero
    // production callers; every call site is inside a `#[cfg(test)]` module. So
    // local visibility gates nothing today, for user-authority repositories as
    // well as org-mandated ones. Whether the dōjō election is intended to
    // supersede the local column, or the SQL term must be restored, is an open
    // question for the user — recorded rather than silently decided here.
    let offered = pg.offerable_repositories(REGISTER_LIMIT).await?;
    if offered.is_empty() {
        tracing::debug!(persona, "dojo_sync: no cloned repository has a cross-install identity");
        return Ok(None);
    }

    // The mark is taken BEFORE the first network call, not just before the plan.
    // Registration is the first thing that talks to the dōjō, so a `?` here
    // aborted the persona before any `mark_sync_error` could run — leaving the
    // row from the last good pass reading `synced` while nothing worked. That is
    // the exact failure the plan row exists to prevent, and it was unguarded for
    // the call that fails FIRST when a dōjō is down. Tracked-branch seeding
    // (ls-remote) is a network call too, so the mark precedes it (#19 1.5).
    let mark = SyncMark { entity: PLAN_ENTITY, key: persona, direction: "pull", persona };

    let mut inputs: Vec<RepoInput<'_>> = Vec::with_capacity(offered.len());
    for r in &offered {
        // Seed + carry the daemon-owned tracked set (#19 1.5): the dōjō
        // echoes acceptance in the plan, it never originates branches.
        let tracked_branches = match ensure_tracked_branches(pg, &r.repo_key).await {
            Ok(b) => b,
            Err(e) => {
                return Err(record_plane_failure(
                    pg,
                    std::slice::from_ref(&mark),
                    persona,
                    "tracked-branch seeding",
                    e,
                )
                .await);
            }
        };
        inputs.push(RepoInput {
            repo_key: &r.repo_key,
            remote_url: r.remote_url.as_deref(),
            name: &r.name,
            // The repository's sensei workspace, so the dōjō files it there (#299).
            workspace: r
                .workspace
                .as_ref()
                .map(|p| RepoWorkspaceInput { slug: &p.slug, name: &p.name }),
            tracked_branches,
        });
    }

    let registered = register_offer(pg, persona, token, plane, &inputs, &mark).await?;

    let plan = match plane.sync_plan(token).await {
        Ok(p) => p,
        Err(e) => {
            return Err(record_plane_failure(
                pg,
                std::slice::from_ref(&mark),
                persona,
                "sync plan",
                e,
            )
            .await);
        }
    };
    for d in &plan.denied {
        tracing::info!(
            persona,
            repo = d.repo_key,
            tenant = d.tenant,
            reason = d.reason,
            "dojo_sync: repository not permitted to sync"
        );
    }

    // SELF-HEAL the one denial the daemon can answer itself.
    //
    // The dōjō captures forge visibility at SIGN-IN, but repositories keep
    // registering through this task — so anything cloned afterwards is refused
    // for want of an answer nobody is going to ask for, and the remedy the user
    // is shown is "sign in again". Observed live: four of five registered
    // repositories sat at `forge_visibility_unknown`, the private one included.
    //
    // The daemon holds the forge token, so it asks and re-reads the verdict.
    // Best-effort throughout: a capture failure leaves the denial standing and
    // this pass proceeds with the plan it already has, because a repository that
    // cannot be captured is exactly one that must not sync.
    let plan = if needs_forge_capture(&plan.denied) {
        match forge_token_for(persona).await {
            Ok(provider) => {
                match recapture_and_replan(persona, token, &provider, plane, plan).await {
                    Ok(p) => p,
                    Err((e, kept)) => {
                        tracing::warn!(persona, error = %e,
                                   "dojo_sync: could not refresh forge visibility; keeping the current plan");
                        kept
                    }
                }
            }
            Err(e) => {
                // Nothing to ask WITH. Not a pass failure: the denial simply
                // stands, which is the safe direction.
                tracing::info!(persona, error = %e,
                               "dojo_sync: no forge token, so visibility stays uncaptured");
                plan
            }
        }
    } else {
        plan
    };

    // THE VERDICT (G1): every repository the dōjō answered about gets one row
    // under `repository` — synced, skipped with why, or partial where the
    // workspace filing failed. Read AFTER the recapture rebind above, because
    // a denial's reason changes across it; written as one batched upsert, so
    // the whole offer set costs one statement, not one round trip per row.
    //
    // Three things are deliberately NOT written. A deliberate refusal is
    // `skipped`, never `error`: only one of those is a problem, and the other
    // would cry wolf about every private repository. A mapped repository the
    // plan mentions in neither `allowed` nor `denied` gets no row from the
    // mapped branch — a silent plan is not a verdict, and writing one would
    // fabricate a refusal. And an unmapped answer for a repository the mapped
    // branch already decided is dropped: one batch holding two entries for one
    // row makes Postgres reject the whole pass, and every pass after while
    // the dōjō answers like that — stopping metrics and graphs too. The
    // mapped branch decides first, so a denial or a sync from the fresher
    // plan wins over the registration's stale half.
    let denied_by_key: std::collections::HashMap<&str, &str> =
        plan.denied.iter().map(|d| (d.repo_key.as_str(), d.reason.as_str())).collect();
    let allowed: std::collections::HashSet<&str> =
        plan.allowed.iter().map(|a| a.repo_key.as_str()).collect();
    let mut verdicts: Vec<RepositoryVerdict> =
        Vec::with_capacity(registered.mapped.len() + registered.unmapped.len());
    let mut decided: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for m in &registered.mapped {
        let key = m.repo_key.as_str();
        if decided.contains(key) {
            continue;
        }
        let verdict = if let Some(reason) = denied_by_key.get(key) {
            Some(RepositoryVerdict {
                repo_key: &m.repo_key,
                state: RepositoryVerdictState::Skipped,
                detail: Some(format!("denied:{reason}")),
            })
        } else if let Some(error) = &m.workspace_error {
            Some(RepositoryVerdict {
                repo_key: &m.repo_key,
                state: RepositoryVerdictState::Partial,
                detail: Some(error.clone()),
            })
        } else if allowed.contains(key) {
            Some(RepositoryVerdict {
                repo_key: &m.repo_key,
                state: RepositoryVerdictState::Synced,
                detail: None,
            })
        } else {
            None
        };
        if let Some(v) = verdict {
            decided.insert(key);
            verdicts.push(v);
        }
    }
    for u in &registered.unmapped {
        let key = u.repo_key.as_str();
        if decided.contains(key) {
            continue;
        }
        // The plan is fresher than the registration: a repository denied but
        // never mapped keeps the denial, not the registration's reason.
        match denied_by_key.get(key) {
            Some(reason) => verdicts.push(RepositoryVerdict {
                repo_key: &u.repo_key,
                state: RepositoryVerdictState::Skipped,
                detail: Some(format!("denied:{reason}")),
            }),
            None => verdicts.push(RepositoryVerdict {
                repo_key: &u.repo_key,
                state: RepositoryVerdictState::Skipped,
                detail: Some(format!("unmapped:{}", u.reason)),
            }),
        }
        decided.insert(key);
    }
    pg.mark_repository_verdicts(persona, &verdicts).await?;

    pg.mark_synced(&mark, None).await?;
    // The dōjō authenticated us and accepted the plan: connection health
    // is `healthy` as of now (#582). Partial push outcomes after this
    // point write nothing; a later refusal overwrites with `error`.
    stamp_persona_sync_status(pg, persona, "healthy", true).await;

    // Record what every consuming tenant has switched off, for the metric tasks
    // to skip. Best-effort: a write failure costs one cycle of extra computation,
    // never correctness, so it must not fail the sync that just succeeded.
    let disabled = crate::dojo_client::user_plane::disabled_everywhere(&plan);
    match pg.replace_metric_deactivations(&disabled).await {
        Ok(n) => tracing::debug!(persona, rows = n, "recorded metric deactivations"),
        // Best-effort: a write failure costs one cycle of extra computation,
        // never correctness, so it must not fail the sync that just succeeded.
        Err(e) => tracing::warn!(persona, error = %e, "could not record metric deactivations"),
    }

    Ok(Some(Planned { plan, mapped: registered.mapped.len(), unmapped: registered.unmapped.len() }))
}

/// Each persona's last registration answer, by the fingerprint of the offer it
/// answered ([`offer_digest`]).
///
/// The answer itself is kept, not just the fingerprint: the cycle reads it again
/// for the repository verdicts. In memory, so a restart costs one registration.
static ACCEPTED_OFFERS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, (i64, user_plane::RegisterResult)>>,
> = std::sync::LazyLock::new(Default::default);

/// The persona's memberships as the offer fingerprint names them: joining or
/// leaving a tenant changes what registration can map, so it is sent again.
async fn persona_memberships(pg: &PgStore, slot: &str) -> Result<Vec<String>, String> {
    Ok(pg
        .list_dojo_memberships()
        .await?
        .into_iter()
        .filter(|m| m.persona.as_ref().and_then(|p| p.session_slot.as_deref()) == Some(slot))
        .map(|m| format!("{}:{}", m.id, m.tenant_key))
        .collect())
}

/// Register the offer and store the tenant each repository mapped to — unless the
/// dōjō already answered this exact offer today, when that answer stands.
///
/// Re-registering ~160 unchanged repositories every cycle was ~160 dōjō RPCs and
/// Supabase log lines an hour (2026-12-09). An answer is kept only when it landed
/// whole: a workspace filing or a tenant mapping that failed is tried next cycle.
async fn register_offer(
    pg: &PgStore,
    persona: &str,
    token: &str,
    plane: &dyn UserPlane,
    inputs: &[RepoInput<'_>],
    mark: &SyncMark<'_>,
) -> Result<user_plane::RegisterResult, String> {
    let joined = persona_memberships(pg, persona).await?;
    let offer = offer_digest(inputs, &joined, chrono::Utc::now().date_naive())?;
    {
        let accepted = ACCEPTED_OFFERS.lock().map_err(|e| e.to_string())?;
        if let Some((seen, answer)) = accepted.get(persona)
            && *seen == offer
        {
            tracing::debug!(persona, "dojo_sync: offer unchanged today; registration skipped");
            return Ok(answer.clone());
        }
    }

    let registered = match plane.register_repositories(token, inputs).await {
        Ok(r) => r,
        Err(e) => {
            return Err(record_plane_failure(
                pg,
                std::slice::from_ref(mark),
                persona,
                "registration",
                e,
            )
            .await);
        }
    };
    let mut whole = true;
    for m in &registered.mapped {
        // Filing under the workspace failed though the registration stood (#299):
        // said, so a workspace that never appears in the dōjō has a reason on record.
        if let Some(e) = &m.workspace_error {
            whole = false;
            tracing::warn!(persona, repo = m.repo_key, error = %e,
                           "dojo_sync: the dōjō could not file this repository under its workspace");
        }
        match uuid::Uuid::parse_str(&m.tenant_id) {
            // Store what the dōjō said, never a guess: an unparseable tenant id
            // is a bug on one side or the other, and writing a placeholder would
            // bury it under a plausible-looking row.
            Ok(id) => {
                if let Err(e) = pg.set_repository_tenant(&m.repo_key, id).await {
                    whole = false;
                    tracing::warn!(persona, repo = m.repo_key, error = %e,
                                   "dojo_sync: could not store the tenant mapping");
                }
            }
            Err(e) => {
                whole = false;
                tracing::warn!(persona, repo = m.repo_key, tenant_id = m.tenant_id,
                               error = %e, "dojo_sync: dōjō sent an unparseable tenant id")
            }
        }
    }
    for u in &registered.unmapped {
        // Each reason is a different problem with different advice (D6), so they
        // are logged as themselves rather than counted.
        tracing::info!(
            persona,
            repo = u.repo_key,
            reason = u.reason,
            "dojo_sync: repository not mapped to a tenant"
        );
    }
    if whole {
        ACCEPTED_OFFERS
            .lock()
            .map_err(|e| e.to_string())?
            .insert(persona.to_string(), (offer, registered.clone()));
    }
    Ok(registered)
}

/// What one persona's pass decided before anything was pushed.
struct Planned {
    plan: user_plane::SyncPlan,
    mapped: usize,
    unmapped: usize,
}

/// Push a persona's planned rows. `exclusive` — the repositories only this
/// persona elected — is where its rows with no identity may go (#240).
async fn push_planned(
    pg: &PgStore,
    persona: &str,
    token: &str,
    plane: &dyn UserPlane,
    planned: &Planned,
    exclusive: &[String],
    boards: &Result<super::dojo_delivery::Boards, String>,
) -> Result<(), String> {
    let pushed = push_allowed(pg, persona, token, plane, &planned.plan, exclusive).await?;
    // After the metrics: a graph push is larger and slower, and must not hold
    // the metrics back. Each checkout records its own outcome (#225).
    let graph_batches = push_graphs(pg, persona, token, plane, &planned.plan).await?;
    // Then the tracker boards; each records its own outcome (#352). A board read that
    // failed is this persona's failure too, never "no boards".
    let boards = boards.as_ref().map_err(|e| format!("boards not read: {e}"))?;
    let boards_sent = super::dojo_delivery::push_delivery(
        pg,
        persona,
        token,
        plane,
        &planned.plan,
        exclusive,
        boards,
    )
    .await?;
    tracing::info!(
        persona,
        allowed = planned.plan.allowed.len(),
        denied = planned.plan.denied.len(),
        mapped = planned.mapped,
        unmapped = planned.unmapped,
        pushed,
        graph_batches,
        boards_sent,
        dojo_url = %plane.dojo_url(),
        "dojo_sync: cycle complete"
    );
    Ok(())
}

/// The `sensei.sync_entity` a graph push records against, keyed `<repo_key>@<branch>`.
const GRAPH_ENTITY: &str = "repository_graph";

/// Bytes of slices per graph request: under the route's 4 MB cap, leaving room
/// for the envelope (repo key, commit) and the last batch's manifest.
const GRAPH_BATCH_BYTES: usize = 3 * 1024 * 1024;

/// Where a checkout's graph push leaves its sync state (#225).
#[derive(Debug, PartialEq, Eq)]
enum GraphOutcome {
    /// Every file's slice landed.
    Synced,
    /// Everything landed but the named files, each over the request cap alone;
    /// the shared graph lacks exactly those.
    Partial(String),
}

fn graph_outcome(oversize: &[String]) -> GraphOutcome {
    if oversize.is_empty() {
        return GraphOutcome::Synced;
    }
    GraphOutcome::Partial(format!(
        "{} file(s) over the {GRAPH_BATCH_BYTES}-byte request cap, not shared: {}",
        oversize.len(),
        oversize.join(", ")
    ))
}

/// Files read from the database per slice query, so one repository's changes are
/// never held in memory all at once.
const GRAPH_SLICE_CHUNK: usize = 200;

/// What became of one checkout.
enum CheckoutPush {
    /// Batches sent (0 when the dōjō already held all of it); files whose single
    /// slice was over the cap, if any; the digest of the tail it now holds.
    Sent {
        batches: usize,
        oversize: Vec<String>,
        tail: i64,
    },
    Skipped(&'static str),
}

/// A stable digest of a checkout's last batch — the commit, the unplaced slice
/// and the manifest — recorded as the mark's `remote_version` once it lands.
///
/// The dōjō REPLACES the unplaced nodes on every such batch, so resending an
/// unchanged one is pure write load (graph-sync.md §5). SHA-256 rather than
/// `std::hash`, whose output is not promised to survive a toolchain upgrade.
fn tail_digest(
    commit: &user_plane::GraphCommit,
    slices: &[serde_json::Value],
    manifest: &std::collections::BTreeMap<String, String>,
) -> Result<i64, String> {
    digest_of("graph tail", &(commit, slices, manifest))
}

/// What a sync recorded as `remote_version` to know it already sent `value`: the
/// first 8 bytes of the SHA-256 of its JSON.
fn digest_of<T: serde::Serialize>(what: &str, value: &T) -> Result<i64, String> {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(value).map_err(|e| format!("{what} digest: {e}"))?;
    let sum = Sha256::digest(&bytes);
    let mut head = [0u8; 8];
    head.copy_from_slice(&sum[..8]);
    Ok(i64::from_be_bytes(head))
}

/// A fingerprint of what registration would send — the offer, the persona's
/// memberships, and the day — recorded once the dōjō accepts it.
///
/// Order-free: the offer arrives newest-modified first, and a row touched by a
/// scan would otherwise read as a new offer. The day is in it because the dōjō
/// cannot say it lost a registration, so the offer goes again once a day anyway.
fn offer_digest(
    offer: &[RepoInput<'_>],
    memberships: &[String],
    day: chrono::NaiveDate,
) -> Result<i64, String> {
    let mut offer: Vec<&RepoInput<'_>> = offer.iter().collect();
    offer.sort_by_key(|r| r.repo_key);
    let mut memberships: Vec<&String> = memberships.iter().collect();
    memberships.sort();
    digest_of("registration offer", &(offer, memberships, day.to_string()))
}

/// The seed rule for a repository's tracked-branch set (#19 1.5): the
/// remote's default branch, plus `develop` when the remote has it.
/// User-extensible afterwards; this is only the initial set.
fn seed_tracked_branches(default: &str, heads: &[String]) -> Vec<String> {
    let mut out = vec![default.to_string()];
    if default != "develop" && heads.iter().any(|h| h == "develop") {
        out.push("develop".to_string());
    }
    out
}

/// `ref: refs/heads/<default>\tHEAD` out of `git ls-remote --symref`.
fn parse_ls_remote_symref_head(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let rest = line.strip_prefix("ref: refs/heads/")?;
        let (branch, _) = rest.split_once('\t')?;
        Some(branch.to_string())
    })
}

/// Branch names out of `git ls-remote --heads` (`<sha>\trefs/heads/<name>`).
fn parse_ls_remote_heads(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| line.split_once('\t').and_then(|(_, r)| r.strip_prefix("refs/heads/")))
        .map(str::to_string)
        .collect()
}

/// `git ls-remote` in a checkout. A remote that refuses (offline, no
/// auth) is `Ok(None)` — seeding stays pending and the push gate records
/// the resulting skips. A git binary that cannot run at all is a real
/// error and propagates: silently unseeded would mask a broken machine.
fn ls_remote(dir: &str, args: &[&str]) -> Result<Option<String>, String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .arg("ls-remote")
        .args(args)
        .output()
        .map_err(|e| format!("ls-remote in {dir} could not run: {e}"))?;
    if out.status.success() {
        Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
    } else {
        tracing::warn!(dir, args = ?args, status = %out.status, "dojo_sync: ls-remote failed");
        Ok(None)
    }
}

/// The repository's daemon-owned tracked-branch set, seeded on first use
/// (#19 1.5): read the store; when empty, learn the remote's default
/// branch + `develop` from any checkout via `git ls-remote` and store
/// the seed. A remote that cannot be asked leaves the set empty (the
/// caller records the resulting skips) — seeding retries next cycle.
async fn ensure_tracked_branches(pg: &PgStore, repo_key: &str) -> Result<Vec<String>, String> {
    let existing = pg.repository_tracked_branches(repo_key).await?;
    if !existing.is_empty() {
        return Ok(existing);
    }
    for checkout in pg.graph_checkouts(repo_key).await? {
        let Some(symref) = ls_remote(&checkout.abs_path, &["--symref", "origin", "HEAD"])? else {
            continue;
        };
        let Some(default) = parse_ls_remote_symref_head(&symref) else {
            continue;
        };
        let heads = match ls_remote(&checkout.abs_path, &["--heads", "origin"])? {
            Some(o) => parse_ls_remote_heads(&o),
            None => Vec::new(),
        };
        let seeded = seed_tracked_branches(&default, &heads);
        pg.set_repository_tracked_branches(repo_key, &seeded).await?;
        return Ok(seeded);
    }
    Ok(vec![])
}

/// Push the code graph of every tracked branch this persona has a checkout of
/// (#225; graph-sync.md §5, §9). Returns the number of batches sent.
///
/// Each (repository, branch) records its outcome in `sensei.sync_state` under
/// `repository_graph`, keyed `<repo_key>@<branch>`: synced, skipped with why
/// (`not_a_tracked_branch`, `not_in_dojo_plan`, `index_not_current`), or the
/// error. One checkout's
/// failure does not stop the others.
async fn push_graphs(
    pg: &PgStore,
    persona: &str,
    token: &str,
    plane: &dyn UserPlane,
    plan: &user_plane::SyncPlan,
) -> Result<usize, String> {
    let mut sent = 0;
    for repo in plan.allowed.iter() {
        // Two gates, one source each (#19 1.5): the branch must be in the
        // daemon-owned tracked set AND echoed in the dōjō plan. The plan
        // can only narrow (acceptance) — it can never widen the local set.
        let local = ensure_tracked_branches(pg, &repo.repo_key).await?;
        let tracked_local: std::collections::HashSet<&str> =
            local.iter().map(|b| b.as_str()).collect();
        let accepted: std::collections::HashSet<&str> =
            repo.graph_branches.iter().map(|b| b.branch.as_str()).collect();
        // Two checkouts of one branch (two clones of main): the first one pushed
        // speaks for the branch this cycle.
        let mut pushed_branches = std::collections::HashSet::new();
        for checkout in pg.graph_checkouts(&repo.repo_key).await? {
            let Some(branch) = checkout.branch.clone() else { continue };
            let key = format!("{}@{}", repo.repo_key, branch);
            let mark = SyncMark { entity: GRAPH_ENTITY, key: &key, direction: "push", persona };
            if !tracked_local.contains(branch.as_str()) {
                pg.mark_sync_skipped(&mark, "not_a_tracked_branch").await?;
                continue;
            }
            if !accepted.contains(branch.as_str()) {
                pg.mark_sync_skipped(&mark, "not_in_dojo_plan").await?;
                continue;
            }
            if pushed_branches.contains(&branch) {
                continue;
            }
            let filed = pg.sync_remote_version(&mark).await?;
            match push_checkout(pg, token, plane, &repo.repo_key, &branch, &checkout, filed).await {
                Ok(CheckoutPush::Sent { batches, oversize, tail }) => {
                    sent += batches;
                    pushed_branches.insert(branch.clone());
                    match graph_outcome(&oversize) {
                        GraphOutcome::Synced => pg.mark_synced(&mark, Some(tail)).await?,
                        GraphOutcome::Partial(missing) => {
                            tracing::warn!(persona, repo = %repo.repo_key, branch, %missing, "dojo_sync: graph incomplete");
                            pg.mark_sync_partial(&mark, &missing).await?;
                        }
                    }
                }
                Ok(CheckoutPush::Skipped(reason)) => pg.mark_sync_skipped(&mark, reason).await?,
                Err(e) => {
                    tracing::warn!(persona, repo = %repo.repo_key, branch, error = %e, "dojo_sync: graph push failed");
                    pg.mark_sync_error(&mark, &e).await?;
                }
            }
        }
    }
    Ok(sent)
}

/// One checkout's push: committed changes in batches, then the unplaced slice
/// and the manifest. See `graph_push` for what is held back and why.
///
/// `filed` is the tail digest the dōjō last accepted for this branch. The tail
/// is skipped only when no file batch went this cycle AND it is unchanged: a
/// dōjō that lost its graph reads every file as changed, so it is refilled.
async fn push_checkout(
    pg: &PgStore,
    token: &str,
    plane: &dyn UserPlane,
    repo_key: &str,
    branch: &str,
    checkout: &sensei_store::pg_store::GraphCheckout,
    filed: Option<i64>,
) -> Result<CheckoutPush, String> {
    use crate::tasks::graph_push::{HEAD_FORMAT, batch, parse_head, parse_porcelain_z, plan_push};
    let dir = std::path::Path::new(&checkout.abs_path);
    let git = |args: &[&str]| {
        sensei_model::git::run_text(dir, args)
            .map_err(|e| format!("git {args:?} in {}: {e}", checkout.abs_path))
    };

    // The graph is the last index of this folder; if the working tree has since
    // moved to another branch, that index is not this branch's state any more.
    if git(&["rev-parse", "--abbrev-ref", "HEAD"])?.trim() != branch {
        return Ok(CheckoutPush::Skipped("index_not_current"));
    }
    let (sha, committed_at) = parse_head(&git(&["log", "-1", HEAD_FORMAT])?)?;
    let dirty = parse_porcelain_z(
        &sensei_model::git::run_bytes(
            dir,
            &["status", "--porcelain", "-z", "--untracked-files=all"],
        )
        .map_err(|e| format!("git status in {}: {e}", checkout.abs_path))?,
    );

    // Held back: what is not committed, and what is committed but not yet parsed
    // (its row has the new hash, its nodes are still the old content's).
    let mut held_back = dirty;
    held_back.extend(pg.graph_parse_pending(&checkout.folder_id).await?);

    let local = pg.graph_manifest(&checkout.folder_id).await?;
    let remote = plane.graph_hashes(token, repo_key, branch).await?.files;
    let plan = plan_push(&local, &remote, &held_back);
    let commit = user_plane::GraphCommit { branch: branch.to_string(), sha, committed_at };

    let mut batches = 0;
    let mut oversize = Vec::new();
    for chunk in plan.changed.chunks(GRAPH_SLICE_CHUNK) {
        let grouped = batch(pg.graph_slices(&checkout.folder_id, chunk).await?, GRAPH_BATCH_BYTES);
        oversize.extend(grouped.oversize);
        for slices in &grouped.batches {
            let push = user_plane::GraphPush { repo_key, commit: &commit, slices, manifest: None };
            plane.push_graph(token, &push).await?;
            batches += 1;
        }
    }

    // Last: the unplaced nodes and the manifest that prunes deleted files.
    let unplaced = pg.graph_unplaced_slice(&checkout.folder_id).await?;
    let mut last = batch(vec![("(unplaced)".to_string(), unplaced)], GRAPH_BATCH_BYTES);
    oversize.append(&mut last.oversize);
    let slices = last.batches.pop().unwrap_or_default();
    let tail = tail_digest(&commit, &slices, &plan.manifest)?;
    if batches == 0 && filed == Some(tail) {
        return Ok(CheckoutPush::Sent { batches: 0, oversize, tail });
    }
    let push = user_plane::GraphPush {
        repo_key,
        commit: &commit,
        slices: &slices,
        manifest: Some(&plan.manifest),
    };
    plane.push_graph(token, &push).await?;
    Ok(CheckoutPush::Sent { batches: batches + 1, oversize, tail })
}

/// One persona's whole pass on its own — every repository it may sync is its
/// alone. Tests drive this; [`tick`] plans every persona before pushing any.
#[cfg(test)]
async fn sync_persona(
    pg: &PgStore,
    persona: &str,
    token: &str,
    plane: &dyn UserPlane,
    toggles: &std::sync::Arc<crate::toggles::ToggleState>,
    key: &ed25519_dalek::VerifyingKey,
) -> Result<(), String> {
    let Some(planned) = plan_persona(pg, persona, token, plane, toggles, key).await? else {
        // Nothing offered, nothing pushed — but the dōjō answered, so
        // existing memberships are `healthy` as of now (#582).
        stamp_persona_sync_status(pg, persona, "healthy", true).await;
        return Ok(());
    };
    let exclusive = exclusive_repos(&[(persona.to_string(), planned.plan.clone())])
        .remove(persona)
        .unwrap_or_default();
    let boards = super::dojo_delivery::build_boards(
        pg,
        &crate::tracker::sync::TrackerLocks::default(),
        chrono::Utc::now(),
    )
    .await;
    push_planned(pg, persona, token, plane, &planned, &exclusive, &boards).await
}

/// For each persona, the repositories in its plan that no other signed-in
/// persona's plan allows (#240). Pure.
fn exclusive_repos(
    plans: &[(String, user_plane::SyncPlan)],
) -> std::collections::HashMap<String, Vec<String>> {
    let mut electors: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (_, plan) in plans {
        let keys: std::collections::HashSet<&str> =
            plan.allowed.iter().map(|a| a.repo_key.as_str()).collect();
        for k in keys {
            *electors.entry(k).or_default() += 1;
        }
    }
    plans
        .iter()
        .map(|(who, plan)| {
            let mine = plan
                .allowed
                .iter()
                .filter(|a| electors.get(a.repo_key.as_str()) == Some(&1))
                .map(|a| a.repo_key.clone())
                .collect();
            (who.clone(), mine)
        })
        .collect()
}

/// Hold back user-scoped rows that would land on ONE dōjō row. The dōjō keys a
/// user row by person, not author address, so two of the person's verified
/// addresses with a row for the same metric and day would overwrite each other
/// silently; both are held back instead. Returns what to push and how many were
/// held. Order preserved. Pure.
fn drop_colliding(
    rows: Vec<sensei_store::pg_store::sync::PushableMetric>,
) -> (Vec<sensei_store::pg_store::sync::PushableMetric>, usize) {
    type Key = (String, String, Option<String>, chrono::NaiveDate, String);
    let key = |m: &sensei_store::pg_store::sync::PushableMetric| -> Key {
        (m.repo_key.clone(), m.metric.clone(), m.commit_sha.clone(), m.computed_on, m.grain.clone())
    };
    let mut seen: std::collections::HashMap<Key, usize> = std::collections::HashMap::new();
    for m in rows.iter().filter(|m| m.scope == "user") {
        *seen.entry(key(m)).or_default() += 1;
    }
    let (kept, held): (Vec<_>, Vec<_>) =
        rows.into_iter().partition(|m| m.scope != "user" || seen.get(&key(m)) == Some(&1));
    (kept, held.len())
}

/// A pushed row's full identity for stored-echo matching: every field the
/// dōjō echoes, as pushed. `computed_on` stays a string so a skewed echo
/// fails matching, never decoding.
fn echo_key(
    m: &sensei_store::pg_store::sync::PushableMetric,
) -> (String, String, String, String, String, Option<String>) {
    (
        m.repo_key.clone(),
        m.metric.clone(),
        m.scope.clone(),
        m.computed_on.to_string(),
        m.grain.clone(),
        m.commit_sha.clone(),
    )
}

/// The pushed rows the dōjō confirmed stored, by full-row-key match — minus
/// refused rows (rejected wins over confirmed, even when also echoed).
/// H2/F5. Pure.
fn confirmed_ids(
    pushable: &[sensei_store::pg_store::sync::PushableMetric],
    stored: &[user_plane::StoredMetricKey],
    refused: &std::collections::HashSet<(&str, &str)>,
) -> Vec<uuid::Uuid> {
    let echoed: std::collections::HashSet<(
        String,
        String,
        String,
        String,
        String,
        Option<String>,
    )> = stored
        .iter()
        .map(|s| {
            (
                s.repo_key.clone(),
                s.metric.clone(),
                s.scope.clone(),
                s.computed_on.clone(),
                s.grain.clone(),
                s.commit_sha.clone(),
            )
        })
        .collect();
    pushable
        .iter()
        .filter(|m| {
            !refused.contains(&(m.repo_key.as_str(), m.metric.as_str()))
                && echoed.contains(&echo_key(m))
        })
        .map(|m| m.id)
        .collect()
}

/// A pushed row's shortfall-tracker identity: the streak is per ROW, because
/// one (repo, metric) pair holds rows at different dates.
fn shortfall_key(
    m: &sensei_store::pg_store::sync::PushableMetric,
) -> sensei_store::pg_store::sync::ShortfallKey {
    sensei_store::pg_store::sync::ShortfallKey {
        repo_key: m.repo_key.clone(),
        metric: m.metric.clone(),
        scope: m.scope.clone(),
        computed_on: m.computed_on,
        grain: m.grain.clone(),
        commit_sha: m.commit_sha.clone(),
    }
}

/// Push the metric rows the plan allows, and mark exactly those as shared.
///
/// Returns how many rows the dōjō accepted.
async fn push_allowed(
    pg: &PgStore,
    persona: &str,
    token: &str,
    plane: &dyn UserPlane,
    plan: &user_plane::SyncPlan,
    exclusive: &[String],
) -> Result<u32, String> {
    // The allow-list, as a set, and since §8a it is the ONLY gate on the push. The
    // daemon syncs the set it was HANDED — it never asks "may I sync X?", so it
    // cannot include a repository it never offered, and offline degrades to no-sync
    // by construction.
    //
    // `sensei.repositories.visibility` is deliberately NOT re-tested here or in the
    // query: the dōjō's `all_my_repositories` is the single place `may_share AND
    // elected` is decided, and an org's mandate over its own private code has no
    // local representation to test. See `unpushed_metric_rows` for the full
    // argument and for the deployment-ordering constraint it carries.
    let allowed: std::collections::HashSet<&str> =
        plan.allowed.iter().map(|a| a.repo_key.as_str()).collect();
    if allowed.is_empty() {
        return Ok(0);
    }

    // Repo-scoped rows first, then the user-scoped rows PROVABLY this persona's
    // (#240): no identity on a repository only they elected, or an author address
    // they claimed. Everything filtered in SQL so the LIMIT applies to rows that
    // can actually go — held-back rows once crowded the window and a pass pushed
    // 66 of 132. See `unpushed_metric_rows`.
    let keys: Vec<&str> = allowed.iter().copied().collect();
    let exclusive: Vec<&str> = exclusive.iter().map(String::as_str).collect();
    let mut rows = pg.unpushed_metric_rows(&["repo"], &keys, PUSH_LIMIT).await?;
    let room = PUSH_LIMIT - rows.len() as i64;
    let persona_id = pg.persona_id_for_slot(persona).await?;
    let mut unprovable = 0;
    if let Some(pid) = persona_id {
        if room > 0 {
            rows.extend(pg.unpushed_user_metric_rows(&pid, &keys, &exclusive, room).await?);
        }
        // A failure here must not print "0 held back" — that is the exact mislead
        // the counter exists to prevent.
        unprovable = match pg.unprovable_user_metric_count(&pid, &keys, &exclusive).await {
            Ok(n) => n,
            Err(e) => {
                tracing::warn!(persona, error = %e, "could not count held-back rows");
                0
            }
        };
    }
    let (pushable, colliding) = drop_colliding(rows);
    if unprovable > 0 || colliding > 0 {
        tracing::info!(
            persona,
            unprovable,
            colliding,
            "dojo_sync: user-scoped rows held back — not provably this person's, or two of their addresses on one day"
        );
    }
    if pushable.is_empty() {
        return Ok(0);
    }

    let batch: Vec<user_plane::MetricPush<'_>> = pushable
        .iter()
        .map(|m| user_plane::MetricPush {
            repo_key: &m.repo_key,
            metric: &m.metric,
            scope: &m.scope,
            grain: &m.grain,
            computed_on: m.computed_on.to_string(),
            value: m.value,
            commit_sha: m.commit_sha.as_deref(),
            props: &m.props,
            source: &m.source,
        })
        .collect();

    // Which repositories this batch covers — the keys the outcome is recorded
    // against, so a failure is durable rather than a log line nobody tailed.
    let repos: std::collections::BTreeSet<&str> =
        pushable.iter().map(|m| m.repo_key.as_str()).collect();
    fn push_mark<'k>(key: &'k str, persona: &'k str) -> SyncMark<'k> {
        SyncMark { entity: "repository_metric", key, direction: "push", persona }
    }

    let result = match plane.push_metrics(token, &batch).await {
        Ok(r) => r,
        Err(e) => {
            // RECORDED, not just logged. Without this a push that fails every
            // cycle is invisible: the plan row still reads `synced`, the schedule
            // still reads ok, and the only symptom is that nothing ever arrives.
            // Observed exactly that way before this existed.
            //
            // Through `record_plane_failure`, like registration and the plan. Its
            // own loop used to live here and it was therefore the ONE site that
            // never classified a refusal — a 403 on the push named no remedy,
            // while the identical 403 on the plan said "sign in again". One mark
            // per repository in the batch, because that is what the push is
            // scoped to.
            let marks: Vec<SyncMark<'_>> = repos.iter().map(|k| push_mark(k, persona)).collect();
            return Err(record_plane_failure(pg, &marks, persona, "metric push", e).await);
        }
    };
    for r in &result.rejected {
        tracing::warn!(
            persona,
            repo = r.repo_key,
            metric = r.metric,
            reason = r.reason,
            "dojo_sync: metric row refused"
        );
    }

    // Mark exactly what the dōjō confirmed (H2/F5) — or, from a dōjō too old
    // to confirm, the counted complement (F8), or nothing at all (F7).
    //
    // `rejected[]` carries `(repo_key, metric)` — enough to exclude, never
    // enough to mark by. The old rule marked the complement unconditionally,
    // which marked rows the dōjō never stored whenever the count fell short;
    // the complement now marks only when the count corroborates it.
    let refused: std::collections::HashSet<(&str, &str)> =
        result.rejected.iter().map(|r| (r.repo_key.as_str(), r.metric.as_str())).collect();
    // Repositories with pushed rows still outstanding after this answer, and
    // why — the dashboard verdict. Fed by both paths below.
    let mut outstanding: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    let marked: Vec<uuid::Uuid> = match &result.stored {
        Some(echoed) => {
            let ids = confirmed_ids(&pushable, echoed, &refused);
            let marked_set: std::collections::HashSet<uuid::Uuid> = ids.iter().copied().collect();
            // Shortfalls and cleans, per pushed row. Computed here, recorded
            // after the mark lands, so a failed mark never resets a streak.
            // Refused rows are answered: neither streak nor silence.
            let mut cleans = vec![];
            let mut shorts: Vec<&sensei_store::pg_store::sync::PushableMetric> = vec![];
            for m in &pushable {
                if marked_set.contains(&m.id) {
                    cleans.push(shortfall_key(m));
                } else if !refused.contains(&(m.repo_key.as_str(), m.metric.as_str())) {
                    shorts.push(m);
                }
            }
            pg.mark_metric_rows_shared(&ids).await?;
            for k in &cleans {
                pg.record_clean(k);
            }
            let mut loud_ids = vec![];
            let mut unconfirmed: std::collections::HashMap<&str, usize> =
                std::collections::HashMap::new();
            for m in &shorts {
                let n = pg.record_shortfall(&shortfall_key(m));
                *unconfirmed.entry(m.repo_key.as_str()).or_default() += 1;
                if n >= sensei_store::pg_store::sync::ShortfallTracker::LOUD_AFTER {
                    tracing::error!(
                        persona,
                        repo_key = m.repo_key,
                        metric = m.metric,
                        computed_on = m.computed_on.to_string(),
                        streak = n,
                        "dojo_sync: stored confirmation missing — the row waits its backoff"
                    );
                    loud_ids.push(m.id);
                }
            }
            pg.set_metric_backoff(&loud_ids).await?;
            for (repo, n) in unconfirmed {
                outstanding
                    .insert(repo, format!("stored confirmation missing for {n} pushed row(s)"));
            }
            ids
        }
        None => {
            let complement: Vec<&sensei_store::pg_store::sync::PushableMetric> = pushable
                .iter()
                .filter(|m| !refused.contains(&(m.repo_key.as_str(), m.metric.as_str())))
                .collect();
            // F7: the count must corroborate the complement. Accepted == the
            // unrefused rows means the dōjō stored exactly those; anything
            // else is unaccounted, and unaccounted rows stay queued.
            if result.accepted as usize == complement.len() {
                let ids: Vec<uuid::Uuid> = complement.iter().map(|m| m.id).collect();
                pg.mark_metric_rows_shared(&ids).await?;
                if !ids.is_empty() {
                    // F8: old dōjōs keep working, but say so — once per push
                    // (one `push_allowed` call, i.e. per persona per cycle),
                    // naming the dōjō — until the complement goes away
                    // (backlog: remove when every supported dōjō returns
                    // stored).
                    tracing::warn!(
                        persona,
                        dojo_url = %plane.dojo_url(),
                        marked = ids.len(),
                        "dojo_sync: dōjō did not confirm per-row storage — marked unconfirmed rows by complement (legacy)"
                    );
                }
                ids
            } else {
                for m in &complement {
                    outstanding.insert(
                        m.repo_key.as_str(),
                        format!(
                            "legacy answer unaccounted (accepted {} of {}) — marking nothing",
                            result.accepted,
                            complement.len()
                        ),
                    );
                }
                tracing::warn!(
                    persona,
                    accepted = result.accepted,
                    unrefused = complement.len(),
                    "dojo_sync: legacy count does not account for the pushed rows — marking nothing"
                );
                vec![]
            }
        }
    };

    // A refusal belongs to the REPOSITORY whose row was refused. The batch is per
    // persona and spans many repositories, so marking them all `skipped` with a
    // `why` assembled from the first five rejections anywhere in the response
    // told a repository whose rows all landed that it was skipped because of a
    // DIFFERENT repository's metric — a denial naming the wrong cause, on the one
    // screen whose job is to name causes.
    let mut refusals: std::collections::HashMap<&str, Vec<String>> =
        std::collections::HashMap::new();
    for r in &result.rejected {
        refusals
            .entry(r.repo_key.as_str())
            .or_default()
            .push(format!("{}: {}", r.metric, r.reason));
    }
    for key in &repos {
        // A refusal belongs to its repository (see above); an outstanding
        // cause joins it rather than replacing it, so a repository with a
        // refused row AND an unconfirmed one names both.
        let refusal_why: Option<String> = refusals
            .get(*key)
            .map(|reasons| reasons.iter().take(5).cloned().collect::<Vec<_>>().join("; "));
        match (refusal_why, outstanding.remove(*key)) {
            // Nothing of this repository's was refused or left outstanding,
            // whatever happened to the rest of the batch.
            (None, None) => pg.mark_synced(&push_mark(key, persona), None).await?,
            // `skipped`, not `error`: the dōjō answered, and a refusal is a
            // decision rather than a fault. Both mean "not synced", but only one
            // is a problem, and a dashboard that cannot tell them apart cries
            // wolf or stays silent.
            (Some(r), None) => pg.mark_sync_skipped(&push_mark(key, persona), &r).await?,
            (None, Some(o)) => pg.mark_sync_skipped(&push_mark(key, persona), &o).await?,
            (Some(r), Some(o)) => {
                pg.mark_sync_skipped(&push_mark(key, persona), &format!("{r}; {o}")).await?
            }
        }
    }
    if !result.rejected.is_empty() {
        tracing::warn!(
            persona,
            accepted = result.accepted,
            refused = result.rejected.len(),
            marked = marked.len(),
            "dojo_sync: partial acceptance — refused rows stay queued"
        );
    }
    Ok(result.accepted)
}

/// Run the cycle on its schedule, forever.
///
/// No interval argument and no config key: `run_scheduled` reads the cadence
/// from `sensei.schedules` (name `dojo_sync`) on every poll, so changing it is a
/// PATCH rather than a restart.
pub fn spawn(
    pg: Arc<PgStore>,
    trackers: Arc<crate::tracker::runtime::TrackerRuntime>,
    queue: Arc<crate::tasks::queue::TaskQueue>,
    toggles: std::sync::Arc<crate::toggles::ToggleState>,
    key: ed25519_dalek::VerifyingKey,
) {
    tokio::spawn(async move {
        let store = pg.clone();
        crate::tasks::ticker::run_scheduled(
            pg,
            "dojo_sync",
            std::sync::Arc::new(crate::notifications::DesktopNotifier),
            move || {
                let pg = store.clone();
                let trackers = trackers.clone();
                let queue = queue.clone();
                let toggles = toggles.clone();
                async move { tick(pg, trackers, queue.sender(), toggles, key).await }
            },
        )
        .await;
    });
}

/// The persona's stored forge token. Split out so `recapture_and_replan` stays
/// free of the Keychain and is therefore testable against a scripted dōjō —
/// without this the success path could only ever run on a real machine with a
/// real sign-in, which is precisely the path most worth testing.
async fn forge_token_for(persona: &str) -> Result<String, String> {
    let who = persona.to_string();
    match tokio::task::spawn_blocking(move || {
        crate::dojo_client::session::load_provider_token(&who)
    })
    .await
    {
        Ok(Ok(t)) => Ok(t),
        Ok(Err(e)) => Err(format!("no forge token for {persona}: {e}")),
        Err(e) => Err(format!("forge token read panicked: {e}")),
    }
}

/// Hand the dōjō the forge token, then re-read the plan.
///
/// Returns the REFRESHED plan on success. On failure it returns the error
/// alongside the plan it was given, so the caller carries on with a verdict it
/// already trusts rather than losing the pass — a repository whose visibility
/// cannot be established is precisely one that must not sync, so degrading to
/// the stale (more restrictive) plan is the safe direction.
async fn recapture_and_replan(
    persona: &str,
    token: &str,
    provider: &str,
    plane: &dyn UserPlane,
    current: user_plane::SyncPlan,
) -> Result<user_plane::SyncPlan, (String, user_plane::SyncPlan)> {
    // `provision` now reports the dōjō's OWN verdict on the call, which arrives
    // as an HTTP 200 either way. Before this, a `{synced:false,
    // reason:'forge_unreachable'}` body was discarded and this function took its
    // success branch — announcing a refresh that never happened.
    let outcome = match plane.provision(token, provider).await {
        Ok(o) => o,
        Err(e) => return Err((e, current)),
    };
    let plan = match plane.sync_plan(token).await {
        Ok(p) => p,
        Err(e) => return Err((e, current)),
    };
    // NOT defaulted to zeros. The dōjō omits `visibility` precisely so a pass
    // that read nothing cannot be mistaken for one that read nothing NEW, and
    // filling in five zeros here would re-create the ambiguity it avoids.
    match outcome.visibility {
        // `captured == 0` is the shape that loops: the denial that triggered
        // this capture will still be there next cadence, and we will ask again.
        Some(v) if v.captured == 0 => tracing::warn!(
            persona,
            unavailable = v.unavailable,
            failed = v.failed,
            deferred = v.deferred,
            unsupported = v.unsupported,
            allowed = plan.allowed.len(),
            denied = plan.denied.len(),
            "dojo_sync: the forge capture moved nothing — the same denial will return next cycle"
        ),
        Some(v) => tracing::info!(
            persona,
            captured = v.captured,
            unavailable = v.unavailable,
            failed = v.failed,
            deferred = v.deferred,
            allowed = plan.allowed.len(),
            denied = plan.denied.len(),
            "dojo_sync: refreshed forge visibility and re-read the plan"
        ),
        None => tracing::warn!(
            persona,
            allowed = plan.allowed.len(),
            denied = plan.denied.len(),
            "dojo_sync: the dōjō provisioned but reported no forge capture at all"
        ),
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    // #307 A2d: the forge mirror refreshes on a cadence, not only at sign-in.
    #[test]
    fn the_role_mirror_is_due_when_never_run_or_older_than_its_interval() {
        let now = chrono::Utc::now();
        assert!(role_mirror_due(None, now), "never mirrored");
        assert!(!role_mirror_due(Some(now - chrono::Duration::hours(5)), now));
        assert!(role_mirror_due(Some(now - chrono::Duration::hours(7)), now));
        assert!(role_mirror_due(Some(now - ROLE_MIRROR_EVERY), now), "due exactly at the interval");
    }

    /// #283: a Keychain that would not answer is said as itself — the dōjō
    /// was never asked, so "dōjō unreachable" would send the user the wrong way.
    #[test]
    fn an_unreadable_credential_is_not_reported_as_the_dojo() {
        let why =
            token_failure(AuthError::CredentialUnreadable("keychain access needs approval".into()));
        assert!(why.contains("keychain access needs approval"), "{why}");
        assert!(!why.contains("dōjō unreachable"), "{why}");
    }

    // ── graph_outcome: a checkout push's sync state (#225) ──────────────────

    #[test]
    fn a_whole_push_is_synced() {
        assert_eq!(graph_outcome(&[]), GraphOutcome::Synced);
    }

    #[test]
    fn a_push_missing_an_over_cap_file_is_partial_and_names_it() {
        let oversize = vec!["crates/big.rs".to_string()];
        assert_eq!(
            graph_outcome(&oversize),
            GraphOutcome::Partial(
                "1 file(s) over the 3145728-byte request cap, not shared: crates/big.rs".into()
            )
        );
    }
    use sensei_store::pg_store::MetricRow;

    /// `forge_visibility_unknown` is the ONE denial the daemon can act on itself.
    ///
    /// The dōjō captures forge visibility only at sign-in, but repositories keep
    /// registering through this task — so a repo cloned after sign-in is denied
    /// for want of an answer nobody is going to ask for. Observed live: four of
    /// five registered repos sat at `forge_visibility_unknown`, including the one
    /// PRIVATE repo the whole authority model exists for, and the remedy shown to
    /// the user was "sign in again".
    ///
    /// The daemon holds the forge token. When the refusal names this reason, it
    /// can ask — so the refusal becomes self-healing instead of a standing chore.
    mod capture_trigger {
        use super::*;
        use crate::dojo_client::user_plane::DeniedRepo;

        fn denied(reason: &str) -> DeniedRepo {
            DeniedRepo {
                repo_key: "github.com/acme/api".into(),
                tenant: "organization/acme".into(),
                reason: reason.into(),
            }
        }

        #[test]
        fn asks_when_a_repo_is_denied_for_want_of_a_forge_answer() {
            assert!(needs_forge_capture(&[denied("forge_visibility_unknown")]));
        }

        #[test]
        fn does_not_ask_when_nothing_was_denied() {
            assert!(!needs_forge_capture(&[]));
        }

        #[test]
        fn does_not_ask_for_denials_capture_cannot_fix() {
            // Asking again changes nothing for these: the forge already answered,
            // and the refusal is a subscription or an election. Re-capturing every
            // 60s would be a standing call to GitHub that cannot move the verdict.
            for reason in [
                "not_subscribed",
                "subscription_expired",
                "no_seat",
                "not_elected_user",
                "not_elected_org",
                "unclaimed",
            ] {
                assert!(
                    !needs_forge_capture(&[denied(reason)]),
                    "{reason} must not trigger capture"
                );
            }
        }

        #[test]
        fn asks_when_at_least_one_of_several_denials_is_a_missing_answer() {
            assert!(needs_forge_capture(&[
                denied("not_subscribed"),
                denied("forge_visibility_unknown"),
            ]));
        }

        #[test]
        fn matches_the_list_not_the_prefix() {
            // The comment on CAPTURE_FIXES claims a prefix match would be wrong.
            // Without this test that claim is unenforced — `starts_with(
            // "forge_visibility")` passed every other test here.
            //
            // A future `forge_visibility_refused` (the forge answered: you may not
            // see this) is NOT fixable by asking again. Under a prefix match the
            // daemon would call GitHub every 60s forever for a verdict that will
            // never change.
            assert!(!needs_forge_capture(&[denied("forge_visibility_refused")]));
        }

        #[test]
        fn a_stale_answer_also_warrants_asking() {
            // `forge_visibility_stale` is the sibling code: an answer was captured
            // once and has since aged out. Same remedy, same actor.
            assert!(needs_forge_capture(&[denied("forge_visibility_stale")]));
        }
    }

    use crate::dojo_client::user_plane::{
        ActivationOutcome, DeniedRepo, GraphHashes, GraphPush, GraphPushResult, IngestResult,
        MappedRepo, MetricPush, MyMembership, ProvisionOutcome, RegisterResult, RejectedMetric,
        StoredMetricKey, SyncPlan, UnmappedRepo, VisibilityCounts,
    };
    use std::sync::Mutex;

    /// A scripted dōjō. Records what it was asked and answers what the test says.
    ///
    /// This is what makes the cycle testable at all: before the `UserPlane` trait,
    /// `tick`'s whole body could be replaced with `Ok(())` and both of its tests
    /// still passed.
    #[derive(Default)]
    struct StubPlane {
        /// Every withdrawal asked: (board_key, tenant_id, source).
        withdrawn: Mutex<Vec<(String, uuid::Uuid, uuid::Uuid)>>,
        /// What a withdrawal answers; `None` removes it.
        withdrawal: Option<Result<(), user_plane::DeliveryError>>,
        /// Every board body the daemon sent to `POST /v1/you/delivery`, parsed.
        delivered: Mutex<Vec<serde_json::Value>>,
        /// What the board push answers; `None` accepts every board.
        delivery: Option<Result<user_plane::DeliveryOutcome, user_plane::DeliveryError>>,
        /// Per-board answers by `board_key`, ahead of `delivery`.
        delivery_for: std::collections::HashMap<
            String,
            Result<user_plane::DeliveryOutcome, user_plane::DeliveryError>,
        >,
        /// When set, each push looks for the tracker's mark row at the moment of sending.
        mark_probe: Option<(PgStore, uuid::Uuid)>,
        /// Whether that mark row existed at each send.
        marks_at_send: Mutex<Vec<bool>>,
        register: Option<RegisterResult>,
        plan: Option<SyncPlan>,
        push: Option<Result<IngestResult, String>>,
        /// The URL this double answers for — what `dojo_url()` reports (the (a)
        /// log test pins the value end to end). Set per test; meaningless default.
        url: String,
        /// Every `repo_key` the daemon DISCLOSED — the offer set, as it reached the
        /// wire. Recorded because B1 is invisible from the outcome: a cycle that
        /// never asks looks exactly like a cycle the dōjō answered "nothing".
        offered: Mutex<Vec<String>>,
        plan_calls: Mutex<usize>,
        pushed_rows: Mutex<Vec<(String, String)>>,
        push_calls: Mutex<usize>,
        /// The plan served AFTER a successful `provision` — i.e. what the dōjō
        /// says once it has actually asked the forge. `None` means capture
        /// changed nothing, which is itself a case worth testing.
        plan_after_provision: Option<SyncPlan>,
        provision_calls: Mutex<usize>,
        /// Set to make `provision` fail, so the caller's degrade-to-stale path is
        /// exercised rather than assumed.
        provision_err: Option<String>,
        /// Set to make REGISTRATION fail — the cycle's FIRST network call, and
        /// the one whose failure left no trace at all.
        register_err: Option<String>,
        /// Set to make the PLAN read fail, so the classification of a refusal
        /// (401/403) against a fault (5xx) is exercised on the real path.
        plan_err: Option<String>,
        /// What `GET /v1/you/memberships` answers — `None` is an empty list.
        memberships: Option<Result<Vec<MyMembership>, String>>,
        /// What `GET /v1/you/suggestions` answers — `None` is no groups.
        suggestions: Option<Result<Vec<dojo_protocol::SuggestionGroup>, String>>,
        membership_calls: Mutex<usize>,
        /// What the overrides endpoint answers — `None` is no overrides.
        overrides: Option<Result<String, String>>,
        /// What the dōjō holds of the glyph choice; `None`: never chosen.
        glyphs: Mutex<Option<crate::dojo_client::glyph_sync::GlyphPref>>,
        /// What `GET /v1/you/graph` answers, per (repo_key, branch); absent → {}.
        graph_remote:
            std::collections::HashMap<(String, String), std::collections::HashMap<String, String>>,
        /// Every graph batch: (repo_key, branch, sha, slice paths, manifest).
        graph_pushes: Mutex<Vec<GraphPushSeen>>,
    }

    /// One graph batch as the stub saw it.
    #[derive(Debug, Clone, PartialEq)]
    struct GraphPushSeen {
        repo_key: String,
        branch: String,
        sha: String,
        paths: Vec<Option<String>>,
        manifest: Option<std::collections::BTreeMap<String, String>>,
    }

    #[async_trait::async_trait]
    impl UserPlane for StubPlane {
        async fn register_repositories(
            &self,
            _t: &str,
            r: &[RepoInput<'_>],
        ) -> Result<RegisterResult, String> {
            self.offered.lock().unwrap().extend(r.iter().map(|i| i.repo_key.to_string()));
            if let Some(e) = &self.register_err {
                return Err(e.clone());
            }
            Ok(self.register.clone().unwrap_or(RegisterResult { mapped: vec![], unmapped: vec![] }))
        }
        // dojo_sync never writes activation — it only READS the plan's
        // `disabled_metrics`. Unreachable rather than a fabricated Ok: a stub
        // that answered here would let a sync that started writing tenant cost
        // decisions pass its tests.
        async fn set_metric_activation(
            &self,
            _t: &str,
            _repo_key: &str,
            _metric: &str,
            _enabled: bool,
        ) -> Result<ActivationOutcome, String> {
            unreachable!("dojo_sync does not write metric activation")
        }
        fn dojo_url(&self) -> &str {
            &self.url
        }
        async fn my_memberships(&self, _t: &str) -> Result<Vec<MyMembership>, String> {
            *self.membership_calls.lock().unwrap() += 1;
            self.memberships.clone().unwrap_or(Ok(vec![]))
        }
        async fn my_suggestions(
            &self,
            _t: &str,
        ) -> Result<Vec<dojo_protocol::SuggestionGroup>, String> {
            self.suggestions.clone().unwrap_or(Ok(vec![]))
        }
        async fn toggle_overrides(&self, _t: &str, _tenant: &str) -> Result<String, String> {
            self.overrides.clone().unwrap_or(Ok(String::new()))
        }
        async fn preferences(
            &self,
            _t: &str,
        ) -> Result<crate::dojo_client::glyph_sync::GlyphPref, String> {
            Ok(self.glyphs.lock().unwrap().clone().unwrap_or(
                crate::dojo_client::glyph_sync::GlyphPref {
                    glyphs: "kanji".into(),
                    glyphs_set_at: None,
                },
            ))
        }
        async fn put_glyphs(
            &self,
            _t: &str,
            choice: &crate::dojo_client::glyph_sync::GlyphPref,
        ) -> Result<crate::dojo_client::glyph_sync::GlyphPref, String> {
            *self.glyphs.lock().unwrap() = Some(choice.clone());
            Ok(choice.clone())
        }
        async fn sync_plan(&self, _t: &str) -> Result<SyncPlan, String> {
            *self.plan_calls.lock().unwrap() += 1;
            if let Some(e) = &self.plan_err {
                return Err(e.clone());
            }
            // Keyed on whether the forge was actually ASKED, not on the call
            // count: the dōjō's answer changes because it captured, and a test
            // that calls `recapture_and_replan` directly makes only one plan
            // read. Counting reads made the stub model the call sequence rather
            // than the cause, and the success path silently tested nothing.
            if *self.provision_calls.lock().unwrap() > 0
                && let Some(after) = self.plan_after_provision.clone()
            {
                return Ok(after);
            }
            Ok(self.plan.clone().unwrap_or(SyncPlan { allowed: vec![], denied: vec![] }))
        }
        async fn provision(&self, _t: &str, _p: &str) -> Result<ProvisionOutcome, String> {
            *self.provision_calls.lock().unwrap() += 1;
            match &self.provision_err {
                Some(e) => Err(e.clone()),
                None => Ok(ProvisionOutcome {
                    synced: true,
                    reason: None,
                    visibility: Some(VisibilityCounts { captured: 1, ..Default::default() }),
                    roles: None,
                }),
            }
        }
        async fn push_delivery(
            &self,
            _t: &str,
            body: &[u8],
        ) -> Result<user_plane::DeliveryOutcome, user_plane::DeliveryError> {
            let parsed: serde_json::Value = serde_json::from_slice(body).unwrap();
            if let Some((pg, tracker)) = &self.mark_probe {
                let (n,): (i64,) = sqlx_core::query_as::query_as(
                    "SELECT count(*) FROM sensei.tracker_push_marks WHERE tracker_id = $1",
                )
                .bind(tracker)
                .fetch_one(pg.pool())
                .await
                .unwrap();
                self.marks_at_send.lock().unwrap().push(n > 0);
            }
            let key = parsed["board_key"].as_str().unwrap_or_default().to_string();
            self.delivered.lock().unwrap().push(parsed);
            self.delivery_for
                .get(&key)
                .cloned()
                .or_else(|| self.delivery.clone())
                .unwrap_or(Ok(user_plane::DeliveryOutcome { facts: "accepted".into() }))
        }

        async fn withdraw_delivery(
            &self,
            _t: &str,
            board_key: &str,
            tenant_id: uuid::Uuid,
            source: uuid::Uuid,
        ) -> Result<(), user_plane::DeliveryError> {
            self.withdrawn.lock().unwrap().push((board_key.to_string(), tenant_id, source));
            self.withdrawal.clone().unwrap_or(Ok(()))
        }

        async fn push_metrics(
            &self,
            _t: &str,
            m: &[MetricPush<'_>],
        ) -> Result<IngestResult, String> {
            *self.push_calls.lock().unwrap() += 1;
            self.pushed_rows
                .lock()
                .unwrap()
                .extend(m.iter().map(|x| (x.repo_key.to_string(), x.metric.to_string())));
            self.push.clone().unwrap_or(Ok(IngestResult {
                accepted: m.len() as u32,
                rejected: vec![],
                stored: None,
            }))
        }
        async fn graph_hashes(
            &self,
            _t: &str,
            repo_key: &str,
            branch: &str,
        ) -> Result<GraphHashes, String> {
            Ok(GraphHashes {
                files: self
                    .graph_remote
                    .get(&(repo_key.to_string(), branch.to_string()))
                    .cloned()
                    .unwrap_or_default(),
            })
        }
        async fn push_graph(
            &self,
            _t: &str,
            push: &GraphPush<'_>,
        ) -> Result<GraphPushResult, String> {
            let paths: Vec<Option<String>> =
                push.slices.iter().map(|s| s["path"].as_str().map(str::to_string)).collect();
            let files = paths.iter().filter(|p| p.is_some()).count() as u32;
            self.graph_pushes.lock().unwrap().push(GraphPushSeen {
                repo_key: push.repo_key.to_string(),
                branch: push.commit.branch.clone(),
                sha: push.commit.sha.clone(),
                paths,
                manifest: push.manifest.cloned(),
            });
            Ok(GraphPushResult { files, refused_older: 0, pruned: 0 })
        }
    }

    /// The self-heal, end to end against a scripted dōjō.
    ///
    /// `recapture_and_replan` takes the forge token as an argument precisely so
    /// these can run: with the Keychain read inline, the SUCCESS path was
    /// reachable only on a machine with a real sign-in.
    mod self_heal {
        use super::*;

        fn denied(reason: &str) -> DeniedRepo {
            DeniedRepo {
                repo_key: "github.com/acme/api".into(),
                tenant: "organization/acme".into(),
                reason: reason.into(),
            }
        }
        fn allowed(repo_key: &str) -> MappedRepo {
            MappedRepo {
                workspace_error: None,
                repo_key: repo_key.into(),
                tenant: "organization/acme".into(),
                tenant_id: "11111111-1111-1111-1111-111111111111".into(),
                repo_id: "22222222-2222-2222-2222-222222222222".into(),
                // Nothing switched off: the default every dōjō starts in.
                disabled_metrics: vec![],
                graph_branches: vec![],
            }
        }

        /// #133: the glyph choice syncs both ways through the dōjō, the later
        /// winning — sent when this machine's is later, taken when the dōjō's is.
        /// One test, because both halves write the same two config keys.
        #[tokio::test]
        async fn the_glyph_choice_syncs_both_ways_the_later_winning() {
            use crate::dojo_client::glyph_sync::{
                self, GLYPHS_KEY, GLYPHS_SET_AT_KEY, GlyphPref, Sync,
            };
            let pg = PgStore::connect_test().await.unwrap();
            let before = (
                pg.get_config(GLYPHS_KEY).await.unwrap(),
                pg.get_config(GLYPHS_SET_AT_KEY).await.unwrap(),
            );

            pg.set_config(GLYPHS_KEY, "icon").await.unwrap();
            pg.set_config(GLYPHS_SET_AT_KEY, "2026-10-27T10:00:00Z").await.unwrap();
            let plane = StubPlane::default();
            *plane.glyphs.lock().unwrap() = Some(GlyphPref {
                glyphs: "kanji".into(),
                glyphs_set_at: Some("2026-10-27T09:00:00Z".into()),
            });
            let pushed = glyph_sync::sync(&pg, "t", &plane).await.unwrap();
            assert!(matches!(pushed, Sync::Push(_)), "{pushed:?}");
            assert_eq!(plane.glyphs.lock().unwrap().as_ref().unwrap().glyphs, "icon");

            *plane.glyphs.lock().unwrap() = Some(GlyphPref {
                glyphs: "kanji".into(),
                glyphs_set_at: Some("2026-10-27T11:00:00Z".into()),
            });
            let pulled = glyph_sync::sync(&pg, "t", &plane).await.unwrap();
            assert!(matches!(pulled, Sync::Pull(_)), "{pulled:?}");
            assert_eq!(pg.get_config(GLYPHS_KEY).await.unwrap().as_deref(), Some("kanji"));
            assert_eq!(
                pg.get_config(GLYPHS_SET_AT_KEY).await.unwrap().as_deref(),
                Some("2026-10-27T11:00:00Z")
            );

            for (key, value) in [(GLYPHS_KEY, before.0), (GLYPHS_SET_AT_KEY, before.1)] {
                match value {
                    Some(v) => pg.set_config(key, &v).await.unwrap(),
                    None => pg.delete_config(key).await.unwrap(),
                }
            }
        }

        #[tokio::test]
        async fn capture_flips_a_denial_into_an_allowance() {
            // The whole point: a repo registered after sign-in is denied for want
            // of a forge answer; the daemon asks, and the SECOND plan permits it.
            let plane = StubPlane {
                plan: Some(SyncPlan {
                    allowed: vec![],
                    denied: vec![denied("forge_visibility_unknown")],
                }),
                plan_after_provision: Some(SyncPlan {
                    allowed: vec![allowed("github.com/acme/api")],
                    denied: vec![],
                }),
                ..Default::default()
            };
            let stale =
                SyncPlan { allowed: vec![], denied: vec![denied("forge_visibility_unknown")] };
            let out = recapture_and_replan("p", "tok", "gh-token", &plane, stale).await;
            let plan = out.expect("capture succeeded");
            assert_eq!(plan.allowed.len(), 1, "the refreshed plan must be the one returned");
            assert_eq!(
                *plane.provision_calls.lock().unwrap(),
                1,
                "the forge must actually be asked"
            );
        }

        #[tokio::test]
        async fn a_failed_capture_keeps_the_stale_plan_rather_than_losing_the_pass() {
            // Degrading to the stale plan is the safe direction: it is strictly
            // MORE restrictive, and a repository whose visibility cannot be
            // established is exactly one that must not sync.
            let plane = StubPlane {
                plan: Some(SyncPlan {
                    allowed: vec![],
                    denied: vec![denied("forge_visibility_unknown")],
                }),
                provision_err: Some("github unreachable".into()),
                ..Default::default()
            };
            let stale = SyncPlan {
                allowed: vec![allowed("github.com/acme/already-ok")],
                denied: vec![denied("forge_visibility_unknown")],
            };
            let (err, kept) = recapture_and_replan("p", "tok", "gh-token", &plane, stale)
                .await
                .expect_err("provision failed");
            assert!(err.contains("github unreachable"));
            assert_eq!(kept.allowed.len(), 1, "the pass keeps the verdict it already trusted");
        }

        #[tokio::test]
        async fn a_capture_that_changes_nothing_is_not_an_error() {
            // The forge answered and the repo is still refused — e.g. it really is
            // private and the org has no subscription. That is a legitimate
            // outcome, not a failure, and must not be logged as one.
            let plane = StubPlane {
                plan: Some(SyncPlan {
                    allowed: vec![],
                    denied: vec![denied("forge_visibility_unknown")],
                }),
                plan_after_provision: Some(SyncPlan {
                    allowed: vec![],
                    denied: vec![denied("not_subscribed")],
                }),
                ..Default::default()
            };
            let stale =
                SyncPlan { allowed: vec![], denied: vec![denied("forge_visibility_unknown")] };
            let plan = recapture_and_replan("p", "tok", "gh-token", &plane, stale)
                .await
                .expect("a still-denied repo is a valid answer");
            assert_eq!(
                plan.denied[0].reason, "not_subscribed",
                "the NEW reason must replace the old"
            );
        }
    }

    fn mapped(repo_key: &str, tenant_id: &str) -> MappedRepo {
        MappedRepo {
            workspace_error: None,
            repo_key: repo_key.to_string(),
            tenant: "organization/ztest".to_string(),
            tenant_id: tenant_id.to_string(),
            repo_id: uuid::Uuid::new_v4().to_string(),
            disabled_metrics: vec![],
            graph_branches: vec![],
        }
    }

    /// A locally-ELECTED repository with one pushable repo-scoped metric row.
    async fn seed(pg: &PgStore) -> (uuid::Uuid, String, String) {
        seed_at(pg, "shared").await
    }

    /// The same fixture at a chosen local `sensei.repositories.visibility`.
    ///
    /// `'private'` is the org-mandate case: the user has elected nothing, so every
    /// step of the cycle has to happen without local intent to authorise it.
    ///
    /// `modified_at` is dated forward deliberately. The offer set is now EVERY
    /// cloned repository, and the shared test database carries thousands of
    /// leftover fixtures — so with the real `REGISTER_LIMIT` these tests would
    /// otherwise assert on whichever rows happened to win the window, not on the
    /// row they seeded. Forward-dating puts the fixture at the head of the
    /// recency order, which is where a just-cloned repository sits in production
    /// anyway.
    async fn seed_at(pg: &PgStore, visibility: &str) -> (uuid::Uuid, String, String) {
        let uniq = uuid::Uuid::new_v4();
        let pid = pg.create_workspace(&format!("_test:cycle:{uniq}"), None, None).await.unwrap();
        let rid = sensei_store::pg_store::test_support::seed_bare_repository(pg, &pid, &uniq).await;
        sqlx_core::query::query(
            "UPDATE sensei.repositories \
                SET visibility = $2::sensei.repo_visibility, \
                    modified_at = now() + interval '10 years' \
              WHERE id = $1",
        )
        .bind(rid)
        .bind(visibility)
        .execute(pg.pool())
        .await
        .unwrap();
        let metric_key = format!("_test:cycle:{uniq}:m");
        // Seeded here rather than reaching into another module's private test
        // helpers — the cycle's tests own their own fixture.
        let mid: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.metrics \
                 (key, name, description, family, type, direction, purpose, how_to_read, \
                  formula, task_name, effective_from) \
             VALUES ($1, $1, 'cycle test', 'quality'::sensei.metric_family, \
                     'ratio'::sensei.metric_type, 'higher_better'::sensei.metric_direction, \
                     'p', 'h', 'f', 'ComputeFtr', current_date) \
             RETURNING id",
        )
        .bind(&metric_key)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        let mid = mid.0;
        pg.upsert_workspace_metric_repo(&MetricRow {
            metric_id: &mid,
            repository_id: &rid,
            scope: "repo",
            identity: None,
            commit_sha: None,
            computed_on: chrono::NaiveDate::from_ymd_opt(2026, 8, 27).unwrap(),
            grain: "daily",
            value: 1.0,
            props: &serde_json::json!({}),
            source: "measured",
        })
        .await
        .unwrap();
        (pid, format!("test/bare-{uniq}"), metric_key)
    }

    async fn shared_count(pg: &PgStore, repo_key: &str) -> i64 {
        let n: (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.repository_metrics rm \
               JOIN sensei.repositories r ON r.id = rm.repository_id \
              WHERE r.repo_key = $1 AND rm.shared_at IS NOT NULL",
        )
        .bind(repo_key)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        n.0
    }

    /// Rows still queued: never marked, or recomputed since the mark. A
    /// re-pushed row that is never confirmed stays pending WITHOUT being
    /// un-marked — marks stand, staleness re-queues.
    async fn pending_count(pg: &PgStore, repo_key: &str) -> i64 {
        let n: (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.repository_metrics rm \
               JOIN sensei.repositories r ON r.id = rm.repository_id \
              WHERE r.repo_key = $1 AND (rm.shared_at IS NULL OR rm.modified_at > rm.shared_at)",
        )
        .bind(repo_key)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        n.0
    }

    /// Whether the row for one date is marked — the per-row verdict a
    /// same-(repo, metric) sibling needs.
    async fn shared_on(pg: &PgStore, repo_key: &str, computed_on: chrono::NaiveDate) -> bool {
        let n: (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.repository_metrics rm \
               JOIN sensei.repositories r ON r.id = rm.repository_id \
              WHERE r.repo_key = $1 AND rm.computed_on = $2 AND rm.shared_at IS NOT NULL",
        )
        .bind(repo_key)
        .bind(computed_on)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        n.0 > 0
    }

    /// A second row for the seed's (repo, metric) at another date — same
    /// identity except `computed_on`, so a stored match on (repo, metric)
    /// alone cannot tell them apart.
    async fn seed_sibling_row(
        pg: &PgStore,
        repo_key: &str,
        metric_key: &str,
        computed_on: chrono::NaiveDate,
    ) {
        let rid: (uuid::Uuid,) =
            sqlx_core::query_as::query_as("SELECT id FROM sensei.repositories WHERE repo_key = $1")
                .bind(repo_key)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        let mid: (uuid::Uuid,) =
            sqlx_core::query_as::query_as("SELECT id FROM sensei.metrics WHERE key = $1")
                .bind(metric_key)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        pg.upsert_workspace_metric_repo(&MetricRow {
            metric_id: &mid.0,
            repository_id: &rid.0,
            scope: "repo",
            identity: None,
            commit_sha: None,
            computed_on,
            grain: "daily",
            value: 2.0,
            props: &serde_json::json!({}),
            source: "measured",
        })
        .await
        .unwrap();
    }

    async fn push_state(pg: &PgStore, repo_key: &str) -> Option<(String, Option<String>)> {
        sqlx_core::query_as::query_as(
            "SELECT state, last_error FROM sensei.sync_state \
              WHERE entity = 'repository_metric' AND entity_key = $1 AND direction = 'push'",
        )
        .bind(repo_key)
        .fetch_optional(pg.pool())
        .await
        .unwrap()
    }

    async fn plan_state(pg: &PgStore, slot: &str) -> Option<(String, Option<String>)> {
        sqlx_core::query_as::query_as(
            "SELECT state, last_error FROM sensei.sync_state \
              WHERE entity = 'dojo_sync_plan' AND entity_key = $1 AND direction = 'pull'",
        )
        .bind(slot)
        .fetch_optional(pg.pool())
        .await
        .unwrap()
    }

    async fn repository_state(pg: &PgStore, repo_key: &str) -> Option<(String, Option<String>)> {
        sqlx_core::query_as::query_as(
            "SELECT state, last_error FROM sensei.sync_state \
              WHERE entity = 'repository' AND entity_key = $1 AND direction = 'push'",
        )
        .bind(repo_key)
        .fetch_optional(pg.pool())
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_failed_registration_is_recorded_rather_than_leaving_the_plan_reading_synced() {
        // Registration is the cycle's FIRST network call, and its failure used to
        // be a bare `?`. So a dōjō that was down aborted the persona BEFORE the
        // plan's `mark_sync_error` could run: the row from the last good pass
        // stayed `synced` and merely went stale. That is precisely the failure the
        // plan row's own comment says it exists to prevent, applied to the plan
        // and not to the call before it.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, _key, _m) = seed(&pg).await;
        let slot = format!("ztest-reg-{}", uuid::Uuid::new_v4());
        let plane = StubPlane {
            register_err: Some(
                "could not reach dōjō for the registration: connection refused".into(),
            ),
            ..Default::default()
        };

        let out = sync_persona(&pg, &slot, "tok", &plane, &toggles(), &test_key()).await;
        let state = plan_state(&pg, &slot).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;
        let _ = sqlx_core::query::query("DELETE FROM sensei.sync_state WHERE entity_key = $1")
            .bind(&slot)
            .execute(pg.pool())
            .await;

        assert!(out.is_err(), "the persona's cycle reports the failure");
        let (st, err) = state.expect("a failed registration is RECORDED, not just returned");
        assert_eq!(st, "error");
        assert!(
            err.unwrap_or_default().contains("connection refused"),
            "the transport's own reason is preserved"
        );
    }

    #[tokio::test]
    async fn a_dojo_that_refuses_the_session_says_sign_in_again_rather_than_reading_as_a_5xx() {
        // `is_rejection` was wired ONLY to the refresh leg. A 401/403 from
        // `/v1/you/*` came back as a raw string and was recorded exactly like a
        // 500 — so a revoked principal, a tightened RLS policy or a rotated
        // service-role key produced an unbounded 60s retry of a request that can
        // never succeed, while `GET /api/auth/status` kept answering signedIn.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, _key, _m) = seed(&pg).await;
        let slot = format!("ztest-401-{}", uuid::Uuid::new_v4());
        let plane = StubPlane {
            register: Some(RegisterResult { mapped: vec![], unmapped: vec![] }),
            plan_err: Some("dōjō returned 403 for the sync plan: row-level security".into()),
            ..Default::default()
        };

        let out = sync_persona(&pg, &slot, "tok", &plane, &toggles(), &test_key()).await;
        let state = plan_state(&pg, &slot).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;
        let _ = sqlx_core::query::query("DELETE FROM sensei.sync_state WHERE entity_key = $1")
            .bind(&slot)
            .execute(pg.pool())
            .await;

        let e = out.unwrap_err();
        assert!(e.contains("sign in again"), "a refusal must name its remedy, got: {e}");
        let (_st, err) = state.expect("recorded");
        assert!(
            err.unwrap_or_default().contains("sign in again"),
            "and the recorded row must carry it too — that row is the durable evidence"
        );
    }

    #[tokio::test]
    async fn a_server_fault_is_not_dressed_up_as_a_credential_problem() {
        // The other half, and the one that matters more: telling a user to sign
        // in again over a 500 sends them to re-authenticate for an outage they
        // did not cause. Only 401/403 are the server's verdict on the credential.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, _key, _m) = seed(&pg).await;
        let slot = format!("ztest-500-{}", uuid::Uuid::new_v4());
        let plane = StubPlane {
            plan_err: Some("dōjō returned 500 for the sync plan: boom".into()),
            ..Default::default()
        };

        let out = sync_persona(&pg, &slot, "tok", &plane, &toggles(), &test_key()).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;
        let _ = sqlx_core::query::query("DELETE FROM sensei.sync_state WHERE entity_key = $1")
            .bind(&slot)
            .execute(pg.pool())
            .await;

        let e = out.unwrap_err();
        assert!(!e.contains("sign in again"), "a 5xx is not a rejection, got: {e}");
        assert!(e.contains("boom"), "and the server's own reason survives");
    }

    #[tokio::test]
    async fn a_failed_push_is_recorded_and_marks_nothing_shared() {
        // Live bug #2. Deleting the `mark_sync_error` loop leaves the plan row
        // `synced` and the schedule `ok` while nothing ever arrives — the failure
        // is invisible.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            push: Some(Err("dōjō returned 500 for the metric push: boom".into())),
            ..Default::default()
        };

        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let state = push_state(&pg, &key).await;
        let shared = shared_count(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(out.is_err(), "the persona's cycle reports the failure");
        let (st, err) = state.expect("the push failure is RECORDED, not just logged");
        assert_eq!(st, "error");
        assert!(err.unwrap_or_default().contains("boom"), "the dōjō's reason is preserved");
        assert_eq!(shared, 0, "a failed push must not mark anything shared");
    }

    #[tokio::test]
    async fn a_dojo_that_refuses_the_push_names_its_remedy_too() {
        // The THIRD failure site. Registration and the plan were routed through
        // `record_plane_failure`, which classifies a 401/403 as "sign in again";
        // the push kept its own hand-rolled loop and did not. So the identical
        // refusal — a revoked principal, a tightened RLS policy, a rotated
        // service-role key — read as a remedy on two screens and as an
        // unexplained fault on the third, which is the only one the user has been
        // watching, because it is the one that carries their data.
        //
        // The push is also the site where it matters most: it is the LAST call in
        // the cycle, so a refusal here is the one that arrives after everything
        // else reported success.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            push: Some(Err("dōjō returned 403 for the metric push: row-level security".into())),
            ..Default::default()
        };

        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let state = push_state(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        let e = out.unwrap_err();
        assert!(e.contains("sign in again"), "a refusal must name its remedy, got: {e}");
        let (st, err) = state.expect("recorded");
        assert_eq!(st, "error");
        assert!(
            err.unwrap_or_default().contains("sign in again"),
            "and the RECORDED row must carry it — that row is the durable evidence, \
             and the returned string is gone as soon as the tick ends"
        );
    }

    /// A membership bound to a fresh persona slot (the #582 wiring
    /// fixture): persona row + membership row + link.
    async fn seed_persona_membership(pg: &PgStore, slot: &str) -> uuid::Uuid {
        let (persona_id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.personas (label, session_slot, verified_at) \
             VALUES ('ztest-sync-status', $1, now()) RETURNING id",
        )
        .bind(slot)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        let mid = uuid::Uuid::new_v4();
        pg.create_dojo_membership(&sensei_store::pg_store::NewDojoMembership {
            id: mid,
            registry_url: "http://localhost:7755".into(),
            tenant_key: "github/ztest".into(),
            dojo_url: "http://localhost:7755/x".into(),
            kind: "personal".into(),
            org_slugs: vec![],
            role: "contributor".into(),
            authenticated_via: "device_code".into(),
            attribution_default: "anonymous".into(),
            sync_status: "authenticating".into(),
        })
        .await
        .unwrap();
        pg.set_membership_persona(&mid, &persona_id).await.unwrap();
        mid
    }

    async fn cleanup_persona_membership(pg: &PgStore, slot: &str, mid: &uuid::Uuid) {
        let _ = sqlx_core::query::query(
            "DELETE FROM sensei.dojo_membership_personas WHERE membership_id = $1",
        )
        .bind(mid)
        .execute(pg.pool())
        .await;
        let _ = pg.delete_dojo_membership(mid).await;
        let _ = sqlx_core::query::query("DELETE FROM sensei.personas WHERE session_slot = $1")
            .bind(slot)
            .execute(pg.pool())
            .await;
    }

    /// **A SYNCED PERSONA'S MEMBERSHIPS READ HEALTHY (#582).** Until now
    /// every row sat at the join-time `authenticating` literal forever:
    /// the setter existed but nothing called it.
    #[tokio::test]
    async fn a_synced_persona_marks_its_memberships_healthy_with_heartbeat() {
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let slot = format!("ztest-hb-ok-{}", uuid::Uuid::new_v4());
        let mid = seed_persona_membership(&pg, &slot).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            ..Default::default()
        };
        let out = sync_persona(&pg, &slot, "tok", &plane, &toggles(), &test_key()).await;
        let row = pg.get_dojo_membership(&mid).await.unwrap().expect("membership");
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;
        cleanup_persona_membership(&pg, &slot, &mid).await;
        assert!(out.is_ok(), "{out:?}");
        assert_eq!(row.sync_status, "healthy");
        assert!(row.last_heartbeat_at.is_some(), "heartbeat stamped on sync success");
    }

    /// **AN EMPTY PLAN IS STILL A HEALTHY CONNECTION (#582).** The plan
    /// came back empty (nothing allowed, nothing denied): the cycle
    /// still reached `mark_synced`, so memberships stamp healthy.
    /// (The `Ok(None)` no-offer exit stamps at the same two call sites;
    /// the shared test DB's leftover rows make that exit unreachable
    /// from this fixture.)
    #[tokio::test]
    async fn an_empty_plan_marks_memberships_healthy_with_heartbeat() {
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, _key, _m) = seed(&pg).await;
        let slot = format!("ztest-hb-empty-{}", uuid::Uuid::new_v4());
        let mid = seed_persona_membership(&pg, &slot).await;
        let plane = StubPlane {
            register: Some(RegisterResult { mapped: vec![], unmapped: vec![] }),
            ..Default::default()
        };
        let out = sync_persona(&pg, &slot, "tok", &plane, &toggles(), &test_key()).await;
        let row = pg.get_dojo_membership(&mid).await.unwrap().expect("membership");
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;
        cleanup_persona_membership(&pg, &slot, &mid).await;
        assert!(out.is_ok(), "{out:?}");
        assert_eq!(row.sync_status, "healthy");
        assert!(row.last_heartbeat_at.is_some(), "heartbeat stamped on empty plan");
    }

    /// **A PUSH REFUSAL OVERWRITES THE SAME-CYCLE HEALTHY (#582).** The
    /// dōjō accepted the plan, then refused the credential on push: the
    /// membership must read `error`, not the healthy stamp from earlier
    /// in the same cycle.
    #[tokio::test]
    async fn a_push_refusal_marks_memberships_error() {
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let slot = format!("ztest-hb-403-{}", uuid::Uuid::new_v4());
        let mid = seed_persona_membership(&pg, &slot).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            push: Some(Err("dōjō returned 403 for the metric push: row-level security".into())),
            ..Default::default()
        };
        let out = sync_persona(&pg, &slot, "tok", &plane, &toggles(), &test_key()).await;
        let row = pg.get_dojo_membership(&mid).await.unwrap().expect("membership");
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;
        cleanup_persona_membership(&pg, &slot, &mid).await;
        assert!(out.is_err(), "the cycle reports the refusal");
        assert_eq!(row.sync_status, "error", "refusal overwrites healthy");
    }

    /// The token-branch contract the sync_status stamp relies on (#582):
    /// only credential refusals need sign-in; transient/local failures
    /// must not mark a membership `error`.
    #[test]
    fn only_credential_refusals_need_sign_in() {
        use crate::dojo_client::live_session::AuthError;
        assert!(AuthError::SignedOut.needs_sign_in());
        assert!(AuthError::Rejected("no".into()).needs_sign_in());
        assert!(!AuthError::Unreachable("down".into()).needs_sign_in());
        assert!(!AuthError::CredentialUnreadable("locked".into()).needs_sign_in());
    }

    #[tokio::test]
    async fn a_partial_acceptance_marks_only_what_was_not_refused() {
        // The livelock: gating the watermark on an EMPTY `rejected` meant one
        // permanently-refused row kept the whole window queued forever. `rejected[]`
        // names the rows, so the complement is markable.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, metric_key) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            push: Some(Ok(IngestResult {
                accepted: 0,
                rejected: vec![RejectedMetric {
                    repo_key: key.clone(),
                    metric: metric_key.clone(),
                    reason: "unknown_metric".into(),
                }],
                stored: None,
            })),
            ..Default::default()
        };

        let _ = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let shared = shared_count(&pg, &key).await;
        let state = push_state(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert_eq!(shared, 0, "the REFUSED row stays queued so it can be retried");
        let (st, _) = state.expect("a refusal is recorded");
        assert_eq!(st, "skipped", "the dōjō answered — a refusal is a decision, not a fault");
    }

    #[tokio::test]
    async fn a_refusal_is_recorded_against_the_repository_it_belongs_to() {
        // The batch is per PERSONA but a refusal is per ROW. Every repository in
        // the batch used to be marked `skipped` with a `why` assembled from the
        // first five rejections in the whole response — so a repository whose
        // rows all landed read `skipped: <some other repo's metric>:
        // unknown_metric`, which is a denial naming the wrong cause on a screen
        // whose entire job is to name causes.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid_a, key_a, metric_a) = seed(&pg).await;
        let (pid_b, key_b, _metric_b) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![
                    mapped(&key_a, &uuid::Uuid::new_v4().to_string()),
                    mapped(&key_b, &uuid::Uuid::new_v4().to_string()),
                ],
                denied: vec![],
            }),
            // Only repo A is refused. Repo B's rows were accepted.
            push: Some(Ok(IngestResult {
                accepted: 1,
                rejected: vec![RejectedMetric {
                    repo_key: key_a.clone(),
                    metric: metric_a.clone(),
                    reason: "unknown_metric".into(),
                }],
                stored: None,
            })),
            ..Default::default()
        };

        let _ = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let a = push_state(&pg, &key_a).await;
        let b = push_state(&pg, &key_b).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid_a, None, &[]).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid_b, None, &[]).await;

        let (state_a, why_a) = a.expect("the refused repository is recorded");
        assert_eq!(state_a, "skipped");
        assert!(
            why_a.unwrap_or_default().contains("unknown_metric"),
            "and it carries its OWN reason"
        );

        let (state_b, why_b) = b.expect("the accepted repository is recorded too");
        assert_eq!(state_b, "synced", "a repository nothing was refused for is not skipped");
        assert_eq!(why_b, None, "and it is not annotated with another repository's refusal");
    }

    /// Capture everything `f` logs (lib-test twin of main.rs's helper). Tests
    /// that assert on logs run a current-thread runtime INSIDE the capture: a
    /// multi-threaded runtime would hop threads and escape the thread-local
    /// subscriber.
    #[derive(Clone, Default)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
        type Writer = Capture;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn captured_logs(f: impl FnOnce()) -> String {
        use tracing_subscriber::layer::SubscriberExt as _;
        let cap = Capture::default();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().with_writer(cap.clone()).with_ansi(false));
        tracing::subscriber::with_default(subscriber, f);
        let bytes = cap.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        String::from_utf8(bytes).expect("utf8 logs")
    }

    /// Lines logged AT ERROR carrying `msg`. "Loud" is the error level, not a
    /// substring anywhere — an `info!` with the same words must not pass.
    fn error_lines_with<'l>(logs: &'l str, msg: &str) -> Vec<&'l str> {
        logs.lines().filter(|l| l.contains(" ERROR ") && l.contains(msg)).collect()
    }

    /// The bearer the log tests sync with: distinctive, so an assertion that
    /// it never appears in captured logs proves the token is never logged.
    const SECRET_TOK: &str = "tok-SECRET-ztest";

    fn current_thread_rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    // (a): every cycle complete names the dōjō it pushed to.
    #[test]
    fn cycle_complete_names_the_dojo_it_pushed_to() {
        let logs = captured_logs(|| {
            current_thread_rt().block_on(async {
                let pg = PgStore::connect_test().await.unwrap();
                let (pid, key, _) = seed(&pg).await;
                let plane = StubPlane {
                    url: "http://stub.invalid".into(),
                    plan: Some(SyncPlan {
                        allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                        denied: vec![],
                    }),
                    push: Some(Ok(IngestResult { accepted: 1, rejected: vec![], stored: None })),
                    ..Default::default()
                };
                sync_persona(&pg, "ztest-slot", SECRET_TOK, &plane, &toggles(), &test_key())
                    .await
                    .unwrap();
                sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[])
                    .await;
            })
        });
        assert!(logs.contains("dojo_sync: cycle complete"), "no complete line; logs:\n{logs}");
        assert!(
            logs.contains("dojo_url=http://stub.invalid"),
            "complete line names no dōjō; logs:\n{logs}"
        );
        assert!(!logs.contains("SECRET"), "the bearer must never reach the logs");
    }

    // (c): 0 accepted with a non-empty batch and no rejections marks nothing.
    #[tokio::test]
    async fn zero_accepted_with_an_empty_rejection_marks_nothing() {
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            push: Some(Ok(IngestResult { accepted: 0, rejected: vec![], stored: None })),
            ..Default::default()
        };
        sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await.unwrap();
        let shared = shared_count(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;
        assert_eq!(shared, 0, "0 accepted must mark nothing, not the complement");
    }

    #[test]
    fn zero_accepted_warns_that_it_marked_nothing() {
        let logs = captured_logs(|| {
            current_thread_rt().block_on(async {
                let pg = PgStore::connect_test().await.unwrap();
                let (pid, key, _) = seed(&pg).await;
                let plane = StubPlane {
                    plan: Some(SyncPlan {
                        allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                        denied: vec![],
                    }),
                    push: Some(Ok(IngestResult { accepted: 0, rejected: vec![], stored: None })),
                    ..Default::default()
                };
                sync_persona(&pg, "ztest-slot", SECRET_TOK, &plane, &toggles(), &test_key())
                    .await
                    .unwrap();
                sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[])
                    .await;
            })
        });
        // T2: level and phrase on ONE line — a WARN anywhere plus the phrase
        // on an INFO line must not pass.
        assert!(
            logs.lines().any(|l| l.contains(" WARN ") && l.contains("marking nothing")),
            "0 accepted must warn, on one line; logs:\n{logs}"
        );
        assert!(!logs.contains("SECRET"), "the bearer must never reach the logs");
    }

    // H2: with per-row confirmation, only stored rows are marked.
    #[tokio::test]
    async fn only_stored_rows_are_marked_when_the_dojo_confirms_per_row() {
        let pg = PgStore::connect_test().await.unwrap();
        let (pid_a, key_a, metric_a) = seed(&pg).await;
        let (pid_b, key_b, _) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![
                    mapped(&key_a, &uuid::Uuid::new_v4().to_string()),
                    mapped(&key_b, &uuid::Uuid::new_v4().to_string()),
                ],
                denied: vec![],
            }),
            push: Some(Ok(IngestResult {
                accepted: 2,
                rejected: vec![],
                stored: Some(vec![StoredMetricKey {
                    // The seed's fixed row identity (seed_at): repo scope,
                    // 2026-08-27, daily, no commit.
                    repo_key: key_a.clone(),
                    metric: metric_a.clone(),
                    scope: "repo".into(),
                    computed_on: "2026-08-27".into(),
                    grain: "daily".into(),
                    commit_sha: None,
                }]),
            })),
            ..Default::default()
        };
        sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await.unwrap();
        let shared_a = shared_count(&pg, &key_a).await;
        let shared_b = shared_count(&pg, &key_b).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid_a, None, &[]).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid_b, None, &[]).await;
        assert_eq!(shared_a, 1, "the confirmed row is marked");
        assert_eq!(shared_b, 0, "the unconfirmed row stays queued");
    }

    // H2/F5: the stored match is the FULL row key. Two rows of one
    // (repo, metric) on different dates, only the first echoed: a match on
    // (repo, metric) alone marks both.
    #[tokio::test]
    async fn only_the_echoed_row_is_marked_when_a_metric_has_two_dates() {
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, metric) = seed(&pg).await;
        let seed_day = chrono::NaiveDate::from_ymd_opt(2026, 8, 27).unwrap();
        let other_day = chrono::NaiveDate::from_ymd_opt(2026, 8, 26).unwrap();
        seed_sibling_row(&pg, &key, &metric, other_day).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            push: Some(Ok(IngestResult {
                accepted: 2,
                rejected: vec![],
                stored: Some(vec![StoredMetricKey {
                    repo_key: key.clone(),
                    metric: metric.clone(),
                    scope: "repo".to_string(),
                    computed_on: "2026-08-27".to_string(),
                    grain: "daily".to_string(),
                    commit_sha: None,
                }]),
            })),
            ..Default::default()
        };
        sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await.unwrap();
        let first = shared_on(&pg, &key, seed_day).await;
        let second = shared_on(&pg, &key, other_day).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;
        assert!(first, "the echoed row is marked");
        assert!(!second, "the unconfirmed date stays queued");
    }

    // H2: a row neither confirmed nor rejected is quiet twice, then loud —
    // while staying queued throughout. The verdict is honest from cycle 1
    // (skipped: rows outstanding); only the error waits for N.
    #[test]
    fn a_row_neither_confirmed_nor_rejected_is_loud_after_three_cycles() {
        let rt = current_thread_rt();
        let (pg, pid, key) = rt.block_on(async {
            let pg = PgStore::connect_test().await.unwrap();
            let (pid, key, _) = seed(&pg).await;
            (pg, pid, key)
        });
        let shortfall_plane = || StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            push: Some(Ok(IngestResult { accepted: 1, rejected: vec![], stored: Some(vec![]) })),
            ..Default::default()
        };
        let mut loud = vec![];
        let mut first_verdict = None;
        for i in 0..3 {
            let logs = captured_logs(|| {
                rt.block_on(async {
                    sync_persona(
                        &pg,
                        "ztest-slot",
                        SECRET_TOK,
                        &shortfall_plane(),
                        &toggles(),
                        &test_key(),
                    )
                    .await
                    .unwrap();
                })
            });
            loud.push(!error_lines_with(&logs, "stored confirmation missing").is_empty());
            assert!(!logs.contains("SECRET"), "the bearer must never reach the logs");
            if i == 0 {
                first_verdict = rt.block_on(async { push_state(&pg, &key).await });
            }
        }
        let (shared, state) = rt.block_on(async {
            let s = shared_count(&pg, &key).await;
            let st = push_state(&pg, &key).await;
            sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[])
                .await;
            (s, st)
        });
        assert_eq!(shared, 0, "unconfirmed rows stay queued");
        assert_eq!(loud, vec![false, false, true], "quiet twice, then loud");
        let (st1, why1) = first_verdict.expect("a verdict is recorded from cycle 1");
        assert_eq!(st1, "skipped", "the dashboard is honest while the log stays quiet");
        assert!(why1.unwrap_or_default().contains("stored confirmation"));
        let (st, why) = state.expect("a verdict is recorded");
        assert_eq!(st, "skipped");
        assert!(
            why.unwrap_or_default().contains("stored confirmation"),
            "the verdict must carry the cause"
        );
    }

    // H2: a confirming cycle resets the shortfall count (consecutive means
    // consecutive).
    #[test]
    fn a_confirming_cycle_resets_the_shortfall_count() {
        let rt = current_thread_rt();
        let (pg, pid, key, metric) = rt.block_on(async {
            let pg = PgStore::connect_test().await.unwrap();
            let (pid, key, metric) = seed(&pg).await;
            (pg, pid, key, metric)
        });
        let plan_for = || {
            Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            })
        };
        let short_plane = || StubPlane {
            plan: plan_for(),
            push: Some(Ok(IngestResult { accepted: 1, rejected: vec![], stored: Some(vec![]) })),
            ..Default::default()
        };
        let mut loud = vec![];
        // Cycles 1-2: shortfall.
        for _ in 0..2 {
            let logs = captured_logs(|| {
                rt.block_on(async {
                    sync_persona(
                        &pg,
                        "ztest-slot",
                        SECRET_TOK,
                        &short_plane(),
                        &toggles(),
                        &test_key(),
                    )
                    .await
                    .unwrap();
                })
            });
            loud.push(!error_lines_with(&logs, "stored confirmation missing").is_empty());
            assert!(!logs.contains("SECRET"), "the bearer must never reach the logs");
        }
        // Cycle 3: clean — the row is confirmed and marked.
        let logs = captured_logs(|| {
            rt.block_on(async {
                let plane = StubPlane {
                    plan: plan_for(),
                    push: Some(Ok(IngestResult {
                        accepted: 1,
                        rejected: vec![],
                        stored: Some(vec![StoredMetricKey {
                            repo_key: key.clone(),
                            metric: metric.clone(),
                            scope: "repo".into(),
                            computed_on: "2026-08-27".into(),
                            grain: "daily".into(),
                            commit_sha: None,
                        }]),
                    })),
                    ..Default::default()
                };
                sync_persona(&pg, "ztest-slot", SECRET_TOK, &plane, &toggles(), &test_key())
                    .await
                    .unwrap();
                // Recompute re-queues the same (repo, metric): the mark is
                // older than the row again.
                sqlx_core::query::query(
                    "UPDATE sensei.repository_metrics rm SET modified_at = now() \
                       FROM sensei.repositories r \
                      WHERE r.id = rm.repository_id AND r.repo_key = $1",
                )
                .bind(&key)
                .execute(pg.pool())
                .await
                .unwrap();
            })
        });
        loud.push(!error_lines_with(&logs, "stored confirmation missing").is_empty());
        assert!(!logs.contains("SECRET"), "the bearer must never reach the logs");
        // Cycles 4-6: shortfall again — the count restarted.
        for _ in 0..3 {
            let logs = captured_logs(|| {
                rt.block_on(async {
                    sync_persona(
                        &pg,
                        "ztest-slot",
                        SECRET_TOK,
                        &short_plane(),
                        &toggles(),
                        &test_key(),
                    )
                    .await
                    .unwrap();
                })
            });
            loud.push(!error_lines_with(&logs, "stored confirmation missing").is_empty());
            assert!(!logs.contains("SECRET"), "the bearer must never reach the logs");
        }
        let (shared, pending) = rt.block_on(async {
            let s = shared_count(&pg, &key).await;
            let p = pending_count(&pg, &key).await;
            sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[])
                .await;
            (s, p)
        });
        assert_eq!(shared, 1, "cycle 3's mark stands — marks are never un-made");
        assert_eq!(pending, 1, "the recomputed row is queued again, never confirmed");
        assert_eq!(
            loud,
            vec![false, false, false, false, false, true],
            "reset, then loud at 3 again"
        );
    }

    // H2: a cycle that pushes nothing for a key keeps its count (nothing was
    // tried, nothing was learned) — only a pushed-clean cycle resets.
    #[test]
    fn a_cycle_that_pushes_nothing_keeps_the_shortfall_count() {
        let rt = current_thread_rt();
        let (pg, pid, key) = rt.block_on(async {
            let pg = PgStore::connect_test().await.unwrap();
            let (pid, key, _) = seed(&pg).await;
            (pg, pid, key)
        });
        let short_plane = || StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            push: Some(Ok(IngestResult { accepted: 1, rejected: vec![], stored: Some(vec![]) })),
            ..Default::default()
        };
        let mut loud = vec![];
        for _ in 0..2 {
            let logs = captured_logs(|| {
                rt.block_on(async {
                    sync_persona(
                        &pg,
                        "ztest-slot",
                        SECRET_TOK,
                        &short_plane(),
                        &toggles(),
                        &test_key(),
                    )
                    .await
                    .unwrap();
                })
            });
            loud.push(!error_lines_with(&logs, "stored confirmation missing").is_empty());
            assert!(!logs.contains("SECRET"), "the bearer must never reach the logs");
        }
        // Gap cycle: the plan allows nothing, so nothing is pushed.
        let logs = captured_logs(|| {
            rt.block_on(async {
                let plane = StubPlane {
                    plan: Some(SyncPlan { allowed: vec![], denied: vec![] }),
                    ..Default::default()
                };
                sync_persona(&pg, "ztest-slot", SECRET_TOK, &plane, &toggles(), &test_key())
                    .await
                    .unwrap();
            })
        });
        loud.push(!error_lines_with(&logs, "stored confirmation missing").is_empty());
        assert!(!logs.contains("SECRET"), "the bearer must never reach the logs");
        // Third shortfall: loud, because the gap did not reset.
        let logs = captured_logs(|| {
            rt.block_on(async {
                sync_persona(
                    &pg,
                    "ztest-slot",
                    SECRET_TOK,
                    &short_plane(),
                    &toggles(),
                    &test_key(),
                )
                .await
                .unwrap();
            })
        });
        loud.push(!error_lines_with(&logs, "stored confirmation missing").is_empty());
        assert!(!logs.contains("SECRET"), "the bearer must never reach the logs");
        let shared = rt.block_on(async {
            let s = shared_count(&pg, &key).await;
            sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[])
                .await;
            s
        });
        assert_eq!(shared, 0, "unconfirmed rows stay queued");
        assert_eq!(loud, vec![false, false, false, true], "the gap keeps the count");
    }

    // L1: the streak is keyed per ROW at the call site, not just in the
    // tracker — one date confirmed every cycle must not clear another date's
    // streak through `push_allowed`. (Kills the computed_on-constant mutant
    // in `shortfall_key`: with a pair key the shared streak never passes 1.)
    #[test]
    fn a_confirmed_date_does_not_clear_another_dates_streak_through_push() {
        let rt = current_thread_rt();
        let (pg, pid, key, metric) = rt.block_on(async {
            let pg = PgStore::connect_test().await.unwrap();
            let (pid, key, metric) = seed(&pg).await;
            (pg, pid, key, metric)
        });
        let seed_day = chrono::NaiveDate::from_ymd_opt(2026, 8, 27).unwrap();
        let other_day = chrono::NaiveDate::from_ymd_opt(2026, 8, 26).unwrap();
        rt.block_on(seed_sibling_row(&pg, &key, &metric, other_day));
        // Every cycle confirms the seed date and never the other one.
        let confirming_plane = || StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            push: Some(Ok(IngestResult {
                accepted: 1,
                rejected: vec![],
                stored: Some(vec![StoredMetricKey {
                    repo_key: key.clone(),
                    metric: metric.clone(),
                    scope: "repo".to_string(),
                    computed_on: "2026-08-27".to_string(),
                    grain: "daily".to_string(),
                    commit_sha: None,
                }]),
            })),
            ..Default::default()
        };
        let mut loud = vec![];
        for _ in 0..3 {
            let logs = captured_logs(|| {
                rt.block_on(async {
                    sync_persona(
                        &pg,
                        "ztest-slot",
                        SECRET_TOK,
                        &confirming_plane(),
                        &toggles(),
                        &test_key(),
                    )
                    .await
                    .unwrap();
                    // Recompute the confirmed date so it is offered — and
                    // confirmed — again next cycle.
                    sqlx_core::query::query(
                        "UPDATE sensei.repository_metrics rm SET modified_at = now() \
                          WHERE rm.repository_id = (SELECT id FROM sensei.repositories \
                                                     WHERE repo_key = $1) \
                            AND rm.computed_on = date '2026-08-27'",
                    )
                    .bind(&key)
                    .execute(pg.pool())
                    .await
                    .unwrap();
                })
            });
            loud.push(!error_lines_with(&logs, "stored confirmation missing").is_empty());
            assert!(!logs.contains("SECRET"), "the Bearer [REDACTED] never reach the logs");
        }
        let (confirmed, unconfirmed) = rt.block_on(async {
            let c = shared_on(&pg, &key, seed_day).await;
            let u = shared_on(&pg, &key, other_day).await;
            sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[])
                .await;
            (c, u)
        });
        assert_eq!(
            loud,
            vec![false, false, true],
            "the never-confirmed date goes loud at 3 while the other confirms"
        );
        assert!(confirmed, "the echoed date is marked");
        assert!(!unconfirmed, "the never-confirmed date stays queued");
    }

    // H2/F4: a loud row waits its backoff, then is re-offered. Three
    // shortfall cycles go loud; the fourth offers nothing for it; once the
    // backoff has elapsed it is pushed again. (The backoff length is the
    // implementation's — the test only pins wait-then-reoffer, moving the
    // clock with SQL rather than waiting real hours.)
    #[test]
    fn a_loud_row_waits_its_backoff_then_is_re_offered() {
        let rt = current_thread_rt();
        let (pg, pid, key) = rt.block_on(async {
            let pg = PgStore::connect_test().await.unwrap();
            let (pid, key, _) = seed(&pg).await;
            (pg, pid, key)
        });
        let short_plane = || StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            push: Some(Ok(IngestResult { accepted: 1, rejected: vec![], stored: Some(vec![]) })),
            ..Default::default()
        };
        for _ in 0..3 {
            rt.block_on(sync_persona(
                &pg,
                "ztest-slot",
                "tok",
                &short_plane(),
                &toggles(),
                &test_key(),
            ))
            .unwrap();
        }
        // Still queued — never confirmed, never marked. (Pre-implementation
        // this is where the test fails: the complement marks it in cycle 1,
        // which is exactly the bug the backoff builds on.)
        let pending = rt.block_on(pending_count(&pg, &key));
        assert_eq!(pending, 1, "the unconfirmed row stays queued through the loud cycles");
        // Fourth cycle: the loud row waits.
        let waiting = short_plane();
        rt.block_on(sync_persona(&pg, "ztest-slot", "tok", &waiting, &toggles(), &test_key()))
            .unwrap();
        let waited = waiting.pushed_rows.lock().unwrap().clone();
        // The backoff elapses: the row is offered again.
        rt.block_on(async {
            sqlx_core::query::query(
                "UPDATE sensei.repository_metrics rm SET next_attempt_at = now() - interval '1 minute'
                  FROM sensei.repositories r
                 WHERE r.id = rm.repository_id AND r.repo_key = $1",
            )
            .bind(&key)
            .execute(pg.pool())
            .await
            .unwrap();
        });
        let reoffered = short_plane();
        rt.block_on(sync_persona(&pg, "ztest-slot", "tok", &reoffered, &toggles(), &test_key()))
            .unwrap();
        let offered_again = reoffered.pushed_rows.lock().unwrap().clone();
        rt.block_on(async {
            sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[])
                .await;
        });
        assert!(waited.is_empty(), "the loud row waits its backoff, offered: {waited:?}");
        assert_eq!(offered_again.len(), 1, "elapsed backoff re-offers the row");
        assert_eq!(offered_again[0].0, key);
    }

    // H2 version gate: a dōjō that predates per-row confirmation keeps the
    // complement marks. Green before and after — it pins that phase B must
    // not break old dōjōs.
    #[tokio::test]
    async fn a_dojo_without_stored_keeps_complement_marks() {
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            push: Some(Ok(IngestResult { accepted: 1, rejected: vec![], stored: None })),
            ..Default::default()
        };
        sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await.unwrap();
        let shared = shared_count(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;
        assert_eq!(shared, 1, "legacy shape still marks the complement");
    }

    // H2 edge: rejected wins over confirmed (a row in both lists stays queued).
    // Green before and after — it pins the new path's priority.
    #[tokio::test]
    async fn a_rejected_row_is_not_marked_even_when_also_confirmed() {
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, metric) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            push: Some(Ok(IngestResult {
                accepted: 1,
                rejected: vec![RejectedMetric {
                    repo_key: key.clone(),
                    metric: metric.clone(),
                    reason: "unknown_metric".into(),
                }],
                stored: Some(vec![StoredMetricKey {
                    repo_key: key.clone(),
                    metric: metric.clone(),
                    scope: "repo".into(),
                    computed_on: "2026-08-27".into(),
                    grain: "daily".into(),
                    commit_sha: None,
                }]),
            })),
            ..Default::default()
        };
        sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await.unwrap();
        let shared = shared_count(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;
        assert_eq!(shared, 0, "rejected wins");
    }

    // F7: a legacy shape that rejects SOME rows names the rows it kept but
    // cannot say which of the rest fell short — so it marks nothing at all.
    #[tokio::test]
    async fn a_partially_rejected_legacy_push_marks_nothing() {
        let pg = PgStore::connect_test().await.unwrap();
        let (pid_a, key_a, metric_a) = seed(&pg).await;
        let (pid_b, key_b, _) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![
                    mapped(&key_a, &uuid::Uuid::new_v4().to_string()),
                    mapped(&key_b, &uuid::Uuid::new_v4().to_string()),
                ],
                denied: vec![],
            }),
            push: Some(Ok(IngestResult {
                accepted: 0,
                rejected: vec![RejectedMetric {
                    repo_key: key_a.clone(),
                    metric: metric_a.clone(),
                    reason: "unknown_metric".into(),
                }],
                stored: None,
            })),
            ..Default::default()
        };
        sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await.unwrap();
        let shared_a = shared_count(&pg, &key_a).await;
        let shared_b = shared_count(&pg, &key_b).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid_a, None, &[]).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid_b, None, &[]).await;
        assert_eq!(shared_a, 0, "the rejected row stays queued");
        assert_eq!(shared_b, 0, "the unaccounted row stays queued too");
    }

    // F7: accepted < pushed - rejected is a SILENT shortfall on a legacy
    // shape — the count admits a row fell short without saying which.
    #[tokio::test]
    async fn a_count_shortfall_on_a_legacy_push_marks_nothing() {
        let pg = PgStore::connect_test().await.unwrap();
        let (pid_a, key_a, _) = seed(&pg).await;
        let (pid_b, key_b, _) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![
                    mapped(&key_a, &uuid::Uuid::new_v4().to_string()),
                    mapped(&key_b, &uuid::Uuid::new_v4().to_string()),
                ],
                denied: vec![],
            }),
            push: Some(Ok(IngestResult { accepted: 1, rejected: vec![], stored: None })),
            ..Default::default()
        };
        sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await.unwrap();
        let shared_a = shared_count(&pg, &key_a).await;
        let shared_b = shared_count(&pg, &key_b).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid_a, None, &[]).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid_b, None, &[]).await;
        assert_eq!(shared_a, 0, "a silent shortfall marks nothing");
        assert_eq!(shared_b, 0, "a silent shortfall marks nothing");
    }

    // F7: both mark-nothing legacy shapes say so loudly.
    #[test]
    fn legacy_mark_nothing_shapes_warn() {
        enum Shape {
            PartialRejected,
            CountShortfall,
        }
        fn run_shape(rt: &tokio::runtime::Runtime, pg: &PgStore, shape: Shape) -> String {
            let (pid_a, key_a, metric_a) = rt.block_on(seed(pg));
            let (pid_b, key_b, _) = rt.block_on(seed(pg));
            let push = match shape {
                Shape::PartialRejected => IngestResult {
                    accepted: 0,
                    rejected: vec![RejectedMetric {
                        repo_key: key_a.clone(),
                        metric: metric_a.clone(),
                        reason: "unknown_metric".into(),
                    }],
                    stored: None,
                },
                Shape::CountShortfall => {
                    IngestResult { accepted: 1, rejected: vec![], stored: None }
                }
            };
            let plane = StubPlane {
                plan: Some(SyncPlan {
                    allowed: vec![
                        mapped(&key_a, &uuid::Uuid::new_v4().to_string()),
                        mapped(&key_b, &uuid::Uuid::new_v4().to_string()),
                    ],
                    denied: vec![],
                }),
                push: Some(Ok(push)),
                ..Default::default()
            };
            let logs = captured_logs(|| {
                rt.block_on(sync_persona(
                    pg,
                    "ztest-slot",
                    SECRET_TOK,
                    &plane,
                    &toggles(),
                    &test_key(),
                ))
                .unwrap();
            });
            rt.block_on(async {
                sensei_store::pg_store::test_support::cleanup_metrics_fixture(
                    pg,
                    &pid_a,
                    None,
                    &[],
                )
                .await;
                sensei_store::pg_store::test_support::cleanup_metrics_fixture(
                    pg,
                    &pid_b,
                    None,
                    &[],
                )
                .await;
            });
            assert!(!logs.contains("SECRET"), "the bearer must never reach the logs");
            logs
        }

        let rt = current_thread_rt();
        let pg = rt.block_on(PgStore::connect_test()).unwrap();
        // T2: level and phrase on ONE line — a WARN anywhere plus the phrase
        // on an INFO line must not pass.
        let partial = run_shape(&rt, &pg, Shape::PartialRejected);
        assert!(
            partial.lines().any(|l| l.contains(" WARN ") && l.contains("marking nothing")),
            "partial-rejected legacy must warn; logs:\n{partial}"
        );
        let shortfall = run_shape(&rt, &pg, Shape::CountShortfall);
        assert!(
            shortfall.lines().any(|l| l.contains(" WARN ") && l.contains("marking nothing")),
            "count shortfall must warn; logs:\n{shortfall}"
        );
    }

    // F8: the stored:None complement keeps old dōjōs working, but says so —
    // once per cycle (not per row), naming the dōjō — until the complement
    // goes away (backlog: remove when every supported dōjō returns stored).
    #[test]
    fn stored_none_complement_marks_but_warns_once_naming_the_dojo() {
        let rt = current_thread_rt();
        let pg = rt.block_on(PgStore::connect_test()).unwrap();
        let (pid_a, key_a, _) = rt.block_on(seed(&pg));
        let (pid_b, key_b, _) = rt.block_on(seed(&pg));
        let plane = StubPlane {
            url: "http://stub.invalid".into(),
            plan: Some(SyncPlan {
                allowed: vec![
                    mapped(&key_a, &uuid::Uuid::new_v4().to_string()),
                    mapped(&key_b, &uuid::Uuid::new_v4().to_string()),
                ],
                denied: vec![],
            }),
            push: Some(Ok(IngestResult { accepted: 2, rejected: vec![], stored: None })),
            ..Default::default()
        };
        let logs = captured_logs(|| {
            rt.block_on(sync_persona(
                &pg,
                "ztest-slot",
                SECRET_TOK,
                &plane,
                &toggles(),
                &test_key(),
            ))
            .unwrap();
        });
        let (shared_a, shared_b) = rt
            .block_on(async { (shared_count(&pg, &key_a).await, shared_count(&pg, &key_b).await) });
        rt.block_on(async {
            sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid_a, None, &[])
                .await;
            sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid_b, None, &[])
                .await;
        });
        assert_eq!(shared_a, 1, "the legacy complement still marks");
        assert_eq!(shared_b, 1, "the legacy complement still marks");
        let warns: Vec<_> = logs
            .lines()
            .filter(|l| {
                l.contains(" WARN ")
                    && l.contains("unconfirmed")
                    && l.contains("dojo_url=http://stub.invalid")
            })
            .collect();
        assert_eq!(warns.len(), 1, "one complement warn per cycle, naming the dōjō; logs:\n{logs}");
        assert!(!logs.contains("SECRET"), "the bearer must never reach the logs");
    }

    #[tokio::test]
    async fn an_empty_allow_list_pushes_nothing_and_does_not_error() {
        // The plan is an allow-list: an empty one means "sync nothing", which is a
        // legitimate answer and must not look like a failure.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan { allowed: vec![], denied: vec![] }),
            ..Default::default()
        };

        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let calls = *plane.push_calls.lock().unwrap();
        let shared = shared_count(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(out.is_ok(), "nothing allowed is not an error");
        assert_eq!(calls, 0, "and nothing is sent");
        assert_eq!(shared, 0);
    }

    #[tokio::test]
    async fn a_machine_with_nothing_locally_elected_still_asks_the_dojo() {
        // B1, docs/spec/dojo/daemon-sync.md §8a. The cycle used to open with
        // `shared_repositories(); if shared.is_empty() { return Ok(()) }`, so a new
        // employee whose only repository is the org-mandated private one returned
        // BEFORE register, BEFORE the plan, before any push — the mandate
        // structurally unreachable for exactly the population it serves.
        //
        // The daemon cannot pre-filter on "is this mandated": it holds no local fact
        // that answers it. Only the plan does. So it has to ASK first and filter
        // after, and this test is the one that says asking happened.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed_at(&pg, "private").await;
        let plane = StubPlane {
            plan: Some(SyncPlan { allowed: vec![], denied: vec![] }),
            ..Default::default()
        };

        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let offered = plane.offered.lock().unwrap().clone();
        let plans = *plane.plan_calls.lock().unwrap();
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(out.is_ok(), "{out:?}");
        assert!(
            offered.contains(&key),
            "the unelected repository must be DISCLOSED — the dōjō is the only party \
             that can know it is org-mandated; got {} keys, none of them {key}",
            offered.len()
        );
        assert_eq!(plans, 1, "and the plan must be fetched, not short-circuited past");
    }

    /// Forget the shared test persona's accepted offer — as a new day or a
    /// restart does — so one test's registration cannot stand in for another's.
    async fn forget_registration(_pg: &PgStore, slot: &str) {
        super::ACCEPTED_OFFERS.lock().unwrap().remove(slot);
    }

    /// A slot unique to one test. ACCEPTED_OFFERS is process-global, so
    /// tests that depend on its contents (forget + re-register) must not
    /// share a slot with parallel tests — a neighbour's registration or
    /// forget between two cycles made these assertions order-dependent.
    fn unique_slot() -> String {
        format!("ztest-slot-{}", uuid::Uuid::new_v4())
    }

    fn times_offered(plane: &StubPlane, key: &str) -> usize {
        plane.offered.lock().unwrap().iter().filter(|k| *k == key).count()
    }

    /// 2026-12-09: every cycle re-registered every cloned repository — ~160
    /// `register_repository` calls an hour against a dōjō that already had them
    /// all, each a Supabase log line. An offer the dōjō accepted today is not sent again.
    #[tokio::test]
    async fn an_offer_the_dojo_accepted_today_is_not_registered_again() {
        let pg = PgStore::connect_test().await.unwrap();
        let slot = unique_slot();
        forget_registration(&pg, &slot).await;
        let (pid, key, _m) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan { allowed: vec![], denied: vec![] }),
            ..Default::default()
        };

        let first = sync_persona(&pg, &slot, "tok", &plane, &toggles(), &test_key()).await;
        let second = sync_persona(&pg, &slot, "tok", &plane, &toggles(), &test_key()).await;
        let offered = times_offered(&plane, &key);
        let plans = *plane.plan_calls.lock().unwrap();
        forget_registration(&pg, &slot).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(first.is_ok() && second.is_ok(), "{first:?} / {second:?}");
        assert_eq!(offered, 1, "the unchanged offer is registered once, not every cycle");
        assert_eq!(plans, 2, "the plan is still read every cycle — only registration is skipped");
    }

    #[tokio::test]
    async fn a_newly_cloned_repository_is_registered_on_the_next_cycle() {
        let pg = PgStore::connect_test().await.unwrap();
        let slot = unique_slot();
        forget_registration(&pg, &slot).await;
        let (pid, key, _m) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan { allowed: vec![], denied: vec![] }),
            ..Default::default()
        };

        let first = sync_persona(&pg, &slot, "tok", &plane, &toggles(), &test_key()).await;
        let uniq = uuid::Uuid::new_v4();
        sensei_store::pg_store::test_support::seed_bare_repository(&pg, &pid, &uniq).await;
        let new_key = format!("test/bare-{uniq}");
        let second = sync_persona(&pg, &slot, "tok", &plane, &toggles(), &test_key()).await;
        let (old, new) = (times_offered(&plane, &key), times_offered(&plane, &new_key));
        forget_registration(&pg, &slot).await;
        sqlx_core::query::query("DELETE FROM sensei.repositories WHERE repo_key = $1")
            .bind(&new_key)
            .execute(pg.pool())
            .await
            .ok();
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(first.is_ok() && second.is_ok(), "{first:?} / {second:?}");
        assert_eq!(new, 1, "the new clone must reach the dōjō");
        assert_eq!(old, 2, "registration sends the whole offer, as it always has");
    }

    #[tokio::test]
    async fn a_failed_registration_is_sent_again_on_the_next_cycle() {
        let pg = PgStore::connect_test().await.unwrap();
        let slot = unique_slot();
        forget_registration(&pg, &slot).await;
        let (pid, key, _m) = seed(&pg).await;
        let failing =
            StubPlane { register_err: Some("dōjō returned 502".into()), ..Default::default() };
        let healthy = StubPlane {
            plan: Some(SyncPlan { allowed: vec![], denied: vec![] }),
            ..Default::default()
        };

        let first = sync_persona(&pg, &slot, "tok", &failing, &toggles(), &test_key()).await;
        let second = sync_persona(&pg, &slot, "tok", &healthy, &toggles(), &test_key()).await;
        let retried = times_offered(&healthy, &key);
        forget_registration(&pg, &slot).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(first.is_err(), "the failure is reported");
        assert!(second.is_ok(), "{second:?}");
        assert_eq!(retried, 1, "a registration that failed is not remembered as sent");
    }

    /// The dōjō cannot say it lost a registration, so the offer is sent again
    /// once a day however little changed; a membership joined since is sent at once.
    #[test]
    fn the_offer_fingerprint_moves_with_the_day_the_offer_and_the_memberships() {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
        let bare = |repo_key: &'static str, name: &'static str| RepoInput {
            repo_key,
            remote_url: None,
            name,
            workspace: None,
            tracked_branches: vec![],
        };
        let offer = [bare("github.com/a/b", "b")];
        let more = [bare("github.com/a/b", "b"), bare("github.com/a/c", "c")];
        let joined = ["m1:github.com/acme".to_string()];
        let base = offer_digest(&offer, &[], day).unwrap();

        assert_eq!(base, offer_digest(&offer, &[], day).unwrap(), "stable for the same inputs");
        assert_ne!(base, offer_digest(&offer, &[], day.succ_opt().unwrap()).unwrap(), "the day");
        assert_ne!(base, offer_digest(&more, &[], day).unwrap(), "the offer");
        assert_ne!(base, offer_digest(&offer, &joined, day).unwrap(), "the memberships");
    }

    #[tokio::test]
    async fn an_unparseable_tenant_id_is_skipped_without_failing_the_cycle() {
        // The dōjō sending a non-uuid tenant id is a bug on one side or the other.
        // It must not be written as a placeholder, and must not take the cycle down.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let mut bad = mapped(&key, "not-a-uuid");
        bad.tenant_id = "not-a-uuid".into();
        let plane = StubPlane {
            register: Some(RegisterResult { mapped: vec![bad], unmapped: vec![] }),
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            ..Default::default()
        };

        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let stored: (Option<uuid::Uuid>,) = sqlx_core::query_as::query_as(
            "SELECT tenant_id FROM sensei.repositories WHERE repo_key = $1",
        )
        .bind(&key)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(out.is_ok(), "one bad tenant id does not fail the cycle");
        assert_eq!(stored.0, None, "and nothing plausible-looking is written in its place");
    }

    #[tokio::test]
    async fn a_successful_push_marks_the_rows_and_records_synced() {
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            ..Default::default()
        };

        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let sent = plane.pushed_rows.lock().unwrap().clone();
        let shared = shared_count(&pg, &key).await;
        let state = push_state(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(out.is_ok());
        assert_eq!(sent.len(), 1, "the allowed repo's row is sent");
        assert_eq!(shared, 1, "and marked shared so the next cycle does not re-send it");
        assert_eq!(state.expect("recorded").0, "synced");
    }

    #[tokio::test]
    async fn a_denied_repository_is_never_pushed() {
        // Entitlement: the daemon syncs the set it was HANDED. A repo in `denied`
        // must not reach the wire even though it passed gate 1 locally.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![],
                denied: vec![DeniedRepo {
                    repo_key: key.clone(),
                    tenant: "organization/ztest".into(),
                    reason: "no_seat".into(),
                }],
            }),
            ..Default::default()
        };

        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let sent = plane.pushed_rows.lock().unwrap().clone();
        let shared = shared_count(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(out.is_ok());
        assert!(sent.is_empty(), "a denied repository's rows never reach the wire");
        assert_eq!(shared, 0);
    }

    #[tokio::test]
    async fn a_mandated_repository_is_pushed_although_the_user_elected_nothing() {
        // B2, docs/spec/dojo/daemon-sync.md §8a and scenario F of §8b. The mandate:
        // an organization's own PRIVATE code, on the organization's subscription,
        // under the organization's governance obligation. The user's local
        // `visibility` is `private` and — for this one class of repository —
        // irrelevant. Fixing the offer set (B1) does nothing here: the push query
        // carried gate 1 in SQL of its own, so a correctly registered, correctly
        // PLANNED repository still had every metric row excluded at push time.
        //
        // The allow-list IS the decision. It comes from `dojo.all_my_repositories`,
        // which is `may_share AND elected` — so re-testing the local flag here would
        // be a second derivation of a question the dōjō already answered.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed_at(&pg, "private").await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            ..Default::default()
        };

        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let sent = plane.pushed_rows.lock().unwrap().clone();
        let shared = shared_count(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(out.is_ok(), "{out:?}");
        assert_eq!(
            sent.iter().filter(|(r, _)| r == &key).count(),
            1,
            "a repository the PLAN allows is pushed even though the user elected \
             nothing locally — that is what the org mandate means"
        );
        assert_eq!(shared, 1, "and its row is watermarked so the next cycle does not re-send it");
    }

    #[tokio::test]
    async fn a_repository_that_is_neither_elected_nor_allowed_is_never_pushed() {
        // The other half of B2, and the reason dropping `visibility = 'shared'` from
        // the push query is safe: the allow-list still bounds it absolutely. Two
        // repositories in ONE cycle, so this proves a per-repository filter rather
        // than "the pass happened to send nothing".
        let pg = PgStore::connect_test().await.unwrap();
        let (allowed_pid, allowed_key, _am) = seed_at(&pg, "shared").await;
        let (excluded_pid, excluded_key, _em) = seed_at(&pg, "private").await;
        let plane = StubPlane {
            plan: Some(SyncPlan {
                allowed: vec![mapped(&allowed_key, &uuid::Uuid::new_v4().to_string())],
                denied: vec![],
            }),
            ..Default::default()
        };

        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let sent = plane.pushed_rows.lock().unwrap().clone();
        let offered = plane.offered.lock().unwrap().clone();
        let excluded_shared = shared_count(&pg, &excluded_key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &allowed_pid, None, &[])
            .await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(
            &pg,
            &excluded_pid,
            None,
            &[],
        )
        .await;

        assert!(out.is_ok(), "{out:?}");
        assert!(
            offered.contains(&excluded_key),
            "it was still OFFERED — disclosure is the clone, the decision is the dōjō's"
        );
        assert!(
            sent.iter().any(|(r, _)| r == &allowed_key),
            "the allowed repository's row is pushed"
        );
        assert!(
            !sent.iter().any(|(r, _)| r == &excluded_key),
            "a repository the plan did not allow must not reach the wire, whatever its \
             local visibility says"
        );
        assert_eq!(excluded_shared, 0, "and nothing about it is marked shared");
    }

    #[tokio::test]
    async fn an_unmapped_repository_is_reported_and_not_pushed() {
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let plane = StubPlane {
            register: Some(RegisterResult {
                mapped: vec![],
                unmapped: vec![UnmappedRepo {
                    repo_key: key.clone(),
                    reason: "unknown_host".into(),
                }],
            }),
            plan: Some(SyncPlan { allowed: vec![], denied: vec![] }),
            ..Default::default()
        };

        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let sent = plane.pushed_rows.lock().unwrap().clone();
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(out.is_ok(), "an unmapped repository is a reportable outcome, not a failure");
        assert!(sent.is_empty());
    }

    #[tokio::test]
    async fn an_unmapped_repository_is_recorded_skipped_with_its_reason() {
        // G1: an unmapped repository used to be only logged, so neither the
        // database nor the status screen held a row for it. The verdict is now
        // recorded: skipped, with the dōjō's reason namespaced under `unmapped:`.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let plane = StubPlane {
            register: Some(RegisterResult {
                mapped: vec![],
                unmapped: vec![UnmappedRepo {
                    repo_key: key.clone(),
                    reason: "no_connection".into(),
                }],
            }),
            plan: Some(SyncPlan { allowed: vec![], denied: vec![] }),
            ..Default::default()
        };

        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let verdict = repository_state(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(out.is_ok(), "{out:?}");
        let (state, why) = verdict.expect("the unmapped repository has a verdict row");
        assert_eq!(state, "skipped");
        assert_eq!(why.as_deref(), Some("unmapped:no_connection"));
    }

    #[tokio::test]
    async fn a_denied_repository_is_recorded_skipped_with_the_dojo_reason() {
        // A refusal is not a failure: it is recorded `skipped`, never `error`,
        // carrying the dōjō's reason verbatim under `denied:`.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let plane = StubPlane {
            register: Some(RegisterResult {
                mapped: vec![mapped(&key, &uuid::Uuid::new_v4().to_string())],
                unmapped: vec![],
            }),
            plan: Some(SyncPlan {
                allowed: vec![],
                denied: vec![DeniedRepo {
                    repo_key: key.clone(),
                    tenant: "organization/ztest".into(),
                    reason: "not_subscribed".into(),
                }],
            }),
            ..Default::default()
        };

        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let verdict = repository_state(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(out.is_ok(), "{out:?}");
        let (state, why) = verdict.expect("the denied repository has a verdict row");
        assert_eq!(state, "skipped");
        assert_eq!(why.as_deref(), Some("denied:not_subscribed"));
    }

    #[tokio::test]
    async fn an_allowed_repository_is_recorded_synced() {
        // The positive verdict: a repository the plan allows reads `synced`
        // with no annotation.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let tid = uuid::Uuid::new_v4().to_string();
        let plane = StubPlane {
            register: Some(RegisterResult { mapped: vec![mapped(&key, &tid)], unmapped: vec![] }),
            plan: Some(SyncPlan { allowed: vec![mapped(&key, &tid)], denied: vec![] }),
            ..Default::default()
        };

        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let verdict = repository_state(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(out.is_ok(), "{out:?}");
        let (state, why) = verdict.expect("the allowed repository has a verdict row");
        assert_eq!(state, "synced");
        assert_eq!(why, None);
    }

    #[tokio::test]
    async fn a_failed_workspace_filing_is_partial_and_names_the_error() {
        // Filing under the workspace failed though the registration stood
        // (#299): the verdict is `partial`, naming the dōjō's error — not
        // `synced`, which would claim the workspace filing happened.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let tid = uuid::Uuid::new_v4().to_string();
        let mut registered = mapped(&key, &tid);
        registered.workspace_error = Some("workspace 'ztest' not found".into());
        let plane = StubPlane {
            register: Some(RegisterResult { mapped: vec![registered], unmapped: vec![] }),
            plan: Some(SyncPlan { allowed: vec![mapped(&key, &tid)], denied: vec![] }),
            ..Default::default()
        };

        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let verdict = repository_state(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(out.is_ok(), "{out:?}");
        let (state, why) = verdict.expect("the misfiled repository has a verdict row");
        assert_eq!(state, "partial");
        assert!(
            why.unwrap_or_default().contains("workspace 'ztest' not found"),
            "the verdict names the filing error"
        );
    }

    #[tokio::test]
    async fn a_repository_that_later_maps_flips_from_skipped_to_synced() {
        // The verdict row is overwritten, never appended: connecting the forge
        // org turns yesterday's `skipped` into today's `synced`, clearing the
        // stale reason with it. A day apart: an offer the dōjō answered today
        // is not sent again until the next (`register_offer`).
        let pg = PgStore::connect_test().await.unwrap();
        let slot = unique_slot();
        forget_registration(&pg, &slot).await;
        let (pid, key, _m) = seed(&pg).await;
        let tid = uuid::Uuid::new_v4().to_string();
        let before = StubPlane {
            register: Some(RegisterResult {
                mapped: vec![],
                unmapped: vec![UnmappedRepo {
                    repo_key: key.clone(),
                    reason: "no_connection".into(),
                }],
            }),
            plan: Some(SyncPlan { allowed: vec![], denied: vec![] }),
            ..Default::default()
        };
        let after = StubPlane {
            register: Some(RegisterResult { mapped: vec![mapped(&key, &tid)], unmapped: vec![] }),
            plan: Some(SyncPlan { allowed: vec![mapped(&key, &tid)], denied: vec![] }),
            ..Default::default()
        };

        let first = sync_persona(&pg, &slot, "tok", &before, &toggles(), &test_key()).await;
        let was = repository_state(&pg, &key).await;
        forget_registration(&pg, &slot).await; // the next day
        let second = sync_persona(&pg, &slot, "tok", &after, &toggles(), &test_key()).await;
        let now = repository_state(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(first.is_ok(), "{first:?}");
        assert_eq!(
            was.as_ref().map(|(s, _)| s.as_str()),
            Some("skipped"),
            "the unmapped pass records skipped"
        );
        assert!(second.is_ok(), "{second:?}");
        let (state, why) = now.expect("the mapped pass overwrites the row");
        assert_eq!(state, "synced");
        assert_eq!(why, None, "and the stale reason is cleared with it");
    }

    #[tokio::test]
    async fn a_repository_in_both_registration_answers_gets_one_verdict() {
        // The planner's own comment allows a repository to appear in
        // both registration answers; one statement must then still write ONE row.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let tid = uuid::Uuid::new_v4().to_string();
        let plane = StubPlane {
            register: Some(RegisterResult {
                mapped: vec![mapped(&key, &tid)],
                unmapped: vec![UnmappedRepo {
                    repo_key: key.clone(),
                    reason: "no_connection".into(),
                }],
            }),
            plan: Some(SyncPlan {
                allowed: vec![],
                denied: vec![DeniedRepo {
                    repo_key: key.clone(),
                    tenant: "organization/ztest".into(),
                    reason: "not_subscribed".into(),
                }],
            }),
            ..Default::default()
        };
        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        let verdict = repository_state(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;
        assert!(out.is_ok(), "{out:?}");
        assert_eq!(
            verdict,
            Some(("skipped".to_string(), Some("denied:not_subscribed".to_string())))
        );
    }

    #[tokio::test]
    async fn a_repository_twice_in_the_unmapped_answer_gets_one_verdict() {
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let twice = UnmappedRepo { repo_key: key.clone(), reason: "no_connection".into() };
        let plane = StubPlane {
            register: Some(RegisterResult {
                mapped: vec![],
                unmapped: vec![
                    twice.clone(),
                    UnmappedRepo { repo_key: key.clone(), reason: "unknown_host".into() },
                ],
            }),
            plan: Some(SyncPlan { allowed: vec![], denied: vec![] }),
            ..Default::default()
        };
        let out = sync_persona(&pg, "ztest-slot", "tok", &plane, &toggles(), &test_key()).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;
        assert!(out.is_ok(), "{out:?}");
    }

    #[tokio::test]
    async fn a_failed_plan_fetch_leaves_repository_rows_untouched() {
        // A plan that could not be fetched is no verdict on any repository: the
        // rows from the last good pass stand rather than being overwritten with
        // a failure that says nothing about them.
        let pg = PgStore::connect_test().await.unwrap();
        let (pid, key, _m) = seed(&pg).await;
        let tid = uuid::Uuid::new_v4().to_string();
        let good = StubPlane {
            register: Some(RegisterResult { mapped: vec![mapped(&key, &tid)], unmapped: vec![] }),
            plan: Some(SyncPlan { allowed: vec![mapped(&key, &tid)], denied: vec![] }),
            ..Default::default()
        };
        let bad = StubPlane {
            plan_err: Some("HTTP 500: the dōjō is down".into()),
            ..Default::default()
        };

        let first = sync_persona(&pg, "ztest-slot", "tok", &good, &toggles(), &test_key()).await;
        assert!(first.is_ok(), "{first:?}");
        let before = repository_state(&pg, &key).await;
        let second = sync_persona(&pg, "ztest-slot", "tok", &bad, &toggles(), &test_key()).await;
        let after = repository_state(&pg, &key).await;
        sensei_store::pg_store::test_support::cleanup_metrics_fixture(&pg, &pid, None, &[]).await;

        assert!(second.is_err(), "a failed plan fetch fails the pass");
        assert_eq!(before, Some(("synced".to_string(), None)));
        assert_eq!(after, before, "and the repository row is untouched by it");
    }

    #[tokio::test]
    async fn a_pass_with_no_signed_in_personas_is_a_no_op_not_an_error() {
        // The state of a fresh install. It must not log an error every cadence,
        // or the daemon cries wolf until the user signs in.
        //
        // THIS TEST DOES NOT OWN THE DATABASE. `tick` reads `sensei.personas`
        // directly, `sensei_test` is shared, and cargo runs tests CONCURRENTLY —
        // so another test holding a seeded persona mid-run is a legitimate state
        // this one cannot exclude. It used to assert `is_ok()` flatly and passed
        // only because nothing else had ever created a persona; two separate
        // additions have since broken it, each time for a reason unrelated to
        // dojo_sync.
        //
        // So it asserts the pair of outcomes that are BOTH correct: no personas
        // is a no-op, and personas that all fail is a reported failure (`tick`
        // returns Err only when EVERY persona failed — see its comment; that
        // property exists so a green worker cannot print over a cycle that moved
        // nothing, and must not be weakened to make a test convenient).
        //
        // What is still pinned: `tick` must never PANIC, and must never return an
        // error for an EMPTY persona set.
        let pg = Arc::new(PgStore::connect_test().await.unwrap());
        let personas = pg.signed_in_personas().await.expect("persona read works");
        let out = tick(
            pg,
            Arc::new(crate::tracker::runtime::TrackerRuntime::default()),
            &tokio::sync::broadcast::channel(16).0,
            toggles(),
            test_key(),
        )
        .await;
        if personas.is_empty() {
            assert!(out.is_ok(), "an empty install must be a no-op, got {out:?}");
        } else {
            assert!(
                out.is_ok() || out.as_ref().is_err_and(|e| e.contains("personas failed")),
                "with personas present the only correct outcomes are success or a \
                 reported all-failed, got {out:?}"
            );
        }
    }

    /// A pass states its size up front and ends on the stream: totals, one
    /// stage per persona, and a terminal wave event — even when every
    /// persona fails (fake slots have no Keychain entries, so token lookup
    /// fails deterministically and each persona is skipped, never run).
    #[tokio::test]
    async fn a_pass_states_its_size_and_ends_on_the_stream() {
        use sensei_model::model::task::progress::TaskEvent;
        let pg = Arc::new(PgStore::connect_test().await.unwrap());
        let (tx, mut rx) = tokio::sync::broadcast::channel(64);
        let out = run_pass(
            &pg,
            &Arc::new(crate::tracker::runtime::TrackerRuntime::default()),
            &tx,
            vec!["ghost-a".to_string(), "ghost-b".to_string()],
            &toggles(),
            &test_key(),
        )
        .await;
        assert!(out.is_err(), "all-failed must report, got {out:?}");
        let mut frames = Vec::new();
        loop {
            if frames.len() >= 8 {
                break;
            }
            match tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ev)) => frames.push(ev),
                _ => break,
            }
        }
        let totals = frames.iter().find_map(|e| match e {
            TaskEvent::WaveTotals { total, .. } => Some(*total),
            _ => None,
        });
        assert_eq!(totals, Some(2), "the wave states its size up front");
        let failed_stages =
            frames.iter().filter(|e| matches!(e, TaskEvent::StageFailed { .. })).count();
        assert_eq!(failed_stages, 2, "one failed stage per skipped persona");
        let done = frames.iter().find_map(|e| match e {
            TaskEvent::WaveDone { settled, total, .. } => Some((*settled, *total)),
            _ => None,
        });
        assert_eq!(done, Some((0, 2)), "the terminal names the all-failed outcome");
    }

    #[tokio::test]
    async fn the_plan_entity_exists_in_the_database_enum() {
        // Was `assert_eq!(PLAN_ENTITY, "dojo_sync_plan")` — a const compared to its
        // own literal, which passed even with the enum value deleted. A typo or a
        // dropped label fails `mark_sync_error`'s cast at INSERT time inside an
        // unattended worker, where the only symptom is a warning nobody reads.
        let pg = PgStore::connect_test().await.unwrap();
        let labels: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT e.enumlabel::text FROM pg_enum e \
               JOIN pg_type t ON t.oid = e.enumtypid WHERE t.typname = 'sync_entity'",
        )
        .fetch_all(pg.pool())
        .await
        .unwrap();
        let labels: Vec<String> = labels.into_iter().map(|(l,)| l).collect();
        assert!(
            labels.iter().any(|l| l == PLAN_ENTITY),
            "{PLAN_ENTITY} is not a sensei.sync_entity value; the enum holds {labels:?}"
        );
    }

    /// A signed-in persona and two local memberships for the binding tests.
    /// `sensei_test` is shared, so every row is unique to this call.
    async fn binding_fixture(pg: &PgStore) -> (String, uuid::Uuid, uuid::Uuid, uuid::Uuid) {
        let tag = uuid::Uuid::new_v4();
        let slot = format!("bind-slot-{tag}");
        let persona = pg.upsert_persona(&format!("bind-{tag}"), true).await.unwrap();
        // A repository to offer: the pass reads no plan when there is nothing to
        // offer. This fixture used to borrow one a sibling test had left in the
        // shared `sensei_test`; with a database per test (#183) it brings its own.
        sqlx_core::query::query("INSERT INTO sensei.repositories(repo_key, name) VALUES ($1, $1)")
            .bind(format!("test/bind-{tag}"))
            .execute(pg.pool())
            .await
            .unwrap();
        sqlx_core::query::query(
            "UPDATE sensei.personas SET session_slot = $2, verified_at = now() WHERE id = $1",
        )
        .bind(persona)
        .bind(&slot)
        .execute(pg.pool())
        .await
        .unwrap();
        let mut ids = vec![];
        for n in 0..2 {
            let id = uuid::Uuid::new_v4();
            pg.create_dojo_membership(&sensei_store::pg_store::NewDojoMembership {
                id,
                registry_url: "http://localhost:7755".into(),
                tenant_key: format!("organization/bind-{tag}-{n}"),
                dojo_url: format!("http://localhost:7755/organization/bind-{tag}-{n}"),
                kind: "employer".into(),
                org_slugs: vec![],
                role: "contributor".into(),
                authenticated_via: "github_oauth".into(),
                attribution_default: "named".into(),
                sync_status: "healthy".into(),
            })
            .await
            .unwrap();
            ids.push(id);
        }
        (slot, persona, ids[0], ids[1])
    }

    async fn drop_binding_fixture(pg: &PgStore, persona: uuid::Uuid, ms: &[uuid::Uuid]) {
        for m in ms {
            pg.delete_dojo_membership(m).await.unwrap();
        }
        sqlx_core::query::query("DELETE FROM sensei.personas WHERE id = $1")
            .bind(persona)
            .execute(pg.pool())
            .await
            .unwrap();
    }

    fn listed(id: uuid::Uuid) -> MyMembership {
        MyMembership {
            id,
            tenant_key: "organization/acme".into(),
            role: "contributor".into(),
            kind: "employer".into(),
            org_slugs: vec![],
            authenticated_via: "github_oauth".into(),
            attribution_default: "named".into(),
        }
    }

    /// A signed overrides blob for `tenant_key`, via the shared canonical
    /// form — the same bytes the dojo signer emits.
    fn signed_overrides(
        sk: &ed25519_dalek::SigningKey,
        tenant_key: &str,
        modules: &[(&str, &str)],
    ) -> String {
        use ed25519_dalek::Signer;
        let map: std::collections::BTreeMap<String, String> =
            modules.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let canonical =
            crate::toggles::canonical_overrides(tenant_key, &map, "2999-01-01T00:00:00Z");
        let sig = sk.sign(canonical.as_bytes());
        use base64::Engine;
        serde_json::json!({
            "tenant": tenant_key,
            "modules": map,
            "expires_at": "2999-01-01T00:00:00Z",
            "signature": base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
            "key_id": "test-1",
        })
        .to_string()
    }

    /// Joining applies the tenant's signed overrides onto the toggle state
    /// (#549 early access); a bad signature leaves the state untouched and
    /// the join still succeeds.
    #[tokio::test]
    async fn join_applies_signed_tenant_overrides() {
        let pg = PgStore::connect_test().await.unwrap();
        let (slot, persona, mine, _) = binding_fixture(&pg).await;
        let sk = ed25519_dalek::SigningKey::from_bytes(&[21u8; 32]);
        // Manifest state starts with trackers OFF; the tenant blob flips it.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("toggles.json");
        let manifest = sensei_foundation::toggles::ToggleManifest {
            release: "v1".to_string(),
            modules: [(
                "trackers".to_string(),
                sensei_foundation::toggles::ModuleState { state: "off".to_string() },
            )]
            .into_iter()
            .collect(),
        };
        let signed = sensei_foundation::toggles::sign_manifest(&manifest, &sk, "k1");
        std::fs::write(&path, serde_json::to_string(&signed).unwrap()).unwrap();
        let toggles =
            std::sync::Arc::new(crate::toggles::ToggleState::load(&path, &sk.verifying_key()));
        assert!(!toggles.is_on("trackers"));
        let plane = StubPlane {
            memberships: Some(Ok(vec![listed(mine)])),
            overrides: Some(Ok(signed_overrides(&sk, "organization/acme", &[("trackers", "on")]))),
            ..Default::default()
        };
        let bound = join_memberships(
            &pg,
            &slot,
            "jwt",
            &plane,
            "http://localhost:7755",
            &toggles,
            &sk.verifying_key(),
        )
        .await
        .expect("join runs");
        assert_eq!(bound, 1);
        assert!(toggles.is_on("trackers"), "tenant override must apply");
        drop_binding_fixture(&pg, persona, &[mine]).await;
    }

    #[tokio::test]
    async fn join_ignores_rejected_overrides_and_still_binds() {
        let pg = PgStore::connect_test().await.unwrap();
        let (slot, persona, mine, _) = binding_fixture(&pg).await;
        let sk = ed25519_dalek::SigningKey::from_bytes(&[21u8; 32]);
        let other = ed25519_dalek::SigningKey::from_bytes(&[22u8; 32]);
        let toggles = std::sync::Arc::new(crate::toggles::ToggleState::all_on_for_tests());
        // Signed by the WRONG key: rejected, join unaffected.
        let plane = StubPlane {
            memberships: Some(Ok(vec![listed(mine)])),
            overrides: Some(Ok(signed_overrides(
                &other,
                "organization/acme",
                &[("trackers", "off")],
            ))),
            ..Default::default()
        };
        let bound = join_memberships(
            &pg,
            &slot,
            "jwt",
            &plane,
            "http://localhost:7755",
            &toggles,
            &sk.verifying_key(),
        )
        .await
        .expect("join runs");
        assert_eq!(bound, 1);
        drop_binding_fixture(&pg, persona, &[mine]).await;
    }

    /// #19 2.3: a fetched suggestion group lands as an open proposal, a
    /// refetch dedupes by signature, and a fetch failure (the endpoint
    /// does not exist on this dōjō yet) leaves proposals unchanged.
    #[tokio::test]
    async fn suggestion_fetch_stores_proposals_and_tolerates_failure() {
        let pg = PgStore::connect_test().await.unwrap();
        let group = dojo_protocol::SuggestionGroup {
            owner: "acme".to_string(),
            provider: "github".to_string(),
            repo_keys: vec!["github.com/acme/api".into(), "github.com/acme/web".into()],
            active_repos: 2,
            last_activity_at: Some("2026-12-01T10:00:00Z".into()),
        };
        let plane = StubPlane { suggestions: Some(Ok(vec![group.clone()])), ..Default::default() };
        fetch_suggestion_proposals(&pg, "persona-x", "jwt", &plane).await.expect("fetch stores");
        let open = pg.list_workspace_proposals("open").await.unwrap();
        let row = open
            .iter()
            .find(|r| r.signature == group.signature())
            .expect("fetched group stored as an open proposal");
        assert_eq!(row.owner, "acme");
        assert_eq!(row.repo_keys.len(), 2);
        assert!(row.last_activity_at.is_some(), "the RFC3339 instant parsed");

        fetch_suggestion_proposals(&pg, "persona-x", "jwt", &plane).await.expect("fetch stores");
        let count = pg
            .list_workspace_proposals("open")
            .await
            .unwrap()
            .iter()
            .filter(|r| r.signature == group.signature())
            .count();
        assert_eq!(count, 1, "a refetch dedupes by signature");

        let failing =
            StubPlane { suggestions: Some(Err("no such endpoint".into())), ..Default::default() };
        assert!(
            fetch_suggestion_proposals(&pg, "persona-x", "jwt", &failing).await.is_err(),
            "an absent endpoint is a loud Err, never an empty success"
        );
        let count = pg
            .list_workspace_proposals("open")
            .await
            .unwrap()
            .iter()
            .filter(|r| r.signature == group.signature())
            .count();
        assert_eq!(count, 1, "a failed fetch changes nothing");
    }

    /// A verified blob persists under its tenant for the offline restore
    /// (#549 last-known-good); a rejected blob persists nothing.
    #[tokio::test]
    async fn join_persists_the_verified_blob_for_offline_restore() {
        use crate::toggles::PUSHED_OVERRIDES_KEY;
        let pg = PgStore::connect_test().await.unwrap();
        pg.delete_config(PUSHED_OVERRIDES_KEY).await.unwrap();
        let (slot, persona, mine, _) = binding_fixture(&pg).await;
        let sk = ed25519_dalek::SigningKey::from_bytes(&[21u8; 32]);
        let toggles = std::sync::Arc::new(crate::toggles::ToggleState::all_on_for_tests());
        let plane = StubPlane {
            memberships: Some(Ok(vec![listed(mine)])),
            overrides: Some(Ok(signed_overrides(&sk, "organization/acme", &[("trackers", "on")]))),
            ..Default::default()
        };
        join_memberships(
            &pg,
            &slot,
            "jwt",
            &plane,
            "http://localhost:7755",
            &toggles,
            &sk.verifying_key(),
        )
        .await
        .expect("join runs");
        let stored = pg.get_config(PUSHED_OVERRIDES_KEY).await.unwrap().expect("blob persisted");
        let map: std::collections::BTreeMap<String, String> =
            serde_json::from_str(&stored).unwrap();
        let blob = map.get("organization/acme").expect("filed under its tenant");
        let (tenant, modules) =
            crate::toggles::verify_overrides(blob, &sk.verifying_key(), 1_700_000_000).unwrap();
        assert_eq!(tenant, "organization/acme");
        assert_eq!(modules.get("trackers").map(String::as_str), Some("on"));
        pg.delete_config(PUSHED_OVERRIDES_KEY).await.unwrap();
        drop_binding_fixture(&pg, persona, &[mine]).await;
    }

    #[tokio::test]
    async fn rejected_blobs_persist_nothing() {
        use crate::toggles::PUSHED_OVERRIDES_KEY;
        let pg = PgStore::connect_test().await.unwrap();
        pg.delete_config(PUSHED_OVERRIDES_KEY).await.unwrap();
        let (slot, persona, mine, _) = binding_fixture(&pg).await;
        let sk = ed25519_dalek::SigningKey::from_bytes(&[21u8; 32]);
        let other = ed25519_dalek::SigningKey::from_bytes(&[22u8; 32]);
        let toggles = std::sync::Arc::new(crate::toggles::ToggleState::all_on_for_tests());
        let plane = StubPlane {
            memberships: Some(Ok(vec![listed(mine)])),
            overrides: Some(Ok(signed_overrides(
                &other,
                "organization/acme",
                &[("trackers", "off")],
            ))),
            ..Default::default()
        };
        join_memberships(
            &pg,
            &slot,
            "jwt",
            &plane,
            "http://localhost:7755",
            &toggles,
            &sk.verifying_key(),
        )
        .await
        .expect("join runs");
        assert!(pg.get_config(PUSHED_OVERRIDES_KEY).await.unwrap().is_none());
        drop_binding_fixture(&pg, persona, &[mine]).await;
    }

    #[tokio::test]
    async fn two_tenants_persist_side_by_side() {
        use crate::toggles::PUSHED_OVERRIDES_KEY;
        let pg = PgStore::connect_test().await.unwrap();
        pg.delete_config(PUSHED_OVERRIDES_KEY).await.unwrap();
        let sk = ed25519_dalek::SigningKey::from_bytes(&[21u8; 32]);
        let toggles = std::sync::Arc::new(crate::toggles::ToggleState::all_on_for_tests());
        for tenant in ["organization/acme", "person/zoe"] {
            let plane = StubPlane {
                overrides: Some(Ok(signed_overrides(&sk, tenant, &[("trackers", "on")]))),
                ..Default::default()
            };
            refresh_tenant_overrides(&pg, &plane, "jwt", tenant, &toggles, &sk.verifying_key())
                .await;
        }
        let stored = pg.get_config(PUSHED_OVERRIDES_KEY).await.unwrap().expect("map persisted");
        let map: std::collections::BTreeMap<String, String> =
            serde_json::from_str(&stored).unwrap();
        assert_eq!(map.len(), 2);
        assert!(map.contains_key("organization/acme") && map.contains_key("person/zoe"));
        pg.delete_config(PUSHED_OVERRIDES_KEY).await.unwrap();
    }

    // A persona binds exactly the memberships the dōjō lists under it: a local
    // membership it does not list stays unbound.
    #[tokio::test]
    async fn binding_records_the_persona_of_each_listed_membership() {
        let pg = PgStore::connect_test().await.unwrap();
        let (slot, persona, mine, not_listed) = binding_fixture(&pg).await;
        let plane = StubPlane { memberships: Some(Ok(vec![listed(mine)])), ..Default::default() };

        let bound = join_memberships(
            &pg,
            &slot,
            "jwt",
            &plane,
            "http://localhost:7755",
            &toggles(),
            &test_key(),
        )
        .await
        .expect("binding runs");

        assert_eq!(bound, 1);
        assert_eq!(
            pg.membership_persona(&mine).await.unwrap().map(|p| p.persona_id),
            Some(persona)
        );
        assert_eq!(pg.membership_persona(&not_listed).await.unwrap(), None);
        drop_binding_fixture(&pg, persona, &[mine, not_listed]).await;
    }

    fn toggles() -> std::sync::Arc<crate::toggles::ToggleState> {
        std::sync::Arc::new(crate::toggles::ToggleState::all_on_for_tests())
    }

    fn test_key() -> ed25519_dalek::VerifyingKey {
        ed25519_dalek::SigningKey::from_bytes(&[13u8; 32]).verifying_key()
    }

    /// A signed-in persona holding `slot`, with no memberships of its own yet.
    async fn signed_in_persona(pg: &PgStore) -> (String, uuid::Uuid) {
        let tag = uuid::Uuid::new_v4();
        let slot = format!("join-slot-{tag}");
        let persona = pg.upsert_persona(&format!("join-{tag}"), true).await.unwrap();
        sqlx_core::query::query(
            "UPDATE sensei.personas SET session_slot = $2, verified_at = now() WHERE id = $1",
        )
        .bind(persona)
        .bind(&slot)
        .execute(pg.pool())
        .await
        .unwrap();
        (slot, persona)
    }

    // #236 step 4e: signing in is joining. Every dōjō membership the persona's
    // session lists becomes a local membership bound to that persona — what it
    // routes on (kind, org slugs), how it credits, and where its tenant lives.
    #[tokio::test]
    async fn signing_in_joins_every_dojo_the_persona_belongs_to() {
        let pg = PgStore::connect_test().await.unwrap();
        let (slot, persona) = signed_in_persona(&pg).await;
        let id = uuid::Uuid::new_v4();
        let listing = MyMembership {
            id,
            tenant_key: format!("organization/join-{id}"),
            role: "maintainer".into(),
            kind: "client".into(),
            // Unique to this run: `sensei_test` is shared, and a slug another test
            // matches on (binding suggestions) must not leak from a failed run.
            org_slugs: vec![format!("join-{id}")],
            authenticated_via: "github_oauth".into(),
            attribution_default: "anonymous".into(),
        };
        let plane =
            StubPlane { memberships: Some(Ok(vec![listing.clone()])), ..Default::default() };

        let joined = join_memberships(
            &pg,
            &slot,
            "jwt",
            &plane,
            "https://dojo.example",
            &toggles(),
            &test_key(),
        )
        .await;

        assert_eq!(joined, Ok(1));
        let m = pg.get_dojo_membership(&id).await.unwrap().expect("the membership is local");
        assert_eq!(m.tenant_key, listing.tenant_key);
        assert_eq!((m.kind.as_str(), m.role.as_str()), ("client", "maintainer"));
        assert_eq!(m.org_slugs, vec![format!("join-{id}")]);
        assert_eq!(
            (m.authenticated_via.as_str(), m.attribution_default.as_str()),
            ("github_oauth", "anonymous")
        );
        assert_eq!(m.registry_url, "https://dojo.example");
        assert_eq!(m.dojo_url, format!("https://dojo.example/organization/join-{id}"));
        assert_eq!(m.persona.map(|p| p.persona_id), Some(persona));

        // Joining again creates nothing: the membership is already here.
        assert_eq!(
            join_memberships(
                &pg,
                &slot,
                "jwt",
                &plane,
                "https://dojo.example",
                &toggles(),
                &test_key()
            )
            .await,
            Ok(0)
        );
        drop_binding_fixture(&pg, persona, &[id]).await;
    }

    fn plan_of(keys: &[&str]) -> SyncPlan {
        SyncPlan { allowed: keys.iter().map(|k| mapped(k, "t")).collect(), denied: vec![] }
    }

    // #240: a row with no identity is the machine's own — the persona's only when
    // no other signed-in persona elected the same repository.
    #[test]
    fn a_repository_is_exclusive_to_the_one_persona_that_elected_it() {
        let plans = vec![
            ("work".to_string(), plan_of(&["a", "shared"])),
            ("home".to_string(), plan_of(&["b", "shared"])),
        ];
        let ex = exclusive_repos(&plans);
        assert_eq!(ex["work"], vec!["a".to_string()]);
        assert_eq!(ex["home"], vec!["b".to_string()]);
        assert_eq!(
            exclusive_repos(&plans[..1])["work"],
            vec!["a".to_string(), "shared".to_string()]
        );
    }

    fn push_row(
        metric: &str,
        scope: &str,
        day: u32,
    ) -> sensei_store::pg_store::sync::PushableMetric {
        sensei_store::pg_store::sync::PushableMetric {
            id: uuid::Uuid::new_v4(),
            repo_key: "r".into(),
            metric: metric.into(),
            scope: scope.into(),
            grain: "daily".into(),
            computed_on: chrono::NaiveDate::from_ymd_opt(2026, 1, day).unwrap(),
            value: 1.0,
            commit_sha: None,
            props: serde_json::json!({}),
            source: "measured".into(),
        }
    }

    // Two of the person's verified addresses with a row for the same metric and
    // day would land on ONE dōjō row (it keys by person, not address) — one would
    // silently overwrite the other. Both are held back, and counted.
    #[test]
    fn user_rows_that_would_collide_on_the_dojo_are_held_back_together() {
        let rows = vec![
            push_row("churn", "user", 1),
            push_row("churn", "user", 1),
            push_row("churn", "user", 2),
            push_row("churn", "repo", 1),
        ];
        let (kept, held) = drop_colliding(rows);
        assert_eq!(held, 2);
        let kept: Vec<_> = kept
            .iter()
            .map(|r| (r.scope.as_str(), chrono::Datelike::day(&r.computed_on)))
            .collect();
        assert_eq!(kept, vec![("user", 2), ("repo", 1)]);
    }

    #[tokio::test]
    async fn a_failed_list_binds_nothing_and_says_so() {
        let pg = PgStore::connect_test().await.unwrap();
        let (slot, persona, m1, m2) = binding_fixture(&pg).await;
        let plane = StubPlane {
            memberships: Some(Err("dōjō returned 503 for the memberships: down".into())),
            ..Default::default()
        };

        let out = join_memberships(
            &pg,
            &slot,
            "jwt",
            &plane,
            "http://localhost:7755",
            &toggles(),
            &test_key(),
        )
        .await;

        assert!(out.as_ref().is_err_and(|e| e.contains("503")), "got {out:?}");
        assert_eq!(pg.membership_persona(&m1).await.unwrap(), None);
        drop_binding_fixture(&pg, persona, &[m1, m2]).await;
    }

    #[tokio::test]
    async fn a_slot_with_no_persona_is_an_error_not_a_guess() {
        let pg = PgStore::connect_test().await.unwrap();
        let (_slot, persona, m1, m2) = binding_fixture(&pg).await;
        let plane = StubPlane { memberships: Some(Ok(vec![listed(m1)])), ..Default::default() };

        let out = join_memberships(
            &pg,
            "no-such-slot",
            "jwt",
            &plane,
            "http://localhost:7755",
            &toggles(),
            &test_key(),
        )
        .await;

        assert!(out.is_err(), "got {out:?}");
        assert_eq!(pg.membership_persona(&m1).await.unwrap(), None);
        drop_binding_fixture(&pg, persona, &[m1, m2]).await;
    }

    // The cycle itself binds: a persona's pass records its memberships before it
    // syncs anything, and a binding failure does not stop the sync.
    #[tokio::test]
    async fn the_sync_cycle_binds_the_personas_memberships() {
        let pg = PgStore::connect_test().await.unwrap();
        let (slot, persona, mine, other) = binding_fixture(&pg).await;
        let plane = StubPlane { memberships: Some(Ok(vec![listed(mine)])), ..Default::default() };

        let _ = sync_persona(&pg, &slot, "tok", &plane, &toggles(), &test_key()).await;

        assert_eq!(*plane.membership_calls.lock().unwrap(), 1);
        assert_eq!(
            pg.membership_persona(&mine).await.unwrap().map(|p| p.persona_id),
            Some(persona)
        );
        drop_binding_fixture(&pg, persona, &[mine, other]).await;
    }

    #[tokio::test]
    async fn a_binding_failure_does_not_stop_the_sync() {
        let pg = PgStore::connect_test().await.unwrap();
        let (slot, persona, m1, m2) = binding_fixture(&pg).await;
        let plane = StubPlane { memberships: Some(Err("down".into())), ..Default::default() };

        let _ = sync_persona(&pg, &slot, "tok", &plane, &toggles(), &test_key()).await;

        assert_eq!(*plane.plan_calls.lock().unwrap(), 1, "the plan is still read");
        drop_binding_fixture(&pg, persona, &[m1, m2]).await;
    }

    /// #225: a tracked checkout's graph reaches the dōjō — committed work only.
    mod graph_sync {
        use super::*;
        use std::collections::{BTreeMap, HashMap};

        struct Checkout {
            dir: tempfile::TempDir,
            repo_key: String,
            folder: uuid::Uuid,
            repository: uuid::Uuid,
        }

        fn git(dir: &std::path::Path, args: &[&str]) -> String {
            let out = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .current_dir(dir)
                .output()
                .expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        }

        /// A git checkout on `main` with src/a.ts and src/b.ts committed, then
        /// src/b.ts EDITED and not committed; indexed as such in the database.
        async fn checkout(pg: &PgStore, indexed_branch: &str) -> Checkout {
            let dir = tempfile::tempdir().unwrap();
            let d = dir.path();
            git(d, &["init", "-q", "-b", "main"]);
            std::fs::create_dir_all(d.join("src")).unwrap();
            std::fs::write(d.join("src/a.ts"), "export const a = 1;").unwrap();
            std::fs::write(d.join("src/b.ts"), "export const b = 1;").unwrap();
            git(d, &["add", "."]);
            git(d, &["commit", "-q", "-m", "c1"]);
            std::fs::write(d.join("src/b.ts"), "export const b = 2; // not committed").unwrap();

            sensei_store::pg_store::test_support::ensure_test_watch_root(pg).await;
            let u = uuid::Uuid::new_v4();
            let repo_key = format!("test/graph-sync-{u}");
            let (repository,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
                "insert into sensei.repositories(repo_key, name) values($1, $1) returning id",
            )
            .bind(&repo_key)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            // The daemon-owned tracked set (#19 1.5): the fixture's checkout is
            // tracked locally, so gate tests exercise the dojo-acceptance side.
            pg.set_repository_tracked_branches(&repo_key, &[indexed_branch.to_string()])
                .await
                .unwrap();
            let folder = uuid::Uuid::new_v4();
            sqlx_core::query::query(
                "insert into sensei.folders(id, root_id, kind, name, path, abs_path, repository_id, branch) \
                 values($1, '00000000-0000-0000-0000-000000000001', 'git', $2, $2, $3, $4, $5)",
            )
            .bind(folder)
            .bind(format!("gs-{u}"))
            .bind(d.to_string_lossy().to_string())
            .bind(repository)
            .bind(indexed_branch)
            .execute(pg.pool())
            .await
            .unwrap();
            for (path, hash, fqn) in [("src/a.ts", "ha", "a.x"), ("src/b.ts", "hb-dirty", "b.y")] {
                sqlx_core::query::query(
                    "insert into sensei.files(folder_id, file_path, mtime, content_hash, parsed_at) values($1, $2, 0, $3, now())",
                )
                .bind(folder)
                .bind(path)
                .bind(hash)
                .execute(pg.pool())
                .await
                .unwrap();
                sqlx_core::query::query(
                    "insert into sensei.nodes(folder_id, file_id, kind, name, fqn) \
                     values($1, (select id from sensei.files where folder_id = $1 and file_path = $2), 'function', $3, $3)",
                )
                .bind(folder)
                .bind(path)
                .bind(fqn)
                .execute(pg.pool())
                .await
                .unwrap();
            }
            Checkout { dir, repo_key, folder, repository }
        }

        async fn drop_checkout(pg: &PgStore, c: Checkout) {
            sqlx_core::query::query("delete from sensei.folders where id = $1")
                .bind(c.folder)
                .execute(pg.pool())
                .await
                .unwrap();
            sqlx_core::query::query("delete from sensei.sync_state where entity = 'repository_graph' and entity_key like $1")
                .bind(format!("{}@%", c.repo_key))
                .execute(pg.pool())
                .await
                .unwrap();
            sqlx_core::query::query("delete from sensei.repositories where id = $1")
                .bind(c.repository)
                .execute(pg.pool())
                .await
                .unwrap();
        }

        #[test]
        fn seed_rule_is_default_plus_develop_when_present() {
            let heads = vec!["main".to_string(), "develop".to_string(), "feat/x".to_string()];
            assert_eq!(
                seed_tracked_branches("main", &heads),
                vec!["main".to_string(), "develop".to_string()]
            );
            assert_eq!(
                seed_tracked_branches("master", &["master".into(), "main".into()]),
                vec!["master".to_string()],
                "no develop on the remote → default only, never a guessed main"
            );
            assert_eq!(
                seed_tracked_branches("develop", &heads),
                vec!["develop".to_string()],
                "develop as default is not duplicated"
            );
        }

        #[test]
        fn ls_remote_parsing_reads_symref_and_heads() {
            let symref = "ref: refs/heads/main\tHEAD\n0123abc\tHEAD\n";
            assert_eq!(parse_ls_remote_symref_head(symref).as_deref(), Some("main"));
            assert_eq!(parse_ls_remote_symref_head("0123abc\tHEAD\n"), None);
            let heads = "0123\trefs/heads/main\n4567\trefs/heads/feature/x\n";
            assert_eq!(
                parse_ls_remote_heads(heads),
                vec!["main".to_string(), "feature/x".to_string()]
            );
        }

        fn plan_tracking(repo_key: &str, branches: &[&str]) -> SyncPlan {
            SyncPlan {
                allowed: vec![MappedRepo {
                    workspace_error: None,
                    repo_key: repo_key.into(),
                    tenant: "organization/acme".into(),
                    tenant_id: "t".into(),
                    repo_id: "r".into(),
                    disabled_metrics: vec![],
                    graph_branches: branches
                        .iter()
                        .enumerate()
                        .map(|(i, b)| user_plane::GraphBranch {
                            branch: b.to_string(),
                            is_default: i == 0,
                        })
                        .collect(),
                }],
                denied: vec![],
            }
        }

        async fn state(pg: &PgStore, key: &str) -> Option<(String, Option<String>)> {
            sqlx_core::query_as::query_as(
                "select state::text, last_error from sensei.sync_state where entity = 'repository_graph' and entity_key = $1",
            )
            .bind(key)
            .fetch_optional(pg.pool())
            .await
            .unwrap()
        }

        /// A committed file whose parse has not run yet is held back like an edit
        /// (#225). The structure pass records the new content hash before the
        /// parse rebuilds the file's nodes, so a push in between shared the new
        /// hash with the OLD nodes — and the dōjō, holding that hash, never asked
        /// for the file again (live: scan.rs on the dōjō had 41 nodes, 47 locally).
        #[tokio::test]
        async fn a_committed_file_awaiting_its_parse_is_held_back_until_parsed() {
            let pg = PgStore::connect_test().await.unwrap();
            let c = checkout(&pg, "main").await;
            sqlx_core::query::query(
                "update sensei.files set parsed_at = null where folder_id = $1 and file_path = 'src/a.ts'",
            )
            .bind(c.folder)
            .execute(pg.pool())
            .await
            .unwrap();
            let mut plane = StubPlane::default();
            plane.graph_remote.insert(
                (c.repo_key.clone(), "main".into()),
                HashMap::from([
                    ("src/a.ts".to_string(), "ha-before".to_string()),
                    ("src/b.ts".to_string(), "hb-committed".to_string()),
                ]),
            );

            push_graphs(&pg, "p", "tok", &plane, &plan_tracking(&c.repo_key, &["main"]))
                .await
                .unwrap();

            let seen = plane.graph_pushes.lock().unwrap().clone();
            let pushed: Vec<Option<String>> = seen.iter().flat_map(|p| p.paths.clone()).collect();
            assert!(
                !pushed.contains(&Some("src/a.ts".into())),
                "a file awaiting its parse is not shared: {pushed:?}"
            );
            assert_eq!(
                seen.last().and_then(|p| p.manifest.clone()),
                Some(BTreeMap::from([
                    ("src/a.ts".to_string(), "ha-before".to_string()),
                    ("src/b.ts".to_string(), "hb-committed".to_string()),
                ])),
                "it is kept at the dōjō's hash, so the next push after its parse sends it"
            );
            drop_checkout(&pg, c).await;
        }

        #[tokio::test]
        async fn a_tracked_checkout_pushes_its_committed_changes_and_holds_back_its_edits() {
            let pg = PgStore::connect_test().await.unwrap();
            let c = checkout(&pg, "main").await;
            let head = git(c.dir.path(), &["rev-parse", "HEAD"]);
            let mut plane = StubPlane::default();
            // The dōjō holds b.ts at its committed hash; a.ts is new to it.
            plane.graph_remote.insert(
                (c.repo_key.clone(), "main".into()),
                HashMap::from([("src/b.ts".to_string(), "hb-committed".to_string())]),
            );

            let batches =
                push_graphs(&pg, "p", "tok", &plane, &plan_tracking(&c.repo_key, &["main"]))
                    .await
                    .unwrap();

            let seen = plane.graph_pushes.lock().unwrap().clone();
            assert_eq!(batches, seen.len());
            assert!(
                seen.iter()
                    .all(|p| p.repo_key == c.repo_key && p.branch == "main" && p.sha == head)
            );
            let pushed: Vec<Option<String>> = seen.iter().flat_map(|p| p.paths.clone()).collect();
            assert!(
                pushed.contains(&Some("src/a.ts".into())),
                "the committed change goes: {pushed:?}"
            );
            assert!(
                !pushed.contains(&Some("src/b.ts".into())),
                "the uncommitted edit stays local: {pushed:?}"
            );
            // The last batch carries the unplaced slice and the manifest; b.ts is
            // kept at the dōjō's hash, not pruned and not overwritten.
            let last = seen.last().unwrap();
            assert!(last.paths.contains(&None), "the unplaced slice rides the last batch");
            assert_eq!(
                last.manifest,
                Some(BTreeMap::from([
                    ("src/a.ts".to_string(), "ha".to_string()),
                    ("src/b.ts".to_string(), "hb-committed".to_string()),
                ]))
            );
            assert!(
                seen[..seen.len() - 1].iter().all(|p| p.manifest.is_none()),
                "only the last batch prunes"
            );
            assert_eq!(
                state(&pg, &format!("{}@main", c.repo_key)).await.map(|s| s.0),
                Some("synced".into())
            );
            drop_checkout(&pg, c).await;
        }

        /// The dōjō already holds every committed file at its hash.
        fn remote_in_step(c: &Checkout) -> StubPlane {
            let mut plane = StubPlane::default();
            plane.graph_remote.insert(
                (c.repo_key.clone(), "main".into()),
                HashMap::from([
                    ("src/a.ts".to_string(), "ha".to_string()),
                    ("src/b.ts".to_string(), "hb-committed".to_string()),
                ]),
            );
            plane
        }

        /// The last batch (unplaced slice + manifest) went on EVERY cycle, and the
        /// dōjō replaces the unplaced nodes wholesale: 6,582 rows deleted and
        /// re-inserted per minute on sensei-hq for months, with nothing changed —
        /// the cloud project's disk-IO budget ran out on it.
        #[tokio::test]
        async fn a_checkout_with_nothing_new_sends_nothing_on_the_next_cycle() {
            let pg = PgStore::connect_test().await.unwrap();
            let c = checkout(&pg, "main").await;
            let plane = remote_in_step(&c);
            let plan = plan_tracking(&c.repo_key, &["main"]);

            push_graphs(&pg, "p", "tok", &plane, &plan).await.unwrap();
            assert_eq!(
                plane.graph_pushes.lock().unwrap().len(),
                1,
                "the first cycle files the tail"
            );

            let batches = push_graphs(&pg, "p", "tok", &plane, &plan).await.unwrap();
            assert_eq!(batches, 0);
            assert_eq!(
                plane.graph_pushes.lock().unwrap().len(),
                1,
                "the second cycle has nothing the dōjō does not already hold"
            );
            assert_eq!(
                state(&pg, &format!("{}@main", c.repo_key)).await.map(|s| s.0),
                Some("synced".into()),
                "skipping an unchanged tail is still in sync"
            );
            drop_checkout(&pg, c).await;
        }

        #[tokio::test]
        async fn a_changed_unplaced_slice_is_sent_on_the_next_cycle() {
            let pg = PgStore::connect_test().await.unwrap();
            let c = checkout(&pg, "main").await;
            let plane = remote_in_step(&c);
            let plan = plan_tracking(&c.repo_key, &["main"]);
            push_graphs(&pg, "p", "tok", &plane, &plan).await.unwrap();

            sqlx_core::query::query(
                "insert into sensei.nodes(folder_id, file_id, kind, name, fqn) values($1, null, 'function', 'u.z', 'u.z')",
            )
            .bind(c.folder)
            .execute(pg.pool())
            .await
            .unwrap();
            push_graphs(&pg, "p", "tok", &plane, &plan).await.unwrap();

            let seen = plane.graph_pushes.lock().unwrap().clone();
            assert_eq!(seen.len(), 2, "the new unplaced node goes: {seen:?}");
            assert!(seen[1].paths.contains(&None) && seen[1].manifest.is_some());
            drop_checkout(&pg, c).await;
        }

        #[tokio::test]
        async fn a_new_commit_sends_the_tail_at_the_new_head() {
            let pg = PgStore::connect_test().await.unwrap();
            let c = checkout(&pg, "main").await;
            let plane = remote_in_step(&c);
            let plan = plan_tracking(&c.repo_key, &["main"]);
            push_graphs(&pg, "p", "tok", &plane, &plan).await.unwrap();

            // A commit that touches no indexed file still moves the branch head.
            std::fs::write(c.dir.path().join("README.md"), "x").unwrap();
            git(c.dir.path(), &["add", "README.md"]);
            git(c.dir.path(), &["commit", "-q", "-m", "c2"]);
            let head = git(c.dir.path(), &["rev-parse", "HEAD"]);
            push_graphs(&pg, "p", "tok", &plane, &plan).await.unwrap();

            let seen = plane.graph_pushes.lock().unwrap().clone();
            assert_eq!(seen.len(), 2, "the head moved, so the dōjō hears of it: {seen:?}");
            assert_eq!(seen[1].sha, head);
            drop_checkout(&pg, c).await;
        }

        #[tokio::test]
        async fn a_checkout_on_a_branch_the_dojo_does_not_track_pushes_nothing_and_says_why() {
            let pg = PgStore::connect_test().await.unwrap();
            let c = checkout(&pg, "main").await;
            let plane = StubPlane::default();
            push_graphs(&pg, "p", "tok", &plane, &plan_tracking(&c.repo_key, &["production"]))
                .await
                .unwrap();
            assert!(plane.graph_pushes.lock().unwrap().is_empty());
            assert_eq!(
                state(&pg, &format!("{}@main", c.repo_key)).await,
                Some(("skipped".into(), Some("not_in_dojo_plan".into())))
            );
            drop_checkout(&pg, c).await;
        }

        #[tokio::test]
        async fn a_locally_tracked_branch_absent_from_the_plan_is_skipped_as_not_in_dojo_plan() {
            let pg = PgStore::connect_test().await.unwrap();
            let c = checkout(&pg, "develop").await;
            let plane = StubPlane::default();
            // The fixture seeded tracked=[develop]; the plan echoes nothing.
            push_graphs(&pg, "p", "tok", &plane, &plan_tracking(&c.repo_key, &[])).await.unwrap();
            assert!(plane.graph_pushes.lock().unwrap().is_empty());
            assert_eq!(
                state(&pg, &format!("{}@develop", c.repo_key)).await,
                Some(("skipped".into(), Some("not_in_dojo_plan".into())))
            );
            drop_checkout(&pg, c).await;
        }

        #[tokio::test]
        async fn the_dojo_plan_cannot_widen_the_local_tracked_set() {
            let pg = PgStore::connect_test().await.unwrap();
            let c = checkout(&pg, "develop").await;
            // Locally only main is tracked; the plan offering develop must not
            // make the daemon push a branch it does not track (#19 1.5).
            pg.set_repository_tracked_branches(&c.repo_key, &["main".to_string()]).await.unwrap();
            let plane = StubPlane::default();
            push_graphs(&pg, "p", "tok", &plane, &plan_tracking(&c.repo_key, &["develop"]))
                .await
                .unwrap();
            assert!(plane.graph_pushes.lock().unwrap().is_empty());
            assert_eq!(
                state(&pg, &format!("{}@develop", c.repo_key)).await,
                Some(("skipped".into(), Some("not_a_tracked_branch".into())))
            );
            drop_checkout(&pg, c).await;
        }

        #[tokio::test]
        async fn a_checkout_whose_branch_moved_since_indexing_is_not_pushed_as_the_old_one() {
            // Indexed on main, now checked out on feature-x: its graph is main's
            // as of the last index, but its working tree is not — skip, say why.
            let pg = PgStore::connect_test().await.unwrap();
            let c = checkout(&pg, "main").await;
            git(c.dir.path(), &["checkout", "-q", "-b", "feature-x"]);
            let plane = StubPlane::default();
            push_graphs(&pg, "p", "tok", &plane, &plan_tracking(&c.repo_key, &["main"]))
                .await
                .unwrap();
            assert!(plane.graph_pushes.lock().unwrap().is_empty());
            assert_eq!(
                state(&pg, &format!("{}@main", c.repo_key)).await,
                Some(("skipped".into(), Some("index_not_current".into())))
            );
            drop_checkout(&pg, c).await;
        }

        #[tokio::test]
        async fn a_persona_pass_pushes_the_graph_after_the_metrics() {
            // The wiring: the cycle a schedule runs reaches push_graphs.
            let pg = PgStore::connect_test().await.unwrap();
            let c = checkout(&pg, "main").await;
            let plane = StubPlane {
                plan: Some(plan_tracking(&c.repo_key, &["main"])),
                ..Default::default()
            };
            sync_persona(&pg, "p", "tok", &plane, &toggles(), &test_key()).await.unwrap();
            assert!(
                plane.graph_pushes.lock().unwrap().iter().any(|p| p.repo_key == c.repo_key),
                "the pass never pushed the tracked checkout's graph"
            );
            drop_checkout(&pg, c).await;
        }

        #[tokio::test]
        async fn graph_entity_is_a_real_sync_entity() {
            let pg = PgStore::connect_test().await.unwrap();
            let (labels,): (Vec<String>,) = sqlx_core::query_as::query_as(
                "select enum_range(null::sensei.sync_entity)::text[]",
            )
            .fetch_one(pg.pool())
            .await
            .unwrap();
            assert!(labels.iter().any(|l| l == GRAPH_ENTITY), "{GRAPH_ENTITY} not in {labels:?}");
        }
    }

    /// Tracker boards travel with the cycle (tracker-delivery-metrics D3, gates 6–10a; #352).
    mod delivery {
        use super::*;
        use crate::dojo_client::user_plane::DeliveryError;
        use crate::tasks::dojo_delivery::{Boards, FailedBoard, build_boards, push_delivery};
        use crate::tracker::sync::TrackerLocks;
        use sensei_store::pg_store::delivery::PartKey;

        const SLOT: &str = "ztest-delivery-slot";

        /// The S5 board (sprints 100–102, 99 removed; tickets A–D, E removed, B in 100
        /// and 101) connected in a workspace with one shareable repository, and a
        /// signed-in persona. Answers (tracker, workspace, repo_key).
        async fn fixture(pg: &PgStore) -> (uuid::Uuid, uuid::Uuid, String) {
            let (ws, key, _metric) = seed(pg).await;
            let t = sensei_store::pg_store::test_support::seed_sprint_replay(pg).await;
            for sql in [
                "UPDATE sensei.trackers SET workspace_id = $2, last_success_at = now(),
                        history_at = '2026-10-02Z', params = '{\"board_name\": \"AUTH Scrum\"}' WHERE id = $1",
                "INSERT INTO sensei.sprints (tracker_id, external_id, seq, name, state, removed_at)
                 VALUES ($1, '99', 99, 'S99', 'closed', now())",
                "INSERT INTO sensei.tracker_tasks (tracker_id, external_id, key, summary, removed_at)
                 VALUES ($1, '5', 'E', 'gone', now())",
            ] {
                sqlx_core::query::query(sql).bind(t).bind(ws).execute(pg.pool()).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
            }
            sqlx_core::query::query(
                "INSERT INTO sensei.personas (label, session_slot, verified_at) VALUES ('ztest-delivery', $1, now())",
            )
            .bind(SLOT)
            .execute(pg.pool())
            .await
            .unwrap();
            (t, ws, key)
        }

        fn plan(allowed: Vec<MappedRepo>) -> SyncPlan {
            SyncPlan { allowed, denied: vec![] }
        }

        async fn boards(pg: &PgStore) -> Boards {
            build_boards(pg, &TrackerLocks::default(), chrono::Utc::now()).await.unwrap()
        }

        /// A second board in its own workspace with its own repository (the persona exists).
        async fn second_board(pg: &PgStore) -> (uuid::Uuid, String) {
            let (ws, key, _metric) = seed(pg).await;
            let t = sensei_store::pg_store::test_support::seed_sprint_replay(pg).await;
            sqlx_core::query::query(
                "UPDATE sensei.trackers SET workspace_id = $2, last_success_at = now(),
                        params = '{\"board_name\": \"Web Scrum\"}' WHERE id = $1",
            )
            .bind(t)
            .bind(ws)
            .execute(pg.pool())
            .await
            .unwrap();
            (t, key)
        }

        async fn key_of(pg: &PgStore, t: uuid::Uuid) -> String {
            let (base_url,): (String,) =
                sqlx_core::query_as::query_as("SELECT base_url FROM sensei.trackers WHERE id = $1")
                    .bind(t)
                    .fetch_one(pg.pool())
                    .await
                    .unwrap();
            crate::dojo::delivery::board_key("jira", &base_url, "42")
        }

        async fn state_of(pg: &PgStore, key: &str) -> Option<(String, Option<String>)> {
            pg.sync_state_rows()
                .await
                .unwrap()
                .into_iter()
                .find(|r| r.entity == "tracker_board" && r.entity_key == key)
                .map(|r| (r.state, r.last_error))
        }

        async fn board_state(pg: &PgStore) -> Option<(String, Option<String>)> {
            pg.sync_state_rows()
                .await
                .unwrap()
                .into_iter()
                .find(|r| r.entity == "tracker_board")
                .map(|r| (r.state, r.last_error))
        }

        async fn exec(pg: &PgStore, sql: &str, t: uuid::Uuid) {
            sqlx_core::query::query(sql)
                .bind(t)
                .execute(pg.pool())
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }

        #[tokio::test]
        async fn a_board_whose_workspace_is_not_shared_sends_nothing() {
            let pg = PgStore::connect_test().await.unwrap();
            fixture(&pg).await;
            let plane = StubPlane::default();
            let other =
                plan(vec![mapped("github.com/ztest/elsewhere", &uuid::Uuid::new_v4().to_string())]);
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &other, &[], &boards(&pg).await)
                    .await
                    .unwrap(),
                0
            );
            assert!(plane.delivered.lock().unwrap().is_empty());
            let (state, why) = board_state(&pg).await.expect("the skip is recorded");
            assert_eq!(state, "skipped");
            assert_eq!(why.as_deref(), Some("tracker_not_shared"));
        }

        #[tokio::test]
        async fn a_workspace_whose_repositories_sit_in_two_tenants_sends_nothing() {
            let pg = PgStore::connect_test().await.unwrap();
            let (_t, ws, key) = fixture(&pg).await;
            let uniq = uuid::Uuid::new_v4();
            let second =
                sensei_store::pg_store::test_support::seed_bare_repository(&pg, &ws, &uniq).await;
            let (key2,): (String,) = sqlx_core::query_as::query_as(
                "SELECT repo_key FROM sensei.repositories WHERE id = $1",
            )
            .bind(second)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            let plane = StubPlane::default();
            let split = plan(vec![
                mapped(&key, &uuid::Uuid::new_v4().to_string()),
                mapped(&key2, &uuid::Uuid::new_v4().to_string()),
            ]);
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &split, &[], &boards(&pg).await)
                    .await
                    .unwrap(),
                0
            );
            assert!(plane.delivered.lock().unwrap().is_empty());
            assert_eq!(
                board_state(&pg).await.unwrap().1.as_deref(),
                Some("tracker_workspace_ambiguous")
            );
        }

        #[tokio::test]
        async fn the_body_carries_the_board_as_d3_says_and_no_url() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, _ws, key) = fixture(&pg).await;
            let (base_url,): (String,) =
                sqlx_core::query_as::query_as("SELECT base_url FROM sensei.trackers WHERE id = $1")
                    .bind(t)
                    .fetch_one(pg.pool())
                    .await
                    .unwrap();
            let tenant = uuid::Uuid::new_v4().to_string();
            let plane = StubPlane::default();
            assert_eq!(
                push_delivery(
                    &pg,
                    SLOT,
                    "tok",
                    &plane,
                    &plan(vec![mapped(&key, &tenant)]),
                    &[],
                    &boards(&pg).await
                )
                .await
                .unwrap(),
                1
            );
            let body = plane.delivered.lock().unwrap()[0].clone();
            assert_eq!(
                body["board_key"],
                serde_json::json!(crate::dojo::delivery::board_key("jira", &base_url, "42"))
            );
            assert_eq!(body["tenant_id"], serde_json::json!(tenant));
            assert_eq!(body["repo_keys"], serde_json::json!([key]));
            assert_eq!(body["board_name"], serde_json::json!("AUTH Scrum"));
            let text = body.to_string();
            let host = base_url.trim_start_matches("https://");
            assert!(!text.contains(host), "the tracker's address never travels");
            for word in ["hourly_rate", "minutes_per_point", "dev@example.com"] {
                assert!(!text.contains(word), "{word} travelled");
            }
            let tickets = body["facts"]["tickets"].as_array().unwrap();
            let keys: Vec<&str> = tickets.iter().map(|x| x["key"].as_str().unwrap()).collect();
            assert_eq!(keys, ["A", "B", "C", "D"], "the removed ticket does not travel");
            let b = tickets.iter().find(|x| x["key"] == "B").unwrap();
            assert_eq!(b["sprints"], serde_json::json!(["100", "101"]));
            let sprints = body["facts"]["sprints"].as_array().unwrap();
            let gone = sprints.iter().find(|x| x["external_id"] == "99").unwrap();
            assert_eq!(
                (gone["removed"].clone(), gone["sdlc"].clone()),
                (serde_json::json!(true), serde_json::Value::Null)
            );
            assert!(
                sprints.iter().find(|x| x["external_id"] == "100").unwrap()["sdlc"].is_object()
            );
            assert_eq!(board_state(&pg).await.unwrap().0, "synced");
        }

        #[tokio::test]
        async fn an_unchanged_board_is_not_sent_again_until_its_mark_expires() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, _ws, key) = fixture(&pg).await;
            let p = plan(vec![mapped(&key, &uuid::Uuid::new_v4().to_string())]);
            let plane = StubPlane::default();
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await.unwrap(),
                1
            );
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await.unwrap(),
                0,
                "nothing changed"
            );
            // A history run that read nothing new moves history_at only.
            exec(&pg, "UPDATE sensei.trackers SET history_at = now() WHERE id = $1", t).await;
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await.unwrap(),
                0,
                "history_at is not hashed"
            );
            exec(&pg, "UPDATE sensei.tracker_push_marks SET pushed_at = now() - interval '7 hours' WHERE tracker_id = $1", t).await;
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await.unwrap(),
                1,
                "a mark older than 6 h re-sends"
            );
            assert_eq!(plane.delivered.lock().unwrap().len(), 2);
        }

        #[tokio::test]
        async fn a_board_without_history_sends_its_sync_age_and_jira_sends_none() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, _ws, key) = fixture(&pg).await;
            let p = plan(vec![mapped(&key, &uuid::Uuid::new_v4().to_string())]);
            let plane = StubPlane::default();
            // As Jira (the fixture's kind): no age travels (A5).
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await.unwrap(),
                1
            );
            assert_eq!(
                plane.delivered.lock().unwrap()[0]["facts"]["synced_age_s"],
                serde_json::Value::Null
            );
            // As GitLab, synced 90 s ago: the age travels.
            exec(
                &pg,
                "UPDATE sensei.trackers SET kind = 'gitlab', last_success_at = now() - interval '90 seconds' WHERE id = $1",
                t,
            )
            .await;
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await.unwrap(),
                1,
                "another kind is another board"
            );
            let age = plane.delivered.lock().unwrap()[1]["facts"]["synced_age_s"].as_i64().unwrap();
            assert!((90..=95).contains(&age), "{age}");
            // A sync that changed nothing moves only last_success_at: nothing is re-sent.
            exec(&pg, "UPDATE sensei.trackers SET last_success_at = now() WHERE id = $1", t).await;
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await.unwrap(),
                0,
                "the sync age is not hashed"
            );
        }

        #[tokio::test]
        async fn a_board_whose_sync_reads_null_after_listing_is_not_built() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, _ws, _key) = fixture(&pg).await;
            exec(&pg, "UPDATE sensei.trackers SET kind = 'gitlab' WHERE id = $1", t).await;
            let listed: Vec<_> =
                pg.delivery_trackers().await.unwrap().into_iter().filter(|d| d.id == t).collect();
            assert_eq!(listed.len(), 1);
            // Reconnected between the list and the build (A5, Data invariants).
            exec(&pg, "UPDATE sensei.trackers SET last_success_at = NULL WHERE id = $1", t).await;
            let built =
                crate::tasks::dojo_delivery::build_one(&pg, &listed[0], chrono::Utc::now()).await;
            assert!(matches!(built, Ok(None)), "{built:?}");
        }

        #[tokio::test]
        async fn a_refused_board_waits_for_a_change_and_is_recorded() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, _ws, key) = fixture(&pg).await;
            let p = plan(vec![mapped(&key, &uuid::Uuid::new_v4().to_string())]);
            let refusing = StubPlane {
                delivery: Some(Err(DeliveryError::Refused {
                    status: 400,
                    body: "bad shape".into(),
                })),
                ..Default::default()
            };
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &refusing, &p, &[], &boards(&pg).await)
                    .await
                    .unwrap(),
                0
            );
            assert_eq!(refusing.delivered.lock().unwrap().len(), 1);
            let (state, why) = board_state(&pg).await.unwrap();
            assert_eq!(state, "error");
            assert!(why.unwrap().contains("bad shape"));
            push_delivery(&pg, SLOT, "tok", &refusing, &p, &[], &boards(&pg).await).await.unwrap();
            assert_eq!(
                refusing.delivered.lock().unwrap().len(),
                1,
                "the refused hash is not re-sent within the hour"
            );
            exec(&pg, "UPDATE sensei.tracker_tasks SET summary = 'renamed' WHERE tracker_id = $1 AND key = 'A'", t).await;
            push_delivery(&pg, SLOT, "tok", &refusing, &p, &[], &boards(&pg).await).await.unwrap();
            assert_eq!(refusing.delivered.lock().unwrap().len(), 2, "a changed board goes at once");
        }

        #[tokio::test]
        async fn a_409_is_recorded_as_ambiguous_and_a_lost_answer_leaves_the_attempt() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, _ws, key) = fixture(&pg).await;
            let tenant = uuid::Uuid::new_v4();
            let p = plan(vec![mapped(&key, &tenant.to_string())]);
            let ambiguous = StubPlane {
                delivery: Some(Err(DeliveryError::Refused {
                    status: 409,
                    body: "workspace_ambiguous".into(),
                })),
                ..Default::default()
            };
            push_delivery(&pg, SLOT, "tok", &ambiguous, &p, &[], &boards(&pg).await).await.unwrap();
            assert!(
                board_state(&pg)
                    .await
                    .unwrap()
                    .1
                    .unwrap()
                    .starts_with("tracker_workspace_ambiguous")
            );

            exec(&pg, "DELETE FROM sensei.tracker_push_marks WHERE tracker_id = $1", t).await;
            let lost = StubPlane {
                delivery: Some(Err(DeliveryError::Failed("timed out".into()))),
                ..Default::default()
            };
            push_delivery(&pg, SLOT, "tok", &lost, &p, &[], &boards(&pg).await).await.unwrap();
            let persona = pg.persona_id_for_slot(SLOT).await.unwrap().unwrap();
            let mark = pg
                .push_mark(&PartKey {
                    tracker_id: t,
                    persona_id: persona,
                    tenant_id: tenant,
                    part: "facts",
                })
                .await
                .unwrap();
            assert_eq!(
                mark,
                Some(sensei_model::model::dojo::delivery::MarkState::default()),
                "attempted before sending, nothing acknowledged"
            );
            push_delivery(&pg, SLOT, "tok", &lost, &p, &[], &boards(&pg).await).await.unwrap();
            assert_eq!(
                lost.delivered.lock().unwrap().len(),
                2,
                "a lost answer is tried again next tick"
            );
        }

        #[tokio::test]
        async fn a_board_whose_tracker_is_busy_is_not_built() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, _ws, _key) = fixture(&pg).await;
            let locks = TrackerLocks::default();
            let guard = locks.try_lock(t).unwrap();
            assert!(
                build_boards(&pg, &locks, chrono::Utc::now())
                    .await
                    .unwrap()
                    .built
                    .iter()
                    .all(|b| b.tracker_id != t)
            );
            drop(guard);
            assert!(
                build_boards(&pg, &locks, chrono::Utc::now())
                    .await
                    .unwrap()
                    .built
                    .iter()
                    .any(|b| b.tracker_id == t)
            );
        }

        #[tokio::test]
        async fn the_cycle_delivers_the_board_after_metrics_and_graphs() {
            let pg = PgStore::connect_test().await.unwrap();
            let (_t, _ws, key) = fixture(&pg).await;
            let plane = StubPlane {
                plan: Some(plan(vec![mapped(&key, &uuid::Uuid::new_v4().to_string())])),
                ..Default::default()
            };
            sync_persona(&pg, SLOT, "tok", &plane, &toggles(), &test_key()).await.unwrap();
            assert_eq!(plane.delivered.lock().unwrap().len(), 1);
        }

        #[tokio::test]
        async fn a_refused_board_never_stops_or_marks_the_other() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t1, _ws, key1) = fixture(&pg).await;
            let (t2, key2) = second_board(&pg).await;
            let tenant = uuid::Uuid::new_v4();
            let p =
                plan(vec![mapped(&key1, &tenant.to_string()), mapped(&key2, &tenant.to_string())]);
            let mut delivery_for = std::collections::HashMap::new();
            delivery_for.insert(
                key_of(&pg, t1).await,
                Err(DeliveryError::Refused { status: 400, body: "bad".into() }),
            );
            let plane = StubPlane { delivery_for, ..Default::default() };
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await.unwrap(),
                1
            );
            let persona = pg.persona_id_for_slot(SLOT).await.unwrap().unwrap();
            let refused = pg
                .push_mark(&PartKey {
                    tracker_id: t1,
                    persona_id: persona,
                    tenant_id: tenant,
                    part: "facts",
                })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(refused.hash, None, "a refused hash is never acknowledged");
            assert!(refused.failed_hash.is_some());
            let other = pg
                .push_mark(&PartKey {
                    tracker_id: t2,
                    persona_id: persona,
                    tenant_id: tenant,
                    part: "facts",
                })
                .await
                .unwrap()
                .unwrap();
            assert!(other.hash.is_some(), "the other board is pushed and marked");
        }

        #[tokio::test]
        async fn a_board_that_fails_is_recorded_and_the_next_is_still_sent() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t1, _ws, key1) = fixture(&pg).await;
            let (_t2, key2) = second_board(&pg).await;
            // Board 1's plan tenant is not a uuid: its push fails before any mark.
            let p = plan(vec![
                mapped(&key1, "not-a-uuid"),
                mapped(&key2, &uuid::Uuid::new_v4().to_string()),
            ]);
            let plane = StubPlane::default();
            let out = push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await;
            assert!(out.is_err(), "a board's fault reaches the tick");
            assert_eq!(plane.delivered.lock().unwrap().len(), 1, "the other board is still sent");
            let (state, why) =
                state_of(&pg, &key_of(&pg, t1).await).await.expect("the failure is recorded");
            assert_eq!(state, "error");
            assert!(why.unwrap().contains("not-a-uuid"));
        }

        #[tokio::test]
        async fn a_board_that_could_not_be_built_is_recorded() {
            let pg = PgStore::connect_test().await.unwrap();
            fixture(&pg).await;
            let failed = Boards {
                built: vec![],
                failed: vec![FailedBoard {
                    board_key: "k".repeat(64),
                    error: "sprint 7 has no figures".into(),
                }],
            };
            let out =
                push_delivery(&pg, SLOT, "tok", &StubPlane::default(), &plan(vec![]), &[], &failed)
                    .await;
            assert!(out.is_err());
            let (state, why) = state_of(&pg, &"k".repeat(64)).await.unwrap();
            assert_eq!(
                (state.as_str(), why.as_deref()),
                ("error", Some("sprint 7 has no figures"))
            );
        }

        #[tokio::test]
        async fn the_mark_exists_before_the_board_is_sent() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, _ws, key) = fixture(&pg).await;
            let plane = StubPlane { mark_probe: Some((pg.clone(), t)), ..Default::default() };
            let p = plan(vec![mapped(&key, &uuid::Uuid::new_v4().to_string())]);
            push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await.unwrap();
            assert_eq!(*plane.marks_at_send.lock().unwrap(), [true]);
        }

        #[tokio::test]
        async fn the_push_sends_only_the_boards_it_is_handed() {
            // Facts are built once per tick, before the persona loop: the push never builds.
            let pg = PgStore::connect_test().await.unwrap();
            let (_t, _ws, key) = fixture(&pg).await;
            let plane = StubPlane::default();
            let p = plan(vec![mapped(&key, &uuid::Uuid::new_v4().to_string())]);
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &Boards::default()).await.unwrap(),
                0
            );
            assert!(plane.delivered.lock().unwrap().is_empty());
        }

        #[tokio::test]
        async fn a_renamed_board_is_sent_again_at_once() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, _ws, key) = fixture(&pg).await;
            let p = plan(vec![mapped(&key, &uuid::Uuid::new_v4().to_string())]);
            let plane = StubPlane::default();
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await.unwrap(),
                1
            );
            exec(
                &pg,
                "UPDATE sensei.trackers SET params = '{\"board_name\": \"Renamed\"}' WHERE id = $1",
                t,
            )
            .await;
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await.unwrap(),
                1
            );
        }

        async fn persona_of(pg: &PgStore) -> uuid::Uuid {
            sqlx_core::query_as::query_as::<_, (uuid::Uuid,)>(
                "SELECT id FROM sensei.personas WHERE session_slot = $1",
            )
            .bind(SLOT)
            .fetch_one(pg.pool())
            .await
            .unwrap()
            .0
        }

        /// Every queued withdrawal of this persona, due or backing off: (board_key, tenant).
        async fn queued(pg: &PgStore, persona: uuid::Uuid) -> Vec<(String, uuid::Uuid)> {
            sqlx_core::query_as::query_as(
                "SELECT board_key, tenant_id FROM sensei.delivery_withdrawals WHERE persona_id = $1 ORDER BY queued_at",
            )
            .bind(persona)
            .fetch_all(pg.pool())
            .await
            .unwrap()
        }

        /// Gate 11 (B13): deleting a pushed tracker queues one withdrawal in the same
        /// transaction, and the next pass sends it, signed as this install.
        #[tokio::test]
        async fn deleting_a_pushed_tracker_queues_one_withdrawal_and_the_next_pass_sends_it() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, ws, key) = fixture(&pg).await;
            let tenant = uuid::Uuid::new_v4();
            let p = plan(vec![mapped(&key, &tenant.to_string())]);
            push_delivery(&pg, SLOT, "tok", &StubPlane::default(), &p, &[], &boards(&pg).await)
                .await
                .unwrap();
            let board = key_of(&pg, t).await;
            let persona = persona_of(&pg).await;
            assert!(
                queued(&pg, persona).await.is_empty(),
                "nothing queued while the board is shared"
            );

            assert!(pg.delete_tracker(ws, t).await.unwrap());
            assert_eq!(
                queued(&pg, persona).await,
                [(board.clone(), tenant)],
                "one, though two parts were marked"
            );

            let plane = StubPlane::default();
            push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &Boards::default()).await.unwrap();
            assert_eq!(*plane.withdrawn.lock().unwrap(), [(board, tenant, persona)]);
            assert!(queued(&pg, persona).await.is_empty(), "a landed withdrawal leaves the queue");
            let withdrawn = plane.withdrawn.lock().unwrap()[0].0.clone();
            let (state, _) = state_of(&pg, &withdrawn).await.unwrap();
            assert_eq!(state, "synced", "a withdrawn board does not stay in error");
            push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &Boards::default()).await.unwrap();
            assert_eq!(plane.withdrawn.lock().unwrap().len(), 1, "sent once");
        }

        #[tokio::test]
        async fn a_withdrawal_that_fails_stays_queued_with_why_and_goes_next_pass() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, ws, key) = fixture(&pg).await;
            let tenant = uuid::Uuid::new_v4();
            let p = plan(vec![mapped(&key, &tenant.to_string())]);
            push_delivery(&pg, SLOT, "tok", &StubPlane::default(), &p, &[], &boards(&pg).await)
                .await
                .unwrap();
            let board = key_of(&pg, t).await;
            let persona = persona_of(&pg).await;
            pg.delete_tracker(ws, t).await.unwrap();
            let down = StubPlane {
                withdrawal: Some(Err(DeliveryError::Failed("unreachable".into()))),
                ..Default::default()
            };
            let out = push_delivery(&pg, SLOT, "tok", &down, &p, &[], &Boards::default()).await;
            assert!(out.is_err(), "a withdrawal not sent is the tick's failure");
            let (error,): (Option<String>,) = sqlx_core::query_as::query_as(
                "SELECT error FROM sensei.delivery_withdrawals WHERE board_key = $1 AND persona_id = $2",
            )
            .bind(&board)
            .bind(persona)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            assert!(error.unwrap().contains("unreachable"));
            let (state, _) = state_of(&pg, &board).await.expect("recorded in the sync state");
            assert_eq!(state, "error");
            push_delivery(&pg, SLOT, "tok", &StubPlane::default(), &p, &[], &Boards::default())
                .await
                .unwrap();
            assert!(queued(&pg, persona).await.is_empty());
        }

        /// A workspace removed (pruned or deleted) takes its trackers by cascade: the
        /// trigger still queues their withdrawals.
        #[tokio::test]
        async fn a_workspace_removed_with_its_tracker_queues_the_withdrawal() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, ws, key) = fixture(&pg).await;
            let tenant = uuid::Uuid::new_v4();
            push_delivery(
                &pg,
                SLOT,
                "tok",
                &StubPlane::default(),
                &plan(vec![mapped(&key, &tenant.to_string())]),
                &[],
                &boards(&pg).await,
            )
            .await
            .unwrap();
            let board = key_of(&pg, t).await;
            exec(&pg, "DELETE FROM sensei.workspaces WHERE id = $1", ws).await;
            assert_eq!(queued(&pg, persona_of(&pg).await).await, [(board, tenant)]);
        }

        /// A refused withdrawal waits an hour, and meanwhile fails no tick.
        #[tokio::test]
        async fn a_refused_withdrawal_backs_off_and_does_not_fail_every_tick() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, ws, key) = fixture(&pg).await;
            let tenant = uuid::Uuid::new_v4();
            let p = plan(vec![mapped(&key, &tenant.to_string())]);
            push_delivery(&pg, SLOT, "tok", &StubPlane::default(), &p, &[], &boards(&pg).await)
                .await
                .unwrap();
            pg.delete_tracker(ws, t).await.unwrap();
            let refusing = StubPlane {
                withdrawal: Some(Err(DeliveryError::Refused { status: 403, body: "no".into() })),
                ..Default::default()
            };
            assert!(
                push_delivery(&pg, SLOT, "tok", &refusing, &p, &[], &Boards::default())
                    .await
                    .is_err()
            );
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &refusing, &p, &[], &Boards::default())
                    .await
                    .unwrap(),
                0
            );
            assert_eq!(
                refusing.withdrawn.lock().unwrap().len(),
                1,
                "not tried again within the hour"
            );
            assert_eq!(queued(&pg, persona_of(&pg).await).await.len(), 1, "still queued");
            exec(&pg, "UPDATE sensei.delivery_withdrawals SET refused_at = now() - interval '61 minutes' WHERE persona_id = (SELECT id FROM sensei.personas WHERE session_slot = 'ztest-delivery-slot') AND $1 IS NOT NULL", t).await;
            push_delivery(&pg, SLOT, "tok", &StubPlane::default(), &p, &[], &Boards::default())
                .await
                .unwrap();
            assert!(
                queued(&pg, persona_of(&pg).await).await.is_empty(),
                "tried again after the hour"
            );
        }

        /// A board pushed and acknowledged again clears a withdrawal still queued for
        /// it, so the withdrawal can never later remove the fresh push.
        #[tokio::test]
        async fn a_board_pushed_again_clears_its_queued_withdrawal() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, _ws, key) = fixture(&pg).await;
            let tenant = uuid::Uuid::new_v4();
            let shared = plan(vec![mapped(&key, &tenant.to_string())]);
            let mut built = boards(&pg).await;
            built.built.retain(|b| b.tracker_id == t);
            built.failed.clear();
            push_delivery(&pg, SLOT, "tok", &StubPlane::default(), &shared, &[], &built)
                .await
                .unwrap();
            // Unshared: a withdrawal is queued; shared again while it keeps failing.
            push_delivery(
                &pg,
                SLOT,
                "tok",
                &StubPlane {
                    withdrawal: Some(Err(DeliveryError::Failed("down".into()))),
                    ..Default::default()
                },
                &plan(vec![]),
                &[],
                &built,
            )
            .await
            .ok();
            assert_eq!(queued(&pg, persona_of(&pg).await).await.len(), 1);
            let flaky = StubPlane {
                withdrawal: Some(Err(DeliveryError::Failed("down".into()))),
                ..Default::default()
            };
            let out = push_delivery(&pg, SLOT, "tok", &flaky, &shared, &[], &built).await;
            assert!(out.is_err(), "the failed withdrawal is still this tick's fault");
            assert_eq!(flaky.delivered.lock().unwrap().len(), 1, "the board is pushed");
            assert!(
                queued(&pg, persona_of(&pg).await).await.is_empty(),
                "and its acknowledged push clears the withdrawal"
            );
        }

        /// Gate 11: a pushed board whose workspace loses its shared repository is
        /// withdrawn, and its marks go so it is queued once.
        #[tokio::test]
        async fn a_pushed_board_that_is_no_longer_shared_is_withdrawn() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, _ws, key) = fixture(&pg).await;
            let tenant = uuid::Uuid::new_v4();
            push_delivery(
                &pg,
                SLOT,
                "tok",
                &StubPlane::default(),
                &plan(vec![mapped(&key, &tenant.to_string())]),
                &[],
                &boards(&pg).await,
            )
            .await
            .unwrap();
            let board = key_of(&pg, t).await;
            let persona = persona_of(&pg).await;
            let mut built = boards(&pg).await;
            built.built.retain(|b| b.tracker_id == t);
            built.failed.clear();
            let plane = StubPlane::default();
            push_delivery(&pg, SLOT, "tok", &plane, &plan(vec![]), &[], &built).await.unwrap();
            assert_eq!(queued(&pg, persona).await, [(board.clone(), tenant)]);
            let (marks,): (i64,) = sqlx_core::query_as::query_as(
                "SELECT count(*) FROM sensei.tracker_push_marks WHERE tracker_id = $1",
            )
            .bind(t)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            assert_eq!(marks, 0);
            push_delivery(&pg, SLOT, "tok", &plane, &plan(vec![]), &[], &built).await.unwrap();
            assert_eq!(
                *plane.withdrawn.lock().unwrap(),
                [(board, tenant, persona)],
                "sent once, next pass"
            );
            assert!(plane.delivered.lock().unwrap().is_empty());
        }

        /// The `repo_key` of a repository folder's repository.
        async fn repo_key_of(pg: &PgStore, folder: uuid::Uuid) -> String {
            sqlx_core::query_as::query_as::<_, (String,)>(
                "SELECT r.repo_key FROM sensei.folders f JOIN sensei.repositories r ON r.id = f.repository_id WHERE f.id = $1",
            )
            .bind(folder)
            .fetch_one(pg.pool())
            .await
            .unwrap()
            .0
        }

        /// Gate 9 (#240, A2): only a session from a repository this persona alone
        /// elected reaches effort; one from a shared repository, or from one with no
        /// key, is held back and counted.
        #[tokio::test]
        async fn effort_comes_only_from_provable_sessions_and_the_rest_is_held_back() {
            use crate::tracker::sync::{SYNC_DEADLINE, sync_tracker};
            use crate::tracker::test_support::{FakeBoard, repo_in, session_with};
            let pg = PgStore::connect_test().await.unwrap();
            let (t, ws) = crate::tracker::connect::tests::connected_tracker(&pg).await;
            let (mine, shared, keyless) =
                (repo_in(&pg, ws).await, repo_in(&pg, ws).await, repo_in(&pg, ws).await);
            let (mine_key, shared_key) =
                (repo_key_of(&pg, mine).await, repo_key_of(&pg, shared).await);
            exec(
                &pg,
                "UPDATE sensei.repositories SET repo_key = NULL
                        WHERE id = (SELECT repository_id FROM sensei.folders WHERE id = $1)",
                keyless,
            )
            .await;
            for folder in [mine, shared, keyless] {
                session_with(&pg, Some(folder), &["fix/AUTH-2-x"], &[]).await;
            }
            sync_tracker(
                &pg,
                &TrackerLocks::default(),
                t,
                &crate::tracker::jira::JiraAdapter,
                &FakeBoard::standard(),
                SYNC_DEADLINE,
            )
            .await
            .unwrap();
            let board = crate::tasks::dojo_delivery::BuiltBoard {
                tracker_id: t,
                workspace_id: ws,
                kind: "jira".into(),
                board_name: "AUTH".into(),
                board_key: "k".repeat(64),
                facts: serde_json::json!({}),
                hash: "h".into(),
                tickets: 0,
            };
            let exclusive = std::collections::HashSet::from([mine_key.clone()]);
            let e = crate::tasks::dojo_delivery::build_effort(
                &pg,
                &board,
                &exclusive,
                chrono::Utc::now(),
            )
            .await
            .unwrap();
            assert_eq!(e.held_back_sessions, 2, "the shared and the keyless session");
            let tickets = e.json["tickets"].as_array().unwrap();
            assert_eq!(tickets.len(), 1);
            assert_eq!(tickets[0]["key"], "AUTH-2");
            assert_eq!(tickets[0]["values"]["sessions"], 1);
            assert_eq!(tickets[0]["repo_keys"], serde_json::json!([mine_key]));
            assert_eq!(e.json["project"]["values"]["sessions"], 1);
            assert!(!e.json.to_string().contains(&shared_key));

            // Nothing provable: no row at all, never a row of zeros.
            let none = crate::tasks::dojo_delivery::build_effort(
                &pg,
                &board,
                &Default::default(),
                chrono::Utc::now(),
            )
            .await
            .unwrap();
            assert_eq!(
                none.json,
                serde_json::json!({ "project": null, "sprints": [], "tickets": [] })
            );
            assert_eq!(none.held_back_sessions, 3);
        }

        /// Gates 9 and 8 through the real push (#240): the persona's exclusive
        /// repository alone feeds the ticket, sprint and project rows of the body
        /// sent; a shared repository's key never travels; an unknown is null, not 0;
        /// a refusal marks the effort part's hash as well as the facts'.
        #[tokio::test]
        async fn the_push_sends_effort_from_the_exclusive_repository_only_and_marks_both_parts() {
            use crate::tracker::sync::{SYNC_DEADLINE, sync_tracker};
            use crate::tracker::test_support::{FakeBoard, repo_in, session_with};
            let pg = PgStore::connect_test().await.unwrap();
            let (t, ws) = crate::tracker::connect::tests::connected_tracker(&pg).await;
            let (mine, shared) = (repo_in(&pg, ws).await, repo_in(&pg, ws).await);
            let (mine_key, shared_key) =
                (repo_key_of(&pg, mine).await, repo_key_of(&pg, shared).await);
            // AUTH-2 sits in the active sprint 101: both sessions fall in its window.
            for folder in [mine, shared] {
                session_with(&pg, Some(folder), &["fix/AUTH-2-x"], &[]).await;
            }
            sync_tracker(
                &pg,
                &TrackerLocks::default(),
                t,
                &crate::tracker::jira::JiraAdapter,
                &FakeBoard::standard(),
                SYNC_DEADLINE,
            )
            .await
            .unwrap();
            sqlx_core::query::query(
                "INSERT INTO sensei.personas (label, session_slot, verified_at) VALUES ('ztest-delivery', $1, now())
                 ON CONFLICT DO NOTHING",
            )
            .bind(SLOT)
            .execute(pg.pool())
            .await
            .unwrap();
            let mut built = boards(&pg).await;
            built.built.retain(|b| b.tracker_id == t);
            built.failed.clear();
            assert_eq!(built.built.len(), 1, "the synced sprint board is built");
            let tenant = uuid::Uuid::new_v4().to_string();
            let p = plan(vec![mapped(&mine_key, &tenant), mapped(&shared_key, &tenant)]);

            let plane = StubPlane::default();
            assert_eq!(
                push_delivery(
                    &pg,
                    SLOT,
                    "tok",
                    &plane,
                    &p,
                    std::slice::from_ref(&mine_key),
                    &built
                )
                .await
                .unwrap(),
                1
            );
            let body = plane.delivered.lock().unwrap()[0].clone();
            let effort = &body["effort"];
            let tickets = effort["tickets"].as_array().unwrap();
            assert_eq!(tickets.len(), 1);
            assert_eq!(
                (tickets[0]["key"].as_str(), tickets[0]["values"]["sessions"].as_i64()),
                (Some("AUTH-2"), Some(1))
            );
            assert_eq!(tickets[0]["repo_keys"], serde_json::json!([mine_key]));
            let sprints = effort["sprints"].as_array().unwrap();
            assert_eq!(sprints.len(), 1, "{effort}");
            assert_eq!(sprints[0]["external_id"], "101");
            assert_eq!(sprints[0]["values"]["sessions"], 1);
            assert_eq!(sprints[0]["repo_keys"], serde_json::json!([mine_key]));
            assert_eq!(effort["project"]["values"]["tokens"], serde_json::Value::Null);
            assert_eq!(effort["project"]["reasons"]["tokens"], "no_usage");
            assert!(
                !body["effort"].to_string().contains(&shared_key),
                "a shared repository's session travelled"
            );

            // A refusal marks both parts' hashes; neither goes again within the hour.
            exec(&pg, "DELETE FROM sensei.tracker_push_marks WHERE tracker_id = $1", t).await;
            let refusing = StubPlane {
                delivery: Some(Err(DeliveryError::Refused { status: 400, body: "bad".into() })),
                ..Default::default()
            };
            push_delivery(&pg, SLOT, "tok", &refusing, &p, std::slice::from_ref(&mine_key), &built)
                .await
                .unwrap();
            let (refused,): (Vec<String>,) = sqlx_core::query_as::query_as(
                "SELECT array_agg(part ORDER BY part) FROM sensei.tracker_push_marks
                  WHERE tracker_id = $1 AND failed_hash IS NOT NULL AND hash IS NULL",
            )
            .bind(t)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            assert_eq!(refused, ["effort", "facts"]);
            push_delivery(&pg, SLOT, "tok", &refusing, &p, std::slice::from_ref(&mine_key), &built)
                .await
                .unwrap();
            assert_eq!(
                refusing.delivered.lock().unwrap().len(),
                1,
                "a refused body waits for a change"
            );
        }

        #[tokio::test]
        async fn the_body_carries_the_persona_effort_and_a_changed_effort_alone_is_sent() {
            let pg = PgStore::connect_test().await.unwrap();
            let (t, _ws, key) = fixture(&pg).await;
            let plane = StubPlane::default();
            let p = plan(vec![mapped(&key, &uuid::Uuid::new_v4().to_string())]);
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await.unwrap(),
                1
            );
            let body = plane.delivered.lock().unwrap()[0].clone();
            assert_eq!(body["effort"]["tickets"], serde_json::json!([]));
            assert_eq!(body["effort"]["project"], serde_json::Value::Null);
            let (persona,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
                "SELECT id FROM sensei.personas WHERE session_slot = $1",
            )
            .bind(SLOT)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            assert_eq!(
                body["effort"]["source"],
                serde_json::json!(persona.to_string()),
                "the install that pushed"
            );
            let (parts,): (Vec<String>,) = sqlx_core::query_as::query_as(
                "SELECT array_agg(part ORDER BY part) FROM sensei.tracker_push_marks WHERE tracker_id = $1 AND hash IS NOT NULL",
            )
            .bind(t)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            assert_eq!(parts, ["effort", "facts"], "each part is acknowledged under its own mark");
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await.unwrap(),
                0
            );
            exec(&pg, "UPDATE sensei.tracker_push_marks SET hash = 'before' WHERE tracker_id = $1 AND part = 'effort'", t).await;
            assert_eq!(
                push_delivery(&pg, SLOT, "tok", &plane, &p, &[], &boards(&pg).await).await.unwrap(),
                1,
                "the effort part alone was due: the board goes again"
            );
        }
    }
}
