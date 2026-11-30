set search_path to staging, extensions;

-- Scratch buffer for the release-toggle seed: rebuilt by dbd import from
-- database/import/staging/feature_toggles.jsonl, then merged by
-- staging.import_feature_toggles(). No guard needed: the merge inserts
-- missing modules only and never touches a live row, so re-imports are
-- idempotent and an operator flip is safe.
drop table if exists staging.feature_toggles cascade;

create table staging.feature_toggles (
  module text not null,
  state  text not null
);

alter table staging.feature_toggles enable row level security;
