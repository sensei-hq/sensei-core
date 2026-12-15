set search_path to sensei, extensions;

create table if not exists assistant_auth_transitions (
  id            uuid        primary key default gen_random_uuid()
, surface_kind  text        not null
, surface_id    text        not null
, from_mode     auth_type   not null
, to_mode       auth_type   not null
, actor         text        not null
, reason        text
, created_at    timestamptz not null default now()
, constraint assistant_auth_transitions_surface_kind_check
    check (surface_kind in ('router', 'assistant'))
);

create index if not exists assistant_auth_transitions_surface_idx
    on assistant_auth_transitions (surface_kind, surface_id, created_at);

comment on table assistant_auth_transitions is
'Append-only history of assistant/gateway-router auth-mode transitions
(openspec assistant-auth-modes). Current mode lives in
gateway.routers.authentication_type (routers) and the
assistants.auth_modes config key (assistants); this table records how
it got there. One row per COMMITTED transition, written in the same
transaction as the config flip by the transition service only —
refused and no-op attempts write nothing. No secret values, ever:
modes, actor and an optional reason only.';

comment on column assistant_auth_transitions.id
     is 'Surrogate primary key (UUID).';

comment on column assistant_auth_transitions.surface_kind
     is 'Which surface changed: router (gateway router name) or assistant (CLI assistant id).';

comment on column assistant_auth_transitions.surface_id
     is 'Router name slug (gateway.routers.name) or assistant id (assistants trait id).';

comment on column assistant_auth_transitions.from_mode
     is 'Auth mode before the transition (sensei.auth_type; never none — local routers do not transition).';

comment on column assistant_auth_transitions.to_mode
     is 'Auth mode after the transition. The latest row per surface must agree with current config, else drift is flagged.';

comment on column assistant_auth_transitions.actor
     is 'Who requested the transition: user (explicit CLI/app action). The daemon never transitions on its own.';

comment on column assistant_auth_transitions.reason
     is 'Optional free-text reason supplied with the transition request.';

comment on column assistant_auth_transitions.created_at
     is 'When the transition committed.';
