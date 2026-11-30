set search_path to staging, dojo, extensions;

-- Plant the plan-modules seed into dojo.plan_modules. Inserts missing
-- pairs only (ON CONFLICT DO NOTHING): the seed is the deploy-time
-- catalogue, and a pair dropped from a later seed must not silently
-- ungrant a plan — that ships as an explicit migration. The source is
-- deduped on (plan, module): staging may hold the seed twice (a re-run
-- without a truncate, the test's own load on top of a seeded table),
-- and one ON CONFLICT row must not hit the same target twice.
create or replace procedure staging.import_plan_modules()
language plpgsql
set search_path = staging, dojo, extensions
as $$
begin
  insert into dojo.plan_modules (plan, module)
  select distinct on (plan, module) plan, module
    from staging.plan_modules order by plan, module
  on conflict (plan, module) do nothing;
end;
$$;

comment on procedure staging.import_plan_modules() is
'Seed merge for dojo.plan_modules (#549). Idempotent; plants missing pairs only, never deletes.';
