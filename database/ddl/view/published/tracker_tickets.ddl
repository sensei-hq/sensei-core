set search_path to published, sensei, extensions;

-- The host's read contract for add-ons: a synced tracker ticket.
-- An add-on reads the host's data only through `published` views, never a host
-- table, so the host can reshape its tables without breaking one. A column here is
-- a promise: crates/store/src/pg_store/tests/published_views_tests.rs pins them.
create or replace view tracker_tickets as
select tt.id
     , tt.key
     , tt.summary
     , tt.issue_type
     , tt.removed_at
     , t.workspace_id
     , t.kind::text as tracker_kind
  from sensei.tracker_tasks tt
  join sensei.trackers t on t.id = tt.tracker_id;

comment on view tracker_tickets is
'Published for add-ons (the host's read contract): each synced tracker ticket with its workspace and tracker kind. Columns are pinned by published_views_tests.';
