//! Person skill profile aggregation (B4a, doc 02): folds scored episodes
//! into the export-format profile — facet levels under the pilot scoring
//! rules, coverage badges, opportunity notes, friction ranking.
//!
//! The export carries generic facet fields ONLY: session refs, never
//! transcript prose or quotes (those stay in the local evidence rows).
//! Pure: episodes in, profile JSON out — persistence/sync gating is B4b.

use chrono::{DateTime, Datelike, Utc};
use sensei_model::skill_facets::{SKILL_FACETS, SKILL_LEVELS};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// One scored episode folded into a profile. `facets` holds grounded
/// per-episode level calls as (facet id, level 1..=3).
#[derive(Debug, Clone, PartialEq)]
pub struct Episode {
    pub session_ref: String,
    pub started_at: DateTime<Utc>,
    pub stage: Option<String>,
    pub facets: Vec<(String, u8)>,
    pub friction_tags: Vec<String>,
    /// Outcome linkage (B3/F15, #46): the facet analyzer judged the
    /// goal achieved (`completed`/`mostly_achieved`), the session's
    /// token spend, and the files it edited — the inputs the
    /// cost-per-result and fast-accept signals read.
    pub accepted: bool,
    pub tokens: i64,
    pub files_edited: Vec<String>,
}

/// Build an [`Episode`] from stored parts: the `props.process.facets`
/// object (`{"F08": {"level": "L2"}}`) is parsed defensively — unknown
/// facet ids and levels outside `L1..L3` are dropped, never trusted.
#[allow(clippy::too_many_arguments)]
pub fn episode_from_parts(
    session_ref: &str,
    started_at: DateTime<Utc>,
    stage: Option<String>,
    facets_json: &serde_json::Value,
    friction_tags: Vec<String>,
    accepted: bool,
    tokens: i64,
    files_edited: Vec<String>,
) -> Episode {
    let mut facets = Vec::new();
    if let Some(obj) = facets_json.as_object() {
        for (id, call) in obj {
            if !SKILL_FACETS.iter().any(|(fid, _)| fid == id) {
                continue;
            }
            let Some(level) = call.get("level").and_then(|v| v.as_str()) else { continue };
            if !SKILL_LEVELS.contains(&level) {
                continue;
            }
            if let Some(n) = level.strip_prefix('L').and_then(|d| d.parse::<u8>().ok()) {
                facets.push((id.clone(), n));
            }
        }
    }
    Episode {
        session_ref: session_ref.to_string(),
        started_at,
        stage,
        facets,
        friction_tags,
        accepted,
        tokens,
        files_edited,
    }
}

/// Fast-accept-then-rework (B3/F15, #46): an accepted episode whose
/// edited files are edited again by a LATER episode. Returns the
/// session_refs of the reworked accepts (each once).
pub fn fast_accept_rework(episodes: &[&Episode]) -> std::collections::HashSet<String> {
    let mut sorted: Vec<&Episode> = episodes.to_vec();
    sorted.sort_by_key(|e| e.started_at);
    let mut flagged = std::collections::HashSet::new();
    for (i, earlier) in sorted.iter().enumerate() {
        if !earlier.accepted || earlier.files_edited.is_empty() {
            continue;
        }
        let later_edits_same = sorted[i + 1..]
            .iter()
            .any(|later| later.files_edited.iter().any(|f| earlier.files_edited.contains(f)));
        if later_edits_same {
            flagged.insert(earlier.session_ref.clone());
        }
    }
    flagged
}

/// Aggregate episodes into the doc-02 profile export for `subject`
/// (`git:{email}`) over the trailing 90-day window ending `now`.
///
/// Scoring (pilot defaults): a facet's level is the highest level with
/// ≥3 qualifying episodes in-window spanning ≥2 ISO weeks; badge
/// `sufficient` needs ≥5 episodes, ≥3 stages and recency ≤45 days,
/// `thin` ≥1 episode, else `none`. Every facet F01–F17 is emitted;
/// unobserved facets read level null / badge none — absence is never
/// scored as weakness. `calibrated` stays false until pilot
/// walkthroughs confirm a facet (doc 02 calibration).
pub fn build_profile(subject: &str, episodes: &[Episode], now: DateTime<Utc>) -> serde_json::Value {
    let window_start = now - chrono::Duration::days(90);
    let in_window: Vec<&Episode> =
        episodes.iter().filter(|e| e.started_at >= window_start && e.started_at <= now).collect();

    let mut facets_out = serde_json::Map::new();
    for (fid, _name) in SKILL_FACETS {
        // (level, episode) pairs evidencing this facet in-window.
        let evidencing: Vec<(u8, &Episode)> = in_window
            .iter()
            .filter_map(|e| e.facets.iter().find(|(id, _)| id == fid).map(|(_, lv)| (*lv, *e)))
            .collect();
        let episodes_n = evidencing.len();

        let mut level: Option<u8> = None;
        for candidate in [3u8, 2, 1] {
            let at_level: Vec<&Episode> =
                evidencing.iter().filter(|(lv, _)| *lv == candidate).map(|(_, e)| *e).collect();
            if at_level.len() < 3 {
                continue;
            }
            let weeks: BTreeSet<(i32, u32)> = at_level
                .iter()
                .map(|e| (e.started_at.iso_week().year(), e.started_at.iso_week().week()))
                .collect();
            if weeks.len() >= 2 {
                level = Some(candidate);
                break;
            }
        }

        let stages: Vec<String> = {
            let mut set: BTreeSet<String> = BTreeSet::new();
            for (_, e) in &evidencing {
                if let Some(s) = &e.stage {
                    set.insert(s.clone());
                }
            }
            set.into_iter().collect()
        };
        let recency_days: Option<i64> = evidencing
            .iter()
            .map(|(_, e)| e.started_at)
            .max()
            .map(|latest| (now - latest).num_days());
        let badge = if episodes_n == 0 {
            "none"
        } else if episodes_n >= 5 && stages.len() >= 3 && recency_days.is_some_and(|d| d <= 45) {
            "sufficient"
        } else {
            "thin"
        };

        let opportunity = match level {
            None if episodes_n == 0 => {
                "no qualifying episodes in window; facet not evidenced (opportunity unknown)"
                    .to_string()
            }
            None => format!(
                "evidenced in {episodes_n} episode(s) but no level reached 3 episodes spanning \
                 2 weeks; level untested, not failed"
            ),
            Some(lv) if lv < 3 => format!(
                "demonstrated L{lv}; episodes offered stages [{}]; higher levels untestable \
                 in this window",
                if stages.is_empty() { "unstaged".to_string() } else { stages.join(", ") }
            ),
            Some(lv) => format!(
                "demonstrated L{lv} across stages [{}]; no higher level exists to test",
                if stages.is_empty() { "unstaged".to_string() } else { stages.join(", ") }
            ),
        };

        facets_out.insert(
            fid.to_string(),
            json!({
                "level": level,
                "badge": badge,
                "episodes": episodes_n,
                "stages": stages,
                "recency_days": recency_days,
                "calibrated": false,
                "evidence": evidencing.iter().map(|(_, e)| e.session_ref.clone()).collect::<Vec<_>>(),
                "opportunity": opportunity,
            }),
        );
    }

    // Friction ranking over ALL in-window episodes (not per facet):
    // count desc, tag asc on tie — deterministic output.
    let mut friction: BTreeMap<String, usize> = BTreeMap::new();
    for e in &in_window {
        for tag in &e.friction_tags {
            *friction.entry(tag.clone()).or_default() += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = friction.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(5);

    // Outcome linkage (B3/F15, #46): accepted episodes in-window;
    // cost per accepted result is their token spend per head; a
    // fast-accept is an accepted episode whose files get edited
    // again in a later episode (rework). No accepted episodes ⇒
    // honestly null, never estimated.
    let reworked = fast_accept_rework(&in_window);
    let accepted_eps: Vec<_> = in_window.iter().filter(|e| e.accepted).collect();
    let first_try_rate = if accepted_eps.is_empty() {
        serde_json::Value::Null
    } else {
        let clean = accepted_eps.iter().filter(|e| !reworked.contains(&e.session_ref)).count();
        serde_json::json!(clean as f64 / accepted_eps.len() as f64)
    };
    let cost_per_result = if accepted_eps.is_empty() {
        serde_json::Value::Null
    } else {
        let total: i64 = accepted_eps.iter().map(|e| e.tokens).sum();
        serde_json::json!(total as f64 / accepted_eps.len() as f64)
    };
    let fast_accept_rework_count = reworked.len() as i64;

    json!({
        "subject": subject,
        "window_days": 90,
        "facets": facets_out,
        "outcomes": {
            "first_try_rate": first_try_rate,
            "cost_per_result": cost_per_result,
            "fast_accept_rework": fast_accept_rework_count,
        },
        "friction_top": ranked
            .iter()
            .map(|(tag, n)| json!({"tag": tag, "episodes": n}))
            .collect::<Vec<_>>(),
        "generated_at": now.to_rfc3339(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-31T12:00:00Z").unwrap().with_timezone(&Utc)
    }

    fn ep(ref_: &str, days_ago: i64, stage: Option<&str>, facets: &[(&str, u8)]) -> Episode {
        Episode {
            session_ref: ref_.to_string(),
            started_at: now() - chrono::Duration::days(days_ago),
            stage: stage.map(str::to_string),
            facets: facets.iter().map(|(f, l)| (f.to_string(), *l)).collect(),
            friction_tags: Vec::new(),
            accepted: false,
            tokens: 0,
            files_edited: vec![],
        }
    }

    fn ep_outcome(
        ref_: &str,
        days_ago: i64,
        accepted: bool,
        tokens: i64,
        files: &[&str],
    ) -> Episode {
        Episode {
            accepted,
            tokens,
            files_edited: files.iter().map(|f| f.to_string()).collect(),
            ..ep(ref_, days_ago, Some("build"), &[])
        }
    }

    #[test]
    fn level_needs_three_episodes_spanning_two_weeks() {
        // 2026-12-31 is a Thursday (ISO week 53). 3 episodes within days:
        // one ISO week only — one-off brilliance does not set a level.
        let eps = vec![
            ep("s1", 2, Some("build"), &[("F08", 2)]),
            ep("s2", 1, Some("build"), &[("F08", 2)]),
            ep("s3", 0, Some("test"), &[("F08", 2)]),
        ];
        let p = build_profile("git:a@b.c", &eps, now());
        let f08 = &p["facets"]["F08"];
        assert_eq!(f08["level"], serde_json::Value::Null, "same-week cluster sets no level");
        assert_eq!(f08["badge"], "thin", "evidenced but unqualified is thin, not none");
        assert_eq!(f08["episodes"], 3);
    }

    #[test]
    fn level_qualifies_with_three_episodes_across_two_weeks() {
        let eps = vec![
            ep("s1", 20, Some("build"), &[("F08", 2)]),
            ep("s2", 12, Some("build"), &[("F08", 2)]),
            ep("s3", 3, Some("test"), &[("F08", 2)]),
        ];
        let p = build_profile("git:a@b.c", &eps, now());
        assert_eq!(p["facets"]["F08"]["level"], 2);
    }

    #[test]
    fn higher_level_needs_its_own_three() {
        let eps = vec![
            ep("a", 30, Some("build"), &[("F14", 3)]),
            ep("b", 22, Some("build"), &[("F14", 3)]),
            ep("c", 15, Some("test"), &[("F14", 2)]),
            ep("d", 8, Some("test"), &[("F14", 2)]),
            ep("e", 2, Some("ship"), &[("F14", 2)]),
        ];
        let p = build_profile("git:a@b.c", &eps, now());
        let f14 = &p["facets"]["F14"];
        assert_eq!(f14["level"], 2, "L3 has only 2 episodes; L2 qualifies");
        assert_eq!(f14["badge"], "sufficient", "5 episodes, 3 stages, recent");
    }

    #[test]
    fn badge_and_window_boundaries() {
        // Stale evidence (>45d recency) caps at thin; >90d is out of window.
        let eps = vec![
            ep("old1", 80, Some("build"), &[("F01", 1)]),
            ep("old2", 70, Some("test"), &[("F01", 1)]),
            ep("old3", 60, Some("ship"), &[("F01", 1)]),
            ep("ancient", 120, Some("build"), &[("F01", 1)]),
        ];
        let p = build_profile("git:a@b.c", &eps, now());
        let f01 = &p["facets"]["F01"];
        assert_eq!(f01["episodes"], 3, "the 120-day episode is out of window");
        assert_eq!(f01["badge"], "thin", "recency 60d > 45d blocks sufficient");
        assert_eq!(f01["level"], 1, "weeks spanned, level still reads");
        assert_eq!(f01["recency_days"], 60);
    }

    #[test]
    fn every_facet_is_emitted_and_unobserved_reads_none() {
        let p = build_profile("git:a@b.c", &[], now());
        let facets = p["facets"].as_object().unwrap();
        assert_eq!(facets.len(), 17);
        for (fid, _) in SKILL_FACETS {
            let f = &facets[fid];
            assert_eq!(f["level"], serde_json::Value::Null, "{fid}");
            assert_eq!(f["badge"], "none", "{fid}");
            assert_eq!(f["calibrated"], false, "{fid}");
        }
        assert_eq!(p["subject"], "git:a@b.c");
        assert_eq!(p["window_days"], 90);
        assert!(p["generated_at"].as_str().unwrap().contains("2026-12-31"));
    }

    #[test]
    fn opportunity_note_names_offered_stages_and_censoring() {
        let eps = vec![
            ep("s1", 20, Some("build"), &[("F04", 1)]),
            ep("s2", 12, Some("build"), &[("F04", 1)]),
            ep("s3", 3, Some("build"), &[("F04", 1)]),
        ];
        let p = build_profile("git:a@b.c", &eps, now());
        let note = p["facets"]["F04"]["opportunity"].as_str().unwrap();
        assert!(note.contains("demonstrated L1"), "{note}");
        assert!(note.contains("build"), "{note}");
        assert!(note.contains("untestable"), "{note}");
    }

    #[test]
    fn friction_top_ranks_by_count_then_tag() {
        let mut eps = vec![ep("s1", 10, None, &[]), ep("s2", 5, None, &[]), ep("s3", 1, None, &[])];
        eps[0].friction_tags = vec!["lost_context".into(), "retry_storm".into()];
        eps[1].friction_tags = vec!["lost_context".into()];
        eps[2].friction_tags = vec!["retry_storm".into(), "thin_spec".into()];
        let p = build_profile("git:a@b.c", &eps, now());
        let top: Vec<serde_json::Value> = p["friction_top"].as_array().unwrap().clone();
        assert_eq!(top[0], json!({"tag": "lost_context", "episodes": 2}));
        assert_eq!(top[1], json!({"tag": "retry_storm", "episodes": 2}));
        assert_eq!(top[2], json!({"tag": "thin_spec", "episodes": 1}));
    }

    #[test]
    fn the_export_carries_refs_never_prose() {
        let eps = vec![ep("client-session-123", 2, Some("build"), &[("F08", 1)])];
        let p = build_profile("git:a@b.c", &eps, now());
        let text = serde_json::to_string(&p).unwrap();
        assert!(text.contains("client-session-123"), "refs are the evidence: {text}");
        assert!(!text.contains("quote"), "no evidence prose field leaks: {text}");
        assert_eq!(p["outcomes"]["first_try_rate"], serde_json::Value::Null);
        assert_eq!(p["outcomes"]["cost_per_result"], serde_json::Value::Null);
    }

    #[test]
    fn episode_from_parts_drops_unknown_facets_and_levels() {
        let json = json!({
            "F08": {"level": "L2"},
            "F99": {"level": "L1"},
            "F01": {"level": "L9"},
            "F02": {"level": 2},
            "F03": "junk",
        });
        let e = episode_from_parts("s", now(), None, &json, vec![], false, 0, vec![]);
        assert_eq!(e.facets, vec![("F08".to_string(), 2)]);
    }
    #[test]
    fn outcomes_link_cost_and_fast_accept_rework_over_accepted_episodes() {
        // B3/F15 (#46): cost per accepted result = accepted episodes'
        // tokens per head; fast-accept = accepted then same file
        // edited again later; first_try_rate excludes reworked accepts.
        let eps = vec![
            ep_outcome("s1", 30, true, 1000, &["auth/login.ts"]),
            ep_outcome("s2", 20, true, 3000, &["auth/session.ts"]),
            ep_outcome("s3", 10, false, 500, &["auth/login.ts"]),
            ep_outcome("s4", 5, true, 2000, &["web/app.ts"]),
        ];
        let p = build_profile("git:a@b.c", &eps, now());
        assert_eq!(p["outcomes"]["cost_per_result"], 2000.0, "6000 tokens / 3 accepted");
        assert_eq!(p["outcomes"]["fast_accept_rework"], 1, "s1 reworked by s3");
        assert_eq!(p["outcomes"]["first_try_rate"], 2.0 / 3.0);
    }

    #[test]
    fn outcomes_stay_null_without_accepted_episodes() {
        let eps = vec![ep_outcome("s1", 1, false, 900, &["a.rs"])];
        let p = build_profile("git:a@b.c", &eps, now());
        assert_eq!(p["outcomes"]["cost_per_result"], serde_json::Value::Null);
        assert_eq!(p["outcomes"]["first_try_rate"], serde_json::Value::Null);
        assert_eq!(p["outcomes"]["fast_accept_rework"], 0);
    }
}
