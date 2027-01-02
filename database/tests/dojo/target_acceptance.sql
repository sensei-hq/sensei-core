-- TG6 deviation acceptance (docs/spec/dojo/targets-and-gates.md TG6;
-- sensei-core#116): lead+ acceptance of standing block misses, the
-- queue semantics, and follow-up recording.
--
-- WHAT BREAKS THIS TEST: a maintainer accepting; a warn/met result
-- accepted or queued; an empty note landing; a re-push erasing an
-- acceptance; the queue answering empty instead of refusing below lead.

begin;

insert into dojo.principals (id, auth_user_id, display_name) values
  ('a5555555-5555-4555-8555-5555555555a1', 'aa555555-0000-4000-8000-0000000000a1', 'Alice'),
  ('a5555555-5555-4555-8555-5555555555b2', 'aa555555-0000-4000-8000-0000000000b2', 'Bob'),
  ('a5555555-5555-4555-8555-5555555555c3', 'aa555555-0000-4000-8000-0000000000c3', 'Carol'),
  ('a5555555-5555-4555-8555-5555555555d4', 'aa555555-0000-4000-8000-0000000000d4', 'Dave');

insert into dojo.tenants (id, key, origin, slug, name, dojo_url, claimed_at) values
  ('b5555555-5555-4555-8555-555555555111', 'organization/ztest-tg6', 'organization',
   'ztest-tg6', 'TG6 Dojo', 'dojo.sensei-hq.org/organization/ztest-tg6', now());

insert into dojo.memberships (tenant_id, user_id, kind, authenticated_via, role, disabled_at) values
  ('b5555555-5555-4555-8555-555555555111', 'a5555555-5555-4555-8555-5555555555a1', 'employer', 'github_oauth', 'admin', null),
  ('b5555555-5555-4555-8555-555555555111', 'a5555555-5555-4555-8555-5555555555b2', 'employer', 'github_oauth', 'contributor', null),
  ('b5555555-5555-4555-8555-555555555111', 'a5555555-5555-4555-8555-5555555555c3', 'employer', 'github_oauth', 'contributor', null),
  ('b5555555-5555-4555-8555-555555555111', 'a5555555-5555-4555-8555-5555555555d4', 'employer', 'github_oauth', 'lead', null);

insert into dojo.workspaces (id, tenant_id, slug, name) values
  ('c5555555-5555-4555-8555-555555555222', 'b5555555-5555-4555-8555-555555555111', 'tg6-ws', 'TG6 WS');
insert into dojo.workspace_viewers (workspace_id, principal_id) values
  ('c5555555-5555-4555-8555-555555555222', 'a5555555-5555-4555-8555-5555555555c3');

insert into dojo.repositories (id, tenant_id, repo_key, remote_url, name, provider, visibility, visibility_captured_at) values
  ('d5555555-5555-4555-8555-555555555441', 'b5555555-5555-4555-8555-555555555111',
   'github.com/ztest-tg6/public', 'git@github.com:ztest-tg6/public.git', 'public', 'github', 'public', now());
insert into dojo.repositories_in_workspaces (workspace_id, repository_id, tenant_id) values
  ('c5555555-5555-4555-8555-555555555222', 'd5555555-5555-4555-8555-555555555441', 'b5555555-5555-4555-8555-555555555111');
insert into dojo.repository_roles (repository_id, principal_id, forge_role) values
  ('d5555555-5555-4555-8555-555555555441', 'a5555555-5555-4555-8555-5555555555b2', 'maintainer'),
  ('d5555555-5555-4555-8555-555555555441', 'a5555555-5555-4555-8555-5555555555d4', 'contributor');

insert into dojo.targets (id, tenant_id, level, workspace_id, metric_id, threshold, mode, set_by)
select 'e5555555-5555-4555-8555-555555555661', 'b5555555-5555-4555-8555-555555555111', 'workspace',
       'c5555555-5555-4555-8555-555555555222', m.id, 0.85, 'block', 'a5555555-5555-4555-8555-5555555555a1'
  from sensei.metrics m where m.key = 'coverage';

-- Seeded results (owner): R1 block missed (accept target), R2 warn
-- missed, R3 block met, R4 block missed (admin accepts), R5/R6 same
-- subject: missed then a later met.
insert into dojo.target_results (id, tenant_id, repository_id, target_id, principal_id,
    subject_kind, subject_key, head_sha, verdict, mode, reading, threshold,
    effective_threshold, fix_items, fix_title, evaluated_at) values
  ('f5555555-5555-4555-8555-555555555771', 'b5555555-5555-4555-8555-555555555111',
   'd5555555-5555-4555-8555-555555555441', 'e5555555-5555-4555-8555-555555555661',
   'a5555555-5555-4555-8555-5555555555b2', 'ticket', 'AUTH-1', 'h1', 'missed', 'block',
   0.77, 0.85, 0.85,
   '[{"identity":"auth/login.ts","kind":"FileRef","location":"auth/login.ts","detail":"4/10 lines covered"}]'::jsonb,
   'Raise auth coverage', '2026-12-01T10:00:00Z'),
  ('f5555555-5555-4555-8555-555555555772', 'b5555555-5555-4555-8555-555555555111',
   'd5555555-5555-4555-8555-555555555441', 'e5555555-5555-4555-8555-555555555661',
   'a5555555-5555-4555-8555-5555555555b2', 'ticket', 'AUTH-2', 'h2', 'missed', 'warn',
   0.7, 0.85, 0.85, '[]'::jsonb, null, '2026-12-01T11:00:00Z'),
  ('f5555555-5555-4555-8555-555555555773', 'b5555555-5555-4555-8555-555555555111',
   'd5555555-5555-4555-8555-555555555441', 'e5555555-5555-4555-8555-555555555661',
   'a5555555-5555-4555-8555-5555555555b2', 'ticket', 'AUTH-3', 'h3', 'met', 'block',
   0.9, 0.85, 0.85, '[]'::jsonb, null, '2026-12-01T12:00:00Z'),
  ('f5555555-5555-4555-8555-555555555774', 'b5555555-5555-4555-8555-555555555111',
   'd5555555-5555-4555-8555-555555555441', 'e5555555-5555-4555-8555-555555555661',
   'a5555555-5555-4555-8555-5555555555b2', 'ticket', 'AUTH-4', 'h4', 'missed', 'block',
   0.6, 0.85, 0.85, '[]'::jsonb, null, '2026-12-01T13:00:00Z'),
  ('f5555555-5555-4555-8555-555555555775', 'b5555555-5555-4555-8555-555555555111',
   'd5555555-5555-4555-8555-555555555441', 'e5555555-5555-4555-8555-555555555661',
   'a5555555-5555-4555-8555-5555555555b2', 'ticket', 'AUTH-5', 'h5a', 'missed', 'block',
   0.6, 0.85, 0.85, '[]'::jsonb, null, '2026-12-01T14:00:00Z'),
  ('f5555555-5555-4555-8555-555555555776', 'b5555555-5555-4555-8555-555555555111',
   'd5555555-5555-4555-8555-555555555441', 'e5555555-5555-4555-8555-555555555661',
   'a5555555-5555-4555-8555-5555555555b2', 'ticket', 'AUTH-5', 'h5b', 'met', 'block',
   0.9, 0.85, 0.85, '[]'::jsonb, null, '2026-12-02T14:00:00Z'),
  ('f5555555-5555-4555-8555-555555555777', 'b5555555-5555-4555-8555-555555555111',
   'd5555555-5555-4555-8555-555555555441', 'e5555555-5555-4555-8555-555555555661',
   'a5555555-5555-4555-8555-5555555555b2', 'ticket', 'AUTH-6', 'h6', 'missed', 'block',
   0.5, 0.85, 0.85, '[]'::jsonb, null, '2026-12-01T15:00:00Z');

set local role authenticated;

do $$
declare
    t_tenant constant uuid := 'b5555555-5555-4555-8555-555555555111';
    r1 constant uuid := 'f5555555-5555-4555-8555-555555555771';
    r2 constant uuid := 'f5555555-5555-4555-8555-555555555772';
    r3 constant uuid := 'f5555555-5555-4555-8555-555555555773';
    r4 constant uuid := 'f5555555-5555-4555-8555-555555555774';
    r6 constant uuid := 'f5555555-5555-4555-8555-555555555777';
    alice constant text := 'aa555555-0000-4000-8000-0000000000a1';
    bob   constant text := 'aa555555-0000-4000-8000-0000000000b2';
    carol constant text := 'aa555555-0000-4000-8000-0000000000c3';
    dave  constant text := 'aa555555-0000-4000-8000-0000000000d4';
    got text; n int;
begin
    -- the_queue_below_lead_is_refused: bob (maintainer) gets refused.
    perform set_config('request.jwt.claims', json_build_object('sub', bob)::text, true);
    begin
        perform dojo.targets_needing_acceptance(t_tenant);
        raise exception 'the_queue_below_lead_is_refused';
    exception when insufficient_privilege then null;
    end;
    -- a_maintainer_cannot_accept.
    begin
        perform dojo.target_deviation_accept(r6, 'ship it');
        raise exception 'a_maintainer_cannot_accept';
    exception when insufficient_privilege then null;
    end;
    -- a_viewer_cannot_accept.
    perform set_config('request.jwt.claims', json_build_object('sub', carol)::text, true);
    begin
        perform dojo.target_deviation_accept(r6, 'ship it');
        raise exception 'a_viewer_cannot_accept';
    exception when insufficient_privilege then null;
    end;

    -- Dave (lead): empty note refused; warn/met refused.
    perform set_config('request.jwt.claims', json_build_object('sub', dave)::text, true);
    begin
        perform dojo.target_deviation_accept(r6, '   ');
        raise exception 'an_empty_note_is_refused';
    exception when invalid_parameter_value then null;
    end;
    begin
        perform dojo.target_deviation_accept(r2, 'fine');
        raise exception 'a_warn_miss_cannot_be_accepted';
    exception when invalid_parameter_value then null;
    end;
    begin
        perform dojo.target_deviation_accept(r3, 'fine');
        raise exception 'a_met_result_cannot_be_accepted';
    exception when invalid_parameter_value then null;
    end;

    -- a_lead_accepts_a_blocking_miss_with_a_note; the_draft_names_the_fix_items.
    perform dojo.target_deviation_accept(r1, 'Legacy auth is being deleted next sprint');
    -- Read back as bob (the result's principal — own-result branch).
    perform set_config('request.jwt.claims', json_build_object('sub', bob)::text, true);
    select follow_up_body into got from dojo.target_acceptances where result_id = r1;
    perform set_config('request.jwt.claims', json_build_object('sub', dave)::text, true);
    if got is null or got not like '%auth/login.ts%' then
        raise exception 'the_draft_names_the_fix_items: body [%]', coalesce(got, '');
    end if;
    -- accepting_twice_is_409.
    begin
        perform dojo.target_deviation_accept(r1, 'again');
        raise exception 'accepting_twice_is_409';
    exception when unique_violation then null;
    end;

    -- an_admin_accepts.
    perform set_config('request.jwt.claims', json_build_object('sub', alice)::text, true);
    perform dojo.target_deviation_accept(r4, 'admin call');

    -- a_repush_keeps_the_acceptance: bob refiles R1's head.
    perform set_config('request.jwt.claims', json_build_object('sub', bob)::text, true);
    perform dojo.target_results_file(jsonb_build_array(jsonb_build_object(
        'repository_id', 'd5555555-5555-4555-8555-555555555441',
        'target_id', 'e5555555-5555-4555-8555-555555555661',
        'subject_kind', 'ticket', 'subject_key', 'AUTH-1', 'head_sha', 'h1',
        'verdict', 'missed', 'mode', 'block', 'reading', 0.77,
        'threshold', 0.85, 'effective_threshold', 0.85,
        'fix_items', jsonb_build_array(jsonb_build_object('identity', 'auth/login.ts', 'location', 'auth/login.ts')))));
    select count(*) into n from dojo.target_acceptances where result_id = r1;
    if n <> 1 then raise exception 'a_repush_keeps_the_acceptance: % acceptances', n; end if;

    -- Queue: only R6 stands (R1/R4 accepted, R5 cleared by later met,
    -- R2 warn, R3 met).
    perform set_config('request.jwt.claims', json_build_object('sub', dave)::text, true);
    select string_agg(subject_key, ',' order by subject_key) into got
      from dojo.targets_needing_acceptance(t_tenant);
    if got is distinct from 'AUTH-6' then
        raise exception 'the_queue_lists_only_standing_block_misses / a_later_met_clears_the_queue / a_warn_or_off_never_enters_the_queue: saw [%]', coalesce(got, '');
    end if;

    -- Follow-up recording: lead files it; maintainer refused; bad state refused.
    perform dojo.target_follow_up_record(r1, 'filed', 'AUTH-99');
    perform set_config('request.jwt.claims', json_build_object('sub', bob)::text, true);
    select follow_up_state || ':' || follow_up_key into got
      from dojo.target_acceptances where result_id = r1;
    if got is distinct from 'filed:AUTH-99' then raise exception 'follow-up filed not recorded: %', coalesce(got, '<null>'); end if;
    begin
        perform dojo.target_follow_up_record(r1, 'written-ish', null);
        raise exception 'a_bad_follow_up_state_is_refused';
    exception when invalid_parameter_value then null;
    end;
    perform set_config('request.jwt.claims', json_build_object('sub', bob)::text, true);
    begin
        perform dojo.target_follow_up_record(r1, 'written', 'X-1');
        raise exception 'follow-up recording below lead is refused';
    exception when insufficient_privilege then null;
    end;
end $$;

rollback;
