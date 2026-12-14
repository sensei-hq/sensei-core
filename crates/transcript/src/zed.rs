//! Zed transcript adapter — ingests Zed's Agent-panel threads so the analyzer
//! gets a **multi-model** corpus (Copilot/OpenAI/Anthropic/Google/Grok/Ollama),
//! not just Claude Code.
//!
//! Storage: `~/Library/Application Support/Zed/threads/threads.db` (SQLite). Each
//! `threads` row is one thread; the messages live in a **zstd-compressed JSON**
//! `data` BLOB. Everything the parser needs is inside that JSON:
//! - `version` — schema tag. Two message shapes seen in the wild: **flat**
//!   (`0.2.0`, `{id, role:"user"|"assistant", segments:[{type,text}], tool_uses}`)
//!   and **tagged** (`0.3.0`, `{"User"|"Agent": {content:[{"Text"|"Mention"|"ToolUse":..}]}}`).
//!   The parser detects the shape per-message (robust to version drift) rather
//!   than branching on `version`.
//! - `model` — `{provider, model}` (the multi-model signal, captured per turn).
//! - `initial_project_snapshot.worktree_snapshots[].worktree_path` — the cwd(s)
//!   for workspace resolution (present for 225/226 threads; `folder_paths` column
//!   is mostly empty and not needed).
//! - `initial_project_snapshot.timestamp` (start) + top-level `updated_at` (end)
//!   — there are no per-message timestamps, so session events are spread evenly
//!   across this window (correct duration; monotonic order).
//!
//! IO (SQLite read + zstd decompress) lives in the [`ZedAdapter`] impl; parsing
//! is pure + deterministic (these free functions) so it's unit-testable without
//! a database.

use super::{
    MAX_TURN_CHARS, ParsedTranscript, SessionTokens, SynthEvent, SynthSession, TranscriptAdapter,
    TranscriptTurn, TurnFacts, UnitRef,
};
use std::io::Read;
use std::path::PathBuf;
/// Decompression-bomb guard on one thread's JSON stream (#281). NOT a
/// thread-size policy: real threads exceed the old 16MiB reject by
/// multiples and parse from the zstd stream instead; this bound only
/// stops a corrupt/hostile BLOB from expanding without limit.
const STREAM_CAP_BYTES: u64 = 256 * 1024 * 1024;

/// A normalized message — the common shape both schema versions collapse to.
#[derive(Debug, Clone, PartialEq)]
struct NormMsg {
    is_user: bool,
    text: String,
    tools: Vec<NormTool>,
}

#[derive(Debug, Clone, PartialEq)]
struct NormTool {
    name: String,
    file_path: Option<String>,
}

pub struct ZedAdapter {
    db_path: PathBuf,
}

impl ZedAdapter {
    pub fn new(db_path: PathBuf) -> Self {
        Self { db_path }
    }

    /// Open the threads DB read-only (it's a live DB Zed may be writing).
    fn open(&self) -> Option<rusqlite::Connection> {
        rusqlite::Connection::open_with_flags(
            &self.db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| tracing::debug!(error = %e, db = %self.db_path.display(), "zed: open threads.db failed"))
        .ok()
    }

    /// The raw compressed BLOB for one thread — the shared first step of
    /// the streamed parse and the whole-string load.
    fn load_blob(&self, key: &str) -> Option<Vec<u8>> {
        let conn = self.open()?;
        let blob = conn
            .query_row("SELECT data FROM threads WHERE id = ?1", [key], |r| r.get(0))
            .map_err(|e| tracing::debug!(error = %e, thread = key, "zed: load data failed"))
            .ok()?;
        Some(blob)
    }
}

impl TranscriptAdapter for ZedAdapter {
    fn source(&self) -> &'static str {
        "zed"
    }
    fn host(&self) -> Option<&'static str> {
        Some("zed")
    }
    fn family(&self) -> &'static str {
        // `family` is the harness/agent (the `sensei.assistant_family` enum:
        // claude, cursor, zed, …) — here, Zed. The precise *model* a thread used
        // (provider + model, which varies per thread) is captured separately on
        // each turn via `model_for` → `transcript_turns.provider/model`.
        "zed"
    }

    fn units(&self) -> Vec<UnitRef> {
        let Some(conn) = self.open() else {
            return Vec::new();
        };
        let mut stmt = match conn.prepare("SELECT id, updated_at FROM threads") {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "zed: prepare units query failed");
                return Vec::new();
            }
        };
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)));
        let Ok(rows) = rows else { return Vec::new() };
        rows.flatten()
            .filter_map(|(id, updated_at)| {
                parse_iso_ms(&updated_at).map(|stamp| UnitRef { key: id, stamp })
            })
            .collect()
    }

    fn stamp_for(&self, key: &str) -> Option<i64> {
        let conn = self.open()?;
        let updated_at: String = conn
            .query_row("SELECT updated_at FROM threads WHERE id = ?1", [key], |r| r.get(0))
            .ok()?;
        parse_iso_ms(&updated_at)
    }

    fn session_id_for(&self, key: &str) -> Option<String> {
        // Namespace under the source so a Zed thread uuid can never collide with
        // a Claude session uuid in `client_session_id`/`transcript_turns`.
        Some(format!("zed-{key}"))
    }

    fn load_content(&self, key: &str) -> Option<String> {
        let blob = self.load_blob(key)?;
        let mut decoder = ruzstd::decoding::StreamingDecoder::new(blob.as_slice())
            .map_err(|e| tracing::warn!(error = %e, "zed: zstd init failed"))
            .ok()?;
        // One byte past the cap, so an over-cap stream is NAMED oversized
        // rather than silently truncated (#281).
        let mut out = Vec::new();
        decoder
            .by_ref()
            .take(STREAM_CAP_BYTES + 1)
            .read_to_end(&mut out)
            .map_err(|e| tracing::warn!(error = %e, "zed: zstd decompress failed"))
            .ok()?;
        if out.len() as u64 > STREAM_CAP_BYTES {
            tracing::warn!(
                thread = key,
                cap_mb = STREAM_CAP_BYTES / 1_048_576,
                "zed: skipping thread past the stream cap"
            );
            return None;
        }
        String::from_utf8(out).map_err(|_| tracing::warn!("zed: thread JSON not valid UTF-8")).ok()
    }

    fn parse(&self, content: &str) -> ParsedTranscript {
        match serde_json::from_str::<serde_json::Value>(content) {
            Ok(v) => parse_zed_value(&v),
            // The parsers' old graceful failure mode: every part empty/None,
            // never a fabricated transcript.
            Err(_) => ParsedTranscript {
                turns: Vec::new(),
                cwds: Vec::new(),
                events: Vec::new(),
                model: None,
                tokens: None,
                messages: Vec::new(),
            },
        }
    }

    /// Stream the thread straight from the zstd decoder into one JSON
    /// value (#281) — no whole-thread String, no size reject below the
    /// bomb guard. `load_content` remains for the raw-backup path.
    fn parse_file(&self, key: &str) -> Option<ParsedTranscript> {
        let blob = self.load_blob(key)?;
        let decoder = ruzstd::decoding::StreamingDecoder::new(blob.as_slice())
            .map_err(|e| tracing::warn!(error = %e, "zed: zstd init failed"))
            .ok()?;
        let Some(v) = thread_value_from_stream(decoder, STREAM_CAP_BYTES) else {
            tracing::warn!(thread = key, "zed: thread JSON unparseable or past the stream cap");
            return None;
        };
        Some(parse_zed_value(&v))
    }
}

/// Compose the normalized transcript from an already-parsed thread JSON
/// value — the one shape both entry points (streamed `parse_file`,
/// string `parse`) converge on.
fn parse_zed_value(v: &serde_json::Value) -> ParsedTranscript {
    let session = parse_zed_session(v);
    ParsedTranscript {
        turns: parse_zed_thread(v),
        cwds: session.as_ref().map(|s| s.cwds.clone()).unwrap_or_default(),
        events: session.map(|s| s.events).unwrap_or_default(),
        model: extract_model(v),
        tokens: extract_tokens(v),
        messages: Vec::new(),
    }
}

/// Parse one thread's JSON value from a decompressed stream, reading at
/// most `cap` bytes (#281). A stream past the cap truncates mid-value
/// and fails the parse — `None`, never a panic, never an unbounded read.
fn thread_value_from_stream<R: Read>(r: R, cap: u64) -> Option<serde_json::Value> {
    serde_json::from_reader(r.take(cap)).ok()
}

/// Total `(tokens_in, tokens_out)` for a Zed thread. Zed records usage per model
/// request in `request_token_usage` (a `{request_id → {input_tokens, output_tokens,
/// [cache_*]}}` map); each request's input is the full context sent that turn, so
/// summing across requests is the total tokens *processed* — the same "consumption"
/// grain as the Claude adapter (which sums per-message usage). Prefers the
/// `cumulative_token_usage` summary when Zed has populated it. `None` when no usage
/// is recorded (honest-empty — never a fabricated 0). Pure.
pub fn extract_tokens(v: &serde_json::Value) -> Option<SessionTokens> {
    // A TokenUsage object, kept SPLIT. Zed's cache keys are populated on only a
    // minority of threads (7 of 60 sampled), so they stay Option: absent means the
    // thread did not report caching, NOT that nothing was cached.
    let usage = |u: &serde_json::Value| -> SessionTokens {
        let g = |k: &str| u.get(k).and_then(|x| x.as_i64()).unwrap_or(0);
        let has = |k: &str| u.get(k).and_then(|x| x.as_i64());
        SessionTokens {
            input: g("input_tokens"),
            output: g("output_tokens"),
            cache_read: has("cache_read_input_tokens"),
            cache_write: has("cache_creation_input_tokens"),
            reasoning: None,
            cost: None,
        }
    };
    // Prefer Zed's own running total when present.
    if let Some(obj) = v.get("cumulative_token_usage").and_then(|c| c.as_object())
        && !obj.is_empty()
    {
        let t = usage(v.get("cumulative_token_usage").unwrap());
        if t.total_input() > 0 || t.output > 0 {
            return Some(t);
        }
    }
    // Else sum the per-request usage map.
    if let Some(reqs) = v.get("request_token_usage").and_then(|r| r.as_object()) {
        let mut acc = SessionTokens::default();
        // Sum each part independently. `Option` is preserved: a cache field stays
        // None until at least one request reports it, so "no thread reported
        // caching" never collapses into "cached nothing".
        for u in reqs.values() {
            let t = usage(u);
            acc.input += t.input;
            acc.output += t.output;
            super::add_reported(&mut acc.cache_read, t.cache_read);
            super::add_reported(&mut acc.cache_write, t.cache_write);
        }
        if acc.total_input() > 0 || acc.output > 0 {
            return Some(acc);
        }
    }
    None
}

/// `{provider, model}` of the thread, or `None` if absent.
pub fn extract_model(v: &serde_json::Value) -> Option<(String, String)> {
    let m = v.get("model")?;
    let provider = m.get("provider").and_then(|p| p.as_str())?.to_string();
    let model = m.get("model").and_then(|p| p.as_str())?.to_string();
    Some((provider, model))
}

/// Thread-level attributes Zed exposes, promoted where they carry signal.
///
/// Zed records far less per message than Claude or OpenCode: usage is
/// thread-cumulative, and the SQLite `worktree_branch` / `parent_id` columns exist
/// but are EMPTY (0 of 226 rows), so branch and subagent stay unavailable rather
/// than being invented. What is real: `completion_mode` (an effort analogue) and
/// the two limit flags, which are direct context-pressure signals.
fn thread_facts(v: &serde_json::Value) -> TurnFacts {
    // Zed has no stop_reason, but it flags WHY a thread stopped short. Mapped onto
    // the same column so the deterministic context-pressure signal is comparable
    // across sources instead of living in a Zed-only field.
    let stop_reason = if v.get("exceeded_window_error").is_some_and(|x| !x.is_null() && x != false)
    {
        Some("exceeded_window".to_string())
    } else if v.get("tool_use_limit_reached").and_then(|x| x.as_bool()) == Some(true) {
        Some("tool_use_limit".to_string())
    } else {
        None
    };
    TurnFacts {
        effort: v
            .get("completion_mode")
            .and_then(|x| x.as_str())
            .filter(|x| !x.is_empty())
            .map(str::to_string),
        stop_reason,
        ..Default::default()
    }
}

/// The thread's attributes minus `messages` (already stored as prose) and the
/// per-request usage map (large, and summarised into the session totals).
fn thread_attrs(v: &serde_json::Value) -> serde_json::Value {
    const DROP: [&str; 2] = ["messages", "request_token_usage"];
    let mut out = serde_json::Map::new();
    if let Some(obj) = v.as_object() {
        for (k, val) in obj {
            if !DROP.contains(&k.as_str()) {
                out.insert(k.clone(), val.clone());
            }
        }
    }
    serde_json::Value::Object(out)
}

/// Parse a Zed thread JSON into user-prompt-bounded turns (mirrors the Claude
/// adapter's grain). Pure + deterministic.
///
/// Turns are STAMPED by spreading them evenly across the thread's
/// `[initial_project_snapshot.timestamp, updated_at]` window — the same treatment
/// `parse_zed_session` already gave synthesized events, now shared via
/// [`thread_span_ms`] / [`spread_ms`] rather than duplicated.
///
/// They previously carried `started_at: None` on the grounds that "Zed has no
/// per-message timestamps". True per MESSAGE, but the THREAD records its span, so
/// the conclusion was wrong — and the cost was severe: every day-keyed metric
/// buckets on `started_at`, so all 1,986 captured Zed turns were invisible to the
/// metric layer despite being ingested. A turn's stamp is an interpolation, not a
/// reading; it places a turn in the right day and order, which is what day-grain
/// metrics need.
pub fn parse_zed_thread(v: &serde_json::Value) -> Vec<TranscriptTurn> {
    let msgs = normalize_messages(v);
    // None when the thread records no start: a turn then keeps a NULL stamp rather
    // than being dated to the epoch, which would file real work under 1970.
    let span = thread_span_ms(v);
    // Thread-level, so every turn of the thread carries the same values — these
    // describe the THREAD, not the turn, and Zed records nothing finer.
    let facts = thread_facts(v);
    let attrs = thread_attrs(v);
    let prompt_total =
        msgs.iter().filter(|m| m.is_user && !m.text.trim().is_empty()).count() as i64;
    let mut turns: Vec<TranscriptTurn> = Vec::new();
    let mut cur: Option<TranscriptTurn> = None;
    let mut idx = 0i32;
    for m in &msgs {
        if m.is_user {
            if m.text.trim().is_empty() {
                continue; // a user message with only mentions/no prose isn't a turn boundary
            }
            if let Some(t) = cur.take() {
                turns.push(t);
            }
            idx += 1;
            cur = Some(TranscriptTurn {
                turn_index: idx,
                origin: "human".to_string(),
                prompt_id: None,
                user_text: Some(m.text.trim().to_string()),
                assistant_text: String::new(),
                started_at: span.map(|sp| {
                    let ms = spread_ms(sp, i64::from(idx) - 1, prompt_total);
                    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default()
                }),
                attrs: attrs.clone(),
                facts: facts.clone(),
                intent: None,
            });
        } else if let Some(t) = cur.as_mut() {
            let text = m.text.trim();
            if !text.is_empty() {
                if !t.assistant_text.is_empty() {
                    t.assistant_text.push_str("\n\n");
                }
                t.assistant_text.push_str(text);
            }
        }
    }
    if let Some(t) = cur.take() {
        turns.push(t);
    }
    for t in turns.iter_mut() {
        if t.assistant_text.chars().count() > MAX_TURN_CHARS {
            let mut s: String = t.assistant_text.chars().take(MAX_TURN_CHARS).collect();
            s.push('…');
            t.assistant_text = s;
        }
    }
    turns
}

/// Reconstruct a session's event stream from a Zed thread (#75): a
/// `UserPromptSubmit` per user prompt, a `PostToolUse` per tool use, a terminal
/// `Stop`. cwds come from the worktree snapshot. Since Zed records no
/// per-message timestamps, events are spread evenly across
/// `[snapshot.timestamp, updated_at]` — monotonic order + correct duration. Pure.
pub fn parse_zed_session(v: &serde_json::Value) -> Option<SynthSession> {
    let cwds = worktree_paths(v);
    let msgs = normalize_messages(v);

    // Build the (untimed) event sequence first, then stamp it.
    enum Ev {
        Prompt(String),
        Tool(NormTool),
    }
    let mut seq: Vec<Ev> = Vec::new();
    for m in &msgs {
        if m.is_user {
            if !m.text.trim().is_empty() {
                seq.push(Ev::Prompt(m.text.trim().to_string()));
            }
        } else {
            for t in &m.tools {
                seq.push(Ev::Tool(t.clone()));
            }
        }
    }
    if seq.is_empty() {
        return None;
    }

    let span = thread_span_ms(v).unwrap_or((0, 0));
    let n = seq.len() as i64;
    let ts_at = |i: i64| -> i64 { spread_ms(span, i, n) };

    let mut events: Vec<SynthEvent> = Vec::with_capacity(seq.len() + 1);
    for (i, ev) in seq.into_iter().enumerate() {
        let ts = ts_at(i as i64);
        match ev {
            Ev::Prompt(p) => events.push(SynthEvent {
                event_type: "UserPromptSubmit".into(),
                tool_name: None,
                file_path: None,
                prompt: Some(p),
                tool_input: None,
                ts,
            }),
            Ev::Tool(t) => events.push(SynthEvent {
                event_type: "PostToolUse".into(),
                tool_name: Some(t.name),
                file_path: t.file_path,
                prompt: None,
                tool_input: None, // the Zed thread parser carries only file_path (no full input yet)
                ts,
            }),
        }
    }
    events.push(SynthEvent {
        event_type: "Stop".into(),
        tool_name: None,
        file_path: None,
        prompt: None,
        tool_input: None,
        ts: span.1, // the thread's end — the terminal Stop closes the window
    });
    Some(SynthSession { cwds, events })
}

/// Distinct worktree paths from `initial_project_snapshot.worktree_snapshots`.
fn worktree_paths(v: &serde_json::Value) -> Vec<String> {
    let mut cwds = Vec::new();
    if let Some(snaps) = v
        .get("initial_project_snapshot")
        .and_then(|s| s.get("worktree_snapshots"))
        .and_then(|w| w.as_array())
    {
        for s in snaps {
            if let Some(p) = s.get("worktree_path").and_then(|p| p.as_str())
                && !p.is_empty()
                && !cwds.iter().any(|c| c == p)
            {
                cwds.push(p.to_string());
            }
        }
    }
    cwds
}

fn snapshot_start_ms(v: &serde_json::Value) -> Option<i64> {
    v.get("initial_project_snapshot")
        .and_then(|s| s.get("timestamp"))
        .and_then(|t| t.as_str())
        .and_then(parse_iso_ms)
}

/// The thread's `[start, end]` span in epoch ms: `initial_project_snapshot
/// .timestamp` to top-level `updated_at`.
///
/// `None` when the thread carries no start — a turn then keeps a NULL
/// `started_at` rather than being stamped with a guessed day, which would place
/// real work on a date it did not happen.
fn thread_span_ms(v: &serde_json::Value) -> Option<(i64, i64)> {
    let start = snapshot_start_ms(v)?;
    let end = v
        .get("updated_at")
        .and_then(|u| u.as_str())
        .and_then(parse_iso_ms)
        .unwrap_or(start)
        .max(start);
    Some((start, end))
}

/// Epoch ms for item `i` of `n`, spread evenly across `[start, end]`.
fn spread_ms(span: (i64, i64), i: i64, n: i64) -> i64 {
    let (start, end) = span;
    if n <= 1 { start } else { start + (end - start) * i / (n - 1) }
}

/// Normalize both schema shapes (tagged `User`/`Agent` vs flat `role`) into a
/// uniform message list. Detection is per-message, so mixed/evolving schemas
/// still parse.
fn normalize_messages(v: &serde_json::Value) -> Vec<NormMsg> {
    let Some(arr) = v.get("messages").and_then(|m| m.as_array()) else {
        return Vec::new();
    };
    arr.iter().filter_map(normalize_one).collect()
}

fn normalize_one(m: &serde_json::Value) -> Option<NormMsg> {
    let obj = m.as_object()?;
    // Tagged shape (v0.3.0): a single key "User" | "Agent" (and "Assistant"/"System" defensively).
    for (tag, is_user) in [("User", true), ("Agent", false), ("Assistant", false)] {
        if let Some(body) = obj.get(tag) {
            let content = body.get("content").and_then(|c| c.as_array());
            let (text, tools) = collect_tagged_content(content);
            return Some(NormMsg { is_user, text, tools });
        }
    }
    // Flat shape (v0.2.0): { role: "user"|"assistant", segments: [...], tool_uses: [...] }
    if let Some(role) = obj.get("role").and_then(|r| r.as_str()) {
        let is_user = role.eq_ignore_ascii_case("user");
        let text = collect_flat_text(obj.get("segments"));
        let tools = collect_flat_tools(obj.get("tool_uses"));
        return Some(NormMsg { is_user, text, tools });
    }
    None
}

/// v0.3.0 content: `[{"Text": str}, {"Mention": {..}}, {"ToolUse": {name, raw_input}}, {"Thinking": ..}]`.
/// Prose = `Text` segments; tools = `ToolUse` (with file_path mined from `raw_input` JSON).
fn collect_tagged_content(content: Option<&Vec<serde_json::Value>>) -> (String, Vec<NormTool>) {
    let mut text = String::new();
    let mut tools = Vec::new();
    let Some(segs) = content else {
        return (text, tools);
    };
    for seg in segs {
        let Some((tag, body)) = seg.as_object().and_then(|o| o.iter().next()) else {
            continue;
        };
        match tag.as_str() {
            "Text" => {
                if let Some(s) = body.as_str() {
                    push_prose(&mut text, s);
                }
            }
            "ToolUse" => {
                let name = body.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
                let file_path = body
                    .get("raw_input")
                    .and_then(|r| r.as_str())
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                    .as_ref()
                    .and_then(file_path_in_input);
                if !name.is_empty() {
                    tools.push(NormTool { name, file_path });
                }
            }
            _ => {} // Mention / Thinking / etc. — not prose, not a tool action
        }
    }
    (text, tools)
}

/// v0.2.0 segments: `[{type:"text", text:str}]`.
fn collect_flat_text(segments: Option<&serde_json::Value>) -> String {
    let mut text = String::new();
    if let Some(arr) = segments.and_then(|s| s.as_array()) {
        for seg in arr {
            if seg.get("type").and_then(|t| t.as_str()) == Some("text")
                && let Some(s) = seg.get("text").and_then(|t| t.as_str())
            {
                push_prose(&mut text, s);
            }
        }
    }
    text
}

/// v0.2.0 tool_uses: `[{id, name, input:{...}}]`.
fn collect_flat_tools(tool_uses: Option<&serde_json::Value>) -> Vec<NormTool> {
    let mut tools = Vec::new();
    if let Some(arr) = tool_uses.and_then(|t| t.as_array()) {
        for t in arr {
            let name = t.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
            let file_path = t.get("input").and_then(file_path_in_input);
            if !name.is_empty() {
                tools.push(NormTool { name, file_path });
            }
        }
    }
    tools
}

/// Mine a file path from a tool input object (the churn signal). Checks the
/// common key names Zed tools use.
fn file_path_in_input(input: &serde_json::Value) -> Option<String> {
    for k in ["file_path", "path", "abs_path", "target_file"] {
        if let Some(p) = input.get(k).and_then(|p| p.as_str())
            && !p.is_empty()
        {
            return Some(p.to_string());
        }
    }
    None
}

fn push_prose(buf: &mut String, s: &str) {
    let s = s.trim();
    if s.is_empty() {
        return;
    }
    if !buf.is_empty() {
        buf.push_str("\n\n");
    }
    buf.push_str(s);
}

/// Parse an ISO-8601/RFC-3339 timestamp to epoch milliseconds.
fn parse_iso_ms(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fixture JSON as the value the parsers now consume.
    fn val(s: &str) -> serde_json::Value {
        serde_json::from_str(s).expect("fixture parses")
    }

    // v0.3.0 (tagged) thread: User(Text+Mention) → Agent(Text+ToolUse) → User → Agent.
    const V3: &str = r#"{
      "version": "0.3.0",
      "updated_at": "2026-05-15T10:30:00.000Z",
      "model": {"provider": "copilot_chat", "model": "GPT-5"},
      "initial_project_snapshot": {
        "timestamp": "2026-05-15T10:00:00.000Z",
        "worktree_snapshots": [{"worktree_path": "/Users/dev/Developer/rokkit"}]
      },
      "messages": [
        {"User": {"content": [{"Text": "fix the toc builder"}, {"Mention": {"uri": {"File": {"abs_path": "/x/y.md"}}}}]}},
        {"Agent": {"content": [{"Thinking": "hmm"}, {"Text": "On it."}, {"ToolUse": {"name": "edit_file", "raw_input": "{\"file_path\": \"/Users/dev/Developer/rokkit/src/toc.ts\"}"}}]}},
        {"User": {"content": [{"Text": "now add a test"}]}},
        {"Agent": {"content": [{"Text": "Added."}]}}
      ]
    }"#;

    // v0.2.0 (flat) thread.
    const V2: &str = r#"{
      "version": "0.2.0",
      "updated_at": "2026-03-01T12:05:00.000Z",
      "model": {"provider": "ollama", "model": "gemma4:latest"},
      "initial_project_snapshot": {
        "timestamp": "2026-03-01T12:00:00.000Z",
        "worktree_snapshots": [{"worktree_path": "/Users/dev/Developer/dbd"}]
      },
      "messages": [
        {"id": "1", "role": "user", "segments": [{"type": "text", "text": "check the front-matter toc"}], "tool_uses": [], "tool_results": []},
        {"id": "2", "role": "assistant", "segments": [{"type": "text", "text": "Checking."}], "tool_uses": [{"id": "t1", "name": "find_path", "input": {"path": "/Users/dev/Developer/dbd/src/toc.rs"}}], "tool_results": []}
      ]
    }"#;

    #[test]
    fn thread_attributes_are_promoted_and_the_raw_shape_is_kept() {
        let turns = parse_zed_thread(&val(V3));
        let f = &turns[0].facts;
        // completion_mode is Zed's effort analogue; V3 carries none, so honest-null.
        assert_eq!(f.effort, None);
        // Unpromoted attributes survive for later querying…
        assert_eq!(turns[0].attrs["version"], "0.3.0");
        // …but prose is not duplicated into attrs.
        assert!(turns[0].attrs.get("messages").is_none(), "messages stay out of attrs");
    }

    #[test]
    fn a_thread_that_hit_a_limit_reports_it_as_a_stop_reason() {
        // Zed has no stop_reason, but it flags WHY a thread stopped short. Mapping
        // it onto the same column keeps the context-pressure signal comparable
        // across sources instead of hiding in a Zed-only field.
        let limited = r#"{
          "version": "0.3.0",
          "updated_at": "2026-05-15T10:30:00.000Z",
          "tool_use_limit_reached": true,
          "completion_mode": "burn",
          "initial_project_snapshot": {"timestamp": "2026-05-15T10:00:00.000Z"},
          "messages": [{"User": {"content": [{"Text": "go"}]}}]
        }"#;
        let turns = parse_zed_thread(&val(limited));
        assert_eq!(turns[0].facts.stop_reason.as_deref(), Some("tool_use_limit"));
        assert_eq!(turns[0].facts.effort.as_deref(), Some("burn"));
    }

    #[test]
    fn zed_leaves_branch_and_subagent_unset_rather_than_inventing_them() {
        // The SQLite columns exist but are empty (0 of 226 rows), so claiming a
        // value would be fabrication. Honest-null is the correct answer.
        let f = &parse_zed_thread(&val(V3))[0].facts;
        assert_eq!(f.git_branch, None);
        assert_eq!(f.is_sidechain, None);
    }

    #[test]
    fn turns_are_stamped_across_the_thread_window() {
        // The bug this fixes: every Zed turn carried started_at = None, so all
        // 1,986 captured turns were invisible to day-keyed metrics. Zed has no
        // PER-MESSAGE timestamp, but the THREAD records its span, which is enough
        // to place a turn in the right day.
        let turns = parse_zed_thread(&val(V3));
        assert_eq!(turns.len(), 2);
        let first = turns[0].started_at.expect("first turn is stamped");
        let second = turns[1].started_at.expect("second turn is stamped");
        assert_eq!(
            first.to_rfc3339(),
            "2026-05-15T10:00:00+00:00",
            "first sits at the window start"
        );
        assert_eq!(second.to_rfc3339(), "2026-05-15T10:30:00+00:00", "last sits at updated_at");
        assert!(first < second, "turns stay monotonic");
    }

    #[test]
    fn a_single_turn_sits_at_the_window_start_not_the_end() {
        // With one prompt there is no interval to spread over; anchoring to the
        // start keeps it inside the session rather than at its close.
        let turns = parse_zed_thread(&val(V2));
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].started_at.unwrap().to_rfc3339(), "2026-03-01T12:00:00+00:00");
    }

    #[test]
    fn a_thread_with_no_snapshot_timestamp_keeps_a_null_stamp() {
        // Honest-null: guessing would file real work under the epoch (1970), which
        // is worse than absent — a day-keyed metric would then bucket it there.
        let no_ts = r#"{
          "version": "0.3.0",
          "updated_at": "2026-05-15T10:30:00.000Z",
          "messages": [{"User": {"content": [{"Text": "hello"}]}}]
        }"#;
        let turns = parse_zed_thread(&val(no_ts));
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].started_at, None);
    }

    #[test]
    fn turn_stamps_agree_with_the_synthesized_event_window() {
        // Both paths derive from the same span helpers, so a turn can never land
        // outside the events reconstructed from the same thread.
        let turns = parse_zed_thread(&val(V3));
        let sess = parse_zed_session(&val(V3)).expect("session parses");
        let first_ev = sess.events.iter().map(|e| e.ts).min().unwrap();
        let last_ev = sess.events.iter().map(|e| e.ts).max().unwrap();
        for t in &turns {
            let ms = t.started_at.unwrap().timestamp_millis();
            assert!(
                (first_ev..=last_ev).contains(&ms),
                "turn {ms} outside [{first_ev}, {last_ev}]"
            );
        }
    }

    #[test]
    fn extract_model_reads_provider_and_model() {
        assert_eq!(extract_model(&val(V3)), Some(("copilot_chat".into(), "GPT-5".into())));
        assert_eq!(extract_model(&val(V2)), Some(("ollama".into(), "gemma4:latest".into())));
        assert_eq!(extract_model(&val("{}")), None);
    }

    #[test]
    fn extract_tokens_sums_request_usage_and_prefers_cumulative() {
        // Per-request map (the shape seen in real v0.3.0 threads): sum across requests.
        let per_req = r#"{"request_token_usage":{
            "r1":{"input_tokens":12427,"output_tokens":406},
            "r2":{"input_tokens":13448,"output_tokens":1}
        }}"#;
        let pr = extract_tokens(&val(per_req)).expect("usage parsed");
        assert_eq!(pr.total_input(), 25875, "summed across requests");
        assert_eq!(pr.output, 407);
        // Populated cumulative summary wins over the request map, and folds cache into input.
        let cumulative = r#"{"cumulative_token_usage":{"input_tokens":100,"cache_read_input_tokens":900,"output_tokens":50},
                             "request_token_usage":{"r1":{"input_tokens":1,"output_tokens":1}}}"#;
        let cu = extract_tokens(&val(cumulative)).expect("usage parsed");
        assert_eq!(cu.input, 100, "cumulative preferred, and cache is NOT folded in");
        assert_eq!(cu.cache_read, Some(900));
        assert_eq!(cu.total_input(), 1000, "the folded meaning remains available");
        // No usage recorded ⇒ honest-None, never a fabricated (0,0).
        assert_eq!(extract_tokens(&val(r#"{"messages":[]}"#)), None);
        assert_eq!(extract_tokens(&serde_json::Value::Null), None);
    }

    #[test]
    fn parse_v3_tagged_pairs_turns_excluding_thinking_and_tooluse() {
        let turns = parse_zed_thread(&val(V3));
        assert_eq!(turns.len(), 2, "two user prompts ⇒ two turns");
        assert_eq!(turns[0].turn_index, 1);
        assert_eq!(turns[0].user_text.as_deref(), Some("fix the toc builder"));
        assert_eq!(turns[0].assistant_text, "On it.", "Thinking + ToolUse excluded from prose");
        assert_eq!(turns[1].user_text.as_deref(), Some("now add a test"));
        assert_eq!(turns[1].assistant_text, "Added.");
    }

    #[test]
    fn parse_v2_flat_pairs_turns() {
        let turns = parse_zed_thread(&val(V2));
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].user_text.as_deref(), Some("check the front-matter toc"));
        assert_eq!(turns[0].assistant_text, "Checking.");
    }

    #[test]
    fn parse_session_v3_reconstructs_events_and_cwd() {
        let s = parse_zed_session(&val(V3)).unwrap();
        assert_eq!(s.cwds, vec!["/Users/dev/Developer/rokkit".to_string()]);
        let kinds: Vec<&str> = s.events.iter().map(|e| e.event_type.as_str()).collect();
        assert_eq!(kinds, vec!["UserPromptSubmit", "PostToolUse", "UserPromptSubmit", "Stop"]);
        assert_eq!(s.events[0].prompt.as_deref(), Some("fix the toc builder"));
        let tool = s.events.iter().find(|e| e.event_type == "PostToolUse").unwrap();
        assert_eq!(tool.tool_name.as_deref(), Some("edit_file"));
        assert_eq!(
            tool.file_path.as_deref(),
            Some("/Users/dev/Developer/rokkit/src/toc.ts"),
            "file_path mined from raw_input"
        );
    }

    #[test]
    fn parse_session_timestamps_span_snapshot_to_updated_at() {
        let s = parse_zed_session(&val(V3)).unwrap();
        let start = parse_iso_ms("2026-05-15T10:00:00.000Z").unwrap();
        let end = parse_iso_ms("2026-05-15T10:30:00.000Z").unwrap();
        assert_eq!(s.events.first().unwrap().ts, start, "first event at snapshot start");
        assert_eq!(s.events.last().unwrap().ts, end, "Stop at updated_at (end)");
        // monotonic non-decreasing
        assert!(s.events.windows(2).all(|w| w[0].ts <= w[1].ts));
    }

    #[test]
    fn parse_session_v2_uses_tool_input_path() {
        let s = parse_zed_session(&val(V2)).unwrap();
        assert_eq!(s.cwds, vec!["/Users/dev/Developer/dbd".to_string()]);
        let tool = s.events.iter().find(|e| e.event_type == "PostToolUse").unwrap();
        assert_eq!(tool.tool_name.as_deref(), Some("find_path"));
        assert_eq!(tool.file_path.as_deref(), Some("/Users/dev/Developer/dbd/src/toc.rs"));
    }

    #[test]
    fn parse_session_none_without_events() {
        assert!(parse_zed_session(&val(r#"{"messages":[]}"#)).is_none());
        assert!(parse_zed_session(&serde_json::Value::Null).is_none());
    }

    #[test]
    fn malformed_content_yields_no_turns() {
        assert!(parse_zed_thread(&serde_json::Value::Null).is_empty());
        assert!(parse_zed_thread(&val(r#"{"messages":"oops"}"#)).is_empty());
    }

    /// A thread JSON past the old 16MiB reject: padding in one user
    /// message, shaped exactly like a real long thread.
    fn oversized_thread_json() -> String {
        let pad = "x".repeat(17 * 1024 * 1024);
        format!(
            r#"{{
      "version": "0.3.0",
      "updated_at": "2026-05-15T10:30:00.000Z",
      "model": {{"provider": "copilot_chat", "model": "GPT-5"}},
      "initial_project_snapshot": {{
        "timestamp": "2026-05-15T10:00:00.000Z",
        "worktree_snapshots": [{{"worktree_path": "/tmp/big"}}]
      }},
      "messages": [
        {{"User": {{"content": [{{"Text": "{pad}"}}]}}}},
        {{"Agent": {{"content": [{{"Text": "done"}}]}}}}
      ]
    }}"#
        )
    }

    #[test]
    fn an_oversized_thread_parses_from_the_stream() {
        let big = oversized_thread_json();
        assert!(big.len() > 16 * 1024 * 1024, "fixture exceeds the old reject cap");
        let v = thread_value_from_stream(std::io::Cursor::new(big.as_bytes()), STREAM_CAP_BYTES)
            .expect("oversized thread parses from the stream");
        let parsed = parse_zed_value(&v);
        assert_eq!(parsed.turns.len(), 1);
        assert_eq!(parsed.model, Some(("copilot_chat".to_string(), "GPT-5".to_string())));
    }

    #[test]
    fn a_stream_past_the_cap_is_none_not_a_panic() {
        let big = oversized_thread_json();
        assert!(
            thread_value_from_stream(std::io::Cursor::new(big.as_bytes()), 1024).is_none(),
            "truncated by the cap fails the parse, never panics"
        );
        assert!(
            thread_value_from_stream(std::io::Cursor::new(&b"not json"[..]), STREAM_CAP_BYTES)
                .is_none()
        );
    }
}
