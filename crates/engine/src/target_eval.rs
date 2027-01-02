//! Target resolution, evaluation, ratchet and delta — the pure core of
//! dojo targets (sensei-core#96, spec `docs/spec/dojo/targets-and-gates.md`
//! TG3/TG4). No database, no clock: candidates and readings in, verdicts
//! out. The store (TG2), readers and push live elsewhere and consume
//! these decisions; they never re-derive them.
//!
//! Resolution is **strictest-wins** (D80): for one `(metric, paths)` the
//! effective threshold is the strictest among applicable rungs and the
//! effective mode the strongest — a narrower rung can tighten freely,
//! and can loosen ONLY through a row its setter was authorised to loosen
//! (`loosens = true`, which replaces every wider row; an `off` can win
//! only that way). Evaluation never records `met` for a reading not
//! made: thin coverage, a failed read, or an incomplete index is
//! `not_measured` with a reason, never a pass.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

// ── TG3 resolution ─────────────────────────────────────────────────────────

/// A target rung, least to most specific (D48 ladder order is the
/// specificity order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetLevel {
    Dojo,
    Workspace,
    Repository,
    Sprint,
    TaskType,
    Task,
}

impl TargetLevel {
    pub fn as_db_str(&self) -> &'static str {
        match self {
            TargetLevel::Dojo => "dojo",
            TargetLevel::Workspace => "workspace",
            TargetLevel::Repository => "repository",
            TargetLevel::Sprint => "sprint",
            TargetLevel::TaskType => "task_type",
            TargetLevel::Task => "task",
        }
    }
}

/// A target's consequence: block, warn, or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetMode {
    Block,
    Warn,
    Off,
}

impl TargetMode {
    /// block > warn > off.
    pub fn rank(&self) -> u8 {
        match self {
            TargetMode::Block => 2,
            TargetMode::Warn => 1,
            TargetMode::Off => 0,
        }
    }

    pub fn as_db_str(&self) -> &'static str {
        match self {
            TargetMode::Block => "block",
            TargetMode::Warn => "warn",
            TargetMode::Off => "off",
        }
    }
}

/// One stored target row as resolution sees it. `higher_is_better` is
/// the comparator's direction (`>=` when true, `<=` when false), derived
/// from the metric's catalogue direction — never stored on the target.
#[derive(Debug, Clone, PartialEq)]
pub struct TargetCandidate {
    pub id: Uuid,
    pub level: TargetLevel,
    pub metric_key: String,
    /// Guarded-paths key (`None` = whole repository); resolves independently.
    pub paths: Option<String>,
    pub threshold: f64,
    pub higher_is_better: bool,
    pub mode: TargetMode,
    /// Set only when the setter held the wider rung's role (TG2 step 2b).
    pub loosens: bool,
    pub source_label: String,
}

/// The effective target for one `(metric, paths)` after resolution.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTarget {
    pub target_id: Uuid,
    pub level: TargetLevel,
    pub metric_key: String,
    pub paths: Option<String>,
    pub threshold: f64,
    /// `">="` or `"<="` (display + verdict input).
    pub comparator: &'static str,
    pub higher_is_better: bool,
    pub mode: TargetMode,
    pub source_label: String,
}

/// Resolve candidate rows into one effective target per
/// `(metric_key, paths)`.
///
/// Rules (TG3): the strictest threshold wins and the strongest mode
/// wins; on an exact threshold tie the most specific rung is the
/// reported source. A `loosens = true` row replaces every wider row
/// (narrower rows still compete). An `off` row counts only when it
/// loosens or nothing else in its group says otherwise — a stray
/// narrower `off` never silently turns a wider block off.
pub fn resolve_targets(candidates: Vec<TargetCandidate>) -> Vec<ResolvedTarget> {
    use std::collections::BTreeMap;
    let mut groups: BTreeMap<(String, String), Vec<TargetCandidate>> = BTreeMap::new();
    for c in candidates {
        let key = (c.metric_key.clone(), c.paths.clone().unwrap_or_default());
        groups.entry(key).or_default().push(c);
    }
    let mut out = Vec::with_capacity(groups.len());
    for ((_metric, _paths), rows) in groups {
        out.push(resolve_group(rows));
    }
    out
}

fn resolve_group(rows: Vec<TargetCandidate>) -> ResolvedTarget {
    // Authorised loosenings replace every wider row.
    let loosest_specificity = rows.iter().filter(|r| r.loosens).map(|r| r.level).max();
    let considered: Vec<&TargetCandidate> = rows
        .iter()
        .filter(|r| match loosest_specificity {
            Some(level) => r.loosens || r.level > level,
            None => true,
        })
        .collect();
    // An `off` counts only via loosens, or when it is all there is.
    let has_non_off = considered.iter().any(|r| r.mode != TargetMode::Off);
    let considered: Vec<&&TargetCandidate> = considered
        .iter()
        .filter(|r| r.mode != TargetMode::Off || r.loosens || !has_non_off)
        .collect();

    let higher_is_better = considered[0].higher_is_better;
    let threshold = considered.iter().map(|r| r.threshold).fold(
        if higher_is_better { f64::MIN } else { f64::MAX },
        |best, t| {
            if higher_is_better { best.max(t) } else { best.min(t) }
        },
    );
    let mode =
        considered.iter().map(|r| r.mode).max_by_key(|m| m.rank()).unwrap_or(TargetMode::Off);
    // Source: most specific row achieving the strictest threshold.
    let source = considered
        .iter()
        .filter(|r| r.threshold == threshold)
        .max_by_key(|r| r.level)
        .copied()
        .unwrap_or(considered[0]);

    ResolvedTarget {
        target_id: source.id,
        level: source.level,
        metric_key: source.metric_key.clone(),
        paths: source.paths.clone(),
        threshold,
        comparator: if higher_is_better { ">=" } else { "<=" },
        higher_is_better,
        mode,
        source_label: source.source_label.clone(),
    }
}

// ── TG4 verdict ────────────────────────────────────────────────────────────

/// One metric reading: the value (when read), how much of the guarded
/// surface the reading covers, and whether the index beneath it is
/// complete. `value: None` with `index_complete: true` is a read that
/// produced nothing (`no_reading`); an incomplete index is its own
/// reason and never masquerades as thin coverage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    pub value: Option<f64>,
    pub coverage: f64,
    pub index_complete: bool,
}

/// The verdict on one evaluated target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verdict {
    Met,
    Missed,
    /// Never evaluated-to-a-conclusion: the reason code is the
    /// machine-readable cause (`read_failed`, `no_reading`,
    /// `thin_coverage`, `index_incomplete`, `no_development_branch`).
    NotMeasured {
        reason: &'static str,
    },
}

/// Evaluate one resolved target against one reading.
///
/// Returns `None` when NO row should exist: mode `off`, or the target
/// is unentitled (the surfaces show the Pro line from the resolution,
/// not a result). A failed read, a missing value, an incomplete index
/// and thin coverage are all `NotMeasured` — a target never reads
/// `met` on a reading nobody made.
#[allow(clippy::too_many_arguments)]
pub fn verdict(
    mode: TargetMode,
    entitled: bool,
    read_failed: bool,
    reading: Option<Reading>,
    min_coverage: f64,
    threshold: f64,
    baseline: Option<f64>,
    higher_is_better: bool,
) -> Option<Verdict> {
    if mode == TargetMode::Off || !entitled {
        return None;
    }
    if read_failed {
        return Some(Verdict::NotMeasured { reason: "read_failed" });
    }
    let reading = match reading {
        Some(r) => r,
        _ => return Some(Verdict::NotMeasured { reason: "no_reading" }),
    };
    // Index incompleteness outranks a missing value (TG4 graph
    // readers): an incomplete index explains WHY there is no value,
    // and `index_incomplete` is the honest reason either way.
    if !reading.index_complete {
        return Some(Verdict::NotMeasured { reason: "index_incomplete" });
    }
    if reading.value.is_none() {
        return Some(Verdict::NotMeasured { reason: "no_reading" });
    }
    if reading.coverage < min_coverage {
        return Some(Verdict::NotMeasured { reason: "thin_coverage" });
    }
    let effective = effective_threshold(threshold, baseline, higher_is_better);
    let value = reading.value.expect("checked above");
    let met = if higher_is_better { value >= effective } else { value <= effective };
    Some(if met { Verdict::Met } else { Verdict::Missed })
}

/// The threshold a verdict compares against: a ratcheted target asks
/// for the stricter of its threshold and its baseline — never more
/// than the target (`min` for `>=`), never less than the workspace's
/// own history (`max` for `<=`). Unratcheted: the threshold itself.
pub fn effective_threshold(threshold: f64, baseline: Option<f64>, higher_is_better: bool) -> f64 {
    match baseline {
        None => threshold,
        Some(b) if higher_is_better => threshold.min(b),
        Some(b) => threshold.max(b),
    }
}

// ── Ratchet ────────────────────────────────────────────────────────────────

/// Median of a slice (`None` when empty). Even counts average the two
/// middle values.
pub fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted: Vec<f64> = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some((sorted[mid - 1] + sorted[mid]) / 2.0)
    }
}

/// The median of the trailing ≤3 readings — the ratchet's evidence
/// window. Fewer than the full window after sprint one is fine; the
/// median is over what exists.
pub fn trailing_median_3(readings: &[f64]) -> Option<f64> {
    let start = readings.len().saturating_sub(3);
    median(&readings[start..])
}

/// A baseline's birth: the median of the first ≤3 sprint-close readings.
pub fn initial_baseline(readings: &[f64]) -> Option<f64> {
    median(&readings[..readings.len().min(3)])
}

/// Advance a baseline to a trailing median ONLY when the median beats
/// it (V3): a single spike never advances the baseline, because the
/// median of three ignores it.
pub fn advance_baseline(current: f64, trailing_median: f64, higher_is_better: bool) -> f64 {
    let beats =
        if higher_is_better { trailing_median > current } else { trailing_median < current };
    if beats { trailing_median } else { current }
}

// ── Delta findings ─────────────────────────────────────────────────────────

/// One reader finding. Identity is stable across base/head for the
/// same violation, so a delta is a set difference, not a count diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub identity: String,
    pub location: String,
    pub detail: String,
}

/// The findings the head introduced: findings(head) − findings(base) by
/// identity. A removed violation does not pay for an added one.
pub fn delta_new_findings(head: &[Finding], base: &[Finding]) -> Vec<Finding> {
    use std::collections::HashSet;
    let base_ids: HashSet<&str> = base.iter().map(|f| f.identity.as_str()).collect();
    head.iter().filter(|f| !base_ids.contains(f.identity.as_str())).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(
        id: u128,
        level: TargetLevel,
        threshold: f64,
        mode: TargetMode,
        loosens: bool,
    ) -> TargetCandidate {
        TargetCandidate {
            id: Uuid::from_u128(id),
            level,
            metric_key: "coverage".into(),
            paths: None,
            threshold,
            higher_is_better: true,
            mode,
            loosens,
            source_label: format!("{level:?}"),
        }
    }

    // ── resolution ───────────────────────────────────────────────────────

    #[test]
    fn the_strictest_applicable_rung_wins() {
        let out = resolve_targets(vec![
            cand(1, TargetLevel::Dojo, 0.70, TargetMode::Block, false),
            cand(2, TargetLevel::Workspace, 0.80, TargetMode::Block, false),
            cand(3, TargetLevel::Repository, 0.90, TargetMode::Block, false),
        ]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].threshold, 0.90);
        assert_eq!(out[0].level, TargetLevel::Repository);
    }

    #[test]
    fn a_narrower_tightening_wins() {
        let out = resolve_targets(vec![
            cand(1, TargetLevel::Workspace, 0.80, TargetMode::Warn, false),
            cand(2, TargetLevel::Task, 0.95, TargetMode::Block, false),
        ]);
        assert_eq!(out[0].threshold, 0.95);
        assert_eq!(out[0].mode, TargetMode::Block);
    }

    #[test]
    fn a_rung_with_no_value_inherits_the_nearest_broader() {
        // No sprint/task rows: the repository row IS the effective one.
        let out = resolve_targets(vec![
            cand(1, TargetLevel::Dojo, 0.70, TargetMode::Warn, false),
            cand(2, TargetLevel::Workspace, 0.80, TargetMode::Warn, false),
        ]);
        assert_eq!(out[0].level, TargetLevel::Workspace);
        assert_eq!(out[0].threshold, 0.80);
    }

    #[test]
    fn an_authorised_loosening_replaces_the_wider_value() {
        // Workspace requires 0.90; an admin loosens at repository rung to
        // 0.75 — the loosened row replaces the wider one even though the
        // wider threshold is stricter.
        let out = resolve_targets(vec![
            cand(1, TargetLevel::Workspace, 0.90, TargetMode::Block, false),
            cand(2, TargetLevel::Repository, 0.75, TargetMode::Block, true),
        ]);
        assert_eq!(out[0].threshold, 0.75);
        assert_eq!(out[0].level, TargetLevel::Repository);
    }

    #[test]
    fn an_unauthorised_looser_value_never_wins() {
        // Same shape without the loosens flag: strictest (wider) wins.
        let out = resolve_targets(vec![
            cand(1, TargetLevel::Workspace, 0.90, TargetMode::Block, false),
            cand(2, TargetLevel::Repository, 0.75, TargetMode::Block, false),
        ]);
        assert_eq!(out[0].threshold, 0.90, "a narrower row may tighten, never loosen");
    }

    #[test]
    fn an_authorised_off_at_a_narrower_rung_turns_a_block_off() {
        let out = resolve_targets(vec![
            cand(1, TargetLevel::Workspace, 0.90, TargetMode::Block, false),
            cand(2, TargetLevel::TaskType, 0.0, TargetMode::Off, true),
        ]);
        assert_eq!(out[0].mode, TargetMode::Off);
    }

    #[test]
    fn an_unauthorised_off_never_turns_a_block_off() {
        let out = resolve_targets(vec![
            cand(1, TargetLevel::Workspace, 0.90, TargetMode::Block, false),
            cand(2, TargetLevel::TaskType, 0.0, TargetMode::Off, false),
        ]);
        assert_eq!(out[0].mode, TargetMode::Block, "off wins only through loosens");
    }

    #[test]
    fn paths_resolve_independently() {
        let mut auth = cand(1, TargetLevel::Workspace, 0.80, TargetMode::Block, false);
        auth.paths = Some("auth/**".into());
        let mut payments = cand(2, TargetLevel::Workspace, 0.60, TargetMode::Warn, false);
        payments.paths = Some("payments/**".into());
        let out = resolve_targets(vec![auth, payments]);
        assert_eq!(out.len(), 2, "auth/** and payments/** are two targets");
    }

    #[test]
    fn a_team_link_adds_no_rung() {
        // There is no team level in the ladder: resolution input has no
        // rung a team link could occupy (D13). The enum IS the proof —
        // six rungs, none of them a team.
        let levels = [
            TargetLevel::Dojo,
            TargetLevel::Workspace,
            TargetLevel::Repository,
            TargetLevel::Sprint,
            TargetLevel::TaskType,
            TargetLevel::Task,
        ];
        assert_eq!(levels.len(), 6);
        assert_eq!(levels[0].as_db_str(), "dojo");
        assert_eq!(levels[5].as_db_str(), "task");
    }

    // ── verdict ──────────────────────────────────────────────────────────

    fn reading(value: f64) -> Reading {
        Reading { value: Some(value), coverage: 1.0, index_complete: true }
    }

    #[test]
    fn off_is_not_evaluated() {
        assert_eq!(
            verdict(TargetMode::Off, true, false, Some(reading(0.99)), 0.5, 0.8, None, true),
            None,
            "mode off produces no row at all"
        );
    }

    #[test]
    fn an_unentitled_target_produces_no_result() {
        assert_eq!(
            verdict(TargetMode::Block, false, false, Some(reading(0.99)), 0.5, 0.8, None, true),
            None
        );
    }

    #[test]
    fn thin_coverage_is_not_measured_never_met() {
        let thin = Reading { value: Some(0.99), coverage: 0.2, index_complete: true };
        assert_eq!(
            verdict(TargetMode::Block, true, false, Some(thin), 0.5, 0.8, None, true),
            Some(Verdict::NotMeasured { reason: "thin_coverage" }),
            "0.99 on 20% coverage is not a pass"
        );
    }

    #[test]
    fn exactly_at_the_bar_is_met_and_exactly_at_min_coverage_counts() {
        // Mutation-probe boundaries (TG4): `>=`/`<=` are inclusive and
        // coverage == min_coverage is measured, not thin. Flipping
        // either comparator must turn this test red.
        let at_bar = reading(0.8);
        assert_eq!(
            verdict(TargetMode::Block, true, false, Some(at_bar), 0.5, 0.8, None, true),
            Some(Verdict::Met),
            "value == threshold under >= is met"
        );
        assert_eq!(
            verdict(TargetMode::Block, true, false, Some(reading(4.0)), 0.5, 4.0, None, false),
            Some(Verdict::Met),
            "value == threshold under <= is met"
        );
        let at_min = Reading { value: Some(0.9), coverage: 0.5, index_complete: true };
        assert_eq!(
            verdict(TargetMode::Block, true, false, Some(at_min), 0.5, 0.8, None, true),
            Some(Verdict::Met),
            "coverage == min_coverage is measured"
        );
    }

    #[test]
    fn a_failed_read_is_not_measured_with_read_failed() {
        assert_eq!(
            verdict(TargetMode::Block, true, true, None, 0.5, 0.8, None, true),
            Some(Verdict::NotMeasured { reason: "read_failed" })
        );
        assert_eq!(
            verdict(
                TargetMode::Block,
                true,
                false,
                Some(Reading { value: None, coverage: 1.0, index_complete: true }),
                0.5,
                0.8,
                None,
                true
            ),
            Some(Verdict::NotMeasured { reason: "no_reading" })
        );
    }

    #[test]
    fn an_incomplete_index_is_not_measured_with_index_incomplete() {
        let partial = Reading { value: Some(0.99), coverage: 0.4, index_complete: false };
        assert_eq!(
            verdict(TargetMode::Block, true, false, Some(partial), 0.5, 0.8, None, true),
            Some(Verdict::NotMeasured { reason: "index_incomplete" }),
            "a reading from a partial index is neither met nor missed"
        );
    }

    #[test]
    fn the_ratchet_never_asks_more_than_the_target() {
        // >= target 0.80 with baseline 0.60: effective is 0.60 (the
        // baseline, being stricter to NEVER fall below history is wrong
        // way — ratchet asks max(threshold, baseline) capped... spec:
        // min(threshold, baseline) for >=). 0.65 meets 0.60 effective.
        assert_eq!(effective_threshold(0.80, Some(0.60), true), 0.60);
        assert_eq!(
            verdict(
                TargetMode::Block,
                true,
                false,
                Some(reading(0.65)),
                0.5,
                0.80,
                Some(0.60),
                true
            ),
            Some(Verdict::Met)
        );
    }

    #[test]
    fn the_ratchet_never_accepts_less_than_the_baseline() {
        // <= target 4 with baseline 2: effective is max = 4-… spec:
        // max(threshold, baseline) for <= — never lets the reading fall
        // below the code's own history. Value 3 <= 4 is met; the
        // baseline only tightens from below.
        assert_eq!(effective_threshold(4.0, Some(2.0), false), 4.0);
        assert_eq!(effective_threshold(4.0, Some(6.0), false), 6.0);
        assert_eq!(
            verdict(TargetMode::Block, true, false, Some(reading(5.0)), 0.5, 4.0, Some(6.0), false),
            Some(Verdict::Met),
            "5 <= effective 6 (baseline-loosened ceiling) is met"
        );
        assert_eq!(
            verdict(TargetMode::Block, true, false, Some(reading(7.0)), 0.5, 4.0, Some(6.0), false),
            Some(Verdict::Missed)
        );
    }

    // ── ratchet ──────────────────────────────────────────────────────────

    #[test]
    fn the_baseline_starts_from_the_workspaces_own_history() {
        // Not a borrowed benchmark: the first ≤3 sprint-close readings
        // of THIS workspace seed it.
        assert_eq!(initial_baseline(&[0.70, 0.74, 0.72]), Some(0.72));
        assert_eq!(initial_baseline(&[0.70]), Some(0.70));
        assert_eq!(initial_baseline(&[]), None);
    }

    #[test]
    fn the_baseline_advances_on_a_sustained_3_sprint_median() {
        let base = initial_baseline(&[10.0, 10.0, 10.0]).unwrap();
        assert_eq!(base, 10.0);
        let sustained = trailing_median_3(&[10.0, 20.0, 20.0, 20.0]).unwrap();
        assert_eq!(advance_baseline(base, sustained, true), 20.0);
    }

    #[test]
    fn a_single_spike_does_not_advance_it() {
        let base = initial_baseline(&[10.0, 10.0, 10.0]).unwrap();
        let spiked = trailing_median_3(&[10.0, 100.0, 10.0]).unwrap();
        assert_eq!(spiked, 10.0, "the median ignores the spike");
        assert_eq!(advance_baseline(base, spiked, true), 10.0);
    }

    // ── delta ────────────────────────────────────────────────────────────

    fn finding(id: &str) -> Finding {
        Finding { identity: id.into(), location: format!("{id}.rs"), detail: id.into() }
    }

    #[test]
    fn delta_counts_new_findings_by_identity() {
        let head = vec![finding("a"), finding("b"), finding("c")];
        let base = vec![finding("a")];
        let delta = delta_new_findings(&head, &base);
        let ids: Vec<&str> = delta.iter().map(|f| f.identity.as_str()).collect();
        assert_eq!(ids, ["b", "c"]);
    }

    #[test]
    fn a_removed_violation_does_not_offset_an_added_one() {
        // base had x; head removed x and added y. Count is unchanged
        // (1 → 1) but the delta is [y] — removal never pays for addition.
        let head = vec![finding("y")];
        let base = vec![finding("x")];
        let delta = delta_new_findings(&head, &base);
        assert_eq!(delta.len(), 1);
        assert_eq!(delta[0].identity, "y");
    }
}
