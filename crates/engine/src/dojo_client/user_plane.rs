//! The USER-plane dōjō client — "what may I sync, as me?"
//!
//! Distinct from `dojo/client.rs`, which is the TENANT plane: that one addresses
//! artifacts, rules and relay rows that genuinely belong to a tenant, as the
//! persona a membership is bound to. This one carries the persona's own Supabase access token and asks two
//! questions that are only answerable for a USER:
//!
//!   POST /v1/you/repositories   IDENTITY.    Which tenant does each repo belong to?
//!   GET  /v1/you/sync/plan      ENTITLEMENT. Of those, which may I sync right now?
//!
//! The split is the dōjō's (`dojo/src/lib/server/repositories.ts`) and the reason
//! is that a repository mapping to NO tenant has no tenant to be denied under —
//! so `unmapped` is a registration outcome and `denied` carries only entitlement
//! reasons.
//!
//! Deserialization is the whole risk surface here, which is why the tests below
//! decode the dōjō's literal response shapes rather than round-tripping this
//! module's own structs: a round-trip agrees with itself no matter how far both
//! ends have drifted from the server.

use serde::{Deserialize, Serialize};

/// A repository the dōjō resolved to a tenant.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct MappedRepo {
    pub repo_key: String,
    /// Why filing the repository under its workspace failed (#299) — the
    /// registration still stood. Absent on success and on a sync plan.
    #[serde(default)]
    pub workspace_error: Option<String>,
    /// The tenant's `{origin}/{slug}` discovery key — for logs and display.
    pub tenant: String,
    /// The tenant's uuid. What gets stored in `sensei.repositories.tenant_id`,
    /// because a slug rename changes `tenant` and would strand every stored row.
    pub tenant_id: String,
    pub repo_id: String,
    /// Catalogue metric KEYS this tenant has switched OFF for this repository.
    ///
    /// The DISABLED set, because absence means enabled: a metric added to the
    /// catalogue later is then automatically on, whereas an "enabled" list would
    /// have it arrive off everywhere no row happens to mention.
    ///
    /// `#[serde(default)]` so a dōjō that predates the field is read as "nothing
    /// disabled" — the whole catalogue, which is the correct default and the only
    /// safe direction: guessing DISABLED would silently stop computing metrics
    /// nobody asked to stop.
    #[serde(default)]
    pub disabled_metrics: Vec<String>,
    /// The branches whose code graph this repository shares (#225;
    /// graph-sync.md §9): a checkout is pushed only when its branch is one of
    /// these. Absent (a dōjō that predates the field) or empty → the graph does
    /// not sync. Never a guessed `main`.
    #[serde(default)]
    pub graph_branches: Vec<GraphBranch>,
}

/// One tracked branch of a repository's shared code graph.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct GraphBranch {
    pub branch: String,
    pub is_default: bool,
}

/// The commit a graph push was read at: its branch, sha and committer time.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GraphCommit {
    pub branch: String,
    pub sha: String,
    /// RFC 3339; the dōjō orders slices of one file by it.
    pub committed_at: String,
}

/// One `POST /v1/you/graph` batch. `slices` are the JSON the dōjō's
/// `file_graph_slices` reads; `manifest` (path → content hash) only on a
/// repository's last batch — `None` is sent as null and never prunes.
#[derive(Debug, Serialize)]
pub struct GraphPush<'a> {
    pub repo_key: &'a str,
    pub commit: &'a GraphCommit,
    pub slices: &'a [serde_json::Value],
    pub manifest: Option<&'a std::collections::BTreeMap<String, String>>,
}

/// What the dōjō did with a graph batch.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct GraphPushResult {
    pub files: u32,
    pub refused_older: u32,
    pub pruned: u32,
}

/// The accepted content hash of each file the dōjō holds for one branch.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct GraphHashes {
    pub files: std::collections::HashMap<String, String>,
}

/// Which metrics are still wanted for each repository, across every tenant.
///
/// A UNION, and that is the whole point: a repository can be shared with more
/// than one dōjō, and one tenant switching a metric off must not stop the others
/// from getting it. So a metric is wanted while ANY consuming tenant still wants
/// it, and skippable only when every one of them has turned it off.
///
/// Returns the DISABLED-everywhere set per repo_key, so an empty entry (the
/// common case) means "compute everything" and costs nothing to carry.
pub fn disabled_everywhere(plan: &SyncPlan) -> std::collections::HashMap<String, Vec<String>> {
    use std::collections::{HashMap, HashSet};
    // Per repo: the intersection of the tenants' disabled sets. Intersection,
    // not union — a metric is only skippable when NO tenant wants it.
    let mut acc: HashMap<String, Option<HashSet<String>>> = HashMap::new();
    for r in &plan.allowed {
        let mine: HashSet<String> = r.disabled_metrics.iter().cloned().collect();
        match acc.get_mut(&r.repo_key) {
            // Second and later tenants narrow the set.
            Some(Some(seen)) => *seen = seen.intersection(&mine).cloned().collect(),
            Some(None) => {}
            None => {
                acc.insert(r.repo_key.clone(), Some(mine));
            }
        }
    }
    acc.into_iter()
        .filter_map(|(k, v)| {
            let mut keys: Vec<String> = v?.into_iter().collect();
            if keys.is_empty() {
                return None;
            }
            keys.sort();
            Some((k, keys))
        })
        .collect()
}

/// A repository that could not be attached to a tenant.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct UnmappedRepo {
    pub repo_key: String,
    /// `unknown_host` | `no_connection` | `ambiguous` | `not_a_member`.
    ///
    /// Kept as a String rather than an enum on purpose: an unrecognised reason
    /// from a newer dōjō must reach the log intact. Decoding it into an `Other`
    /// variant or a default would discard the only information the message had.
    pub reason: String,
}

/// A repository that is known but may not sync.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct DeniedRepo {
    pub repo_key: String,
    pub tenant: String,
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct RegisterResult {
    #[serde(default)]
    pub mapped: Vec<MappedRepo>,
    #[serde(default)]
    pub unmapped: Vec<UnmappedRepo>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct SyncPlan {
    #[serde(default)]
    pub allowed: Vec<MappedRepo>,
    /// Live entitlement refusals (`not_subscribed`, `forge_visibility_unknown`,
    /// …) from `dojo.all_my_repositories` — the repositories the daemon must
    /// not sync, each with the reason it may show. `#[serde(default)]` so a
    /// dōjō that predates the field still decodes.
    #[serde(default)]
    pub denied: Vec<DeniedRepo>,
}

/// One of the signed-in person's memberships, as `GET /v1/you/memberships`
/// lists it. Signing in is joining (#236 step 4e): the daemon creates its local
/// membership from this and binds it to the persona.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct MyMembership {
    pub id: uuid::Uuid,
    pub tenant_key: String,
    pub role: String,
    /// employer | client | community | personal — drives client precedence.
    pub kind: String,
    /// The git-remote owners the membership covers.
    pub org_slugs: Vec<String>,
    pub authenticated_via: String,
    pub attribution_default: String,
}

/// The `GET /v1/you/memberships` envelope.
#[derive(Debug, Deserialize)]
pub struct MyMemberships {
    pub memberships: Vec<MyMembership>,
}

/// The `GET /v1/you/suggestions` envelope (#19 2.3).
#[derive(Debug, Deserialize)]
pub struct MySuggestions {
    pub groups: Vec<dojo_protocol::SuggestionGroup>,
}

/// One repository being offered for registration.
#[derive(Debug, serde::Serialize)]
pub struct RepoInput<'a> {
    pub repo_key: &'a str,
    pub remote_url: Option<&'a str>,
    pub name: &'a str,
    /// Its workspace (#299, D12): the dōjō files the mapped repository under it.
    /// Omitted, never `null`, when there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<RepoWorkspaceInput<'a>>,
    /// Branches this daemon tracks for graph sync (#19 1.5): offered so the
    /// dōjō echoes acceptance in the plan; the local set is authoritative.
    /// Omitted when none are tracked (not yet seeded).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracked_branches: Vec<String>,
}

/// A workspace as a registration names it — the slug and name a relay run
/// sends; the dōjō derives the classification from where the repository lives.
#[derive(Debug, serde::Serialize)]
pub struct RepoWorkspaceInput<'a> {
    pub slug: &'a str,
    pub name: &'a str,
}

/// `GET /v1/t/{tenant_key}/toggles/overrides` on a dōjō.
/// One resolution context for the target resolver (TG3/TG5, #113/#115):
/// a dōjō repository plus optional sprint / task-type / task keys.
#[derive(Debug, Clone, Serialize)]
pub struct TargetContextInput {
    pub repository_id: uuid::Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sprint_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_key: Option<String>,
}

/// One resolved target row from `dojo.targets_resolve_batch`, tagged with
/// the 0-based index of its context in the request.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ResolvedTarget {
    pub context_index: usize,
    pub target_id: uuid::Uuid,
    pub level: String,
    pub metric_key: String,
    pub paths: Option<Vec<String>>,
    pub threshold: f64,
    pub comparator: String,
    pub mode: String,
    pub ratchet: bool,
    pub delta_scoped: bool,
    pub min_coverage: Option<f64>,
    pub unit: Option<String>,
    pub source_label: Option<String>,
    pub set_at: Option<chrono::DateTime<chrono::Utc>>,
    pub note: Option<String>,
    pub entitled: bool,
    pub reason_code: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TargetsResolveResponse {
    targets: Vec<ResolvedTarget>,
}

/// `POST /v1/t/{tenant_key}/targets/resolve`
pub fn targets_resolve_url(dojo_url: &str, tenant_key: &str) -> String {
    format!("{}/v1/t/{tenant_key}/targets/resolve", dojo_url.trim_end_matches('/'))
}

/// One result row as the daemon pushes it (TG4): the dojo-targets
/// ids, the verdict, and the fix copy — everything
/// `dojo.target_results_file` validates and files.
#[derive(Debug, Clone, Serialize)]
pub struct TargetResultPush {
    pub repository_id: uuid::Uuid,
    pub target_id: uuid::Uuid,
    pub subject_kind: String,
    pub subject_key: Option<String>,
    pub head_sha: String,
    pub verdict: String,
    pub mode: String,
    pub reading: Option<f64>,
    pub threshold: f64,
    pub effective_threshold: f64,
    pub reason_code: Option<String>,
    pub fix_items: serde_json::Value,
    pub fix_title: Option<String>,
    pub fix_detail: Option<String>,
    pub evaluated_at: chrono::DateTime<chrono::Utc>,
}

/// What the results route accepted: a count plus the indexes it
/// refused (the caller marks exactly the accepted rows shared).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct TargetResultsPushOutcome {
    pub accepted: usize,
    #[serde(default)]
    pub rejected: Vec<TargetResultRejected>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct TargetResultRejected {
    pub index: usize,
    #[serde(default)]
    pub reason: Option<String>,
}

/// `POST /v1/t/{tenant_key}/targets/results`
pub fn targets_results_url(dojo_url: &str, tenant_key: &str) -> String {
    format!("{}/v1/t/{tenant_key}/targets/results", dojo_url.trim_end_matches('/'))
}

pub fn toggle_overrides_url(dojo_url: &str, tenant_key: &str) -> String {
    format!("{}/v1/t/{tenant_key}/toggles/overrides", dojo_url.trim_end_matches('/'))
}

pub fn endpoint(dojo_url: &str, path: &str) -> String {
    format!("{dojo_url}/v1/you/{path}")
}

/// Send a response body through serde, failing loudly on a shape we do not know.
///
/// The body is included in the error. A bare "missing field `tenant_id`" with no
/// sight of what actually arrived is the least useful failure this client can
/// produce, and the cycle runs unattended — nobody will be watching to re-run it
/// with more logging.
fn decode<T: serde::de::DeserializeOwned>(what: &str, text: &str) -> Result<T, String> {
    serde_json::from_str(text)
        .map_err(|e| format!("dōjō returned an unreadable {what}: {e} — body: {text}"))
}

async fn send(req: reqwest::RequestBuilder, token: &str, what: &str) -> Result<String, String> {
    let r = req
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| format!("could not reach dōjō for the {what}: {e}"))?;
    let status = r.status();
    let text = r.text().await.unwrap_or_default();
    if !status.is_success() {
        // Surfaced, never swallowed into an empty result: a 403 that decoded as
        // "no repositories allowed" would silently stop all syncing and look
        // exactly like having nothing to sync.
        return Err(format!("dōjō returned {} for the {what}: {text}", status.as_u16()));
    }
    Ok(text)
}

/// Repositories registered per request. The dōjō runs on Cloudflare Workers,
/// which cap the outbound calls one request may make (50 on the free plan), and
/// registering costs one or two per repository: 157 in one request failed in
/// production with "Too many subrequests" (2026-11-03).
pub const REGISTER_BATCH: usize = 15;

/// `POST /v1/you/repositories` — register these repositories and learn their
/// tenants, [`REGISTER_BATCH`] at a time; the answers are one answer.
pub async fn register_repositories(
    dojo_url: &str,
    token: &str,
    repos: &[RepoInput<'_>],
) -> Result<RegisterResult, String> {
    register_in_batches(repos, REGISTER_BATCH, |batch| async move {
        let req = crate::http::http_client()
            .post(endpoint(dojo_url, "repositories"))
            .json(&serde_json::json!({ "repos": batch }));
        decode("registration", &send(req, token, "registration").await?)
    })
    .await
}

/// Register `repos` `size` at a time and merge the answers, in order. A batch
/// that fails fails the whole: half an answer read as the whole would record
/// verdicts for half the repositories as if they were final.
async fn register_in_batches<'r, F, Fut>(
    repos: &'r [RepoInput<'r>],
    size: usize,
    mut register: F,
) -> Result<RegisterResult, String>
where
    F: FnMut(&'r [RepoInput<'r>]) -> Fut,
    Fut: std::future::Future<Output = Result<RegisterResult, String>>,
{
    let mut all = RegisterResult { mapped: Vec::new(), unmapped: Vec::new() };
    for batch in repos.chunks(size.max(1)) {
        let one = register(batch).await?;
        all.mapped.extend(one.mapped);
        all.unmapped.extend(one.unmapped);
    }
    Ok(all)
}

/// The three calls the sync cycle makes, behind a trait.
///
/// Not indirection for its own sake. Before this existed the cycle called the free
/// functions below directly, so no test could reach `sync_persona` or
/// `push_allowed` at all: **the entire body of `tick` could be replaced with
/// `Ok(())` and both of its tests still passed.** Push failure, partial
/// acceptance, an unparseable tenant id, an empty allow-list and the per-persona
/// isolation were all unguarded.
///
/// `#[async_trait]` because the cycle holds it as `&dyn UserPlane` — the alternative
/// (generics) would infect every caller's signature for no gain here.
// `async_trait` desugars each method to a `Pin<Box<dyn Future>>` and stamps
// `#[must_use]` on it; clippy 1.99 added `double_must_use`, which then fires on
// a return type that is already must-use. The attribute is the macro's, not
// ours, and clippy's external-macro suppression does not reach proc-macro output
// that keeps call-site spans.
#[allow(clippy::double_must_use)]
#[async_trait::async_trait]
pub trait UserPlane: Send + Sync {
    async fn register_repositories(
        &self,
        token: &str,
        repos: &[RepoInput<'_>],
    ) -> Result<RegisterResult, String>;

    async fn sync_plan(&self, token: &str) -> Result<SyncPlan, String>;

    /// The person's own memberships (`GET /v1/you/memberships`).
    async fn my_memberships(&self, token: &str) -> Result<Vec<MyMembership>, String>;

    /// The person's workspace suggestions (`GET /v1/you/suggestions`,
    /// #19 2.3): dōjō-detected repo groups awaiting a local decision.
    async fn my_suggestions(
        &self,
        token: &str,
    ) -> Result<Vec<dojo_protocol::SuggestionGroup>, String>;

    /// The tenant's signed toggle overrides, raw (`GET
    /// /v1/t/{tenant_key}/toggles/overrides`, #549). Raw JSON text —
    /// verification + application stay in `toggles.rs`, next to the key.
    async fn toggle_overrides(&self, token: &str, tenant_key: &str) -> Result<String, String>;

    /// The person's glyph choice and when it was made (`GET /v1/you/preferences`, #133).
    async fn preferences(&self, token: &str) -> Result<super::glyph_sync::GlyphPref, String>;

    /// Send a glyph choice; the dōjō keeps the later one and answers what it holds.
    async fn put_glyphs(
        &self,
        token: &str,
        choice: &super::glyph_sync::GlyphPref,
    ) -> Result<super::glyph_sync::GlyphPref, String>;

    /// Hand the dōjō the forge token so it can re-read repository visibility.
    ///
    /// `Err` when the dōjō reports it did NOT provision, even though that answer
    /// arrives as an HTTP 200.
    async fn provision(
        &self,
        token: &str,
        provider_token: &str,
    ) -> Result<ProvisionOutcome, String>;

    async fn push_metrics(
        &self,
        token: &str,
        metrics: &[MetricPush<'_>],
    ) -> Result<IngestResult, String>;

    /// The content hashes the dōjō holds for one branch of a repository (#225).
    async fn graph_hashes(
        &self,
        token: &str,
        repo_key: &str,
        branch: &str,
    ) -> Result<GraphHashes, String>;

    /// File one batch of a repository's graph slices (#225).
    async fn push_graph(
        &self,
        token: &str,
        push: &GraphPush<'_>,
    ) -> Result<GraphPushResult, String>;

    /// Switch one catalogue metric off (or back on) for one repository.
    ///
    /// The daemon does not decide this and does not cache the decision — it
    /// carries a click from the settings screen to the tenant that owns the
    /// ruling. The dōjō re-derives who may set it from
    /// `all_my_repositories.configurable_by_me`, so a daemon that sent this for a
    /// repository the caller cannot configure is refused, not trusted.
    async fn set_metric_activation(
        &self,
        token: &str,
        repo_key: &str,
        metric: &str,
        enabled: bool,
    ) -> Result<ActivationOutcome, String>;

    /// Push one tracker board's delivery facts (`POST /v1/you/delivery`,
    /// tracker-delivery-metrics D3/D4). `body` is the serialized request, already
    /// size-checked.
    async fn push_delivery(
        &self,
        token: &str,
        body: &[u8],
    ) -> Result<DeliveryOutcome, DeliveryError>;

    /// `DELETE /v1/you/delivery/{board_key}?tenant_id=&source=` — withdraw what this
    /// install reported for a board (tracker-delivery-metrics B13; #355). `Ok` when
    /// the dōjō removed it or had nothing of it (204 or 404).
    async fn withdraw_delivery(
        &self,
        token: &str,
        board_key: &str,
        tenant_id: uuid::Uuid,
        source: uuid::Uuid,
    ) -> Result<(), DeliveryError>;

    /// Resolve effective targets for many contexts in ONE call (TG3
    /// batch, #113): `POST /v1/t/{tenant_key}/targets/resolve`. The
    /// default refuses — a plane that has not implemented the route must
    /// fail loudly (the sync records the error), never answer empty.
    async fn targets_resolve_batch(
        &self,
        _token: &str,
        _tenant_key: &str,
        _contexts: &[TargetContextInput],
    ) -> Result<Vec<ResolvedTarget>, String> {
        Err("this dōjō plane cannot resolve targets yet".to_string())
    }

    /// Push evaluated target results (TG4): `POST
    /// /v1/t/{tenant_key}/targets/results`, batches of ≤200. The
    /// default refuses — an unimplemented plane must fail loudly
    /// (rows stay unshared), never claim acceptance.
    async fn push_target_results(
        &self,
        _token: &str,
        _tenant_key: &str,
        _rows: &[TargetResultPush],
    ) -> Result<TargetResultsPushOutcome, String> {
        Err("this dōjō plane cannot accept target results yet".to_string())
    }

    /// The dōjō this plane talks to — for log lines that must name it
    /// (sync-hardening F8: the legacy-complement warn; the cycle-complete
    /// line). Sync, because it is configuration, not a call.
    fn dojo_url(&self) -> &str;
}

/// What the dōjō did with a board's facts: `accepted`, or `stale` (it keeps a
/// better copy).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct DeliveryOutcome {
    pub facts: String,
}

/// Why a board push did not land.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryError {
    /// The dōjō answered and refused (4xx): the same body would be refused again,
    /// so it waits for a change or the backoff. A 409 is `workspace_ambiguous`.
    Refused { status: u16, body: String },
    /// Not reached, a 5xx, or an answer that cannot be read: tried again next tick.
    Failed(String),
}

impl std::fmt::Display for DeliveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeliveryError::Refused { status, body } => {
                write!(f, "dōjō returned {status} for the board push: {body}")
            }
            DeliveryError::Failed(e) => f.write_str(e),
        }
    }
}

/// Read a board push's answer: a 4xx is a refusal, any other failure or an answer
/// that is neither `accepted` nor `stale` is a failure. Pure.
pub fn delivery_answer(status: u16, text: &str) -> Result<DeliveryOutcome, DeliveryError> {
    if (400..500).contains(&status) {
        return Err(DeliveryError::Refused { status, body: text.to_string() });
    }
    if !(200..300).contains(&status) {
        return Err(DeliveryError::Failed(format!(
            "dōjō returned {status} for the board push: {text}"
        )));
    }
    let out: DeliveryOutcome = decode("board push result", text).map_err(DeliveryError::Failed)?;
    if out.facts != "accepted" && out.facts != "stale" {
        return Err(DeliveryError::Failed(format!(
            "dōjō answered the board push with facts = {}",
            out.facts
        )));
    }
    Ok(out)
}

/// What a withdrawal's answer means: removed (204), or the withdrawal route's own
/// "nothing of yours" (404 `{"withdrawn": false}`), are done. Any other 404 — a dōjō
/// without the route, a proxy — proves nothing and is tried again; any other 4xx is
/// refused as sent; anything else is tried again.
pub fn withdrawal_answer(status: u16, text: &str) -> Result<(), DeliveryError> {
    let nothing_there = || {
        serde_json::from_str::<serde_json::Value>(text)
            .is_ok_and(|v| v.get("withdrawn") == Some(&serde_json::Value::Bool(false)))
    };
    match status {
        204 => Ok(()),
        404 if nothing_there() => Ok(()),
        404 => Err(DeliveryError::Failed(format!(
            "dōjō answered 404 without a withdrawal's answer: {text}"
        ))),
        400..=499 => Err(DeliveryError::Refused { status, body: text.to_string() }),
        _ => {
            Err(DeliveryError::Failed(format!("dōjō returned {status} for the withdrawal: {text}")))
        }
    }
}

/// `DELETE /v1/you/delivery/{board_key}?tenant_id=&source=`.
pub async fn withdraw_delivery(
    dojo_url: &str,
    token: &str,
    board_key: &str,
    tenant_id: uuid::Uuid,
    source: uuid::Uuid,
) -> Result<(), DeliveryError> {
    let r = crate::http::http_client()
        .delete(endpoint(dojo_url, &format!("delivery/{board_key}")))
        .query(&[("tenant_id", tenant_id.to_string()), ("source", source.to_string())])
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| {
            DeliveryError::Failed(format!("could not reach dōjō for the withdrawal: {e}"))
        })?;
    let status = r.status().as_u16();
    let text = r.text().await.map_err(|e| {
        DeliveryError::Failed(format!("dōjō's answer to the withdrawal could not be read: {e}"))
    })?;
    withdrawal_answer(status, &text)
}

/// `POST /v1/you/delivery` with a serialized, size-checked body.
pub async fn push_delivery(
    dojo_url: &str,
    token: &str,
    body: &[u8],
) -> Result<DeliveryOutcome, DeliveryError> {
    let r = crate::http::http_client()
        .post(endpoint(dojo_url, "delivery"))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_vec())
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| {
            DeliveryError::Failed(format!("could not reach dōjō for the board push: {e}"))
        })?;
    let status = r.status().as_u16();
    let text = r.text().await.map_err(|e| {
        DeliveryError::Failed(format!("dōjō's answer to the board push could not be read: {e}"))
    })?;
    delivery_answer(status, &text)
}

/// What the dōjō says the ruling now is, re-read rather than echoed.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ActivationOutcome {
    pub repo_key: String,
    pub metric: String,
    /// `true` = no stored row, which IS the default. See the dōjō side: enabling
    /// deletes rather than storing `true`, so that a metric catalogued later is
    /// on everywhere without anyone touching a row.
    pub enabled: bool,
    pub tenant: String,
}

/// The real transport: HTTP to a dōjō.
pub struct HttpUserPlane {
    pub dojo_url: String,
}

#[async_trait::async_trait]
impl UserPlane for HttpUserPlane {
    async fn register_repositories(
        &self,
        token: &str,
        repos: &[RepoInput<'_>],
    ) -> Result<RegisterResult, String> {
        register_repositories(&self.dojo_url, token, repos).await
    }
    async fn sync_plan(&self, token: &str) -> Result<SyncPlan, String> {
        sync_plan(&self.dojo_url, token).await
    }
    async fn my_memberships(&self, token: &str) -> Result<Vec<MyMembership>, String> {
        my_memberships(&self.dojo_url, token).await
    }
    async fn my_suggestions(
        &self,
        token: &str,
    ) -> Result<Vec<dojo_protocol::SuggestionGroup>, String> {
        my_suggestions(&self.dojo_url, token).await
    }
    async fn toggle_overrides(&self, token: &str, tenant_key: &str) -> Result<String, String> {
        let req = crate::http::http_client().get(toggle_overrides_url(&self.dojo_url, tenant_key));
        send(req, token, "toggle overrides").await
    }
    async fn targets_resolve_batch(
        &self,
        token: &str,
        tenant_key: &str,
        contexts: &[TargetContextInput],
    ) -> Result<Vec<ResolvedTarget>, String> {
        let body = serde_json::json!({ "contexts": contexts });
        let req = crate::http::http_client()
            .post(targets_resolve_url(&self.dojo_url, tenant_key))
            .json(&body);
        let text = send(req, token, "targets resolve").await?;
        let decoded: TargetsResolveResponse = decode("targets resolve", &text)?;
        Ok(decoded.targets)
    }
    async fn push_target_results(
        &self,
        token: &str,
        tenant_key: &str,
        rows: &[TargetResultPush],
    ) -> Result<TargetResultsPushOutcome, String> {
        let req = crate::http::http_client()
            .post(targets_results_url(&self.dojo_url, tenant_key))
            .json(&serde_json::json!({ "rows": rows }));
        decode("targets results push", &send(req, token, "targets results push").await?)
    }
    async fn preferences(&self, token: &str) -> Result<super::glyph_sync::GlyphPref, String> {
        let req = crate::http::http_client().get(endpoint(&self.dojo_url, "preferences"));
        decode("preferences", &send(req, token, "preferences").await?)
    }
    async fn put_glyphs(
        &self,
        token: &str,
        choice: &super::glyph_sync::GlyphPref,
    ) -> Result<super::glyph_sync::GlyphPref, String> {
        let req =
            crate::http::http_client().put(endpoint(&self.dojo_url, "preferences")).json(choice);
        decode("preferences", &send(req, token, "preferences").await?)
    }
    async fn set_metric_activation(
        &self,
        token: &str,
        repo_key: &str,
        metric: &str,
        enabled: bool,
    ) -> Result<ActivationOutcome, String> {
        set_metric_activation(&self.dojo_url, token, repo_key, metric, enabled).await
    }
    fn dojo_url(&self) -> &str {
        &self.dojo_url
    }
    async fn provision(
        &self,
        token: &str,
        provider_token: &str,
    ) -> Result<ProvisionOutcome, String> {
        provision(&self.dojo_url, token, provider_token).await
    }
    async fn push_metrics(
        &self,
        token: &str,
        metrics: &[MetricPush<'_>],
    ) -> Result<IngestResult, String> {
        push_metrics(&self.dojo_url, token, metrics).await
    }

    async fn push_delivery(
        &self,
        token: &str,
        body: &[u8],
    ) -> Result<DeliveryOutcome, DeliveryError> {
        push_delivery(&self.dojo_url, token, body).await
    }

    async fn withdraw_delivery(
        &self,
        token: &str,
        board_key: &str,
        tenant_id: uuid::Uuid,
        source: uuid::Uuid,
    ) -> Result<(), DeliveryError> {
        withdraw_delivery(&self.dojo_url, token, board_key, tenant_id, source).await
    }
    async fn graph_hashes(
        &self,
        token: &str,
        repo_key: &str,
        branch: &str,
    ) -> Result<GraphHashes, String> {
        graph_hashes(&self.dojo_url, token, repo_key, branch).await
    }
    async fn push_graph(
        &self,
        token: &str,
        push: &GraphPush<'_>,
    ) -> Result<GraphPushResult, String> {
        push_graph(&self.dojo_url, token, push).await
    }
}

/// One metric row on the wire.
///
/// Borrowed, not owned: a push batch is built from rows the store already holds,
/// and cloning a thousand of them to send them once is waste. `computed_on` is
/// the exception — a date has to be rendered to a string somewhere.
///
/// Field names are snake_case to match `MetricInput` in `metrics-ingest.ts`. A
/// camelCase key would simply be absent on arrival, and an absent `scope` files a
/// per-person row as repository-wide.
#[derive(Debug, serde::Serialize)]
pub struct MetricPush<'a> {
    pub repo_key: &'a str,
    pub metric: &'a str,
    pub scope: &'a str,
    pub grain: &'a str,
    pub computed_on: String,
    pub value: f64,
    pub commit_sha: Option<&'a str>,
    pub props: &'a serde_json::Value,
    pub source: &'a str,
}

/// A row the dōjō refused, and why.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct RejectedMetric {
    pub repo_key: String,
    pub metric: String,
    /// `not_permitted` | `unknown_repository` | `unknown_metric` |
    /// `unsupported_scope`. A String for the same reason `UnmappedRepo::reason`
    /// is: a reason from a newer dōjō must reach the log intact.
    pub reason: String,
}

/// One pushed row the dōjō confirms it stored (sync-hardening H2): the row's
/// identity as pushed, echoed back. Field for field with [`MetricPush`] minus
/// the payload — the daemon marks a row shared only on a full-key match.
/// `computed_on` stays a string (YYYY-MM-DD, as pushed) so a skewed echo
/// fails matching, never decoding.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct StoredMetricKey {
    pub repo_key: String,
    pub metric: String,
    pub scope: String,
    pub computed_on: String,
    pub grain: String,
    pub commit_sha: Option<String>,
}

/// What the dōjō did with a batch.
///
/// Partial acceptance is the designed outcome — one bad row must not block a
/// machine's whole history — so both halves matter: `accepted` is what may have
/// its `shared_at` marked, and a rejected row must stay unpushed rather than be
/// recorded as sent.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct IngestResult {
    #[serde(default)]
    pub accepted: u32,
    #[serde(default)]
    pub rejected: Vec<RejectedMetric>,
    /// Per-row stored confirmation (H2). `None` — field absent — is a dōjō that
    /// predates confirmation: the daemon falls back to the complement of
    /// `rejected`. `Some` (even empty) is a dōjō that confirms: only listed
    /// rows are marked. Phase A declares it; phase B reads it.
    #[serde(default)]
    pub stored: Option<Vec<StoredMetricKey>>,
}

/// `POST /v1/you/metrics` — push metric rows.
pub async fn push_metrics(
    dojo_url: &str,
    token: &str,
    metrics: &[MetricPush<'_>],
) -> Result<IngestResult, String> {
    let req = crate::http::http_client()
        .post(endpoint(dojo_url, "metrics"))
        .json(&serde_json::json!({ "metrics": metrics }));
    decode("metric push result", &send(req, token, "metric push").await?)
}

/// `GET /v1/you/graph` — the content hashes the dōjō holds for one branch of a
/// repository, which the daemon diffs against to push only what changed.
pub async fn graph_hashes(
    dojo_url: &str,
    token: &str,
    repo_key: &str,
    branch: &str,
) -> Result<GraphHashes, String> {
    let req = crate::http::http_client()
        .get(endpoint(dojo_url, "graph"))
        .query(&[("repo_key", repo_key), ("branch", branch)]);
    decode("graph hashes", &send(req, token, "graph hashes").await?)
}

/// `POST /v1/you/graph` — file one batch of a repository's graph slices.
pub async fn push_graph(
    dojo_url: &str,
    token: &str,
    push: &GraphPush<'_>,
) -> Result<GraphPushResult, String> {
    let req = crate::http::http_client().post(endpoint(dojo_url, "graph")).json(push);
    decode("graph push result", &send(req, token, "graph push").await?)
}

/// `GET /v1/you/sync/plan` — what this persona may sync right now.
///
/// Never cached. The answer changes when a seat is revoked or a subscription
/// lapses, and acting on a stale allow-list is the one failure this endpoint
/// exists to prevent.
pub async fn sync_plan(dojo_url: &str, token: &str) -> Result<SyncPlan, String> {
    let req = crate::http::http_client().get(endpoint(dojo_url, "sync/plan"));
    decode("sync plan", &send(req, token, "sync plan").await?)
}

/// `GET /v1/you/memberships` — the signed-in person's own active memberships.
pub async fn my_memberships(dojo_url: &str, token: &str) -> Result<Vec<MyMembership>, String> {
    let req = crate::http::http_client().get(endpoint(dojo_url, "memberships"));
    decode::<MyMemberships>("membership list", &send(req, token, "membership list").await?)
        .map(|m| m.memberships)
}

/// `GET /v1/you/suggestions` — the signed-in person's dōjō-detected
/// workspace suggestion groups (#19 2.3). An unreadable or absent
/// endpoint is an `Err`, never an empty list: "the dōjō cannot answer
/// yet" and "the dōjō suggests nothing" are different facts.
pub async fn my_suggestions(
    dojo_url: &str,
    token: &str,
) -> Result<Vec<dojo_protocol::SuggestionGroup>, String> {
    let req = crate::http::http_client().get(endpoint(dojo_url, "suggestions"));
    decode::<MySuggestions>("suggestions", &send(req, token, "suggestions").await?)
        .map(|m| m.groups)
}

/// `PATCH /v1/you/metrics/activation`.
///
/// The repo key goes in the BODY: `github.com/owner/name` contains slashes, so a
/// path segment needs encoding at every caller and decodes ambiguously — a key
/// that round-trips wrong addresses a different repository, or none.
pub async fn set_metric_activation(
    dojo_url: &str,
    token: &str,
    repo_key: &str,
    metric: &str,
    enabled: bool,
) -> Result<ActivationOutcome, String> {
    let req = crate::http::http_client().patch(endpoint(dojo_url, "metrics/activation")).json(
        &serde_json::json!({
            "repo_key": repo_key,
            "metric": metric,
            "enabled": enabled,
        }),
    );
    decode("metric activation", &send(req, token, "metric activation").await?)
}

/// How many repositories one provisioning pass actually asked the forge about.
///
/// `captured` is the only count that moved a verdict. The others are why a pass
/// can "succeed" and change nothing: `failed` is a forge read that threw,
/// `deferred` is the per-pass cap (40) leaving rows for next time, and
/// `unavailable` is a repository the token cannot see.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
pub struct VisibilityCounts {
    #[serde(default)]
    pub captured: u32,
    #[serde(default)]
    pub unavailable: u32,
    #[serde(default)]
    pub failed: u32,
    #[serde(default)]
    pub deferred: u32,
    #[serde(default)]
    pub unsupported: u32,
}

/// What one `POST /v1/you/provision` pass reports it did.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ProvisionOutcome {
    /// NOT defaulted. The dōjō documents this as never omitted, so an absent
    /// field is a shape we do not understand — and inventing either value would
    /// assert a verdict the dōjō never gave.
    pub synced: bool,
    /// `no_forge_token` | `forge_unreachable` | `forge_token_rejected` |
    /// `no_identity`. A String for the same reason `UnmappedRepo::reason` is: a
    /// reason from a newer dōjō must reach the log intact.
    #[serde(default)]
    pub reason: Option<String>,
    /// Present only when the forge was genuinely read.
    #[serde(default)]
    pub visibility: Option<VisibilityCounts>,
    /// The per-person forge mirror (#307 A2c): what it recorded, or why it could
    /// not. Absent from a dōjō that does not mirror — see [`mirror_verdict`].
    #[serde(default)]
    pub roles: Option<RoleMirror>,
}

/// What the dōjō's per-person forge mirror did in one provision pass.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct RoleMirror {
    #[serde(default)]
    pub tenants: Option<u32>,
    #[serde(default)]
    pub repositories: Option<u32>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Whether the pass mirrored the member's repository roles: `(dōjōs, repositories)`,
/// or the dōjō's own reason it could not. A pass that reports no mirror at all is
/// an error too — "nothing said" is never read as "done".
pub fn mirror_verdict(out: &ProvisionOutcome) -> Result<(u32, u32), String> {
    match &out.roles {
        Some(RoleMirror { error: Some(e), .. }) => Err(e.clone()),
        Some(RoleMirror { tenants: Some(t), repositories: Some(r), .. }) => Ok((*t, *r)),
        Some(_) => Err("the dōjō reported an incomplete role mirror".to_string()),
        None => Err("the dōjō did not report a role mirror".to_string()),
    }
}

/// Read the provisioning result, and treat "I could not do it" as a failure.
///
/// Split from the I/O so the verdict is testable without a dōjō — this is the
/// whole point of the function, and it was previously unreachable by any test
/// because the body never left the HTTP call.
///
/// The dōjō answers **HTTP 200** when it could not read the forge, carrying
/// `{synced:false, reason:…}`. `send` only tests `status.is_success()`, so
/// without this the caller could not tell a real capture from a total no-op.
fn provision_verdict(text: &str) -> Result<ProvisionOutcome, String> {
    let out: ProvisionOutcome = decode("provisioning result", text)?;
    if !out.synced {
        return Err(format!(
            "the dōjō did not provision from the forge token: {}",
            out.reason.as_deref().unwrap_or("no reason given")
        ));
    }
    Ok(out)
}

/// Ask the dōjō to re-read forge visibility, by handing it the forge token.
///
/// `POST /v1/you/provision` is the endpoint that runs `refreshForgeVisibility`,
/// and it already accepts `provider_token` in the body precisely because the
/// daemon's copy outlives the web session's (§IV.8). So this needs no new
/// endpoint — only a caller.
///
/// The tenant list in the response is genuinely not interesting here: whether
/// the VERDICT changed is the sync plan's answer, not this one. But `synced` and
/// `reason` are the dōjō's report on THIS call, and discarding them is what let
/// a dead forge token read as a successful refresh — so they are returned.
pub async fn provision(
    dojo_url: &str,
    token: &str,
    provider_token: &str,
) -> Result<ProvisionOutcome, String> {
    let req = crate::http::http_client()
        .post(endpoint(dojo_url, "provision"))
        .json(&serde_json::json!({ "provider_token": provider_token }));
    provision_verdict(&send(req, token, "provision").await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tenant's toggle overrides are the host's (#549), mounted beside the
    /// tenant's other routes — not under an add-on's prefix.
    #[test]
    fn toggle_overrides_live_at_the_tenant_root() {
        assert_eq!(
            toggle_overrides_url("https://dojo.example", "github/acme"),
            "https://dojo.example/v1/t/github/acme/toggles/overrides"
        );
    }

    #[test]
    fn a_board_push_answer_is_a_refusal_a_failure_or_an_outcome() {
        assert_eq!(
            delivery_answer(200, r#"{"facts":"accepted"}"#),
            Ok(DeliveryOutcome { facts: "accepted".into() })
        );
        assert_eq!(
            delivery_answer(200, r#"{"facts":"stale"}"#),
            Ok(DeliveryOutcome { facts: "stale".into() })
        );
        assert_eq!(
            delivery_answer(409, r#"{"error":"workspace_ambiguous"}"#),
            Err(DeliveryError::Refused {
                status: 409,
                body: r#"{"error":"workspace_ambiguous"}"#.into()
            })
        );
        assert!(matches!(
            delivery_answer(403, "no"),
            Err(DeliveryError::Refused { status: 403, .. })
        ));
        assert!(
            matches!(delivery_answer(500, "boom"), Err(DeliveryError::Failed(_))),
            "a 5xx is tried again"
        );
        assert!(matches!(
            delivery_answer(200, r#"{"facts":"maybe"}"#),
            Err(DeliveryError::Failed(_))
        ));
        assert!(matches!(delivery_answer(200, "not json"), Err(DeliveryError::Failed(_))));
    }

    fn input(key: &str) -> RepoInput<'_> {
        RepoInput {
            repo_key: key,
            remote_url: None,
            name: key,
            workspace: None,
            tracked_branches: vec![],
        }
    }

    /// The dōjō runs on Cloudflare Workers, which cap the outbound calls one
    /// request may make; registration costs one or two per repository, so 157
    /// at once failed in production with "Too many subrequests" (2026-11-03) —
    /// while the local dev dōjō, on Node, has no cap. The offer goes in batches.
    #[tokio::test]
    async fn registration_goes_in_batches_and_answers_as_one() {
        let keys: Vec<String> = (0..37).map(|i| format!("github.com/o/r{i}")).collect();
        let repos: Vec<RepoInput> = keys.iter().map(|k| input(k)).collect();
        let mut sizes = Vec::new();
        let out = register_in_batches(&repos, 15, |batch| {
            sizes.push(batch.len());
            let mapped = batch.iter().filter(|r| r.repo_key.ends_with('0')).map(|r| r.repo_key.to_string());
            let unmapped = batch.iter().filter(|r| !r.repo_key.ends_with('0')).map(|r| r.repo_key.to_string());
            let result = RegisterResult {
                mapped: mapped.map(|k| serde_json::from_value(serde_json::json!({ "repo_key": k, "tenant": "organization/o", "tenant_id": "00000000-0000-0000-0000-000000000001", "repo_id": "00000000-0000-0000-0000-000000000002" })).unwrap()).collect(),
                unmapped: unmapped.map(|k| UnmappedRepo { repo_key: k, reason: "no_connection".into() }).collect(),
            };
            async move { Ok(result) }
        })
        .await
        .unwrap();
        assert_eq!(sizes, vec![15, 15, 7]);
        assert_eq!(out.mapped.len() + out.unmapped.len(), 37, "every repository answered once");
        assert_eq!(
            out.mapped.iter().map(|m| m.repo_key.as_str()).collect::<Vec<_>>(),
            ["github.com/o/r0", "github.com/o/r10", "github.com/o/r20", "github.com/o/r30"]
        );
    }

    /// A batch that fails fails the registration: half an answer read as the
    /// whole would record verdicts for half the repositories as if final.
    #[tokio::test]
    async fn a_failed_batch_fails_the_registration() {
        let keys: Vec<String> = (0..20).map(|i| format!("github.com/o/r{i}")).collect();
        let repos: Vec<RepoInput> = keys.iter().map(|k| input(k)).collect();
        let mut calls = 0;
        let out = register_in_batches(&repos, 15, |_| {
            calls += 1;
            let n = calls;
            async move {
                if n == 2 {
                    Err("dōjō returned 500 for the registration".to_string())
                } else {
                    Ok(RegisterResult { mapped: vec![], unmapped: vec![] })
                }
            }
        })
        .await;
        assert_eq!(out.unwrap_err(), "dōjō returned 500 for the registration");
    }

    #[test]
    fn an_ingest_result_decodes_and_names_what_was_refused() {
        // Partial acceptance is the designed outcome: one bad row must not block
        // a machine's whole history. So the daemon has to read BOTH halves —
        // `accepted` drives the shared_at watermark, and a rejected row must stay
        // unpushed rather than be marked sent.
        let body = serde_json::json!({
            "accepted": 2,
            "rejected": [{ "repo_key": "github.com/acme/api",
                           "metric": "commits_per_day",
                           "reason": "unsupported_scope" }]
        });
        let out: IngestResult = serde_json::from_value(body).expect("decodes");
        assert_eq!(out.accepted, 2);
        assert_eq!(out.rejected[0].reason, "unsupported_scope");
    }

    #[test]
    fn a_metric_serializes_to_the_field_names_the_dojo_reads() {
        // snake_case on the wire, matching `MetricInput` in metrics-ingest.ts. A
        // camelCase key would be silently absent — and an absent `scope` files a
        // per-person row as repository-wide.
        let m = MetricPush {
            repo_key: "github.com/acme/api",
            metric: "commits_per_day",
            scope: "repo",
            grain: "daily",
            computed_on: "2026-08-27".to_string(),
            value: 12.0,
            commit_sha: None,
            props: &serde_json::json!({}),
            source: "measured",
        };
        let v = serde_json::to_value(&m).unwrap();
        for k in ["repo_key", "metric", "scope", "grain", "computed_on", "value", "source"] {
            assert!(v.get(k).is_some(), "the dōjō reads `{k}` — it must be on the wire");
        }
        assert!(
            v.get("commit_sha").is_some(),
            "an absent sha travels as null, not as a missing key"
        );
    }

    #[test]
    fn the_endpoints_are_user_scoped_not_tenant_scoped() {
        // §VIII.1 F9 corrected these from `/v1/t/{tenant}/…`. A repo that maps to
        // NO tenant has no tenant to be addressed under, so a tenant-scoped plan
        // could not report `unmapped` at all.
        assert_eq!(
            endpoint("https://dojo.test", "repositories"),
            "https://dojo.test/v1/you/repositories"
        );
        assert_eq!(
            endpoint("https://dojo.test", "sync/plan"),
            "https://dojo.test/v1/you/sync/plan"
        );
    }

    /// The literal body `GET /v1/you/memberships` returns (#236 step 4c).
    #[test]
    fn my_memberships_decode_from_the_literal_body() {
        let body = serde_json::json!({
            "memberships": [{
                "id": "1f0c0e3a-0000-4000-8000-000000000001",
                "tenant_key": "organization/acme",
                "role": "contributor",
                "kind": "employer",
                "org_slugs": ["acme"],
                "authenticated_via": "github_oauth",
                "attribution_default": "named"
            }]
        });
        let got: MyMemberships = serde_json::from_value(body).expect("the list decodes");
        assert_eq!(
            got.memberships,
            vec![MyMembership {
                id: uuid::Uuid::parse_str("1f0c0e3a-0000-4000-8000-000000000001").unwrap(),
                tenant_key: "organization/acme".into(),
                role: "contributor".into(),
                kind: "employer".into(),
                org_slugs: vec!["acme".into()],
                authenticated_via: "github_oauth".into(),
                attribution_default: "named".into(),
            }]
        );
        assert_eq!(
            endpoint("https://dojo.test", "memberships"),
            "https://dojo.test/v1/you/memberships"
        );
    }

    #[test]
    fn an_unreadable_body_names_what_arrived() {
        // Unattended: nobody is watching to re-run it with more logging.
        let e = decode::<SyncPlan>("sync plan", "<html>502 Bad Gateway</html>").unwrap_err();
        assert!(e.contains("502 Bad Gateway"), "the body must be in the error, got {e}");
    }

    /// The literal body `GET /v1/you/sync/plan` returns.
    #[test]
    fn a_plan_decodes_with_the_tenant_uuid_the_daemon_has_to_store() {
        let body = serde_json::json!({
            "allowed": [{
                "repo_key": "github.com/acme/api",
                "tenant": "organization/acme",
                "tenant_id": "1f0c0e3a-0000-4000-8000-000000000001",
                "repo_id": "9a0c0e3a-0000-4000-8000-000000000002"
            }],
            "denied": []
        });
        let plan: SyncPlan = serde_json::from_value(body).expect("the plan decodes");
        assert_eq!(plan.allowed[0].repo_key, "github.com/acme/api");
        assert_eq!(plan.allowed[0].tenant_id, "1f0c0e3a-0000-4000-8000-000000000001");
        assert!(plan.denied.is_empty());
    }

    /// #225: each allowed repository names its tracked graph branches.
    #[test]
    fn a_plan_carries_the_tracked_graph_branches_and_none_means_none() {
        let body = serde_json::json!({
            "allowed": [{
                "repo_key": "github.com/acme/api", "tenant": "organization/acme",
                "tenant_id": "t", "repo_id": "r",
                "graph_branches": [{ "branch": "main", "is_default": true },
                                   { "branch": "production", "is_default": false }]
            }, {
                "repo_key": "github.com/acme/old", "tenant": "organization/acme",
                "tenant_id": "t", "repo_id": "r2"
            }],
            "denied": []
        });
        let plan: SyncPlan = serde_json::from_value(body).expect("the plan decodes");
        let names: Vec<&str> =
            plan.allowed[0].graph_branches.iter().map(|b| b.branch.as_str()).collect();
        assert_eq!(names, ["main", "production"]);
        assert!(plan.allowed[0].graph_branches[0].is_default);
        // A dōjō that predates the field tracks nothing for this daemon — the graph
        // does not sync. Never a guessed `main`.
        assert!(plan.allowed[1].graph_branches.is_empty());
    }

    #[test]
    fn graph_hashes_and_a_push_result_decode_as_the_routes_answer() {
        let h: GraphHashes =
            serde_json::from_value(serde_json::json!({ "files": { "src/a.ts": "ha" } })).unwrap();
        assert_eq!(h.files.get("src/a.ts").map(String::as_str), Some("ha"));
        let r: GraphPushResult = serde_json::from_value(
            serde_json::json!({ "files": 2, "refused_older": 1, "pruned": 0 }),
        )
        .unwrap();
        assert_eq!((r.files, r.refused_older, r.pruned), (2, 1, 0));
    }

    #[test]
    fn a_push_without_a_manifest_says_so_and_never_prunes() {
        let commit = GraphCommit {
            branch: "main".into(),
            sha: "c1".into(),
            committed_at: "2026-10-01T10:00:00Z".into(),
        };
        let push = GraphPush {
            repo_key: "github.com/acme/api",
            commit: &commit,
            slices: &[],
            manifest: None,
        };
        let v = serde_json::to_value(&push).unwrap();
        assert_eq!(v["manifest"], serde_json::Value::Null);
        assert_eq!(v["commit"]["branch"], "main");
    }

    #[test]
    fn a_non_empty_denied_list_decodes_rather_than_crashing_the_cycle() {
        // D6: phase 1 never populates this, so nothing would notice it being
        // wrong until the entitlement gate ships — and then it would fail on the
        // one release where the daemon is oldest.
        let body = serde_json::json!({
            "allowed": [],
            "denied": [{ "repo_key": "github.com/acme/api",
                         "tenant": "organization/acme",
                         "reason": "no_seat" }]
        });
        let plan: SyncPlan = serde_json::from_value(body).expect("a populated denied[] decodes");
        assert_eq!(plan.denied[0].reason, "no_seat");
    }

    #[test]
    fn an_absent_array_is_empty_rather_than_a_decode_failure() {
        // A dōjō that omits an empty array must not take the cycle down. This is
        // honest-empty: the field genuinely carries nothing.
        let plan: SyncPlan = serde_json::from_value(serde_json::json!({})).expect("decodes");
        assert!(plan.allowed.is_empty() && plan.denied.is_empty());
    }

    #[test]
    fn every_unmapped_reason_the_dojo_defines_survives_the_trip() {
        // Four reasons, four different problems — `unknown_host` is a self-hosted
        // forge, `not_a_member` is an authorization refusal. Collapsing them
        // would make the log useless exactly when someone is debugging why their
        // repository never appeared.
        let body = serde_json::json!({
            "mapped": [],
            "unmapped": [
                { "repo_key": "git.internal/x/y", "reason": "unknown_host" },
                { "repo_key": "github.com/never/seen", "reason": "no_connection" },
                { "repo_key": "github.com/acme/api", "reason": "ambiguous" },
                { "repo_key": "github.com/secret/x", "reason": "not_a_member" }
            ]
        });
        let out: RegisterResult = serde_json::from_value(body).expect("decodes");
        let reasons: Vec<&str> = out.unmapped.iter().map(|u| u.reason.as_str()).collect();
        assert_eq!(reasons, ["unknown_host", "no_connection", "ambiguous", "not_a_member"]);
    }

    #[test]
    fn a_provision_that_did_not_sync_is_a_failure_not_a_success() {
        // THE defect this decode exists for. `POST /v1/you/provision` answers
        // HTTP 200 carrying `{synced:false, reason:'forge_unreachable'}` — the
        // dōjō reporting that it could not read the forge. The old client tested
        // only `status.is_success()` and threw the body away, so the daemon's
        // self-heal took its SUCCESS branch and logged "refreshed forge
        // visibility and re-read the plan" on a pass that refreshed nothing.
        //
        // Live consequence: a dead GitHub token produced an unbounded 60s loop —
        // forge_visibility_unknown → provision → 200 → identical plan → same
        // denial — announcing success every time.
        let body = serde_json::json!({
            "synced": false, "reason": "forge_unreachable",
            "personal": null, "tenants": []
        });
        let e = provision_verdict(&body.to_string()).unwrap_err();
        assert!(e.contains("forge_unreachable"), "the dōjō's own reason must survive, got {e}");
    }

    #[test]
    fn a_provision_with_no_forge_token_is_also_a_failure() {
        // The daemon calls this ONLY when it holds a forge token, so being told
        // the token was unusable is a real failure here even though the same
        // reason is ordinary for the browser caller.
        let body = serde_json::json!({ "synced": false, "reason": "no_forge_token",
                                       "personal": null, "tenants": [] });
        assert!(provision_verdict(&body.to_string()).unwrap_err().contains("no_forge_token"));
    }

    #[test]
    fn a_successful_provision_carries_what_the_forge_answered_for() {
        // `visibility` is present only when the forge was genuinely read. The
        // counts are what tells an operator that a pass "succeeded" while
        // capturing nothing — `failed` and `deferred` are the starvation signal.
        let body = serde_json::json!({
            "synced": true, "personal": null, "tenants": [],
            "visibility": { "captured": 3, "unavailable": 1, "failed": 2,
                            "deferred": 40, "unsupported": 0 }
        });
        let out = provision_verdict(&body.to_string()).expect("a synced pass is Ok");
        let v = out.visibility.expect("counts present when the forge was read");
        assert_eq!((v.captured, v.failed, v.deferred), (3, 2, 40));
    }

    // #307 A2c/A2d: the provision pass also mirrors the member's repository roles;
    // its result is the dōjō's report, decoded as given.
    #[test]
    fn the_role_mirror_result_is_read_from_the_pass() {
        let body = serde_json::json!({ "synced": true, "tenants": [],
            "roles": { "tenants": 4, "repositories": 200 } });
        let out = provision_verdict(&body.to_string()).expect("ok");
        assert_eq!(mirror_verdict(&out), Ok((4, 200)));
    }

    #[test]
    fn a_failed_or_unreported_mirror_is_an_error_not_a_success() {
        let failed = serde_json::json!({ "synced": true, "tenants": [],
            "roles": { "error": "GitHub read failed (502)" } });
        let out = provision_verdict(&failed.to_string()).expect("the pass itself is ok");
        assert_eq!(mirror_verdict(&out), Err("GitHub read failed (502)".to_string()));

        // An older dōjō that does not mirror reports nothing — never read as done.
        let silent = serde_json::json!({ "synced": true, "tenants": [] });
        let out = provision_verdict(&silent.to_string()).expect("ok");
        assert!(mirror_verdict(&out).unwrap_err().contains("did not report"));
    }

    #[test]
    fn a_body_without_synced_fails_loudly_rather_than_being_assumed_good() {
        // `synced` is documented as never omitted. If that ever stops holding,
        // the daemon must say so with the body in hand — defaulting it either way
        // invents a verdict the dōjō did not give.
        let e = provision_verdict(&serde_json::json!({ "tenants": [] }).to_string()).unwrap_err();
        assert!(e.contains("provisioning result"), "names what failed to decode, got {e}");
    }

    #[test]
    fn an_unrecognised_reason_reaches_the_log_intact() {
        // From a newer dōjō. Mapping it to a known variant or a default would
        // report a cause that is not the real one.
        let body = serde_json::json!({
            "mapped": [],
            "unmapped": [{ "repo_key": "github.com/acme/api", "reason": "quota_exceeded" }]
        });
        let out: RegisterResult = serde_json::from_value(body).expect("decodes");
        assert_eq!(out.unmapped[0].reason, "quota_exceeded");
    }
}

#[cfg(test)]
mod activation_union {
    use super::*;

    fn repo(key: &str, tenant: &str, disabled: &[&str]) -> MappedRepo {
        MappedRepo {
            workspace_error: None,
            repo_key: key.into(),
            tenant: tenant.into(),
            tenant_id: format!("t-{tenant}"),
            repo_id: format!("r-{key}"),
            disabled_metrics: disabled.iter().map(|s| (*s).to_string()).collect(),
            graph_branches: vec![],
        }
    }
    fn plan(allowed: Vec<MappedRepo>) -> SyncPlan {
        SyncPlan { allowed, denied: vec![] }
    }

    #[test]
    fn one_tenant_disabling_does_not_stop_another_from_getting_it() {
        // Dev's rule, verbatim: "for a user who has two tenants and one
        // disables ftr, other does not then computation needs to be done for the
        // one that has not disabled."
        let p = plan(vec![
            repo("github.com/a/b", "acme", &["ftr"]),
            repo("github.com/a/b", "personal", &[]),
        ]);
        assert!(
            !disabled_everywhere(&p).contains_key("github.com/a/b"),
            "one tenant still wants ftr, so nothing is skippable"
        );
    }

    #[test]
    fn a_metric_every_tenant_turned_off_is_skippable() {
        let p = plan(vec![
            repo("github.com/a/b", "acme", &["ftr", "churn_rate"]),
            repo("github.com/a/b", "personal", &["ftr"]),
        ]);
        // Only `ftr` is off for BOTH. `churn_rate` still has a consumer.
        assert_eq!(disabled_everywhere(&p).get("github.com/a/b"), Some(&vec!["ftr".to_string()]));
    }

    #[test]
    fn deactivation_is_per_repository_not_per_tenant() {
        // A tenant may want churn on the service it operates and not on a
        // vendored mirror. Nothing about repo b may leak onto repo c.
        let p = plan(vec![
            repo("github.com/a/b", "acme", &["ftr"]),
            repo("github.com/a/c", "acme", &[]),
        ]);
        let out = disabled_everywhere(&p);
        assert_eq!(out.get("github.com/a/b"), Some(&vec!["ftr".to_string()]));
        assert!(!out.contains_key("github.com/a/c"), "repo c was never touched");
    }

    #[test]
    fn a_repository_nobody_disabled_anything_for_is_absent_not_empty() {
        // The common case, and it must cost nothing: an absent entry means
        // "compute everything", so the map stays empty on a normal install.
        let p = plan(vec![repo("github.com/a/b", "acme", &[])]);
        assert!(disabled_everywhere(&p).is_empty());
    }

    #[test]
    fn an_older_dojo_that_sends_no_field_disables_nothing() {
        // `#[serde(default)]`. Guessing DISABLED from a missing field would stop
        // computing metrics nobody asked to stop — the unsafe direction.
        let json = r#"{"allowed":[{"repo_key":"github.com/a/b","tenant":"personal/x",
                       "tenant_id":"t1","repo_id":"r1"}],"denied":[]}"#;
        let p: SyncPlan = serde_json::from_str(json).expect("an older plan still parses");
        assert!(p.allowed[0].disabled_metrics.is_empty());
        assert!(disabled_everywhere(&p).is_empty());
    }

    #[test]
    fn the_result_is_sorted_so_logs_and_assertions_are_stable() {
        let p = plan(vec![repo("github.com/a/b", "acme", &["zeta", "alpha"])]);
        assert_eq!(
            disabled_everywhere(&p).get("github.com/a/b"),
            Some(&vec!["alpha".to_string(), "zeta".to_string()])
        );
    }
}

#[cfg(test)]
mod activation_decode {
    use super::*;

    /// The dōjō's answer is re-read, not echoed, so the daemon has to decode it.
    /// Written AFTER the code (the interjection came mid-flight) — recorded rather
    /// than pretended otherwise.
    #[test]
    fn an_activation_outcome_decodes_from_the_dojo_shape() {
        let json = r#"{"repo_key":"github.com/acme/api","metric":"ftr",
                       "enabled":false,"tenant":"organization/acme"}"#;
        let out: ActivationOutcome = serde_json::from_str(json).expect("decodes");
        assert_eq!(out.repo_key, "github.com/acme/api");
        assert_eq!(out.metric, "ftr");
        assert!(!out.enabled, "false means a stored deactivation");
        assert_eq!(out.tenant, "organization/acme");
    }

    #[test]
    fn enabled_true_is_the_default_state_not_a_stored_row() {
        // The dōjō deletes on enable, so `true` coming back means "no row" —
        // which is what absence means. Pinned here because a future reader may
        // reasonably assume `true` implies a row with enabled=true.
        let json = r#"{"repo_key":"r","metric":"m","enabled":true,"tenant":"t"}"#;
        let out: ActivationOutcome = serde_json::from_str(json).expect("decodes");
        assert!(out.enabled);
    }
}

#[cfg(test)]
mod repo_input_workspace_tests {
    use super::*;

    // #299, D12: a repository's workspace travels with its registration, and
    // only when there is one — never as `null`, which the dōjō reads as present.
    #[test]
    fn a_workspace_is_sent_when_known_and_omitted_when_not() {
        let with = RepoInput {
            repo_key: "github.com/a/b",
            remote_url: None,
            name: "b",
            workspace: Some(RepoWorkspaceInput { slug: "sensei", name: "sensei" }),
            tracked_branches: vec!["main".into(), "develop".into()],
        };
        let v = serde_json::to_value(&with).unwrap();
        assert_eq!(v["workspace"], serde_json::json!({ "slug": "sensei", "name": "sensei" }));
        assert!(v.get("project").is_none(), "the old key is gone from the wire");
        assert_eq!(v["tracked_branches"], serde_json::json!(["main", "develop"]));
        let without = RepoInput {
            repo_key: "github.com/a/b",
            remote_url: None,
            name: "b",
            workspace: None,
            tracked_branches: vec![],
        };
        let without_v = serde_json::to_value(&without).unwrap();
        assert!(without_v.get("workspace").is_none());
        assert!(without_v.get("tracked_branches").is_none(), "empty tracked set is omitted");
    }

    #[test]
    fn a_filing_failure_on_a_mapped_repository_is_read() {
        let r: RegisterResult = serde_json::from_str(
            r#"{"mapped":[{"repo_key":"github.com/a/b","tenant":"organization/a","tenant_id":"t","repo_id":"r",
                "workspace_error":"not a member"}],"unmapped":[]}"#,
        )
        .unwrap();
        assert_eq!(r.mapped[0].workspace_error.as_deref(), Some("not a member"));
    }

    #[test]
    fn a_withdrawal_is_done_when_removed_or_already_gone() {
        assert_eq!(withdrawal_answer(204, ""), Ok(()));
        assert_eq!(withdrawal_answer(404, r#"{"withdrawn": false}"#), Ok(()));
        // A 404 that is not the route's own answer proves nothing.
        assert!(matches!(withdrawal_answer(404, "Not Found"), Err(DeliveryError::Failed(_))));
        assert!(matches!(
            withdrawal_answer(404, r#"{"error": "x"}"#),
            Err(DeliveryError::Failed(_))
        ));
        assert!(matches!(
            withdrawal_answer(400, "bad"),
            Err(DeliveryError::Refused { status: 400, .. })
        ));
        assert!(
            matches!(withdrawal_answer(200, "{}"), Err(DeliveryError::Failed(_))),
            "only 204 says removed"
        );
        assert!(matches!(withdrawal_answer(503, ""), Err(DeliveryError::Failed(_))));
    }
}
