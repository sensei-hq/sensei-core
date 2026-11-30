set search_path to dojo, extensions;

create table if not exists dojo.feature_toggles
( id                uuid        not null default gen_random_uuid()
, module            text        not null
, state             text        not null default 'on'
, updated_by        text
, reason            text
, created_at        timestamptz not null default now()
, updated_at        timestamptz not null default now()
, constraint feature_toggles_pkey primary key (id)
, constraint feature_toggles_module_unique unique (module)
, constraint feature_toggles_state_check check (state in ('on', 'off'))
);

comment on table dojo.feature_toggles
     is 'Global release-toggle defaults (#549): one row per module (see the 16-module map in docs/spec/2026-11-29-release-toggles-vouchers.md). Seeded from the release manifest at deploy; per-tenant overrides live in tenant_feature_toggles. Writes are service_role only — no session role may flip product scope.';
comment on column dojo.feature_toggles.module
     is 'Module id (kebab-case, e.g. relay-runs-autonomy). Must match the manifest vocabulary — the dojo reader joins on it.';
comment on column dojo.feature_toggles.state
     is 'on | off. Authoritative for dojo surfaces; the daemon reads its own signed manifest file instead (same vocabulary).';
