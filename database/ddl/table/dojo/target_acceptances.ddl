set search_path to dojo, extensions;

-- A lead's accepted deviation on one pushed result (TG6, #116). A
-- separate table so a re-push of the result (TG4 upsert) never erases
-- an acceptance. The follow-up ticket draft lives here: always
-- drafted, filed by hand or written by a workspace writer.
create table if not exists dojo.target_acceptances (
  result_id       uuid        primary key references dojo.target_results(id) on delete cascade
, tenant_id       uuid        not null references dojo.tenants(id) on delete cascade
, accepted_by     uuid        not null references dojo.principals(id) on delete cascade
, accepted_at     timestamptz not null default now()
, note            text        not null check (length(btrim(note)) > 0)
, follow_up_title text        not null
, follow_up_body  text        not null
, follow_up_state text        not null default 'drafted'
                    check (follow_up_state in ('drafted','filed','written'))
, follow_up_key   text
);

alter table dojo.target_acceptances enable row level security;

comment on table target_acceptances is
'Accepted blocking misses with their follow-up draft (TG6): lead+ only, note required. Keyed by result so a result re-push never erases the acceptance; written state lands only through target_follow_up_record once a workspace writer exists.';
