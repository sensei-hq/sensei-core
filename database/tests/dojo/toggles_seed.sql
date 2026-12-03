-- `dojo.feature_toggles` — the v1 seed through the real path (#549).
--
-- WHAT BREAKS THIS TEST: the seed drifting from crates/foundation/toggles/v1.toggles.json
-- (a module renamed, dropped, added, or flipped); the import proc touching
-- rows the seed did not plant (a live flip must survive a re-import).
--
-- Run from database/tests/ (psql $DATABASE_URL -f dojo/toggles_seed.sql,
-- or run.sh): the JSONL loads into staging, the proc merges, everything
-- rolls back.
begin;

-- The seed through the real path: the JSONL into staging, then the proc.
-- (\copy resolves from the psql cwd: run from database/tests/.)
create temp table ft_seed (line text);
\copy ft_seed from '../import/staging/feature_toggles.jsonl' with (format csv, quote e'\x01', delimiter e'\x02')
insert into staging.feature_toggles (module, state)
  select line::jsonb->>'module', line::jsonb->>'state' from ft_seed;
call staging.import_feature_toggles();

do $$
declare
  n int;
  got_on text[];
  got_off text[];
begin
  -- Seventeen modules, the v1 states: everything on except the four held
  -- for later releases (spec §Module map; mirrors crates/foundation/toggles/v1.toggles.json).
  select array_agg(module order by module) into got_on
    from dojo.feature_toggles where state = 'on';
  select array_agg(module order by module) into got_off
    from dojo.feature_toggles where state = 'off';
  if got_on is distinct from
      array['code-intelligence', 'diagrams-codemap', 'dojo-collab',
            'governance-scopes', 'health-ops', 'inference-gateway',
            'learnings-knowledge', 'observatory-home', 'relay', 'runs-planning',
            'sessions-analysis', 'setup-assistants', 'workflow-commands'] then
    raise exception 'v1 seed on-modules wrong, saw %.', got_on;
  end if;
  if got_off is distinct from
      array['delivery-trackers', 'instruments-marketplace',
            'libraries-docs', 'metrics-impact'] then
    raise exception 'v1 seed off-modules wrong, saw %.', got_off;
  end if;

  -- A live flip survives a re-import: the seed plants, it never overwrites.
  update dojo.feature_toggles set state = 'on', reason = 'early access test'
   where module = 'metrics-impact';
  insert into staging.feature_toggles (module, state)
    select module, state from staging.feature_toggles;
  call staging.import_feature_toggles();
  select count(*) into n from dojo.feature_toggles
   where module = 'metrics-impact' and state = 'on'
     and reason = 'early access test';
  if n <> 1 then
    raise exception 'a re-import must not overwrite a live flip.';
  end if;
  select count(*) into n from dojo.feature_toggles;
  if n <> 16 then
    raise exception 'a seed re-run should keep 16 rows, saw %.', n;
  end if;
end $$;

rollback;
