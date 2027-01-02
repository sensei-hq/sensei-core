//! Tracker's pure half: the adapter contract, the board, task and link types,
//! and the pure helpers. Every network call and store read is in
//! [`crate::tracker`].

pub mod graphql;
pub mod http;
pub mod link;
pub mod sprint;
pub mod status;
pub mod ticket;
pub mod usage;
use std::collections::HashMap;

/// Which tracker a connection speaks to — the `sensei.tracker_kind` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackerKind {
    Jira,
    Gitlab,
    Github,
    Linear,
}

impl TrackerKind {
    /// What this kind's adapter supports beyond sync (§G8). The one table:
    /// an adapter reports its kind's row.
    pub fn capabilities(self) -> Capabilities {
        match self {
            TrackerKind::Jira => Capabilities { history: true, comment: true, fields: true },
            TrackerKind::Gitlab | TrackerKind::Github | TrackerKind::Linear => {
                Capabilities { history: false, comment: true, fields: false }
            }
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TrackerKind::Jira => "jira",
            TrackerKind::Gitlab => "gitlab",
            TrackerKind::Github => "github",
            TrackerKind::Linear => "linear",
        }
    }
    pub fn parse(s: &str) -> Option<TrackerKind> {
        match s {
            "jira" => Some(TrackerKind::Jira),
            "gitlab" => Some(TrackerKind::Gitlab),
            "github" => Some(TrackerKind::Github),
            "linear" => Some(TrackerKind::Linear),
            _ => None,
        }
    }
}

/// On the wire a kind is its `sensei.tracker_kind` label.
impl serde::Serialize for TrackerKind {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

/// What a tracker's board serves in its workspace — the `sensei.tracker_level`
/// enum (D40, `docs/spec/tracker-levels.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackerLevel {
    Epic,
    Sprint,
    Task,
}

impl TrackerLevel {
    /// In the enum's declared order, which is also the order trackers list in.
    pub const ALL: [TrackerLevel; 3] =
        [TrackerLevel::Epic, TrackerLevel::Sprint, TrackerLevel::Task];

    pub fn as_str(self) -> &'static str {
        match self {
            TrackerLevel::Epic => "epic",
            TrackerLevel::Sprint => "sprint",
            TrackerLevel::Task => "task",
        }
    }
    pub fn parse(s: &str) -> Option<TrackerLevel> {
        TrackerLevel::ALL.into_iter().find(|l| l.as_str() == s)
    }
}

/// An API token. Its `Debug` never prints the value, so a token cannot reach a
/// log line through `{:?}` on any struct that carries it.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiToken(pub String);

impl std::fmt::Debug for ApiToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiToken(***)")
    }
}

/// A person's id at the provider (Jira: `accountId`). Its `Debug` never prints
/// the value, so an id cannot reach a log line through `{:?}` on any struct that
/// carries it.
#[derive(Clone, PartialEq, Eq)]
pub struct AccountRef(String);

impl AccountRef {
    pub fn new(id: impl Into<String>) -> Self {
        AccountRef(id.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for AccountRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccountRef(***)")
    }
}

/// Why a tracker has no owner on record — the `sensei.tracker_owner_state` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackerOwnerState {
    Unknown,
    NotAPerson,
}

impl TrackerOwnerState {
    /// In the enum's declared order.
    pub const ALL: [TrackerOwnerState; 2] =
        [TrackerOwnerState::Unknown, TrackerOwnerState::NotAPerson];

    pub fn as_str(self) -> &'static str {
        match self {
            TrackerOwnerState::Unknown => "unknown",
            TrackerOwnerState::NotAPerson => "not_a_person",
        }
    }
    pub fn parse(s: &str) -> Option<TrackerOwnerState> {
        TrackerOwnerState::ALL.into_iter().find(|o| o.as_str() == s)
    }
}

/// Who the token belongs to (spec W1): only a `Person` can be an assignee.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerLookup {
    Person(AccountRef),
    NotAPerson,
    Unknown,
}

impl OwnerLookup {
    /// The `(owner_ref, owner_state)` a tracker row stores for this lookup.
    pub fn columns(&self) -> (Option<&str>, Option<TrackerOwnerState>) {
        match self {
            OwnerLookup::Person(r) => (Some(r.as_str()), None),
            OwnerLookup::NotAPerson => (None, Some(TrackerOwnerState::NotAPerson)),
            OwnerLookup::Unknown => (None, Some(TrackerOwnerState::Unknown)),
        }
    }
}

/// Whether a sync looks the owner up before fetching (W1 backfill): no owner on
/// record, and not already known to be an app account.
pub fn needs_owner_backfill(owner_ref: Option<&str>, owner_state: Option<&str>) -> bool {
    owner_ref.is_none() && owner_state != Some(TrackerOwnerState::NotAPerson.as_str())
}

/// What an adapter can do beyond sync (§G8). Guards read this, never the kind's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// It reads ticket history (S4): the history task and the SDLC figures built on it.
    pub history: bool,
    /// It writes the write-back comment to tickets (W5; tracker-forge-comment-writeback F1).
    pub comment: bool,
    /// It writes figures into mapped ticket fields (W6, W7).
    pub fields: bool,
}

/// A ticket as the comment methods address it: its id, and its stored key (a forge
/// addresses comments by project and number, which only the key carries; F2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskRef<'a> {
    pub external_id: &'a str,
    pub key: &'a str,
}

/// Who can see a ticket's repository or project (tracker-forge-comment-writeback F7):
/// sensei comments only where it is `Private`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    Private,
    /// Public, internal, or a visibility the provider did not state.
    Visible,
}

/// Pure: a plain decimal id of 1–18 digits, the only id shape that reaches a request
/// path (W10).
pub fn is_numeric_id(id: &str) -> bool {
    (1..=18).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

/// How the shared transport authenticates, chosen by the adapter.
#[derive(Clone, PartialEq, Eq)]
pub enum AuthScheme {
    Basic {
        user: String,
        token: ApiToken,
    },
    /// The token as the whole value of one header (GitLab: `PRIVATE-TOKEN`, §G2).
    Header {
        name: &'static str,
        token: ApiToken,
    },
}

impl std::fmt::Debug for AuthScheme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthScheme::Basic { user, .. } => write!(f, "Basic({user}, ***)"),
            AuthScheme::Header { name, .. } => write!(f, "Header({name}, ***)"),
        }
    }
}

/// Read access to a tracker's API: GET, plus validated GraphQL queries (spec
/// tracker-github §H2). No other verb can be sent, and a GraphQL document is
/// proved to be a single `query` before it can be built.
#[async_trait::async_trait]
pub trait GetTransport: Send + Sync {
    async fn get_json(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<serde_json::Value, TrackerError>;

    /// A GraphQL read: the response's `data`, or its error (§H2.3). A transport not
    /// built for GraphQL refuses, sending nothing.
    async fn graphql(&self, _q: &graphql::GraphqlQuery) -> Result<serde_json::Value, TrackerError> {
        Err(TrackerError::UnsupportedTracker)
    }
}

/// The verbs a write may use (spec W10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WriteMethod {
    Post,
    Put,
    /// GitHub edits a comment with PATCH (tracker-forge-comment-writeback F3).
    Patch,
}

/// Write access to a tracker's API, held only by the write-back pass (W10).
#[async_trait::async_trait]
pub trait WriteTransport: Send + Sync {
    async fn send_json(
        &self,
        method: WriteMethod,
        path: &str,
        query: &[(&str, String)],
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, TrackerError>;
}

/// One mapped field's value as written (spec W3): an integer, a 2-dp decimal, or
/// `null`, which clears the field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue {
    Int(i64),
    Dec(String),
    Null,
}

impl FieldValue {
    /// The JSON a field write sends.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            FieldValue::Int(n) => serde_json::Value::from(*n),
            FieldValue::Dec(d) => {
                d.parse::<f64>().map_or(serde_json::Value::Null, serde_json::Value::from)
            }
            FieldValue::Null => serde_json::Value::Null,
        }
    }
    /// The canonical text the hash covers (`null` for no value).
    pub fn canonical(&self) -> String {
        match self {
            FieldValue::Int(n) => n.to_string(),
            FieldValue::Dec(d) => d.clone(),
            FieldValue::Null => "null".to_string(),
        }
    }
}

/// What the tracker says about a field a mapping names (W7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldCheck {
    pub field_ref: String,
    pub exists: bool,
    pub numeric: bool,
}

/// Validated connect input, in canonical form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectParams {
    pub base_url: String,
    pub board_ref: String,
    pub account: String,
    pub token: ApiToken,
    pub project_key: Option<String>,
    /// The sprint field the user named at connect (GitHub's `iteration_field`,
    /// tracker-github §H1); `None` for Jira and GitLab.
    pub sprint_field: Option<String>,
}

/// Why connect input was refused before any network call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamError {
    InvalidBaseUrl,
    EmailRequired,
    TokenRequired,
    /// The typed confirmation of a self-managed host is missing or differs (§G5.2).
    HostNotConfirmed,
}

impl ParamError {
    pub fn code(self) -> &'static str {
        match self {
            ParamError::InvalidBaseUrl => "invalid_base_url",
            ParamError::EmailRequired => "email_required",
            ParamError::TokenRequired => "token_required",
            ParamError::HostNotConfirmed => "host_not_confirmed",
        }
    }
}

/// What `validate` learns about the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validated {
    pub external_scope: String,
    pub board_name: String,
    /// Who the token belongs to (W1).
    pub owner: OwnerLookup,
    /// The account the provider names for the token, replacing the connect body's
    /// (GitLab: `/user`'s username). `None` keeps the body's (Jira's email).
    pub account: Option<String>,
    /// The board's stable identity, replacing the typed one (GitLab: `project:<id>`,
    /// so a rename can never connect one board twice). `None` keeps the typed one.
    pub board_ref: Option<String>,
    /// Settings stored with the row beside `board_name` (no secrets).
    pub params: serde_json::Map<String, serde_json::Value>,
}

/// Why `validate` refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidateError {
    Tracker(TrackerError),
    BoardNotFound,
    BoardProjectMismatch,
    /// The board has several sprint fields and none was named, or the named one
    /// does not exist: the names to choose from, in the board's order
    /// (tracker-github §H1 validate 3).
    IterationFieldAmbiguous(Vec<String>),
}

/// The board a sync fetches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardScope {
    pub base_url: String,
    pub board_ref: String,
    /// The tracker row's stored `params`; an adapter reads only its own keys
    /// (GitHub: `iteration_field`, tracker-github §H3.2).
    pub params: serde_json::Value,
}

/// One sprint as the provider reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct SprintRow {
    pub external_id: String,
    pub seq: i64,
    pub name: String,
    pub state: sprint::SprintState,
    pub start_at: Option<chrono::DateTime<chrono::Utc>>,
    pub end_at: Option<chrono::DateTime<chrono::Utc>>,
    pub complete_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// One ticket as the provider reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskRow {
    pub external_id: String,
    pub key: String,
    pub scope: Option<String>,
    pub summary: Option<String>,
    pub issue_type: Option<String>,
    pub status: Option<String>,
    /// Compared with the tracker's owner on apply (W1), never stored.
    pub assignee: Option<AccountRef>,
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
    pub updated_at: Option<chrono::DateTime<chrono::Utc>>,
    /// `new`, `indeterminate`, `done` or `undefined`; anything else is `None`.
    pub status_category: Option<String>,
    /// The story points as text (S4). `None` when the board's estimation field was
    /// not asked for, so the stored value stays; `Some(None)` when it was asked and
    /// the ticket has none.
    pub points: Option<Option<String>>,
}

/// A complete, all-or-nothing read of a board.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// The board's display name, refreshed on every sync.
    pub board_name: Option<String>,
    pub sprints: Vec<SprintRow>,
    pub tasks: Vec<TaskRow>,
    /// Per sprint `external_id`: its members' `external_id`s, or `None` when the
    /// adapter skipped an immutable (already-fetched closed) sprint.
    pub members: Vec<(String, Option<Vec<String>>)>,
    /// The estimation field this snapshot read points under (S4, A6): its id, or
    /// `none` when it cleared them; `None` when it asked for no points.
    pub points_field: Option<String>,
    /// Settings this sync learned (GitLab: the current `full_path`, the sprint
    /// source), merged into the row's `params` beside `board_name`.
    pub params_extra: serde_json::Map<String, serde_json::Value>,
}

/// What the previous sync stored, so an adapter can skip immutable data.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrevState {
    /// Sprint `external_id` → the state it had when its members were last fetched.
    pub members_fetched_state: HashMap<String, Option<sprint::SprintState>>,
    /// The board's story-point field, as the history task last learned it (S4).
    pub estimation: Estimation,
}

/// How a board estimates, as far as sensei knows (spec tracker-sdlc-metrics S4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Estimation {
    /// The history task has not read the board's configuration yet.
    #[default]
    NotLearned,
    /// By issue count, or not at all.
    NoField,
    /// This field holds story points.
    Field(String),
}

/// What the history task learns of a board before reading changelogs (S4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardTerms {
    pub estimation_field: Option<String>,
    pub sprint_field: Option<String>,
    /// `(status id, name, category)`.
    pub statuses: Vec<(String, String, String)>,
}

/// One changelog entry sensei keeps (S4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRow {
    pub change_id: String,
    /// `sprint`, `status` or `estimate` (`sensei.tracked_change_field`).
    pub field: &'static str,
    pub at: chrono::DateTime<chrono::Utc>,
    pub from_value: Option<String>,
    pub to_value: Option<String>,
}

/// Where a session's reference to a ticket was found (`sensei.link_source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LinkSource {
    Branch,
    Prompt,
    /// The assistant fetched the ticket through Sensei (`get_ticket`, D63): the
    /// start of work on it. Written by the fetch, never by a sync relink.
    Fetch,
}

impl LinkSource {
    pub fn as_str(self) -> &'static str {
        match self {
            LinkSource::Branch => "branch",
            LinkSource::Prompt => "prompt",
            LinkSource::Fetch => "fetch",
        }
    }
}

/// One candidate session's text, as matching needs it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionText {
    pub session_id: uuid::Uuid,
    /// Distinct branches the session's turns ran on.
    pub branches: Vec<String>,
    /// Each turn's typed prompt (capped at 4 KB on read).
    pub prompts: Vec<String>,
    pub repo_key: Option<String>,
}

/// One key a ticket answers to (its current key, or a former one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownTask {
    pub external_id: String,
    pub key: String,
    pub scope: Option<String>,
    /// This is the task's current key (not a former one).
    pub current: bool,
}

/// Tickets fetched by key (R11), and their memberships of sprints:
/// `(sprint external id, task external id)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Discovered {
    pub tasks: Vec<TaskRow>,
    pub members: Vec<(String, String)>,
}

/// A session linked to a ticket, named by the ticket's provider id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub session_id: uuid::Uuid,
    pub task_external_id: String,
    pub source: LinkSource,
    pub matched_key: String,
    pub mentions: u32,
}

/// One tracker provider. All provider knowledge lives behind this trait; the
/// coordinator (`sync`, `connect`) is provider-neutral.
#[async_trait::async_trait]
pub trait TrackerAdapter: Send + Sync {
    fn kind(&self) -> TrackerKind;
    /// What this adapter supports beyond sync (§G8): its kind's.
    fn capabilities(&self) -> Capabilities {
        self.kind().capabilities()
    }
    /// Whether this adapter reads with GraphQL; only then may its transport POST to
    /// `/graphql` (tracker-github §H2.2).
    fn reads_graphql(&self) -> bool {
        false
    }
    /// Parse and canonicalise the connect body.
    fn connect_params(&self, body: &serde_json::Value) -> Result<ConnectParams, ParamError>;
    /// The auth scheme the transport uses for this account.
    fn auth(&self, account: &str, token: &ApiToken) -> AuthScheme;
    /// Who the token belongs to (W1).
    async fn owner(&self, t: &dyn GetTransport) -> Result<OwnerLookup, TrackerError>;
    /// The newest comment `owner` wrote as a write-back report on this ticket, if
    /// any: adopted instead of posting a second one (W5).
    async fn find_comment(
        &self,
        t: &dyn GetTransport,
        task: &TaskRef<'_>,
        owner: &AccountRef,
    ) -> Result<Option<String>, TrackerError>;
    /// Post the report as a new comment; its id.
    async fn create_comment(
        &self,
        w: &dyn WriteTransport,
        task: &TaskRef<'_>,
        report: &Report,
    ) -> Result<String, TrackerError>;
    /// Replace the comment's body with the report, without notifying watchers.
    async fn update_comment(
        &self,
        w: &dyn WriteTransport,
        task: &TaskRef<'_>,
        comment_ref: &str,
        report: &Report,
    ) -> Result<(), TrackerError>;
    /// Pure: the repository or project a ticket's visibility is read from, or `None`
    /// where the tracker has no such notion (Jira; F7). Tickets that share a key share
    /// one visibility read per pass.
    fn audience_key(&self, task: &TaskRef<'_>) -> Option<String>;
    /// Who can see the repository or project `audience_key` named (F7).
    async fn audience(
        &self,
        t: &dyn GetTransport,
        audience_key: &str,
    ) -> Result<Audience, TrackerError>;
    /// Pure: whether `field_ref` is a field id this tracker can write (W7).
    fn field_ref_shape(&self, field_ref: &str) -> bool;
    /// What the tracker says about each of these fields (W7).
    async fn check_fields(
        &self,
        t: &dyn GetTransport,
        field_refs: &[String],
    ) -> Result<Vec<FieldCheck>, TrackerError>;
    /// Whether any ticket on the board already has a value in this field (W7).
    async fn field_in_use(
        &self,
        t: &dyn GetTransport,
        board: &BoardScope,
        field_ref: &str,
    ) -> Result<bool, TrackerError>;
    /// Write these fields of the ticket in one request (W6); a `Null` clears one.
    async fn write_fields(
        &self,
        w: &dyn WriteTransport,
        task_external_id: &str,
        fields: &[(String, FieldValue)],
    ) -> Result<(), TrackerError>;
    /// Whether the ticket itself still exists (W5: which object a 404 meant).
    async fn issue_exists(
        &self,
        t: &dyn GetTransport,
        task: &TaskRef<'_>,
    ) -> Result<bool, TrackerError>;
    /// Prove the credential and the board.
    async fn validate(
        &self,
        t: &dyn GetTransport,
        p: &ConnectParams,
    ) -> Result<Validated, ValidateError>;
    /// Read the whole board. Any failed request fails the whole snapshot.
    async fn fetch_snapshot(
        &self,
        t: &dyn GetTransport,
        board: &BoardScope,
        prev: &PrevState,
    ) -> Result<Snapshot, TrackerError>;
    /// Pure: which known tickets this session's text refers to.
    fn match_links(&self, session: &SessionText, known: &[KnownTask]) -> Vec<Link>;
    /// R11: pure — keys in this session's text shaped like this board's tickets (a
    /// prefix the board already uses) that match no known ticket. Every key returned
    /// is in the adapter's validated key shape.
    fn unknown_keys(&self, session: &SessionText, known: &[KnownTask]) -> Vec<String>;
    /// R11: fetch these tickets, scoped to the board. A key the board does not have
    /// is absent from the result; a request the provider rejects is `BadRequest`.
    async fn fetch_tasks(
        &self,
        t: &dyn GetTransport,
        board: &BoardScope,
        keys: &[String],
    ) -> Result<Discovered, TrackerError>;

    /// S4: what the board estimates in, its site's Sprint field, and its statuses.
    /// Read by the history task, never by sync.
    async fn board_terms(
        &self,
        _t: &dyn GetTransport,
        _board: &BoardScope,
    ) -> Result<BoardTerms, TrackerError> {
        Err(TrackerError::NotFound)
    }

    /// S4: the changelog entries of one issue for these fields, every page.
    async fn changelog(
        &self,
        _t: &dyn GetTransport,
        _issue_external_id: &str,
        _sprint_field: Option<&str>,
        _estimation_field: Option<&str>,
    ) -> Result<Vec<ChangeRow>, TrackerError> {
        Err(TrackerError::NotFound)
    }
}

/// Why a tracker call failed — the fixed vocabulary persisted in
/// `sensei.trackers.last_error` (enum `sensei.tracker_error`) and returned by the
/// API. Never a raw error string: a transport error carries the URL, and a
/// response body can carry issue text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackerError {
    Unauthorized,
    Forbidden,
    NotFound,
    RateLimited,
    HttpError,
    Transport,
    Decode,
    Redirect,
    TokenMissing,
    CredentialStore,
    UnsupportedTracker,
    Db,
    BadRequest,
}

impl TrackerError {
    /// Every variant, for exhaustiveness checks against the DDL enum.
    #[cfg(any(test, feature = "test-support"))]
    pub const ALL: [TrackerError; 13] = [
        TrackerError::Unauthorized,
        TrackerError::Forbidden,
        TrackerError::NotFound,
        TrackerError::RateLimited,
        TrackerError::HttpError,
        TrackerError::Transport,
        TrackerError::Decode,
        TrackerError::Redirect,
        TrackerError::TokenMissing,
        TrackerError::CredentialStore,
        TrackerError::UnsupportedTracker,
        TrackerError::Db,
        TrackerError::BadRequest,
    ];

    /// The `sensei.tracker_error` enum label for this error.
    pub fn code(self) -> &'static str {
        match self {
            TrackerError::Unauthorized => "unauthorized",
            TrackerError::Forbidden => "forbidden",
            TrackerError::NotFound => "not_found",
            TrackerError::RateLimited => "rate_limited",
            TrackerError::HttpError => "http_error",
            TrackerError::Transport => "transport",
            TrackerError::Decode => "decode",
            TrackerError::Redirect => "redirect",
            TrackerError::TokenMissing => "token_missing",
            TrackerError::CredentialStore => "credential_store",
            TrackerError::UnsupportedTracker => "unsupported_tracker",
            TrackerError::Db => "db",
            TrackerError::BadRequest => "bad_request",
        }
    }
}

/// What the comment surface writes: a title and its lines, provider-neutral.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub title: String,
    pub lines: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// W10: only a plain decimal id of 1–18 digits reaches a request path, for every
    /// adapter (tracker-forge-comment-writeback F3).
    #[test]
    fn only_numeric_ids_reach_a_path() {
        for ok in ["1", "10001", "123456789012345678"] {
            assert!(is_numeric_id(ok), "{ok}");
        }
        for bad in ["", "1234567890123456789", "10001/../x", "1?x=1", "-1", "1 ", "AUTH-1", "１"] {
            assert!(!is_numeric_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_header_scheme_never_prints_its_token() {
        let auth = AuthScheme::Header {
            name: "PRIVATE-TOKEN",
            token: ApiToken("glpat-secret-value".into()),
        };
        let shown = format!("{auth:?}");
        assert!(!shown.contains("glpat-secret-value"), "{shown}");
        assert_eq!(shown, "Header(PRIVATE-TOKEN, ***)");
    }

    #[test]
    fn codes_are_snake_case_and_distinct() {
        let mut codes: Vec<&str> = TrackerError::ALL.iter().map(|e| e.code()).collect();
        assert!(codes.iter().all(|c| c.chars().all(|ch| ch.is_ascii_lowercase() || ch == '_')));
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), TrackerError::ALL.len());
    }

    #[test]
    fn an_owner_lookup_maps_onto_the_stored_columns() {
        let person = OwnerLookup::Person(AccountRef::new("A1"));
        assert_eq!(person.columns(), (Some("A1"), None));
        assert_eq!(OwnerLookup::NotAPerson.columns(), (None, Some(TrackerOwnerState::NotAPerson)));
        assert_eq!(OwnerLookup::Unknown.columns(), (None, Some(TrackerOwnerState::Unknown)));
    }

    #[test]
    fn the_owner_is_looked_up_only_while_none_is_on_record_and_not_ruled_out() {
        assert!(needs_owner_backfill(None, None), "a tracker from before owners");
        assert!(needs_owner_backfill(None, Some("unknown")), "unknown is retried");
        assert!(
            !needs_owner_backfill(None, Some("not_a_person")),
            "an app token is never re-asked"
        );
        assert!(!needs_owner_backfill(Some("A1"), None));
    }

    #[test]
    fn no_account_id_reaches_a_debug_print() {
        let id = AccountRef::new("SENTINEL-ACCOUNT-ID");
        let task = TaskRow {
            external_id: "10001".into(),
            key: "AUTH-1".into(),
            scope: None,
            summary: None,
            issue_type: None,
            status: None,
            assignee: Some(AccountRef::new("SENTINEL-ACCOUNT-ID")),
            ..Default::default()
        };
        let validated = Validated {
            external_scope: "AUTH".into(),
            board_name: "AUTH Scrum".into(),
            owner: OwnerLookup::Person(AccountRef::new("SENTINEL-ACCOUNT-ID")),
            account: None,
            board_ref: None,
            params: Default::default(),
        };
        for printed in [format!("{id:?}"), format!("{task:?}"), format!("{validated:?}")] {
            assert!(!printed.contains("SENTINEL-ACCOUNT-ID"), "{printed}");
        }
        assert_eq!(format!("{id:?}"), "AccountRef(***)");
    }
}
