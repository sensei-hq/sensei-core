-- `relay-runs-autonomy` split in two (relay spec S2, 2026-12-03): runs, the
-- playbook and the planner are the free host's `runs-planning`; the relay crews
-- are the paid add-on's `relay`. The import only ever plants rows, so on a
-- dōjō that already held the old row, apply/after/dojo_toggle_module_split.sql
-- carries its state to both new modules and removes it.
--
-- WHAT BREAKS THIS TEST: the hook losing a live flip (an `off` row coming back
-- `on`), leaving the old row behind, overwriting a new-module row that already
-- exists, or failing on its second run.

begin;
set local client_min_messages = warning;

delete from dojo.feature_toggles where module in ('runs-planning', 'relay', 'relay-runs-autonomy');
insert into dojo.feature_toggles (module, state, updated_by, reason)
values ('relay-runs-autonomy', 'off', 'ops', 'held for the launch');

\ir ../../apply/after/dojo_toggle_module_split.sql

do $$
declare
  r record;
begin
  if exists (select 1 from dojo.feature_toggles where module = 'relay-runs-autonomy') then
    raise exception 'the old module row is still there';
  end if;
  for r in select module, state, updated_by, reason from dojo.feature_toggles
            where module in ('runs-planning', 'relay') loop
    if r.state <> 'off' or r.updated_by is distinct from 'ops' or r.reason is distinct from 'held for the launch' then
      raise exception '% lost the live flip: %', r.module, row_to_json(r);
    end if;
  end loop;
  if (select count(*) from dojo.feature_toggles where module in ('runs-planning', 'relay')) <> 2 then
    raise exception 'both new modules must carry the old state';
  end if;
end $$;

-- A second run is a no-op, and a new-module row that already exists is never overwritten.
update dojo.feature_toggles set state = 'on', reason = 'flipped since' where module = 'relay';
insert into dojo.feature_toggles (module, state) values ('relay-runs-autonomy', 'off');

\ir ../../apply/after/dojo_toggle_module_split.sql

do $$
begin
  if (select state from dojo.feature_toggles where module = 'relay') <> 'on' then
    raise exception 'the hook overwrote an existing relay row';
  end if;
  if exists (select 1 from dojo.feature_toggles where module = 'relay-runs-autonomy') then
    raise exception 'the old module row survived a second run';
  end if;
end $$;

rollback;
