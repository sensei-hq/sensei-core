-- `dojo.my_suggested_groups()` — the caller's group suggestions (#19 2.3):
-- repositories of ONE forge owner that the caller actively worked in
-- (user-scoped metric rows inside 90 days), at least two of them, none
-- already placed in a dōjō workspace. One row per (owner, tenant).
--
-- Fixture: pia works in acme/api (5d), acme/web (40d), acme/placed (1d,
-- already in a workspace) and acme/stale (200d — outside the window);
-- quinn works in beta/one (1d) and beta/two (2d). Pia must be offered
-- exactly {acme: [api, web]}; quinn exactly {beta: [one, two]} — each
-- caller sees only their own co-activity, never a colleague's.
--
-- WHAT BREAKS THIS TEST: the owner parse, the 90-day window, the
-- already-placed exclusion, or the principal pin leaking a colleague's
-- activity into the caller's groups.

begin;

insert into dojo.principals (id, auth_user_id, display_name) values
  ('a0000000-0000-4000-8000-000000000a11', 'a1000000-0000-4000-8000-000000000a11', 'pia'),
  ('a0000000-0000-4000-8000-000000000a12', 'a1000000-0000-4000-8000-000000000a12', 'quinn');

insert into dojo.tenants (id, key, origin, slug, name, dojo_url) values
  ('b0000000-0000-4000-8000-000000000a11', 'organization/ztest-suggest', 'organization', 'ztest-suggest', 'Suggest', 'x');

insert into dojo.memberships (tenant_id, user_id, role, kind, authenticated_via) values
  ('b0000000-0000-4000-8000-000000000a11', 'a0000000-0000-4000-8000-000000000a11', 'contributor', 'employer', 'github_oauth'),
  ('b0000000-0000-4000-8000-000000000a11', 'a0000000-0000-4000-8000-000000000a12', 'contributor', 'employer', 'github_oauth');

insert into dojo.repositories (id, tenant_id, repo_key, name, provider) values
  ('90000000-0000-4000-8000-000000000a01', 'b0000000-0000-4000-8000-000000000a11', 'github.com/acme/api',    'api',    'github'),
  ('90000000-0000-4000-8000-000000000a02', 'b0000000-0000-4000-8000-000000000a11', 'github.com/acme/web',    'web',    'github'),
  ('90000000-0000-4000-8000-000000000a03', 'b0000000-0000-4000-8000-000000000a11', 'github.com/acme/placed', 'placed', 'github'),
  ('90000000-0000-4000-8000-000000000a04', 'b0000000-0000-4000-8000-000000000a11', 'github.com/acme/stale',  'stale',  'github'),
  ('90000000-0000-4000-8000-000000000a05', 'b0000000-0000-4000-8000-000000000a11', 'github.com/beta/one',    'one',    'github'),
  ('90000000-0000-4000-8000-000000000a06', 'b0000000-0000-4000-8000-000000000a11', 'github.com/beta/two',    'two',    'github');

insert into dojo.workspaces (id, tenant_id, slug, name) values
  ('70000000-0000-4000-8000-000000000a11', 'b0000000-0000-4000-8000-000000000a11', 'ztest-placed', 'Placed');

insert into dojo.repositories_in_workspaces (workspace_id, repository_id, tenant_id) values
  ('70000000-0000-4000-8000-000000000a11', '90000000-0000-4000-8000-000000000a03', 'b0000000-0000-4000-8000-000000000a11');

insert into dojo.repository_metrics (tenant_id, repository_id, metric_id, scope, principal_id, computed_on, value, props)
select 'b0000000-0000-4000-8000-000000000a11'::uuid, v.repo::uuid, m.id, 'user', v.who::uuid,
       current_date - v.ago, 1, '{}'::jsonb
  from (values
    ('90000000-0000-4000-8000-000000000a01', 'a0000000-0000-4000-8000-000000000a11', 5),
    ('90000000-0000-4000-8000-000000000a02', 'a0000000-0000-4000-8000-000000000a11', 40),
    ('90000000-0000-4000-8000-000000000a03', 'a0000000-0000-4000-8000-000000000a11', 1),
    ('90000000-0000-4000-8000-000000000a04', 'a0000000-0000-4000-8000-000000000a11', 200),
    ('90000000-0000-4000-8000-000000000a05', 'a0000000-0000-4000-8000-000000000a11', 3),
    ('90000000-0000-4000-8000-000000000a05', 'a0000000-0000-4000-8000-000000000a12', 1),
    ('90000000-0000-4000-8000-000000000a06', 'a0000000-0000-4000-8000-000000000a12', 2)
  ) as v(repo, who, ago)
 cross join (select id from dojo.metric_catalogue order by key limit 1) m;

set local role authenticated;
select set_config('request.jwt.claims', '{"sub":"a1000000-0000-4000-8000-000000000a11"}', true);

do $$
declare
    got text;
    n int;
begin
    select string_agg(owner || '=' || array_to_string(repo_keys, ','), ';' order by owner)
      into got
      from dojo.my_suggested_groups();
    if got is distinct from 'acme=github.com/acme/api,github.com/acme/web' then
        raise exception 'pia suggestions [%], expected [acme=github.com/acme/api,github.com/acme/web]', got;
    end if;

    select count(*) into n
      from dojo.my_suggested_groups()
     where 2 <> active_repos;
    if n <> 0 then
        raise exception 'pia has a suggestion whose active_repos is not 2';
    end if;
end $$;

select set_config('request.jwt.claims', '{"sub":"a1000000-0000-4000-8000-000000000a12"}', true);

do $$
declare
    got text;
begin
    select string_agg(owner || '=' || array_to_string(repo_keys, ','), ';' order by owner)
      into got
      from dojo.my_suggested_groups();
    if got is distinct from 'beta=github.com/beta/one,github.com/beta/two' then
        raise exception 'quinn suggestions [%], expected [beta=github.com/beta/one,github.com/beta/two]', got;
    end if;
end $$;

reset role;
rollback;
