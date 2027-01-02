//! DORA keys + release gate — the pure core of releases-and-dōjō
//! delivery metrics (sensei-core#97, scenarios
//! `releases-and-dora.feature` D-2/D-3/D-4 halves).
//!
//! Honesty rules baked into the types: no deployments ⇒ every key is
//! `None` ("not measured"), never 0 and never a passed gate; a key
//! computed from fewer than 5 deployments is flagged low-sample beside
//! its count; rework is `None` when the workspace can neither see Bug
//! tickets nor a hotfix convention; stability reads against the
//! workspace's OWN guardrail threshold, never a benchmark band. The
//! gate reads the release's change set (the delta findings it is
//! handed) — whole-workspace violations that predate the release
//! cannot block it. Deployment readers (GitHub Actions / Azure /
//! tags), the production-incident entity and gate persistence live
//! elsewhere and consume these decisions.

use serde::{Deserialize, Serialize};

// ── Inputs ─────────────────────────────────────────────────────────────────

/// One production deployment. Times are epoch seconds. There is
/// deliberately NO author field: DORA keys are never shown per author.
#[derive(Debug, Clone, PartialEq)]
pub struct Deployment {
    pub id: String,
    /// When the deployed commit landed (lead-time start).
    pub commit_time: i64,
    pub deployed_at: i64,
    /// This deployment closed a Bug ticket / was an unplanned fix.
    pub closes_bug_ticket: bool,
}

/// A git release tag as the fallback reader sees it (#108 D-1):
/// the tag name, the commit it points at, and when that commit landed.
#[derive(Debug, Clone, PartialEq)]
pub struct TagRef {
    pub name: String,
    pub commit_sha: String,
    pub commit_time: i64,
}

/// Tag fallback (#108): release tags become deployments when no forge
/// deployment record exists. A tag proves a release was cut at the
/// commit's time — `deployed_at` is the commit time (the only honest
/// timestamp a tag carries) and no tag-derived deployment closes a bug
/// ticket by itself. No tags ⇒ empty vec ⇒ keys read "not measured".
pub fn tag_deployments(tags: &[TagRef]) -> Vec<Deployment> {
    tags.iter()
        .map(|t| Deployment {
            id: t.name.clone(),
            commit_time: t.commit_time,
            deployed_at: t.commit_time,
            closes_bug_ticket: false,
        })
        .collect()
}

/// One production incident linked to a deployment.
#[derive(Debug, Clone, PartialEq)]
pub struct Incident {
    pub deployment_id: String,
    pub opened_at: i64,
    /// `None` while the incident is still open.
    pub restored_at: Option<i64>,
    pub blocking: bool,
}

// ── The five keys ──────────────────────────────────────────────────────────

/// The five DORA keys over one window. Every key is `None` when not
/// measured — absence of evidence is rendered as absence, never 0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DoraKeys {
    /// Production deployments per day over the window.
    pub deployment_frequency_per_day: Option<f64>,
    /// Median commit-to-production hours.
    pub lead_time_hours: Option<f64>,
    /// Fraction of production deployments that failed (had an incident).
    pub change_failure_rate: Option<f64>,
    /// Median incident open-to-restore hours (restored incidents only).
    pub time_to_restore_hours: Option<f64>,
    /// Unplanned-fix fraction; `None` when the workspace cannot tell.
    pub rework_rate: Option<f64>,
    /// Deployments the keys were computed from.
    pub sample: usize,
    /// `sample < 5`: shown beside each key, values still computed.
    pub low_sample: bool,
}

/// Compute the five keys from deployments + incidents over `window_days`.
///
/// A deployment "failed" iff at least one incident links to it. Lead
/// time is the median of `deployed_at - commit_time` over deployments
/// whose commit precedes their deployment. Rework needs a signal:
/// `rework_measurable = false` (no tracker, no hotfix convention)
/// yields `None`, never a fabricated 0.
pub fn compute_keys(
    deployments: &[Deployment],
    incidents: &[Incident],
    window_days: f64,
    rework_measurable: bool,
) -> DoraKeys {
    let sample = deployments.len();
    let none_keys = DoraKeys {
        deployment_frequency_per_day: None,
        lead_time_hours: None,
        change_failure_rate: None,
        time_to_restore_hours: None,
        rework_rate: None,
        sample,
        low_sample: sample < 5,
    };
    if sample == 0 || window_days <= 0.0 {
        return none_keys;
    }
    let failed_ids: std::collections::HashSet<&str> =
        incidents.iter().map(|i| i.deployment_id.as_str()).collect();
    let failed = deployments.iter().filter(|d| failed_ids.contains(d.id.as_str())).count();

    let lead_hours: Vec<f64> = deployments
        .iter()
        .filter(|d| d.commit_time <= d.deployed_at)
        .map(|d| (d.deployed_at - d.commit_time) as f64 / 3600.0)
        .collect();

    let restore_hours: Vec<f64> = incidents
        .iter()
        .filter_map(|i| i.restored_at.map(|r| (r - i.opened_at) as f64 / 3600.0))
        .filter(|h| *h >= 0.0)
        .collect();

    let rework = if rework_measurable {
        let bugs = deployments.iter().filter(|d| d.closes_bug_ticket).count();
        Some(bugs as f64 / sample as f64)
    } else {
        None
    };

    DoraKeys {
        deployment_frequency_per_day: Some(sample as f64 / window_days),
        lead_time_hours: median(&lead_hours),
        change_failure_rate: Some(failed as f64 / sample as f64),
        time_to_restore_hours: median(&restore_hours),
        rework_rate: rework,
        sample,
        low_sample: sample < 5,
    }
}

fn median(values: &[f64]) -> Option<f64> {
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

/// Read a change-failure rate against the workspace's OWN guardrail
/// threshold — "over 15%", never an elite/high/medium/low band.
pub fn cfr_reading(change_failure_rate: f64, threshold: f64) -> String {
    let pct = |v: f64| {
        let points = (v * 1000.0).round() / 10.0;
        if points.fract() == 0.0 { format!("{}", points as i64) } else { format!("{points}") }
    };
    if change_failure_rate > threshold {
        format!("over {}%", pct(threshold))
    } else {
        format!("at or under {}%", pct(threshold))
    }
}

// ── Release gate ───────────────────────────────────────────────────────────

/// The stability guardrail's consequence when trailing CFR is over
/// threshold: warn by default, block only when opted in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardrailMode {
    Warn,
    Block,
}

/// Everything the gate may look at. `new_hard_rule_violations` is the
/// release change set's DELTA (findings the change introduced) — the
/// gate never sees whole-workspace state.
#[derive(Debug, Clone, PartialEq)]
pub struct GateInput {
    /// Hard-rule violation names the change set adds.
    pub new_hard_rule_violations: Vec<String>,
    /// Ids of currently-open blocking production incidents.
    pub open_blocking_incidents: Vec<String>,
    /// Trailing change failure rate, when measured.
    pub trailing_change_failure_rate: Option<f64>,
    pub cfr_threshold: f64,
    pub guardrail: GuardrailMode,
}

/// The gate's decision. `Blocked`/`Warned` carry human-readable
/// reasons naming the offending target/incident.
#[derive(Debug, Clone, PartialEq)]
pub enum GateDecision {
    Ready,
    Blocked(Vec<String>),
    Warned(Vec<String>),
}

/// Evaluate the release gate.
pub fn evaluate_gate(input: &GateInput) -> GateDecision {
    let mut blocked: Vec<String> = Vec::new();
    for v in &input.new_hard_rule_violations {
        blocked.push(format!("hard-rule violation added by this release: {v}"));
    }
    for i in &input.open_blocking_incidents {
        blocked.push(format!("blocking production incident open: {i}"));
    }
    if !blocked.is_empty() {
        return GateDecision::Blocked(blocked);
    }
    if let Some(cfr) = input.trailing_change_failure_rate
        && cfr > input.cfr_threshold
    {
        let reason = format!(
            "change failure rate {} (guardrail {})",
            cfr_reading(cfr, input.cfr_threshold),
            if input.guardrail == GuardrailMode::Block { "blocking" } else { "warning" }
        );
        return if input.guardrail == GuardrailMode::Block {
            GateDecision::Blocked(vec![reason])
        } else {
            GateDecision::Warned(vec![reason])
        };
    }
    GateDecision::Ready
}

/// A maintainer's override of a blocked gate: shippable only WITH a
/// note, and the note is kept. An empty note overrides nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateOverride {
    pub note: String,
}

/// Apply an override note to a decision. Returns `Some(record)` only
/// when the decision was `Blocked` and the note is non-blank.
pub fn override_with_note(decision: &GateDecision, note: &str) -> Option<GateOverride> {
    if matches!(decision, GateDecision::Blocked(_)) && !note.trim().is_empty() {
        Some(GateOverride { note: note.trim().to_string() })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;
    const T0: i64 = 1_700_000_000;

    fn dep(id: &str, day: i64, lead_hours: i64, bug: bool) -> Deployment {
        Deployment {
            id: id.into(),
            commit_time: T0 + day * DAY - lead_hours * 3600,
            deployed_at: T0 + day * DAY,
            closes_bug_ticket: bug,
        }
    }

    fn hand_count_fixture() -> (Vec<Deployment>, Vec<Incident>) {
        // 10 deployments over 30 days; #3 and #7 fail via incidents
        // (restore 4h and 12h → median 8h); lead times 10h ×5, 20h ×5
        // → median 15h; two close Bug tickets.
        let mut deps = Vec::new();
        for i in 0..10 {
            let lead = if i < 5 { 10 } else { 20 };
            deps.push(dep(&format!("d{i}"), i as i64 * 2, lead, i == 1 || i == 4));
        }
        let incidents = vec![
            Incident {
                deployment_id: "d3".into(),
                opened_at: T0 + 6 * DAY,
                restored_at: Some(T0 + 6 * DAY + 4 * 3600),
                blocking: false,
            },
            Incident {
                deployment_id: "d7".into(),
                opened_at: T0 + 14 * DAY,
                restored_at: Some(T0 + 14 * DAY + 12 * 3600),
                blocking: true,
            },
        ];
        (deps, incidents)
    }

    #[test]
    fn the_five_keys_match_a_hand_count() {
        let (deps, incidents) = hand_count_fixture();
        let keys = compute_keys(&deps, &incidents, 30.0, true);
        assert_eq!(keys.sample, 10);
        assert!(!keys.low_sample);
        assert_eq!(keys.deployment_frequency_per_day, Some(10.0 / 30.0));
        assert_eq!(keys.lead_time_hours, Some(15.0), "median of five 10h and five 20h");
        assert_eq!(keys.change_failure_rate, Some(0.2), "2 of 10 deployments failed");
        assert_eq!(keys.time_to_restore_hours, Some(8.0), "median of 4h and 12h restores");
        assert_eq!(keys.rework_rate, Some(0.2), "2 bug-closing deploys of 10");
    }

    #[test]
    fn a_production_incident_moves_change_failure_rate_and_time_to_restore() {
        let (deps, mut incidents) = hand_count_fixture();
        let before = compute_keys(&deps, &incidents, 30.0, true);
        incidents.push(Incident {
            deployment_id: "d0".into(),
            opened_at: T0,
            restored_at: Some(T0 + 2 * 3600),
            blocking: false,
        });
        let after = compute_keys(&deps, &incidents, 30.0, true);
        assert_eq!(before.change_failure_rate, Some(0.2));
        assert_eq!(after.change_failure_rate, Some(0.3), "the linked deployment now counts failed");
        assert_eq!(after.time_to_restore_hours, Some(4.0), "median of 2h, 4h, 12h");
    }

    #[test]
    fn rework_rate_counts_unplanned_fixes_and_says_when_it_cannot_tell() {
        let (deps, incidents) = hand_count_fixture();
        assert_eq!(compute_keys(&deps, &incidents, 30.0, true).rework_rate, Some(0.2));
        assert_eq!(
            compute_keys(&deps, &incidents, 30.0, false).rework_rate,
            None,
            "no tracker and no hotfix convention: not measured, never 0"
        );
    }

    #[test]
    fn a_key_over_fewer_than_five_deployments_is_flagged_low_sample() {
        let deps = vec![dep("a", 0, 5, false), dep("b", 1, 5, false)];
        let keys = compute_keys(&deps, &[], 30.0, true);
        assert_eq!(keys.sample, 2);
        assert!(keys.low_sample, "2 deployments: flagged low sample beside the count");
        assert!(keys.deployment_frequency_per_day.is_some(), "values still computed");
    }

    #[test]
    fn no_deployments_is_not_measured_never_zero() {
        let keys = compute_keys(&[], &[], 30.0, true);
        assert_eq!(keys.sample, 0);
        assert_eq!(keys.deployment_frequency_per_day, None);
        assert_eq!(keys.lead_time_hours, None);
        assert_eq!(keys.change_failure_rate, None);
        assert_eq!(keys.time_to_restore_hours, None);
        assert_eq!(keys.rework_rate, None);
        assert!(keys.low_sample);
    }

    #[test]
    fn stability_keys_read_against_the_guardrail_never_a_benchmark_band() {
        let reading = cfr_reading(0.17, 0.15);
        assert_eq!(reading, "over 15%");
        assert!(
            !reading.contains("elite")
                && !reading.contains("high")
                && !reading.contains("medium")
                && !reading.contains("low")
        );
        assert_eq!(cfr_reading(0.10, 0.15), "at or under 15%");
    }

    fn gate_input() -> GateInput {
        GateInput {
            new_hard_rule_violations: vec![],
            open_blocking_incidents: vec![],
            trailing_change_failure_rate: Some(0.10),
            cfr_threshold: 0.15,
            guardrail: GuardrailMode::Warn,
        }
    }

    #[test]
    fn a_release_that_adds_a_hard_rule_violation_is_blocked_and_says_why() {
        let mut input = gate_input();
        input.new_hard_rule_violations = vec!["coverage auth/**".into()];
        let decision = evaluate_gate(&input);
        match &decision {
            GateDecision::Blocked(reasons) => {
                assert!(reasons[0].contains("coverage auth/**"), "names the target: {reasons:?}")
            }
            other => panic!("expected Blocked, got {other:?}"),
        }
        // Shippable only with a note — and the note is kept.
        assert_eq!(override_with_note(&decision, "  "), None, "blank note overrides nothing");
        let record = override_with_note(&decision, "ship: tracked in #42").expect("note kept");
        assert_eq!(record.note, "ship: tracked in #42");
        assert_eq!(override_with_note(&GateDecision::Ready, "n/a"), None);
    }

    #[test]
    fn the_gate_reads_the_release_change_set_not_the_whole_workspace() {
        // The gate only ever receives the change set's delta: an empty
        // delta passes even though pre-existing workspace violations
        // (which are simply not in this input) exist.
        assert_eq!(evaluate_gate(&gate_input()), GateDecision::Ready);
    }

    #[test]
    fn an_open_blocking_production_incident_holds_a_release() {
        let mut input = gate_input();
        input.open_blocking_incidents = vec!["inc-9".into()];
        match evaluate_gate(&input) {
            GateDecision::Blocked(reasons) => {
                assert!(reasons.iter().any(|r| r.contains("inc-9")), "names the incident")
            }
            other => panic!("expected Blocked, got {other:?}"),
        }
    }

    #[test]
    fn the_stability_guardrail_warns_by_default_and_blocks_only_when_opted_in() {
        let mut input = gate_input();
        input.trailing_change_failure_rate = Some(0.17);
        assert!(
            matches!(evaluate_gate(&input), GateDecision::Warned(_)),
            "default guardrail warns, does not block"
        );
        input.guardrail = GuardrailMode::Block;
        assert!(
            matches!(evaluate_gate(&input), GateDecision::Blocked(_)),
            "opted-in guardrail blocks"
        );
    }
    #[tokio::test]
    async fn store_incidents_move_cfr_and_hold_the_gate() {
        // Assembly: rows the store recorded feed the pure keys/gate.
        let pg = sensei_store::pg_store::PgStore::test_store().await;
        let ws = pg
            .create_workspace(&format!("_test:dora-asm-{}", uuid::Uuid::new_v4()), None, None)
            .await
            .unwrap();
        let dep_id = uuid::Uuid::new_v4();
        let opened = chrono::DateTime::from_timestamp(T0, 0).unwrap();
        pg.record_incident(&ws, &dep_id, "checkout 500s", true, opened).await.unwrap();

        let stored = pg.list_incidents(&ws).await.unwrap();
        let incidents: Vec<Incident> = stored
            .iter()
            .map(|(deployment_id, opened_at, restored_at, blocking)| Incident {
                deployment_id: deployment_id.to_string(),
                opened_at: *opened_at,
                restored_at: *restored_at,
                blocking: *blocking,
            })
            .collect();
        let deps = vec![
            Deployment {
                id: dep_id.to_string(),
                commit_time: T0 - 3600,
                deployed_at: T0,
                closes_bug_ticket: false,
            },
            dep("ok", 1, 5, false),
        ];
        let keys = compute_keys(&deps, &incidents, 30.0, true);
        assert_eq!(keys.change_failure_rate, Some(0.5), "1 of 2 deployments failed");

        let open = pg.open_blocking_incidents(&ws).await.unwrap();
        let decision = evaluate_gate(&GateInput {
            new_hard_rule_violations: vec![],
            open_blocking_incidents: open,
            trailing_change_failure_rate: None,
            cfr_threshold: 0.15,
            guardrail: GuardrailMode::Warn,
        });
        assert!(
            matches!(decision, GateDecision::Blocked(_)),
            "open blocking incident holds: {decision:?}"
        );

        sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
            .bind(ws)
            .execute(pg.pool())
            .await
            .ok();
    }

    #[test]
    fn tags_become_deployments_and_no_tags_is_not_measured() {
        // #108 D-1 fallback: tags map 1:1 with deployed_at = commit_time;
        // an empty tag set yields an empty sample, and compute_keys
        // reads that as None ("not measured"), never zero.
        let tags = vec![
            TagRef { name: "v1.2.0".into(), commit_sha: "abc".into(), commit_time: 100 },
            TagRef { name: "v1.3.0".into(), commit_sha: "def".into(), commit_time: 200 },
        ];
        let deps = tag_deployments(&tags);
        assert_eq!(deps.len(), 2);
        assert_eq!(deps[0].id, "v1.2.0");
        assert_eq!(deps[0].deployed_at, 100);
        assert!(!deps[0].closes_bug_ticket);
        assert!(tag_deployments(&[]).is_empty());
        let keys = compute_keys(&[], &[], 30.0, false);
        assert_eq!(keys.deployment_frequency_per_day, None);
    }
}
