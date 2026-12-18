//! A ticket's SDLC figures (spec S6 "Ticket"), computed at read from its linked
//! sessions' derived signals, their R7 usage and the workspace settings.
//!
//! Pure: [`compute`] is a function of its input. Times are Unix milliseconds.
//! Every figure that can't be computed is `None` with a reason code from the
//! `sdlc_metrics` domain of `sensei.reason_codes`; a `0` means the inputs exist
//! and the count is zero.

use std::collections::BTreeMap;

use sensei_model::model::sdlc::settings::MetricSettings;
use sensei_model::model::sdlc::signals::{HoldReason, Signal};
use sensei_model::model::sdlc::stages::Phase;
use sensei_model::model::sdlc::ticket::SessionSignals;
use sensei_model::model::tracker::usage::Usage;

/// Why a set of linked sessions has no signal figures yet: one still waits for
/// derivation (`not_derived`), or one failed on its current inputs
/// (`derivation_failed`, A9). Waiting outranks failing: it may yet resolve.
pub fn underived<'a>(
    sessions: impl IntoIterator<Item = &'a SessionSignals>,
) -> Option<&'static str> {
    let (mut waiting, mut failed) = (false, false);
    for s in sessions {
        waiting |= !s.current && !s.failed;
        failed |= s.failed;
    }
    if waiting {
        Some("not_derived")
    } else if failed {
        Some("derivation_failed")
    } else {
        None
    }
}

/// The ticket's story points as the tracker states them (D6).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Estimate {
    /// The ticket's history has not been read yet.
    NotSynced,
    /// The board estimates by count or not at all.
    NoField,
    NotEstimated,
    Points(f64),
    /// The tracker's adapter reads no history, so it never learns points (§G8).
    Unsupported,
}

/// What a ticket's figures are computed from.
#[derive(Debug, Clone)]
pub struct TicketInput<'a> {
    pub sessions: &'a [SessionSignals],
    pub usage: &'a Usage,
    pub settings: &'a MetricSettings,
    /// The issue's creation time; `None` until its history is read.
    pub issue_created_at: Option<i64>,
    pub estimate: Estimate,
}

/// The ticket's SDLC figures (spec S6). `reasons` explains every `None`.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct TicketSdlc {
    pub worked_minutes: Option<f64>,
    pub prompts: Option<i64>,
    pub ai_token_cost: Option<f64>,
    pub cost_per_prompt_cycle: Option<f64>,
    pub escaped_task_defects: Option<i64>,
    pub compile_defects: Option<i64>,
    pub test_defects: Option<i64>,
    pub review_fixes: Option<i64>,
    pub review_defects: Option<i64>,
    pub total_defects: Option<i64>,
    pub testing_efficiency: Option<f64>,
    pub review_efficiency: Option<f64>,
    pub build_runs: Option<i64>,
    pub runs_unknown: Option<i64>,
    pub unclassified_failures: Option<i64>,
    pub build_failure_rate: Option<f64>,
    pub mean_build_recovery_minutes: Option<f64>,
    pub build_unrecovered: Option<i64>,
    #[serde(serialize_with = "rfc3339")]
    pub work_started_at: Option<i64>,
    #[serde(serialize_with = "rfc3339")]
    pub submitted_at: Option<i64>,
    pub submitted_via: Option<&'static str>,
    pub execution_hours: Option<f64>,
    pub lead_hours: Option<f64>,
    pub on_hold_minutes: Option<f64>,
    pub on_hold_count: Option<i64>,
    pub on_hold_by_reason: Option<BTreeMap<&'static str, f64>>,
    pub on_hold_ratio: Option<f64>,
    pub rework_minutes: Option<f64>,
    pub rework_cycles: Option<i64>,
    pub post_review_rework_ratio: Option<f64>,
    pub estimated_points: Option<f64>,
    pub expected_minutes: Option<f64>,
    pub time_variance_minutes: Option<f64>,
    pub effort_cost: Option<f64>,
    pub rework_cost: Option<f64>,
    /// Worked minutes per phase (spec ticket-phase-inference P5).
    pub analyze_minutes: Option<f64>,
    pub plan_minutes: Option<f64>,
    pub execute_minutes: Option<f64>,
    pub review_minutes: Option<f64>,
    /// Where each phase that was reached starts, in phase order; empty when the
    /// phases are null (P6).
    pub phase_boundaries: Vec<PhaseBoundary>,
    pub reasons: BTreeMap<&'static str, &'static str>,
    /// What the dōjō merge sums (tracker-delivery-metrics D1); never served.
    #[serde(skip)]
    pub numerators: Numerators,
}

/// A ticket's raw counts and milliseconds behind its ratios, so figures merged
/// across people are recomputed from sums, never averaged (tracker-delivery-metrics
/// D1). Each is `None` exactly where its figure is unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Numerators {
    pub worked_ms: Option<i64>,
    pub on_hold_ms: Option<i64>,
    pub execution_ms: Option<i64>,
    pub rework_ms: Option<i64>,
    pub build_ok: Option<i64>,
    pub build_fail: Option<i64>,
    pub recovery_ms_sum: Option<i64>,
    pub recovery_n: Option<i64>,
    /// Phase milliseconds (ticket-phase-inference P6): local, for P5's invariant;
    /// not on the dōjō wire, which `dojo::delivery` lists explicitly.
    pub analyze_ms: Option<i64>,
    pub plan_ms: Option<i64>,
    pub execute_ms: Option<i64>,
    pub review_ms: Option<i64>,
}

/// Where a phase starts and what put it there (spec ticket-phase-inference P3, P4).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PhaseBoundary {
    /// `analyze`, `plan`, `execute` or `review`.
    pub phase: &'static str,
    #[serde(serialize_with = "rfc3339_at")]
    pub at: i64,
    /// `marker`, `inferred`, or `clamped` when the next phase's start capped it.
    pub source: &'static str,
    /// The stage-table entry that marked it, or the signal kind that inferred it.
    pub evidence: String,
}

/// An instant in Unix milliseconds, as RFC 3339 like every other API timestamp.
fn rfc3339<S: serde::Serializer>(ms: &Option<i64>, ser: S) -> Result<S::Ok, S::Error> {
    match ms.and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis) {
        Some(t) => ser.serialize_str(&t.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)),
        None => ser.serialize_none(),
    }
}

/// [`rfc3339`] for an instant that always exists.
fn rfc3339_at<S: serde::Serializer>(ms: &i64, ser: S) -> Result<S::Ok, S::Error> {
    rfc3339(&Some(*ms), ser)
}

/// The phase figures, in phase order (spec ticket-phase-inference P6).
const PHASE_FIGURES: [&str; 4] =
    ["analyze_minutes", "plan_minutes", "execute_minutes", "review_minutes"];

/// Figures read from the signals (spec S6): all of them wait for derivation.
const SIGNAL_FIGURES: &[&str] = &[
    "worked_minutes",
    "prompts",
    "cost_per_prompt_cycle",
    "escaped_task_defects",
    "compile_defects",
    "test_defects",
    "review_fixes",
    "review_defects",
    "total_defects",
    "testing_efficiency",
    "review_efficiency",
    "build_runs",
    "runs_unknown",
    "unclassified_failures",
    "build_failure_rate",
    "mean_build_recovery_minutes",
    "build_unrecovered",
    "work_started_at",
    "submitted_at",
    "submitted_via",
    "execution_hours",
    "lead_hours",
    "on_hold_minutes",
    "on_hold_count",
    "on_hold_by_reason",
    "on_hold_ratio",
    "rework_minutes",
    "rework_cycles",
    "post_review_rework_ratio",
    "time_variance_minutes",
    "effort_cost",
    "rework_cost",
    "analyze_minutes",
    "plan_minutes",
    "execute_minutes",
    "review_minutes",
];

const MS_PER_MIN: f64 = 60_000.0;
const MS_PER_HOUR: f64 = 3_600_000.0;

/// The ticket's figures (spec S6 "Ticket"). Values are unrounded; write-back
/// rounds once (S9).
pub fn compute(input: &TicketInput) -> TicketSdlc {
    let mut t = TicketSdlc::default();
    let u = input.usage;
    match u.api_cost {
        Some(c) => t.ai_token_cost = Some(c),
        None => {
            t.reasons.insert("ai_token_cost", "not_priced");
        }
    }
    match input.estimate {
        Estimate::Points(p) => t.estimated_points = Some(p),
        Estimate::NotSynced => {
            t.reasons.insert("estimated_points", "not_synced");
        }
        Estimate::NoField => {
            t.reasons.insert("estimated_points", "no_estimation_field");
        }
        Estimate::NotEstimated => {
            t.reasons.insert("estimated_points", "not_estimated");
        }
        Estimate::Unsupported => {
            t.reasons.insert("estimated_points", "unsupported_by_tracker");
        }
    }
    match (t.estimated_points, input.settings.minutes_per_point) {
        (Some(p), Some(m)) => t.expected_minutes = Some(p * m),
        (None, _) => {
            let why = t.reasons["estimated_points"];
            t.reasons.insert("expected_minutes", why);
        }
        (Some(_), None) => {
            t.reasons.insert("expected_minutes", "no_calibration");
        }
    }

    let blocked =
        if input.sessions.is_empty() { Some("no_sessions") } else { underived(input.sessions) };
    if let Some(why) = blocked {
        for key in SIGNAL_FIGURES {
            t.reasons.insert(key, why);
        }
        // A version-stale session outranks a failed one for the phases (P5).
        if version_stale(input.sessions) {
            for key in PHASE_FIGURES {
                t.reasons.insert(key, "not_derived");
            }
        }
        return t;
    }
    from_signals(input, &mut t);
    t
}

/// The signal-based figures, once every session is current.
fn from_signals(input: &TicketInput, t: &mut TicketSdlc) {
    use sensei_model::model::sdlc::signals::SignalKind as K;
    let threshold = i64::from(input.settings.idle_threshold_minutes) * 60_000;

    // Signals merged across sessions by time; ties by session order, then sequence.
    let mut timeline: Vec<(i64, usize, usize, &Signal)> = input
        .sessions
        .iter()
        .enumerate()
        .flat_map(|(si, s)| {
            s.signals
                .iter()
                .enumerate()
                .filter(|(_, x)| x.kind != K::Slice)
                .map(move |(k, x)| (x.at, si, k, x))
        })
        .collect();
    timeline.sort_by_key(|&(at, si, k, _)| (at, si, k));
    let order: Vec<&Signal> = timeline.into_iter().map(|(.., x)| x).collect();
    let count = |kind: K| order.iter().filter(|s| s.kind == kind).count() as i64;

    // Slices merged by the threshold per session, then their union across sessions.
    let union = union_slices(input.sessions, threshold);
    if union.is_empty() {
        t.reasons.insert("worked_minutes", "no_activity");
    } else {
        let worked_ms: i64 = union.iter().map(|u| u.end - u.start).sum();
        t.numerators.worked_ms = Some(worked_ms);
        t.worked_minutes = Some(worked_ms as f64 / MS_PER_MIN);
    }

    let prompts = count(K::Prompt);
    t.prompts = Some(prompts);
    let u = input.usage;
    t.cost_per_prompt_cycle = match u.api_cost {
        None => why(t, "cost_per_prompt_cycle", "not_priced"),
        Some(_) if u.api_cost_n < u.sessions || u.api_cost_partial > 0 => {
            why(t, "cost_per_prompt_cycle", "partial_cost")
        }
        Some(_) if prompts == 0 => why(t, "cost_per_prompt_cycle", "no_prompts"),
        Some(c) => Some(c / prompts as f64),
    };

    // Escapes (D7, D11): a tick, then a failure before the next tick or PR, later
    // recovered in that failure's own category (A5). One escape per tick.
    let is_fail = |k: K| matches!(k, K::BuildFail | K::TestFail);
    let is_ok = |k: K| matches!(k, K::BuildOk | K::TestOk);
    let mut triggers = std::collections::HashSet::new();
    let mut escaped = 0;
    for (i, s) in order.iter().enumerate().filter(|(_, s)| s.kind == K::TaskTick) {
        let Some(f) = order[i + 1..]
            .iter()
            .take_while(|x| !matches!(x.kind, K::TaskTick | K::PrCreated))
            .position(|x| is_fail(x.kind))
            .map(|p| i + 1 + p)
        else {
            continue;
        };
        let _ = s;
        let cat = order[f].category;
        let Some(o) = order[f + 1..]
            .iter()
            .position(|x| is_ok(x.kind) && x.category == cat)
            .map(|p| f + 1 + p)
        else {
            continue;
        };
        escaped += 1;
        triggers.extend((f..o).filter(|&j| is_fail(order[j].kind) && order[j].category == cat));
    }
    let untriggered = |kind: K| {
        order.iter().enumerate().filter(|(j, s)| s.kind == kind && !triggers.contains(j)).count()
            as i64
    };
    let compile = untriggered(K::BuildFail);
    let test = untriggered(K::TestFail);
    let review_fixes = count(K::ReviewFix);
    let review_defects = review_fixes + escaped;
    let total = compile + test + review_defects;
    t.escaped_task_defects = Some(escaped);
    t.compile_defects = Some(compile);
    t.test_defects = Some(test);
    t.review_fixes = Some(review_fixes);
    t.review_defects = Some(review_defects);
    t.total_defects = Some(total);
    if total > 0 {
        t.testing_efficiency = Some((compile + test) as f64 / total as f64 * 100.0);
        t.review_efficiency = Some(review_defects as f64 / total as f64 * 100.0);
    } else {
        why::<f64>(t, "testing_efficiency", "no_defects");
        why::<f64>(t, "review_efficiency", "no_defects");
    }

    let build_fail = count(K::BuildFail);
    let build_ok = count(K::BuildOk);
    t.numerators.build_ok = Some(build_ok);
    t.numerators.build_fail = Some(build_fail);
    let build_runs = build_ok + build_fail;
    t.build_runs = Some(build_runs);
    let unmatched = |categorised: bool| {
        order
            .iter()
            .filter(|s| s.kind == K::UnmatchedCall && s.category.is_some() == categorised)
            .count() as i64
    };
    t.runs_unknown = Some(count(K::RunUnknown) + unmatched(true));
    t.unclassified_failures = Some(count(K::UnclassifiedFail) + unmatched(false));
    t.build_failure_rate = if build_runs > 0 {
        Some(build_fail as f64 / build_runs as f64 * 100.0)
    } else {
        why(t, "build_failure_rate", "no_runs")
    };
    let mut gaps = Vec::new();
    let mut unrecovered = 0;
    for (f, s) in order.iter().enumerate().filter(|(_, s)| s.kind == K::BuildFail) {
        match order[f + 1..].iter().find(|x| x.kind == K::BuildOk && x.category == s.category) {
            Some(ok) => gaps.push(ok.at - s.at),
            None => unrecovered += 1,
        }
    }
    t.build_unrecovered = Some(unrecovered);
    let recovery_ms_sum: i64 = gaps.iter().sum();
    t.numerators.recovery_ms_sum = Some(recovery_ms_sum);
    t.numerators.recovery_n = Some(gaps.len() as i64);
    t.mean_build_recovery_minutes = if gaps.is_empty() {
        why(t, "mean_build_recovery_minutes", "no_recovery")
    } else {
        Some(recovery_ms_sum as f64 / gaps.len() as f64 / MS_PER_MIN)
    };

    // Timing: work starts at the first code edit; submission is the first PR (else
    // push) at or after it.
    let started = order.iter().filter(|s| s.kind == K::CodeEdit).map(|s| s.at).min();
    let first_at = |kind: K, from: i64| {
        order.iter().filter(|s| s.kind == kind && s.at >= from).map(|s| s.at).min()
    };
    let submitted = started.and_then(|w| {
        first_at(K::PrCreated, w)
            .map(|at| (at, "pr"))
            .or_else(|| first_at(K::Pushed, w).map(|at| (at, "push")))
    });
    match started {
        Some(w) => t.work_started_at = Some(w),
        None => {
            why::<i64>(t, "work_started_at", "not_started");
        }
    }
    let not_submitted = if started.is_none() { "not_started" } else { "not_submitted" };
    match submitted {
        Some((at, via)) => {
            t.submitted_at = Some(at);
            t.submitted_via = Some(via);
        }
        None => {
            why::<i64>(t, "submitted_at", not_submitted);
            why::<&str>(t, "submitted_via", not_submitted);
        }
    }
    let window = started.zip(submitted.map(|(at, _)| at));
    t.numerators.execution_ms = window.map(|(w, s)| s - w);
    t.execution_hours = match window {
        Some((w, s)) => Some((s - w) as f64 / MS_PER_HOUR),
        None => why(t, "execution_hours", not_submitted),
    };
    t.lead_hours = match (input.issue_created_at, submitted) {
        (None, _) => why(t, "lead_hours", "not_synced"),
        (_, None) => why(t, "lead_hours", not_submitted),
        (Some(c), Some((s, _))) if s < c => why(t, "lead_hours", "created_after_submit"),
        (Some(c), Some((s, _))) => Some((s - c) as f64 / MS_PER_HOUR),
    };

    if version_stale(input.sessions) {
        for key in PHASE_FIGURES {
            t.reasons.insert(key, "not_derived");
        }
    } else {
        phases(t, &order, &union, submitted, not_submitted);
    }

    // Holds: gaps longer than the threshold between the union's intervals, inside
    // the window. A slice with no reason holds as `unknown` (A5).
    match window {
        None => {
            for key in ["on_hold_minutes", "on_hold_count", "on_hold_by_reason", "on_hold_ratio"] {
                t.reasons.insert(key, not_submitted);
            }
        }
        Some((w, s)) => {
            let clipped: Vec<&Interval> =
                union.iter().filter(|u| u.end >= w && u.start <= s).collect();
            let mut held_ms = 0;
            let mut holds = 0;
            let mut by_reason: BTreeMap<&'static str, f64> = BTreeMap::new();
            for pair in clipped.windows(2) {
                let (before, after) = (pair[0], pair[1]);
                let gap = after.start.min(s) - before.end.max(w);
                if gap > threshold {
                    let m = gap as f64 / MS_PER_MIN;
                    held_ms += gap;
                    holds += 1;
                    *by_reason
                        .entry(before.reason.unwrap_or(HoldReason::Unknown).as_str())
                        .or_default() += m;
                }
            }
            let minutes = held_ms as f64 / MS_PER_MIN;
            t.numerators.on_hold_ms = Some(held_ms);
            t.on_hold_minutes = Some(minutes);
            t.on_hold_count = Some(holds);
            t.on_hold_by_reason = Some(by_reason);
            t.on_hold_ratio = if s > w {
                Some(minutes / ((s - w) as f64 / MS_PER_MIN) * 100.0)
            } else {
                why(t, "on_hold_ratio", "no_window")
            };
        }
    }

    // Rework after submission, over the union (A5), and the push cycles it took.
    match submitted {
        None => {
            for key in
                ["rework_minutes", "rework_cycles", "post_review_rework_ratio", "rework_cost"]
            {
                t.reasons.insert(key, not_submitted);
            }
        }
        Some((s, _)) => {
            let edits_after: Vec<i64> =
                order.iter().filter(|x| x.kind == K::CodeEdit && x.at >= s).map(|x| x.at).collect();
            let rework_ms: i64 = union
                .iter()
                .filter_map(|u| {
                    edits_after
                        .iter()
                        .find(|&&at| at >= u.start && at <= u.end)
                        .map(|&at| u.end - at)
                })
                .sum();
            t.numerators.rework_ms = Some(rework_ms);
            let rework = rework_ms as f64 / MS_PER_MIN;
            t.rework_minutes = Some(rework);
            let mut cycles = 0;
            let mut edited = false;
            for x in order.iter().filter(|x| x.at >= s) {
                match x.kind {
                    K::CodeEdit => edited = true,
                    K::Pushed if x.at > s => {
                        if edited {
                            cycles += 1;
                        }
                        edited = false;
                    }
                    _ => {}
                }
            }
            t.rework_cycles = Some(cycles);
            t.post_review_rework_ratio = match t.worked_minutes {
                Some(wm) if wm > 0.0 => Some(rework / wm * 100.0),
                _ => why(t, "post_review_rework_ratio", "no_activity"),
            };
            t.rework_cost = match input.settings.hourly_rate {
                Some(rate) => Some(rate * rework / 60.0),
                None => why(t, "rework_cost", "no_rate"),
            };
        }
    }

    t.time_variance_minutes = match (t.worked_minutes, t.expected_minutes) {
        (Some(wm), Some(e)) => Some(wm - e),
        (None, _) => why(t, "time_variance_minutes", "no_activity"),
        (_, None) => {
            let why_e = t.reasons["expected_minutes"];
            why(t, "time_variance_minutes", why_e)
        }
    };
    t.effort_cost = match (input.settings.hourly_rate, t.worked_minutes) {
        (None, _) => why(t, "effort_cost", "no_rate"),
        (_, None) => why(t, "effort_cost", "no_activity"),
        (Some(rate), Some(wm)) => Some(rate * wm / 60.0),
    };
}

/// Whether a linked session's derivation predates the running stage table: its
/// phase signals can't be read yet, though every other figure can (P6, B9).
fn version_stale(sessions: &[SessionSignals]) -> bool {
    sessions.iter().any(|s| !s.version_current)
}

/// The four phases (spec ticket-phase-inference P3–P5) over the ticket's ordered
/// non-slice signals and its slice union. `submitted` is `submitted_at` and its
/// `via`; `not_submitted` is `submitted_at`'s reason when it is null.
fn phases(
    t: &mut TicketSdlc,
    order: &[&Signal],
    union: &[Interval],
    submitted: Option<(i64, &str)>,
    not_submitted: &'static str,
) {
    use sensei_model::model::sdlc::signals::SignalKind as K;
    let (Some(first), Some(last)) = (union.first(), union.last()) else {
        for key in PHASE_FIGURES {
            t.reasons.insert(key, "no_activity");
        }
        return;
    };
    // P3: the earlier of the phase's first marker and its first inferring signal;
    // a tie goes to the marker.
    let candidate = |phase: Phase, inferring: K| {
        let marker = order.iter().filter(|s| s.kind == K::PhaseMarker).find_map(|s| {
            let (p, entry) = s.reference.as_deref()?.split_once(':')?;
            (p == phase.as_str()).then_some((s.at, entry))
        });
        let inferred = order.iter().find(|s| s.kind == inferring).map(|s| s.at);
        let (at, source, evidence) = match (marker, inferred) {
            (Some((m, _)), Some(i)) if i < m => (i, "inferred", inferring.as_str()),
            (Some((m, entry)), _) => (m, "marker", entry),
            (None, Some(i)) => (i, "inferred", inferring.as_str()),
            (None, None) => return None,
        };
        Some(PhaseBoundary { phase: phase.as_str(), at, source, evidence: evidence.to_string() })
    };
    let review = submitted.map(|(at, via)| {
        let kind = if via == "pr" { K::PrCreated } else { K::Pushed };
        PhaseBoundary {
            phase: "review",
            at,
            source: "inferred",
            evidence: kind.as_str().to_string(),
        }
    });
    // P4: working backwards, each boundary is capped by the next phase's.
    let cap = |b: &mut Option<PhaseBoundary>, next: &Option<PhaseBoundary>| {
        if let (Some(b), Some(n)) = (b.as_mut(), next)
            && b.at > n.at
        {
            b.at = n.at;
            b.source = "clamped";
        }
    };
    let mut execute = candidate(Phase::Execute, K::CodeEdit);
    cap(&mut execute, &review);
    let mut plan = candidate(Phase::Plan, K::SpecEdit);
    cap(&mut plan, &execute);
    let analyze = PhaseBoundary {
        phase: "analyze",
        at: first.start,
        source: "inferred",
        evidence: K::Slice.as_str().to_string(),
    };

    // P5: each window runs to the next boundary that exists, else the union's end.
    let starts = [Some(&analyze), plan.as_ref(), execute.as_ref(), review.as_ref()];
    let mut ms: [Option<i64>; 4] = [None; 4];
    for (i, b) in starts.iter().enumerate() {
        if let Some(b) = b {
            let end = starts[i + 1..].iter().flatten().next().map_or(last.end, |n| n.at);
            ms[i] = Some(worked_between(union, b.at, end));
        }
    }
    // Execution began with no plan evidence: the ticket moved past planning.
    if plan.is_none() && execute.is_some() {
        ms[1] = Some(0);
    }
    let reasons = ["no_activity", "phase_not_reached", "phase_not_reached", not_submitted];
    for (i, m) in ms.iter().enumerate() {
        if m.is_none() {
            t.reasons.insert(PHASE_FIGURES[i], reasons[i]);
        }
    }
    let minutes = |m: Option<i64>| m.map(|m| m as f64 / MS_PER_MIN);
    [t.analyze_minutes, t.plan_minutes, t.execute_minutes, t.review_minutes] = ms.map(minutes);
    let n = &mut t.numerators;
    [n.analyze_ms, n.plan_ms, n.execute_ms, n.review_ms] = ms;
    t.phase_boundaries = [Some(analyze), plan, execute, review].into_iter().flatten().collect();
}

/// The union's milliseconds inside `[from, to)`.
fn worked_between(union: &[Interval], from: i64, to: i64) -> i64 {
    union.iter().map(|u| (u.end.min(to) - u.start.max(from)).max(0)).sum()
}

/// Record why a figure is null, and return the null.
fn why<T>(t: &mut TicketSdlc, key: &'static str, reason: &'static str) -> Option<T> {
    t.reasons.insert(key, reason);
    None
}

/// A stretch of work in milliseconds, and the reason it ended.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Interval {
    start: i64,
    end: i64,
    reason: Option<HoldReason>,
    session: usize,
}

/// Each session's base slices merged where they are no more than `threshold`
/// apart (a merged slice keeps its last base reason that exists, A4), then the
/// union across sessions. An interval ending where another does keeps the reason
/// of the later session that has one.
fn union_slices(sessions: &[SessionSignals], threshold: i64) -> Vec<Interval> {
    use sensei_model::model::sdlc::signals::SignalKind as K;
    let mut merged: Vec<Interval> = Vec::new();
    for (si, s) in sessions.iter().enumerate() {
        let mut base: Vec<&Signal> = s.signals.iter().filter(|x| x.kind == K::Slice).collect();
        base.sort_by_key(|x| x.at);
        let mut own: Vec<Interval> = Vec::new();
        for b in base {
            let end = b.until.unwrap_or(b.at);
            match own.last_mut() {
                Some(last) if b.at - last.end <= threshold => {
                    last.end = last.end.max(end);
                    if b.reason.is_some() {
                        last.reason = b.reason;
                    }
                }
                _ => own.push(Interval { start: b.at, end, reason: b.reason, session: si }),
            }
        }
        merged.extend(own);
    }
    merged.sort_by_key(|m| (m.start, m.session));
    let mut union: Vec<Interval> = Vec::new();
    for m in merged {
        match union.last_mut() {
            Some(u) if m.start <= u.end => {
                if m.end > u.end || (m.end == u.end && m.reason.is_some()) {
                    u.reason = m.reason.or(u.reason);
                    u.session = m.session;
                }
                u.end = u.end.max(m.end);
            }
            _ => union.push(m),
        }
    }
    union
}

/// Every ticket's figures among `task_ids` on a tracker (spec S6), from R7's
/// ticket session sets and `usage` (already computed by the caller).
pub async fn ticket_figures(
    pg: &sensei_store::pg_store::PgStore,
    tracker_id: uuid::Uuid,
    workspace_id: uuid::Uuid,
    task_ids: &[uuid::Uuid],
    usage: &std::collections::HashMap<uuid::Uuid, Usage>,
) -> Result<std::collections::HashMap<uuid::Uuid, TicketSdlc>, String> {
    let pairs = pg.ticket_sessions(tracker_id, Some(task_ids)).await?;
    ticket_figures_of(pg, tracker_id, workspace_id, task_ids, &pairs, usage).await
}

/// Every ticket's figures among `task_ids` over exactly these (ticket, session)
/// pairs, and `usage` computed over the same pairs.
pub async fn ticket_figures_of(
    pg: &sensei_store::pg_store::PgStore,
    tracker_id: uuid::Uuid,
    workspace_id: uuid::Uuid,
    task_ids: &[uuid::Uuid],
    pairs: &[sensei_store::pg_store::tracker_usage::TicketSession],
    usage: &std::collections::HashMap<uuid::Uuid, Usage>,
) -> Result<std::collections::HashMap<uuid::Uuid, TicketSdlc>, String> {
    let catalogue = pg.command_catalogue().await?;
    let settings = pg.metric_settings(workspace_id).await?;
    let mut ids: Vec<uuid::Uuid> = pairs.iter().map(|p| p.session_id).collect();
    ids.sort();
    ids.dedup();
    let signals = pg.session_signals_for(&ids, &catalogue.hash).await?;
    let reads_history = crate::sdlc::reads_history(pg, tracker_id).await?;
    let history = pg.ticket_history_facts(task_ids).await?;
    let none = Usage::default();
    Ok(task_ids
        .iter()
        .map(|task| {
            let linked: std::collections::HashSet<uuid::Uuid> =
                pairs.iter().filter(|p| p.task_id == *task).map(|p| p.session_id).collect();
            let sessions: Vec<SessionSignals> = signals
                .iter()
                .filter(|(id, _)| linked.contains(id))
                .map(|(_, s)| s.clone())
                .collect();
            let facts = history.get(task);
            let estimate = match facts {
                _ if !reads_history => Estimate::Unsupported,
                None => Estimate::NotSynced,
                Some(f) if !f.learned => Estimate::NotSynced,
                Some(f) if !f.has_field => Estimate::NoField,
                Some(f) => f.points.map_or(Estimate::NotEstimated, Estimate::Points),
            };
            let figures = compute(&TicketInput {
                sessions: &sessions,
                usage: usage.get(task).unwrap_or(&none),
                settings: &settings,
                issue_created_at: facts.and_then(|f| f.created_at).map(|t| t.timestamp_millis()),
                estimate,
            });
            (*task, figures)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sensei_model::model::sdlc::classify::Category;
    use sensei_model::model::sdlc::signals::SignalKind::{self, *};

    const MIN: i64 = 60_000;

    fn sig(kind: SignalKind, minute: i64) -> Signal {
        Signal {
            kind,
            at: minute * MIN,
            until: None,
            category: None,
            reason: None,
            reference: None,
        }
    }
    fn run(kind: SignalKind, minute: i64, c: Category) -> Signal {
        Signal { category: Some(c), ..sig(kind, minute) }
    }
    fn slice(from: i64, to: i64, reason: Option<HoldReason>) -> Signal {
        Signal { until: Some(to * MIN), reason, ..sig(Slice, from) }
    }
    fn current(signals: Vec<Signal>) -> SessionSignals {
        SessionSignals { current: true, failed: false, version_current: true, signals }
    }
    fn settings(t: i32) -> MetricSettings {
        MetricSettings { idle_threshold_minutes: t, ..Default::default() }
    }
    fn input<'a>(
        sessions: &'a [SessionSignals],
        usage: &'a Usage,
        s: &'a MetricSettings,
    ) -> TicketInput<'a> {
        TicketInput {
            sessions,
            usage,
            settings: s,
            issue_created_at: None,
            estimate: Estimate::NotSynced,
        }
    }

    /// Spec gate 2, fixture A, as F2 derives it.
    fn fixture_a() -> SessionSignals {
        current(vec![
            sig(CodeEdit, 0),
            run(BuildFail, 1, Category::Build),
            slice(0, 2, Some(HoldReason::BuildFailure)),
            sig(CodeEdit, 30),
            run(BuildOk, 31, Category::Build),
            sig(PrCreated, 32),
            slice(30, 32, Some(HoldReason::Unknown)),
            sig(CodeEdit, 50),
            slice(50, 50, Some(HoldReason::Unknown)),
            sig(Pushed, 52),
            slice(52, 53, Some(HoldReason::SessionEnded)),
        ])
    }

    #[test]
    fn fixture_a_at_fifteen_minutes() {
        let sessions = [fixture_a()];
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!(
            (t.compile_defects, t.build_runs, t.build_failure_rate),
            (Some(1), Some(2), Some(50.0))
        );
        assert_eq!(t.mean_build_recovery_minutes, Some(30.0));
        assert_eq!(
            (t.work_started_at, t.submitted_at, t.submitted_via),
            (Some(0), Some(32 * MIN), Some("pr"))
        );
        assert_eq!(t.execution_hours, Some(32.0 / 60.0));
        assert_eq!((t.on_hold_count, t.on_hold_minutes), (Some(1), Some(28.0)));
        assert_eq!(t.on_hold_by_reason, Some(BTreeMap::from([("build_failure", 28.0)])));
        assert_eq!((t.rework_minutes, t.rework_cycles), (Some(3.0), Some(1)));
        assert_eq!(t.worked_minutes, Some(7.0));
        assert_eq!(t.on_hold_ratio, Some(28.0 / 32.0 * 100.0));
    }

    /// tracker-delivery-metrics D1: the ✚ numerators and the milliseconds the merge
    /// sums, so the dōjō recomputes the ratios rather than averaging them.
    #[test]
    fn fixture_a_exposes_the_numerators_the_merge_sums() {
        let sessions = [fixture_a()];
        let (u, s) = (Usage::default(), settings(15));
        let n = compute(&input(&sessions, &u, &s)).numerators;
        assert_eq!(
            n,
            Numerators {
                worked_ms: Some(7 * MIN),
                on_hold_ms: Some(28 * MIN),
                execution_ms: Some(32 * MIN),
                rework_ms: Some(3 * MIN),
                build_ok: Some(1),
                build_fail: Some(1),
                recovery_ms_sum: Some(30 * MIN),
                recovery_n: Some(1),
                analyze_ms: Some(0),
                plan_ms: Some(0),
                execute_ms: Some(4 * MIN),
                review_ms: Some(3 * MIN),
            }
        );
    }

    #[test]
    fn numerators_are_unknown_where_their_figures_are() {
        // No sessions: nothing was measured, so nothing is 0.
        let (u, s) = (Usage::default(), settings(15));
        assert_eq!(compute(&input(&[], &u, &s)).numerators, Numerators::default());
        // Worked but never submitted: no window, no rework, but runs are counted.
        let sessions = [current(vec![
            sig(CodeEdit, 0),
            run(BuildFail, 1, Category::Build),
            slice(0, 2, None),
        ])];
        let n = compute(&input(&sessions, &u, &s)).numerators;
        assert_eq!((n.worked_ms, n.build_ok, n.build_fail), (Some(2 * MIN), Some(0), Some(1)));
        assert_eq!((n.recovery_ms_sum, n.recovery_n), (Some(0), Some(0)));
        assert_eq!((n.execution_ms, n.on_hold_ms, n.rework_ms), (None, None, None));
    }

    #[test]
    fn the_numerators_never_reach_the_api() {
        let sessions = [fixture_a()];
        let (u, s) = (Usage::default(), settings(15));
        let json = serde_json::to_value(compute(&input(&sessions, &u, &s))).unwrap();
        assert!(json.get("numerators").is_none() && json.get("worked_ms").is_none());
    }

    #[test]
    fn the_threshold_is_applied_at_read() {
        let sessions = [fixture_a()];
        let u = Usage::default();
        let at_one = compute(&input(&sessions, &u, &settings(1)));
        assert_eq!(at_one.on_hold_count, Some(1));
        let at_thirty = compute(&input(&sessions, &u, &settings(30)));
        assert_eq!((at_thirty.on_hold_count, at_thirty.on_hold_minutes), (Some(0), Some(0.0)));
        assert_eq!(
            at_thirty.worked_minutes,
            Some(53.0),
            "every gap (28, 18, 2) is within 30: one slice [0,53]"
        );
    }

    #[test]
    fn a_merged_slice_takes_its_last_reason_that_exists() {
        // A4: [build fail], then a tail-only base slice; merged at 15, the hold after
        // them is the build failure's.
        let sessions = [current(vec![
            sig(CodeEdit, 0),
            run(BuildFail, 0, Category::Build),
            slice(0, 0, Some(HoldReason::BuildFailure)),
            slice(3, 3, None),
            sig(CodeEdit, 40),
            sig(PrCreated, 41),
            slice(40, 41, Some(HoldReason::Unknown)),
        ])];
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!(t.on_hold_by_reason, Some(BTreeMap::from([("build_failure", 37.0)])));
    }

    /// Spec gate 3, fixture B: a tick in one session escapes in another (D11).
    #[test]
    fn an_escape_across_sessions() {
        let tick = Signal { reference: Some("tasks.md: a".into()), ..sig(TaskTick, 0) };
        let sessions = [
            current(vec![tick, slice(0, 0, Some(HoldReason::Unknown))]),
            current(vec![
                run(TestFail, 60, Category::Test),
                run(TestOk, 70, Category::Test),
                slice(60, 70, Some(HoldReason::Unknown)),
            ]),
        ];
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!(
            (t.escaped_task_defects, t.test_defects, t.review_defects, t.total_defects),
            (Some(1), Some(0), Some(1), Some(1))
        );
    }

    /// Spec gate 4, fixture E.
    #[test]
    fn trigger_fails_are_the_escape_category_only() {
        let sessions = [current(vec![
            sig(TaskTick, 0),
            run(TestFail, 1, Category::Test),
            run(BuildFail, 2, Category::Build),
            run(BuildOk, 3, Category::Build),
            run(TestOk, 4, Category::Test),
            slice(0, 4, Some(HoldReason::Unknown)),
        ])];
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!(
            (t.escaped_task_defects, t.compile_defects, t.total_defects),
            (Some(1), Some(1), Some(2))
        );
        assert_eq!(t.testing_efficiency, Some(50.0));
        assert_eq!(t.review_efficiency, Some(50.0));
    }

    #[test]
    fn back_to_back_sessions_under_the_threshold_are_no_hold() {
        let sessions = [
            current(vec![sig(CodeEdit, 0), slice(0, 10, Some(HoldReason::SessionEnded))]),
            current(vec![sig(PrCreated, 20), slice(12, 20, Some(HoldReason::Unknown))]),
        ];
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!(
            (t.on_hold_count, t.on_hold_minutes, t.worked_minutes),
            (Some(0), Some(0.0), Some(18.0))
        );
    }

    #[test]
    fn a_session_not_derived_nulls_every_signal_figure() {
        let sessions = [fixture_a(), SessionSignals { current: false, ..Default::default() }];
        let u = Usage { api_cost: Some(1.5), api_cost_n: 2, sessions: 2, ..Default::default() };
        let s = settings(15);
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!((t.prompts, t.compile_defects, t.worked_minutes), (None, None, None));
        assert_eq!(t.reasons.get("compile_defects"), Some(&"not_derived"));
        assert_eq!(t.ai_token_cost, Some(1.5), "usage figures don't wait for derivation");
    }

    #[test]
    fn lead_time_needs_the_issues_creation_and_is_never_negative() {
        let sessions = [fixture_a()];
        let (u, s) = (Usage::default(), settings(15));
        let mut i = input(&sessions, &u, &s);
        assert_eq!(
            (compute(&i).lead_hours, compute(&i).reasons.get("lead_hours")),
            (None, Some(&"not_synced"))
        );
        i.issue_created_at = Some(-60 * MIN);
        assert!((compute(&i).lead_hours.unwrap() - (32.0 / 60.0 + 1.0)).abs() < 1e-9);
        i.issue_created_at = Some(40 * MIN);
        let late = compute(&i);
        assert_eq!(
            (late.lead_hours, late.reasons.get("lead_hours")),
            (None, Some(&"created_after_submit"))
        );
    }

    #[test]
    fn a_push_before_any_code_edit_is_not_a_submission() {
        let sessions = [current(vec![
            sig(Pushed, 0),
            sig(CodeEdit, 5),
            sig(Pushed, 9),
            slice(0, 9, Some(HoldReason::Unknown)),
        ])];
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!((t.submitted_at, t.submitted_via), (Some(9 * MIN), Some("push")));
        assert_eq!(t.execution_hours, Some(4.0 / 60.0));
    }

    #[test]
    fn costs_need_a_rate_and_a_full_price() {
        let sessions = [fixture_a()];
        let u = Usage { api_cost: Some(2.0), api_cost_n: 1, sessions: 1, ..Default::default() };
        let mut s = settings(15);
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!((t.effort_cost, t.reasons.get("effort_cost")), (None, Some(&"no_rate")));
        assert_eq!(
            (t.cost_per_prompt_cycle, t.reasons.get("cost_per_prompt_cycle")),
            (None, Some(&"no_prompts"))
        );
        s.hourly_rate = Some(60.0);
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!(t.effort_cost, Some(7.0), "60/h × 7 worked minutes");
        assert_eq!(t.rework_cost, Some(3.0));
        let partial = Usage {
            api_cost: Some(2.0),
            api_cost_n: 1,
            sessions: 1,
            api_cost_partial: 1,
            ..Default::default()
        };
        let with_prompt = [current(vec![sig(Prompt, 0), slice(0, 0, None)])];
        let t = compute(&input(&with_prompt, &partial, &s));
        assert_eq!(t.reasons.get("cost_per_prompt_cycle"), Some(&"partial_cost"));
    }

    #[test]
    fn estimates_and_calibration() {
        let sessions = [fixture_a()];
        let u = Usage::default();
        let mut s = settings(15);
        let mut i = input(&sessions, &u, &s);
        i.estimate = Estimate::Points(2.0);
        assert_eq!(
            (compute(&i).estimated_points, compute(&i).reasons.get("expected_minutes")),
            (Some(2.0), Some(&"no_calibration"))
        );
        s.minutes_per_point = Some(3.0);
        let i = TicketInput {
            settings: &s,
            estimate: Estimate::Points(2.0),
            ..input(&sessions, &u, &s)
        };
        let t = compute(&i);
        assert_eq!((t.expected_minutes, t.time_variance_minutes), (Some(6.0), Some(1.0)));
        for (e, why) in [
            (Estimate::NoField, "no_estimation_field"),
            (Estimate::NotEstimated, "not_estimated"),
            (Estimate::NotSynced, "not_synced"),
        ] {
            let i = TicketInput { estimate: e, ..input(&sessions, &u, &s) };
            assert_eq!(compute(&i).reasons.get("estimated_points"), Some(&why));
        }
    }

    #[test]
    fn unknown_and_unclassified_runs_are_counted() {
        let sessions = [current(vec![
            run(RunUnknown, 0, Category::Test),
            Signal { category: Some(Category::Build), ..sig(UnmatchedCall, 1) },
            sig(UnmatchedCall, 2),
            sig(UnclassifiedFail, 3),
            slice(0, 3, Some(HoldReason::Unknown)),
        ])];
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!((t.runs_unknown, t.unclassified_failures), (Some(2), Some(2)));
        assert_eq!((t.build_runs, t.build_failure_rate), (Some(0), None));
        assert_eq!(t.reasons.get("build_failure_rate"), Some(&"no_runs"));
    }

    #[test]
    fn no_sessions() {
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&input(&[], &u, &s));
        assert_eq!((t.worked_minutes, t.prompts), (None, None));
        assert_eq!(t.reasons.get("worked_minutes"), Some(&"no_sessions"));
    }

    // ---- pre-build audit (A5) ----

    #[test]
    fn a_hold_with_no_reason_counts_as_unknown() {
        let sessions = [current(vec![
            sig(Prompt, 0),
            slice(0, 0, None),
            sig(CodeEdit, 40),
            sig(Pushed, 41),
            slice(40, 41, Some(HoldReason::Unknown)),
        ])];
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&input(&sessions, &u, &s));
        // The window starts at the first code edit (40), so the chat turn's hold is outside it.
        assert_eq!(t.on_hold_by_reason, Some(BTreeMap::new()));
        let sessions = [current(vec![
            sig(CodeEdit, 0),
            slice(0, 0, None),
            sig(CodeEdit, 40),
            sig(Pushed, 41),
            slice(40, 41, Some(HoldReason::Unknown)),
        ])];
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!(t.on_hold_by_reason, Some(BTreeMap::from([("unknown", 40.0)])));
        assert_eq!(t.on_hold_minutes, Some(40.0));
    }

    #[test]
    fn an_escape_is_judged_on_the_category_itself() {
        let sessions = [current(vec![
            sig(TaskTick, 0),
            run(TestFail, 1, Category::E2e),
            run(TestOk, 2, Category::Test),
            slice(0, 2, Some(HoldReason::Unknown)),
        ])];
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!((t.escaped_task_defects, t.test_defects), (Some(0), Some(1)));
    }

    #[test]
    fn rework_is_summed_over_the_union() {
        let sessions = [
            current(vec![
                sig(CodeEdit, 0),
                sig(PrCreated, 1),
                slice(0, 1, None),
                sig(CodeEdit, 45),
                slice(40, 60, None),
            ]),
            current(vec![sig(CodeEdit, 55), slice(50, 70, None)]),
        ];
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!(
            t.rework_minutes,
            Some(25.0),
            "one interval [40,70], from its first edit after submission"
        );
        assert!(t.post_review_rework_ratio.unwrap() <= 100.0);
    }

    /// A9: a failed derivation is not a lag. It is named apart, so write-back
    /// does not wait on it for ever; a session still waiting outranks it.
    #[test]
    fn a_failed_derivation_is_named_apart_from_one_still_waiting() {
        let waiting = SessionSignals { current: false, ..Default::default() };
        let failed = SessionSignals { failed: true, ..Default::default() };
        let done = current(vec![]);
        assert_eq!(underived([&done]), None);
        assert_eq!(underived([&done, &failed]), Some("derivation_failed"));
        assert_eq!(underived([&failed, &waiting]), Some("not_derived"));
        let sessions = [failed];
        let t = compute(&input(&sessions, &Usage::default(), &settings(15)));
        assert_eq!(t.compile_defects, None);
        assert_eq!(t.reasons.get("compile_defects"), Some(&"derivation_failed"));
    }

    #[test]
    fn an_estimate_the_tracker_cannot_supply_reads_unsupported() {
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&TicketInput { estimate: Estimate::Unsupported, ..input(&[], &u, &s) });
        assert_eq!(t.estimated_points, None);
        assert_eq!(t.reasons.get("estimated_points"), Some(&"unsupported_by_tracker"));
    }

    #[test]
    fn every_reason_is_a_registered_code() {
        let registered = crate::sdlc::registered_reasons();
        let u = Usage::default();
        let s = settings(15);
        let a = [fixture_a()];
        let stale = [SessionSignals { current: false, ..Default::default() }];
        let broken = [SessionSignals { failed: true, ..Default::default() }];
        let idle = [current(vec![sig(Prompt, 0)])];
        let unreached = [current(vec![sig(Prompt, 0), slice(0, 1, None)])];
        let mut seen = std::collections::BTreeSet::new();
        for (sessions, estimate, created) in [
            (&[][..], Estimate::NotSynced, None),
            (&stale[..], Estimate::NoField, None),
            (&a[..], Estimate::NotEstimated, Some(40 * MIN)),
            (&a[..], Estimate::Points(1.0), None),
            (&idle[..], Estimate::NotSynced, None),
            (&unreached[..], Estimate::NotSynced, None),
            (&broken[..], Estimate::NotSynced, None),
            (&a[..], Estimate::Unsupported, None),
        ] {
            let t = compute(&TicketInput {
                estimate,
                issue_created_at: created,
                ..input(sessions, &u, &s)
            });
            seen.extend(t.reasons.values().copied());
        }
        assert!(seen.contains("phase_not_reached"), "the inputs reach every phase reason");
        let missing: Vec<_> = seen.iter().filter(|c| !registered.contains(**c)).collect();
        assert!(missing.is_empty(), "unregistered reason codes: {missing:?}");
        assert!(seen.len() >= 12, "the inputs above exercise most codes: {seen:?}");
    }

    // ---- post-implementation review (F4) ----

    fn fix(minute: i64) -> Signal {
        Signal { reference: Some("x/a.rs".into()), ..sig(ReviewFix, minute) }
    }

    #[test]
    fn review_fixes_count_and_split_the_defects() {
        let sessions = [current(vec![
            sig(CodeEdit, 0),
            fix(1),
            fix(2),
            run(BuildFail, 3, Category::Build),
            slice(0, 3, Some(HoldReason::Unknown)),
        ])];
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!(
            (t.review_fixes, t.review_defects, t.total_defects),
            (Some(2), Some(2), Some(3))
        );
        assert!((t.review_efficiency.unwrap() - 200.0 / 3.0).abs() < 1e-9);
        assert!((t.testing_efficiency.unwrap() - 100.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn recovery_pairs_within_a_category_and_averages() {
        let sessions = [current(vec![
            run(BuildFail, 0, Category::Typecheck),
            run(BuildOk, 1, Category::Build),
            run(BuildFail, 2, Category::Build),
            run(BuildOk, 6, Category::Build),
            run(BuildOk, 10, Category::Typecheck),
            run(BuildFail, 11, Category::Build),
            slice(0, 11, Some(HoldReason::Unknown)),
        ])];
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&input(&sessions, &u, &s));
        // typecheck 0 -> 10 (10 min), build 2 -> 6 (4 min); the build fail at 11 never recovers.
        assert_eq!((t.mean_build_recovery_minutes, t.build_unrecovered), (Some(7.0), Some(1)));
        let none = [current(vec![run(BuildFail, 0, Category::Build), slice(0, 0, None)])];
        let t = compute(&input(&none, &u, &s));
        assert_eq!(
            (t.mean_build_recovery_minutes, t.reasons.get("mean_build_recovery_minutes")),
            (None, Some(&"no_recovery"))
        );
    }

    #[test]
    fn rework_cycles_need_an_edit_between_pushes() {
        let sessions = [current(vec![
            sig(CodeEdit, 0),
            sig(Pushed, 1),
            sig(Pushed, 2),
            sig(CodeEdit, 3),
            sig(Pushed, 4),
            sig(CodeEdit, 5),
            sig(Pushed, 6),
            sig(Pushed, 7),
            slice(0, 7, Some(HoldReason::Unknown)),
        ])];
        let (u, s) = (Usage::default(), settings(15));
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!((t.submitted_at, t.rework_cycles), (Some(MIN), Some(2)));
    }

    #[test]
    fn dependent_figures_inherit_their_input_reason() {
        let sessions = [fixture_a()];
        let u = Usage::default();
        let s = MetricSettings { minutes_per_point: Some(3.0), ..settings(15) };
        for (e, why) in [
            (Estimate::NoField, "no_estimation_field"),
            (Estimate::NotEstimated, "not_estimated"),
            (Estimate::NotSynced, "not_synced"),
        ] {
            let t = compute(&TicketInput { estimate: e, ..input(&sessions, &u, &s) });
            assert_eq!(t.reasons.get("time_variance_minutes"), Some(&why));
        }
        let s = settings(15);
        let t =
            compute(&TicketInput { estimate: Estimate::Points(9.0), ..input(&sessions, &u, &s) });
        assert_eq!(t.reasons.get("time_variance_minutes"), Some(&"no_calibration"));
        let s = MetricSettings { minutes_per_point: Some(3.0), ..settings(15) };
        let t =
            compute(&TicketInput { estimate: Estimate::Points(9.0), ..input(&sessions, &u, &s) });
        assert_eq!(t.time_variance_minutes, Some(7.0 - 27.0), "under the estimate is negative");
    }

    #[test]
    fn prompts_and_cost_per_prompt() {
        let sessions = [current(vec![
            sig(Prompt, 0),
            sig(Prompt, 1),
            sig(Prompt, 2),
            sig(Prompt, 3),
            slice(0, 3, None),
        ])];
        let u = Usage { api_cost: Some(2.0), api_cost_n: 2, sessions: 2, ..Default::default() };
        let s = settings(15);
        let t = compute(&input(&sessions, &u, &s));
        assert_eq!((t.prompts, t.cost_per_prompt_cycle), (Some(4), Some(0.5)));
        let short = Usage { api_cost: Some(2.0), api_cost_n: 1, sessions: 2, ..Default::default() };
        assert_eq!(
            compute(&input(&sessions, &short, &s)).reasons.get("cost_per_prompt_cycle"),
            Some(&"partial_cost")
        );
        let unpriced = Usage { sessions: 1, ..Default::default() };
        let t = compute(&input(&sessions, &unpriced, &s));
        assert_eq!((t.ai_token_cost, t.reasons.get("ai_token_cost")), (None, Some(&"not_priced")));
        assert_eq!(t.reasons.get("cost_per_prompt_cycle"), Some(&"not_priced"));
    }

    #[test]
    fn escape_boundaries() {
        let (u, s) = (Usage::default(), settings(15));
        // A PR between the tick and the failure ends the tick's window.
        let cut = [current(vec![
            sig(TaskTick, 0),
            sig(PrCreated, 1),
            run(TestFail, 2, Category::Test),
            run(TestOk, 3, Category::Test),
            slice(0, 3, None),
        ])];
        let t = compute(&input(&cut, &u, &s));
        assert_eq!((t.escaped_task_defects, t.test_defects), (Some(0), Some(1)));
        // A failure that never recovers is an ordinary defect, not an escape.
        let stuck =
            [current(vec![sig(TaskTick, 0), run(TestFail, 1, Category::Test), slice(0, 1, None)])];
        let t = compute(&input(&stuck, &u, &s));
        assert_eq!((t.escaped_task_defects, t.test_defects), (Some(0), Some(1)));
        // Two ticks, one failure: only the later tick's window holds it.
        let two = [current(vec![
            sig(TaskTick, 0),
            sig(TaskTick, 1),
            run(TestFail, 2, Category::Test),
            run(TestFail, 3, Category::Test),
            run(TestOk, 4, Category::Test),
            slice(0, 4, None),
        ])];
        let t = compute(&input(&two, &u, &s));
        assert_eq!((t.escaped_task_defects, t.test_defects), (Some(1), Some(0)));
    }

    #[test]
    fn every_null_has_a_reason() {
        let u = Usage::default();
        let s = settings(15);
        let edited = [current(vec![sig(CodeEdit, 0), slice(0, 0, None)])];
        let empty = [current(vec![])];
        for sessions in [&[][..], &edited[..], &empty[..], &[fixture_a()][..]] {
            let t = compute(&input(sessions, &u, &s));
            let v = serde_json::to_value(&t).unwrap();
            for (key, value) in v.as_object().unwrap() {
                if value.is_null() {
                    assert!(t.reasons.contains_key(key.as_str()), "{key} is null with no reason");
                }
            }
        }
        let t = compute(&input(&empty, &u, &s));
        assert_eq!(t.reasons.get("worked_minutes"), Some(&"no_activity"));
        let t = compute(&input(&edited, &u, &s));
        assert_eq!(t.reasons.get("submitted_via"), Some(&"not_submitted"));
        let t = compute(&input(&[], &u, &s));
        assert_eq!(t.reasons.get("submitted_via"), Some(&"no_sessions"));
    }

    #[test]
    fn instants_serialise_as_rfc3339() {
        let sessions = [fixture_a()];
        let (u, s) = (Usage::default(), settings(15));
        let v = serde_json::to_value(compute(&input(&sessions, &u, &s))).unwrap();
        assert_eq!(v["work_started_at"], serde_json::json!("1970-01-01T00:00:00Z"));
        assert_eq!(v["submitted_at"], serde_json::json!("1970-01-01T00:32:00Z"));
    }

    /// The kinds are the DDL's, in its order, and the phase-inference kinds are
    /// appended (spec ticket-phase-inference P1).
    #[test]
    fn signal_kinds_are_exactly_the_ddl_enum_labels() {
        let labels = crate::tracker::test_support::ddl_enum_labels("session_signal_kind");
        let ours: Vec<&str> = SignalKind::ALL.iter().map(|k| k.as_str()).collect();
        assert_eq!(labels, ours);
        assert_eq!(crate::tracker::test_support::dbml_enum_labels("session_signal_kind"), ours);
        assert!(ours.ends_with(&["phase_marker", "spec_edit"]), "{ours:?}");
        for k in SignalKind::ALL {
            assert_eq!(SignalKind::parse(k.as_str()), Some(k));
        }
        assert_eq!(SignalKind::parse("phase"), None);
    }

    // ---- ticket phase inference (spec ticket-phase-inference P3–P6) ----

    fn mark(reference: &str, minute: i64) -> Signal {
        Signal { reference: Some(reference.into()), ..sig(PhaseMarker, minute) }
    }
    fn figures(sessions: &[SessionSignals]) -> TicketSdlc {
        compute(&input(sessions, &Usage::default(), &settings(15)))
    }
    fn phase_ms(t: &TicketSdlc) -> [Option<i64>; 4] {
        let n = t.numerators;
        [n.analyze_ms, n.plan_ms, n.execute_ms, n.review_ms]
    }
    fn phase_reasons(t: &TicketSdlc) -> [Option<&str>; 4] {
        PHASE_FIGURES.map(|k| t.reasons.get(k).copied())
    }
    fn bounds(t: &TicketSdlc) -> Vec<(&str, i64, &str, &str)> {
        t.phase_boundaries.iter().map(|b| (b.phase, b.at, b.source, b.evidence.as_str())).collect()
    }
    /// P5's invariant, and each figure is its numerator in minutes.
    fn partitions_worked_time(t: &TicketSdlc) {
        let ms = phase_ms(t);
        assert_eq!(ms.iter().flatten().sum::<i64>(), t.numerators.worked_ms.unwrap(), "{ms:?}");
        let minutes = [t.analyze_minutes, t.plan_minutes, t.execute_minutes, t.review_minutes];
        assert_eq!(minutes, ms.map(|m| m.map(|m| m as f64 / MS_PER_MIN)));
    }

    /// The recorded OpenSpec session (done gate 3), as `SignalEvent`s: a generated
    /// fixture (`scripts/anonymize-signal-events.py`) checked against its meta.
    fn recorded_openspec_session() -> SessionSignals {
        use sensei_model::model::sdlc::classify::Catalogue;
        use sensei_model::model::sdlc::signals::{SignalEvent, derive_signals};
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/sdlc/openspec-ticket.jsonl");
        let body = std::fs::read_to_string(&path).expect("the recorded fixture");
        // Provenance: generated by scripts/anonymize-signal-events.py, never edited.
        let meta: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(path.with_extension("meta.json")).expect("its .meta.json"),
        )
        .unwrap();
        use sha2::{Digest, Sha256};
        assert_eq!(
            meta["fixture_sha256"].as_str(),
            Some(format!("{:x}", Sha256::digest(body.as_bytes())).as_str()),
            "the fixture was edited after it was generated; regenerate it instead"
        );
        let text = |v: &serde_json::Value, k: &str| v[k].as_str().map(str::to_string);
        let events: Vec<SignalEvent> = body
            .lines()
            .map(|l| {
                let v: serde_json::Value = serde_json::from_str(l).expect("a JSON line");
                SignalEvent {
                    id: v["id"].as_i64().unwrap(),
                    ts: v["ts"].as_i64().unwrap(),
                    event_type: text(&v, "event_type").unwrap(),
                    tool_name: text(&v, "tool_name"),
                    tool_use_id: text(&v, "tool_use_id"),
                    command: text(&v, "command"),
                    path: text(&v, "path"),
                    skill: text(&v, "skill"),
                    prompt: text(&v, "prompt"),
                    response_type: text(&v, "response_type"),
                    notification_type: text(&v, "notification_type"),
                    ..Default::default()
                }
            })
            .collect();
        let catalogue = Catalogue::compile(Vec::new(), Vec::new(), String::new()).unwrap();
        let now = events.last().unwrap().ts;
        current(derive_signals(&events, &catalogue, &[], now).expect("derives"))
    }

    #[test]
    fn the_recorded_openspec_session_splits_into_its_phases() {
        let s = recorded_openspec_session();
        let first_code = s.signals.iter().find(|x| x.kind == CodeEdit).map(|x| x.at);
        assert_eq!(first_code, Some(1_796_899_995_081), "16:23:15.081, the first src/ Write");
        let t = figures(&[s]);
        assert_eq!(
            bounds(&t),
            [
                ("analyze", 1_796_886_032_830, "inferred", "slice"),
                ("plan", 1_796_886_240_147, "marker", "openspec-ff-change"),
                ("execute", 1_796_899_967_783, "marker", "/openspec-apply-change"),
            ]
        );
        assert_eq!(phase_ms(&t), [Some(207_317), Some(143_617), Some(525_815), None]);
        assert_eq!(t.numerators.worked_ms, Some(876_749));
        assert_eq!(phase_reasons(&t)[3], Some("not_submitted"));
        partitions_worked_time(&t);
    }

    #[test]
    fn a_sensei_ticket_has_every_boundary() {
        let t = figures(&[current(vec![
            slice(0, 14, None),
            sig(Prompt, 0),
            mark("plan:/sensei:plan", 2),
            sig(SpecEdit, 5),
            mark("execute:/sensei:build", 10),
            sig(CodeEdit, 12),
            slice(30, 50, None),
            sig(CodeEdit, 31),
            sig(PrCreated, 40),
            sig(Review, 42),
            sig(CodeEdit, 45),
        ])]);
        assert_eq!(
            bounds(&t),
            [
                ("analyze", 0, "inferred", "slice"),
                ("plan", 2 * MIN, "marker", "/sensei:plan"),
                ("execute", 10 * MIN, "marker", "/sensei:build"),
                ("review", 40 * MIN, "inferred", "pr_created"),
            ]
        );
        assert_eq!(phase_ms(&t), [Some(2 * MIN), Some(8 * MIN), Some(14 * MIN), Some(10 * MIN)]);
        partitions_worked_time(&t);
    }

    #[test]
    fn without_a_framework_plan_is_zero_and_absent() {
        let t = figures(&[current(vec![slice(0, 20, None), sig(CodeEdit, 5), sig(Pushed, 15)])]);
        assert_eq!(
            bounds(&t),
            [
                ("analyze", 0, "inferred", "slice"),
                ("execute", 5 * MIN, "inferred", "code_edit"),
                ("review", 15 * MIN, "inferred", "pushed"),
            ]
        );
        assert_eq!(phase_ms(&t), [Some(5 * MIN), Some(0), Some(10 * MIN), Some(5 * MIN)]);
        assert_eq!(t.plan_minutes, Some(0.0));
        partitions_worked_time(&t);
    }

    #[test]
    fn a_later_plan_marker_leaves_the_first() {
        let t = figures(&[current(vec![
            slice(0, 30, None),
            mark("plan:openspec-ff-change", 2),
            mark("execute:/opsx:apply", 10),
            sig(CodeEdit, 12),
            mark("plan:openspec-ff-change", 20),
        ])]);
        assert_eq!(bounds(&t)[1], ("plan", 2 * MIN, "marker", "openspec-ff-change"));
        assert_eq!(phase_ms(&t)[1], Some(8 * MIN));
        partitions_worked_time(&t);
    }

    #[test]
    fn plan_evidence_after_execution_began_is_skipped_planning() {
        // A plan marker in a later session, after code edits.
        let t = figures(&[
            current(vec![slice(0, 10, None), sig(CodeEdit, 2)]),
            current(vec![slice(100, 110, None), mark("plan:/sensei:plan", 101)]),
        ]);
        assert_eq!(bounds(&t)[1], ("plan", 2 * MIN, "clamped", "/sensei:plan"));
        assert_eq!(phase_ms(&t), [Some(2 * MIN), Some(0), Some(18 * MIN), None]);
        partitions_worked_time(&t);
        // A spec edit after the first code edit, with no earlier plan evidence.
        let t = figures(&[current(vec![slice(0, 20, None), sig(CodeEdit, 3), sig(SpecEdit, 8)])]);
        assert_eq!(bounds(&t)[1], ("plan", 3 * MIN, "clamped", "spec_edit"));
        assert_eq!(phase_ms(&t)[1], Some(0));
        partitions_worked_time(&t);
    }

    #[test]
    fn an_execute_marker_before_the_first_code_edit_starts_execution() {
        let t = figures(&[current(vec![
            slice(0, 20, None),
            mark("execute:/sensei:build", 5),
            sig(CodeEdit, 10),
        ])]);
        assert_eq!(bounds(&t)[1], ("execute", 5 * MIN, "marker", "/sensei:build"));
        assert_eq!(phase_ms(&t), [Some(5 * MIN), Some(0), Some(15 * MIN), None]);
        partitions_worked_time(&t);
    }

    #[test]
    fn a_marker_only_execution_has_no_work_start() {
        let t = figures(&[current(vec![slice(0, 20, None), mark("execute:/sensei:build", 4)])]);
        assert_eq!(phase_ms(&t), [Some(4 * MIN), Some(0), Some(16 * MIN), None]);
        assert_eq!(t.work_started_at, None);
        assert_eq!(t.reasons.get("work_started_at"), Some(&"not_started"));
        assert_eq!(t.reasons.get("review_minutes"), Some(&"not_started"));
        assert_eq!(t.reasons.get("submitted_at"), Some(&"not_started"));
        partitions_worked_time(&t);
    }

    /// A tie on `at` goes to the marker, whatever the signal order (session 568ec3c4).
    #[test]
    fn a_tie_goes_to_the_marker() {
        let t = figures(&[current(vec![
            slice(0, 20, None),
            sig(SpecEdit, 5),
            mark("plan:/sensei:plan", 5),
            sig(CodeEdit, 10),
            mark("execute:/sensei:build", 10),
        ])]);
        assert_eq!(bounds(&t)[1], ("plan", 5 * MIN, "marker", "/sensei:plan"));
        assert_eq!(bounds(&t)[2], ("execute", 10 * MIN, "marker", "/sensei:build"));
    }

    // Null table (P5), one test per row.

    #[test]
    fn null_row_blocked_tickets_take_the_parent_reason() {
        assert_eq!(phase_reasons(&figures(&[])), [Some("no_sessions"); 4]);
        let waiting = [SessionSignals { current: false, ..Default::default() }];
        let t = figures(&waiting);
        assert_eq!(phase_reasons(&t), [Some("not_derived"); 4]);
        assert!(t.phase_boundaries.is_empty());
    }

    #[test]
    fn null_row_a_version_stale_session_waits() {
        // A v2 (or, after a downgrade, newer) mark: current, but not at DERIVE_VERSION.
        let stale = SessionSignals {
            version_current: false,
            ..current(vec![slice(0, 20, None), sig(CodeEdit, 5), sig(Pushed, 15)])
        };
        let t = figures(&[stale]);
        assert_eq!(phase_reasons(&t), [Some("not_derived"); 4]);
        assert_eq!(phase_ms(&t), [None; 4]);
        assert!(t.phase_boundaries.is_empty());
        assert_eq!((t.worked_minutes, t.execution_hours), (Some(20.0), Some(10.0 / 60.0)));
        // Stale outranks failed.
        let failed = SessionSignals { failed: true, version_current: true, ..Default::default() };
        let stale = SessionSignals { version_current: false, ..current(vec![]) };
        let t = figures(&[failed, stale]);
        assert_eq!(t.reasons.get("plan_minutes"), Some(&"not_derived"));
        assert_eq!(t.reasons.get("compile_defects"), Some(&"derivation_failed"));
    }

    #[test]
    fn null_row_a_failed_session_names_the_failure() {
        let failed = SessionSignals { failed: true, version_current: true, ..Default::default() };
        assert_eq!(phase_reasons(&figures(&[failed])), [Some("derivation_failed"); 4]);
    }

    #[test]
    fn null_row_no_activity() {
        let t = figures(&[current(vec![sig(Prompt, 0)])]);
        assert_eq!(phase_reasons(&t), [Some("no_activity"); 4]);
        assert!(t.phase_boundaries.is_empty());
    }

    #[test]
    fn null_row_neither_plan_nor_execute() {
        let t = figures(&[current(vec![slice(0, 10, None), sig(Prompt, 0)])]);
        assert_eq!(phase_ms(&t), [Some(10 * MIN), None, None, None]);
        assert_eq!(
            phase_reasons(&t),
            [None, Some("phase_not_reached"), Some("phase_not_reached"), Some("not_started")]
        );
        assert_eq!(bounds(&t), [("analyze", 0, "inferred", "slice")]);
        partitions_worked_time(&t);
    }

    #[test]
    fn null_row_plan_without_execute() {
        let t = figures(&[current(vec![slice(0, 10, None), mark("plan:/sensei:plan", 4)])]);
        assert_eq!(phase_ms(&t), [Some(4 * MIN), Some(6 * MIN), None, None]);
        assert_eq!(phase_reasons(&t), [None, None, Some("phase_not_reached"), Some("not_started")]);
        partitions_worked_time(&t);
    }

    #[test]
    fn sessions_a_day_apart_leave_the_gap_out() {
        let first =
            current(vec![slice(0, 10, None), mark("plan:/sensei:plan", 1), sig(CodeEdit, 5)]);
        let later = current(vec![slice(1440, 1450, None), sig(CodeEdit, 1442), sig(Pushed, 1448)]);
        let t = figures(&[first.clone(), later.clone()]);
        assert_eq!(phase_ms(&t), [Some(MIN), Some(4 * MIN), Some(13 * MIN), Some(2 * MIN)]);
        partitions_worked_time(&t);
        // D9: a session linked to two tickets gives both the same phases.
        let (a, b) = (figures(std::slice::from_ref(&later)), figures(&[later]));
        assert_eq!((phase_ms(&a), bounds(&a)), (phase_ms(&b), bounds(&b)));
    }

    /// Done gate 10: the new kinds move no pre-existing figure.
    #[test]
    fn phase_signals_change_no_existing_figure() {
        let strip = |t: TicketSdlc| {
            let mut v = serde_json::to_value(t).unwrap();
            let o = v.as_object_mut().unwrap();
            for k in PHASE_FIGURES {
                o.remove(k);
                o["reasons"].as_object_mut().unwrap().remove(k);
            }
            o.remove("phase_boundaries");
            v
        };
        let mut with = fixture_a();
        with.signals.extend([
            mark("plan:/sensei:plan", 0),
            sig(SpecEdit, 1),
            mark("execute:/sensei:build", 31),
        ]);
        let (before, after) = (figures(&[fixture_a()]), figures(&[with]));
        let old = |n: Numerators| Numerators {
            analyze_ms: None,
            plan_ms: None,
            execute_ms: None,
            review_ms: None,
            ..n
        };
        assert_eq!(old(before.numerators), old(after.numerators));
        assert_eq!(strip(before), strip(after));
    }

    /// P3: the earlier candidate wins; a marker only wins a tie. A spec written by
    /// hand before the framework command is planning.
    #[test]
    fn an_earlier_inferring_signal_beats_a_later_marker() {
        let t = figures(&[current(vec![
            slice(0, 20, None),
            sig(SpecEdit, 2),
            mark("plan:/sensei:plan", 5),
            sig(CodeEdit, 8),
            mark("execute:/sensei:build", 12),
        ])]);
        assert_eq!(bounds(&t)[1], ("plan", 2 * MIN, "inferred", "spec_edit"));
        assert_eq!(bounds(&t)[2], ("execute", 8 * MIN, "inferred", "code_edit"));
        partitions_worked_time(&t);
    }

    /// P4's cap on execute is a guard: review starts at a PR or push at or after
    /// the first code edit, so a push before it starts nothing.
    #[test]
    fn a_push_before_the_first_code_edit_starts_no_review() {
        let t = figures(&[current(vec![
            slice(0, 20, None),
            sig(Pushed, 5),
            sig(CodeEdit, 10),
            sig(Pushed, 15),
        ])]);
        assert_eq!(
            bounds(&t)[1..],
            [
                ("execute", 10 * MIN, "inferred", "code_edit"),
                ("review", 15 * MIN, "inferred", "pushed"),
            ]
        );
        partitions_worked_time(&t);
    }

    /// Every hook-event fixture is generated, with a `.meta.json` whose sha256 still
    /// matches: the control the leak guard's carve-out for this folder relies on.
    #[test]
    fn sdlc_fixtures_carry_provenance() {
        use sha2::{Digest, Sha256};
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sdlc");
        let mut seen = 0;
        for entry in std::fs::read_dir(&dir).expect("the fixture folder") {
            let f = entry.unwrap().path();
            if f.is_dir() {
                panic!("{} is a folder; fixtures sit directly in {}", f.display(), dir.display());
            }
            if f.extension().is_none_or(|x| x != "jsonl") {
                continue;
            }
            seen += 1;
            let meta_path = f.with_extension("meta.json");
            let meta: serde_json::Value = std::fs::read_to_string(&meta_path)
                .map(|m| serde_json::from_str(&m).expect("meta is JSON"))
                .unwrap_or_else(|_| {
                    panic!("{} has no .meta.json; regenerate it with scripts/anonymize-signal-events.py", f.display())
                });
            for key in ["case", "anonymiser_version", "fixture_sha256"] {
                assert!(
                    meta[key].as_str().is_some_and(|v| !v.is_empty()),
                    "{} lacks {key}",
                    meta_path.display()
                );
            }
            let body = std::fs::read(&f).unwrap();
            assert_eq!(
                meta["fixture_sha256"].as_str(),
                Some(format!("{:x}", Sha256::digest(&body)).as_str()),
                "{} was edited after it was generated; regenerate it instead",
                f.display()
            );
        }
        assert!(seen > 0, "no fixtures in {}", dir.display());
    }

    /// Done gate 12: the phase reason loads as a normal code at the first free
    /// precedence, and no two `sdlc_metrics` codes share one.
    #[test]
    fn phase_not_reached_is_a_reason_at_precedence_40() {
        let rows: Vec<serde_json::Value> =
            include_str!("../../../../database/import/staging/reason_codes.jsonl")
                .lines()
                .map(|l| serde_json::from_str(l).expect("a JSON line"))
                .filter(|v: &serde_json::Value| v["domain"] == "sdlc_metrics")
                .collect();
        let row = rows.iter().find(|v| v["code"] == "phase_not_reached").expect("registered");
        assert_eq!((row["kind"].as_str(), row["precedence"].as_i64()), (Some("normal"), Some(40)));
        assert_eq!(row["summary"], "Not reached yet");
        let mut precedences: Vec<i64> =
            rows.iter().map(|v| v["precedence"].as_i64().unwrap()).collect();
        precedences.sort();
        let n = precedences.len();
        precedences.dedup();
        assert_eq!(precedences.len(), n, "sdlc_metrics precedences are unique");
    }

    #[test]
    fn phase_figures_wait_with_the_signal_figures() {
        assert!(SIGNAL_FIGURES.ends_with(&PHASE_FIGURES));
    }

    #[test]
    fn phase_boundaries_serialise_with_rfc3339_instants() {
        let t = figures(&[current(vec![slice(0, 20, None), sig(CodeEdit, 5), sig(Pushed, 15)])]);
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(
            v["phase_boundaries"][1],
            serde_json::json!({
                "phase": "execute", "at": "1970-01-01T00:05:00Z",
                "source": "inferred", "evidence": "code_edit"
            })
        );
        assert_eq!(v["plan_minutes"], serde_json::json!(0.0));
    }
}
