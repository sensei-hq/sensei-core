set search_path to staging, dojo, extensions;

-- Plant the v1 toggle seed into dojo.feature_toggles. Inserts missing
-- modules only (ON CONFLICT DO NOTHING): the seed is the deploy-time
-- default, and a live flip — an early-access grant, a release change —
-- must survive a re-import. Release changes to a default ship as an
-- explicit update, never a silent seed overwrite. The source is deduped
-- on module: staging may hold the seed twice (a re-run without a
-- truncate, the test's own load on top of a seeded table), and one ON
-- CONFLICT row must not hit the same target twice.
create or replace procedure staging.import_feature_toggles()
language plpgsql
set search_path = staging, dojo, extensions
as $$
begin
  insert into dojo.feature_toggles (module, state, reason)
  select distinct on (module) module, state, 'v1 seed'
    from staging.feature_toggles order by module, state
  on conflict (module) do nothing;
end;
$$;

comment on procedure staging.import_feature_toggles() is
'Seed merge for dojo.feature_toggles (#549). Idempotent; plants missing modules only, never overwrites a live flip.';
