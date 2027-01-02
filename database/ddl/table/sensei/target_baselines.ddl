set search_path to sensei, extensions;

-- Ratchet baselines (TG4, #114): the trailing-3-sprint median a
-- ratcheted target reads against. Advances only when the median
-- beats the stored baseline (V3) — a single spike never advances it.
create table if not exists sensei.target_baselines (
  repository_id uuid    not null references sensei.repositories(id) on delete cascade
, metric_key    text    not null
, paths         text[]
, baseline      numeric not null
, sprints_seen  integer not null default 0
, advanced_at   timestamptz not null default now()
, constraint target_baselines_one_per_series unique nulls not distinct
      (repository_id, metric_key, paths)
);

comment on table sensei.target_baselines is
'Ratchet baseline per (repository, metric, paths): median of the first ≤3 sprint-close readings, advancing to the trailing 3-sprint median only when it beats the stored value.';
