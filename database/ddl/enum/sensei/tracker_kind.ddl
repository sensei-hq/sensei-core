set search_path to sensei, extensions;

-- Which issue tracker a connection speaks to. One value per registered adapter
-- (`crate::tracker::adapters()`); a value with no adapter is a bug, not data.
create type tracker_kind as enum (
  'jira'      -- Jira Cloud (Agile REST)
, 'gitlab'    -- gitlab.com and self-managed, Free/CE up (REST v4)
, 'github'    -- github.com Projects (v2), GraphQL (tracker-github, D92)
, 'linear'    -- Linear (GraphQL), sensei-core#107
);

comment on type tracker_kind is
'The issue tracker a sensei.trackers row connects to. Mirrors the adapter registry in crate::tracker; add a value only together with its adapter.';
