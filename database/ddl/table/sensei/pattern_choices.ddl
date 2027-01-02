set search_path to sensei, extensions;

create table if not exists pattern_choices (
  id          uuid        primary key default gen_random_uuid()
, workspace_id uuid       not null references sensei.workspaces(id) on delete cascade
, decision_key text       not null
, choice       text       not null
, chosen_at    timestamptz not null default now()
, unique (workspace_id, decision_key)
);

comment on table pattern_choices is
'Architectural-option choices a user has already made (M10, sensei-core#112). Read back at session start so the assistant never re-asks a settled choice; recording a new choice for the same key replaces it (upsert).';

comment on column pattern_choices.decision_key
     is 'Stable key naming the architectural decision (e.g. the pattern family + context it governs).';

comment on column pattern_choices.choice
     is 'The option the user chose, as displayable text.';
