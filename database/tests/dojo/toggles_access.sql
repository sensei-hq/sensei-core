-- Who reads release toggles (#549): every authenticated session reads the
-- global defaults and its own tenant's overrides; product scope is never
-- session-writable (writes go through service_role admin tooling).
--
-- WHAT BREAKS THIS TEST: a read policy narrower than all-members/global;
-- any write grant on either table.
begin;

insert into dojo.principals (id, auth_user_id, display_name) values
  ('a0000000-0000-4000-8000-0000000000f1', 'a1000000-0000-4000-8000-0000000000f1', 'zoe'),
  ('a0000000-0000-4000-8000-0000000000f2', 'a1000000-0000-4000-8000-0000000000f2', 'max');

insert into dojo.tenants (id, key, origin, slug, name, dojo_url) values
  ('b0000000-0000-4000-8000-0000000000fa', 'organization/ztest-tog-t', 'organization',
   'ztest-tog-t', 'toggles fixture T', 'dojo.sensei-hq.org/organization/ztest-tog-t'),
  ('b0000000-0000-4000-8000-0000000000fb', 'organization/ztest-tog-u', 'organization',
   'ztest-tog-u', 'toggles fixture U', 'dojo.sensei-hq.org/organization/ztest-tog-u');

insert into dojo.memberships (tenant_id, user_id, role, kind, authenticated_via) values
  ('b0000000-0000-4000-8000-0000000000fa', 'a0000000-0000-4000-8000-0000000000f1', 'contributor', 'employer', 'github_oauth'),
  ('b0000000-0000-4000-8000-0000000000fb', 'a0000000-0000-4000-8000-0000000000f2', 'admin', 'employer', 'github_oauth');

insert into dojo.feature_toggles (module, state, reason) values
  ('ztest-module', 'off', 'triage fixture');

insert into dojo.tenant_feature_toggles (tenant_id, module, state, reason) values
  ('b0000000-0000-4000-8000-0000000000fa', 'ztest-module', 'on', 'early access'),
  ('b0000000-0000-4000-8000-0000000000fb', 'ztest-module', 'off', 'held back');

set local role authenticated;

do $$
declare
    got text;
begin
    -- A contributor reads the global defaults.
    perform set_config('request.jwt.claims', '{"sub":"a1000000-0000-4000-8000-0000000000f1"}', true);
    select coalesce(string_agg(state, ','), '') into got
      from dojo.feature_toggles where module = 'ztest-module';
    if got is distinct from 'off' then
        raise exception 'feature_toggles RLS: zoe should see [off], saw [%]', got;
    end if;

    -- Each tenant sees only its own override row.
    select coalesce(string_agg(state, ','), '') into got
      from dojo.tenant_feature_toggles where module = 'ztest-module';
    if got is distinct from 'on' then
        raise exception 'tenant_feature_toggles RLS: zoe should see [on], saw [%]', got;
    end if;
    perform set_config('request.jwt.claims', '{"sub":"a1000000-0000-4000-8000-0000000000f2"}', true);
    select coalesce(string_agg(state, ','), '') into got
      from dojo.tenant_feature_toggles where module = 'ztest-module';
    if got is distinct from 'off' then
        raise exception 'tenant_feature_toggles RLS: max should see [off], saw [%]', got;
    end if;

    -- Nobody flips product scope from a session.
    begin
        update dojo.feature_toggles set state = 'on' where module = 'ztest-module';
        raise exception 'feature_toggles: a session flipped a default';
    exception when insufficient_privilege then
        if sqlerrm like '%row-level security%' then raise exception 'feature_toggles: writes must be refused by the grant'; end if;
    end;
    begin
        update dojo.tenant_feature_toggles set state = 'on' where module = 'ztest-module';
        raise exception 'tenant_feature_toggles: a session flipped an override';
    exception when insufficient_privilege then
        if sqlerrm like '%row-level security%' then raise exception 'tenant_feature_toggles: writes must be refused by the grant'; end if;
    end;
end $$;

rollback;
