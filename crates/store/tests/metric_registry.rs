//! The metric registry seed (`database/import/staging/metrics.jsonl`) against what
//! the metrics actually measure, and the catalog against the registry. Pure: it
//! reads the files, so no database is needed.

use std::collections::BTreeSet;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn registry() -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(repo_root().join("database/import/staging/metrics.jsonl"))
        .expect("metrics.jsonl");
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn metric(key: &str) -> serde_json::Value {
    registry()
        .into_iter()
        .find(|m| m["key"] == key)
        .unwrap_or_else(|| panic!("{key} is not registered"))
}

fn text(m: &serde_json::Value, field: &str) -> String {
    m[field].as_str().unwrap_or_default().to_string()
}

/// The rating rule `sensei.metric_rating_facts` applies: how many thresholds the
/// value reaches — `threshold >= value` for lower_better, `<=` for higher_better.
fn rating(m: &serde_json::Value, value: f64) -> usize {
    let scale: Vec<f64> =
        m["rating_scale"].as_array().unwrap().iter().map(|t| t.as_f64().unwrap()).collect();
    match m["direction"].as_str().unwrap() {
        "lower_better" => scale.iter().filter(|t| **t >= value).count(),
        _ => scale.iter().filter(|t| **t <= value).count(),
    }
}

/// #154: the value is stored in SECONDS, but the scale read as minutes, so any
/// session slower than a minute scored 0 — 87% of readings.
#[test]
fn time_to_useful_result_is_rated_on_a_seconds_scale() {
    let m = metric("time_to_useful_result");
    assert_eq!(text(&m, "unit"), "seconds");
    assert_eq!(rating(&m, 3.0 * 60.0), 5, "3 minutes to a usable result is excellent");
    assert!(rating(&m, 10.0 * 60.0) >= 2, "10 minutes still scores");
    assert_eq!(rating(&m, 2.0 * 3600.0), 0, "2 hours scores nothing");
}

/// #153: churn_rate is counted from git, but its registry text described the
/// retired indexing feed (`process_file task_executions`).
#[test]
fn churn_rate_describes_the_git_source_it_is_computed_from() {
    let m = metric("churn_rate");
    assert_eq!(text(&m, "unit"), "files/day");
    for field in ["formula", "description", "how_to_read"] {
        let t = text(&m, field);
        assert!(!t.contains("task_executions") && !t.contains("process_file"), "{field}: {t}");
        assert!(!t.contains("rescan"), "{field} still discounts a rescan bug git cannot have: {t}");
    }
    assert!(text(&m, "formula").contains("git"), "the formula names its source");
}

/// #177: the fresh tokens are the ones that track spend, and they have a metric.
/// 2026-10-26 (user): cache reads are counted on their own, never as tokens —
/// summed in, they were ~all of tokens_per_day and inflated any cost read off it.
#[test]
fn cache_reads_are_counted_apart_from_tokens() {
    let fresh = metric("tokens_fresh_per_day");
    assert_eq!(text(&fresh, "unit"), "tokens");
    let reads = metric("cache_read_per_day");
    assert_eq!(text(&reads, "unit"), "tokens");
    assert_eq!(text(&reads, "task_name"), text(&metric("tokens_per_day"), "task_name"));

    let formula = text(&metric("tokens_per_day"), "formula");
    assert!(formula.contains("tokens_fresh + cache_write + tokens_out"), "{formula}");
    assert!(!formula.contains("tokens_in"), "tokens_in carries the cache reads: {formula}");
}

/// #157: the catalog documents exactly the registered metrics — it had drifted to
/// 18 documented-but-unregistered and 13 registered-but-undocumented.
#[test]
fn the_catalog_documents_exactly_the_registered_metrics() {
    let catalog =
        std::fs::read_to_string(repo_root().join("docs/features/metrics/catalog.md")).unwrap();
    let documented: BTreeSet<String> = catalog
        .lines()
        .filter(|l| l.starts_with("### "))
        .flat_map(|l| l.split('`').skip(1).step_by(2).map(str::to_string).collect::<Vec<_>>())
        .collect();
    let registered: BTreeSet<String> =
        registry().iter().map(|m| m["key"].as_str().unwrap().to_string()).collect();
    let missing: Vec<_> = registered.difference(&documented).collect();
    let extra: Vec<_> = documented.difference(&registered).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "undocumented: {missing:?}; unregistered: {extra:?}"
    );
}

/// #156 (review G2; r2 H2: no summed "largest" — it is a prop of `dependency_cycles`):
/// the architecture shape metrics are catalogued with the keys
/// L3's gating import names, counted lower-better per repository, rated, and with
/// a `how_to_read` that names the action — the narrative reads it as the next
/// step. They are appended after `symbol_size_p95`; no existing row moves.
#[test]
fn the_architecture_shape_metrics_are_catalogued() {
    // (key, a word the next step must use)
    let shape = [
        ("dependency_cycles", "cut"),
        ("layer_up_edges", "interface"),
        ("zone_of_pain_modules", "abstraction"),
        ("hidden_coupling_pairs", "explicit"),
        ("complexity_outlier_modules", "split"),
    ];
    for (key, action) in shape {
        let m = metric(key);
        assert_eq!(
            (text(&m, "family"), text(&m, "task_name"), text(&m, "type"), text(&m, "direction")),
            ("architecture".into(), "architecture".into(), "count".into(), "lower_better".into()),
            "{key}"
        );
        assert!(!text(&m, "unit").is_empty(), "{key} has a unit");
        assert!(m["rating_scale"].as_array().is_some_and(|s| s.len() == 5), "{key} is rated");
        assert!(
            text(&m, "how_to_read").to_lowercase().contains(action),
            "{key}'s next step says to {action}"
        );
    }
    let keys: Vec<String> = registry().iter().map(|m| text(m, "key")).collect();
    let after = keys.iter().position(|k| k == "symbol_size_p95").expect("symbol_size_p95");
    assert_eq!(
        keys[after + 1..].to_vec(),
        shape.iter().map(|(k, _)| k.to_string()).collect::<Vec<_>>(),
        "appended after symbol_size_p95, in this order"
    );
}

/// M-9 (sensei-core#90): every seeded metric carries its chart kind and
/// intended level of detail in the catalogue record — the assignment
/// follows the documented rule (score-typed read as a gauge, everything
/// else as a series; rated metrics appear at both levels, unrated at
/// summary only), so a silent edit to the seed cannot drift unnoticed.
#[test]
fn every_seeded_metric_carries_a_chart_and_detail_level_by_rule() {
    for m in registry() {
        let key = text(&m, "key");
        let chart = text(&m, "chart");
        let detail = text(&m, "detail_level");
        assert!(
            ["series", "gauge", "breakdown"].contains(&chart.as_str()),
            "{key}: chart {chart:?} is not a catalogue chart kind"
        );
        assert!(
            ["summary", "both", "detail"].contains(&detail.as_str()),
            "{key}: detail_level {detail:?} is not a catalogue level"
        );
        let expect_chart = if text(&m, "type") == "score" { "gauge" } else { "series" };
        assert_eq!(chart, expect_chart, "{key}: chart follows the assignment rule");
        let expect_detail = if m["rating_scale"].is_array() { "both" } else { "summary" };
        assert_eq!(detail, expect_detail, "{key}: detail_level follows the assignment rule");
    }
}

/// D-6 (sensei-core#101): the two defect shapes that already bit the
/// registry — a caption describing a retired feed (#153) and a rating
/// scale written in the wrong unit (#154) — generalised into one
/// validation over every seeded row, so the NEXT defected caption or
/// mismatched scale fails here instead of being silently repeated by
/// the presentation. Rules are exactly the shapes measured true of the
/// seed on 2026-12-31; the synthetic-row tests prove each rule fires.
const RETIRED_FEED_TOKENS: &[&str] = &["task_executions", "process_file"];

fn registry_defects(rows: &[serde_json::Value]) -> Vec<String> {
    let mut defects = Vec::new();
    for m in rows {
        let key = text(m, "key");
        for field in ["formula", "description", "how_to_read"] {
            let t = text(m, field).to_lowercase();
            for token in RETIRED_FEED_TOKENS {
                if t.contains(token) {
                    defects.push(format!("{key}: {field} advertises retired feed `{token}`"));
                }
            }
        }
        let Some(scale) = m["rating_scale"].as_array() else { continue };
        let scale: Vec<f64> = scale.iter().filter_map(|t| t.as_f64()).collect();
        if scale.len() != 5 {
            defects.push(format!("{key}: rating_scale has {} bands, expected 5", scale.len()));
            continue;
        }
        let direction = text(m, "direction");
        let decreasing = scale.windows(2).all(|w| w[0] > w[1]);
        let increasing = scale.windows(2).all(|w| w[0] < w[1]);
        match direction.as_str() {
            "lower_better" if !decreasing => {
                defects.push(format!(
                    "{key}: lower_better scale is not strictly decreasing: {scale:?}"
                ));
            }
            "higher_better" if !increasing => {
                defects.push(format!(
                    "{key}: higher_better scale is not strictly increasing: {scale:?}"
                ));
            }
            _ => {}
        }
        let unit = text(m, "unit");
        let max = scale.iter().copied().fold(f64::MIN, f64::max);
        // The #154 shape: minute-magnitude numbers (max 60) on a
        // seconds-valued metric rated 87% of readings zero. A seconds
        // scale that never reaches five minutes is minutes in disguise.
        if unit.contains("second") && max < 300.0 {
            defects.push(format!(
                "{key}: seconds scale tops out at {max}, below five minutes — written in minutes?"
            ));
        }
        if unit == "%" && max > 100.0 {
            defects.push(format!("{key}: percent scale exceeds 100 (max {max})"));
        }
    }
    defects
}

#[test]
fn seeded_registry_has_no_defected_captions_or_scales() {
    let defects = registry_defects(&registry());
    assert!(defects.is_empty(), "defected registry rows: {defects:?}");
}

#[test]
fn a_caption_naming_a_retired_feed_is_flagged() {
    let mut rows = registry();
    let churn = rows.iter_mut().find(|m| m["key"] == "churn_rate").expect("churn_rate");
    churn["formula"] = serde_json::json!("count process_file task_executions per day");
    let defects = registry_defects(&rows);
    assert!(
        defects.iter().any(|d| d.contains("churn_rate") && d.contains("retired feed")),
        "the defect must be named, got: {defects:?}"
    );
}

#[test]
fn a_seconds_scale_written_in_minutes_is_flagged() {
    let mut rows = registry();
    let m = rows
        .iter_mut()
        .find(|r| r["key"] == "time_to_useful_result")
        .expect("time_to_useful_result");
    // The #154 shape: the same thresholds divided by 60 (minutes numbers
    // on a seconds-valued metric) — everything past a minute scored 0.
    m["rating_scale"] = serde_json::json!([60, 30, 15, 8, 4]);
    let defects = registry_defects(&rows);
    assert!(
        defects.iter().any(|d| d.contains("time_to_useful_result") && d.contains("seconds scale")),
        "the unit mismatch must be named, got: {defects:?}"
    );
}

#[test]
fn a_scale_fighting_its_direction_is_flagged() {
    let mut rows = registry();
    let m = rows.iter_mut().find(|r| r["key"] == "churn_rate").expect("churn_rate");
    m["rating_scale"] = serde_json::json!([4, 8, 15, 25, 40]);
    let defects = registry_defects(&rows);
    assert!(
        defects.iter().any(|d| d.contains("churn_rate") && d.contains("decreasing")),
        "the inverted scale must be named, got: {defects:?}"
    );
}
