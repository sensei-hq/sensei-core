set search_path to published, sensei, extensions;

-- Every key a ticket has had (a renamed or moved issue keeps its old ones), for
-- add-ons that match a key a person typed. See published.tracker_tickets.
create or replace view tracker_ticket_keys as
select k.task_id as ticket_id
     , k.key
  from sensei.tracker_task_keys k;

comment on view tracker_ticket_keys is
'Published for add-ons (the host's read contract): every key each ticket has had. Columns are pinned by published_views_tests.';
