-- Who writes a workspace (#299). A workspace is ONE SHARED item in a dōjō, not a
-- person's row, so nobody writes it directly:
--
--   * the SYNC files it — dojo.file_repository_workspace (see
--     repository_workspace_filing.sql), the only thing that CREATES a workspace.
--
-- WHAT BREAKS THIS TEST: a grant or policy that lets `authenticated` insert or
-- update dojo.workspaces directly.

begin;

insert into dojo.principals (id, auth_user_id, display_name) values
  ('a0000000-0000-4000-8000-000000000161', 'a1000000-0000-4000-8000-000000000161', 'ola'),
  ('a0000000-0000-4000-8000-000000000162', 'a1000000-0000-4000-8000-000000000162', 'bob');
insert into dojo.tenants (id, key, origin, slug, name, dojo_url) values
  ('b0000000-0000-4000-8000-00000000016a', 'organization/ztest-pw-t', 'organization', 'ztest-pw-t', 'T', 'x');
insert into dojo.memberships (tenant_id, user_id, role, kind, authenticated_via) values
  ('b0000000-0000-4000-8000-00000000016a', 'a0000000-0000-4000-8000-000000000161', 'contributor', 'employer', 'github_oauth');
insert into dojo.workspaces (id, tenant_id, slug, name, classification) values
  ('c0000000-0000-4000-8000-000000000161', 'b0000000-0000-4000-8000-00000000016a', 'ztest-pw-sensei', 'sensei', 'company');

set local role authenticated;

do $$
declare
    n   int;
    pr  record;
begin
    perform set_config('request.jwt.claims', '{"sub":"a1000000-0000-4000-8000-000000000161"}', true);

    -- No direct write, for anyone signed in.
    begin
        insert into dojo.workspaces (tenant_id, slug, name)
        values ('b0000000-0000-4000-8000-00000000016a', 'ztest-pw-direct', 'direct');
        raise exception 'workspaces: a direct insert by a signed-in caller was accepted';
    exception when insufficient_privilege then null;
    end;
    begin
        update dojo.workspaces set name = 'renamed' where id = 'c0000000-0000-4000-8000-000000000161';
        get diagnostics n = row_count;
        if n > 0 then raise exception 'workspaces: a direct update by a signed-in caller changed % rows', n; end if;
    exception when insufficient_privilege then null;
    end;

    reset role;
    select name into pr from dojo.workspaces where id = 'c0000000-0000-4000-8000-000000000161';
    if pr.name <> 'sensei' then raise exception 'a direct update renamed the workspace to %', pr.name; end if;
end $$;

rollback;
