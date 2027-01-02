//! Shared wire contract for sensei Dōjō federation.
//!
//! This crate carries three wire contracts over the Dōjō federation
//! transport, sharing one hashing/normalization discipline (DRY):
//!
//! 1. The **rules** contract — [`PublishedRule`] / [`PublishResponse`] /
//!    [`PulledRule`] / [`PullResponse`] plus the [`content_hash`] dedup key,
//!    pushed/pulled by the daemon's governance federation. `content_hash` MUST
//!    stay in lockstep with the daemon's dedup normalization in
//!    `senseid/src/governance.rs` (trim + lowercase).
//! 2. The **artifact** contract — the six artifact primitives that ride the
//!    contribute → triage → approve → distribute loop (see
//!    `docs/spec/pipeline/dojo-lifecycle.md`): the pure wire types the
//!    daemon (C6 publish) and consumers (C7 pull) exchange with a Dōjō server.
//!    Serializes to/from the `dojo.artifacts` DDL shape: a `kind` enum, a jsonb
//!    `payload` keyed by kind, plus scope / signature / attribution /
//!    dereferenced / status fields.
//! 3. The **reference** contract — [`RepoRef`] / [`IssueRef`] /
//!    [`IssueState`]: canonical workspace/repo/issue references sibling
//!    daemons (relay) consume instead of reading sensei-owned tables.
//!
//! No daemon or DB dependencies — pure serde wire types. The artifact
//! `signature` reuses the same [`content_hash`] normalization as the rules
//! contract (trim + lowercase, stable, order-insensitive).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A run's status and its steps' state, shared by the daemon and the Dōjō.
pub mod relay_inbox;
pub mod runs;

// ---------------------------------------------------------------------------
// Rules wire contract + shared hashing discipline.
//
// `content_hash` MUST stay in lockstep with the daemon's dedup normalization in
// `senseid/src/governance.rs` (trim + lowercase). The artifact `signature`
// below reuses it so both federation contracts share one discipline.
// ---------------------------------------------------------------------------

/// Normalize rule content for dedup/identity: trim + lowercase.
/// Mirrors `governance::structure_ruleset`'s dedup key.
pub fn normalize_content(content: &str) -> String {
    content.trim().to_lowercase()
}

/// Stable dedup key for a rule's content (sha256 hex of the normalized form).
pub fn content_hash(content: &str) -> String {
    let mut h = Sha256::new();
    h.update(normalize_content(content).as_bytes());
    format!("{:x}", h.finalize())
}

/// A rule published to a Dōjō — a flattened snapshot (no memory graph).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishedRule {
    pub content_hash: String,
    pub scope_key: String,
    pub namespace_slug: String,
    pub namespace_name: String,
    pub rule_type: String,
    pub title: String,
    pub content: String,
    pub impact: Option<String>,
    pub enforcement: String,
    pub origin_repo: Option<String>,
    pub published_by: String,
    pub published_at: String,
}

/// Response to a publish: the canonical identity assigned by the Dōjō.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishResponse {
    pub id: String,
    pub version: i32,
    pub seq: i64,
}

/// A rule as returned by a pull (snapshot + Dōjō identity + lifecycle).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PulledRule {
    pub id: String,
    pub seq: i64,
    pub status: String, // "active" | "tombstoned"
    pub version: i32,
    #[serde(flatten)]
    pub rule: PublishedRule,
}

/// Response to a pull: deltas + the new cursor to persist.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullResponse {
    pub rules: Vec<PulledRule>,
    pub cursor: i64,
}

/// The six primitives that ride the Dōjō loop. Matches the `dojo.artifact_kind`
/// enum exactly (`principle | pattern | prompt | guard | skill | agent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    /// 理 — durable engineering value.
    Principle,
    /// 紋 — constructive shape promoted to a rule (or an anti-pattern).
    Pattern,
    /// 問 — vetted prompt template or persona.
    Prompt,
    /// 守 — lint / check / safety rail.
    Guard,
    /// 技 — packaged capability an assistant can pick up.
    Skill,
    /// 使 — configured agent with tools and scope.
    Agent,
}

impl ArtifactKind {
    /// Every kind, in DDL declaration order.
    pub const ALL: [ArtifactKind; 6] = [
        ArtifactKind::Principle,
        ArtifactKind::Pattern,
        ArtifactKind::Prompt,
        ArtifactKind::Guard,
        ArtifactKind::Skill,
        ArtifactKind::Agent,
    ];

    /// The `dojo.artifact_kind` enum string. MUST match `artifact_kind.ddl`.
    pub fn as_db_str(&self) -> &'static str {
        match self {
            ArtifactKind::Principle => "principle",
            ArtifactKind::Pattern => "pattern",
            ArtifactKind::Prompt => "prompt",
            ArtifactKind::Guard => "guard",
            ArtifactKind::Skill => "skill",
            ArtifactKind::Agent => "agent",
        }
    }

    /// Parse a `dojo.artifact_kind` enum string.
    pub fn from_db_str(s: &str) -> Option<Self> {
        ArtifactKind::ALL.into_iter().find(|k| k.as_db_str() == s)
    }
}

/// Publication state of an artifact. Matches the `dojo.artifact_status` enum
/// (`submitted | published | archived`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactStatus {
    /// Contributed, pending triage.
    Submitted,
    /// Approved and live — distributes downstream to matching scopes.
    Published,
    /// Declined or retired — retained for history, not distributed.
    Archived,
}

impl ArtifactStatus {
    pub const ALL: [ArtifactStatus; 3] =
        [ArtifactStatus::Submitted, ArtifactStatus::Published, ArtifactStatus::Archived];

    /// The `dojo.artifact_status` enum string. MUST match `artifact_status.ddl`.
    pub fn as_db_str(&self) -> &'static str {
        match self {
            ArtifactStatus::Submitted => "submitted",
            ArtifactStatus::Published => "published",
            ArtifactStatus::Archived => "archived",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        ArtifactStatus::ALL.into_iter().find(|s2| s2.as_db_str() == s)
    }
}

/// How a contribution is credited when it leaves the machine. Matches the
/// `dojo.attribution_mode` enum (`named | anonymous`). Source-dereference is
/// NOT a mode — it is an always-on transform on the publish path (every
/// artifact is stripped regardless of credit). This enum is credit only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributionMode {
    /// Public or org-internal credit to the author.
    Named,
    /// A stable rotated anonymous id (the collective default). Client work is
    /// anonymous with no rotating id (no personal credit at all).
    Anonymous,
}

impl AttributionMode {
    pub const ALL: [AttributionMode; 2] = [AttributionMode::Named, AttributionMode::Anonymous];

    /// The `dojo.attribution_mode` enum string. MUST match `attribution_mode.ddl`.
    pub fn as_db_str(&self) -> &'static str {
        match self {
            AttributionMode::Named => "named",
            AttributionMode::Anonymous => "anonymous",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        AttributionMode::ALL.into_iter().find(|m| m.as_db_str() == s)
    }
}

/// Credit metadata for an artifact — the `dojo.artifacts.attribution` jsonb
/// (`{author, org, anonymous_id}`) plus the resolved [`AttributionMode`].
/// Governed by the contributing membership's rules. Source-dereference is a
/// separate always-on invariant on the publish path, not stored here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribution {
    /// named | anonymous.
    pub mode: AttributionMode,
    /// Author display name — present for `named`, dropped otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Contributing org.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    /// Stable rotated anonymous id — present for `anonymous`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anonymous_id: Option<String>,
}

/// Scope tag deciding who receives an artifact downstream — the
/// `dojo.artifacts.scope` jsonb (`{company | team | workspace | stack}`). A
/// consumer receives an artifact when its membership scope matches these tags.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ArtifactScope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub company: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
}

/// Mode of a [`PatternPayload`] — mirrors the `inference.detected_patterns`
/// `family` enum (`design | anti | opt`). "Constructive shape" is `design`;
/// anti-patterns are `anti`; optimization opportunities are `opt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatternFamily {
    Design,
    Anti,
    Opt,
}

/// Sub-kind of a [`PromptPayload`] — the spec distinguishes a vetted prompt
/// "template or persona".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptKind {
    Template,
    Persona,
}

/// `principle` (理) payload — a durable engineering value. The value statement
/// is the artifact `body`; the optional `rationale` carries the "why".
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PrinciplePayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

/// `pattern` (紋) payload — a constructive shape (or anti-pattern) promoted to
/// a rule downstream. Fields mirror `inference.detected_patterns`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PatternPayload {
    /// design | anti | opt.
    pub family: PatternFamily,
    /// Stable pattern id (e.g. `codebase.adapter`, `anti.duplication`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern_id: Option<String>,
    /// Observed first-try-resolution delta — the collective contribution bar
    /// is `>= +0.05` (collective-intelligence.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ftr_delta_observed: Option<f64>,
}

/// `prompt` (問) payload — a vetted prompt template or persona. The prompt text
/// itself is the artifact `body`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptPayload {
    /// template | persona.
    pub prompt_kind: PromptKind,
}

/// `guard` (守) payload — a lint / check / safety rail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardPayload {
    /// The check definition (the guard's check).
    pub check: String,
    /// The lint / check tool the guard runs under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

/// `skill` (技) payload — a packaged capability an assistant can pick up. The
/// DDL keys this as "a skill's manifest".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillPayload {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The packaged skill manifest (free-form).
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub manifest: serde_json::Value,
}

/// `agent` (使) payload — a configured agent with tools and scope. The DDL keys
/// this as "an agent's tools/scope".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentPayload {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Tools the agent is configured with.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// The agent's operating scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_scope: Option<String>,
}

/// Type-specific artifact payload — the `dojo.artifacts.payload` jsonb, keyed
/// by kind. Internally tagged on `kind` so the jsonb is self-describing (the
/// tag mirrors the envelope's `kind` column).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArtifactPayload {
    Principle(PrinciplePayload),
    Pattern(PatternPayload),
    Prompt(PromptPayload),
    Guard(GuardPayload),
    Skill(SkillPayload),
    Agent(AgentPayload),
}

impl ArtifactPayload {
    /// The [`ArtifactKind`] this payload carries.
    pub fn kind(&self) -> ArtifactKind {
        match self {
            ArtifactPayload::Principle(_) => ArtifactKind::Principle,
            ArtifactPayload::Pattern(_) => ArtifactKind::Pattern,
            ArtifactPayload::Prompt(_) => ArtifactKind::Prompt,
            ArtifactPayload::Guard(_) => ArtifactKind::Guard,
            ArtifactPayload::Skill(_) => ArtifactKind::Skill,
            ArtifactPayload::Agent(_) => ArtifactKind::Agent,
        }
    }
}

/// Recursively serialize a JSON value with object keys sorted, so the canonical
/// form is independent of key insertion order (and of serde_json's
/// `preserve_order` feature). Used to make the artifact signature
/// order-insensitive over the payload.
fn canonical_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let inner: Vec<String> =
                keys.into_iter().map(|k| format!("{}:{}", k, canonical_json(&map[k]))).collect();
            format!("{{{}}}", inner.join(","))
        }
        serde_json::Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", inner.join(","))
        }
        other => other.to_string(),
    }
}

/// Stable content signature for an artifact — the `dojo.artifacts.signature`
/// used for dedup / clustering (near-identical contributions share a signature
/// and are merged in triage).
///
/// Reuses the rules contract's [`normalize_content`] / [`content_hash`]
/// discipline (DRY): each textual
/// component is passed through [`normalize_content`] (trim + lowercase) and the
/// payload is canonicalized with sorted keys, so the signature is stable and
/// insensitive to surrounding whitespace, case, and payload key order — exactly
/// mirroring the rules contract's hash tests. The final digest is
/// [`content_hash`] over the joined canonical form.
pub fn artifact_signature(
    kind: ArtifactKind,
    title: &str,
    body: &str,
    example: Option<&str>,
    payload: &ArtifactPayload,
) -> String {
    let payload_value = serde_json::to_value(payload).unwrap_or(serde_json::Value::Null);
    // Unit separator keeps components from bleeding into one another.
    let mut parts = vec![
        normalize_content(kind.as_db_str()),
        normalize_content(title),
        normalize_content(body),
        normalize_content(&canonical_json(&payload_value)),
    ];
    // The example is content, so it must move the digest — otherwise the outbox
    // would dedup a regenerated illustration away as "already sent". It is
    // appended ONLY when present so that an artifact without one keeps exactly
    // the digest it had before the field existed: adding the field re-sends
    // nothing already in an outbox.
    if let Some(ex) = example.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(normalize_content(ex));
    }
    content_hash(&parts.join("\u{1f}"))
}

/// An artifact contributed / published to a Dōjō — a flattened snapshot
/// carrying its type-specific payload. The artifact analogue of
/// [`PublishedRule`]. Server-assigned identity (`id`, `seq`) and
/// downstream telemetry are not part of the contribution snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublishedArtifact {
    /// Content signature (see [`artifact_signature`]).
    pub signature: String,
    /// Discovery-path key of the destination tenant Dōjō
    /// (`"<origin>/<org>[/<dojo>]"`).
    pub tenant_key: String,
    pub kind: ArtifactKind,
    pub title: String,
    pub body: String,
    /// A synthetic illustration of `body` — invented to be shaped like the
    /// situation the lesson came from while containing none of it. `None` when
    /// the contributor's generalisation produced no example; it is an
    /// illustration, never a requirement, and is never minted to fill the gap.
    /// Confidentiality-checked on the publish path exactly like `title`/`body`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub example: Option<String>,
    pub payload: ArtifactPayload,
    #[serde(default)]
    pub scope: ArtifactScope,
    pub attribution: Attribution,
    /// Contributor user id, or `None` when anonymised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contributed_by: Option<String>,
    /// RFC 3339 timestamp, set once published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
}

impl PublishedArtifact {
    /// Compute the signature from the current title / body / example / payload.
    pub fn compute_signature(&self) -> String {
        artifact_signature(
            self.kind,
            &self.title,
            &self.body,
            self.example.as_deref(),
            &self.payload,
        )
    }

    /// Whether the declared `kind` agrees with the payload's tag.
    pub fn kind_matches_payload(&self) -> bool {
        self.kind == self.payload.kind()
    }
}

/// Canonical identity a Dōjō assigns on publish. The artifact analogue of
/// [`PublishResponse`] (artifacts have no version column, so no
/// `version` field). `seq` is the federation cursor value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishArtifactResponse {
    pub id: String,
    pub seq: i64,
}

/// An artifact as returned by a pull — the snapshot plus Dōjō identity and
/// lifecycle state. The artifact analogue of [`PulledRule`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PulledArtifact {
    pub id: String,
    pub seq: i64,
    pub status: ArtifactStatus,
    #[serde(flatten)]
    pub artifact: PublishedArtifact,
}

/// Response to a pull: the delta artifacts plus the new cursor to persist. The
/// artifact analogue of [`PullResponse`] — `seq`-cursor pagination so C7
/// resumes gap-free from the last seen `seq`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactPullResponse {
    pub artifacts: Vec<PulledArtifact>,
    pub cursor: i64,
}

// ---------------------------------------------------------------------------
// Reference contract (#19): canonical workspace/repo/issue references that
// sibling sensei-family daemons (relay) consume instead of reading
// sensei-owned tables. `repo_key` (`host/org/repo`) is the stable repo
// identity; uuids travel as strings, like `PublishResponse.id`.
// ---------------------------------------------------------------------------

/// A canonical repository reference: `repo_key` is the identity (stable
/// across clones/machines), the ids locate the sensei-owned rows, and
/// `workspace_name` is a display snapshot (mutable — never an identity).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRef {
    /// Normalized `host/org/repo`, lowercased (e.g. `github.com/sensei-hq/sensei-core`).
    pub repo_key: String,
    /// `sensei.repositories.id` (uuid as string).
    pub repository_id: String,
    /// `sensei.workspaces.id` (uuid as string).
    pub workspace_id: String,
    /// Display snapshot of the workspace name.
    pub workspace_name: String,
    /// Repository display name (usually the repo basename).
    pub name: String,
    /// A representative raw remote URL, when one is known.
    pub remote_url: Option<String>,
}

/// A normalized tracker issue reference. `provider` is the tracker
/// `kind` (`github` | `gitlab` | `jira`); `external_id` is the
/// provider's id as a string; `key` is the display key (`org/repo#n`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueRef {
    /// `sensei.tracker_tasks.id` (uuid as string).
    pub id: String,
    pub provider: String,
    pub external_id: String,
    pub key: String,
    pub title: String,
    pub state: IssueState,
    pub url: String,
    /// The `repo_key` this issue belongs to (`host/org/repo`).
    pub repo_key: String,
}

/// Open/closed, normalized from the provider-native status by the
/// producer (sensei). The tracker `status_category` vocabulary is
/// `new | indeterminate | done | undefined` across providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueState {
    Open,
    Closed,
}

impl IssueState {
    /// Map a tracker `status_category` onto open/closed. `undefined`
    /// and anything unrecognized map to `None` — the caller decides
    /// what an unmapped issue means; the contract never guesses.
    pub fn from_status_category(category: &str) -> Option<Self> {
        match category {
            "done" => Some(Self::Closed),
            "new" | "indeterminate" => Some(Self::Open),
            _ => None,
        }
    }
}

/// One dōjō-detected workspace suggestion group (#19 phase 2.3):
/// repositories of one forge owner the caller actively worked in,
/// not already placed in a workspace. Produced dojo-side
/// (`dojo.my_suggested_groups`), carried to the daemon by
/// `GET /v1/you/suggestions`, and persisted locally as a proposal
/// the user accepts or dismisses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestionGroup {
    /// Forge owner/org the repositories belong to (second segment of
    /// each repo_key).
    pub owner: String,
    /// Forge provider vocabulary (`github`, …).
    pub provider: String,
    /// Normalized repo_keys (`host/org/repo`), sorted.
    pub repo_keys: Vec<String>,
    /// How many of `repo_keys` carry the caller's recent activity.
    pub active_repos: u32,
    /// RFC3339 instant of the most recent activity in the group.
    pub last_activity_at: Option<String>,
}

impl SuggestionGroup {
    /// Stable dedup key (sha256 hex) over provider, owner, and the
    /// sorted repo_keys — the same group fetched twice signs identically
    /// regardless of member order, so a decided proposal is never
    /// resurrected by a later fetch.
    pub fn signature(&self) -> String {
        let mut keys = self.repo_keys.clone();
        keys.sort();
        let mut h = Sha256::new();
        h.update(self.provider.as_bytes());
        h.update(b"\n");
        h.update(self.owner.as_bytes());
        for key in &keys {
            h.update(b"\n");
            h.update(key.as_bytes());
        }
        format!("{:x}", h.finalize())
    }
}

#[cfg(test)]
mod reference_contract_tests {
    use super::{IssueRef, IssueState, RepoRef};

    #[test]
    fn repo_ref_wire_carries_repo_key_identity() {
        let r = RepoRef {
            repo_key: "github.com/sensei-hq/sensei-core".into(),
            repository_id: "11111111-2222-3333-4444-555555555555".into(),
            workspace_id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
            workspace_name: "sensei".into(),
            name: "sensei-core".into(),
            remote_url: Some("git@github.com:sensei-hq/sensei-core.git".into()),
        };
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["repo_key"], "github.com/sensei-hq/sensei-core");
        assert_eq!(v["workspace_id"], "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
        let back: RepoRef = serde_json::from_value(v).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn issue_state_spelling_and_category_mapping() {
        assert_eq!(serde_json::to_value(IssueState::Open).unwrap(), "open");
        assert_eq!(serde_json::to_value(IssueState::Closed).unwrap(), "closed");
        assert_eq!(IssueState::from_status_category("done"), Some(IssueState::Closed));
        assert_eq!(IssueState::from_status_category("new"), Some(IssueState::Open));
        assert_eq!(IssueState::from_status_category("indeterminate"), Some(IssueState::Open));
        assert_eq!(IssueState::from_status_category("undefined"), None);
        assert_eq!(IssueState::from_status_category("bogus"), None);
    }

    #[test]
    fn issue_ref_round_trip() {
        let issue = IssueRef {
            id: "id-1".into(),
            provider: "github".into(),
            external_id: "123".into(),
            key: "sensei-hq/sensei-core#123".into(),
            title: "Fix the thing".into(),
            state: IssueState::Open,
            url: "https://github.com/sensei-hq/sensei-core/issues/123".into(),
            repo_key: "github.com/sensei-hq/sensei-core".into(),
        };
        let json = serde_json::to_string(&issue).unwrap();
        let back: IssueRef = serde_json::from_str(&json).unwrap();
        assert_eq!(back, issue);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_payload(kind: ArtifactKind) -> ArtifactPayload {
        match kind {
            ArtifactKind::Principle => ArtifactPayload::Principle(PrinciplePayload {
                rationale: Some("keeps the system honest".into()),
            }),
            ArtifactKind::Pattern => ArtifactPayload::Pattern(PatternPayload {
                family: PatternFamily::Design,
                pattern_id: Some("codebase.adapter".into()),
                ftr_delta_observed: Some(0.07),
            }),
            ArtifactKind::Prompt => {
                ArtifactPayload::Prompt(PromptPayload { prompt_kind: PromptKind::Persona })
            }
            ArtifactKind::Guard => ArtifactPayload::Guard(GuardPayload {
                check: "no unwrap in library code".into(),
                tool: Some("clippy".into()),
            }),
            ArtifactKind::Skill => ArtifactPayload::Skill(SkillPayload {
                name: "extract-docs".into(),
                description: Some("generate docstrings".into()),
                manifest: json!({ "steps": ["map", "write"] }),
            }),
            ArtifactKind::Agent => ArtifactPayload::Agent(AgentPayload {
                name: "sensei-analyst".into(),
                description: Some("problem analysis".into()),
                tools: vec!["Read".into(), "Grep".into()],
                agent_scope: Some("analysis".into()),
            }),
        }
    }

    fn sample_artifact(kind: ArtifactKind) -> PublishedArtifact {
        let payload = sample_payload(kind);
        let title = "title".to_string();
        let body = "body".to_string();
        PublishedArtifact {
            signature: artifact_signature(kind, &title, &body, None, &payload),
            tenant_key: "github/sensei-hq".into(),
            kind,
            title,
            body,
            example: None,
            payload,
            scope: ArtifactScope { stack: Some("rust".into()), ..Default::default() },
            attribution: Attribution {
                mode: AttributionMode::Named,
                author: Some("dev".into()),
                org: Some("sensei-hq".into()),
                anonymous_id: None,
            },
            contributed_by: Some("dev".into()),
            published_at: Some("2026-07-08T00:00:00Z".into()),
        }
    }

    // ---- the scope tag says workspace (#307 R3b, D16) -------------------

    #[test]
    fn artifact_scope_tags_a_workspace_under_workspace_never_project() {
        let scope = ArtifactScope { workspace: Some("ledger".into()), ..Default::default() };
        let v = serde_json::to_value(&scope).unwrap();
        assert_eq!(v, json!({ "workspace": "ledger" }));
        let back: ArtifactScope = serde_json::from_value(json!({ "workspace": "ledger" })).unwrap();
        assert_eq!(back, scope);
    }

    // ---- kind <-> DB enum string mapping -------------------------------

    #[test]
    fn artifact_kind_db_strings_match_ddl() {
        // MUST match enum/dojo/artifact_kind.ddl exactly.
        let expected = ["principle", "pattern", "prompt", "guard", "skill", "agent"];
        let got: Vec<&str> = ArtifactKind::ALL.iter().map(|k| k.as_db_str()).collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn artifact_kind_db_str_round_trips() {
        for k in ArtifactKind::ALL {
            assert_eq!(ArtifactKind::from_db_str(k.as_db_str()), Some(k));
        }
        assert_eq!(ArtifactKind::from_db_str("nope"), None);
    }

    #[test]
    fn artifact_kind_serde_matches_db_str() {
        for k in ArtifactKind::ALL {
            let json = serde_json::to_string(&k).unwrap();
            assert_eq!(json, format!("\"{}\"", k.as_db_str()));
        }
    }

    #[test]
    fn artifact_status_db_strings_match_ddl() {
        let expected = ["submitted", "published", "archived"];
        let got: Vec<&str> = ArtifactStatus::ALL.iter().map(|s| s.as_db_str()).collect();
        assert_eq!(got, expected);
        for s in ArtifactStatus::ALL {
            assert_eq!(ArtifactStatus::from_db_str(s.as_db_str()), Some(s));
        }
    }

    #[test]
    fn attribution_mode_db_strings_match_ddl() {
        let expected = ["named", "anonymous"];
        let got: Vec<&str> = AttributionMode::ALL.iter().map(|m| m.as_db_str()).collect();
        assert_eq!(got, expected);
        for m in AttributionMode::ALL {
            assert_eq!(AttributionMode::from_db_str(m.as_db_str()), Some(m));
        }
    }

    // ---- payload serde round-trips (one per kind) ----------------------

    #[test]
    fn payload_round_trips_for_every_kind() {
        for kind in ArtifactKind::ALL {
            let payload = sample_payload(kind);
            assert_eq!(payload.kind(), kind);
            let json = serde_json::to_string(&payload).unwrap();
            let back: ArtifactPayload = serde_json::from_str(&json).unwrap();
            assert_eq!(back, payload, "round-trip mismatch for {kind:?}");
            // Internally tagged on `kind` matching the DB enum string.
            let value: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(value["kind"], json!(kind.as_db_str()));
        }
    }

    #[test]
    fn published_artifact_round_trips_for_every_kind() {
        for kind in ArtifactKind::ALL {
            let artifact = sample_artifact(kind);
            assert!(artifact.kind_matches_payload());
            let json = serde_json::to_string(&artifact).unwrap();
            let back: PublishedArtifact = serde_json::from_str(&json).unwrap();
            assert_eq!(back, artifact, "envelope round-trip mismatch for {kind:?}");
        }
    }

    /// A dōjō has no engagements (D34): the snapshot carries none, and one an
    /// older dōjō still sends on a pull is ignored rather than refused.
    #[test]
    fn published_artifact_carries_no_engagement() {
        let artifact = sample_artifact(ArtifactKind::Principle);
        let mut value = serde_json::to_value(&artifact).unwrap();
        assert!(value.get("engagement_id").is_none());
        value["engagement_id"] = serde_json::json!("e1");
        let back: PublishedArtifact = serde_json::from_value(value).unwrap();
        assert_eq!(back, artifact);
        assert!(serde_json::to_value(&back).unwrap().get("engagement_id").is_none());
    }

    #[test]
    fn pull_response_round_trips_with_cursor() {
        let artifact = sample_artifact(ArtifactKind::Guard);
        let resp = ArtifactPullResponse {
            artifacts: vec![PulledArtifact {
                id: "11111111-1111-1111-1111-111111111111".into(),
                seq: 42,
                status: ArtifactStatus::Published,
                artifact: artifact.clone(),
            }],
            cursor: 42,
        };
        let json = serde_json::to_string(&resp).unwrap();
        let back: ArtifactPullResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(back, resp);
        assert_eq!(back.cursor, 42);
        // The pulled row flattens the envelope (id/seq/status alongside fields).
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["artifacts"][0]["seq"], json!(42));
        assert_eq!(value["artifacts"][0]["status"], json!("published"));
        assert_eq!(value["artifacts"][0]["kind"], json!("guard"));
    }

    #[test]
    fn publish_response_round_trips() {
        let resp =
            PublishArtifactResponse { id: "22222222-2222-2222-2222-222222222222".into(), seq: 7 };
        let json = serde_json::to_string(&resp).unwrap();
        let back: PublishArtifactResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(back, resp);
    }

    // ---- signature determinism + insensitivity (mirrors the rules content_hash) --

    #[test]
    fn signature_is_deterministic_and_sha256_hex() {
        let payload = sample_payload(ArtifactKind::Principle);
        let a = artifact_signature(ArtifactKind::Principle, "Title", "Body", None, &payload);
        let b = artifact_signature(ArtifactKind::Principle, "Title", "Body", None, &payload);
        assert_eq!(a, b);
        assert_eq!(a.len(), 64); // sha256 hex, same as the rules content_hash
    }

    #[test]
    fn suggestion_group_signature_is_order_insensitive_and_scoped() {
        let group = |keys: Vec<&str>, owner: &str| SuggestionGroup {
            owner: owner.to_string(),
            provider: "github".to_string(),
            repo_keys: keys.iter().map(|k| k.to_string()).collect(),
            active_repos: 2,
            last_activity_at: None,
        };
        let a = group(vec!["github.com/acme/api", "github.com/acme/web"], "acme");
        let b = group(vec!["github.com/acme/web", "github.com/acme/api"], "acme");
        assert_eq!(a.signature(), b.signature(), "member order must not matter");
        assert_eq!(a.signature().len(), 64);
        let other_owner = group(vec!["github.com/acme/api", "github.com/acme/web"], "beta");
        assert_ne!(a.signature(), other_owner.signature());
        let other_members = group(vec!["github.com/acme/api"], "acme");
        assert_ne!(a.signature(), other_members.signature());
        // Wire shape round-trips (the daemon parses the dojo's JSON).
        let wire = serde_json::to_value(&a).unwrap();
        let back: SuggestionGroup = serde_json::from_value(wire).unwrap();
        assert_eq!(back, a);
    }

    #[test]
    fn signature_is_whitespace_and_case_insensitive() {
        // Mirrors the rules content_hash test: differing only by
        // surrounding whitespace / case yields the same signature.
        let payload = sample_payload(ArtifactKind::Guard);
        let a =
            artifact_signature(ArtifactKind::Guard, "  Use TDD  ", "  Always.  ", None, &payload);
        let b = artifact_signature(ArtifactKind::Guard, "use tdd", "always.", None, &payload);
        assert_eq!(a, b);
    }

    #[test]
    fn signature_is_payload_key_order_insensitive() {
        // Two skill payloads whose manifest objects differ only in key order
        // must share a signature (canonical_json sorts keys).
        let p1 = ArtifactPayload::Skill(SkillPayload {
            name: "s".into(),
            description: None,
            manifest: json!({ "a": 1, "b": 2 }),
        });
        let p2 = ArtifactPayload::Skill(SkillPayload {
            name: "s".into(),
            description: None,
            manifest: json!({ "b": 2, "a": 1 }),
        });
        let a = artifact_signature(ArtifactKind::Skill, "t", "b", None, &p1);
        let b = artifact_signature(ArtifactKind::Skill, "t", "b", None, &p2);
        assert_eq!(a, b);
    }

    #[test]
    fn signature_differs_for_different_content() {
        let payload = sample_payload(ArtifactKind::Prompt);
        let a = artifact_signature(ArtifactKind::Prompt, "one", "body", None, &payload);
        let b = artifact_signature(ArtifactKind::Prompt, "two", "body", None, &payload);
        assert_ne!(a, b);
    }

    #[test]
    fn signature_differs_by_kind() {
        // Same title/body but different kind → different signature (kind is
        // part of the canonical form, and each kind carries a distinct payload).
        let a = artifact_signature(
            ArtifactKind::Principle,
            "t",
            "b",
            None,
            &sample_payload(ArtifactKind::Principle),
        );
        let b = artifact_signature(
            ArtifactKind::Pattern,
            "t",
            "b",
            None,
            &sample_payload(ArtifactKind::Pattern),
        );
        assert_ne!(a, b);
    }

    #[test]
    fn compute_signature_matches_free_function() {
        let artifact = sample_artifact(ArtifactKind::Agent);
        assert_eq!(
            artifact.compute_signature(),
            artifact_signature(
                artifact.kind,
                &artifact.title,
                &artifact.body,
                artifact.example.as_deref(),
                &artifact.payload,
            )
        );
    }

    // ---- the synthetic example is content, so it is part of the signature ----

    #[test]
    fn signature_changes_when_the_example_changes() {
        // The outbox dedups on the signature. If the example were outside it, a
        // regenerated illustration would be judged "already sent" and never ship.
        let payload = sample_payload(ArtifactKind::Principle);
        let a = artifact_signature(
            ArtifactKind::Principle,
            "t",
            "b",
            Some("a team ships on red"),
            &payload,
        );
        let b = artifact_signature(
            ArtifactKind::Principle,
            "t",
            "b",
            Some("a team ships on green"),
            &payload,
        );
        assert_ne!(a, b, "a different example is different content");
    }

    #[test]
    fn an_absent_example_hashes_exactly_as_before_examples_existed() {
        // Backward compatibility with outbox rows already keyed by signature: an
        // artifact with no example must keep the digest it had when the field did
        // not exist, so adding the field re-sends nothing.
        let payload = sample_payload(ArtifactKind::Principle);
        let none = artifact_signature(ArtifactKind::Principle, "t", "b", None, &payload);
        // The pre-example canonical form: kind ⧉ title ⧉ body ⧉ payload.
        let legacy = content_hash(
            &[
                normalize_content(ArtifactKind::Principle.as_db_str()),
                normalize_content("t"),
                normalize_content("b"),
                normalize_content(&canonical_json(
                    &serde_json::to_value(&payload).expect("payload serialises"),
                )),
            ]
            .join("\u{1f}"),
        );
        assert_eq!(none, legacy, "no example → the historical digest");
        // A blank example is the same as none — never a distinct artifact.
        assert_eq!(
            artifact_signature(ArtifactKind::Principle, "t", "b", Some("   "), &payload),
            none,
        );
        assert_ne!(
            artifact_signature(ArtifactKind::Principle, "t", "b", Some("x"), &payload),
            none,
            "adding an example does change the digest",
        );
    }

    #[test]
    fn example_survives_the_artifact_wire_roundtrip_and_is_optional() {
        let mut artifact = sample_artifact(ArtifactKind::Principle);
        artifact.example = Some("A team gates merges on a green pipeline.".into());
        let wire = serde_json::to_string(&artifact).expect("serialises");
        let back: PublishedArtifact = serde_json::from_str(&wire).expect("deserialises");
        assert_eq!(back, artifact);
        assert_eq!(back.example.as_deref(), Some("A team gates merges on a green pipeline."));

        // A peer that predates the field still parses, and an absent example is
        // omitted from the wire rather than sent as an explicit null.
        let none = sample_artifact(ArtifactKind::Principle);
        let wire = serde_json::to_value(&none).expect("serialises");
        assert!(wire.get("example").is_none(), "absent example is omitted: {wire}");
        let back: PublishedArtifact = serde_json::from_value(wire).expect("deserialises");
        assert_eq!(back.example, None);
    }

    // ---- rules wire contract (folded in from the former protocol crate) --

    #[test]
    fn content_hash_matches_governance_normalization() {
        // governance.rs dedups on `content.trim().to_lowercase()`.
        // Same logical content (differing only by surrounding ws / case) → same hash.
        let a = content_hash("  Use TDD always.  ");
        let b = content_hash("use tdd always.");
        assert_eq!(a, b);
        assert_eq!(a.len(), 64); // sha256 hex
    }

    #[test]
    fn content_hash_differs_for_different_content() {
        assert_ne!(content_hash("rule one"), content_hash("rule two"));
    }

    #[test]
    fn published_rule_round_trips() {
        let r = PublishedRule {
            content_hash: content_hash("x"),
            scope_key: "organization".into(),
            namespace_slug: "sensei-hq".into(),
            namespace_name: "Sensei HQ".into(),
            rule_type: "convention".into(),
            title: "t".into(),
            content: "x".into(),
            impact: None,
            enforcement: "mandatory".into(),
            origin_repo: Some("sensei/daemon".into()),
            published_by: "dev".into(),
            published_at: "2026-06-11T00:00:00Z".into(),
        };
        let json = serde_json::to_string(&r).unwrap();
        let back: PublishedRule = serde_json::from_str(&json).unwrap();
        assert_eq!(back.namespace_slug, "sensei-hq");
        assert_eq!(back.enforcement, "mandatory");
    }
}
