set search_path to sensei, extensions;

-- The strict form of path_is_within (#39): is `p_path` somewhere BELOW the
-- folder `p_ancestor`, and not that folder itself?
--
-- Same comparison as path_is_within: canonical_path() of both sides, so a
-- Windows path matches whatever its separator or drive-letter case, and
-- starts_with() rather than LIKE, so `_` is a character. Trailing separators
-- are dropped on both sides first, so `D:\` is not below `D:\` and `app/` is
-- not below `app`.
--
-- IMMUTABLE, one expression, no FROM and no `set search_path`, so Postgres
-- inlines it into the queries that run it per row.
create or replace function path_is_below(p_path text, p_ancestor text)
returns boolean
language sql
immutable
parallel safe
as $$
  select rtrim(sensei.canonical_path(p_path), '/') <> rtrim(sensei.canonical_path(p_ancestor), '/')
     and starts_with(sensei.canonical_path(p_path),
                     rtrim(sensei.canonical_path(p_ancestor), '/') || '/');
$$;

comment on function path_is_below is
'True when p_path lies strictly below p_ancestor (never the folder itself),
comparing canonical_path() of both sides (separator- and drive-case-insensitive,
underscore-safe, trailing separator tolerant). path_is_within is the inclusive
form.';
