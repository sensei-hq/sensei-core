set search_path to published, sensei, extensions;

-- Each local checkout of a known repository: where it is, what kind of folder it is,
-- and the repository it checks out (by its normalized remote).
create or replace view checkouts as
select f.abs_path
     , f.kind::text as kind
     , r.repo_key
  from sensei.folders f
  join sensei.repositories r on r.id = f.repository_id;

comment on view checkouts is
'Published for add-ons (the host's read contract): each local checkout with its folder kind and repository key. Columns are pinned by published_views_tests.';
