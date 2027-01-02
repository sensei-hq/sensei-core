set search_path to sensei, extensions;

-- Where a metric appears in the master-detail model (M-9, sensei-core#90):
-- 'summary' = the master list only (sparkline/trend), 'detail' = the
-- drill-down only, 'both' = master and detail. Assignment rule (pilot
-- default, pinned by the registry test): a metric with a rating_scale
-- appears at both levels (rated metrics earn the drill); unrated metrics
-- are summary-only until a drill design exists for them. 'detail' is
-- reserved; no seeded metric claims it yet.
create type metric_detail_level
    as enum (
        'summary'  -- master list only
      , 'both'     -- master list and drill-down
      , 'detail'   -- drill-down only (reserved; unassigned in the seed)
    );

comment on type metric_detail_level is
'Master-detail placement for a metric (M-9): summary (master only), both (master + drill), detail (drill only, reserved). Seeded per the documented assignment rule; the registry test pins it.';
