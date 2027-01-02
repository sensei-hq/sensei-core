//! `get_targets` projection (TG5, #115): the replica rows as the
//! assistant surface lists them — rung-named, deterministically
//! ordered, cursor-paged. Pure over stored rows; the daemon route
//! and MCP tool are sensei-side wiring over this.

use sensei_store::pg_store::targets::StoredResolution;

/// One target as `get_targets` presents it: every row names its rung
/// (`level` + `source_label`) — never a bare metric/value pair.
#[derive(Debug, Clone, PartialEq)]
pub struct TargetView {
    pub metric_key: String,
    pub level: String,
    pub source_label: Option<String>,
    pub paths: Option<Vec<String>>,
    pub threshold: f64,
    pub comparator: String,
    pub mode: String,
    pub ratchet: bool,
    pub delta_scoped: bool,
    pub entitled: bool,
    pub reason_code: Option<String>,
    pub set_at: Option<chrono::DateTime<chrono::Utc>>,
    pub note: Option<String>,
}

/// Rung specificity for ordering (dojo widest … task narrowest).
fn rung_rank(level: &str) -> u8 {
    match level {
        "dojo" => 0,
        "workspace" => 1,
        "repository" => 2,
        "sprint" => 3,
        "task_type" => 4,
        _ => 5,
    }
}

/// Order replica rows for display: metric, then rung widest-first,
/// then paths — a total order, so cursor paging is stable.
pub fn order_targets(rows: &[StoredResolution]) -> Vec<TargetView> {
    let mut views: Vec<TargetView> = rows
        .iter()
        .map(|r| TargetView {
            metric_key: r.metric_key.clone(),
            level: r.level.clone(),
            source_label: r.source_label.clone(),
            paths: r.paths.clone(),
            threshold: r.threshold,
            comparator: r.comparator.clone(),
            mode: r.mode.clone(),
            ratchet: r.ratchet,
            delta_scoped: r.delta_scoped,
            entitled: r.entitled,
            reason_code: r.reason_code.clone(),
            set_at: r.set_at,
            note: r.note.clone(),
        })
        .collect();
    views.sort_by(|a, b| {
        a.metric_key
            .cmp(&b.metric_key)
            .then(rung_rank(&a.level).cmp(&rung_rank(&b.level)))
            .then(a.paths.cmp(&b.paths))
            .then(a.level.cmp(&b.level))
    });
    views
}

/// One cursor page: at most `limit` views from `cursor` (an offset
/// into the ordered list), plus the next cursor when more remain.
pub fn page_targets(
    views: &[TargetView],
    cursor: Option<usize>,
    limit: usize,
) -> (Vec<TargetView>, Option<usize>) {
    let start = cursor.unwrap_or(0).min(views.len());
    let end = (start + limit.max(1)).min(views.len());
    let next = if end < views.len() { Some(end) } else { None };
    (views[start..end].to_vec(), next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(metric: &str, level: &str, paths: Option<Vec<String>>) -> StoredResolution {
        StoredResolution {
            target_id: uuid::Uuid::new_v4(),
            level: level.into(),
            metric_key: metric.into(),
            paths,
            threshold: 0.8,
            comparator: ">=".into(),
            mode: "block".into(),
            ratchet: false,
            delta_scoped: false,
            min_coverage: Some(0.5),
            unit: None,
            source_label: Some(format!("{level} source")),
            set_at: None,
            note: None,
            entitled: true,
            reason_code: None,
            fetched_at: chrono::DateTime::from_timestamp(0, 0).unwrap(),
        }
    }

    #[test]
    fn each_target_names_its_rung_in_order() {
        // TG5: every view carries its rung label; ordering is total
        // (metric, rung widest-first, paths) regardless of input order.
        let rows = vec![
            row("coverage", "task", None),
            row("coverage", "dojo", None),
            row("coverage", "workspace", Some(vec!["auth/**".into()])),
            row("coverage", "workspace", None),
        ];
        let views = order_targets(&rows);
        assert_eq!(
            views.iter().map(|v| v.level.as_str()).collect::<Vec<_>>(),
            ["dojo", "workspace", "workspace", "task"]
        );
        assert_eq!(views[1].paths, None, "null paths sort before guarded paths");
        assert_eq!(views[2].paths.as_deref(), Some(["auth/**".to_string()].as_slice()));
        assert!(views.iter().all(|v| v.source_label.is_some()), "every target names its source");
    }

    #[test]
    fn paging_walks_the_ordered_list_without_gaps() {
        let rows: Vec<_> = (0..5).map(|_| row("coverage", "workspace", None)).collect();
        // identical sort keys: stable enough via input order for the page walk
        let views = order_targets(&rows);
        let (p1, c1) = page_targets(&views, None, 2);
        let (p2, c2) = page_targets(&views, c1, 2);
        let (p3, c3) = page_targets(&views, c2, 2);
        assert_eq!((p1.len(), p2.len(), p3.len()), (2, 2, 1));
        assert_eq!(c3, None);
    }
}
