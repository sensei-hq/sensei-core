//! Process-quality analyzer (spec 2026-08-20) — the first LLM-derived judgment
//! pass over the transcript corpus.
//!
//! For each measurable session that hasn't been scored yet, load its
//! `transcript_turns`, ask the embedded gateway **`reasoning`** chain (local
//! gemma4, embedded-first #79) for four process-quality judgments, and persist
//! them into `sessions.props.process` + `session_process_evidence`, stamping the
//! `process_analyzed_at` watermark. A `session_outcomes`-style aggregator later
//! rolls these into day-grain metrics.
//!
//! Discipline (spec D5/D7): every non-null judgment MUST quote a real
//! `transcript_turns.turn_index` — a judgment the model can't ground in an
//! existing turn is DROPPED, never stored. A model error / timeout / unparseable
//! response leaves the session unscored (watermark NOT advanced, retried next
//! tick) — never a fabricated judgment. Runs downstream of ingest, on the daily
//! full-refresh window; never inline with capture.

use crate::tasks::Task;
use crate::tasks::executor::TaskContext;
use sensei_transcript::TranscriptTurn;

/// Sessions scored per workspace per tick — the batch cap so one workspace can't
/// dominate the queue on a hot tick. Config `process.batch_per_tick` overrides.
const DEFAULT_BATCH_PER_TICK: i64 = 25;
/// Output budget for the reasoning call. gemma4 (the reasoning chain's model) is a
/// THINKING model — it spends tokens reasoning internally BEFORE emitting the JSON,
/// so too small a budget is exhausted mid-thought and returns EMPTY content
/// (`done_reason=length`, no JSON → fail-open). Verified: 800 → empty on a real
/// transcript; 3000 → completes (`done_reason=stop`) with valid JSON. GPU-OOM
/// pressure is bounded by the INPUT caps below (turns/chars) + routing to ollama
/// (which manages its own memory), not by starving the output budget.
const MAX_TOKENS: u32 = 3000;
/// Skip transcripts with fewer than this many turns — too little to judge, and a
/// judgment would be noise. Such a session is watermarked as scored-with-nothing
/// (all-N/A), so it isn't re-read every tick.
const MIN_TURNS: usize = 2;
/// Cap turns fed to the model (head+tail window); the middle is elided with an
/// explicit marker so truncation is never silent.
const MAX_TURNS_FED: usize = 30;
/// Cap each turn's text so one giant turn can't blow the context.
const MAX_TURN_CHARS: usize = 600;
/// Hard ceiling on the WHOLE transcript prompt (chars). The embedded reasoning
/// model OOMs its GPU context on large inputs, so past this the tail is dropped
/// with an explicit marker — a belt-and-suspenders bound on top of the per-turn +
/// turn-count caps, so even pathological turns can't blow the budget.
const MAX_PROMPT_CHARS: usize = 16_000;

/// The occurrence signals — stored as `{present: bool|null}`, aggregated as
/// rates. `spec_depth` (a 0-5 magnitude) is handled separately.
/// The stage vocabulary, matching `sensei.work_stage`. A value outside this set
/// is discarded rather than coerced — a rollup that buckets an unrecognised
/// stage into a default reports a guess as a measurement.
pub const WORK_STAGES: [&str; 7] =
    ["explore", "analyze", "plan", "build", "verify", "fix", "operate"];

pub const OCCURRENCE_SIGNALS: [&str; 3] =
    ["spec_deviation", "refuted_findings", "incomplete_analysis_llm"];

/// Facet-pass vocabularies (B1, spec 2026-08-26; build plan 04-build-plan).
/// Closed lists: a value outside them is discarded at parse, never stored —
/// the rollups group by these, and a model-invented category would silently
/// become its own bucket. Frozen for the pilot (build plan B6); changes ship
/// after review, in one place here.
pub const GOAL_OUTCOMES: [&str; 6] =
    ["completed", "mostly_achieved", "partial", "blocked", "abandoned", "unclear"];

/// Starter goal-tag vocabulary. The retrospective spec left the list open
/// (per-ACP question); this is the owned starting set, frozen at pilot.
pub const GOAL_TAGS: [&str; 8] = [
    "feature_implementation",
    "bug_fix",
    "refactor",
    "investigation",
    "testing",
    "documentation",
    "operations",
    "learning",
];

/// Friction-tag vocabulary from the build plan (B1): the versioned list the
/// analyzer may emit. A friction with no name here is unrecorded, however
/// real — the list grows by review, not by model invention.
pub const FRICTION_TAGS: [&str; 8] = [
    "silent_assumption",
    "lost_context",
    "weak_verification",
    "edit_before_read",
    "retry_storm",
    "context_pressure",
    "scope_deviation",
    "thin_spec",
];

/// Facet vocabulary is owned by the model crate (one list, read downward
/// by the analyzer and the profile aggregator); re-exported here so the
/// prompt/parse tests keep one import path.
pub use sensei_model::skill_facets::{SKILL_FACETS, SKILL_LEVELS};

const SYSTEM: &str = "You are a meticulous engineering reviewer auditing ONE AI coding session from its \
transcript. Judge only what the transcript shows; never invent. Treat the plan the assistant states in \
its OWN opening turns as the session's spec. Return ONLY a JSON object with these keys:\n\
- spec_depth: {\"score\": <0-5 or null>, \"evidence\": [{\"turn\": int, \"quote\": str, \"kind\": \"plan\"}], \"note\": str}. \
How complete/observable the STATED plan was before implementation (acceptance criteria, inputs/outputs/deps, \
no TBDs). 5=hand-to-an-autonomous-run deep, 1=one vague line. Quote the plan turn(s). score null (and no \
evidence) if the session has NO plan-like opening.\n\
- spec_deviation: {\"present\": <true|false|null>, \"evidence\": [{\"turn\": int, \"quote\": str, \"kind\": \"plan\"|\"action\"}], \"note\": str}. \
present=true if the implementation departed from that stated plan (unplanned scope, 'instead of X do Y' pivots, \
dropped items) — quote the plan turn AND the deviating turn. present=false if it followed the plan. present=null \
if there was NO stated plan.\n\
- refuted_findings: {\"present\": <true|false>, \"evidence\": [{\"turn\": int, \"quote\": str, \"kind\": \"assertion\"|\"retraction\"}], \"note\": str}. \
present=true if the ASSISTANT asserted a finding it later reversed ITSELF (not a user correction) — quote the \
assertion turn AND the retraction turn. present=false otherwise.\n\
- incomplete_analysis_llm: {\"present\": <true|false>, \"evidence\": [{\"turn\": int, \"quote\": str}], \"note\": str}. \
present=true if the assistant built/concluded before understanding — 'I misread', 'let me actually check', \
're-read' retractions of its OWN understanding — quote the turn. present=false otherwise.\n\
- stage: one of \"explore\"|\"analyze\"|\"plan\"|\"build\"|\"verify\"|\"fix\"|\"operate\", or null. \
Which stage of the work this session was MOSTLY doing: explore=orienting in unfamiliar code, \
analyze=diagnosing a specific problem, plan=designing before implementing, build=writing new \
behaviour, verify=testing/reviewing existing behaviour, fix=repairing something known broken, \
operate=deploying/releasing/infrastructure. Use null if the session genuinely spans several with \
no dominant one — do NOT guess.\n\
- underlying_goal: {\"text\": str|null, \"evidence\": [{\"turn\": int, \"quote\": str, \"kind\": \"goal\"}]}. \
One sentence: what the person was trying to achieve. text null unless evidence quotes real turns. \
- goal_outcome: one of \"completed\"|\"mostly_achieved\"|\"partial\"|\"blocked\"|\"abandoned\"|\"unclear\", or null. \
Whether that goal landed. null unless underlying_goal is grounded. \
- primary_success: {\"text\": str, \"evidence\": [{\"turn\": int, \"quote\": str, \"kind\": \"result\"}]}. \
What went best, one short phrase. text \"\" when nothing went notably well; non-empty text REQUIRES evidence. \
- friction_detail: str. One sentence naming what got in the way; \"\" when the session ran clean. \
- goal_tags: [{\"value\": one of \"feature_implementation\"|\"bug_fix\"|\"refactor\"|\"investigation\"|\"testing\"|\"documentation\"|\"operations\"|\"learning\", \"weight\": 1-3, \"evidence\": [{\"turn\": int, \"quote\": str, \"kind\": \"goal\"}]}]. \
Kinds of work in this session, dominant first. ONLY those values; each entry REQUIRES evidence. \
- friction_tags: [{\"value\": one of \"silent_assumption\"|\"lost_context\"|\"weak_verification\"|\"edit_before_read\"|\"retry_storm\"|\"context_pressure\"|\"scope_deviation\"|\"thin_spec\", \"weight\": 1-3, \"evidence\": [{\"turn\": int, \"quote\": str, \"kind\": \"friction\"}]}]. \
Frictions observed in this session. ONLY those values; each entry REQUIRES evidence. \
- skill_facets: [{\"facet\": \"F01\", \"level\": \"L1\", \"evidence\": [{\"turn\": int, \"quote\": str, \"kind\": str}]}]. \
Per-facet level calls for THIS episode ONLY where the transcript evidences the facet — omit a facet \
entirely when not evidenced (absence means not evidenced; never guess a level). At most one call per \
facet: the highest level this episode demonstrated (L1 sequence and deliver; L2 orchestrate in parallel; \
L3 adapt and assure). Facets: F01 Sequencing and orchestration; F02 Core depth; F03 Breadth and system \
comprehension; F04 Complexity handling; F05 Judgment and independence; F06 Execution craft; F07 AI \
direction; F08 AI output evaluation; F09 Automation leverage; F10 Innovation; F11 Communication \
clarity; F12 Problem framing and decomposition; F13 Intent and assumption handling; F14 Debugging and \
root-cause reasoning; F15 Cost and resource calibration; F16 Responsible practice; F17 Learning \
agility. Levels are only \"L1\"|\"L2\"|\"L3\". Every call REQUIRES evidence. \
RULES: whenever you set a score OR present=true, you MUST cite at least one evidence item quoting a turn index \
that EXISTS in the transcript. If you cannot quote a real turn, use score null / present=false. \
No prose outside the JSON.";

/// One session's judgments, validated + grounded. `judgments` is the jsonb
/// object stored under `props.process`; `evidence` is the flattened evidence rows.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionJudgment {
    pub judgments: serde_json::Value,
    /// The stage the session was mostly doing, when the model committed to one
    /// in the vocabulary. `None` covers both "declined to say" and "said
    /// something not in the enum" — both mean the session is excluded from
    /// stage rollups rather than defaulted into a bucket.
    pub stage: Option<String>,
    /// The facet reading (B1) when anything in it survived grounding —
    /// `None` means no facet record is written for this session.
    pub facets: Option<sensei_store::pg_store::SessionFacetDraft>,
    pub evidence: Vec<(String, i32, String, Option<String>)>,
    /// True when at least one signal produced a real, grounded value (a depth
    /// score, or a present=true occurrence). A clean session (all present=false)
    /// is a valid result but `scored_any` is false.
    pub scored_any: bool,
}

/// Compact a session's turns into the numbered transcript the model reads. Each
/// line is `[turn <i>] user: … / assistant: …`, clipped to [`MAX_TURN_CHARS`];
/// a head+tail window past [`MAX_TURNS_FED`] elides the middle with a marker
/// (never silent). Pure.
/// Deterministic tier-T1 signals (B3a, doc 02): counts computed from the
/// transcript itself, handed to the model as measured facts so it never
/// has to estimate them (the defence against hallucinated counts). Token
/// sums stay SPLIT (input/output/cache never folded — see `TurnFacts`)
/// and always travel with their coverage: a sum over turns that carried
/// no token data is a lower bound, labelled as such by the counts.
pub fn deterministic_signals(turns: &[TranscriptTurn]) -> serde_json::Value {
    let (mut input, mut output, mut cache_read, mut cache_write) = (0i64, 0i64, 0i64, 0i64);
    let (mut with_data, mut sidechain) = (0usize, 0usize);
    for t in turns {
        if t.facts.is_sidechain == Some(true) {
            sidechain += 1;
        }
        let mut any = false;
        if let Some(v) = t.facts.tokens_in {
            input = input.saturating_add(v.max(0));
            any = true;
        }
        if let Some(v) = t.facts.tokens_out {
            output = output.saturating_add(v.max(0));
            any = true;
        }
        if let Some(v) = t.facts.cache_read {
            cache_read = cache_read.saturating_add(v.max(0));
            any = true;
        }
        if let Some(v) = t.facts.cache_write {
            cache_write = cache_write.saturating_add(v.max(0));
            any = true;
        }
        if any {
            with_data += 1;
        }
    }
    serde_json::json!({
        "tokens": {
            "input": input,
            "output": output,
            "cache_read": cache_read,
            "cache_write": cache_write,
        },
        "turns_with_token_data": with_data,
        "turns_total": turns.len(),
        "sidechain_turns": sidechain,
    })
}

/// One tool event as the B3b signals consume it: name + file (when the
/// event names one). Extracted from stored hook events at the call site.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolEventFact {
    pub tool_name: String,
    pub file_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolKind {
    Read,
    Edit,
    Search,
    Other,
}

/// Adapter-agnostic tool-name classification (B3b measured heuristic,
/// documented): read-ish names before edit-ish would misclassify
/// `str_replace_editor`-style names, so edit markers win first.
fn tool_kind(name: &str) -> ToolKind {
    let n = name.to_ascii_lowercase();
    if ["edit", "write", "replace", "patch", "insert", "create_file", "notebook"]
        .iter()
        .any(|m| n.contains(m))
    {
        return ToolKind::Edit;
    }
    if ["grep", "glob", "search", "find_files", "list_files"].iter().any(|m| n.contains(m)) {
        return ToolKind::Search;
    }
    if ["read", "view", "cat_file", "open_file"].iter().any(|m| n.contains(m)) {
        return ToolKind::Read;
    }
    ToolKind::Other
}

/// B3b tool-event signals (doc 02 tier T1): edit-before-read bursts and
/// parallel-track interleaving, counted from the ordered tool events.
/// A file counts as "read first" when a Read/Search event names it
/// before the edit. File switches between adjacent file-bearing events
/// measure interleaving (the parallel-tracks proxy the transcript
/// alone supports — segment ids are a DB-turn concern, not events').
pub fn tool_event_signals(events: &[ToolEventFact]) -> serde_json::Value {
    let mut seen_read: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut edits_before_read = 0usize;
    let mut files_before_read: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut touched: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut edited: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut switches = 0usize;
    let mut prev_file: Option<&str> = None;
    for ev in events {
        let Some(file) = ev.file_path.as_deref() else { continue };
        touched.insert(file);
        if prev_file.is_some_and(|p| p != file) {
            switches += 1;
        }
        prev_file = Some(file);
        match tool_kind(&ev.tool_name) {
            ToolKind::Read | ToolKind::Search => {
                seen_read.insert(file);
            }
            ToolKind::Edit => {
                edited.insert(file);
                if !seen_read.contains(file) {
                    edits_before_read += 1;
                    files_before_read.insert(file);
                }
            }
            ToolKind::Other => {}
        }
    }
    let mut files_edited: Vec<&str> = edited.into_iter().collect();
    files_edited.sort_unstable();
    serde_json::json!({
        "events_total": events.len(),
        "edits_before_first_read": edits_before_read,
        "files_edited_before_read": files_before_read.len(),
        "distinct_files_touched": touched.len(),
        "file_switches": switches,
        // Stored for the cross-episode fast-accept signal (B3/F15,
        // #46): which files this session actually edited.
        "files_edited": files_edited,
    })
}

/// Correction recurrence after principle turns (B3b, doc 02 F17): a
/// correction that lands AFTER the user stated a principle counts as
/// recurrence — the principle did not hold. Class source: the stored
/// intent label when present, else the phrase list.
pub fn correction_recurrence_signals(turns: &[TranscriptTurn]) -> serde_json::Value {
    use sensei_transcript::intent::PromptClass;
    let (mut principles, mut corrections, mut after_principle) = (0usize, 0usize, 0usize);
    let mut principle_seen = false;
    for t in turns {
        let class = match &t.intent {
            Some(intent) => intent.class,
            None => super::turn_intent::phrase_label(t.user_text.as_deref().unwrap_or("")),
        };
        match class {
            PromptClass::Principle => {
                principles += 1;
                principle_seen = true;
            }
            PromptClass::Correction => {
                corrections += 1;
                if principle_seen {
                    after_principle += 1;
                }
            }
            PromptClass::Neither => {}
        }
    }
    serde_json::json!({
        "principle_turns": principles,
        "corrections_total": corrections,
        "corrections_after_principle": after_principle,
    })
}

/// [`deterministic_signals`] plus the B3b tool-event and recurrence
/// signals when events were loadable. `events = None` (load failed or
/// no events stored) omits `tool_events` entirely — not measured,
/// never a fabricated zero block.
pub fn deterministic_signals_with_events(
    turns: &[TranscriptTurn],
    events: Option<&[ToolEventFact]>,
) -> serde_json::Value {
    let mut signals = deterministic_signals(turns);
    if let Some(events) = events {
        signals["tool_events"] = tool_event_signals(events);
    }
    signals["correction_recurrence"] = correction_recurrence_signals(turns);
    signals
}

/// The prompt tail carrying the deterministic signals (T1): the model is
/// told to trust these counts over its own estimates.
pub fn measured_facts_block(signals: &serde_json::Value) -> String {
    format!(
        "\n\nMeasured facts (computed deterministically from the transcript — \
         trust these counts over your own estimates):\n{signals}"
    )
}

pub fn build_transcript_prompt(turns: &[TranscriptTurn]) -> String {
    let clip = |s: &str| -> String {
        let t = s.trim();
        if t.chars().count() > MAX_TURN_CHARS {
            let mut out: String = t.chars().take(MAX_TURN_CHARS).collect();
            out.push('…');
            out
        } else {
            t.to_string()
        }
    };
    let render = |t: &TranscriptTurn, buf: &mut String| {
        if let Some(u) = t.user_text.as_deref().map(clip).filter(|s| !s.is_empty()) {
            buf.push_str(&format!("[turn {}] user: {}\n", t.turn_index, u));
        }
        let a = clip(&t.assistant_text);
        if !a.is_empty() {
            buf.push_str(&format!("[turn {}] assistant: {}\n", t.turn_index, a));
        }
    };
    let mut s = String::from("Session transcript (turn indices are stable references):\n");
    if turns.len() <= MAX_TURNS_FED {
        for t in turns {
            render(t, &mut s);
        }
    } else {
        let head = MAX_TURNS_FED * 2 / 3;
        let tail = MAX_TURNS_FED - head;
        for t in &turns[..head] {
            render(t, &mut s);
        }
        s.push_str(&format!("[… {} middle turns elided …]\n", turns.len() - head - tail));
        for t in &turns[turns.len() - tail..] {
            render(t, &mut s);
        }
    }
    // Belt-and-suspenders: hard-cap the whole prompt so a pathological transcript
    // can't OOM the embedded model. Clip to the ceiling and mark the drop (never
    // silent), preserving the head (where the plan lives) over the tail.
    if s.chars().count() > MAX_PROMPT_CHARS {
        s = s.chars().take(MAX_PROMPT_CHARS).collect();
        s.push_str("\n[… transcript truncated to fit the model context …]");
    }
    s.push_str("\nReturn the JSON object only.");
    s
}

/// Parse + GROUND the model output against the turns that actually exist (spec
/// D5). Extracts the outermost `{...}`; for each of the four signals, keeps the
/// score ONLY when it is a real 0-5 number AND at least one evidence item quotes a
/// `turn` present in `valid_turns`; otherwise the signal is stored as `null`
/// (N/A) with no evidence. Returns `None` when there's no JSON object at all
/// (the caller then treats the session as unscored and retries) — distinct from a
/// parsed-but-all-null result (a real "nothing to judge", which IS a valid score).
pub fn parse_and_ground(
    output: &str,
    valid_turns: &std::collections::HashSet<i32>,
) -> Option<SessionJudgment> {
    let start = output.find('{')?;
    let end = output.rfind('}')?;
    if end <= start {
        return None;
    }
    let root: serde_json::Value = serde_json::from_str(&output[start..=end]).ok()?;

    let mut judgments = serde_json::Map::new();
    let mut evidence: Vec<(String, i32, String, Option<String>)> = Vec::new();
    let mut scored_any = false;

    // Collect a signal's grounded evidence — items quoting a turn that EXISTS.
    let grounded = |obj: Option<&serde_json::Value>| -> Vec<(i32, String, Option<String>)> {
        let mut out = Vec::new();
        if let Some(items) = obj.and_then(|o| o.get("evidence")).and_then(|e| e.as_array()) {
            for it in items {
                let turn = it.get("turn").and_then(|t| t.as_i64()).map(|t| t as i32);
                let quote =
                    it.get("quote").and_then(|q| q.as_str()).unwrap_or("").trim().to_string();
                let kind = it
                    .get("kind")
                    .and_then(|k| k.as_str())
                    .map(|k| k.trim().to_string())
                    .filter(|k| !k.is_empty());
                if let Some(turn) = turn
                    && valid_turns.contains(&turn)
                    && !quote.is_empty()
                {
                    out.push((turn, quote, kind));
                }
            }
        }
        out
    };
    let note_of = |obj: Option<&serde_json::Value>| -> String {
        obj.and_then(|o| o.get("note")).and_then(|n| n.as_str()).unwrap_or("").trim().to_string()
    };
    let ev_json = |ev: &[(i32, String, Option<String>)]| -> Vec<serde_json::Value> {
        ev.iter().map(|(t, q, k)| serde_json::json!({ "turn": t, "quote": q, "kind": k })).collect()
    };

    // ── spec_depth: a 0-5 MAGNITUDE, kept only when grounded in a plan quote ──
    {
        let obj = root.get("spec_depth");
        let note = note_of(obj);
        let score = obj
            .and_then(|o| o.get("score"))
            .and_then(|s| s.as_f64())
            .filter(|n| (0.0..=5.0).contains(n));
        let ev = grounded(obj);
        if let Some(score) = score
            && !ev.is_empty()
        {
            scored_any = true;
            judgments.insert(
                "spec_depth".into(),
                serde_json::json!({ "score": score, "evidence": ev_json(&ev), "note": note }),
            );
            for (t, q, k) in ev {
                evidence.push(("spec_depth".into(), t, q, k));
            }
        } else {
            // No plan / ungrounded score → N/A (never a fabricated magnitude).
            judgments
                .insert("spec_depth".into(), serde_json::json!({ "score": null, "note": note }));
        }
    }

    // ── occurrence signals: `present` bool; TRUE requires grounded evidence,
    //    FALSE is a valid clean result, NULL only for spec_deviation w/o a plan ──
    for &sig in OCCURRENCE_SIGNALS.iter() {
        let obj = root.get(sig);
        let note = note_of(obj);
        // Only spec_deviation may be null (no stated plan to deviate from).
        let raw_present = obj.and_then(|o| o.get("present"));
        let is_null = sig == "spec_deviation" && raw_present.map(|v| v.is_null()).unwrap_or(false);
        if is_null {
            judgments.insert(sig.to_string(), serde_json::json!({ "present": null, "note": note }));
            continue;
        }
        let claimed = raw_present.and_then(|v| v.as_bool()).unwrap_or(false);
        let ev = grounded(obj);
        // present=true survives ONLY if grounded in ≥1 existing turn (spec D5);
        // an ungrounded "true" is coerced to false, not counted.
        if claimed && !ev.is_empty() {
            scored_any = true;
            judgments.insert(
                sig.to_string(),
                serde_json::json!({ "present": true, "evidence": ev_json(&ev), "note": note }),
            );
            for (t, q, k) in ev {
                evidence.push((sig.to_string(), t, q, k));
            }
        } else {
            judgments
                .insert(sig.to_string(), serde_json::json!({ "present": false, "note": note }));
        }
    }

    // Only a value in the vocabulary survives. A model that answers "coding" or
    // "Build " must not become a bucket nobody defined.
    let stage = root
        .get("stage")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| WORK_STAGES.contains(&s.as_str()));

    // ── Skill facet judgements (B2, doc 02 T3): one grounded level call per
    //    facet into props.process.facets; evidence signal = facet id.
    //    Absence = not evidenced (doc 02 rule 3) — nothing stored.
    {
        let mut skill_map = serde_json::Map::new();
        if let Some(arr) = root.get("skill_facets").and_then(|v| v.as_array()) {
            for item in arr {
                let facet = item
                    .get("facet")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_ascii_uppercase());
                let level = item
                    .get("level")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_ascii_uppercase());
                let (Some(facet), Some(level)) = (facet, level) else { continue };
                if !SKILL_FACETS.iter().any(|(id, _)| *id == facet)
                    || !SKILL_LEVELS.contains(&level.as_str())
                {
                    continue;
                }
                let ev = grounded(Some(item));
                if ev.is_empty() || skill_map.contains_key(&facet) {
                    continue;
                }
                for (t, q, k) in ev {
                    let row = (facet.clone(), t, q, k);
                    if !evidence.contains(&row) {
                        evidence.push(row);
                    }
                }
                skill_map.insert(facet, serde_json::json!({"level": level}));
            }
        }
        if !skill_map.is_empty() {
            judgments.insert("facets".to_string(), serde_json::Value::Object(skill_map));
        }
    }

    // ── Facet pass (B1, D5): scalars and tags survive ONLY grounded in a
    //    real turn, exactly like the process signals above. An ungrounded
    //    underlying_goal drops the goal AND its outcome; a tag outside the
    //    closed vocabulary, or without grounded evidence, is dropped.
    let facets = {
        let text_of = |key: &str| -> String {
            root.get(key)
                .and_then(|o| o.get("text"))
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let push_ev =
            |signal: &str,
             ev: Vec<(i32, String, Option<String>)>,
             evidence: &mut Vec<(String, i32, String, Option<String>)>| {
                for (t, q, k) in ev {
                    let row = (signal.to_string(), t, q, k);
                    if !evidence.contains(&row) {
                        evidence.push(row);
                    }
                }
            };

        let goal_text = text_of("underlying_goal");
        let goal_ev = grounded(root.get("underlying_goal"));
        let underlying_goal = if !goal_text.is_empty() && !goal_ev.is_empty() {
            push_ev("underlying_goal", goal_ev, &mut evidence);
            Some(goal_text)
        } else {
            None
        };
        let goal_outcome = root
            .get("goal_outcome")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| underlying_goal.is_some() && GOAL_OUTCOMES.contains(&s.as_str()));

        let success_text = text_of("primary_success");
        let success_ev = grounded(root.get("primary_success"));
        let primary_success = if !success_text.is_empty() && !success_ev.is_empty() {
            push_ev("primary_success", success_ev, &mut evidence);
            success_text
        } else {
            String::new()
        };
        let friction_detail: String = root
            .get("friction_detail")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .chars()
            .take(500)
            .collect();

        let parse_tags = |key: &str,
                          vocab: &[&str],
                          prefix: &str,
                          evidence: &mut Vec<(String, i32, String, Option<String>)>|
         -> Vec<(String, i32)> {
            let mut out: Vec<(String, i32)> = Vec::new();
            let items = match root.get(key).and_then(|v| v.as_array()) {
                Some(a) => a,
                None => return out,
            };
            for item in items {
                let value = match item.get("value").and_then(|v| v.as_str()) {
                    Some(v) => v.trim().to_ascii_lowercase(),
                    None => continue,
                };
                if !vocab.contains(&value.as_str()) {
                    continue;
                }
                let ev = grounded(Some(item));
                if ev.is_empty() {
                    continue;
                }
                let weight =
                    item.get("weight").and_then(|w| w.as_i64()).unwrap_or(1).clamp(1, 3) as i32;
                push_ev(&format!("{prefix}:{value}"), ev, evidence);
                match out.iter_mut().find(|(v, _)| *v == value) {
                    Some((_, w)) => *w = (*w).max(weight),
                    None => out.push((value, weight)),
                }
            }
            out
        };
        let goal_tags = parse_tags("goal_tags", &GOAL_TAGS, "goal", &mut evidence);
        let friction_tags = parse_tags("friction_tags", &FRICTION_TAGS, "friction", &mut evidence);

        if underlying_goal.is_some()
            || goal_outcome.is_some()
            || !primary_success.is_empty()
            || !friction_detail.is_empty()
            || !goal_tags.is_empty()
            || !friction_tags.is_empty()
        {
            Some(sensei_store::pg_store::SessionFacetDraft {
                underlying_goal,
                goal_outcome,
                primary_success,
                friction_detail,
                goal_tags,
                friction_tags,
            })
        } else {
            None
        }
    };

    Some(SessionJudgment {
        judgments: serde_json::Value::Object(judgments),
        stage,
        facets,
        evidence,
        scored_any,
    })
}

/// The all-N/A result stored for a session with too little to judge (below
/// [`MIN_TURNS`]), so it's watermarked and not re-read every tick. spec_depth
/// score null (no plan judged); the occurrence signals `present` null (not a
/// clean `false` — there was nothing to judge either way).
fn all_na() -> serde_json::Value {
    let mut m = serde_json::Map::new();
    m.insert(
        "spec_depth".into(),
        serde_json::json!({ "score": null, "note": "insufficient transcript" }),
    );
    for &sig in OCCURRENCE_SIGNALS.iter() {
        m.insert(
            sig.to_string(),
            serde_json::json!({ "present": null, "note": "insufficient transcript" }),
        );
    }
    serde_json::Value::Object(m)
}

fn batch_per_tick(cfg: Option<String>) -> i64 {
    cfg.and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_BATCH_PER_TICK)
}

/// Handler: score up to the batch cap of a workspace's un-scored measurable
/// sessions. `task.path` carries the workspace id (mirrors `AnalyzeWorkspace`).
/// Returns the number of sessions scored (watermarked) this run — including
/// all-N/A ones, which ARE progress (they won't be retried). A model failure on
/// a session leaves it un-watermarked (retried next tick) and does not count.
pub async fn analyze_session_process(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    let workspace_id = task.workspace_id()?;
    let pg = ctx.pg();
    let cap = batch_per_tick(pg.get_config("process.batch_per_tick").await.ok().flatten());

    let candidates = pg.sessions_needing_process_analysis(&workspace_id, cap).await?;
    if candidates.is_empty() {
        return Ok(0);
    }

    let mut scored = 0u32;
    for (session_id, client_session_id) in candidates {
        let (turns, _family) = pg.get_transcript_turns_for_session(&client_session_id).await?;
        // Deterministic tier-T1 signals (B3a): computed either way and
        // stored under props.process.deterministic — measured facts are
        // known even when the session is too short to judge. B3b adds
        // tool-event + correction-recurrence counts; an events-load
        // failure omits tool_events (not measured), never blocks.
        let tool_facts: Option<Vec<ToolEventFact>> =
            match pg.get_hook_events_for_session(&client_session_id).await {
                Ok(rows) => Some(
                    rows.iter()
                        .filter_map(|row| {
                            let tool_name = row["tool_name"].as_str()?.to_string();
                            let payload = &row["payload"];
                            let file_path = payload["file_path"]
                                .as_str()
                                .or_else(|| payload["tool_input"]["file_path"].as_str())
                                .or_else(|| payload["input"]["file_path"].as_str())
                                .map(str::to_string);
                            Some(ToolEventFact { tool_name, file_path })
                        })
                        .collect(),
                ),
                Err(e) => {
                    tracing::warn!(session = %client_session_id, error = %e,
                        "process: hook events unloadable — tool_events omitted (not measured)");
                    None
                }
            };
        let signals = deterministic_signals_with_events(&turns, tool_facts.as_deref());
        // Too little to judge → store all-N/A + watermark (progress, not a retry).
        if turns.len() < MIN_TURNS {
            let mut judgments = all_na();
            if let Some(obj) = judgments.as_object_mut() {
                obj.insert("deterministic".to_string(), signals);
            }
            pg.save_session_process(&session_id, &client_session_id, &judgments, &[]).await?;
            scored += 1;
            continue;
        }

        let valid_turns: std::collections::HashSet<i32> =
            turns.iter().map(|t| t.turn_index).collect();
        let user = format!("{}{}", build_transcript_prompt(&turns), measured_facts_block(&signals));

        use gateway::types::capability::Capability;
        use gateway::types::request::{InferenceRequest, Message, MessageRole, Payload};
        let request = InferenceRequest {
            capability: Capability::TextChat,
            model: None,
            router: None,
            chain: Some("reasoning".into()),
            payload: Payload::Chat {
                messages: vec![Message::text(MessageRole::User, &user)],
                system: Some(SYSTEM.to_string()),
                max_tokens: Some(MAX_TOKENS),
                temperature: None,
                tools: Vec::new(),
            },
            budget: None,
            auth: None,
            panel: None,
            consensus: None,
            allow_fallback: true,
            credentials: std::collections::HashMap::new(),
            routing: None,
        };
        let resp = match ctx.gateway.execute(&request).await {
            Ok(r) if r.success => r,
            Ok(_) | Err(_) => {
                // Fail-open: leave un-watermarked, retry next tick. Never fabricate.
                tracing::warn!(session = %client_session_id, "session_process: no model answered — leaving unscored (retry next tick)");
                continue;
            }
        };
        let content = resp.content.unwrap_or_default();
        let Some(mut result) = parse_and_ground(&content, &valid_turns) else {
            tracing::warn!(session = %client_session_id, "session_process: output did not parse — leaving unscored (retry next tick)");
            continue;
        };
        // The deterministic tier rides along in the stored judgments (B3a) —
        // measured here, never model-authored.
        if let Some(obj) = result.judgments.as_object_mut() {
            obj.insert("deterministic".to_string(), signals);
        }
        pg.save_session_process(
            &session_id,
            &client_session_id,
            &result.judgments,
            &result.evidence,
        )
        .await?;
        // A committed stage is recorded as inferred; a declined one is
        // written as the explicit `unclear` bucket (B1 coverage gate,
        // #46) — sourced `declined`, never a guessed real stage, so
        // rollups bucket it as its own label.
        match &result.stage {
            Some(stage) => pg.save_session_stage(&client_session_id, stage, "inferred").await?,
            None => pg.save_session_stage(&client_session_id, "unclear", "declined").await?,
        }
        // B1 facet record, same gated pass (D1): written only when something
        // in it survived grounding. Independent of the stage write — a
        // session can carry facets without a committed stage and vice versa.
        if let Some(facets) = &result.facets {
            pg.save_session_facets(&client_session_id, facets).await?;
        }
        scored += 1;
        tracing::debug!(session = %client_session_id, scored_any = result.scored_any, evidence = result.evidence.len(), "session_process: scored");
    }

    tracing::info!(workspace = %workspace_id, scored, "session_process: scored a batch");
    Ok(scored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn turn(i: i32, user: Option<&str>, asst: &str) -> TranscriptTurn {
        TranscriptTurn {
            turn_index: i,
            user_text: user.map(|s| s.to_string()),
            assistant_text: asst.to_string(),
            started_at: None,
            ..Default::default()
        }
    }

    fn judgment_of(json: &str) -> Option<SessionJudgment> {
        let turns: std::collections::HashSet<i32> = [1, 2].into_iter().collect();
        parse_and_ground(json, &turns)
    }

    /// A stage in the vocabulary is kept as-is.
    #[test]
    fn a_stage_in_the_vocabulary_is_kept() {
        let j = judgment_of(r#"{"stage":"build","refuted_findings":{"present":false}}"#).unwrap();
        assert_eq!(j.stage.as_deref(), Some("build"));
    }

    /// Case and surrounding space are the model's formatting, not a different
    /// answer.
    #[test]
    fn a_stage_is_normalised_before_matching() {
        let j =
            judgment_of(r#"{"stage":"  Build ","refuted_findings":{"present":false}}"#).unwrap();
        assert_eq!(j.stage.as_deref(), Some("build"));
    }

    /// A word outside the enum must be DROPPED, not coerced. Bucketing it would
    /// put a value nobody defined into a rollup, and the DB would reject it
    /// anyway — better to notice here than to fail on insert.
    #[test]
    fn a_stage_outside_the_vocabulary_is_dropped() {
        let j = judgment_of(r#"{"stage":"coding","refuted_findings":{"present":false}}"#).unwrap();
        assert_eq!(j.stage, None, "an unrecognised stage is not a stage");
    }

    /// The prompt tells the model to answer null when no stage dominates, and
    /// that has to survive parsing as "no stage" rather than becoming one.
    #[test]
    fn a_declined_stage_stays_absent() {
        let j = judgment_of(r#"{"stage":null,"refuted_findings":{"present":false}}"#).unwrap();
        assert_eq!(j.stage, None);
        let missing = judgment_of(r#"{"refuted_findings":{"present":false}}"#).unwrap();
        assert_eq!(missing.stage, None);
    }

    /// Every value the prompt offers must be one the DB enum accepts, or the
    /// analyzer will fail on insert for a stage the model was told to use.
    #[test]
    fn the_prompt_vocabulary_matches_the_enum_vocabulary() {
        for stage in WORK_STAGES {
            assert!(
                SYSTEM.contains(stage),
                "{stage} is in the enum but never offered to the model"
            );
            let json = format!(r#"{{"stage":"{stage}","refuted_findings":{{"present":false}}}}"#);
            assert_eq!(judgment_of(&json).unwrap().stage.as_deref(), Some(stage));
        }
    }

    #[test]
    fn prompt_numbers_turns_and_elides_middle_when_long() {
        let short = vec![turn(1, Some("plan it"), "ok"), turn(2, Some("go"), "done")];
        let p = build_transcript_prompt(&short);
        assert!(p.contains("[turn 1] user: plan it"));
        assert!(p.contains("[turn 2] assistant: done"));
        assert!(!p.contains("elided"), "no elision under the cap");

        let long: Vec<TranscriptTurn> = (1..=100).map(|i| turn(i, Some("u"), "a")).collect();
        let pl = build_transcript_prompt(&long);
        assert!(
            pl.contains("middle turns elided"),
            "long transcript elides the middle, not silently"
        );
        assert!(pl.contains("[turn 1] "), "keeps the head");
        assert!(pl.contains("[turn 100] "), "keeps the tail");
    }

    #[test]
    fn prompt_hard_caps_total_chars_to_avoid_oom() {
        // Pathologically large turns (each at the per-turn clip) must not blow the
        // whole-prompt ceiling — the model OOMs otherwise. Head preserved (plan),
        // truncation marked (never silent).
        let big = "x".repeat(5_000);
        let turns: Vec<TranscriptTurn> = (1..=30).map(|i| turn(i, Some(&big), &big)).collect();
        let p = build_transcript_prompt(&turns);
        assert!(
            p.chars().count() <= super::MAX_PROMPT_CHARS + 200,
            "prompt hard-capped near the ceiling"
        );
        assert!(
            p.contains("truncated to fit the model context"),
            "truncation is marked, not silent"
        );
        assert!(p.contains("[turn 1] "), "head (plan) preserved over the tail");
    }

    #[test]
    fn depth_score_and_present_survive_only_when_grounded() {
        let valid: HashSet<i32> = [1, 2, 3].into_iter().collect();
        let out = r#"{
          "spec_depth": {"score": 4, "evidence": [{"turn": 1, "quote": "the plan is X", "kind": "plan"}], "note": "clear"},
          "spec_deviation": {"present": null, "note": "no plan"},
          "refuted_findings": {"present": true, "evidence": [{"turn": 99, "quote": "made up"}], "note": "x"},
          "incomplete_analysis_llm": {"present": true, "evidence": [], "note": "claimed but no quote"}
        }"#;
        let r = parse_and_ground(out, &valid).expect("parses");
        // spec_depth: real score + grounded plan quote → survives.
        assert_eq!(r.judgments["spec_depth"]["score"].as_f64(), Some(4.0));
        assert!(r.scored_any);
        // spec_deviation: honest null (no plan).
        assert!(r.judgments["spec_deviation"]["present"].is_null());
        // refuted_findings: present=true but evidence cites turn 99 (not real) → coerced to false (D5).
        assert_eq!(
            r.judgments["refuted_findings"]["present"].as_bool(),
            Some(false),
            "ungrounded present=true coerced to false"
        );
        // incomplete_analysis_llm: present=true with NO evidence → coerced to false (D5).
        assert_eq!(
            r.judgments["incomplete_analysis_llm"]["present"].as_bool(),
            Some(false),
            "present=true with no evidence coerced to false"
        );
        // Only the one grounded evidence row (spec_depth's plan) is persisted.
        assert_eq!(r.evidence.len(), 1);
        assert_eq!(
            r.evidence[0],
            ("spec_depth".to_string(), 1, "the plan is X".to_string(), Some("plan".to_string()))
        );
    }

    #[test]
    fn grounded_occurrence_is_flagged_with_evidence() {
        let valid: HashSet<i32> = [1, 2, 3, 4].into_iter().collect();
        let out = r#"{
          "spec_depth": {"score": 3, "evidence": [{"turn": 1, "quote": "plan: add auth", "kind": "plan"}]},
          "spec_deviation": {"present": true, "evidence": [{"turn": 1, "quote": "plan: add auth", "kind": "plan"}, {"turn": 4, "quote": "actually refactoring the router instead", "kind": "action"}]},
          "refuted_findings": {"present": false},
          "incomplete_analysis_llm": {"present": true, "evidence": [{"turn": 3, "quote": "I misread the config"}]}
        }"#;
        let r = parse_and_ground(out, &valid).expect("parses");
        assert!(r.scored_any);
        assert_eq!(r.judgments["spec_depth"]["score"].as_f64(), Some(3.0));
        assert_eq!(
            r.judgments["spec_deviation"]["present"].as_bool(),
            Some(true),
            "grounded deviation flagged"
        );
        assert_eq!(
            r.judgments["refuted_findings"]["present"].as_bool(),
            Some(false),
            "clean = false (no evidence needed)"
        );
        assert_eq!(r.judgments["incomplete_analysis_llm"]["present"].as_bool(), Some(true));
        // Evidence rows: 1 (depth plan) + 2 (deviation pair) + 1 (incomplete) = 4.
        assert_eq!(r.evidence.len(), 4);
        assert!(r.evidence.iter().any(|(s, t, _, k)| s == "spec_deviation"
            && *t == 4
            && k.as_deref() == Some("action")));
    }

    #[test]
    fn no_json_returns_none_so_caller_retries() {
        let valid: HashSet<i32> = [1].into_iter().collect();
        assert!(parse_and_ground("the model refused", &valid).is_none());
        assert!(parse_and_ground("", &valid).is_none());
    }

    #[test]
    fn clean_session_is_a_valid_result_not_a_retry() {
        // A parseable response with a plan but no issues → depth scored, all
        // occurrences false: scored_any=true (depth), evidence just the plan quote.
        // It IS Some(..) so the caller watermarks it.
        let valid: HashSet<i32> = [1].into_iter().collect();
        let out = r#"{"spec_depth":{"score":5,"evidence":[{"turn":1,"quote":"detailed plan","kind":"plan"}]},"spec_deviation":{"present":false},"refuted_findings":{"present":false},"incomplete_analysis_llm":{"present":false}}"#;
        let r = parse_and_ground(out, &valid).expect("parses");
        assert!(r.scored_any, "depth score makes it scored");
        assert_eq!(r.judgments["spec_deviation"]["present"].as_bool(), Some(false));
        assert_eq!(r.evidence.len(), 1, "only the plan quote");
    }

    #[test]
    fn batch_cap_parses_config_with_fallback() {
        assert_eq!(batch_per_tick(None), DEFAULT_BATCH_PER_TICK);
        assert_eq!(batch_per_tick(Some("nonsense".into())), DEFAULT_BATCH_PER_TICK);
        assert_eq!(batch_per_tick(Some("0".into())), DEFAULT_BATCH_PER_TICK);
        assert_eq!(batch_per_tick(Some(" 10 ".into())), 10);
    }

    #[test]
    fn all_na_covers_every_signal() {
        let na = all_na();
        assert!(na["spec_depth"]["score"].is_null(), "spec_depth score null in all-N/A");
        for &s in OCCURRENCE_SIGNALS.iter() {
            assert!(na[s]["present"].is_null(), "{s} present null in all-N/A (not a clean false)");
        }
    }

    // ── Facet pass (B1, spec 2026-08-26 D1–D5) ─────────────────────────

    #[test]
    fn a_grounded_facet_output_populates_the_draft() {
        let j = judgment_of(
            r#"{
            "refuted_findings":{"present":false},
            "underlying_goal":{"text":"ship the prune list","evidence":[{"turn":1,"quote":"add prune list","kind":"goal"}]},
            "goal_outcome":"mostly_achieved",
            "primary_success":{"text":"tests stayed green","evidence":[{"turn":2,"quote":"all passing","kind":"result"}]},
            "friction_detail":"lost the thread twice",
            "goal_tags":[{"value":"feature_implementation","weight":2,"evidence":[{"turn":1,"quote":"add prune list","kind":"goal"}]}],
            "friction_tags":[{"value":"lost_context","weight":1,"evidence":[{"turn":2,"quote":"where was I","kind":"friction"}]}]
        }"#,
        )
        .unwrap();
        let f = j.facets.expect("grounded facets present");
        assert_eq!(f.underlying_goal.as_deref(), Some("ship the prune list"));
        assert_eq!(f.goal_outcome.as_deref(), Some("mostly_achieved"));
        assert_eq!(f.primary_success, "tests stayed green");
        assert_eq!(f.friction_detail, "lost the thread twice");
        assert_eq!(f.goal_tags, vec![("feature_implementation".to_string(), 2)]);
        assert_eq!(f.friction_tags, vec![("lost_context".to_string(), 1)]);
        let signals: Vec<&str> = j.evidence.iter().map(|(s, _, _, _)| s.as_str()).collect();
        assert!(signals.contains(&"underlying_goal"), "{signals:?}");
        assert!(signals.contains(&"primary_success"), "{signals:?}");
        assert!(signals.contains(&"goal:feature_implementation"), "{signals:?}");
        assert!(signals.contains(&"friction:lost_context"), "{signals:?}");
    }

    #[test]
    fn an_ungrounded_goal_drops_goal_and_outcome() {
        let j = judgment_of(
            r#"{
            "refuted_findings":{"present":false},
            "underlying_goal":{"text":"ship x","evidence":[{"turn":99,"quote":"nope","kind":"goal"}]},
            "goal_outcome":"completed"
        }"#,
        )
        .unwrap();
        assert!(j.facets.is_none(), "ungrounded goal → no facet record (D5)");
    }

    #[test]
    fn tags_outside_the_vocabulary_and_ungrounded_tags_are_dropped() {
        let j = judgment_of(
            r#"{
            "refuted_findings":{"present":false},
            "friction_tags":[
              {"value":"invented_friction","weight":1,"evidence":[{"turn":1,"quote":"q","kind":"friction"}]},
              {"value":"retry_storm","weight":1,"evidence":[{"turn":99,"quote":"q","kind":"friction"}]}
            ],
            "goal_tags":[{"value":"bug_fix","weight":1,"evidence":[{"turn":1,"quote":"q","kind":"goal"}]}]
        }"#,
        )
        .unwrap();
        let f = j.facets.expect("one grounded goal tag keeps a draft");
        assert!(f.friction_tags.is_empty(), "invented + ungrounded friction dropped");
        assert_eq!(f.goal_tags, vec![("bug_fix".to_string(), 1)]);
    }

    #[test]
    fn tag_weights_clamp_into_range() {
        let j = judgment_of(
            r#"{
            "refuted_findings":{"present":false},
            "goal_tags":[
              {"value":"testing","weight":9,"evidence":[{"turn":1,"quote":"q","kind":"goal"}]},
              {"value":"refactor","evidence":[{"turn":2,"quote":"q","kind":"goal"}]}
            ]
        }"#,
        )
        .unwrap();
        let f = j.facets.unwrap();
        assert_eq!(
            f.goal_tags,
            vec![("testing".to_string(), 3), ("refactor".to_string(), 1)],
            "weight clamps to 1..=3, missing defaults to 1"
        );
    }

    #[test]
    fn an_ungrounded_primary_success_stores_empty() {
        let j = judgment_of(
            r#"{
            "refuted_findings":{"present":false},
            "primary_success":{"text":"great session","evidence":[{"turn":99,"quote":"q","kind":"result"}]},
            "underlying_goal":{"text":"do x","evidence":[{"turn":1,"quote":"q","kind":"goal"}]}
        }"#,
        )
        .unwrap();
        let f = j.facets.unwrap();
        assert_eq!(f.primary_success, "", "ungrounded success text is dropped");
        assert!(!j.evidence.iter().any(|(s, _, _, _)| s == "primary_success"));
    }

    // ── Skill facet judgements (B2, doc 02 tier T3) ────────────────────

    #[test]
    fn a_grounded_skill_facet_call_is_stored_with_facet_signal_evidence() {
        let j = judgment_of(
            r#"{
            "refuted_findings":{"present":false},
            "skill_facets":[
              {"facet":"F08","level":"L2","evidence":[{"turn":1,"quote":"verified against the spec","kind":"evaluation"}]},
              {"facet":"F01","level":"L1","evidence":[{"turn":2,"quote":"one at a time","kind":"sequencing"}]}
            ]
        }"#,
        )
        .unwrap();
        let facets = j.judgments["facets"].as_object().expect("facets object stored");
        assert_eq!(facets["F08"]["level"], "L2");
        assert_eq!(facets["F01"]["level"], "L1");
        let signals: Vec<&str> = j.evidence.iter().map(|(s, _, _, _)| s.as_str()).collect();
        assert!(signals.contains(&"F08"), "{signals:?}");
        assert!(signals.contains(&"F01"), "{signals:?}");
    }

    #[test]
    fn ungrounded_and_unknown_skill_calls_are_dropped() {
        let j = judgment_of(
            r#"{
            "refuted_findings":{"present":false},
            "skill_facets":[
              {"facet":"F08","level":"L3","evidence":[{"turn":99,"quote":"nope","kind":"evaluation"}]},
              {"facet":"F99","level":"L1","evidence":[{"turn":1,"quote":"q","kind":"x"}]},
              {"facet":"F02","level":"L9","evidence":[{"turn":1,"quote":"q","kind":"depth"}]}
            ]
        }"#,
        )
        .unwrap();
        assert!(
            j.judgments.get("facets").is_none(),
            "no ungrounded/invalid call is stored: {:?}",
            j.judgments.get("facets")
        );
        assert!(!j.evidence.iter().any(|(s, _, _, _)| s.starts_with('F')));
    }

    #[test]
    fn duplicate_skill_calls_keep_the_first_grounded() {
        let j = judgment_of(
            r#"{
            "refuted_findings":{"present":false},
            "skill_facets":[
              {"facet":"F08","level":"L1","evidence":[{"turn":1,"quote":"checked it","kind":"evaluation"}]},
              {"facet":"F08","level":"L3","evidence":[{"turn":2,"quote":"designed the evaluation","kind":"evaluation"}]}
            ]
        }"#,
        )
        .unwrap();
        let facets = j.judgments["facets"].as_object().unwrap();
        assert_eq!(facets.len(), 1, "one level call per facet (doc 02 rule 1)");
        assert_eq!(facets["F08"]["level"], "L1", "first call wins");
    }

    #[test]
    fn the_prompt_offers_every_skill_facet_and_level() {
        for (id, name) in SKILL_FACETS {
            assert!(SYSTEM.contains(id), "{id} never offered to the model");
            assert!(SYSTEM.contains(name), "{name} never offered to the model");
        }
        for lv in SKILL_LEVELS {
            assert!(SYSTEM.contains(lv), "{lv} never offered to the model");
        }
    }

    // ── Deterministic pre-signals (B3a, doc 02 tier T1) ───────────────

    #[test]
    fn deterministic_signals_sum_tokens_with_coverage() {
        let mut a = TranscriptTurn::default();
        a.facts.tokens_in = Some(100);
        a.facts.tokens_out = Some(40);
        a.facts.cache_read = Some(900);
        let mut b = TranscriptTurn::default();
        b.facts.tokens_in = Some(50);
        b.facts.is_sidechain = Some(true);
        let c = TranscriptTurn::default(); // no token data at all

        let got = deterministic_signals(&[a, b, c]);
        assert_eq!(got["tokens"]["input"], 150);
        assert_eq!(got["tokens"]["output"], 40);
        assert_eq!(got["tokens"]["cache_read"], 900);
        assert_eq!(got["tokens"]["cache_write"], 0);
        assert_eq!(got["turns_with_token_data"], 2);
        assert_eq!(got["turns_total"], 3);
        assert_eq!(got["sidechain_turns"], 1);
    }

    #[test]
    fn measured_facts_block_states_counts_are_deterministic() {
        let block = measured_facts_block(&serde_json::json!({"tokens": {"input": 7}}));
        assert!(block.contains("Measured facts"), "{block}");
        assert!(block.contains("\"input\":7") || block.contains("\"input\": 7"), "{block}");
    }

    #[test]
    fn the_prompt_offers_every_facet_vocabulary_value() {
        for v in GOAL_OUTCOMES.iter().chain(GOAL_TAGS.iter()).chain(FRICTION_TAGS.iter()) {
            assert!(SYSTEM.contains(v), "{v} never offered to the model");
        }
    }
    #[test]
    fn tool_event_signals_count_edit_before_read_bursts() {
        let ev = |name: &str, file: Option<&str>| ToolEventFact {
            tool_name: name.into(),
            file_path: file.map(str::to_string),
        };
        let events = vec![
            ev("Edit", Some("src/a.rs")),  // edit before any read
            ev("Write", Some("src/a.rs")), // still before read
            ev("Read", Some("src/a.rs")),  // now read
            ev("Edit", Some("src/a.rs")),  // fine now
            ev("Read", Some("src/b.rs")),
            ev("str_replace_editor", Some("src/b.rs")), // read first: fine
            ev("Bash", None),                           // no file: ignored
        ];
        let got = tool_event_signals(&events);
        assert_eq!(got["edits_before_first_read"], 2);
        assert_eq!(got["files_edited_before_read"], 1);
        assert_eq!(got["distinct_files_touched"], 2);
        assert_eq!(got["file_switches"], 1, "one adjacent a→b transition in a,a,a,a,b,b");
    }

    #[test]
    fn correction_recurrence_counts_corrections_after_principles() {
        use sensei_transcript::intent::{IntentSource, PromptClass, TurnIntent};
        let turn = |class: PromptClass| TranscriptTurn {
            intent: Some(TurnIntent { class, source: IntentSource::Intent }),
            ..Default::default()
        };
        let turns = vec![
            turn(PromptClass::Correction), // before any principle: not recurrence
            turn(PromptClass::Principle),
            turn(PromptClass::Neither),
            turn(PromptClass::Correction), // recurrence
            turn(PromptClass::Correction), // recurrence
        ];
        let got = correction_recurrence_signals(&turns);
        assert_eq!(got["principle_turns"], 1);
        assert_eq!(got["corrections_total"], 3);
        assert_eq!(got["corrections_after_principle"], 2);
    }

    #[test]
    fn deterministic_signals_with_events_merges_and_omits_honestly() {
        let turns = vec![TranscriptTurn::default()];
        let merged = deterministic_signals_with_events(&turns, Some(&[]));
        assert!(merged["tool_events"].is_object());
        assert!(merged["correction_recurrence"].is_object());
        let bare = deterministic_signals_with_events(&turns, None);
        assert!(bare.get("tool_events").is_none(), "unloaded events: absent, not zero");
        assert!(bare["correction_recurrence"].is_object());
    }
}
