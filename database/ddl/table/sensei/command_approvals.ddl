set search_path to sensei, extensions;

-- #42 command-approval items. One row per command an agent asked to run
-- that the workflow command-approval mode escalated instead of allowing
-- outright: the argv + cwd that asked, the reason it escalated, and the
-- human decision once Relay (or any other surface) adjudicates it.
-- Pending rows block nothing by themselves — the requesting task polls
-- or is resumed by the decider; decided rows are the audit record.
create table if not exists command_approvals (
  id          bigserial   primary key
, argv        jsonb       not null                        -- argv array as issued ([program, args...])
, cwd         text                                        -- working directory the command asked for, when any
, reason      text        not null                        -- why it escalated (mode + allowlist miss)
, status      text        not null default 'pending'      -- pending | approved | denied
, decided_by  text                                        -- who/what decided, once decided
, created_at  timestamptz not null default now()
, decided_at  timestamptz
, constraint command_approvals_status_check
    check (status in ('pending', 'approved', 'denied'))
);

create index if not exists command_approvals_status_idx on command_approvals (status, created_at);

comment on table command_approvals is
'Pending command approvals (#42): argv/cwd a workflow action asked to run unattended, escalated under the configured command_approval mode, with the human decision recorded.';
