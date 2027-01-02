set search_path to sensei, extensions;
create table if not exists metrics (
  id                uuid             primary key default gen_random_uuid()
, key               text             not null unique
, name              text             not null
, description       text             not null
, family            metric_family    not null
, type              metric_type      not null
, unit              text
, direction         metric_direction not null
, purpose           text             not null
, how_to_read       text             not null
, formula           text             not null
, task_name         text             not null
, cadence           metric_cadence   not null default 'day'
, capture_source    metric_capture   not null default 'snapshot'
, weight            numeric          not null default 1
, target            numeric
, rating_scale      jsonb            -- 5 thresholds (improvement order) → a 0-5 rating; null = not rated (neutral/uncomputed). See docs/spec/2026-08-20-metric-rating-scales-health.md
, derives_from      text[]
, chart             metric_chart        not null default 'series'   -- M-9 primary visualisation (see metric_chart); seeded per the assignment rule
, detail_level      metric_detail_level not null default 'summary'  -- M-9 master-detail placement (see metric_detail_level); seeded per the assignment rule
, effective_from    date             not null default current_date
, effective_until   date
, retire_reason     text
, modified_at       timestamptz      not null default now()
);

create index if not exists metrics_task_idx
    on metrics (task_name);

comment on table metrics is
'Metric registry — the data-driven catalog of what to compute, how to describe it,
and which scheduled task produces it. Seeded from features/metrics/catalog.md via the
staging + import procedure pattern (only rows whose task_name handler exists).

A metric is ACTIVE on a day when day is in [effective_from, coalesce(effective_until,
''infinity'')). Retirement = a past effective_until; retire_reason records why. A
genuinely new computation still needs a compiled TaskKind + handler (task_name maps to
a variant — no string dispatch), so a blocked metric is not seeded until its handler
ships. Values live in sensei.workspace_metrics; all roll-ups and the health score are
views over that one store.';

comment on column metrics.key
     is 'Stable slug used by code and views (e.g. ''ftr'', ''rework_ratio''). Unique.';
comment on column metrics.name
     is 'Human-readable display name.';
comment on column metrics.description
     is 'Short description of the metric.';
comment on column metrics.family
     is 'Metric family — the UI groups/colours from this, never a hardcoded name.';
comment on column metrics.type
     is 'Value type — drives how roll-ups aggregate (ratio/pct re-derive, count/currency sum, value/score take period end).';
comment on column metrics.unit
     is 'Display unit (''%'', ''tokens'', ''$''); null for pure ratios.';
comment on column metrics.direction
     is 'Which way is better — used to normalize the value in the health score.';
comment on column metrics.purpose
     is 'What the metric tells you.';
comment on column metrics.how_to_read
     is 'How to interpret it, including its companion metric and the gotcha that makes it lie if read alone.';
comment on column metrics.formula
     is 'Human-readable computation.';
comment on column metrics.task_name
     is 'Maps to the compiled TaskKind that computes this metric. Indexed (metrics_task_idx) for the scheduler''s distinct-active-task_name read.';
comment on column metrics.cadence
     is 'How the metric''s group advances against its watermark: commit (immutable, new commits only) vs day (calendar-day, reopens the trailing day). Groups are (repository, task_name, cadence) so a mixed-cadence task like churn splits (churn-rate/concentration=commit, rework_density=day).';
comment on column metrics.capture_source
     is 'Whether this metric AUTHORIZES the activity-pruner to reclaim a day''s raw sessions (invariant I20). session = session_outcomes/autonomy (authorizes); git = churn/quality; snapshot = knowledge/tool/health + rework_density (never authorize). Defaults to snapshot (fail-closed: a new metric never wrongly authorizes reclaim).';
comment on column metrics.weight
     is 'Contribution to the composite health score.';
comment on column metrics.target
     is 'Normalization bound for counts/durations in the health score; null excludes the metric from the score.';
comment on column metrics.effective_from
     is 'First day the metric is active (inclusive). Defaults to current_date.';
comment on column metrics.effective_until
     is 'Last-active boundary (exclusive). Null = active; a past date = retired.';
comment on column metrics.retire_reason
     is 'Why the metric was retired (set alongside a past effective_until).';
comment on column metrics.modified_at
     is 'Timestamp of the last modification to this row.';

-- ── Dōjō (Supabase) plane: security_invoker read path ───────────────────────────────────
-- Read by the security_invoker view `dojo.metric_catalogue` as the CALLING role, so the
-- ingest can resolve a pushed metric KEY to its id. Same pattern as rule_pack_rules above.
--
-- No RLS needed here, and that is a decision rather than an omission: the catalogue is
-- global reference data — the NAMES and definitions of the metrics sensei computes — with no
-- per-tenant or per-user rows to scope. There is nothing a policy could filter.
--
-- The `sensei` schema stays OFF PostgREST's exposed list (supabase/config.toml), so this
-- grant does not make the table addressable through the API; only the two-column dojo view
-- is. Inert on the local daemon, whose owner connection never queries as either role.
--
-- BOTH roles, and service_role is the one that matters: the Worker holds a service_role key,
-- so with `authenticated` alone the ingest still answered "permission denied for table
-- metrics" — observed live. `rule_packs` grants both for the same reason.
grant select on metrics to authenticated, service_role;
comment on column metrics.derives_from
     is 'Metric keys whose relationship to this metric is definitional or mechanical rather than informative — the suppression list for correlation analysis, so a ranking is not topped by arithmetic. See docs/database/sensei.md.';

-- Row level security (the Supabase advisor, 2026-10-27: a table in an exposed
-- schema without it is open to whatever the API grants). The metric catalogue, read by signed-in people through dojo.metric_catalogue:
-- every row, read only. Inert on the daemon, which connects as the owner.
alter table metrics enable row level security;
drop policy if exists metrics_read on metrics;
create policy metrics_read on metrics for select to authenticated using (true);

comment on column metrics.chart
     is 'M-9: the primary visualisation for this metric (series | gauge | breakdown). The one home the presentation layer reads; the design brief registry is generated from this catalogue, not maintained beside it.';
comment on column metrics.detail_level
     is 'M-9: master-detail placement (summary | both | detail). Rated metrics (non-null rating_scale) seed as both; unrated as summary. The registry test pins the rule against the seed.';
