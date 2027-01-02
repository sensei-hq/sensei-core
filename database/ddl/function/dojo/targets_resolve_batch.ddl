set search_path to dojo, extensions;

-- Batch resolution (TG3, sensei-core#96): one database call for many
-- contexts (the Worker subrequest cap makes per-context calls a
-- ceiling). Input: a jsonb array of
-- {repository_id, sprint_key, task_type, task_key} objects (keys
-- other than repository_id may be null/absent). Refuses >500 contexts.
create or replace function dojo.targets_resolve_batch(p_contexts jsonb)
    returns table (
        context_index int, target_id uuid, level sensei.target_level, metric_key text,
        paths text[], threshold numeric, comparator text, mode sensei.target_mode,
        ratchet boolean, delta_scoped boolean, min_coverage numeric, unit text,
        source_label text, set_at timestamptz, note text, entitled boolean, reason_code text
    )
    language plpgsql
    volatile
    security definer
    set search_path = dojo, pg_temp
as $$
#variable_conflict use_column
begin
    if jsonb_typeof(p_contexts) is distinct from 'array' then
        raise exception 'contexts must be an array' using errcode = 'invalid_parameter_value';
    end if;
    if jsonb_array_length(p_contexts) > 500 then
        raise exception 'too many contexts: % (max 500)', jsonb_array_length(p_contexts)
            using errcode = 'invalid_parameter_value';
    end if;
    return query
    select (c.idx - 1)::int, r.*
      from jsonb_array_elements(p_contexts) with ordinality as c(elem, idx)
      cross join lateral dojo.targets_resolve(
          (c.elem ->> 'repository_id')::uuid,
          c.elem ->> 'sprint_key',
          c.elem ->> 'task_type',
          c.elem ->> 'task_key') r;
end;
$$;

revoke all on function dojo.targets_resolve_batch(jsonb) from public;
grant execute on function dojo.targets_resolve_batch(jsonb) to authenticated;

comment on function dojo.targets_resolve_batch(jsonb) is
'Batch targets_resolve over a jsonb array of contexts (max 500), tagged with context_index. One call per resolve request regardless of batch size.';
