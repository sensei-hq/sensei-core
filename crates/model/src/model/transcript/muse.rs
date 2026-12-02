//! Muse transcript adapter (#348). Reads
//! `$XDG_DATA_HOME/muse/sessions/YYYY/MM/DD/<session_id>/session.jsonl`;
//! the directory name is the session id, prefixed `muse-` (both harnesses
//! mint UUIDs, so the bare stem would collide with Claude's).
//!
//! Each line is a JSON record; transaction frames (with `children`) and
//! `omitted_record` markers are skipped. A turn spans one run's `started`
//! (the user prompt) to its `terminal`; the assistant prose is the
//! `assistant_message_committed` texts. Origin comes from the matching
//! `user_intent` record (`chat` on `main` is human; anything else is
//! automated). Usage sums per `usage_id` (Claude's dedup pattern);
//! per-turn facts ride `owner.run_id`.

use super::{
    MAX_LINE_BYTES, MAX_TRANSCRIPT_BYTES, MAX_TURN_CHARS, ParsedTranscript, SessionTokens,
    SynthEvent, TranscriptAdapter, TranscriptMessage, TranscriptTurn, TurnFacts, UnitRef,
    add_reported,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// File mtime as epoch nanoseconds (the cursor change-stamp). `None` if the
/// file is gone / unreadable.
fn mtime_ns(path: &Path) -> Option<i64> {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos() as i64)
}

pub struct MuseAdapter {
    root: PathBuf,
}

impl MuseAdapter {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

impl TranscriptAdapter for MuseAdapter {
    fn source(&self) -> &'static str {
        "muse"
    }
    fn host(&self) -> Option<&'static str> {
        None
    }
    fn family(&self) -> &'static str {
        "muse"
    }

    fn units(&self) -> Vec<UnitRef> {
        // Layout: <root>/YYYY/MM/DD/<session_id>/session.jsonl. Four levels
        // of read_dir, no recursion: anything else in the tree (tool-outputs,
        // subagent logs, workflow journals) is out of transcript scope.
        let mut units = Vec::new();
        let Ok(years) = std::fs::read_dir(&self.root) else { return units };
        for y in years.flatten() {
            let Ok(months) = std::fs::read_dir(y.path()) else { continue };
            for m in months.flatten() {
                let Ok(days) = std::fs::read_dir(m.path()) else { continue };
                for d in days.flatten() {
                    let Ok(sessions) = std::fs::read_dir(d.path()) else { continue };
                    for s in sessions.flatten() {
                        let p = s.path().join("session.jsonl");
                        if p.is_file()
                            && let Some(stamp) = mtime_ns(&p)
                        {
                            units.push(UnitRef { key: p.to_string_lossy().into_owned(), stamp });
                        }
                    }
                }
            }
        }
        units
    }

    fn stamp_for(&self, key: &str) -> Option<i64> {
        mtime_ns(Path::new(key))
    }

    fn session_id_for(&self, key: &str) -> Option<String> {
        // The session dir name, prefixed: both harnesses mint UUIDs, so the
        // bare stem would collide with Claude's session ids.
        Path::new(key)
            .parent()
            .and_then(|d| d.file_name())
            .and_then(|s| s.to_str())
            .map(|stem| format!("muse-{stem}"))
    }

    fn load_content(&self, key: &str) -> Option<String> {
        let path = Path::new(key);
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if size > MAX_TRANSCRIPT_BYTES {
            tracing::warn!(
                file = key,
                size_mb = size / 1_048_576,
                "transcript ingest: skipping oversized transcript"
            );
            return None;
        }
        std::fs::read_to_string(path)
            .map_err(|e| tracing::debug!(error = %e, file = key, "muse: read transcript failed"))
            .ok()
    }

    /// Streamed like Claude's: line by line, lossy, so a transcript of any
    /// size reads in bounded memory and one bad line costs only itself.
    fn parse_file(&self, key: &str) -> Option<ParsedTranscript> {
        let failed = std::cell::Cell::new(false);
        let lines = || -> Option<_> {
            use std::io::BufRead;
            let f = std::fs::File::open(key)
                .map_err(
                    |e| tracing::debug!(error = %e, file = key, "muse: open transcript failed"),
                )
                .ok()?;
            let failed = &failed;
            Some(std::io::BufReader::new(f).split(b'\n').map_while(move |r| match r {
                Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
                Err(e) => {
                    tracing::warn!(error = %e, file = key, "muse: transcript read failed mid-file");
                    failed.set(true);
                    None
                }
            }))
        };
        let parsed = parse_muse_lines(lines()?);
        (!failed.get()).then_some(parsed)
    }

    fn parse(&self, content: &str) -> ParsedTranscript {
        parse_muse_lines(content.lines())
    }
}

/// One run's accumulation: a run is one prompt cycle (`started` …
/// `terminal`), and becomes one turn when its prompt is non-blank.
#[derive(Default)]
struct RunAcc {
    prompt: Option<String>,
    started_at: Option<chrono::DateTime<chrono::Utc>>,
    assistant: Vec<String>,
    reasoning: Vec<String>,
    reasoning_summary: Vec<String>,
    tool_events: Vec<SynthEvent>,
}

/// One usage reading: the owning run, input/output/cache/reasoning, at-ms.
type UsageQty = (String, i64, i64, i64, i64, Option<i64>);

fn str_field(v: &serde_json::Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(str::to_string)
}

fn i64_field(v: &serde_json::Value, key: &str) -> Option<i64> {
    v.get(key).and_then(|x| x.as_i64())
}

/// `recorded_at` is epoch MICROSECONDS; turns want a DateTime, events ms.
fn recorded_at(v: &serde_json::Value) -> Option<i64> {
    v.get("recorded_at").and_then(|x| x.as_i64())
}

fn parse_muse_lines<L: AsRef<str>>(lines: impl Iterator<Item = L>) -> ParsedTranscript {
    // Pass 1: user intents (origin per run) + session-level facts. Intents
    // normally precede their run, but origin is assigned at the end so the
    // parse is order-free.
    let mut intents: HashMap<String, (String, String)> = HashMap::new();
    let mut model: Option<(String, String)> = None;
    let mut cwds: Vec<String> = Vec::new();
    let mut push_cwd = |c: Option<String>| {
        if let Some(c) = c
            && !cwds.contains(&c)
        {
            cwds.push(c);
        }
    };

    // Pass 2 state: runs in first-seen order, usage by id.
    let mut runs: HashMap<String, RunAcc> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut usages: HashMap<String, UsageQty> = HashMap::new();

    // Two passes over re-iterable lines is simplest, but parse_file streams
    // once — so collect the parsed records first (values only; the raw text
    // is dropped as it is read).
    let mut records: Vec<serde_json::Value> = Vec::new();
    for line in lines {
        let line = line.as_ref();
        if line.trim().is_empty() || line.len() > MAX_LINE_BYTES {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        // Transaction frames (nested `children`) and compaction markers
        // carry no turn content.
        if v.get("children").is_some() || v.get("omitted_record").is_some() {
            continue;
        }
        records.push(v);
    }

    for v in &records {
        match v.get("payload_type").and_then(|t| t.as_str()) {
            Some("runtime.user_intent.accepted") => {
                if let (Some(id), Some(p)) = (
                    v.get("payload").and_then(|p| p.get("intent_id")).and_then(|i| i.as_str()),
                    v.get("payload"),
                ) {
                    let surface =
                        p.get("surface").and_then(|s| s.as_str()).unwrap_or("").to_string();
                    let kind = p
                        .get("semantic_kind")
                        .and_then(|k| k.get("kind"))
                        .and_then(|k| k.as_str())
                        .unwrap_or("")
                        .to_string();
                    intents.insert(id.to_string(), (surface, kind));
                }
            }
            Some("runtime.session.metadata") => {
                if model.is_none()
                    && let Some(r) = v.get("payload").and_then(|p| p.get("record"))
                    && let (Some(pv), Some(m)) =
                        (str_field(r, "provider_id"), str_field(r, "model_id"))
                {
                    model = Some((pv, m));
                }
                if let Some(r) = v.get("payload").and_then(|p| p.get("record")) {
                    push_cwd(str_field(r, "workspace_root"));
                }
            }
            Some("runtime.session.route_facts") => {
                if let Some(r) = v.get("payload").and_then(|p| p.get("record")) {
                    push_cwd(str_field(r, "cwd"));
                }
            }
            Some("run.model.configured") => {
                if model.is_none()
                    && let Some(r) = v.get("payload").and_then(|p| p.get("record"))
                    && let (Some(pv), Some(m)) =
                        (str_field(r, "provider_id"), str_field(r, "model_id"))
                {
                    model = Some((pv, m));
                }
            }
            _ => {}
        }
    }

    for v in &records {
        if v.get("payload_type").and_then(|t| t.as_str()) != Some("runtime.session") {
            continue;
        }
        let Some(payload) = v.get("payload") else { continue };
        if payload.get("kind").and_then(|k| k.as_str()) != Some("run") {
            continue;
        }
        let run_id = match payload.get("run_id").and_then(|r| r.as_str()) {
            Some(id) => id.to_string(),
            None => continue,
        };
        let Some(event) = payload.get("event") else { continue };
        let kind = event.get("kind").and_then(|k| k.as_str()).unwrap_or("");
        let at_ms = recorded_at(v).map(|micros| micros / 1000);
        let at_dt = recorded_at(v).and_then(chrono::DateTime::from_timestamp_micros);
        let acc = runs.entry(run_id.clone()).or_insert_with(|| {
            order.push(run_id.clone());
            RunAcc::default()
        });
        match kind {
            "started" => {
                if let Some(p) = event.get("prompt").and_then(|p| p.as_str()) {
                    let p = p.trim();
                    if !p.is_empty() {
                        acc.prompt = Some(p.to_string());
                        acc.started_at = at_dt;
                    }
                }
            }
            "assistant_message_committed" => {
                if let Some(t) = event.get("text").and_then(|t| t.as_str())
                    && !t.trim().is_empty()
                {
                    acc.assistant.push(t.to_string());
                }
            }
            "reasoning_committed" => {
                // Raw reasoning, ingested per the reviewed decision (#534):
                // kept verbatim in attrs, never in the response prose.
                if let Some(t) = event.get("text").and_then(|t| t.as_str())
                    && !t.trim().is_empty()
                {
                    acc.reasoning.push(t.to_string());
                }
            }
            "reasoning_summary_committed" => {
                if let Some(t) = event.get("text").and_then(|t| t.as_str())
                    && !t.trim().is_empty()
                {
                    acc.reasoning_summary.push(t.to_string());
                }
            }
            "assistant_tool_calls_committed" => {
                if let Some(calls) = event.get("tool_calls").and_then(|c| c.as_array()) {
                    for c in calls {
                        let name = c.get("name").and_then(|n| n.as_str()).map(str::to_string);
                        // `args` is a JSON-encoded STRING, not an object.
                        let input = c
                            .get("args")
                            .and_then(|a| a.as_str())
                            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
                        acc.tool_events.push(SynthEvent {
                            event_type: "PostToolUse".to_string(),
                            tool_name: name,
                            file_path: None,
                            prompt: None,
                            tool_input: input,
                            ts: at_ms.unwrap_or(0),
                        });
                    }
                }
            }
            "goal_usage_attribution" => {
                if let Some(r) = event.get("record") {
                    let id = r.get("usage_id").and_then(|u| u.as_str()).map(str::to_string);
                    let q = r.get("quantity");
                    let qty = (
                        run_id.clone(),
                        q.and_then(|q| i64_field(q, "input_tokens")).unwrap_or(0),
                        q.and_then(|q| i64_field(q, "output_tokens")).unwrap_or(0),
                        q.and_then(|q| i64_field(q, "cached_tokens")).unwrap_or(0),
                        q.and_then(|q| i64_field(q, "reasoning_tokens")).unwrap_or(0),
                        at_ms,
                    );
                    match id {
                        Some(id) => {
                            usages.entry(id).or_insert(qty);
                        }
                        // No id: key by position so two id-less records
                        // never collapse into one (Claude's `line:<n>`).
                        None => {
                            usages.insert(format!("noid:{}:{}", order.len(), usages.len()), qty);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Runs to turns, in first-seen order. A run without a blank-free prompt
    // is not a turn (a continuation tick, an empty retry).
    let mut turn_of_run: HashMap<String, i32> = HashMap::new();
    let mut turns: Vec<TranscriptTurn> = Vec::new();
    let mut events: Vec<SynthEvent> = Vec::new();
    for run_id in &order {
        let acc = &runs[run_id];
        let Some(prompt) = acc.prompt.clone() else { continue };
        let idx = turns.len() as i32;
        turn_of_run.insert(run_id.clone(), idx);
        let origin = match intents.get(run_id) {
            None => "human".to_string(),
            Some((surface, kind)) if surface == "main" && kind == "chat" => "human".to_string(),
            Some((surface, kind)) => format!("{surface}:{kind}"),
        };
        let mut assistant = acc.assistant.join("\n");
        if assistant.len() > MAX_TURN_CHARS {
            assistant.truncate(MAX_TURN_CHARS);
        }
        let mut attrs = serde_json::Map::new();
        if !acc.reasoning.is_empty() {
            attrs.insert("reasoning".into(), serde_json::Value::String(acc.reasoning.join("\n")));
        }
        if !acc.reasoning_summary.is_empty() {
            attrs.insert(
                "reasoning_summary".into(),
                serde_json::Value::String(acc.reasoning_summary.join("\n")),
            );
        }
        let mut facts = TurnFacts::default();
        for (uid, (r, i, o, c, _, _)) in &usages {
            if r != run_id {
                continue;
            }
            // Same dedup shape as merge_facts: each usage id counts once.
            if !facts.counted_messages.insert(uid.clone()) {
                continue;
            }
            add_reported(&mut facts.tokens_in, Some(*i));
            add_reported(&mut facts.tokens_out, Some(*o));
            add_reported(&mut facts.cache_read, Some(*c));
        }
        turns.push(TranscriptTurn {
            turn_index: idx,
            origin,
            prompt_id: Some(run_id.clone()),
            user_text: Some(prompt.clone()),
            assistant_text: assistant,
            started_at: acc.started_at,
            attrs: serde_json::Value::Object(attrs),
            facts,
            intent: None,
        });
        events.push(SynthEvent {
            event_type: "UserPromptSubmit".to_string(),
            tool_name: None,
            file_path: None,
            prompt: Some(prompt),
            tool_input: None,
            ts: acc.started_at.map(|dt| dt.timestamp_millis()).unwrap_or(0),
        });
        events.extend(acc.tool_events.iter().cloned());
    }

    // Session-grain tokens: every distinct usage id summed once (Claude's
    // per-message pattern). `reported: false` zero-rows add nothing; a
    // session with no usage records stays None (honest-empty).
    let mut seen_ids: HashSet<&String> = HashSet::new();
    let mut tokens: Option<SessionTokens> = None;
    let mut messages: Vec<TranscriptMessage> = Vec::new();
    let mut usage_list: Vec<(&String, &UsageQty)> = usages.iter().collect();
    usage_list.sort_by(|a, b| a.0.cmp(b.0));
    for (uid, (run_id, i, o, c, r, at)) in usage_list {
        if !seen_ids.insert(uid) {
            continue;
        }
        let t = tokens.get_or_insert_with(SessionTokens::default);
        t.input += *i;
        t.output += *o;
        t.cache_read = Some(t.cache_read.unwrap_or(0) + *c);
        t.reasoning = Some(t.reasoning.unwrap_or(0) + *r);
        messages.push(TranscriptMessage {
            message_id: (*uid).clone(),
            turn_index: turn_of_run.get(run_id).copied(),
            at: *at,
            model: model.clone().map(|(_, m)| m).unwrap_or_default(),
            speed: None,
            inference_geo: None,
            service_tier: None,
            input: *i,
            cache_write_5m: 0,
            cache_write_1h: 0,
            // true: the record enumerates every token class, so both cache
            // writes are known-zero, not unknown.
            cache_split_known: true,
            cache_read: *c,
            output: *o,
            thinking: Some(*r),
        });
    }
    // No usage at all: None, never a fabricated zero row. With usage,
    // cache_write is known-zero (Muse's records enumerate every token
    // class and carry none), matching the per-message rows.
    if seen_ids.is_empty() {
        tokens = None;
    } else if let Some(t) = tokens.as_mut() {
        t.cache_write = Some(t.cache_write.unwrap_or(0));
    }

    ParsedTranscript { turns, cwds, events, model, tokens, messages }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_text() -> String {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../senseid/tests/fixtures/transcripts/muse/session-basic.jsonl");
        std::fs::read_to_string(&p).unwrap()
    }

    fn parsed() -> super::super::ParsedTranscript {
        let adapter = MuseAdapter::new(PathBuf::from("/nonexistent"));
        adapter.parse(&fixture_text())
    }

    #[test]
    fn fixture_yields_one_human_turn_with_prompt_and_prose() {
        let p = parsed();
        assert_eq!(p.turns.len(), 1);
        let t = &p.turns[0];
        assert_eq!(t.origin, "human");
        assert!(t.user_text.as_deref().unwrap_or_default().contains("juliet echo lima"));
        assert!(t.assistant_text.contains("lima alpha november"));
    }

    #[test]
    fn fixture_reports_model_cwds_and_split_tokens() {
        let p = parsed();
        assert_eq!(p.model, Some(("meta".to_string(), "muse-spark-1.3-contributor".to_string())));
        assert_eq!(p.cwds, vec!["/Users/dev/Projects/widget-api/main".to_string()]);
        let t = p.tokens.expect("usage must be reported");
        assert_eq!((t.input, t.output), (247095, 2666));
        assert_eq!(t.cache_read, Some(126434));
        assert_eq!(t.reasoning, Some(1605));
        assert_eq!(t.cache_write, Some(0));
    }
}
