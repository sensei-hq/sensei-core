//! Gap assistance detector (B5, sensei-core#46; doc 03): notices
//! repeated patterns in a person's OWN evidence and turns them into
//! guideline proposals for the existing memory triage flow. A gap is
//! a repeated pattern — never a single episode, never a comparison
//! with another person. Nothing auto-applies: proposals land in
//! triage, a human accepts them through the normal review flow.
//!
//! Pure detector + proposal emission. Checklist prompts, in-session
//! nudges and the self-review digest are sensei-side surfaces; the
//! profile-materialization task that will drive this detector is
//! tracked on #46 (B4 wiring).

use std::collections::BTreeMap;
use uuid::Uuid;

/// Aggregated facts over one 90-day window, as the detector consumes
/// them (assembled from profile + episode signals by the caller).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GapInput {
    /// Episodes carrying each friction tag in-window.
    pub friction_episodes: BTreeMap<String, usize>,
    /// Corrections that landed after a stated principle (B3b signal,
    /// summed over episodes).
    pub corrections_after_principle: usize,
    /// Facets whose coverage badge is `none` across the window.
    pub unexercised_facets: Vec<String>,
    /// Corrections by lifecycle stage.
    pub corrections_by_stage: BTreeMap<String, usize>,
    /// Friction tags that topped the PREVIOUS window (stagnation).
    pub prev_window_top_friction: Vec<String>,
    /// Total episodes in-window (evidence context for absences).
    pub window_episodes: usize,
}

/// One detected gap: a repeated pattern with its evidence count.
#[derive(Debug, Clone, PartialEq)]
pub struct DetectedGap {
    /// `repeated_friction` | `correction_loop` | `unexercised_facet` |
    /// `stage_concentration` | `stagnation`.
    pub kind: &'static str,
    pub detail: String,
    pub evidence_count: usize,
}

/// Friction episodes at/over which a tag is a repeated pattern (doc 03).
pub const REPEATED_FRICTION_MIN_EPISODES: usize = 4;
/// Corrections-after-principle at/over which a correction loop holds.
pub const CORRECTION_LOOP_MIN: usize = 2;

/// Detect gaps from aggregated facts. Deterministic order: friction
/// tags alphabetical, then loop, stages, unexercised, stagnation.
pub fn detect_gaps(input: &GapInput) -> Vec<DetectedGap> {
    let mut out = Vec::new();

    for (tag, count) in &input.friction_episodes {
        if *count >= REPEATED_FRICTION_MIN_EPISODES {
            out.push(DetectedGap {
                kind: "repeated_friction",
                detail: format!(
                    "Friction `{tag}` recurred in {count} episodes — a repeated pattern, not a one-off."
                ),
                evidence_count: *count,
            });
        }
    }

    if input.corrections_after_principle >= CORRECTION_LOOP_MIN {
        out.push(DetectedGap {
            kind: "correction_loop",
            detail: format!(
                "{} corrections landed after a stated principle — the principle is not holding yet.",
                input.corrections_after_principle
            ),
            evidence_count: input.corrections_after_principle,
        });
    }

    let total_corrections: usize = input.corrections_by_stage.values().sum();
    if total_corrections >= 3 {
        for (stage, count) in &input.corrections_by_stage {
            if *count * 2 >= total_corrections {
                out.push(DetectedGap {
                    kind: "stage_concentration",
                    detail: format!(
                        "{count} of {total_corrections} corrections cluster in the `{stage}` stage."
                    ),
                    evidence_count: *count,
                });
            }
        }
    }

    for facet in &input.unexercised_facets {
        out.push(DetectedGap {
            kind: "unexercised_facet",
            detail: format!(
                "Facet {facet} was never evidenced across {} episodes in this window.",
                input.window_episodes
            ),
            evidence_count: input.window_episodes,
        });
    }

    for (tag, count) in &input.friction_episodes {
        if *count >= REPEATED_FRICTION_MIN_EPISODES
            && input.prev_window_top_friction.iter().any(|t| t == tag)
        {
            out.push(DetectedGap {
                kind: "stagnation",
                detail: format!(
                    "Friction `{tag}` topped two consecutive windows ({count} episodes now) — no decline yet."
                ),
                evidence_count: *count,
            });
        }
    }

    out
}

/// Effectiveness check (doc 03): a guideline whose friction tag did
/// not decline within two windows is flagged for retirement review.
/// `windows_since_landing >= 2` and the count has not dropped.
pub fn guideline_needs_retirement_review(
    friction_at_landing: usize,
    friction_now: usize,
    windows_since_landing: u32,
) -> bool {
    windows_since_landing >= 2 && friction_now >= friction_at_landing
}

/// Deterministic dedupe key for a gap guideline: the same gap
/// re-detected next window must not spam triage with duplicates.
fn gap_fingerprint(gap: &DetectedGap) -> Uuid {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in gap.kind.bytes().chain(*b":").chain(gap.detail.bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    Uuid::from_u128((hash as u128) << 64 | u128::from(hash))
}

/// Emit guideline proposals for detected gaps into memory triage
/// (status `proposed`, never auto-applied). Gaps whose fingerprint
/// was already proposed are skipped. Returns the inserted count.
pub async fn propose_gap_guidelines(
    pg: &sensei_store::pg_store::PgStore,
    workspace_id: &Uuid,
    gaps: &[DetectedGap],
) -> Result<usize, String> {
    let mut inserted = 0usize;
    for gap in gaps {
        let source_id = gap_fingerprint(gap);
        // Dedupe on (source_id, origin='gap_detector') — its own
        // namespace, distinct from origin='learned' pattern provenance.
        if pg.memory_exists_with_origin(&source_id, "gap_detector").await? {
            continue;
        }
        pg.insert_memory(&sensei_store::pg_store::InsertMemory {
            workspace_id: Some(*workspace_id),
            scope: "workspace".into(),
            scope_filter: None,
            mtype: "convention".into(),
            title: format!("Guideline candidate ({})", gap.kind),
            content: gap.detail.clone(),
            impact: None,
            tags: vec!["gap-guideline".into()],
            triage_signal: None,
            status: "proposed".into(),
            namespace_id: None,
            enforcement: None,
            origin: Some("gap_detector".into()),
            source_id: Some(source_id),
            spine_slot: None,
            feature: None,
        })
        .await?;
        inserted += 1;
    }
    Ok(inserted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> GapInput {
        GapInput {
            friction_episodes: BTreeMap::from([
                ("silent_assumption".to_string(), 6),
                ("lost_context".to_string(), 2),
            ]),
            corrections_after_principle: 3,
            unexercised_facets: vec!["F10".into()],
            corrections_by_stage: BTreeMap::from([("fix".to_string(), 5), ("plan".to_string(), 1)]),
            prev_window_top_friction: vec!["silent_assumption".into()],
            window_episodes: 40,
        }
    }

    #[test]
    fn detects_every_gap_type_from_repeated_evidence() {
        let gaps = detect_gaps(&input());
        let kinds: Vec<&str> = gaps.iter().map(|g| g.kind).collect();
        assert_eq!(
            kinds,
            [
                "repeated_friction",
                "correction_loop",
                "stage_concentration",
                "unexercised_facet",
                "stagnation"
            ]
        );
        assert_eq!(gaps[0].evidence_count, 6);
        assert!(gaps[0].detail.contains("silent_assumption"));
    }

    #[test]
    fn a_single_episode_is_tuesday_not_a_pattern() {
        let thin = GapInput {
            friction_episodes: BTreeMap::from([("thin_spec".to_string(), 1)]),
            corrections_after_principle: 1,
            unexercised_facets: vec![],
            corrections_by_stage: BTreeMap::from([("fix".to_string(), 1)]),
            prev_window_top_friction: vec![],
            window_episodes: 3,
        };
        assert!(detect_gaps(&thin).is_empty(), "one-off signals never become gaps");
    }

    #[test]
    fn guideline_flagged_for_retirement_when_friction_does_not_decline() {
        assert!(!guideline_needs_retirement_review(6, 6, 1), "one window: too soon");
        assert!(guideline_needs_retirement_review(6, 6, 2), "two windows, no decline: review");
        assert!(guideline_needs_retirement_review(6, 9, 3), "worse: review");
        assert!(!guideline_needs_retirement_review(6, 3, 2), "declined: keep");
    }

    #[tokio::test]
    async fn gap_guidelines_propose_into_triage_once() {
        let pg = sensei_store::pg_store::PgStore::test_store().await;
        let ws = pg
            .create_workspace(&format!("_test:gaps-{}", Uuid::new_v4()), None, None)
            .await
            .unwrap();
        let gaps = detect_gaps(&input());
        let first = propose_gap_guidelines(&pg, &ws, &gaps).await.unwrap();
        assert_eq!(first, gaps.len());
        let second = propose_gap_guidelines(&pg, &ws, &gaps).await.unwrap();
        assert_eq!(second, 0, "re-detection dedupes by gap fingerprint");

        let proposed: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT title FROM sensei.memories
              WHERE workspace_id = $1 AND origin = 'gap_detector' AND status = 'proposed'",
        )
        .bind(ws)
        .fetch_all(pg.pool())
        .await
        .unwrap();
        assert_eq!(proposed.len(), gaps.len());

        sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
            .bind(ws)
            .execute(pg.pool())
            .await
            .ok();
    }
}
