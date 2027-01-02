set search_path to dojo, extensions;

-- Set (upsert) a target at a rung (TG2, sensei-core#96). The ONLY write
-- path to dojo.targets. Steps, in order:
--   1. tenant membership of the workspace/repository (unknown → no_data_found;
--      unknown metric/subject too — sprint/task subjects are probed against
--      the workspace's boards; task_type has no dojo-side type registry yet,
--      so only presence (the CHECK) gates it)
--   2. role rule (dojo.target_may_set) → insufficient_privilege
--   2b. D80 tighten-only: the value this row would override (wider rungs
--       resolved without this rung) may only be loosened — threshold or
--       mode — by a setter who also passes the SOURCE rung's role rule;
--       then the row is marked loosens=true. Otherwise insufficient_privilege
--       naming the overridden source rung.
--   3. eligibility: metric_gating.eligible (insights are never targets)
--       → invalid_parameter_value
--   4. entitlement (repository level): target_entitlement verdict —
--       needs_pro → insufficient_privilege; visibility_unknown →
--       object_not_in_prerequisite_state; other codes pass through raw.
--   5. upsert on the one-per-rung key; set_by = caller, set_at = now().
create or replace function dojo.target_set(
    p_tenant_id     uuid,
    p_level         sensei.target_level,
    p_workspace_id  uuid,
    p_repository_id uuid,
    p_subject_key   text,
    p_subject_label text,
    p_metric_key    text,
    p_paths         text[],
    p_threshold     numeric,
    p_mode          sensei.target_mode,
    p_ratchet       boolean,
    p_note          text
)
    returns setof dojo.targets
    language plpgsql
    volatile
    security definer
    set search_path = dojo, pg_temp
as $$
#variable_conflict use_column
declare
    v_principal   uuid := dojo.current_principal_id();
    v_metric_id   uuid;
    v_direction   sensei.metric_direction;
    v_spec        int;
    v_eff_ws      uuid;
    v_loosens     boolean := false;
    v_ov          record;
    v_looser      boolean := false;
    v_entitled    boolean;
    v_reason      text;
begin
    if v_principal is null then
        raise exception 'not signed in' using errcode = 'insufficient_privilege';
    end if;

    -- Step 1: membership + subject existence.
    if p_level = 'dojo' then
        if not dojo.is_member(p_tenant_id) then
            raise exception 'tenant % not found', p_tenant_id using errcode = 'no_data_found';
        end if;
    elsif p_level = 'repository' then
        if not exists (select 1 from dojo.repositories r
                        where r.id = p_repository_id and r.tenant_id = p_tenant_id) then
            raise exception 'repository % not found', p_repository_id using errcode = 'no_data_found';
        end if;
    else
        if not exists (select 1 from dojo.workspaces w
                        where w.id = p_workspace_id and w.tenant_id = p_tenant_id) then
            raise exception 'workspace % not found', p_workspace_id using errcode = 'no_data_found';
        end if;
        if p_level = 'sprint' and not exists (
            select 1 from dojo.delivery_sprints s
            join dojo.delivery_boards b on b.id = s.board_id
             where b.workspace_id = p_workspace_id and s.external_id = p_subject_key and not s.removed
        ) then
            raise exception 'sprint % not found in workspace', p_subject_key using errcode = 'no_data_found';
        end if;
        if p_level = 'task' and not exists (
            select 1 from dojo.delivery_tickets t
            join dojo.delivery_boards b on b.id = t.board_id
             where b.workspace_id = p_workspace_id and t.key = p_subject_key
        ) then
            raise exception 'task % not found in workspace', p_subject_key using errcode = 'no_data_found';
        end if;
    end if;

    select m.id, m.direction into v_metric_id, v_direction
      from sensei.metrics m where m.key = p_metric_key;
    if v_metric_id is null then
        raise exception 'unknown metric %', p_metric_key using errcode = 'no_data_found';
    end if;

    -- Step 2: the one role rule.
    if not dojo.target_may_set(p_tenant_id, p_level, p_workspace_id, p_repository_id) then
        raise exception 'you may not set a % target here', p_level using errcode = 'insufficient_privilege';
    end if;

    -- Step 2b: D80 tighten-only against the overridden (wider) value.
    v_spec := case p_level
        when 'dojo' then 0 when 'workspace' then 1 when 'repository' then 2
        when 'sprint' then 3 when 'task_type' then 4 else 5 end;
    v_eff_ws := coalesce(p_workspace_id,
        (select riw.workspace_id from dojo.repositories_in_workspaces riw
          where riw.repository_id = p_repository_id and riw.tenant_id = p_tenant_id));
    with wider as (
        select t.*,
               case t.level
                 when 'dojo' then 0 when 'workspace' then 1 when 'repository' then 2
                 when 'sprint' then 3 when 'task_type' then 4 else 5
               end as specificity
          from dojo.targets t
         where t.tenant_id = p_tenant_id
           and t.metric_id = v_metric_id
           and t.paths is not distinct from p_paths
           and (case t.level
                 when 'dojo' then 0 when 'workspace' then 1 when 'repository' then 2
                 when 'sprint' then 3 when 'task_type' then 4 else 5
               end) < v_spec
           and (t.level = 'dojo'
                or (t.level = 'workspace' and t.workspace_id = v_eff_ws)
                or (t.level = 'repository'
                    and (t.repository_id = p_repository_id
                         or exists (select 1 from dojo.repositories_in_workspaces riw
                                     where riw.repository_id = t.repository_id
                                       and riw.workspace_id = v_eff_ws))))
    ), considered as (
        select *, max(case when loosens then specificity end) over () as loosens_floor
          from wider
    ), ranked as (
        select *, row_number() over (
                   order by (case when v_direction = 'higher_better' then -threshold else threshold end),
                            (case mode when 'block' then 0 when 'warn' then 1 else 2 end),
                            specificity desc
               ) as rn
          from considered
         where loosens_floor is null or loosens or specificity > loosens_floor
    )
    select * into v_ov from ranked where rn = 1;
    if found then
        v_looser := (case v_direction
                       when 'higher_better' then p_threshold < v_ov.threshold
                       else p_threshold > v_ov.threshold
                     end)
                 or (case p_mode when 'block' then 2 when 'warn' then 1 else 0 end)
                  < (case v_ov.mode when 'block' then 2 when 'warn' then 1 else 0 end);
        if v_looser then
            if not dojo.target_may_set(p_tenant_id, v_ov.level, v_ov.workspace_id, v_ov.repository_id) then
                raise exception 'loosens_wider: % would loosen the % target (threshold %, mode %) — only a setter holding that rung may loosen it',
                    p_level, v_ov.level, v_ov.threshold, v_ov.mode
                    using errcode = 'insufficient_privilege';
            end if;
            v_loosens := true;
        end if;
    end if;

    -- Step 3: eligibility (insights are never targets).
    if v_direction = 'neutral'
       or not exists (select 1 from sensei.metric_gating g
                       where g.metric_id = v_metric_id and g.eligible) then
        raise exception 'metric % is not eligible as a target', p_metric_key
            using errcode = 'invalid_parameter_value';
    end if;

    -- Step 4: entitlement (repository level only).
    if p_level = 'repository' then
        select e.entitled, e.reason_code into v_entitled, v_reason
          from dojo.target_entitlement(p_repository_id) e;
        if not v_entitled then
            if v_reason = 'needs_pro' then
                raise exception 'needs_pro: Targets on private repositories need Pro.'
                    using errcode = 'insufficient_privilege';
            elsif v_reason = 'visibility_unknown' then
                raise exception 'visibility_unknown: forge visibility is not captured yet for this repository'
                    using errcode = 'object_not_in_prerequisite_state';
            else
                raise exception '%', coalesce(v_reason, 'not entitled')
                    using errcode = 'insufficient_privilege';
            end if;
        end if;
    end if;

    -- Step 5: upsert on the one-per-rung key.
    return query
    insert into dojo.targets as t (
        tenant_id, level, workspace_id, repository_id, subject_key, subject_label,
        metric_id, paths, threshold, mode, ratchet, set_by, note, loosens)
    values (
        p_tenant_id, p_level, p_workspace_id, p_repository_id, p_subject_key, p_subject_label,
        v_metric_id, p_paths, p_threshold, p_mode, (case when p_ratchet is null then false else p_ratchet end),
        v_principal, p_note, v_loosens)
    on conflict on constraint targets_one_per_rung do update set
        subject_label = excluded.subject_label,
        threshold     = excluded.threshold,
        mode          = excluded.mode,
        ratchet       = excluded.ratchet,
        set_by        = excluded.set_by,
        set_at        = now(),
        note          = excluded.note,
        loosens       = excluded.loosens
    returning t.*;
end;
$$;

revoke all on function dojo.target_set(uuid, sensei.target_level, uuid, uuid, text, text, text, text[], numeric, sensei.target_mode, boolean, text) from public;
grant execute on function dojo.target_set(uuid, sensei.target_level, uuid, uuid, text, text, text, text[], numeric, sensei.target_mode, boolean, text) to authenticated;

comment on function dojo.target_set(uuid, sensei.target_level, uuid, uuid, text, text, text, text[], numeric, sensei.target_mode, boolean, text) is
'The only write path to dojo.targets: membership → role → D80 tighten-only (loosens needs the overridden rung''s role) → eligibility → entitlement → upsert.';
