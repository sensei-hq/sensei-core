-- TG2 target store access (docs/spec/dojo/targets-and-gates.md TG2;
-- sensei-core#96): the role rule per rung, D80 tighten-only, metric
-- eligibility, repository entitlement, upsert/clear, and the
-- targets_for_workspace listing's may_edit flags.
--
-- Actors: alice (tenant admin), bob (contributor + maintainer on the
-- fixture repositories), carol (contributor only), dave (no membership).
-- Repositories: Rpub (public, entitled), Rpriv (org private, no
-- subscription → needs_pro), Runk (visibility never captured).
--
-- WHAT BREAKS THIS TEST: a rung role widening (contributor setting any
-- rung); a looser value landing without the wider rung's role; an
-- insight (ftr) becoming targetable; a repository-level set landing on
-- an unentitled repository; may_edit disagreeing with target_may_set.

begin;

insert into dojo.principals (id, auth_user_id, display_name) values
  ('a2222222-2222-4222-8222-2222222222a1', 'aa222222-0000-4000-8000-0000000000a1', 'Alice'),
  ('a2222222-2222-4222-8222-2222222222b2', 'aa222222-0000-4000-8000-0000000000b2', 'Bob'),
  ('a2222222-2222-4222-8222-2222222222c3', 'aa222222-0000-4000-8000-0000000000c3', 'Carol'),
  ('a2222222-2222-4222-8222-2222222222d4', 'aa222222-0000-4000-8000-0000000000d4', 'Dave');

insert into dojo.tenants (id, key, origin, slug, name, dojo_url, claimed_at) values
  ('b2222222-2222-4222-8222-222222222111', 'organization/ztest-tg2', 'organization',
   'ztest-tg2', 'TG2 Dojo', 'dojo.sensei-hq.org/organization/ztest-tg2', now());

insert into dojo.memberships (tenant_id, user_id, kind, authenticated_via, role, disabled_at) values
  ('b2222222-2222-4222-8222-222222222111', 'a2222222-2222-4222-8222-2222222222a1', 'employer', 'github_oauth', 'admin', null),
  ('b2222222-2222-4222-8222-222222222111', 'a2222222-2222-4222-8222-2222222222b2', 'employer', 'github_oauth', 'contributor', null),
  ('b2222222-2222-4222-8222-222222222111', 'a2222222-2222-4222-8222-2222222222c3', 'employer', 'github_oauth', 'contributor', null);

insert into dojo.workspaces (id, tenant_id, slug, name) values
  ('c2222222-2222-4222-8222-222222222222', 'b2222222-2222-4222-8222-222222222111', 'tg2-ws', 'TG2 WS');

insert into dojo.repositories (id, tenant_id, repo_key, remote_url, name, provider, visibility, visibility_captured_at) values
  ('d2222222-2222-4222-8222-222222223331', 'b2222222-2222-4222-8222-222222222111',
   'github.com/ztest-tg2/public', 'git@github.com:ztest-tg2/public.git', 'public', 'github', 'public', now()),
  ('d2222222-2222-4222-8222-222222223332', 'b2222222-2222-4222-8222-222222222111',
   'github.com/ztest-tg2/private', 'git@github.com:ztest-tg2/private.git', 'private', 'github', 'private', now()),
  ('d2222222-2222-4222-8222-222222223333', 'b2222222-2222-4222-8222-222222222111',
   'github.com/ztest-tg2/unknown', 'git@github.com:ztest-tg2/unknown.git', 'unknown', 'github', null, null);

insert into dojo.repositories_in_workspaces (workspace_id, repository_id, tenant_id) values
  ('c2222222-2222-4222-8222-222222222222', 'd2222222-2222-4222-8222-222222223331', 'b2222222-2222-4222-8222-222222222111'),
  ('c2222222-2222-4222-8222-222222222222', 'd2222222-2222-4222-8222-222222223332', 'b2222222-2222-4222-8222-222222222111'),
  ('c2222222-2222-4222-8222-222222222222', 'd2222222-2222-4222-8222-222222223333', 'b2222222-2222-4222-8222-222222222111');

-- Bob maintains every fixture repository; Carol maintains none.
-- Alice (tenant admin) is also a maintainer on Rpub — the repository
-- rung's role rule is repo maintainer, tenant admin alone does not pass it.
insert into dojo.repository_roles (repository_id, principal_id, forge_role) values
  ('d2222222-2222-4222-8222-222222223331', 'a2222222-2222-4222-8222-2222222222a1', 'maintainer'),
  ('d2222222-2222-4222-8222-222222223331', 'a2222222-2222-4222-8222-2222222222b2', 'maintainer'),
  ('d2222222-2222-4222-8222-222222223332', 'a2222222-2222-4222-8222-2222222222b2', 'maintainer'),
  ('d2222222-2222-4222-8222-222222223333', 'a2222222-2222-4222-8222-2222222222b2', 'maintainer');

insert into dojo.delivery_boards (id, tenant_id, workspace_id, board_key, kind, name, reported_by, pending_tickets) values
  ('e2222222-2222-4222-8222-222222224444', 'b2222222-2222-4222-8222-222222222111',
   'c2222222-2222-4222-8222-222222222222', repeat('ab', 32), 'jira', 'TG2 Board',
   'a2222222-2222-4222-8222-2222222222a1', 0);
insert into dojo.delivery_sprints (board_id, external_id, seq, name, state, removed) values
  ('e2222222-2222-4222-8222-222222224444', 'SPR-1', 1, 'Sprint 1', 'active', false);
insert into dojo.delivery_tickets (board_id, key, sprints) values
  ('e2222222-2222-4222-8222-222222224444', 'AUTH-1', '{}');

set local role authenticated;

do $$
declare
    t_tenant constant uuid := 'b2222222-2222-4222-8222-222222222111';
    w_ws     constant uuid := 'c2222222-2222-4222-8222-222222222222';
    r_pub    constant uuid := 'd2222222-2222-4222-8222-222222223331';
    r_priv   constant uuid := 'd2222222-2222-4222-8222-222222223332';
    r_unk    constant uuid := 'd2222222-2222-4222-8222-222222223333';
    alice    constant text := 'aa222222-0000-4000-8000-0000000000a1';
    bob      constant text := 'aa222222-0000-4000-8000-0000000000b2';
    carol    constant text := 'aa222222-0000-4000-8000-0000000000c3';
    dave     constant text := 'aa222222-0000-4000-8000-0000000000d4';
    n int;
    got text;
    ws_target uuid;
begin
    -- ── dojo rung: tenant admin only ─────────────────────────────────────
    perform set_config('request.jwt.claims', json_build_object('sub', alice)::text, true);
    perform dojo.target_set(t_tenant, 'dojo', null, null, null, null,
                            'coverage', null, 0.80, 'block', false, 'dojo bar');
    perform set_config('request.jwt.claims', json_build_object('sub', bob)::text, true);
    begin
        perform dojo.target_set(t_tenant, 'dojo', null, null, null, null,
                                'coverage', null, 0.81, 'block', false, null);
        raise exception 'the_a_dojo_rung_takes_a_tenant_admin: contributor set a dojo target';
    exception when insufficient_privilege then null;
    end;

    -- ── workspace rung: tenant admin (administers_workspace) ────────────
    perform set_config('request.jwt.claims', json_build_object('sub', alice)::text, true);
    select id into ws_target from dojo.target_set(
        t_tenant, 'workspace', w_ws, null, null, null,
        'coverage', null, 0.85, 'block', false, 'ws bar');
    perform set_config('request.jwt.claims', json_build_object('sub', bob)::text, true);
    begin
        perform dojo.target_set(t_tenant, 'workspace', w_ws, null, null, null,
                                'coverage', null, 0.86, 'block', false, null);
        raise exception 'the_a_workspace_rung_takes_an_admin: maintainer set a workspace target';
    exception when insufficient_privilege then null;
    end;

    -- ── repository rung: repo maintainer (bob) yes, carol no ────────────
    -- Bob tightening above the workspace bar (0.90 > 0.85) is allowed.
    perform dojo.target_set(t_tenant, 'repository', null, r_pub, null, null,
                            'coverage', null, 0.90, 'block', false, null);
    perform set_config('request.jwt.claims', json_build_object('sub', carol)::text, true);
    begin
        perform dojo.target_set(t_tenant, 'repository', null, r_pub, null, null,
                                'coverage', null, 0.91, 'block', false, null);
        raise exception 'the_a_repository_rung_takes_its_maintainer: contributor set a repository target';
    exception when insufficient_privilege then null;
    end;

    -- ── D80: looser without the wider rung's role is refused ────────────
    perform set_config('request.jwt.claims', json_build_object('sub', bob)::text, true);
    begin
        -- 0.70 loosens the workspace 0.85; bob is not a workspace admin.
        perform dojo.target_set(t_tenant, 'repository', null, r_pub, null, null,
                                'coverage', null, 0.70, 'block', false, null);
        raise exception 'loosening_without_the_wider_role_is_refused: 0.70 landed under workspace 0.85';
    exception when insufficient_privilege then
        if sqlerrm not like 'loosens_wider:%' then
            raise exception 'loosening_without_the_wider_role_is_refused: wrong refusal: %', sqlerrm;
        end if;
    end;
    -- Alice (admin → holds the workspace rung) may loosen; row marked.
    perform set_config('request.jwt.claims', json_build_object('sub', alice)::text, true);
    perform dojo.target_set(t_tenant, 'repository', null, r_pub, null, null,
                            'coverage', null, 0.70, 'block', false, 'admin loosens');
    select count(*) into n from dojo.targets
     where level = 'repository' and repository_id = r_pub and loosens;
    if n <> 1 then raise exception 'an_authorised_loosening_is_marked: % loosens rows', n; end if;

    -- ── sprint / task rungs: maintainer of any repo in the workspace ────
    perform set_config('request.jwt.claims', json_build_object('sub', bob)::text, true);
    perform dojo.target_set(t_tenant, 'sprint', w_ws, null, 'SPR-1', 'Sprint 1',
                            'coverage', null, 0.95, 'warn', false, null);
    perform dojo.target_set(t_tenant, 'task', w_ws, null, 'AUTH-1', null,
                            'coverage', array['auth/**'], 0.99, 'warn', false, null);
    begin
        perform dojo.target_set(t_tenant, 'sprint', w_ws, null, 'NOPE-9', null,
                                'coverage', null, 0.5, 'warn', false, null);
        raise exception 'unknown_sprint_subject_is_no_data_found';
    exception when no_data_found then null;
    end;
    perform set_config('request.jwt.claims', json_build_object('sub', carol)::text, true);
    begin
        perform dojo.target_set(t_tenant, 'sprint', w_ws, null, 'SPR-1', null,
                                'coverage', null, 0.5, 'warn', false, null);
        raise exception 'the_a_sprint_rung_takes_a_workspace_maintainer: contributor set a sprint target';
    exception when insufficient_privilege then null;
    end;

    -- ── eligibility + unknown metric ─────────────────────────────────────
    perform set_config('request.jwt.claims', json_build_object('sub', alice)::text, true);
    begin
        perform dojo.target_set(t_tenant, 'workspace', w_ws, null, null, null,
                                'ftr', null, 0.5, 'warn', false, null);
        raise exception 'an_insight_is_never_a_target: ftr accepted as a target';
    exception when invalid_parameter_value then null;
    end;
    begin
        perform dojo.target_set(t_tenant, 'workspace', w_ws, null, null, null,
                                'no_such_metric', null, 1, 'warn', false, null);
        raise exception 'unknown_metric_is_no_data_found';
    exception when no_data_found then null;
    end;

    -- ── entitlement (repository level) ───────────────────────────────────
    perform set_config('request.jwt.claims', json_build_object('sub', bob)::text, true);
    begin
        perform dojo.target_set(t_tenant, 'repository', null, r_priv, null, null,
                                'coverage', null, 0.99, 'block', false, null);
        raise exception 'a_private_repository_target_needs_pro: set landed without entitlement';
    exception when insufficient_privilege then
        if sqlerrm not like 'needs_pro:%' then
            raise exception 'a_private_repository_target_needs_pro: wrong refusal: %', sqlerrm;
        end if;
    end;
    begin
        perform dojo.target_set(t_tenant, 'repository', null, r_unk, null, null,
                                'coverage', null, 0.99, 'block', false, null);
        raise exception 'unknown_visibility_blocks_a_repository_target';
    exception when object_not_in_prerequisite_state then
        if sqlerrm not like 'visibility_unknown:%' then
            raise exception 'unknown_visibility_blocks_a_repository_target: wrong refusal: %', sqlerrm;
        end if;
    end;

    -- ── upsert: same rung key twice = one row, new threshold ────────────
    perform set_config('request.jwt.claims', json_build_object('sub', alice)::text, true);
    perform dojo.target_set(t_tenant, 'workspace', w_ws, null, null, null,
                            'coverage', null, 0.86, 'block', false, 'ws bar raised');
    select count(*) into n from dojo.targets where id = ws_target;
    if n <> 1 then raise exception 'upsert_keeps_one_row_per_rung: % rows for the workspace rung', n; end if;
    select threshold::text into got from dojo.targets where id = ws_target;
    if got <> '0.86' then raise exception 'upsert_keeps_one_row_per_rung: threshold is %, want 0.86', got; end if;

    -- ── clear: role rule + unknown id ────────────────────────────────────
    perform set_config('request.jwt.claims', json_build_object('sub', carol)::text, true);
    begin
        perform dojo.target_clear(ws_target);
        raise exception 'clearing_takes_the_rung_role: contributor cleared a workspace target';
    exception when insufficient_privilege then null;
    end;
    begin
        perform dojo.target_clear('ffffffff-ffff-4fff-8fff-ffffffffffff');
        raise exception 'clearing_an_unknown_id_is_no_data_found';
    exception when no_data_found then null;
    end;

    -- ── for_workspace: may_edit follows the role rule; gate holds ───────
    perform set_config('request.jwt.claims', json_build_object('sub', bob)::text, true);
    select string_agg(level::text || ':' || may_edit::text, ',' order by level::text) into got
      from dojo.targets_for_workspace(w_ws);
    if got not like '%repository:true%' then
        raise exception 'may_edit_marks_the_rows_bob_may_set: %', got;
    end if;
    if got like '%workspace:true%' or got like '%dojo:true%' then
        raise exception 'may_edit_marks_the_rows_bob_may_set: bob edits above his rung: %', got;
    end if;
    perform set_config('request.jwt.claims', json_build_object('sub', dave)::text, true);
    select count(*) into n from dojo.targets_for_workspace(w_ws);
    if n <> 0 then raise exception 'a_caller_who_cannot_read_the_workspace_gets_nothing: % rows', n; end if;

    -- Alice clears the workspace target (role holds).
    perform set_config('request.jwt.claims', json_build_object('sub', alice)::text, true);
    perform dojo.target_clear(ws_target);
end $$;

rollback;
