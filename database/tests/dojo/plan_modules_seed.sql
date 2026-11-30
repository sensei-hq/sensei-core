-- `dojo.plan_modules` — the plan catalogue seed through the real path (#549).
--
-- WHAT BREAKS THIS TEST: the seed drifting (a plan gaining/losing a
-- module outside a release decision); the import proc deleting pairs.
--
-- Run from database/tests/ (psql $DATABASE_URL -f dojo/plan_modules_seed.sql,
-- or run.sh): the JSONL loads into staging, the proc merges, everything
-- rolls back.
begin;

-- The seed through the real path: the JSONL into staging, then the proc.
-- (\copy resolves from the psql cwd: run from database/tests/.)
create temp table pm_seed (line text);
\copy pm_seed from '../import/staging/plan_modules.jsonl' with (format csv, quote e'\x01', delimiter e'\x02')
insert into staging.plan_modules (plan, module)
  select line::jsonb->>'plan', line::jsonb->>'module' from pm_seed;
call staging.import_plan_modules();

do $$
declare
  n int;
  got text[];
begin
  -- Pro unlocks exactly the four v1-held modules (spec §Module map);
  -- free is the manifest base and needs no rows.
  select array_agg(module order by module) into got
    from dojo.plan_modules where plan = 'pro';
  if got is distinct from
      array['delivery-trackers', 'instruments-marketplace',
            'libraries-docs', 'metrics-impact'] then
    raise exception 'pro seed modules wrong, saw %.', got;
  end if;
  select count(*) into n from dojo.plan_modules where plan = 'free';
  if n <> 0 then
    raise exception 'free must need no rows (manifest base), saw %.', n;
  end if;

  -- A re-run over doubled staging rows is a no-op, not an error.
  insert into staging.plan_modules (plan, module)
    select plan, module from staging.plan_modules;
  call staging.import_plan_modules();
  select count(*) into n from dojo.plan_modules;
  if n <> 4 then
    raise exception 'a seed re-run should keep 4 pairs, saw %.', n;
  end if;
end $$;

rollback;
