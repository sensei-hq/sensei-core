set search_path to dojo, extensions;

create table if not exists dojo.tenant_feature_toggles
( id                uuid        not null default gen_random_uuid()
, tenant_id         uuid        not null references dojo.tenants(id) on delete cascade
, module            text        not null
, state             text        not null
, expires_at        timestamptz
, reason            text
, created_at        timestamptz not null default now()
, updated_at        timestamptz not null default now()
, constraint tenant_feature_toggles_pkey primary key (id)
, constraint tenant_feature_toggles_tenant_module_unique unique (tenant_id, module)
, constraint tenant_feature_toggles_state_check check (state in ('on', 'off'))
);

create index if not exists tenant_feature_toggles_tenant_idx
    on dojo.tenant_feature_toggles(tenant_id);

comment on table dojo.tenant_feature_toggles
     is 'Per-tenant toggle overrides (#549): early access for trusted clients. A row beats the global default while unexpired; expiry reverts silently (readers filter expires_at). Pushed to enrolled daemons as a signed overrides blob. Writes are service_role only.';
comment on column dojo.tenant_feature_toggles.expires_at
     is 'Null = no expiry (rare; prefer explicit windows). Expired rows are ignored by readers, never deleted (audit).';
