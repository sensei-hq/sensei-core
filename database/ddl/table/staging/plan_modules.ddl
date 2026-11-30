set search_path to staging, extensions;

-- Scratch buffer for the plan-modules seed: rebuilt by dbd import from
-- database/import/staging/plan_modules.jsonl, then merged by
-- staging.import_plan_modules(). No guard needed: the merge inserts
-- missing pairs only and never deletes, so re-imports are idempotent
-- and a removed-from-seed pair is an explicit migration, not a silent
-- ungrant.
drop table if exists staging.plan_modules cascade;

create table staging.plan_modules (
  plan   text not null,
  module text not null
);

alter table staging.plan_modules enable row level security;
