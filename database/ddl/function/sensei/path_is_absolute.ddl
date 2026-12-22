set search_path to sensei, extensions;

-- Is `p_path` absolute (#39)? A POSIX path (`/x`), a Windows drive path
-- (`D:\x`, `d:/x`) or a UNC path (`\\srv\share`). A leading `/` alone is the
-- POSIX answer only: on Windows it called every path relative.
--
-- Read through canonical_path(), which owns what a Windows-shaped path is, so
-- this adds no second rule. A drive-relative `D:x` is not absolute.
--
-- IMMUTABLE, one expression, no FROM and no `set search_path`, so Postgres
-- inlines it.
create or replace function path_is_absolute(p_path text)
returns boolean
language sql
immutable
parallel safe
as $$
  select sensei.canonical_path(p_path) ~ '^(/|[A-Z]:/)';
$$;

comment on function path_is_absolute is
'True when p_path is absolute: POSIX (/x), a Windows drive path (D:\x, d:/x) or
UNC (\\srv\share). Reads canonical_path(), the one owner of the Windows rule.';
