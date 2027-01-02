//! Per-metric target readers (TG4, #114): one reader per metric key
//! behind a small registry, mirroring `tracker::adapters()`. A reader
//! only MEASURES — verdicts stay in `target_eval`, persistence in the
//! store. Honesty is structural: no lcov ⇒ `value: None`
//! (`no_reading` downstream); an incomplete index ⇒ graph readings
//! carry `index_complete: false` (`index_incomplete`), never a
//! partial count dressed as a reading.

use sensei_store::pg_store::PgStore;

use crate::target_eval::Reading;
use crate::tasks::handlers::metrics::coverage::parse_lcov_by_file;

/// What a finding points at (TG4): the fix list names files, rules,
/// functions or edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindingKind {
    FileRef,
    FunctionRef,
    EdgeRef,
    RuleRef,
}

/// One finding of a reading (identity is stable across base/head for
/// the same violation — delta readers diff on it).
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub identity: String,
    pub kind: FindingKind,
    pub location: String,
    pub detail: String,
}

/// A reader's output: the value (when measured), the share of the
/// guarded surface the reading covers, whether the index beneath it
/// is complete, and the findings behind a miss.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricReading {
    pub value: Option<f64>,
    pub coverage: f64,
    pub index_complete: bool,
    pub findings: Vec<Finding>,
}

impl From<MetricReading> for Reading {
    fn from(r: MetricReading) -> Reading {
        Reading { value: r.value, coverage: r.coverage, index_complete: r.index_complete }
    }
}

/// Everything a reader may need: the store (graph readers), the
/// repository, the target's path guard, and — for coverage — the
/// tracked files under the guard plus the lcov report text when the
/// checkout produced one.
pub struct ReadCtx<'a> {
    pub pg: &'a PgStore,
    pub repository_id: uuid::Uuid,
    pub paths: Option<Vec<String>>,
    pub tracked_files: Vec<String>,
    pub lcov_report: Option<String>,
}

/// One metric's measurer.
#[async_trait::async_trait]
pub trait TargetReader: Send + Sync {
    fn metric_key(&self) -> &'static str;
    async fn read(&self, ctx: &ReadCtx<'_>) -> Result<MetricReading, String>;
}

/// Does `path` fall under any guard pattern? Patterns are `dir/**`
/// prefixes or exact paths (the target catalogue's shape).
fn under_guard(path: &str, guards: Option<&[String]>) -> bool {
    let Some(guards) = guards else { return true };
    guards.iter().any(|g| {
        if let Some(prefix) = g.strip_suffix("/**") {
            path == prefix || path.starts_with(&format!("{prefix}/"))
        } else if let Some(prefix) = g.strip_suffix("**") {
            path.starts_with(prefix)
        } else {
            path == g
        }
    })
}

/// The coverage reading over a report + tracked set + guard (pure).
/// `value` is ΣLH/ΣLF over matched records; `coverage` is matched
/// tracked files with a record ÷ tracked files under the guard;
/// findings are the worst-covered matched files (top 10).
pub fn coverage_reading(
    report: Option<&str>,
    tracked_files: &[String],
    paths: Option<&[String]>,
) -> MetricReading {
    let Some(report) = report else {
        return MetricReading {
            value: None,
            coverage: 0.0,
            index_complete: true,
            findings: vec![],
        };
    };
    let records = parse_lcov_by_file(report);
    let guarded_tracked: Vec<&String> =
        tracked_files.iter().filter(|f| under_guard(f, paths)).collect();
    let matched: Vec<&(String, i64, i64)> =
        records.iter().filter(|(p, _, _)| under_guard(p, paths)).collect();
    let (mut hit, mut found) = (0i64, 0i64);
    for (_, h, f) in &matched {
        hit += h;
        found += f;
    }
    let with_record =
        guarded_tracked.iter().filter(|f| matched.iter().any(|(p, _, _)| p == f.as_str())).count();
    let coverage = if guarded_tracked.is_empty() {
        0.0
    } else {
        with_record as f64 / guarded_tracked.len() as f64
    };
    let mut worst: Vec<&(String, i64, i64)> = matched.clone();
    worst.sort_by_key(|(_, h, f)| *h - *f);
    worst.truncate(10);
    let findings = worst
        .into_iter()
        .map(|(p, h, f)| Finding {
            identity: p.clone(),
            kind: FindingKind::FileRef,
            location: p.clone(),
            detail: format!("{h}/{f} lines covered"),
        })
        .collect();
    MetricReading {
        value: if found > 0 { Some(hit as f64 / found as f64) } else { None },
        coverage,
        index_complete: true,
        findings,
    }
}

/// Coverage from the checkout's lcov report (TG4).
pub struct CoverageReader;

#[async_trait::async_trait]
impl TargetReader for CoverageReader {
    fn metric_key(&self) -> &'static str {
        "coverage"
    }
    async fn read(&self, ctx: &ReadCtx<'_>) -> Result<MetricReading, String> {
        Ok(coverage_reading(ctx.lcov_report.as_deref(), &ctx.tracked_files, ctx.paths.as_deref()))
    }
}

/// The architecture/graph family (TG4 addendum): values come from the
/// stored metric facts; completeness gates the whole reading.
pub struct GraphReader {
    pub key: &'static str,
}

/// Findings from a graph metric's props, per the stored contract:
/// cycles are the sorted member sets, up-edges the `"s→t"` strings,
/// zone-of-pain the module names; the value-only metrics have none.
fn graph_findings(key: &str, props: &serde_json::Value) -> Vec<Finding> {
    let list = |ptr: &str| -> Vec<Finding> {
        props
            .pointer(ptr)
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let identity = match item {
                            serde_json::Value::String(s) => s.clone(),
                            serde_json::Value::Array(parts) => parts
                                .iter()
                                .filter_map(|p| p.as_str())
                                .collect::<Vec<_>>()
                                .join("+"),
                            _ => return None,
                        };
                        Some(Finding {
                            identity: identity.clone(),
                            kind: if key == "layer_up_edges" {
                                FindingKind::EdgeRef
                            } else {
                                FindingKind::FunctionRef
                            },
                            location: identity.clone(),
                            detail: format!("{key} finding"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    match key {
        "dependency_cycles" => list("/cycles"),
        "layer_up_edges" => list("/up_edges"),
        "zone_of_pain_modules" => list("/modules"),
        _ => vec![],
    }
}

/// The graph reading over a stored value + completeness (pure).
pub fn graph_reading(
    key: &str,
    stored: Option<(f64, serde_json::Value)>,
    subtree_complete: bool,
) -> MetricReading {
    if !subtree_complete {
        return MetricReading {
            value: None,
            coverage: 0.0,
            index_complete: false,
            findings: vec![],
        };
    }
    match stored {
        Some((value, props)) => MetricReading {
            value: Some(value),
            coverage: 1.0,
            index_complete: true,
            findings: graph_findings(key, &props),
        },
        None => {
            MetricReading { value: None, coverage: 1.0, index_complete: true, findings: vec![] }
        }
    }
}

#[async_trait::async_trait]
impl TargetReader for GraphReader {
    fn metric_key(&self) -> &'static str {
        self.key
    }
    async fn read(&self, ctx: &ReadCtx<'_>) -> Result<MetricReading, String> {
        let complete = ctx.pg.repository_subtree_complete(&ctx.repository_id).await?;
        let stored = ctx.pg.latest_repository_metric(&ctx.repository_id, self.key).await?;
        Ok(graph_reading(self.key, stored, complete))
    }
}

/// The reader registry (TG4): coverage + the architecture family.
/// Metrics without a reader are unevaluable until one lands — the
/// evaluator reports them `not_measured / no_reading` through the
/// same path as a missing report, never a fabricated pass.
pub fn readers() -> Vec<Box<dyn TargetReader>> {
    vec![
        Box::new(CoverageReader),
        Box::new(GraphReader { key: "dependency_cycles" }),
        Box::new(GraphReader { key: "layer_up_edges" }),
        Box::new(GraphReader { key: "zone_of_pain_modules" }),
        Box::new(GraphReader { key: "hidden_coupling_pairs" }),
        Box::new(GraphReader { key: "complexity_outlier_modules" }),
    ]
}

pub fn reader_for(key: &str) -> Option<Box<dyn TargetReader>> {
    readers().into_iter().find(|r| r.metric_key() == key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_reads_only_the_guarded_paths() {
        // TG4: records outside the guard contribute neither value nor
        // coverage; the guarded file's own LH/LF is the reading.
        let report = "SF:auth/login.ts\nLH:4\nLF:10\nend_of_record\nSF:web/app.ts\nLH:9\nLF:10\nend_of_record\n";
        let tracked = vec!["auth/login.ts".to_string(), "web/app.ts".to_string()];
        let guards = vec!["auth/**".to_string()];
        let r = coverage_reading(Some(report), &tracked, Some(&guards));
        assert_eq!(r.value, Some(0.4));
        assert_eq!(r.coverage, 1.0, "the one guarded tracked file has a record");
        assert_eq!(r.findings.len(), 1);
        assert_eq!(r.findings[0].location, "auth/login.ts");
    }

    #[test]
    fn coverage_with_no_lcov_is_no_reading() {
        let r = coverage_reading(None, &["auth/login.ts".to_string()], None);
        assert_eq!(r.value, None);
        assert_eq!(r.coverage, 0.0);
        assert!(r.findings.is_empty());
        // …and the verdict reads that exactly as not_measured/no_reading.
        let v = crate::target_eval::verdict(
            crate::target_eval::TargetMode::Block,
            true,
            false,
            Some(r.into()),
            0.5,
            0.8,
            None,
            true,
        );
        assert_eq!(v, Some(crate::target_eval::Verdict::NotMeasured { reason: "no_reading" }));
    }

    #[test]
    fn an_incomplete_index_is_never_a_graph_reading() {
        // TG4 graph readers: incomplete index ⇒ no value, coverage 0,
        // index_complete false (verdict: index_incomplete) — even when
        // a stale stored value exists.
        let r = graph_reading("dependency_cycles", Some((3.0, serde_json::json!({}))), false);
        assert_eq!(r.value, None);
        assert!(!r.index_complete);
        let v = crate::target_eval::verdict(
            crate::target_eval::TargetMode::Block,
            true,
            false,
            Some(r.clone().into()),
            1.0,
            0.0,
            None,
            false,
        );
        assert_eq!(
            v,
            Some(crate::target_eval::Verdict::NotMeasured { reason: "index_incomplete" })
        );
        // Complete + all-zero stored value is a real (clean) reading.
        let clean = graph_reading(
            "dependency_cycles",
            Some((0.0, serde_json::json!({"cycles": []}))),
            true,
        );
        assert_eq!(clean.value, Some(0.0));
        assert!(clean.index_complete);
    }
}
