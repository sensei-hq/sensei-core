# Baseline — before adopting `karpathy-guidelines` (2026-12-01)

The `karpathy-guidelines` rule pack (nine rules from Karpathy's 2026-01-26 notes on agent coding) is adopted by
default at the `general` namespace on 2026-12-01. Per the mandatory rule "measure, then keep what helps", these are
the metrics it should move, as they stood in the 30 days before adoption. Re-read the same query 30 days after
adoption; keep the pack only if the numbers move the right way.

| Metric | Direction wanted | sensei workspace, 30-day mean | Days with data | All workspaces, 30-day mean |
|---|---|---|---|---|
| `incomplete_analysis_rate` (edit before read) | down | 0.273 | 11 | 0.238 |
| `incomplete_analysis_llm_rate` | down | 0.045 | 11 | 0.075 |
| `spec_deviation_rate` | down | 0.200 | 10 | 0.353 |
| `spec_depth` (0–5) | up | 3.100 | 10 | 2.765 |
| `refuted_finding_rate` | down | 0.045 | 11 | 0.025 |
| `rework_ratio` | down | 0.364 | 11 | 0.500 |
| `rework_density` | down | 0.103 | 29 | 0.040 |

**Thin data, said plainly.** Six of the seven have 10–11 days of sensei data and 14–21 rows across all workspaces;
a 30-day re-read compares small samples. Treat a change smaller than the day-to-day spread as no change.

## The query

```sql
SELECT metric,
       round(avg(value) FILTER (WHERE workspace_id = (SELECT id FROM sensei.workspaces WHERE name = 'sensei'))::numeric, 3) AS sensei_30d,
       count(DISTINCT computed_on) FILTER (WHERE workspace_id = (SELECT id FROM sensei.workspaces WHERE name = 'sensei')) AS sensei_days,
       round(avg(value)::numeric, 3) AS all_30d,
       count(*) AS all_rows
  FROM sensei.metric_facts
 WHERE metric IN ('incomplete_analysis_rate', 'incomplete_analysis_llm_rate', 'spec_depth', 'spec_deviation_rate',
                  'refuted_finding_rate', 'rework_ratio', 'rework_density')
   AND computed_on >= current_date - 30
 GROUP BY metric ORDER BY metric;
```

Re-read on or after 2026-12-31 with `computed_on >= '2026-12-01'`.
