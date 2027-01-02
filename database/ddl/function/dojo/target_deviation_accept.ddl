set search_path to dojo, extensions;

-- Accept one blocking miss (TG6, #116): lead+ of the result's tenant
-- (a maintainer is refused, D61) who can read the repository. Only a
-- block-mode missed result can be accepted — a warn miss needs no
-- acceptance (D72) and a met result has nothing to accept. The
-- follow-up draft is built here from the result's fix items.
create or replace function dojo.target_deviation_accept(p_result_id uuid, p_note text)
    returns dojo.target_acceptances
    language plpgsql
    volatile
    security definer
    set search_path = dojo, pg_temp
as $$
#variable_conflict use_column
declare
    r       dojo.target_results%rowtype;
    v_title text;
    v_body  text;
    v_acc   dojo.target_acceptances%rowtype;
begin
    select * into r from dojo.target_results tr where tr.id = p_result_id;
    if not found then
        raise exception 'result % not found', p_result_id using errcode = 'no_data_found';
    end if;
    if not dojo.tenant_role_at_least(r.tenant_id, 'lead')
       or not dojo.can_read_repository(r.repository_id, r.tenant_id) then
        raise exception 'accepting a miss takes a lead of the dōjō with repository access'
            using errcode = 'insufficient_privilege';
    end if;
    if r.mode <> 'block' or r.verdict <> 'missed' then
        raise exception 'only a blocking miss can be accepted (mode %, verdict %)', r.mode, r.verdict
            using errcode = 'invalid_parameter_value';
    end if;
    if p_note is null or length(btrim(p_note)) = 0 then
        raise exception 'an acceptance note is required' using errcode = 'invalid_parameter_value';
    end if;

    v_title := case when r.fix_title is null then 'Address missed target ' || r.target_id::text else r.fix_title end;
    v_body := 'Accepted deviation on ' || r.subject_kind
              || (case when r.subject_key is null then '' else ' ' || r.subject_key end)
              || ' (head ' || r.head_sha || ').' || chr(10) || chr(10)
              || 'Note: ' || btrim(p_note) || chr(10);
    if jsonb_array_length(r.fix_items) > 0 then
        v_body := v_body || chr(10) || 'Fix items:' || chr(10) || (
            select string_agg(
                       '- ' || coalesce(item ->> 'location', item ->> 'identity', '?')
                       || case when item ->> 'detail' is not null
                               then ' — ' || (item ->> 'detail') else '' end,
                       chr(10) order by ordinality)
              from jsonb_array_elements(r.fix_items) with ordinality as e(item, ordinality));
    end if;

    insert into dojo.target_acceptances as a (
        result_id, tenant_id, accepted_by, note, follow_up_title, follow_up_body)
    values (r.id, r.tenant_id, dojo.current_principal_id(), btrim(p_note), v_title, v_body)
    returning a.* into v_acc;
    return v_acc;
end;
$$;

revoke all on function dojo.target_deviation_accept(uuid, text) from public;
grant execute on function dojo.target_deviation_accept(uuid, text) to authenticated;

comment on function dojo.target_deviation_accept(uuid, text) is
'Accept a blocking miss as lead+ with a required note; drafts the follow-up ticket from the result fix items. Warn/met results and empty notes are invalid_parameter_value; a second acceptance is unique_violation.';
