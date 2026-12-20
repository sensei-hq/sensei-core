set search_path to sensei, extensions;

-- The ONE rule for comparing two absolute paths across operating systems (#34).
--
-- A Windows folder is stored as `D:\src\app` and a hook may report its cwd as
-- `D:\src\app\backend`, `D:/src/app/backend` or `d:\src\app\backend`. Every
-- path resolver (repo_anchor_for, find_folder_for_path, repo_root_for_path)
-- tests containment with path_is_within, which compares canonical_path() of
-- BOTH sides, so the separator and the drive
-- letter's case stop mattering. Stored paths are left as written: the scanner
-- and every exact-match lookup keep using the native form.
--
-- The rule, for a Windows-shaped path only (a drive `X:` or a UNC `\\server`):
-- every `\` becomes `/` and the drive letter is uppercased. Any other path is
-- POSIX, where `\` is a legal filename character, so it comes back unchanged.
-- Containment ("is this path under that one") is path_is_within's job.
--
-- IMMUTABLE, a single expression, and no `set search_path` clause, so Postgres
-- inlines it: repo_anchor_for applies it to every anchor, per row, inside
-- set-based reconciles.
drop function if exists canonical_path(text) cascade;

create or replace function canonical_path(p_path text)
returns text
language sql
immutable
parallel safe
as $$
  select case
           when p_path ~ '^[A-Za-z]:' then upper(left(p_path, 1)) || replace(substr(p_path, 2), '\', '/')
           when p_path ~ '^[\\/]{2}' then replace(p_path, '\', '/')
           else p_path
         end;
$$;

comment on function canonical_path is
'Canonical form of an absolute path for comparison: for a Windows drive or UNC
path, backslashes become forward slashes and the drive letter is uppercased.
POSIX paths are unchanged. The ONE owner of the rule; path_is_within compares
canonical_path() of both sides. NULL in, NULL out.';
