-- TG4 pushed results access (docs/spec/dojo/targets-and-gates.md TG4;
-- sensei-core#114): batch validation (whole-batch refusal), idempotent
-- refile, the repository-metric read rule (own / lead / maintainer+),
-- and viewer aggregates withheld below 2 contributors.
--
-- WHAT BREAKS THIS TEST: a partial batch filing; a refile duplicating
-- the head; a contributor reading a peer's detail; a viewer seeing a
-- principal or a single-contributor aggregate.

begin;

insert into dojo.principals (id, auth_user_id, display_name) values
  ('a4444444-4444-4444-8444-4444444444a1', 'aa444444-0000-4000-8000-0000000000a1', 'Alice'),
  ('a4444444-4444-4444-8444-4444444444b2', 'aa444444-0000-4000-8000-0000000000b2', 'Bob'),
  ('a4444444-4444-4444-8444-4444444444c3', 'aa444444-0000-4000-8000-0000000000c3', 'Carol'),
  ('a4444444-4444-4444-8444-4444444444d4', 'aa444444-0000-4000-8000-0000000000d4', 'Dave'),
  ('a4444444-4444-4444-8444-4444444444e5', 'aa444444-0000-4000-8000-0000000000e5', 'Erin');

insert into dojo.tenants (id, key, origin, slug, name, dojo_url, claimed_at) values
  ('b4444444-4444-4444-8444-444444444111', 'organization/ztest-tg4', 'organization',
   'ztest-tg4', 'TG4 Dojo', 'dojo.sensei-hq.org/organization/ztest-tg4', now()),
  ('b4444444-4444-4444-8444-444444444222', 'organization/ztest-tg4-other', 'organization',
   'ztest-tg4-other', 'TG4 Other', 'dojo.sensei-hq.org/organization/ztest-tg4-other', now());

insert into dojo.memberships (tenant_id, user_id, kind, authenticated_via, role, disabled_at) values
  ('b4444444-4444-4444-8444-444444444111', 'a4444444-4444-4444-8444-4444444444a1', 'employer', 'github_oauth', 'admin', null),
  ('b4444444-4444-4444-8444-444444444111', 'a4444444-4444-4444-8444-4444444444b2', 'employer', 'github_oauth', 'contributor', null),
  ('b4444444-4444-4444-8444-444444444111', 'a4444444-4444-4444-8444-4444444444c3', 'employer', 'github_oauth', 'contributor', null),
  ('b4444444-4444-4444-8444-444444444111', 'a4444444-4444-4444-8444-4444444444d4', 'employer', 'github_oauth', 'lead', null),
  ('b4444444-4444-4444-8444-444444444111', 'a4444444-4444-4444-8444-4444444444e5', 'employer', 'github_oauth', 'contributor', null);

insert into dojo.workspaces (id, tenant_id, slug, name) values
  ('c4444444-4444-4444-8444-444444444222', 'b4444444-4444-4444-8444-444444444111', 'tg4-ws', 'TG4 WS');

insert into dojo.repositories (id, tenant_id, repo_key, remote_url, name, provider, visibility, visibility_captured_at) values
  ('d4444444-4444-4444-8444-444444444441', 'b4444444-4444-4444-8444-444444444111',
   'github.com/ztest-tg4/public', 'git@github.com:ztest-tg4/public.git', 'public', 'github', 'public', now()),
  ('d4444444-4444-4444-8444-444444444442', 'b4444444-4444-4444-8444-444444444111',
   'github.com/ztest-tg4/private', 'git@github.com:ztest-tg4/private.git', 'private', 'github', 'private', now());

insert into dojo.repositories_in_workspaces (workspace_id, repository_id, tenant_id) values
  ('c4444444-4444-4444-8444-444444444222', 'd4444444-4444-4444-8444-444444444441', 'b4444444-4444-4444-8444-444444444111'),
  ('c4444444-4444-4444-8444-444444444222', 'd4444444-4444-4444-8444-444444444442', 'b4444444-4444-4444-8444-444444444111');

insert into dojo.repository_roles (repository_id, principal_id, forge_role) values
  ('d4444444-4444-4444-8444-444444444441', 'a4444444-4444-4444-8444-4444444444b2', 'maintainer'),
  ('d4444444-4444-4444-8444-444444444442', 'a4444444-4444-4444-8444-4444444444b2', 'maintainer'),
  -- Dave the lead can read the repository (contributor role) but is no
  -- maintainer: his detail access comes only from leading bob's team.
  ('d4444444-4444-4444-8444-444444444441', 'a4444444-4444-4444-8444-4444444444d4', 'contributor');

insert into dojo.teams (id, tenant_id, name) values
  ('f4444444-4444-4444-8444-444444444555', 'b4444444-4444-4444-8444-444444444111', 'Platform');
insert into dojo.team_members (team_id, principal_id, role) values
  ('f4444444-4444-4444-8444-444444444555', 'a4444444-4444-4444-8444-4444444444b2', 'contributor'),
  ('f4444444-4444-4444-8444-444444444555', 'a4444444-4444-4444-8444-4444444444d4', 'lead');

insert into dojo.workspace_viewers (workspace_id, principal_id) values
  ('c4444444-4444-4444-8444-444444444222', 'a4444444-4444-4444-8444-4444444444e5');

-- Alice's coverage target (tenant T) and a foreign target (tenant T2).
insert into dojo.targets (id, tenant_id, level, workspace_id, metric_id, threshold, mode, set_by)
select 'e4444444-4444-4444-8444-444444444661', 'b4444444-4444-4444-8444-444444444111', 'workspace',
       'c4444444-4444-4444-8444-444444444222', m.id, 0.85, 'block', 'a4444444-4444-4444-8444-4444444444a1'
  from sensei.metrics m where m.key = 'coverage';
insert into dojo.targets (id, tenant_id, level, metric_id, threshold, mode, set_by)
select 'e4444444-4444-4444-8444-444444444662', 'b4444444-4444-4444-8444-444444444222', 'dojo',
       m.id, 0.9, 'block', 'a4444444-4444-4444-8444-4444444444a1'
  from sensei.metrics m where m.key = 'coverage';

set local role authenticated;

do $$
declare
    w_ws     constant uuid := 'c4444444-4444-4444-8444-444444444222';
    r_pub    constant uuid := 'd4444444-4444-4444-8444-444444444441';
    r_priv   constant uuid := 'd4444444-4444-4444-8444-444444444442';
    t_ok     constant uuid := 'e4444444-4444-4444-8444-444444444661';
    t_foreign constant uuid := 'e4444444-4444-4444-8444-444444444662';
    alice    constant text := 'aa444444-0000-4000-8000-0000000000a1';
    bob      constant text := 'aa444444-0000-4000-8000-0000000000b2';
    carol    constant text := 'aa444444-0000-4000-8000-0000000000c3';
    dave     constant text := 'aa444444-0000-4000-8000-0000000000d4';
    erin     constant text := 'aa444444-0000-4000-8000-0000000000e5';
    row1 jsonb;
    n int; got text;
begin
    row1 := jsonb_build_object(
        'repository_id', r_pub, 'target_id', t_ok, 'subject_kind', 'ticket',
        'subject_key', 'AUTH-1', 'head_sha', 'head-bob', 'verdict', 'missed',
        'mode', 'block', 'reading', 0.77, 'threshold', 0.85, 'effective_threshold', 0.85,
        'fix_items', jsonb_build_array(jsonb_build_object('identity', 'f1')));

    -- Bob (maintainer, sync-enabled public repo) files one row.
    perform set_config('request.jwt.claims', json_build_object('sub', bob)::text, true);
    if dojo.target_results_file(jsonb_build_array(row1)) <> 1 then
        raise exception 'filing_the_same_head_changes_one_row: first file not accepted';
    end if;

    -- Refile the same head (verdict flips): still one row.
    perform dojo.target_results_file(jsonb_build_array(
        row1 || jsonb_build_object('verdict', 'met')));
    select count(*)::text into got from dojo.target_results where head_sha = 'head-bob';
    if got <> '1' then raise exception 'refiling_the_same_head_changes_one_row: % rows', got; end if;

    -- Whole-batch refusal: a foreign-tenant target voids the batch.
    begin
        perform dojo.target_results_file(jsonb_build_array(
            row1 || jsonb_build_object('head_sha', 'head-x'),
            row1 || jsonb_build_object('head_sha', 'head-y', 'target_id', t_foreign)));
        raise exception 'other_tenant_target_refuses_the_batch';
    exception when invalid_parameter_value then null;
    end;
    select count(*) into n from dojo.target_results where head_sha in ('head-x', 'head-y');
    if n <> 0 then raise exception 'other_tenant_target_refuses_the_batch: % partial rows filed', n; end if;

    -- Unsynced repository (org private, not subscribed): refused.
    begin
        perform dojo.target_results_file(jsonb_build_array(
            row1 || jsonb_build_object('repository_id', r_priv, 'head_sha', 'head-priv')));
        raise exception 'an_unsynced_repository_refuses_the_batch';
    exception when insufficient_privilege then null;
    end;

    -- Carol files her own row on another head.
    perform set_config('request.jwt.claims', json_build_object('sub', carol)::text, true);
    perform dojo.target_results_file(jsonb_build_array(
        row1 || jsonb_build_object('head_sha', 'head-carol')));

    -- Contributor detail: carol reads her own row only.
    select string_agg(head_sha, ',' order by head_sha) into got
      from dojo.target_results_for_workspace(w_ws, current_date - 1)
     where principal_id is not null;
    if got <> 'head-carol' then
        raise exception 'a_contributor_reads_their_own_results_not_a_peers: saw [%]', got;
    end if;

    -- Dave (lead, shares bob's team): reads bob's row, not carol's.
    perform set_config('request.jwt.claims', json_build_object('sub', dave)::text, true);
    select string_agg(head_sha, ',' order by head_sha) into got
      from dojo.target_results_for_workspace(w_ws, current_date - 1)
     where principal_id is not null;
    if got is null or got not like '%head-bob%' then
        raise exception 'a_lead_reads_teammates_results: saw [%]', coalesce(got, ''); end if;
    if got like '%head-carol%' then
        raise exception 'a_lead_reads_teammates_results: non-team row leaked: %', got; end if;

    -- Erin (workspace viewer): aggregates only, no principals, and the
    -- two-contributor group appears while detail stays empty.
    perform set_config('request.jwt.claims', json_build_object('sub', erin)::text, true);
    select count(*) into n from dojo.target_results_for_workspace(w_ws, current_date - 1)
     where principal_id is not null;
    if n <> 0 then raise exception 'a_viewer_reads_aggregates_only: % detail rows', n; end if;
    select contributors::text into got
      from dojo.target_results_for_workspace(w_ws, current_date - 1)
     where contributors is not null;
    if got is null then
        raise exception 'a_viewer_reads_aggregates_only: no aggregate row for a 2-contributor group';
    end if;

    -- Lone-contributor withholding: carol alone files for tomorrow;
    -- erin's aggregate for that day must be withheld (< 2 contributors).
    perform set_config('request.jwt.claims', json_build_object('sub', carol)::text, true);
    perform dojo.target_results_file(jsonb_build_array(
        row1 || jsonb_build_object(
            'head_sha', 'head-carol-tomorrow',
            'evaluated_at', (current_timestamp + interval '1 day'))));
    perform set_config('request.jwt.claims', json_build_object('sub', erin)::text, true);
    select count(*) into n from dojo.target_results_for_workspace(w_ws, current_date - 1)
     where contributors is not null and day = current_date + 1;
    if n <> 0 then
        raise exception 'a_viewer_aggregate_over_one_contributor_is_withheld: % rows for a lone-contributor day', n;
    end if;
end $$;

rollback;
