set search_path to dojo, extensions;

-- The caller's workspace suggestions (#19 phase 2.3): groups of
-- repositories that share one forge owner, that the CALLER actively
-- worked in (their own user-scoped metric rows inside 90 days), and
-- that are not already placed in a dōjō workspace. One row per
-- (owner, tenant) with at least two candidate repositories.
--
-- Detection is deliberately narrow in v1:
-- - OWNER is the second segment of the normalized repo_key
--   (`host/owner/repo` — exactly three segments; deeper paths such as
--   GitLab subgroups are not grouped yet).
-- - CO-ACTIVITY is the caller's own recent user-scoped metric rows:
--   evidence the caller works across these repositories now, not a
--   guess from names. A repository the caller touched only outside
--   the window contributes nothing.
-- - ALREADY PLACED repositories (a row in repositories_in_workspaces)
--   are excluded: a suggestion must never re-home a placed repo.
--
-- SECURITY DEFINER + principal pinned to the caller (the
-- dojo.my_repositories() shape): the verdict facts are read whole and
-- the result is filtered to the caller's own rows, so a caller can
-- neither see nor be suggested from a colleague's activity.
create or replace function dojo.my_suggested_groups()
    returns table (
        owner          text
      , provider       dojo.forge_provider
      , repo_keys      text[]
      , active_repos   integer
      , last_activity_at timestamptz
    )
    language sql
    stable
    security definer
    set search_path = dojo, pg_temp
as $$
    with me as (
        select dojo.current_principal_id() as pid
    ),
    mine as (
        select distinct r.id, r.tenant_id, r.repo_key, r.provider
          from dojo.all_my_repositories amr
          join dojo.repositories r on r.id = amr.repository_id
         where amr.principal_id = (select pid from me)
           and array_length(string_to_array(r.repo_key, '/'), 1) = 3
    ),
    active as (
        select m.repository_id, max(m.computed_on) as last_day
          from dojo.repository_metrics m
         where m.scope = 'user'
           and m.principal_id = (select pid from me)
           and m.computed_on >= current_date - 90
         group by m.repository_id
    ),
    candidates as (
        select mine.tenant_id,
               split_part(mine.repo_key, '/', 2) as owner,
               mine.provider,
               mine.repo_key,
               a.last_day
          from mine
          join active a on a.repository_id = mine.id
         where not exists (
               select 1
                 from dojo.repositories_in_workspaces riw
                where riw.repository_id = mine.id
                   and riw.tenant_id = mine.tenant_id
         )
    )
    select c.owner,
           c.provider,
           array_agg(c.repo_key order by c.repo_key),
           count(*)::integer,
           max(c.last_day)::timestamptz
      from candidates c
     group by c.tenant_id, c.owner, c.provider
    having count(*) >= 2;
$$;

revoke all on function dojo.my_suggested_groups() from public;
grant execute on function dojo.my_suggested_groups() to authenticated;

comment on function dojo.my_suggested_groups() is
'The caller''s workspace suggestions (#19 2.3): per forge owner/tenant, the repositories they actively worked in during the last 90 days (own user-scoped metric rows) that are not already placed in a workspace — at least two to a group.';
