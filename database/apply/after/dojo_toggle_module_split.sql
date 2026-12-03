-- `relay-runs-autonomy` is two modules now (relay spec S2, 2026-12-03): the free
-- host's `runs-planning` (runs, playbook, planner) and the paid add-on's `relay`.
--
-- WHY A HOOK. The import plants a module row and never overwrites one, so a live
-- flip survives a re-import. That same rule would leave the old row behind as an
-- orphan and seed both new modules `on`, dropping a flip an operator made. This
-- carries the old row's state, author and reason to each new module that has no
-- row yet, then removes the old one. Runs after the schema, before the import.
--
-- No-op once it has run, and where the `dojo` schema is absent (the daemon's own
-- database). Covered by database/tests/dojo/toggle_module_split.sql.
do $$
begin
    if to_regclass('dojo.feature_toggles') is null then
        return;
    end if;
    insert into dojo.feature_toggles (module, state, updated_by, reason)
    select m.module, old.state, old.updated_by, old.reason
      from dojo.feature_toggles old
     cross join (values ('runs-planning'), ('relay')) as m(module)
     where old.module = 'relay-runs-autonomy'
    on conflict (module) do nothing;
    delete from dojo.feature_toggles where module = 'relay-runs-autonomy';
end $$;
