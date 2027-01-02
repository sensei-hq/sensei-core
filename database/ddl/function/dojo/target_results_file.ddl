set search_path to dojo, extensions;

-- File a batch of pushed evaluation results (TG4, #114), the
-- file_metric_rows contract: EVERY row is validated before ANY is
-- written, and the whole batch is refused on the first bad row —
-- each row's repository must be the caller's with sync enabled, and
-- each target_id must belong to that repository's tenant. Upserts on
-- (target_id, repository_id, subject_kind, subject_key, head_sha);
-- principal is the session caller, never a row field.
create or replace function dojo.target_results_file(p_rows jsonb)
    returns integer
    language plpgsql
    volatile
    security definer
    set search_path = dojo, pg_temp
as $$
#variable_conflict use_column
declare
    v_principal uuid := dojo.current_principal_id();
    r           jsonb;
    v_tenant    uuid;
    n           int := 0;
begin
    if v_principal is null then
        raise exception 'not signed in' using errcode = 'insufficient_privilege';
    end if;
    if jsonb_typeof(p_rows) is distinct from 'array' then
        raise exception 'rows must be an array' using errcode = 'invalid_parameter_value';
    end if;

    -- Validate the whole batch first (the file_metric_rows contract).
    for r in select value from jsonb_array_elements(p_rows) loop
        select rep.tenant_id into v_tenant
          from dojo.all_my_repositories rep
         where rep.repository_id = (r ->> 'repository_id')::uuid
           and rep.principal_id = v_principal
           and rep.sync_enabled;
        if v_tenant is null then
            raise exception 'repository % is not sync-enabled for the caller',
                r ->> 'repository_id' using errcode = 'insufficient_privilege';
        end if;
        if not exists (select 1 from dojo.targets t
                        where t.id = (r ->> 'target_id')::uuid
                          and t.tenant_id = v_tenant) then
            raise exception 'target % does not belong to the repository tenant',
                r ->> 'target_id' using errcode = 'invalid_parameter_value';
        end if;
    end loop;

    for r in select value from jsonb_array_elements(p_rows) loop
        select rep.tenant_id into v_tenant
          from dojo.all_my_repositories rep
         where rep.repository_id = (r ->> 'repository_id')::uuid
           and rep.principal_id = v_principal;
        insert into dojo.target_results as tr (
            tenant_id, repository_id, target_id, principal_id, subject_kind, subject_key,
            head_sha, verdict, mode, reading, threshold, effective_threshold, reason_code,
            fix_items, fix_title, fix_detail, evaluated_at, pushed_at)
        values (
            v_tenant,
            (r ->> 'repository_id')::uuid,
            (r ->> 'target_id')::uuid,
            v_principal,
            r ->> 'subject_kind',
            r ->> 'subject_key',
            r ->> 'head_sha',
            (r ->> 'verdict')::sensei.target_verdict,
            (r ->> 'mode')::sensei.target_mode,
            (r ->> 'reading')::numeric,
            (r ->> 'threshold')::numeric,
            (r ->> 'effective_threshold')::numeric,
            r ->> 'reason_code',
            (case when r ? 'fix_items' then r -> 'fix_items' else '[]'::jsonb end),
            r ->> 'fix_title',
            r ->> 'fix_detail',
            (case when r ? 'evaluated_at' then (r ->> 'evaluated_at')::timestamptz else now() end),
            now())
        on conflict on constraint target_results_one_per_head do update set
            verdict             = excluded.verdict,
            mode                = excluded.mode,
            reading             = excluded.reading,
            threshold           = excluded.threshold,
            effective_threshold = excluded.effective_threshold,
            reason_code         = excluded.reason_code,
            fix_items           = excluded.fix_items,
            fix_title           = excluded.fix_title,
            fix_detail          = excluded.fix_detail,
            evaluated_at        = excluded.evaluated_at,
            pushed_at           = excluded.pushed_at;
        n := n + 1;
    end loop;
    return n;
end;
$$;

revoke all on function dojo.target_results_file(jsonb) from public;
grant execute on function dojo.target_results_file(jsonb) to authenticated;

comment on function dojo.target_results_file(jsonb) is
'File a validated batch of target results (TG4): every row''s repository must be the caller''s sync-enabled repository and every target must belong to its tenant, else the whole batch is refused. Upserts per (target, repository, subject, head).';
