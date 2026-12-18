set search_path to sensei, extensions;

-- Dōjō-suggested workspace groups (#19 phase 2.3), fetched by the daemon
-- during its sync pass and decided by the user in the app.
--
-- Detection happens dojo-side (`dojo.my_suggested_groups`): repositories
-- of one forge owner the signed-in person actively worked in during the
-- last 90 days, not already placed in a workspace. Each fetched group
-- lands here as one OPEN proposal keyed by `signature` — a hash of
-- (provider, owner, sorted repo_keys) — so a re-fetch never duplicates
-- a group and a DECIDED group (accepted or dismissed) is never
-- resurrected by a later sync.
--
-- Lifecycle is terminal-state only: open → accepted (with the workspace
-- the user created from it) or open → dismissed. Deciding twice is
-- refused by the store update's status guard, never silently repeated.
create table if not exists workspace_proposals (
  id               uuid        primary key default gen_random_uuid()
, signature        text        not null unique
, owner            text        not null
, provider         text        not null
, repo_keys        jsonb       not null
, active_repos     integer     not null
, last_activity_at timestamptz
, status           text        not null default 'open'
                   check (status in ('open', 'accepted', 'dismissed'))
, workspace_id     uuid        references sensei.workspaces(id) on delete set null
, created_at       timestamptz not null default now()
, updated_at       timestamptz not null default now()
);

create index if not exists workspace_proposals_status_created
    on workspace_proposals (status, created_at desc);

-- Covers the workspace_id FK (on delete set null): the cascading-FK
-- index rule (misc_tests::every_cascading_foreign_key_has_a_covering_index).
create index if not exists workspace_proposals_workspace_id
    on workspace_proposals (workspace_id);

comment on table workspace_proposals is
'Dōjō-suggested workspace groups (#19 2.3): one row per fetched suggestion group, signature-deduped, decided terminally (accepted with its workspace, or dismissed) and never resurrected by a later sync fetch.';
