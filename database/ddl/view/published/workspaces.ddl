set search_path to published, sensei, extensions;

-- A workspace's identity and name, for add-ons that label what they hold by it.
create or replace view workspaces as
select w.id
     , w.name
  from sensei.workspaces w;

comment on view workspaces is
'Published for add-ons (the host's read contract): each workspace''s id and name. Columns are pinned by published_views_tests.';
