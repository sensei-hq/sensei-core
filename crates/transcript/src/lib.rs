//! The sensei transcript parsers: the turn, message and session types, the
//! shared parsing helpers, each assistant's transcript parser, and where each
//! assistant keeps its transcripts. Reads an assistant's files and returns
//! data; ingesting it into the store is the daemon's `transcript` module.

pub mod claude;
pub mod copilot_cli;
pub mod cursor;
pub mod export;
pub mod intent;
pub mod muse;
pub mod opencode;
pub mod vscode;
pub mod zed;

use std::path::PathBuf;

// ── Shared constants (used by multiple adapters) ────────────────────────

/// Cap stored assistant prose per turn (safety net for pathological turns).
pub const MAX_TURN_CHARS: usize = 50_000;

/// Skip transcript files larger than this (logged). A multi-hundred-MB file
/// would spike memory on read and block the executor on parse; rare outlier.
pub const MAX_TRANSCRIPT_BYTES: u64 = 64 * 1024 * 1024;

/// Skip any single transcript line larger than this — a line this big is a
/// base64 attachment / blob, not prose, and parsing it stalls the executor.
pub const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Leading markers that mark an injected (non-human) "user" message — harness
/// notifications, hook context, slash-command echoes. These are not turn
/// boundaries.
pub const INJECTED_MARKERS: &[&str] = &[
    "<task-notification",
    "<system-reminder",
    "<command-name",
    "<command-message",
    "<local-command",
    "Caveat:",
    "## Security Guidance",
];

/// Origins Claude Code labels a turn it started itself with (`turnOrigin`): a loop or
/// cron tick, an agent's hand-back, a background task's notification, a continuation.
/// Each starts an assistant turn that spends tokens (user, 2026-10-29).
pub const AUTOMATED_ORIGINS: &[&str] =
    &["scheduled", "task_notification", "peer", "auto_continuation"];

/// The turn a `user` record starts — its origin and prompt text — or `None` when it
/// starts none (a tool result, an injected skill body or notice, an empty prompt). A
/// record labelled with an automated `turnOrigin` starts one with that origin; anything
/// else is a turn only when it is a human prompt, as before origins were labelled.
pub fn turn_start(v: &serde_json::Value) -> Option<(String, String)> {
    if let Some(origin) = v.get("turnOrigin").and_then(|o| o.as_str())
        && AUTOMATED_ORIGINS.contains(&origin)
    {
        let text = record_text(v).map(|t| t.trim().to_string()).unwrap_or_default();
        return Some((origin.to_string(), text));
    }
    human_prompt_text(v).map(|t| ("human".to_string(), t))
}

/// The text a `user` record carries — the string content, or its `text` blocks joined —
/// or `None` for a tool result or a record without content.
fn record_text(v: &serde_json::Value) -> Option<String> {
    let content = v.get("message").and_then(|m| m.get("content"))?;
    let text = match content {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(blocks) => {
            if blocks.iter().any(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_result"))
            {
                return None;
            }
            let mut s = String::new();
            for b in blocks {
                if b.get("type").and_then(|t| t.as_str()) == Some("text")
                    && let Some(t) = b.get("text").and_then(|t| t.as_str())
                {
                    if !s.is_empty() {
                        s.push('\n');
                    }
                    s.push_str(t);
                }
            }
            s
        }
        _ => return None,
    };
    Some(text)
}

/// The human prompt text of a `user` record, or `None` if it's a tool result,
/// a meta/injected message, or empty.
pub fn human_prompt_text(v: &serde_json::Value) -> Option<String> {
    if v.get("isMeta").and_then(|m| m.as_bool()) == Some(true) {
        return None;
    }
    let text = record_text(v)?;
    let trimmed = text.trim();
    if let Some(command) = slash_command(trimmed) {
        return Some(command);
    }
    if trimmed.is_empty() || is_injected_noise(trimmed) {
        return None;
    }
    Some(trimmed.to_string())
}

/// A slash command the person typed, as `/name args`: Claude Code records it as
/// `<command-name>` and `<command-args>` tags, in either order alongside
/// `<command-message>`. `None` when the text names no command.
fn slash_command(text: &str) -> Option<String> {
    let tag = |name: &str| {
        let (open, close) = (format!("<{name}>"), format!("</{name}>"));
        let start = text.find(&open)? + open.len();
        let len = text[start..].find(&close)?;
        Some(text[start..start + len].trim())
    };
    let name = tag("command-name").filter(|n| !n.is_empty())?;
    let slash = if name.starts_with('/') { "" } else { "/" };
    Some(match tag("command-args").filter(|a| !a.is_empty()) {
        Some(args) => format!("{slash}{name} {args}"),
        None => format!("{slash}{name}"),
    })
}

/// Check whether a prompt string is injected noise (not a genuine human turn).
fn is_injected_noise(text: &str) -> bool {
    INJECTED_MARKERS.iter().any(|m| text.starts_with(m))
}

/// Parse a timestamp from a JSON record's `timestamp` field (RFC 3339).
pub fn parse_timestamp(v: &serde_json::Value) -> Option<chrono::DateTime<chrono::Utc>> {
    let ts = v.get("timestamp").and_then(|t| t.as_str())?;
    chrono::DateTime::parse_from_rfc3339(ts).ok().map(|d| d.with_timezone(&chrono::Utc))
}

/// Parse a timestamp from a JSON record's `timestamp` field as epoch milliseconds.
pub fn parse_timestamp_ms(v: &serde_json::Value) -> Option<i64> {
    let ts = v.get("timestamp").and_then(|t| t.as_str())?;
    let dt = chrono::DateTime::parse_from_rfc3339(ts).ok()?;
    Some(dt.timestamp_millis())
}

/// Promote per-record signals into `TurnFacts`. Shared across adapters that use
/// the Claude-style JSON structure (`message.usage`, `gitBranch`, etc.).
/// Sum across the turn's records; LAST `stop_reason` wins. A response written on
/// several records (one per content block, each repeating its `usage`) is counted
/// once, by `message.id`.
pub fn merge_facts(facts: &mut TurnFacts, v: &serde_json::Value) {
    let str_of = |x: Option<&serde_json::Value>| {
        x.and_then(|t| t.as_str()).filter(|t| !t.is_empty()).map(str::to_string)
    };
    if facts.git_branch.is_none() {
        facts.git_branch = str_of(v.get("gitBranch"));
    }
    if facts.effort.is_none() {
        facts.effort = str_of(v.get("effort"));
    }
    if facts.skill.is_none() {
        facts.skill = str_of(v.get("attributionSkill"));
    }
    if facts.plugin.is_none() {
        facts.plugin = str_of(v.get("attributionPlugin"));
    }
    if facts.is_sidechain.is_none() {
        facts.is_sidechain = v.get("isSidechain").and_then(|b| b.as_bool());
    }
    let Some(m) = v.get("message") else { return };
    if facts.stop_reason.is_none() {
        facts.stop_reason = str_of(m.get("stop_reason"));
    }
    let Some(u) = m.get("usage") else { return };
    if facts.service_tier.is_none() {
        facts.service_tier = str_of(u.get("service_tier"));
    }
    if let Some(id) = m.get("id").and_then(|x| x.as_str())
        && !facts.counted_messages.insert(id.to_string())
    {
        return;
    }
    add_reported(&mut facts.tokens_in, u.get("input_tokens").and_then(|x| x.as_i64()));
    add_reported(&mut facts.tokens_out, u.get("output_tokens").and_then(|x| x.as_i64()));
    add_reported(&mut facts.cache_read, u.get("cache_read_input_tokens").and_then(|x| x.as_i64()));
    add_reported(
        &mut facts.cache_write,
        u.get("cache_creation_input_tokens").and_then(|x| x.as_i64()),
    );
}

/// Strip bulky prose/content from a record, keep metadata verbatim.
/// `drop_keys` are top-level keys to exclude (e.g. `["message"]`).
/// Small high-signal sub-keys of `message` (model, stop_reason, usage) are kept.
pub fn turn_attrs(v: &serde_json::Value, drop_keys: &[&str]) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    if let Some(obj) = v.as_object() {
        for (k, val) in obj {
            if drop_keys.contains(&k.as_str()) {
                continue;
            }
            out.insert(k.clone(), val.clone());
        }
    }
    if let Some(m) = v.get("message").and_then(|m| m.as_object()) {
        let mut mm = serde_json::Map::new();
        for k in ["id", "model", "stop_reason", "stop_sequence", "usage", "container"] {
            if let Some(val) = m.get(k) {
                mm.insert(k.to_string(), val.clone());
            }
        }
        if !mm.is_empty() {
            out.insert("message".into(), serde_json::Value::Object(mm));
        }
    }
    serde_json::Value::Object(out)
}

/// One user-prompt -> assistant-response turn parsed from a transcript.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptTurn {
    pub turn_index: i32,
    /// Who started the turn: `human`, or an automated origin (see [`AUTOMATED_ORIGINS`]).
    pub origin: String,
    /// The transcript's `promptId` — the hook's `prompt_id` for the same prompt.
    pub prompt_id: Option<String>,
    pub user_text: Option<String>,
    pub assistant_text: String,
    pub started_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Everything else the transcript record carried, verbatim. Adapters see far
    /// more than we model; anything unpromoted used to be discarded at parse time
    /// and was then unrecoverable without the original file. Default `{}` for an
    /// adapter that doesn't (yet) collect it.
    pub attrs: serde_json::Value,
    /// Per-turn signals promoted out of `attrs` because something reads them.
    /// All `Option` — a transcript that doesn't carry one stays honest-null rather
    /// than recording a fabricated 0/false.
    pub facts: TurnFacts,
    /// The stored intent label (#447): read from the database, never set by an adapter —
    /// the classifier writes it after ingest. `None` until labelled.
    pub intent: Option<crate::intent::TurnIntent>,
}

impl Default for TranscriptTurn {
    /// `attrs` defaults to an empty OBJECT, not `serde_json::Value::default()` —
    /// which is JSON `null`. A derived Default wrote `null` into a column
    /// documented as `default '{}'`, so adapters that don't collect attributes yet
    /// (Zed, OpenCode) stored a different empty than the DDL promises, and
    /// `attrs ? 'key'` / `attrs->>'k'` behave differently on the two.
    fn default() -> Self {
        Self {
            turn_index: 0,
            origin: "human".to_string(),
            prompt_id: None,
            user_text: None,
            assistant_text: String::new(),
            started_at: None,
            attrs: serde_json::Value::Object(serde_json::Map::new()),
            facts: TurnFacts::default(),
            intent: None,
        }
    }
}

/// Promoted per-turn attributes. Token counts are kept SPLIT — folding cache reads
/// into a single input total is what makes the session-grain `tokens_in` read ~10x
/// high for cost (measured: ~98% of it is cache reads).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TurnFacts {
    pub tokens_in: Option<i64>,
    pub tokens_out: Option<i64>,
    pub cache_read: Option<i64>,
    pub cache_write: Option<i64>,
    pub stop_reason: Option<String>,
    pub is_sidechain: Option<bool>,
    pub skill: Option<String>,
    pub plugin: Option<String>,
    pub git_branch: Option<String>,
    pub effort: Option<String>,
    pub service_tier: Option<String>,
    /// The `message.id`s whose usage is already in the sums above.
    pub counted_messages: std::collections::HashSet<String>,
}

/// A synthesized hook-stream event reconstructed from a transcript (#75) — the
/// transcript is a superset of the live hook stream, so we can rebuild the
/// events the analyzer enriches from.
#[derive(Debug, Clone, PartialEq)]
pub struct SynthEvent {
    pub event_type: String, // UserPromptSubmit | PostToolUse | Stop
    pub tool_name: Option<String>,
    pub file_path: Option<String>,
    pub prompt: Option<String>,
    /// The tool call's FULL `input` object (the bash command, skill name, agent
    /// params, …), carried verbatim from the transcript's `tool_use.input` so the
    /// enrich worker can derive `call_info`/`plugin`/`method` from a backfilled event
    /// exactly as it does from a live-captured one. `None` for non-tool events.
    pub tool_input: Option<serde_json::Value>,
    pub ts: i64, // ms epoch
}

/// A session reconstructed from a transcript: the cwds seen (for workspace
/// resolution) + the synthesized event stream (#75). Produced by the per-adapter
/// `parse_*_session` helpers and folded into [`ParsedTranscript`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SynthSession {
    pub cwds: Vec<String>,
    pub events: Vec<SynthEvent>,
}

/// The common, adapter-agnostic structured form of one transcript unit — the
/// single contract between the per-source parsers and the persistence layer.
///
/// Every adapter's [`TranscriptAdapter::parse`] produces exactly this, and the
/// coordinator persists ONLY from it (turns → `transcript_turns`, events →
/// `assistant_events`, cwds → workspace resolution, model + tokens → `sessions`).
/// Nothing downstream of `parse` sees adapter-specific raw content, so a format or
/// parser change in any source never touches persistence, and the whole mapping is
/// independently verifiable — a test asserts the struct from a fixture, no DB.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ParsedTranscript {
    /// Prose turns → `activity.transcript_turns`.
    pub turns: Vec<TranscriptTurn>,
    /// Distinct working directories seen → workspace resolution.
    pub cwds: Vec<String>,
    /// Reconstructed hook-stream events → `activity.assistant_events` (#75). Empty
    /// when the source can't synthesize a session.
    pub events: Vec<SynthEvent>,
    /// Inference `(provider, model)` → `activity.sessions`. `None` when absent.
    pub model: Option<(String, String)>,
    /// Session-total usage → `activity.sessions`. `None` when the source records
    /// none (honest-empty — the coordinator leaves the columns NULL, never a
    /// fabricated 0).
    pub tokens: Option<SessionTokens>,
    /// One row per API response → `activity.transcript_messages`, what its API
    /// cost is priced from. Empty for a source that does not report per response.
    pub messages: Vec<TranscriptMessage>,
}

/// One API response's usage, counted once (spec session-api-cost C2). Facts, not
/// a price: `activity.message_api_cost` prices it at read.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptMessage {
    /// `message.id`, or `line:<n>` for a usage record that carries none.
    pub message_id: String,
    /// The turn it falls in; `None` before the first human prompt.
    pub turn_index: Option<i32>,
    /// Epoch ms of the record.
    pub at: Option<i64>,
    pub model: String,
    pub speed: Option<String>,
    pub inference_geo: Option<String>,
    pub service_tier: Option<String>,
    /// Fresh input only.
    pub input: i64,
    pub cache_write_5m: i64,
    pub cache_write_1h: i64,
    /// `false` when the record gave only a total cache write (put in `cache_write_5m`).
    pub cache_split_known: bool,
    pub cache_read: i64,
    /// Output, thinking included.
    pub output: i64,
    /// The thinking part of `output`, where reported.
    pub thinking: Option<i64>,
}

/// One session's total usage, kept SPLIT.
///
/// Session grain on purpose. Claude reports usage per assistant message, but Zed
/// and OpenCode only carry a running total for the whole thread — so spreading
/// those across turns would invent per-turn readings, and summing the repeated
/// total across turns would multiply it. The totals therefore live on
/// `activity.sessions`, where every source can populate them honestly, while
/// `transcript_turns.tokens_*` stays per-turn for the source that genuinely has
/// it.
///
/// `cache_read` matters most: measured across real transcripts it is ~98% of all
/// input, and it bills far cheaper — so folding it into one `tokens_in` makes any
/// cost read from that number roughly 8x high and moves it the wrong way when
/// caching improves.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SessionTokens {
    /// Fresh input only — NOT including cache.
    pub input: i64,
    pub output: i64,
    pub cache_read: Option<i64>,
    pub cache_write: Option<i64>,
    /// Reasoning/thinking tokens, where the source separates them (OpenCode).
    pub reasoning: Option<i64>,
    /// Metered cost in whole currency units, where the source knows it (OpenCode).
    /// `None` on a subscription plan — and 0.0 IS a real reading there, not an
    /// absence, so the two must stay distinguishable.
    pub cost: Option<f64>,
}

impl SessionTokens {
    /// Everything the model processed on the input side: fresh + cache write +
    /// cache read. What the old `(tokens_in, tokens_out)` pair reported as
    /// `tokens_in`, preserved so existing consumers keep their meaning.
    pub fn total_input(&self) -> i64 {
        self.input + self.cache_write.unwrap_or(0) + self.cache_read.unwrap_or(0)
    }
}

/// A logical ingest unit — a transcript file (Claude) or a DB row (Zed) — with a
/// monotonic change-stamp the cursor uses to skip unchanged units. `key`
/// uniquely identifies the unit within its source.
#[derive(Debug, Clone, PartialEq)]
pub struct UnitRef {
    pub key: String,
    pub stamp: i64,
}

/// A per-source transcript reader. Parsing is pure + deterministic (testable);
/// the coordinator owns the cursor + DB writes. Sources expose their content as
/// logical *units* (files for Claude, threads-in-a-SQLite-DB for Zed) rather
/// than assuming a file-per-session layout, so new sources are drop-in.
pub trait TranscriptAdapter: Send + Sync {
    /// Capture origin (distinct from the model `family`), e.g. "claude_code" / "zed".
    fn source(&self) -> &'static str;
    /// Harness/agent family (the `sensei.assistant_family` enum: "claude", "zed", …).
    /// The precise per-unit model, when known, is carried on [`ParsedTranscript::model`].
    fn family(&self) -> &'static str;
    /// The editor this source's sessions run in (`cursor`, `zed`, `vscode`), or
    /// `None` for a terminal harness (#455). No default: a new adapter decides.
    /// Never guessed — a source with no evidence of an editor answers `None`.
    fn host(&self) -> Option<&'static str>;
    /// Units this adapter can ingest, each with a change-stamp for cursor skipping.
    fn units(&self) -> Vec<UnitRef>;
    /// Cheap change-stamp for a unit key (no content read) — the cursor
    /// pre-check reads this. `None` ⇒ the unit no longer exists.
    fn stamp_for(&self, key: &str) -> Option<i64>;
    /// Session id for a unit key (Claude: filename stem; Zed: `zed-<thread_id>`).
    fn session_id_for(&self, key: &str) -> Option<String>;
    /// Load a unit's raw content (the expensive read/decompress). `None` ⇒ gone
    /// or oversized (logged, never panics on bad data).
    fn load_content(&self, key: &str) -> Option<String>;
    /// Convert a unit's raw content into the common [`ParsedTranscript`] — the ONE
    /// method carrying adapter-specific format knowledge. Everything the persistence
    /// layer needs (turns, cwds, events, model, tokens) comes out of this single
    /// struct, so persistence never sees raw content. Pure + deterministic (unit-
    /// testable without a DB); a source that can't reconstruct events returns them
    /// empty and/or `model`/`tokens` as `None`.
    fn parse(&self, content: &str) -> ParsedTranscript;
    /// Read and parse one unit. The default loads it whole ([`Self::load_content`],
    /// with its size cap) and parses that; an adapter whose format is line-based
    /// overrides it to stream, so a transcript too large to hold as one string is
    /// still read (#280).
    fn parse_file(&self, key: &str) -> Option<ParsedTranscript> {
        let content = self.load_content(key)?;
        Some(self.parse(&content))
    }
}

/// Add a reported count to a total that stays unknown until something reports
/// one (D83): `None` plus nothing is still `None`, never a measured-looking 0.
/// The one accumulator every transcript adapter uses.
pub fn add_reported<T: Copy + std::ops::Add<Output = T>>(slot: &mut Option<T>, n: Option<T>) {
    if let Some(n) = n {
        *slot = Some(match *slot {
            Some(total) => total + n,
            None => n,
        });
    }
}

/// Test-mode transcript root. When `SENSEI_TRANSCRIPT_TEST_ROOT` names a
/// directory, every adapter resolves its source paths under it instead of the
/// real home — the e2e harness flag that lets transcript scenarios run
/// against fixtures. Production never sets it.
pub fn transcript_test_root() -> Option<PathBuf> {
    std::env::var("SENSEI_TRANSCRIPT_TEST_ROOT")
        .ok()
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

/// Home for transcript source resolution: the test root in test mode, the
/// real home otherwise. Every adapter root below joins onto this, so test
/// mode redirects ALL sources with one switch.
pub fn transcript_home() -> PathBuf {
    transcript_test_root().unwrap_or_else(sensei_model::paths::home)
}

pub fn claude_root() -> PathBuf {
    transcript_home().join(".claude/projects")
}

pub fn zed_db_path() -> PathBuf {
    transcript_home().join("Library/Application Support/Zed/threads/threads.db")
}

pub fn opencode_db_path() -> PathBuf {
    transcript_home().join(".local/share/opencode/opencode.db")
}

pub fn cursor_transcript_root() -> PathBuf {
    transcript_home().join(".cursor/projects")
}

pub fn vscode_user_root(variant: &str) -> Option<PathBuf> {
    // variant = "Code" | "Code - Insiders" | "VSCodium" | "Code - OSS"
    if let Some(t) = transcript_test_root() {
        return Some(t.join(format!("{variant}/User")));
    }
    #[cfg(target_os = "macos")]
    {
        Some(
            sensei_model::paths::home().join(format!("Library/Application Support/{variant}/User")),
        )
    }
    #[cfg(target_os = "linux")]
    {
        Some(sensei_model::paths::home().join(format!(".config/{variant}/User")))
    }
    #[cfg(target_os = "windows")]
    {
        dirs::data_dir().map(|d| d.join(format!("{variant}/User")))
    }
}

pub fn copilot_home() -> PathBuf {
    // Test mode wins over even an explicit COPILOT_HOME: hermeticity is the
    // stronger claim, and test mode is only ever set by the harness.
    if let Some(t) = transcript_test_root() {
        return t.join(".copilot");
    }
    std::env::var("COPILOT_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| sensei_model::paths::home().join(".copilot"))
}

/// Muse session logs: `$XDG_DATA_HOME/muse/sessions` (the CLI honors
/// `XDG_DATA_HOME`, default `~/.local/share`). Test mode wins, like every
/// other root: fixtures land at the same relative path.
pub fn muse_sessions_root() -> PathBuf {
    if let Some(t) = transcript_test_root() {
        return t.join(".local/share/muse/sessions");
    }
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| sensei_model::paths::home().join(".local/share"))
        .join("muse/sessions")
}

/// How finely transcript changes address work: per file (file-backed
/// sources — one narrowed ingest per changed file) or whole-db (sqlite
/// sources, whose changes name no unit — a cursor-guarded sweep instead).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptGranularity {
    PerFile,
    WholeDb,
}
