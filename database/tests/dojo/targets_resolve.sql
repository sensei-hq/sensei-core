-- TG3 resolution (docs/spec/dojo/targets-and-gates.md TG3; sensei-core#96):
-- candidates across all six rungs, strictest-wins with the D80 loosens
-- exception, path independence, tenant isolation, entitlement marking,
-- and batch equivalence. Targets are seeded directly (superuser) — the
-- write path is covered by target_store_access.sql.
--
-- WHAT BREAKS THIS TEST: a rung ranked by recency instead of strictness;
-- a loose threshold or a demoted mode landing without loosens=true; a
-- task_type match becoming case-sensitive; another tenant's row
-- resolving; unentitled repositories resolving as entitled.

begin;

insert into dojo.principals (id, auth_user_id, display_name) values
  ('a3333333-3333-4333-8333-3333333333a1', 'aa333333-0000-4000-8000-0000000000a1', 'Alice'),
  ('a3333333-3333-4333-8333-3333333333d4', 'aa333333-0000-4000-8000-0000000000d4', 'Dave');

insert into dojo.tenants (id, key, origin, slug, name, dojo_url, claimed_at) values
  ('b3333333-3333-4333-8333-333333333111', 'organization/ztest-tg3', 'organization',
   'ztest-tg3', 'TG3 Dojo', 'dojo.sensei-hq.org/organization/ztest-tg3', now()),
  ('b3333333-3333-4333-8333-333333333222', 'organization/ztest-tg3-other', 'organization',
   'ztest-tg3-other', 'TG3 Other', 'dojo.sensei-hq.org/organization/ztest-tg3-other', now());

insert into dojo.memberships (tenant_id, user_id, kind, authenticated_via, role, disabled_at) values
  ('b3333333-3333-4333-8333-333333333111', 'a3333333-3333-4333-8333-3333333333a1', 'employer', 'github_oauth', 'admin', null);

insert into dojo.workspaces (id, tenant_id, slug, name) values
  ('c3333333-3333-4333-8333-333333333222', 'b3333333-3333-4333-8333-333333333111', 'tg3-ws', 'TG3 WS');

insert into dojo.repositories (id, tenant_id, repo_key, remote_url, name, provider, visibility, visibility_captured_at) values
  ('d3333333-3333-4333-8333-333333334441', 'b3333333-3333-4333-8333-333333333111',
   'github.com/ztest-tg3/public', 'git@github.com:ztest-tg3/public.git', 'public', 'github', 'public', now()),
  ('d3333333-3333-4333-8333-333333334442', 'b3333333-3333-4333-8333-333333333111',
   'github.com/ztest-tg3/private', 'git@github.com:ztest-tg3/private.git', 'private', 'github', 'private', now()),
  ('d3333333-3333-4333-8333-333333334443', 'b3333333-3333-4333-8333-333333333111',
   'github.com/ztest-tg3/unknown', 'git@github.com:ztest-tg3/unknown.git', 'unknown', 'github', null, null);

insert into dojo.repositories_in_workspaces (workspace_id, repository_id, tenant_id) values
  ('c3333333-3333-4333-8333-333333333222', 'd3333333-3333-4333-8333-333333334441', 'b3333333-3333-4333-8333-333333333111'),
  ('c3333333-3333-4333-8333-333333333222', 'd3333333-3333-4333-8333-333333334442', 'b3333333-3333-4333-8333-333333333111'),
  ('c3333333-3333-4333-8333-333333333222', 'd3333333-3333-4333-8333-333333334443', 'b3333333-3333-4333-8333-333333333111');

insert into dojo.teams (id, tenant_id, name) values
  ('f3333333-3333-4333-8333-333333333555', 'b3333333-3333-4333-8333-333333333111', 'Platform');
insert into dojo.team_workspaces (team_id, workspace_id) values
  ('f3333333-3333-4333-8333-333333333555', 'c3333333-3333-4333-8333-333333333222');

-- Coverage ladder (higher_better), one row per rung with distinct bars.
insert into dojo.targets (tenant_id, level, workspace_id, repository_id, subject_key, metric_id, threshold, mode, set_by)
select 'b3333333-3333-4333-8333-333333333111', 'dojo', null, null, null, m.id, 0.80, 'block',
       'a3333333-3333-4333-8333-3333333333a1' from sensei.metrics m where m.key = 'coverage';
insert into dojo.targets (tenant_id, level, workspace_id, repository_id, subject_key, metric_id, threshold, mode, set_by)
select 'b3333333-3333-4333-8333-333333333111', 'workspace', 'c3333333-3333-4333-8333-333333333222', null, null, m.id, 0.85, 'block',
       'a3333333-3333-4333-8333-3333333333a1' from sensei.metrics m where m.key = 'coverage';
insert into dojo.targets (tenant_id, level, workspace_id, repository_id, subject_key, metric_id, threshold, mode, set_by)
select 'b3333333-3333-4333-8333-333333333111', 'repository', null, 'd3333333-3333-4333-8333-333333334441', null, m.id, 0.90, 'warn',
       'a3333333-3333-4333-8333-3333333333a1' from sensei.metrics m where m.key = 'coverage';
insert into dojo.targets (tenant_id, level, workspace_id, repository_id, subject_key, subject_label, metric_id, threshold, mode, set_by)
select 'b3333333-3333-4333-8333-333333333111', 'sprint', 'c3333333-3333-4333-8333-333333333222', null, 'SPR-1', 'Sprint 1', m.id, 0.92, 'warn',
       'a3333333-3333-4333-8333-3333333333a1' from sensei.metrics m where m.key = 'coverage';
insert into dojo.targets (tenant_id, level, workspace_id, repository_id, subject_key, metric_id, threshold, mode, set_by)
select 'b3333333-3333-4333-8333-333333333111', 'task_type', 'c3333333-3333-4333-8333-333333333222', null, 'Migration', m.id, 0.95, 'warn',
       'a3333333-3333-4333-8333-3333333333a1' from sensei.metrics m where m.key = 'coverage';
insert into dojo.targets (tenant_id, level, workspace_id, repository_id, subject_key, metric_id, paths, threshold, mode, set_by)
select 'b3333333-3333-4333-8333-333333333111', 'task', 'c3333333-3333-4333-8333-333333333222', null, 'AUTH-1', m.id, array['auth/**'], 0.99, 'warn',
       'a3333333-3333-4333-8333-3333333333a1' from sensei.metrics m where m.key = 'coverage';
-- Another dojo's dojo-rung row (must never apply here, D53).
insert into dojo.targets (tenant_id, level, workspace_id, repository_id, subject_key, metric_id, threshold, mode, set_by)
select 'b3333333-3333-4333-8333-333333333222', 'dojo', null, null, null, m.id, 0.99, 'block',
       'a3333333-3333-4333-8333-3333333333a1' from sensei.metrics m where m.key = 'coverage';

-- Authorised-loosening + authorised-off fixtures (seeded here because
-- authenticated writes are revoked on dojo.targets by design).
insert into dojo.targets (tenant_id, level, workspace_id, repository_id, subject_key, metric_id, threshold, mode, loosens, set_by)
select 'b3333333-3333-4333-8333-333333333111', 'repository', null, 'd3333333-3333-4333-8333-333333334442', null, m.id, 0.70, 'block', true,
       'a3333333-3333-4333-8333-3333333333a1' from sensei.metrics m where m.key = 'coverage';
insert into dojo.targets (tenant_id, level, workspace_id, repository_id, subject_key, metric_id, threshold, mode, loosens, set_by)
select 'b3333333-3333-4333-8333-333333333111', 'task_type', 'c3333333-3333-4333-8333-333333333222', null, 'Legacy', m.id, 0, 'off', true,
       'a3333333-3333-4333-8333-3333333333a1' from sensei.metrics m where m.key = 'coverage';

set local role authenticated;

do $$
declare
    r_pub    constant uuid := 'd3333333-3333-4333-8333-333333334441';
    r_priv   constant uuid := 'd3333333-3333-4333-8333-333333334442';
    r_unk    constant uuid := 'd3333333-3333-4333-8333-333333334443';
    alice    constant text := 'aa333333-0000-4000-8000-0000000000a1';
    dave     constant text := 'aa333333-0000-4000-8000-0000000000d4';
    n int; th numeric; md text; lv text; rc text; ent boolean;
begin
    perform set_config('request.jwt.claims', json_build_object('sub', alice)::text, true);

    -- Bare context: repository rung is strictest (0.90); mode is the
    -- strongest applicable (block, from dojo/workspace) — mixed bar.
    select threshold, mode::text, level::text into th, md, lv
      from dojo.targets_resolve(r_pub, null, null, null)
     where metric_key = 'coverage' and paths is null;
    if th <> 0.90 or md <> 'block' or lv <> 'repository' then
        raise exception 'the_strictest_applicable_rung_wins: got %/%/%', th, md, lv;
    end if;

    -- Sprint context: sprint rung (0.92) wins over repository.
    select threshold into th
      from dojo.targets_resolve(r_pub, 'SPR-1', null, null)
     where metric_key = 'coverage' and paths is null;
    if th <> 0.92 then raise exception 'all_six_rungs_are_candidates: sprint context got %', th; end if;

    -- Task-type context is case-insensitive.
    select threshold into th
      from dojo.targets_resolve(r_pub, null, 'migration', null)
     where metric_key = 'coverage' and paths is null;
    if th <> 0.95 then
        raise exception 'a_task_type_override_applies_only_to_matching_tasks: got %', th;
    end if;

    -- Task context: paths resolve independently (null row + auth/** row).
    select count(*) into n from dojo.targets_resolve(r_pub, null, null, 'AUTH-1')
     where metric_key = 'coverage';
    if n <> 2 then raise exception 'paths_resolve_independently: % coverage rows for AUTH-1', n; end if;

    -- Inheritance: Runk has no repository row → workspace 0.85 applies.
    select threshold into th
      from dojo.targets_resolve(r_unk, null, null, null)
     where metric_key = 'coverage' and paths is null;
    if th <> 0.85 then raise exception 'a_rung_with_no_value_inherits_the_nearest_broader: got %', th; end if;
    -- Rpriv (org private, no subscription) is marked needs_pro.
    select entitled, reason_code into ent, rc
      from dojo.targets_resolve(r_priv, null, null, null)
     where metric_key = 'coverage' and paths is null;
    if ent or rc <> 'needs_pro' then
        raise exception 'an_unentitled_repository_is_marked_needs_pro: entitled=% reason=%', ent, rc;
    end if;

    -- Unknown visibility marking.
    select reason_code into rc
      from dojo.targets_resolve(r_unk, null, null, null)
     where metric_key = 'coverage' and paths is null;
    if rc <> 'visibility_unknown' then
        raise exception 'unknown_visibility_is_marked_visibility_unknown: %', rc;
    end if;

    -- Another dojo's row never applies (bare Rpub is still 0.9, not 0.99).
    select threshold into th
      from dojo.targets_resolve(r_pub, null, null, null)
     where metric_key = 'coverage' and paths is null;
    if th = 0.99 then raise exception 'another_dojo_s_targets_never_apply'; end if;

    -- A team link adds no rung: resolve is unchanged with the link present
    -- (the link row exists from fixtures; the values above already prove
    -- no team-level candidate intervened).
    select count(*) into n from dojo.targets_resolve(r_pub, null, null, null)
     where metric_key = 'coverage' and paths is null;
    if n <> 1 then raise exception 'a_team_link_adds_no_rung: % rows', n; end if;

    -- A reader without access gets nothing.
    perform set_config('request.jwt.claims', json_build_object('sub', dave)::text, true);
    select count(*) into n from dojo.targets_resolve(r_pub, null, null, null);
    if n <> 0 then raise exception 'a_reader_without_access_gets_nothing: % rows', n; end if;
    perform set_config('request.jwt.claims', json_build_object('sub', alice)::text, true);

    -- Batch == one-by-one.
    select count(*) into n from (
        select context_index, metric_key, threshold, mode from dojo.targets_resolve_batch(jsonb_build_array(
            jsonb_build_object('repository_id', r_pub),
            jsonb_build_object('repository_id', r_pub, 'sprint_key', 'SPR-1'),
            jsonb_build_object('repository_id', r_priv),
            jsonb_build_object('repository_id', r_pub, 'task_key', 'AUTH-1')))
        except
        (select 0, metric_key, threshold, mode from dojo.targets_resolve(r_pub, null, null, null)
         union all select 1, metric_key, threshold, mode from dojo.targets_resolve(r_pub, 'SPR-1', null, null)
         union all select 2, metric_key, threshold, mode from dojo.targets_resolve(r_priv, null, null, null)
         union all select 3, metric_key, threshold, mode from dojo.targets_resolve(r_pub, null, null, 'AUTH-1'))
    ) d;
    if n <> 0 then raise exception 'the_batch_answers_the_same_rows_as_one_by_one: % mismatches', n; end if;

    -- Broader rung tightened later beats an older narrower row.
    perform dojo.target_set('b3333333-3333-4333-8333-333333333111', 'workspace',
        'c3333333-3333-4333-8333-333333333222', null, null, null,
        'coverage', null, 0.96, 'block', false, 'ws tightened later');
    select threshold into th
      from dojo.targets_resolve(r_pub, null, null, null)
     where metric_key = 'coverage' and paths is null;
    if th <> 0.96 then
        raise exception 'a_broader_rung_tightened_later_overrides_an_older_narrower_row: got %', th;
    end if;

    -- Authorised loosening replaces the wider value (D80 exception).
    select threshold, level::text into th, lv
      from dojo.targets_resolve(r_priv, null, null, null)
     where metric_key = 'coverage' and paths is null;
    if th <> 0.70 or lv <> 'repository' then
        raise exception 'an_authorised_loosening_replaces_the_wider_value: got %/%', th, lv;
    end if;

    -- Authorised off at a narrower rung turns a block off.
    select mode::text into md
      from dojo.targets_resolve(r_pub, null, 'legacy', null)
     where metric_key = 'coverage' and paths is null;
    if md <> 'off' then
        raise exception 'an_authorised_off_at_a_narrower_rung_turns_a_block_off: got %', md;
    end if;
end $$;

rollback;
