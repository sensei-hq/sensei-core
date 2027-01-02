set search_path to dojo, extensions;

-- The acceptance queue (TG6, #116): the latest result per
-- (target, repository, subject) that is a standing block miss with
-- no acceptance. A later met for the same subject clears it (the
-- latest-row rule). Below lead the queue is REFUSED, not empty —
-- the Home says the queue is not theirs.
create or replace function dojo.targets_needing_acceptance(p_tenant_id uuid)
    returns table (
        result_id uuid, repository_id uuid, target_id uuid, metric_key text,
        subject_kind text, subject_key text, head_sha text,
        reading numeric, threshold numeric, effective_threshold numeric,
        fix_title text, fix_detail text, evaluated_at timestamptz
    )
    language plpgsql
    stable
    security definer
    set search_path = dojo, pg_temp
as $$
#variable_conflict use_column
begin
    if not dojo.tenant_role_at_least(p_tenant_id, 'lead') then
        raise exception 'the acceptance queue takes a lead of the dōjō'
            using errcode = 'insufficient_privilege';
    end if;
    return query
    with latest as (
        select distinct on (r.target_id, r.repository_id, r.subject_kind, r.subject_key)
               r.*
          from dojo.target_results r
         where r.tenant_id = p_tenant_id
           and dojo.can_read_repository(r.repository_id, r.tenant_id)
         order by r.target_id, r.repository_id, r.subject_kind, r.subject_key,
                  r.evaluated_at desc, r.pushed_at desc
    )
    select l.id, l.repository_id, l.target_id, m.key, l.subject_kind, l.subject_key,
           l.head_sha, l.reading, l.threshold, l.effective_threshold,
           l.fix_title, l.fix_detail, l.evaluated_at
      from latest l
      join sensei.metrics m on m.id = (select t.metric_id from dojo.targets t where t.id = l.target_id)
     where l.mode = 'block' and l.verdict = 'missed'
       and not exists (select 1 from dojo.target_acceptances a where a.result_id = l.id)
     order by l.evaluated_at;
end;
$$;

revoke all on function dojo.targets_needing_acceptance(uuid) from public;
grant execute on function dojo.targets_needing_acceptance(uuid) to authenticated;

comment on function dojo.targets_needing_acceptance(uuid) is
'Standing block misses awaiting acceptance (TG6): latest result per subject, block+missed, unaccepted. Below lead: insufficient_privilege, never an empty list.';
