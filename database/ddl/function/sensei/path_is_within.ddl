set search_path to sensei, extensions;

-- The ONE containment test for absolute paths (#34): is `p_path` the folder
-- `p_ancestor` itself, or somewhere below it?
--
-- Both sides are compared in canonical_path() form, so a Windows cwd matches
-- its repo whatever its separator or drive-letter case. The ancestor's trailing
-- separator is dropped before the boundary `/` is added, so a repo at a drive
-- root (`D:\`) owns `D:\x` and `app/` owns `app/src`. starts_with() rather than
-- LIKE: in LIKE, `\` is the escape character and `_` a wildcard, so a repo named
-- `next_js_app` would match `nextXjsXapp`.
--
-- IMMUTABLE, one expression, no FROM and no `set search_path`, so Postgres
-- inlines it into repo_anchor_for, which runs it per anchor per row.
drop function if exists path_is_within(text, text) cascade;

create or replace function path_is_within(p_path text, p_ancestor text)
returns boolean
language sql
immutable
parallel safe
as $$
  select sensei.canonical_path(p_path) = sensei.canonical_path(p_ancestor)
      or starts_with(sensei.canonical_path(p_path),
                     rtrim(sensei.canonical_path(p_ancestor), '/') || '/');
$$;

comment on function path_is_within is
'True when p_path is p_ancestor or lies below it, comparing canonical_path() of
both sides (separator- and drive-case-insensitive, underscore-safe, trailing
separator tolerant). The ONE path-containment rule for the path resolvers.';
