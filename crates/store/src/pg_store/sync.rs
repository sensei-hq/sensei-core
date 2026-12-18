//! Sync bookkeeping — what has been shared with dōjō, and what still needs to be.
//!
//! The transport is `dojo_client/user_plane.rs` (`push_metrics`) driven by
//! `tasks/dojo_sync.rs::push_allowed`; this module is the state it reads and
//! writes. Keeping them separate means the decision logic — *should this row
//! be pushed, may this one be skipped* — is testable now, without a Supabase
//! session or a network.

use super::PgStore;

/// One thing's sync position, as the caller supplies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncMark<'a> {
    /// `repository`, `repository_metric`, … — see `sensei.sync_entity`.
    pub entity: &'a str,
    /// The DURABLE cross-install key: `repo_key`, a metric key. Never a local
    /// uuid — those differ per machine, so the other side could not match it.
    pub key: &'a str,
    /// `push` or `pull`.
    pub direction: &'a str,
    /// The identity syncing it — its Keychain session slot.
    pub persona: &'a str,
}

/// One `sensei.sync_state` row — the shape [`PgStore::sync_state_rows`] returns.
///
/// Both timestamps travel, and they answer different questions: `synced_at` is
/// when the two sides last AGREED, `attempted_at` is when it was last TRIED.
/// Together they separate "failing repeatedly" from "nobody has run it", which a
/// single timestamp cannot.
///
/// `last_error` is `None` on a `synced` row because the writer clears it — a
/// stale message beside a success reads as "it failed". On a `skipped` row it
/// carries the REASON, which is not a fault: `skipped` is deliberate (a private
/// repository), and conflating the two would either cry wolf about every private
/// repo or stay silent about real failures.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SyncStateRow {
    pub entity: String,
    pub entity_key: String,
    pub direction: String,
    pub state: String,
    pub last_error: Option<String>,
    pub attempted_at: Option<chrono::DateTime<chrono::Utc>>,
    pub synced_at: Option<chrono::DateTime<chrono::Utc>>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// The identity (session slot) whose sync last wrote it; `None` on a row
    /// written before identities were recorded.
    pub persona: Option<String>,
    /// What the reader can do about a `skipped` row, resolved from
    /// `sensei.reason_codes` (domain `repository_sharing`); `None` when the
    /// reason names no code. The screen renders this, never its own copy.
    pub remedy: Option<String>,
}

/// One repository's verdict from a single plan pass: what the dōjō answered
/// about it, as one `sync_state` row under `repository`.
pub struct RepositoryVerdict<'a> {
    /// The durable cross-install key — never a local uuid.
    pub repo_key: &'a str,
    pub state: RepositoryVerdictState,
    /// The row's `last_error`: the namespaced reason on `skipped`
    /// (`unmapped:no_connection`), the filing error on `partial`, `None` on
    /// `synced` so no stale message sits beside a success.
    pub detail: Option<String>,
}

/// The only states a repository verdict takes. Never `error`: a refusal is a
/// deliberate outcome, and recording one as an error would cry wolf about
/// every private repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepositoryVerdictState {
    Synced,
    Skipped,
    Partial,
}

impl RepositoryVerdictState {
    fn as_str(self) -> &'static str {
        match self {
            RepositoryVerdictState::Synced => "synced",
            RepositoryVerdictState::Skipped => "skipped",
            RepositoryVerdictState::Partial => "partial",
        }
    }
}

/// The push query's column tuple. Named for the same reason `ScheduleRow` and
/// `TaskExecutionRow` are: ten positional columns inline is a type nobody can
/// read, and clippy is right to say so.
type PushableRow = (
    uuid::Uuid,
    String,
    String,
    String,
    String,
    chrono::NaiveDate,
    f64,
    Option<String>,
    serde_json::Value,
    String,
    Option<chrono::DateTime<chrono::Utc>>,
);

/// The user-scoped rows a push could consider: this machine's, unsent or changed
/// since, on a repository the plan allows (`$2`). `$1` and `$3` are bound by
/// [`PROVABLY_THEIRS`].
const USER_ROWS_IN_PLAY: &str = "rm.computed_by = 'local' AND rm.scope = 'user' \
     AND r.repo_key = ANY($2) AND (rm.shared_at IS NULL OR rm.modified_at > rm.shared_at)";

/// A user-scoped row provably the persona's (`$1`): no identity on a repository
/// only this persona elected (`$3`), or an author address the persona claimed.
const PROVABLY_THEIRS: &str = "(rm.identity IS NULL AND r.repo_key = ANY($3)) \
     OR lower(rm.identity) IN (SELECT lower(e.email) FROM sensei.persona_emails e \
                               WHERE e.persona_id = $1 AND e.source = 'claimed' \
                                 AND e.removed_at IS NULL)";

/// A row whose backoff has elapsed (or was never backed off): the only rows a
/// push window offers. A waiting row holds no share of the limit — it waits
/// its turn, then is re-offered.
const BACKOFF_ELAPSED: &str = "(rm.next_attempt_at IS NULL OR rm.next_attempt_at <= now())";

/// The push read's columns and joins, shared by the repo and user queries so
/// the carried shape — including the commits join behind `props.authored_at`
/// — cannot drift between the two paths. The join is the commits primary key,
/// so a row is never duplicated; a sha with no row yields NULL, never an
/// invented time.
const PUSHABLE_ROWS_FROM: &str = "SELECT rm.id, r.repo_key, m.key, rm.scope::text, rm.grain::text, rm.computed_on \
      , rm.value::float8, rm.commit_sha, rm.props, rm.source::text, c.authored_at \
   FROM sensei.repository_metrics rm \
   JOIN sensei.repositories r ON r.id = rm.repository_id \
   JOIN sensei.metrics m      ON m.id = rm.metric_id \
   LEFT JOIN sensei.commits c ON c.repository_id = rm.repository_id AND c.sha = rm.commit_sha";

/// A selected row as the push carries it. A per-commit row carries its commit's
/// own time as `props.authored_at` (F4: the instant the dōjō's
/// latest-per-person order reads); an unknown sha is sent without the key,
/// never with an invented time.
fn pushable(row: PushableRow) -> PushableMetric {
    let (
        id,
        repo_key,
        metric,
        scope,
        grain,
        computed_on,
        value,
        commit_sha,
        mut props,
        source,
        authored_at,
    ) = row;
    // The join yields a time only for a row whose sha resolves in
    // sensei.commits, so `authored_at` present already implies per-commit.
    if let Some(at) = authored_at
        && let Some(obj) = props.as_object_mut()
    {
        obj.insert("authored_at".to_string(), serde_json::Value::String(at.to_rfc3339()));
    }
    PushableMetric {
        id,
        repo_key,
        metric,
        scope,
        grain,
        computed_on,
        value,
        commit_sha,
        props,
        source,
    }
}

/// One pushed row's identity, as the dōjō echoes it in
/// [`StoredMetricKey`](crate::dojo_client::user_plane::StoredMetricKey):
/// the streak is per ROW, because one (repo, metric) pair holds rows at
/// different dates — one confirmed and one unconfirmed is then neither clean
/// nor short for the pair.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ShortfallKey {
    pub repo_key: String,
    pub metric: String,
    pub scope: String,
    pub computed_on: chrono::NaiveDate,
    pub grain: String,
    pub commit_sha: Option<String>,
}

/// Consecutive stored-confirmation shortfalls per row: H2's quiet-then-loud
/// rule. In-memory on purpose: a restart resets to N quiet retries, which
/// bounds silence to N cycles per process lifetime without schema churn (D89
/// may persist it). Owned by [`PgStore`] so it outlives cycles; fresh per
/// test store so tests never share counts. Phase A declares it with its
/// counting rules; phase B records into it from `push_allowed`.
#[derive(Debug, Default)]
pub struct ShortfallTracker {
    strikes: std::collections::HashMap<ShortfallKey, u32>,
}

impl ShortfallTracker {
    /// Shortfalls before a row goes loud.
    pub const LOUD_AFTER: u32 = 3;

    /// One cycle pushed a row with a shortfall. Returns the new consecutive
    /// count for that row's identity.
    pub fn record_shortfall(&mut self, key: &ShortfallKey) -> u32 {
        let n = self.strikes.entry(key.clone()).or_insert(0);
        *n += 1;
        *n
    }

    /// A cycle pushed a row with no shortfall: its streak ends. Keys with
    /// nothing pushed keep their count (nothing was tried, nothing was
    /// learned).
    pub fn record_clean(&mut self, key: &ShortfallKey) {
        self.strikes.remove(key);
    }
}

impl PgStore {
    /// Record which dōjō tenant a repository is enrolled with (D2).
    ///
    /// Matched on `repo_key`, the durable cross-install identity — never a local
    /// uuid, which differs per machine and is meaningless to the dōjō.
    ///
    /// Returns the number of rows written, so a caller can tell "stored" from
    /// "that repo_key is not in this database" instead of assuming success. A
    /// mapping for a repository we do not have is not an error, but it is also
    /// not a write, and reporting it as one would hide a real mismatch.
    pub async fn set_repository_tenant(
        &self,
        repo_key: &str,
        tenant_id: uuid::Uuid,
    ) -> Result<u64, String> {
        let r = sqlx_core::query::query(
            "UPDATE sensei.repositories SET tenant_id = $2, modified_at = now() \
              WHERE repo_key = $1 AND tenant_id IS DISTINCT FROM $2",
        )
        .bind(repo_key)
        .bind(tenant_id)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("set_repository_tenant({repo_key}): {e}"))?;
        Ok(r.rows_affected())
    }

    /// Record that a sync attempt succeeded.
    ///
    /// Clears `last_error` on success — a stale error beside a `synced` state
    /// reads as "it failed" to anyone scanning the table.
    pub async fn mark_synced(&self, m: &SyncMark<'_>, version: Option<i64>) -> Result<(), String> {
        sqlx_core::query::query(
            "INSERT INTO sensei.sync_state \
                 (entity, entity_key, direction, persona, state, remote_version, attempted_at, synced_at, updated_at) \
             VALUES ($1::sensei.sync_entity, $2, $3::sensei.sync_direction, $4, 'synced', $5, now(), now(), now()) \
             ON CONFLICT (entity, entity_key, direction) DO UPDATE SET persona = EXCLUDED.persona, \
                 state = 'synced', remote_version = EXCLUDED.remote_version, \
                 last_error = NULL, attempted_at = now(), synced_at = now(), updated_at = now()",
        )
        .bind(m.entity)
        .bind(m.key)
        .bind(m.direction)
        .bind(m.persona)
        .bind(version)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("mark_synced: {e}"))?;
        Ok(())
    }

    /// When this mark was last ATTEMPTED, successfully or not — `None` if never.
    /// What a cadence keys on, so a thing that keeps failing waits its interval
    /// rather than retrying every cycle.
    pub async fn sync_attempted_at(
        &self,
        m: &SyncMark<'_>,
    ) -> Result<Option<chrono::DateTime<chrono::Utc>>, String> {
        let row: Option<(Option<chrono::DateTime<chrono::Utc>>,)> = sqlx_core::query_as::query_as(
            "SELECT attempted_at FROM sensei.sync_state \
              WHERE entity = $1::sensei.sync_entity AND entity_key = $2 \
                AND direction = $3::sensei.sync_direction",
        )
        .bind(m.entity)
        .bind(m.key)
        .bind(m.direction)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("sync_attempted_at: {e}"))?;
        Ok(row.and_then(|(t,)| t))
    }

    /// The `remote_version` the last successful sync recorded for this mark —
    /// `None` if it never synced or recorded none. Failures, partials and skips
    /// leave it as it was, so it names what the remote last accepted.
    pub async fn sync_remote_version(&self, m: &SyncMark<'_>) -> Result<Option<i64>, String> {
        let row: Option<(Option<i64>,)> = sqlx_core::query_as::query_as(
            "SELECT remote_version FROM sensei.sync_state \
              WHERE entity = $1::sensei.sync_entity AND entity_key = $2 \
                AND direction = $3::sensei.sync_direction",
        )
        .bind(m.entity)
        .bind(m.key)
        .bind(m.direction)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("sync_remote_version: {e}"))?;
        Ok(row.and_then(|(v,)| v))
    }

    /// Record that a sync attempt failed.
    ///
    /// `synced_at` is deliberately NOT cleared: it still says when the two sides
    /// last agreed, which is the first thing worth knowing when a sync starts
    /// failing. Losing it would leave no way to tell a never-synced entity from
    /// one that has been broken since Tuesday.
    pub async fn mark_sync_error(&self, m: &SyncMark<'_>, error: &str) -> Result<(), String> {
        sqlx_core::query::query(
            "INSERT INTO sensei.sync_state \
                 (entity, entity_key, direction, persona, state, last_error, attempted_at, updated_at) \
             VALUES ($1::sensei.sync_entity, $2, $3::sensei.sync_direction, $4, 'error', $5, now(), now()) \
             ON CONFLICT (entity, entity_key, direction) DO UPDATE SET persona = EXCLUDED.persona, \
                 state = 'error', last_error = EXCLUDED.last_error, \
                 attempted_at = now(), updated_at = now()",
        )
        .bind(m.entity)
        .bind(m.key)
        .bind(m.direction)
        .bind(m.persona)
        .bind(error)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("mark_sync_error: {e}"))?;
        Ok(())
    }

    /// Record that a sync agreed except for a named part — a graph push that
    /// landed every file but one over the request cap (#225).
    ///
    /// An agreement, so `synced_at` is set; `what_is_missing` rides in
    /// `last_error` as the row's detail. Not `error`: that reads "failing · never
    /// agreed" over a graph that is all but one file there.
    pub async fn mark_sync_partial(
        &self,
        m: &SyncMark<'_>,
        what_is_missing: &str,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "INSERT INTO sensei.sync_state \
                 (entity, entity_key, direction, persona, state, last_error, attempted_at, synced_at, updated_at) \
             VALUES ($1::sensei.sync_entity, $2, $3::sensei.sync_direction, $4, 'partial', $5, now(), now(), now()) \
             ON CONFLICT (entity, entity_key, direction) DO UPDATE SET persona = EXCLUDED.persona, \
                 state = 'partial', last_error = EXCLUDED.last_error, \
                 attempted_at = now(), synced_at = now(), updated_at = now()",
        )
        .bind(m.entity)
        .bind(m.key)
        .bind(m.direction)
        .bind(m.persona)
        .bind(what_is_missing)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("mark_sync_partial: {e}"))?;
        Ok(())
    }

    /// Record that an entity is deliberately not synced — a private repository, a
    /// deactivated metric.
    ///
    /// A distinct state from `error` on purpose. Both mean "not synced", but only
    /// one is a problem, and a dashboard that cannot tell them apart will either
    /// cry wolf about every private repo or stay silent about real failures.
    pub async fn mark_sync_skipped(&self, m: &SyncMark<'_>, reason: &str) -> Result<(), String> {
        sqlx_core::query::query(
            "INSERT INTO sensei.sync_state \
                 (entity, entity_key, direction, persona, state, last_error, attempted_at, updated_at) \
             VALUES ($1::sensei.sync_entity, $2, $3::sensei.sync_direction, $4, 'skipped', $5, now(), now()) \
             ON CONFLICT (entity, entity_key, direction) DO UPDATE SET persona = EXCLUDED.persona, \
                 state = 'skipped', last_error = EXCLUDED.last_error, \
                 attempted_at = now(), updated_at = now()",
        )
        .bind(m.entity)
        .bind(m.key)
        .bind(m.direction)
        .bind(m.persona)
        .bind(reason)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("mark_sync_skipped: {e}"))?;
        Ok(())
    }

    /// Record every repository's verdict from one plan pass in a single
    /// statement — one round trip for the whole offer set, not one per
    /// repository.
    ///
    /// Per-row semantics match the single-row writers: `synced` clears
    /// `last_error` and sets `synced_at`, `partial` sets both the detail and
    /// `synced_at`, `skipped` sets the detail and leaves `synced_at` standing.
    ///
    /// One entry per repository — the caller dedupes. Postgres rejects a batch
    /// that touches one row twice, failing the whole statement.
    pub async fn mark_repository_verdicts(
        &self,
        persona: &str,
        verdicts: &[RepositoryVerdict<'_>],
    ) -> Result<(), String> {
        if verdicts.is_empty() {
            return Ok(());
        }
        let keys: Vec<&str> = verdicts.iter().map(|v| v.repo_key).collect();
        let states: Vec<&str> = verdicts.iter().map(|v| v.state.as_str()).collect();
        let details: Vec<Option<String>> = verdicts.iter().map(|v| v.detail.clone()).collect();
        sqlx_core::query::query(
            "INSERT INTO sensei.sync_state \
                 (entity, entity_key, direction, persona, state, last_error, attempted_at, synced_at, updated_at) \
             SELECT 'repository'::sensei.sync_entity, k, 'push'::sensei.sync_direction, $1, s, e, \
                 now(), CASE WHEN s IN ('synced', 'partial') THEN now() ELSE NULL END, now() \
             FROM unnest($2::text[], $3::text[], $4::text[]) AS v(k, s, e) \
             ON CONFLICT (entity, entity_key, direction) DO UPDATE SET persona = EXCLUDED.persona, \
                 state = EXCLUDED.state, last_error = EXCLUDED.last_error, attempted_at = now(), \
                 synced_at = CASE WHEN EXCLUDED.state IN ('synced', 'partial') THEN now() \
                                 ELSE sensei.sync_state.synced_at END, \
                 updated_at = now()",
        )
        .bind(persona)
        .bind(keys)
        .bind(states)
        .bind(details)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("mark_repository_verdicts: {e}"))?;
        Ok(())
    }

    /// Every `sensei.sync_state` row: what has been agreed with the dōjō, when,
    /// and what went wrong where it has not.
    ///
    /// The first READER of this table. Three writers existed
    /// ([`Self::mark_synced`], [`Self::mark_sync_error`],
    /// [`Self::mark_sync_skipped`]) and nothing read it back, so the answer to
    /// "when did this last sync?" lived only in the table and was never surfaced.
    ///
    /// Carries `last_error` and BOTH timestamps deliberately:
    ///
    /// * `synced_at` survives a failure ([`Self::mark_sync_error`] does not clear
    ///   it), so it still says when the two sides last agreed. Dropping it here
    ///   would waste that — a broken-since-Tuesday entity would look identical to
    ///   one that has never synced.
    /// * `attempted_at` says when it was last TRIED, which with `synced_at` is the
    ///   difference between "failing repeatedly" and "nobody has run it".
    ///
    /// Ordered worst-first — `error`, then `pending`, then `skipped`, then
    /// `synced` — so a caller rendering the head of the list sees what needs
    /// attention. Within a state, most-recently-attempted first.
    ///
    /// Unbounded by design: one row per (entity × key × direction), which is
    /// three on this install and grows with repositories, not with metric rows.
    /// If that changes, the caller wants a summary, not a limit that would hide
    /// exactly the failing rows this exists to show.
    pub async fn sync_state_rows(&self) -> Result<Vec<SyncStateRow>, String> {
        /// `sensei.sync_state` in [`SyncStateRow`] field order. Both enums are
        /// projected as text so this decodes without the Postgres types.
        type Row = (
            String,
            String,
            String,
            String,
            Option<String>,
            Option<chrono::DateTime<chrono::Utc>>,
            Option<chrono::DateTime<chrono::Utc>>,
            chrono::DateTime<chrono::Utc>,
            Option<String>,
        );
        let rows: Vec<Row> = sqlx_core::query_as::query_as(
            "SELECT entity::text, entity_key, direction::text, state, last_error,
                    attempted_at, synced_at, updated_at, persona
               FROM sensei.sync_state
              ORDER BY CASE state
                         WHEN 'error'   THEN 0
                         WHEN 'pending' THEN 1
                         WHEN 'partial' THEN 2
                         WHEN 'skipped' THEN 3
                         ELSE                4
                       END,
                       attempted_at DESC NULLS LAST,
                       entity::text, entity_key",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("sync_state_rows: {e}"))?;

        // The sharing surface resolves here (reasons.rs): one registry read,
        // then per-row resolution in Rust — not a second SQL reader. Only
        // `skipped` rows translate: a failure message is the fault's own text
        // even when it happens to spell a code.
        let codes = self.reason_codes("repository_sharing").await?;
        let remedy_of = |state: &str, last_error: Option<&str>| -> Option<String> {
            if state != "skipped" {
                return None;
            }
            let detail = last_error?;
            let code = detail.split_once(':').map(|(_, c)| c).unwrap_or(detail);
            codes.iter().find(|c| c.code == code).and_then(|c| c.remedy.clone())
        };

        Ok(rows
            .into_iter()
            .map(|r| {
                let remedy = remedy_of(&r.3, r.4.as_deref());
                SyncStateRow {
                    entity: r.0,
                    entity_key: r.1,
                    direction: r.2,
                    state: r.3,
                    last_error: r.4,
                    attempted_at: r.5,
                    synced_at: r.6,
                    updated_at: r.7,
                    persona: r.8,
                    remedy,
                }
            })
            .collect())
    }

    /// Metric rows this machine computed and has not yet pushed, for the
    /// repositories the dōjō's plan allows.
    ///
    /// Two filters carry the whole design:
    ///
    /// * `computed_by = 'local'` — never re-push what dōjō handed down. Without
    ///   it a pulled value is indistinguishable from an own one, so it gets
    ///   pushed back, pulled again, and the pair ping-pong forever.
    /// * `repo_key = ANY(allowed_keys)` — **the allow-list is the authority.**
    ///
    /// **`visibility = 'shared'` used to sit beside them and was REMOVED**
    /// (`docs/spec/dojo/daemon-sync.md` §8a, finding B2). The reasoning, because it
    /// is a narrowing of a promise and must not be rediscovered from a diff:
    ///
    /// 1. **It was a second derivation of a question the dōjō had already
    ///    answered.** `allowed_keys` comes from `dojo.all_my_repositories`, whose
    ///    whole purpose (§8c) is to be the single place `may_share AND elected` is
    ///    computed, so the daemon, the API and the console cannot disagree. ANDing
    ///    a local flag back in restores the disagreement the view exists to remove
    ///    — and it is the local copy that would be wrong, since the user's election
    ///    lives in `dojo.repository_elections` and the org's mandate has no local
    ///    representation at all.
    /// 2. **Keeping it "for user-authority repositories only" is not expressible
    ///    here.** The daemon holds no fact that distinguishes user authority from
    ///    org authority — that is derived from `dojo.tenants.origin` and the forge
    ///    visibility, neither of which is mirrored locally. A subset predicate
    ///    would need the plan to carry per-repository authority, which it does not;
    ///    inventing the field before the dōjō emits it would degrade to either
    ///    "always apply the local gate" (B2 unfixed) or "never" (this, with dead
    ///    code attached).
    /// 3. **The allow-list still bounds it absolutely.** The daemon syncs the set
    ///    it was HANDED. It cannot include a repository it never offered, and the
    ///    offer set is what was cloned. Offline still degrades to no-sync.
    ///
    /// What is genuinely given up: the local flag no longer independently vetoes a
    /// push. *"Nothing leaves the machine without local consent"* became *"…without
    /// local consent, or an organization's mandate on that organization's own
    /// private code"*, and the daemon now trusts the dōjō to tell the two apart.
    ///
    /// **DEPLOYMENT ORDER, and it is not optional.** This query's only remaining
    /// gate is whatever `dojo.all_my_repositories` puts in `plan.allowed`. Against
    /// the version of that view which hardcoded `sync_enabled = true`, "allowed"
    /// meant *every registered repository* — so a daemon carrying this change would
    /// have pushed every clone's metrics with no election anywhere. The computing
    /// view must be deployed before a daemon that trusts it, and must never be
    /// rolled back behind one. Same ordering hazard §8a records for the authority
    /// rule, one layer out; verified deployed before this shipped.
    ///
    /// `shared_at IS NULL OR modified_at > shared_at` catches both the never-sent
    /// and the changed-since-sent, so a recomputed day is re-pushed rather than
    /// left stale behind an already-synced marker.
    ///
    /// **BOTH `scopes` and `allowed_keys` filter in SQL, before the LIMIT, and that
    /// ordering is the point.** `allowed_keys` is the dōjō's allow-list; filtering
    /// it in Rust after the fetch had the same defect the scope filter was fixed
    /// for — 218 of 500 slots went to repositories that can NEVER be in the plan
    /// (self-hosted hosts, unconnected orgs), whose rows therefore never drain and
    /// permanently occupy the window. Measured: the 500th-newest such row was
    /// months old, so every allowed row older than it was unreachable forever.
    ///
    /// `ORDER BY … , rm.id` gives a total order, so the window is deterministic
    /// rather than varying per run on ties.
    /// Filtering after the fetch lets rows the caller cannot push crowd
    /// out ones it can: with 596 user-scoped rows held back and a limit of 500,
    /// a pass fetched 500, found only 66 pushable in that window, and pushed 66
    /// of 132 — and had the held-back rows filled the window entirely, it would
    /// have pushed NOTHING while reporting success. Observed live at exactly
    /// those numbers.
    pub async fn unpushed_metric_rows(
        &self,
        scopes: &[&str],
        allowed_keys: &[&str],
        limit: i64,
    ) -> Result<Vec<PushableMetric>, String> {
        let rows: Vec<PushableRow> = sqlx_core::query_as::query_as(&format!(
            "{PUSHABLE_ROWS_FROM} \
              WHERE rm.computed_by = 'local' \
                AND rm.scope::text = ANY($1) \
                AND r.repo_key = ANY($2) \
                AND (rm.shared_at IS NULL OR rm.modified_at > rm.shared_at) \
                AND {BACKOFF_ELAPSED} \
              ORDER BY rm.computed_on DESC, rm.id \
              LIMIT $3"
        ))
        .bind(scopes.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        .bind(allowed_keys.iter().map(|k| k.to_string()).collect::<Vec<_>>())
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("unpushed_metric_rows: {e}"))?;
        Ok(rows.into_iter().map(pushable).collect())
    }

    /// The signed-in person's user-scoped rows that may leave the machine (#240):
    /// only what is PROVABLY theirs. A row with no identity is this machine's own
    /// session metric — theirs when the persona is the only signed-in one that
    /// elected the repository (`exclusive_keys`). A row with an author email is
    /// theirs when that address is one of the persona's `claimed` (provider-
    /// verified) addresses; an unverified `git` address proves nothing — anyone
    /// can write any author — and a colleague's address is never theirs. The dōjō
    /// stamps the person from the session; nothing here names one.
    ///
    /// Same window discipline as [`Self::unpushed_metric_rows`]: every filter in
    /// SQL before the LIMIT. [`Self::unprovable_user_metric_count`] counts the
    /// complement over the same population.
    pub async fn unpushed_user_metric_rows(
        &self,
        persona: &uuid::Uuid,
        allowed_keys: &[&str],
        exclusive_keys: &[&str],
        limit: i64,
    ) -> Result<Vec<PushableMetric>, String> {
        let rows: Vec<PushableRow> = sqlx_core::query_as::query_as(&format!(
            "{PUSHABLE_ROWS_FROM} WHERE {USER_ROWS_IN_PLAY} AND ({PROVABLY_THEIRS}) \
              AND {BACKOFF_ELAPSED} \
              ORDER BY rm.computed_on DESC, rm.id \
              LIMIT $4"
        ))
        .bind(persona)
        .bind(allowed_keys.iter().map(|k| k.to_string()).collect::<Vec<_>>())
        .bind(exclusive_keys.iter().map(|k| k.to_string()).collect::<Vec<_>>())
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("unpushed_user_metric_rows: {e}"))?;
        Ok(rows.into_iter().map(pushable).collect())
    }

    /// The user-scoped rows held back because they are not provably the
    /// persona's — the complement of [`Self::unpushed_user_metric_rows`] over the
    /// same population, so "pushed N, held M" adds up.
    pub async fn unprovable_user_metric_count(
        &self,
        persona: &uuid::Uuid,
        allowed_keys: &[&str],
        exclusive_keys: &[&str],
    ) -> Result<i64, String> {
        let row: (i64,) = sqlx_core::query_as::query_as(&format!(
            "SELECT count(*) \
               FROM sensei.repository_metrics rm \
               JOIN sensei.repositories r ON r.id = rm.repository_id \
              WHERE {USER_ROWS_IN_PLAY} AND NOT coalesce(({PROVABLY_THEIRS}), false)"
        ))
        .bind(persona)
        .bind(allowed_keys.iter().map(|k| k.to_string()).collect::<Vec<_>>())
        .bind(exclusive_keys.iter().map(|k| k.to_string()).collect::<Vec<_>>())
        .fetch_one(&self.pool)
        .await
        .map_err(|e| format!("unprovable_user_metric_count: {e}"))?;
        Ok(row.0)
    }

    /// One-time backfill (F4/L1): per-commit user rows pushed before
    /// `props.authored_at` existed carry no key, so keyed and keyless rows
    /// would mix until each day is recomputed. Backfills the key from
    /// `sensei.commits` and clears `shared_at` so the next tick re-pushes the
    /// rows through the existing upsert, now with the key. Unknown shas have
    /// no time and are left alone (they push keyless, by rule). Guarded by a
    /// config key like `reset_watermarks_once`; returns rows touched, 0 once
    /// done. A second run changes nothing.
    pub async fn backfill_push_authored_at_once(&self) -> Result<u64, String> {
        const DONE: &str = "dojo_sync.push_authored_at_v1";
        if self.get_config(DONE).await?.is_some() {
            return Ok(0);
        }
        let n = sqlx_core::query::query(
            "UPDATE sensei.repository_metrics rm \
                SET props = rm.props || jsonb_build_object('authored_at', c.authored_at), \
                    shared_at = NULL \
               FROM sensei.commits c \
              WHERE c.repository_id = rm.repository_id \
                AND c.sha = rm.commit_sha \
                AND rm.scope = 'user' \
                AND rm.commit_sha IS NOT NULL \
                AND rm.props->>'authored_at' IS NULL",
        )
        .execute(&self.pool)
        .await
        .map_err(|e| format!("backfill_push_authored_at_once: {e}"))?
        .rows_affected();
        self.set_config(DONE, &chrono::Utc::now().to_rfc3339()).await?;
        Ok(n)
    }

    pub async fn mark_metric_rows_shared(&self, ids: &[uuid::Uuid]) -> Result<u64, String> {
        if ids.is_empty() {
            return Ok(0);
        }
        // A fresh mark clears the backoff: it was spent waiting on an older
        // value, and a recomputed row must re-offer at once, not wait out a
        // stale sentence.
        let n = sqlx_core::query::query(
            "UPDATE sensei.repository_metrics \
                SET shared_at = now(), next_attempt_at = NULL \
              WHERE id = ANY($1)",
        )
        .bind(ids)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("mark_metric_rows_shared: {e}"))?
        .rows_affected();
        Ok(n)
    }

    /// Record a stored-confirmation shortfall for one pushed row (H2);
    /// returns the new consecutive count for the row's identity.
    pub fn record_shortfall(&self, key: &ShortfallKey) -> u32 {
        self.shortfalls.lock().unwrap().record_shortfall(key)
    }

    /// A pushed row was confirmed: its streak ends (H2).
    pub fn record_clean(&self, key: &ShortfallKey) {
        self.shortfalls.lock().unwrap().record_clean(key)
    }

    /// Hold loud rows out of the push window for an hour (H2/F4): the dōjō
    /// is not confirming them, so re-offering every cycle is noise. The
    /// window re-offers them once the backoff elapses.
    pub async fn set_metric_backoff(&self, ids: &[uuid::Uuid]) -> Result<u64, String> {
        if ids.is_empty() {
            return Ok(0);
        }
        let n = sqlx_core::query::query(
            "UPDATE sensei.repository_metrics \
                SET next_attempt_at = now() + interval '1 hour' \
              WHERE id = ANY($1)",
        )
        .bind(ids)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("set_metric_backoff: {e}"))?
        .rows_affected();
        Ok(n)
    }
}

/// One metric row queued for the dōjō.
///
/// A struct rather than the `serde_json::Value` this used to return. The receiving
/// endpoint keys on `(metric, repository, scope, principal, commit_sha,
/// computed_on, grain)` and stores `props` + `source`, so every one of those has
/// to survive the trip — and an untyped bag let five of them go missing silently
/// (`docs/spec/dojo/daemon-sync.md` claim C4).
#[derive(Debug, Clone, PartialEq)]
pub struct PushableMetric {
    /// The LOCAL row id. Never sent — it is meaningless to the dōjō — but needed
    /// to mark `shared_at` on exactly the rows that were accepted.
    pub id: uuid::Uuid,
    /// The durable cross-install repository identity.
    pub repo_key: String,
    /// `sensei.metrics.key`, not a uuid: metric ids are not guaranteed identical
    /// across installs, and a mismatch would file real numbers under the wrong
    /// metric silently.
    pub metric: String,
    /// `repo` or `user`. Part of the dōjō's unique key, so a missing scope would
    /// file a per-person row as a repository-wide one.
    pub scope: String,
    /// `daily`, … — also part of that key.
    pub grain: String,
    pub computed_on: chrono::NaiveDate,
    pub value: f64,
    /// Absent stays absent. Defaulting it would forge a commit association.
    pub commit_sha: Option<String>,
    pub props: serde_json::Value,
    /// `measured` vs `imputed`. Defaulting to `measured` would present an
    /// estimate as an observation.
    pub source: String,
}

/// One repository this machine can name to the dōjō.
///
/// Returned by BOTH [`PgStore::offerable_repositories`] (the disclosure set —
/// everything cloned) and [`PgStore::shared_repositories`] (gate 1 — what the user
/// elected). The two answer different questions and stopped having the same answer
/// in `docs/spec/dojo/daemon-sync.md` §8a, so the type is named for what it
/// carries rather than for either gate.
/// One offered repository as read: `(repo_key, remote_url, name, workspace slug,
/// workspace name)`.
type OfferedRow = (String, Option<String>, String, Option<String>, Option<String>);

/// A sensei workspace as the dōjō knows it: the workspace-scope namespace slug and
/// the workspace's name — the same pair a relay run sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferedWorkspace {
    pub slug: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferedRepo {
    /// The DURABLE cross-install identity — the normalized remote
    /// (`host/org/repo`). This is what the dōjō maps to a tenant, so it is the
    /// one field that cannot be missing.
    pub repo_key: String,
    /// A representative raw remote, for display and re-derivation.
    pub remote_url: Option<String>,
    /// Display name — typically the repository basename.
    pub name: String,
    /// Its sensei workspace, named as a relay run names it (#299) — offered only
    /// when the repository is in exactly ONE workspace; two is never a guess.
    pub workspace: Option<OfferedWorkspace>,
}

/// One fetched suggestion group to persist (#19 phase 2.3). `signature`
/// is computed by the caller (the sync fetch) over provider, owner, and
/// the sorted repo_keys — the store only dedupes on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorkspaceProposal {
    pub signature: String,
    pub owner: String,
    pub provider: String,
    pub repo_keys: Vec<String>,
    pub active_repos: i32,
    pub last_activity_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// The wire tuple behind [`WorkspaceProposalRow`] (sqlx caps tuple
/// `FromRow` at 16 columns; a struct decode would need a derive this
/// crate does not use).
type WorkspaceProposalTuple = (
    uuid::Uuid,
    String,
    String,
    String,
    serde_json::Value,
    i32,
    Option<chrono::DateTime<chrono::Utc>>,
    String,
    Option<uuid::Uuid>,
    chrono::DateTime<chrono::Utc>,
);

/// One stored proposal row (#19 phase 2.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceProposalRow {
    pub id: uuid::Uuid,
    pub signature: String,
    pub owner: String,
    pub provider: String,
    pub repo_keys: Vec<String>,
    pub active_repos: i32,
    pub last_activity_at: Option<chrono::DateTime<chrono::Utc>>,
    pub status: String,
    pub workspace_id: Option<uuid::Uuid>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl PgStore {
    /// Opt a repository into — or out of — sharing. The write side of GATE 1.
    ///
    /// Until this existed nothing could set `visibility` at all, so gate 1 was
    /// unreachable: every repository sat at the private default and the whole
    /// push would have moved zero rows while reporting success
    /// (`docs/spec/dojo/daemon-sync.md` claim C3).
    ///
    /// `visibility` is a text parameter cast to the enum rather than a Rust enum
    /// because the DATABASE owns the legal set (`sensei.repo_visibility`). A
    /// value outside it fails the cast and returns `Err` — never a silent no-op,
    /// which would leave the user believing they had shared something.
    ///
    /// Returns rows affected, so a caller can distinguish "set" from "this
    /// database has no such repo_key" instead of assuming success. Revoking is
    /// the same call with `'private'`: sharing has to be reversible, or D8's
    /// "the user may still turn it off" is not true.
    pub async fn set_repository_visibility(
        &self,
        repo_key: &str,
        visibility: &str,
    ) -> Result<u64, String> {
        let r = sqlx_core::query::query(
            "UPDATE sensei.repositories \
                SET visibility = $2::sensei.repo_visibility, modified_at = now() \
              WHERE repo_key = $1",
        )
        .bind(repo_key)
        .bind(visibility)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("set_repository_visibility({repo_key}, {visibility}): {e}"))?;
        Ok(r.rows_affected())
    }

    /// Whether this database has scanned a repository with this `repo_key`.
    ///
    /// The sync switch asks before it asks the dōjō: a key the scanner never saw
    /// is a 404 here, and the person's session is not spent on it.
    /// The canonical repository id for a normalized `repo_key`, if the
    /// scanner has ever registered it (#19 1.3 team connect matching).
    pub async fn repository_id_for_key(
        &self,
        repo_key: &str,
    ) -> Result<Option<uuid::Uuid>, String> {
        sqlx_core::query_scalar::query_scalar(
            "SELECT id FROM sensei.repositories WHERE repo_key = $1",
        )
        .bind(repo_key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("repository_id_for_key({repo_key}): {e}"))
    }

    /// Every canonical repository the scanner has registered, for the
    /// workspace membership picker (#19 phase 2.1 UI). Ordered by
    /// `repo_key` so the picker reads/dedupes predictably.
    /// `repo_key` is nullable (remote-less checkouts carry none — 30
    /// rows on the dev machine); it decodes as `None`, never a 500.
    pub async fn list_canonical_repositories(
        &self,
    ) -> Result<Vec<(uuid::Uuid, Option<String>, String)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT id, repo_key, name FROM sensei.repositories ORDER BY repo_key",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("list_canonical_repositories: {e}"))
    }

    /// One workspace member's clone state (#19 phase 2.2 group-together):
    /// the shallowest folder carrying the repository (the anchor — child
    /// folders sort deeper), or None when the member was never cloned
    /// locally. `remote_url` is the clone source for the uncloned case.
    pub async fn workspace_member_folders(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<
        Vec<(
            uuid::Uuid,
            Option<String>,
            String,
            Option<String>,
            Option<uuid::Uuid>,
            Option<String>,
        )>,
        String,
    > {
        sqlx_core::query_as::query_as(
            "SELECT r.id, r.repo_key, r.name, r.remote_url, f.id, f.abs_path \
             FROM sensei.repositories_in_workspaces j \
             JOIN sensei.repositories r ON r.id = j.repository_id \
             LEFT JOIN LATERAL ( \
               SELECT id, abs_path FROM sensei.folders f2 \
               WHERE f2.repository_id = r.id \
               ORDER BY length(f2.abs_path) ASC \
               LIMIT 1 \
             ) f ON true \
             WHERE j.workspace_id = $1 \
             ORDER BY r.repo_key",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("workspace_member_folders: {e}"))
    }

    /// Point a folder row at a new absolute path after its directory was
    /// physically moved (#19 phase 2.2). Child folder rows under the old
    /// path go stale until the rescan the caller enqueues re-registers
    /// them. Returns rows affected — 0 for an unknown folder, never a
    /// silent success.
    pub async fn set_folder_path(
        &self,
        folder_id: &uuid::Uuid,
        abs_path: &str,
    ) -> Result<u64, String> {
        sqlx_core::query::query(
            "UPDATE sensei.folders SET abs_path = $2, modified_at = now() WHERE id = $1",
        )
        .bind(folder_id)
        .bind(abs_path)
        .execute(&self.pool)
        .await
        .map(|r| r.rows_affected())
        .map_err(|e| format!("set_folder_path({folder_id}): {e}"))
    }

    /// Insert fetched suggestion groups (#19 phase 2.3). `signature`
    /// dedupes: a group already known — open, accepted, or dismissed —
    /// inserts nothing, so a dismissed proposal is never resurrected by
    /// a later sync fetch. Returns how many rows were inserted.
    pub async fn upsert_workspace_proposals(
        &self,
        proposals: &[NewWorkspaceProposal],
    ) -> Result<u64, String> {
        let mut inserted = 0u64;
        for p in proposals {
            let repo_keys = serde_json::json!(p.repo_keys);
            let r = sqlx_core::query::query(
                "INSERT INTO sensei.workspace_proposals \
                 (signature, owner, provider, repo_keys, active_repos, last_activity_at) \
                 VALUES ($1, $2, $3, $4, $5, $6) \
                 ON CONFLICT (signature) DO NOTHING",
            )
            .bind(&p.signature)
            .bind(&p.owner)
            .bind(&p.provider)
            .bind(repo_keys)
            .bind(p.active_repos)
            .bind(p.last_activity_at)
            .execute(&self.pool)
            .await
            .map_err(|e| format!("upsert_workspace_proposals({}): {e}", p.signature))?;
            inserted += r.rows_affected();
        }
        Ok(inserted)
    }

    /// Proposals in one lifecycle state, newest first (#19 phase 2.3).
    pub async fn list_workspace_proposals(
        &self,
        status: &str,
    ) -> Result<Vec<WorkspaceProposalRow>, String> {
        let rows: Vec<WorkspaceProposalTuple> = sqlx_core::query_as::query_as(
            "SELECT id, signature, owner, provider, repo_keys, active_repos, \
                    last_activity_at, status, workspace_id, created_at \
             FROM sensei.workspace_proposals \
             WHERE status = $1 ORDER BY created_at DESC",
        )
        .bind(status)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("list_workspace_proposals({status}): {e}"))?;
        let mut out = Vec::with_capacity(rows.len());
        for (
            id,
            signature,
            owner,
            provider,
            repo_keys,
            active_repos,
            last_activity_at,
            status,
            workspace_id,
            created_at,
        ) in rows
        {
            let repo_keys: Vec<String> = serde_json::from_value(repo_keys)
                .map_err(|e| format!("workspace_proposals({id}) repo_keys decode: {e}"))?;
            out.push(WorkspaceProposalRow {
                id,
                signature,
                owner,
                provider,
                repo_keys,
                active_repos,
                last_activity_at,
                status,
                workspace_id,
                created_at,
            });
        }
        Ok(out)
    }

    /// Decide an OPEN proposal (#19 phase 2.3): terminal transition to
    /// accepted (carrying its workspace) or dismissed. A proposal that
    /// was already decided reports `false` — deciding twice is refused,
    /// never silently repeated.
    pub async fn decide_workspace_proposal(
        &self,
        proposal_id: &uuid::Uuid,
        status: &str,
        workspace_id: Option<&uuid::Uuid>,
    ) -> Result<bool, String> {
        let r = sqlx_core::query::query(
            "UPDATE sensei.workspace_proposals \
             SET status = $2, workspace_id = COALESCE($3, workspace_id), updated_at = now() \
             WHERE id = $1 AND status = 'open'",
        )
        .bind(proposal_id)
        .bind(status)
        .bind(workspace_id)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("decide_workspace_proposal({proposal_id}): {e}"))?;
        Ok(r.rows_affected() > 0)
    }

    /// Canonical repositories NOT linked to `workspace_id` — the
    /// membership picker's candidate set (#19 phase 2.1 UI).
    pub async fn candidate_repositories_for_workspace(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<(uuid::Uuid, Option<String>, String)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT r.id, r.repo_key, r.name FROM sensei.repositories r \
              WHERE NOT EXISTS (SELECT 1 FROM sensei.repositories_in_workspaces j \
                                 WHERE j.repository_id = r.id AND j.workspace_id = $1) \
              ORDER BY r.repo_key",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("candidate_repositories_for_workspace: {e}"))
    }

    pub async fn has_repository_key(&self, repo_key: &str) -> Result<bool, String> {
        sqlx_core::query_scalar::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM sensei.repositories WHERE repo_key = $1)",
        )
        .bind(repo_key)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| format!("has_repository_key({repo_key}): {e}"))
    }

    /// The branches this daemon tracks for graph sync of `repo_key` — the
    /// single local source (#19 phase 1.5). Empty when the repository is
    /// unknown or not yet seeded; seeding (default branch + `develop` from
    /// remote heads) is the engine's job, this is only the store.
    pub async fn repository_tracked_branches(&self, repo_key: &str) -> Result<Vec<String>, String> {
        let branches: Option<Vec<String>> = sqlx_core::query_scalar::query_scalar(
            "SELECT tracked_branches FROM sensei.repositories WHERE repo_key = $1",
        )
        .bind(repo_key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("repository_tracked_branches({repo_key}): {e}"))?;
        // No row (unknown repo_key) reads as the empty set, like unseeded.
        #[allow(clippy::manual_unwrap_or_default)]
        // genuine empty: unseeded = no branches tracked yet
        Ok(match branches {
            Some(b) => b,
            None => Vec::new(),
        })
    }

    /// Replace the tracked-branch set for `repo_key`, stored verbatim
    /// (callers normalise). `false` when no repository row matches —
    /// never a silent insert of a repository the scanner never saw.
    pub async fn set_repository_tracked_branches(
        &self,
        repo_key: &str,
        branches: &[String],
    ) -> Result<bool, String> {
        let r = sqlx_core::query::query(
            "UPDATE sensei.repositories SET tracked_branches = $2, modified_at = now() \
             WHERE repo_key = $1",
        )
        .bind(repo_key)
        .bind(branches)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("set_repository_tracked_branches({repo_key}): {e}"))?;
        Ok(r.rows_affected() > 0)
    }

    /// **THE OFFER SET** — every locally-scanned repository with a cross-install
    /// identity, i.e. every repository the user CLONED.
    ///
    /// This is what the daemon discloses to the dōjō, and it is deliberately WIDER
    /// than gate 1 ([`Self::shared_repositories`]). `docs/spec/dojo/daemon-sync.md`
    /// §8a, finding B1: an organization's mandate over its own private code is a
    /// decision only the dōjō can make — the daemon holds no local fact that
    /// answers "is this mandated" — so filtering the offer on the user's local
    /// election meant the cycle returned before the dōjō was ever asked, and the
    /// mandate was unreachable for exactly the population it serves.
    ///
    /// **What bounds it is the CLONE, not the forge.** `sensei.repositories` is
    /// populated by the scanner, never by a forge listing, so this set is what the
    /// user actually works on. Belonging to an organization whose repositories are
    /// not on this machine discloses nothing, because there is nothing to measure.
    /// A forge listing was considered and rejected in §8a: it would turn a sign-in
    /// into an inventory upload of everything the user can see.
    ///
    /// One filter, and it is the same one gate 1 carries: `repo_key IS NOT NULL`.
    /// A NULL key is the registry's marker for a local-only repository with no
    /// remote; it has no cross-install identity, so the dōjō would have nothing to
    /// map it to and could only answer `unmapped`.
    ///
    /// See [`Self::repositories_where`] for why the ORDER BY is not `repo_key`.
    pub async fn offerable_repositories(&self, limit: i64) -> Result<Vec<OfferedRepo>, String> {
        self.repositories_where("repo_key IS NOT NULL", limit)
            .await
            .map_err(|e| format!("offerable_repositories: {e}"))
    }

    /// The repositories the user has opted into sharing — GATE 1 (intent).
    ///
    /// The first of the three gates in spec §V.3, and the only one the daemon
    /// owns. Cost (the repo's visibility on the forge) and entitlement (claim,
    /// billing, seat) belong to the dōjō and are never mirrored here.
    ///
    /// **It currently filters NEITHER.** §8a removed the `visibility` term from
    /// the offer, intending it to move to the push. It did not: `push_allowed`
    /// says outright that `visibility` is "deliberately NOT re-tested here or in
    /// the query", and this function has no production caller at all — every call
    /// site is inside a `#[cfg(test)]` module. So gate 1 is dead scaffolding, and
    /// the doc that used to claim "this filters the PUSH, and only where the USER
    /// holds authority" was describing an intention rather than the code.
    ///
    /// What that means concretely: `PATCH /api/repositories/{key}` writes
    /// `visibility` and returns 200, and nothing reads it. The promise §8a
    /// narrowed to *"nothing leaves the machine without local consent, or an
    /// organization's mandate on that organization's own private code"* is not
    /// enforced for the user-authority half either. Restoring the term is a
    /// behaviour change with real consequences for what is shared, so it is
    /// raised with the user rather than made here.
    ///
    /// Two filters, both load-bearing:
    ///
    /// * `visibility = 'shared'` — a private repository is a CHOICE, not a
    ///   failure. Signing in must not start sharing a repo the user never
    ///   elected, which is exactly what `sensei.repo_visibility`'s own comment
    ///   says the column is for.
    /// * `repo_key IS NOT NULL` — see [`Self::offerable_repositories`].
    pub async fn shared_repositories(&self, limit: i64) -> Result<Vec<OfferedRepo>, String> {
        self.repositories_where("visibility = 'shared' AND repo_key IS NOT NULL", limit)
            .await
            .map_err(|e| format!("shared_repositories: {e}"))
    }

    /// The projection both sets share. Private, and `predicate` is a compile-time
    /// literal from the two callers above — never caller data, so there is no
    /// injection surface to widen later.
    ///
    /// **`ORDER BY` is what keeps the limit a throughput bound instead of a
    /// ceiling.** It used to be `repo_key`, which was harmless while the set was
    /// the few repositories a user had elected and is not once the set is every
    /// clone: an install with more repositories than the caller's limit would offer
    /// the alphabetically-first N *forever*, and a freshly cloned org-mandated
    /// repository sorting after them would never be registered — B1 reintroduced
    /// one layer down, and invisible on the 67-repository install it was measured
    /// on. So:
    ///
    /// * `tenant_id IS NULL DESC` — repositories the dōjō has not yet mapped go
    ///   first. Registration is what CREATES the `dojo.repositories` row the plan
    ///   is computed from, so an unregistered repository is the only kind that
    ///   *needs* the slot; a mapped one is already in the dōjō's answer whether or
    ///   not it is re-offered this pass.
    /// * `modified_at DESC` — then the repositories actually being worked on.
    /// * `repo_key` — a total order, so the window is deterministic on ties rather
    ///   than varying per run (the same reason `unpushed_metric_rows` tiebreaks).
    async fn repositories_where(
        &self,
        predicate: &str,
        limit: i64,
    ) -> Result<Vec<OfferedRepo>, String> {
        // The workspace: counted by WORKSPACE, not by namespace — two workspaces of
        // which only one has a namespace are still two, and still not a guess.
        let rows: Vec<OfferedRow> = sqlx_core::query_as::query_as(&format!(
            "SELECT r.repo_key, r.remote_url, r.name, pj.slug, pj.name \
                   FROM sensei.repositories r \
                   LEFT JOIN LATERAL ( \
                        SELECT CASE WHEN count(DISTINCT p.id) = 1 THEN max(n.slug) END AS slug, \
                               CASE WHEN count(DISTINCT p.id) = 1 THEN max(p.name) END AS name \
                          FROM sensei.repositories_in_workspaces rip \
                          JOIN sensei.workspaces p ON p.id = rip.workspace_id \
                          LEFT {join} \
                         WHERE rip.repository_id = r.id \
                   ) pj ON true \
                  WHERE {predicate} \
                  ORDER BY (r.tenant_id IS NULL) DESC, r.modified_at DESC, r.repo_key \
                  LIMIT $1",
            join = super::WORKSPACE_NAMESPACE_JOIN
        ))
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(repo_key, remote_url, name, slug, workspace_name)| OfferedRepo {
                repo_key,
                remote_url,
                name,
                workspace: slug
                    .zip(workspace_name)
                    .map(|(slug, name)| OfferedWorkspace { slug, name }),
            })
            .collect())
    }
}

#[cfg(test)]
mod offered_workspace_tests {
    use super::*;

    // #299: the sync files a repository under its sensei workspace. The workspace
    // offered is the SAME (slug, name) a relay run sends, and only when the
    // repository is in exactly one workspace — never a guess between two.
    async fn exec(pg: &PgStore, sql: &str, args: &[&str]) {
        let mut q = sqlx_core::query::query(sql);
        for a in args {
            q = q.bind(*a);
        }
        q.execute(pg.pool()).await.unwrap();
    }

    #[tokio::test]
    async fn a_repository_in_exactly_one_workspace_offers_that_workspace() {
        let pg = PgStore::test_store().await;
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let (one, two, none) = (
            format!("github.com/ztest-op/{tag}-one"),
            format!("github.com/ztest-op/{tag}-two"),
            format!("github.com/ztest-op/{tag}-none"),
        );
        let (pa, pb) = (format!("ztest-op-a-{tag}"), format!("ztest-op-b-{tag}"));
        for key in [&one, &two, &none] {
            exec(&pg, "INSERT INTO sensei.repositories (name, repo_key) VALUES ('r', $1)", &[key])
                .await;
        }
        for name in [&pa, &pb] {
            exec(&pg, "INSERT INTO sensei.workspaces (name) VALUES ($1)", &[name]).await;
            exec(
                &pg,
                "INSERT INTO sensei.namespaces (scope_key, name, slug) VALUES ('workspace', $1, $1 || '-slug')",
                &[name],
            )
            .await;
        }
        let link = "INSERT INTO sensei.repositories_in_workspaces (workspace_id, repository_id) \
                    SELECT p.id, r.id FROM sensei.workspaces p, sensei.repositories r \
                     WHERE p.name = $1 AND r.repo_key = $2";
        exec(&pg, link, &[&pa, &one]).await;
        exec(&pg, link, &[&pa, &two]).await;
        exec(&pg, link, &[&pb, &two]).await;

        let offered = pg.offerable_repositories(100_000).await.unwrap();
        let find = |k: &str| offered.iter().find(|r| r.repo_key == k).cloned().expect("offered");
        assert_eq!(
            find(&one).workspace,
            Some(OfferedWorkspace { slug: format!("{pa}-slug"), name: pa.clone() })
        );
        assert_eq!(find(&two).workspace, None, "two workspaces: never a guess");
        assert_eq!(find(&none).workspace, None);

        for key in [&one, &two, &none] {
            exec(&pg, "DELETE FROM sensei.repositories WHERE repo_key = $1", &[key]).await;
        }
        for name in [&pa, &pb] {
            exec(
                &pg,
                "DELETE FROM sensei.namespaces WHERE scope_key = 'workspace' AND name = $1",
                &[name],
            )
            .await;
            exec(&pg, "DELETE FROM sensei.workspaces WHERE name = $1", &[name]).await;
        }
    }
}

#[cfg(test)]
mod shortfall_tracker_tests {
    use super::*;

    // L2: the shortfall streak is per ROW, not per (repo, metric) pair — one
    // date confirmed every cycle must not clear another date's streak. (Not
    // moot under F-E's backoff: the backoff skips re-offering a loud row,
    // while the tracker counts unconfirmed cycles — orthogonal mechanisms.)
    #[test]
    fn a_confirmed_date_does_not_clear_another_dates_streak() {
        let day = |d: u32| ShortfallKey {
            repo_key: "r".into(),
            metric: "m".into(),
            scope: "repo".into(),
            computed_on: chrono::NaiveDate::from_ymd_opt(2026, 11, d).unwrap(),
            grain: "daily".into(),
            commit_sha: None,
        };
        let (confirmed, never) = (day(1), day(2));
        let mut t = ShortfallTracker::default();
        let mut n = 0;
        for _ in 0..ShortfallTracker::LOUD_AFTER {
            t.record_clean(&confirmed);
            n = t.record_shortfall(&never);
        }
        assert_eq!(n, ShortfallTracker::LOUD_AFTER, "the unconfirmed date still goes loud at 3");
    }
}

#[cfg(test)]
mod group_together_tests {
    use super::*;

    // #19 phase 2.2: grouping a workspace together on disk needs each
    // member's repo-root (anchor) folder — never a child folder — and an
    // honest None for a member that was never cloned locally.
    #[tokio::test]
    async fn member_folders_returns_shallowest_folder_and_none_for_uncloned() {
        let pg = PgStore::test_store().await;
        let ws = pg
            .create_workspace(&format!("_test:group:{}", uuid::Uuid::new_v4()), None, None)
            .await
            .unwrap();
        let uniq = uuid::Uuid::new_v4();
        let rid = crate::pg_store::test_support::seed_bare_repository(&pg, &ws, &uniq).await;
        sqlx_core::query::query(
            "INSERT INTO sensei.folders(root_id, kind, name, path, abs_path, repository_id) \
             VALUES('00000000-0000-0000-0000-000000000001', 'folder'::sensei.folder_kind, 'sub', 'sub', $1, $2)",
        )
        .bind(format!("/_test/bare-{uniq}/sub"))
        .bind(rid)
        .execute(pg.pool())
        .await
        .unwrap();
        let (rid2,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.repositories(repo_key, name) VALUES($1, $2) RETURNING id",
        )
        .bind(format!("test/group-uncloned-{uniq}"))
        .bind(format!("group-uncloned-{uniq}"))
        .fetch_one(pg.pool())
        .await
        .unwrap();
        pg.link_workspace_repository(&ws, &rid2).await.unwrap();

        let members = pg.workspace_member_folders(&ws).await.unwrap();
        assert_eq!(members.len(), 2);
        let cloned = members.iter().find(|m| m.0 == rid).expect("seeded member");
        assert_eq!(
            cloned.5.as_deref(),
            Some(format!("/_test/bare-{uniq}").as_str()),
            "the anchor folder, not its child"
        );
        assert!(cloned.4.is_some(), "cloned member carries its folder id");
        let uncloned = members.iter().find(|m| m.0 == rid2).expect("uncloned member");
        assert_eq!(uncloned.4, None);
        assert_eq!(uncloned.5, None);
    }

    // Live schema fact (found by the 2.2 live check): remote-less
    // checkouts carry repo_key = NULL (30 rows on the dev machine).
    // The candidate/member reads must decode that as an honest None,
    // never 500 — and the row must still be listable/linkable by id.
    #[tokio::test]
    async fn candidates_and_members_tolerate_a_null_repo_key() {
        let pg = PgStore::test_store().await;
        let ws = pg
            .create_workspace(&format!("_test:nullkey:{}", uuid::Uuid::new_v4()), None, None)
            .await
            .unwrap();
        let uniq = uuid::Uuid::new_v4();
        let (rid,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.repositories(name) VALUES($1) RETURNING id",
        )
        .bind(format!("nullkey-{uniq}"))
        .fetch_one(pg.pool())
        .await
        .unwrap();
        pg.link_workspace_repository(&ws, &rid).await.unwrap();

        let members = pg.workspace_member_folders(&ws).await.unwrap();
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].1, None, "null repo_key decodes as None");

        let ws2 = pg
            .create_workspace(&format!("_test:nullkey2:{}", uuid::Uuid::new_v4()), None, None)
            .await
            .unwrap();
        let candidates = pg.candidate_repositories_for_workspace(&ws2).await.unwrap();
        let found = candidates
            .iter()
            .find(|c| c.0 == rid)
            .expect("the null-key repository is still a candidate");
        assert_eq!(found.1, None);
        let canonical = pg.list_canonical_repositories().await.unwrap();
        assert!(canonical.iter().any(|c| c.0 == rid && c.1.is_none()));
    }

    #[tokio::test]
    async fn set_folder_path_moves_the_row_and_reports_a_missing_folder() {
        let pg = PgStore::test_store().await;
        let ws = pg
            .create_workspace(&format!("_test:groupmove:{}", uuid::Uuid::new_v4()), None, None)
            .await
            .unwrap();
        let uniq = uuid::Uuid::new_v4();
        let rid = crate::pg_store::test_support::seed_bare_repository(&pg, &ws, &uniq).await;
        let (fid,): (uuid::Uuid,) =
            sqlx_core::query_as::query_as("SELECT id FROM sensei.folders WHERE repository_id = $1")
                .bind(rid)
                .fetch_one(pg.pool())
                .await
                .unwrap();

        let moved = format!("/_test/grouped-{uniq}");
        assert_eq!(pg.set_folder_path(&fid, &moved).await.unwrap(), 1);
        let (path,): (String,) =
            sqlx_core::query_as::query_as("SELECT abs_path FROM sensei.folders WHERE id = $1")
                .bind(fid)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(path, moved);
        assert_eq!(
            pg.set_folder_path(&uuid::Uuid::new_v4(), "/_test/nope").await.unwrap(),
            0,
            "an unknown folder reports zero rows, never a silent success"
        );
    }
}

#[cfg(test)]
mod proposal_tests {
    use super::*;

    fn proposal(signature: &str) -> NewWorkspaceProposal {
        NewWorkspaceProposal {
            signature: signature.to_string(),
            owner: "acme".to_string(),
            provider: "github".to_string(),
            repo_keys: vec!["github.com/acme/api".to_string(), "github.com/acme/web".to_string()],
            active_repos: 2,
            last_activity_at: None,
        }
    }

    #[tokio::test]
    async fn upsert_dedupes_by_signature() {
        let pg = PgStore::test_store().await;
        let sig = format!("sig-{}", uuid::Uuid::new_v4());
        assert_eq!(pg.upsert_workspace_proposals(&[proposal(&sig)]).await.unwrap(), 1);
        assert_eq!(
            pg.upsert_workspace_proposals(&[proposal(&sig)]).await.unwrap(),
            0,
            "a re-fetch of the same group inserts nothing"
        );
        let open = pg.list_workspace_proposals("open").await.unwrap();
        let row = open.iter().find(|r| r.signature == sig).expect("the proposal");
        assert_eq!(row.owner, "acme");
        assert_eq!(row.repo_keys.len(), 2);
        assert_eq!(row.active_repos, 2);
        assert_eq!(row.workspace_id, None);
    }

    #[tokio::test]
    async fn decide_is_terminal_and_dismissed_never_resurrects() {
        let pg = PgStore::test_store().await;
        let ws = pg
            .create_workspace(&format!("_test:proposal-ws:{}", uuid::Uuid::new_v4()), None, None)
            .await
            .unwrap();
        let sig = format!("sig-{}", uuid::Uuid::new_v4());
        pg.upsert_workspace_proposals(&[proposal(&sig)]).await.unwrap();
        let id = pg
            .list_workspace_proposals("open")
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.signature == sig)
            .expect("open proposal")
            .id;

        assert!(pg.decide_workspace_proposal(&id, "accepted", Some(&ws)).await.unwrap());
        assert!(
            !pg.decide_workspace_proposal(&id, "dismissed", None).await.unwrap(),
            "a decided proposal cannot be decided again"
        );
        let accepted = pg.list_workspace_proposals("accepted").await.unwrap();
        let row = accepted.iter().find(|r| r.id == id).expect("accepted row");
        assert_eq!(row.workspace_id, Some(ws));

        let sig2 = format!("sig-{}", uuid::Uuid::new_v4());
        pg.upsert_workspace_proposals(&[proposal(&sig2)]).await.unwrap();
        let id2 = pg
            .list_workspace_proposals("open")
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.signature == sig2)
            .expect("second proposal")
            .id;
        assert!(pg.decide_workspace_proposal(&id2, "dismissed", None).await.unwrap());
        assert_eq!(
            pg.upsert_workspace_proposals(&[proposal(&sig2)]).await.unwrap(),
            0,
            "dismissed stays dismissed across refetches"
        );
        assert!(pg.list_workspace_proposals("open").await.unwrap().iter().all(|r| r.id != id2));
    }
}
