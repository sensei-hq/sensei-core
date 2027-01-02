set search_path to sensei, extensions;

create table if not exists release_gate_results (
  id             uuid        primary key default gen_random_uuid()
, workspace_id   uuid        not null references sensei.workspaces(id) on delete cascade
, release_ref    text        not null default ''
, decision       text        not null
, reasons        jsonb       not null default '[]'
, override_note  text
, evaluated_at   timestamptz not null default now()
);

create index if not exists release_gate_results_workspace_idx
    on release_gate_results(workspace_id, evaluated_at desc);

comment on table release_gate_results is
'Persisted release-gate evaluations (D-4, sensei-core#109): the decision a release got, why, and the maintainer override note when one was given — kept so a blocked release stays blocked-and-named after the fact.';

comment on column release_gate_results.decision
     is 'ready | blocked | warned (engine::dora::GateDecision).';

comment on column release_gate_results.override_note
     is 'Maintainer note that made a blocked release shippable; NULL when no override. Never blank — a blank note overrides nothing.';
