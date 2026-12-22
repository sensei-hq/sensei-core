-- The path rules every stored-path comparison goes through (#34, #39):
-- canonical_path, path_is_within, path_is_below, path_is_absolute.
--
-- WHAT BREAKS THIS TEST: a Windows path (backslashes, a lowercase drive, UNC)
-- not matching its folder; `_` read as a wildcard; a folder counted as below
-- itself; a sibling sharing a prefix (`app2` beside `app`) counted as inside; a
-- POSIX `\` (a filename character) rewritten; a Windows path called relative.

begin;

do $$
declare
    r record;
begin
    for r in select * from (values
        -- path, ancestor, within, below
        ('D:\src\app\pkg',    'D:\src\app',   true,  true),
        ('d:/src/app/pkg',    'D:\src\app',   true,  true),
        ('D:\src\app',        'd:/src/app',   true,  false),
        ('D:\src\app\',       'D:\src\app',   true,  false),
        ('D:\src\app2',       'D:\src\app',   false, false),
        ('Q:\x',              'Q:\',          true,  true),
        ('Q:\',               'Q:\',          true,  false),
        ('\\srv\share\a',     '//srv/share',  true,  true),
        ('/a/next_js/x',      '/a/next_js',   true,  true),
        ('/a/nextXjs/x',      '/a/next_js',   false, false),
        ('/a/b',              '/a/b',         true,  false),
        ('/a/b\c',            '/a/b',         false, false),
        ('/a/bc',             '/a/b',         false, false)
    ) as v(p, a, within, below) loop
        if sensei.path_is_within(r.p, r.a) is distinct from r.within then
            raise exception 'path_is_within(%, %) should be %', r.p, r.a, r.within;
        end if;
        if sensei.path_is_below(r.p, r.a) is distinct from r.below then
            raise exception 'path_is_below(%, %) should be %', r.p, r.a, r.below;
        end if;
    end loop;

    for r in select * from (values
        ('/a/b', true), ('D:\a', true), ('d:/a', true), ('\\srv\s', true),
        ('src/a.rs', false), ('src\a.rs', false), ('D:a', false), ('', false)
    ) as v(p, absolute) loop
        if sensei.path_is_absolute(r.p) is distinct from r.absolute then
            raise exception 'path_is_absolute(%) should be %', r.p, r.absolute;
        end if;
    end loop;
end
$$;

rollback;
