set search_path to published, sensei, extensions;

-- Command-approval items for add-ons (Relay inbox, #42): what asked to
-- run, why it escalated, and the decision state — never host internals
-- beyond the argv/cwd the command itself carries.
create or replace view command_approvals as
select a.id
     , a.argv
     , a.cwd
     , a.reason
     , a.status
     , a.decided_by
     , a.created_at
     , a.decided_at
  from sensei.command_approvals a;

comment on view command_approvals is
'Published for add-ons (the host read contract): pending/decided command approvals (#42) an inbox surface adjudicates. Columns are pinned by published_views_tests.';
