set search_path to sensei, extensions;

-- The chart a metric is drawn with (M-9, sensei-core#90): the per-metric
-- design record tying a catalogue metric to its visualisation, so the
-- presentation layer reads ONE home (sensei.metrics.chart) instead of a
-- hand-kept copy in the design brief. Assignment rule (pilot default,
-- pinned by crates/store/tests/metric_registry.rs): score-typed metrics
-- read as a gauge against their rating scale; everything else is a time
-- series. 'breakdown' is reserved for composition metrics whose primary
-- reading is share-of-total; no seeded metric claims it yet.
create type metric_chart
    as enum (
        'series'     -- value over time (the default reading of a daily metric)
      , 'gauge'      -- one headline value against its rating scale / target
      , 'breakdown'  -- share of total across a dimension (reserved; unassigned in the seed)
    );

comment on type metric_chart is
'The primary visualisation for a metric (M-9): series = over time, gauge = headline value vs scale, breakdown = share of total. Seeded per the documented assignment rule; the registry test pins it.';
