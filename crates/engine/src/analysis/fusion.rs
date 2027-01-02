//! Reciprocal-rank fusion over ranked identifier lists (sensei-core#93).
//!
//! Hybrid search produces one ranking per arm — lexical, semantic,
//! structural — over incomparable score scales (BM25 floats, cosine
//! distances, edge weights). Reciprocal rank fusion merges them by
//! RANK alone: an item's score is the sum over arms of
//! `1 / (k + rank)` (1-based ranks; k = 60 is the Cormack et al.
//! default, damping low ranks so a near-top hit in any arm dominates).
//!
//! The properties the search layer relies on, each pinned by a test:
//!
//! - a hit ranked by several arms outranks a hit ranked highly by one;
//! - an EMPTY arm changes nothing (a missing signal degrades to the
//!   remaining arms' fused order — never to no answer);
//! - a single arm reproduces its own order exactly (scores strictly
//!   decrease with rank);
//! - duplicate ids within one arm count once — the best (first) rank;
//! - ties keep first-seen order (arm order, then rank), so fusion is
//!   deterministic for the same inputs on every run.
//!
//! This is the core primitive; arm producers live in the store
//! (semantic cosine, BM25 lexical, structural neighbours) and the
//! daemon composes them (sensei's `fuse_rankings` is the existing
//! two-arm instance — this generalises it to N arms over ids).

use std::collections::HashMap;
use std::hash::Hash;

/// The RRF damping constant default (Cormack et al.).
pub const RRF_K: f64 = 60.0;

/// Fuse ranked id lists into one ranking with RRF scores.
///
/// Returns `(id, score)` pairs, best first. `arms` are in priority
/// order for tie-breaking only — scores themselves are arm-symmetric.
pub fn fuse_ranked<K: Eq + Hash + Clone>(arms: &[&[K]], k: f64) -> Vec<(K, f64)> {
    let mut scores: HashMap<K, f64> = HashMap::new();
    let mut order: Vec<K> = Vec::new();
    for arm in arms {
        // Within one arm, an id's FIRST (best) rank is its contribution;
        // later duplicates in the same arm are the same hit restated.
        let mut seen_in_arm: std::collections::HashSet<&K> = std::collections::HashSet::new();
        for (rank, id) in arm.iter().enumerate() {
            if !seen_in_arm.insert(id) {
                continue;
            }
            let entry = scores.entry(id.clone()).or_insert_with(|| {
                order.push(id.clone());
                0.0
            });
            *entry += 1.0 / (k + (rank + 1) as f64);
        }
    }
    // Stable sort by score desc: equal scores keep first-seen order.
    let mut ranked: Vec<(K, f64)> = order
        .into_iter()
        .map(|id| {
            let score = scores[&id];
            (id, score)
        })
        .collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    ranked
}

/// [`fuse_ranked`] with the default constant, ids only.
pub fn fuse_ids<K: Eq + Hash + Clone>(arms: &[&[K]]) -> Vec<K> {
    fuse_ranked(arms, RRF_K).into_iter().map(|(id, _)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids<'a>(arms: &[&[&'a str]]) -> Vec<&'a str> {
        fuse_ids(arms)
    }

    #[test]
    fn a_hit_ranked_by_two_arms_outranks_single_arm_hits() {
        // C is in both arms → summed score beats A/B/D present in one.
        let fused = ids(&[&["A", "B", "C"], &["C", "D"]]);
        assert_eq!(fused, vec!["C", "A", "B", "D"]);
    }

    #[test]
    fn an_empty_semantic_arm_preserves_lexical_order() {
        let fused = ids(&[&["A", "B", "C"], &[]]);
        assert_eq!(fused, vec!["A", "B", "C"], "degrades to lexical exactly");
    }

    #[test]
    fn an_empty_lexical_arm_uses_semantic_order() {
        let fused = ids(&[&[], &["X", "Y", "Z"]]);
        assert_eq!(fused, vec!["X", "Y", "Z"], "degrades to semantic exactly");
    }

    #[test]
    fn all_arms_empty_is_empty() {
        assert!(fuse_ids::<&str>(&[&[], &[], &[]]).is_empty());
        assert!(fuse_ids::<&str>(&[]).is_empty());
    }

    #[test]
    fn a_third_structural_arm_can_lift_a_shared_hit_to_the_top() {
        // A is lexical+structural; B is semantic+structural with the
        // structural arm ranking it first. B's contributions
        // (1/62 + 1/61 + 1/61) beat A's (1/61 + 1/62): the structural
        // arm breaks what lexical+semantic alone left ambiguous.
        let fused = ids(&[&["A", "B"], &["B"], &["B", "A"]]);
        assert_eq!(fused, vec!["B", "A"]);
    }

    #[test]
    fn duplicates_within_one_arm_count_once_at_the_best_rank() {
        let fused = fuse_ranked::<&str>(&[&["A", "A", "B"]], RRF_K);
        assert_eq!(fused.len(), 2, "de-duplicated: {fused:?}");
        assert_eq!(fused[0].0, "A");
        assert!((fused[0].1 - 1.0 / (RRF_K + 1.0)).abs() < 1e-12);
    }

    #[test]
    fn ties_keep_first_seen_order() {
        // Symmetric single-arm ranks across two arms tie exactly; the
        // earlier arm's item wins the tie deterministically.
        let fused = ids(&[&["A", "B"], &["B", "A"]]);
        assert_eq!(fused, vec!["A", "B"]);
    }

    #[test]
    fn scores_decrease_strictly_with_rank_in_a_single_arm() {
        let fused = fuse_ranked::<&str>(&[&["A", "B", "C"]], RRF_K);
        assert!(fused[0].1 > fused[1].1 && fused[1].1 > fused[2].1);
    }
}
