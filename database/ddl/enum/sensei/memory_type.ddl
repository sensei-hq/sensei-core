set search_path to sensei, extensions;

-- 'skill' (#569 slice 2, D65): a learned skill is a memory kind, sharing
-- downstream as a principle. Appended, never reordered.
create type memory_type
    as enum ('decision', 'pattern', 'convention', 'preference', 'continuity', 'question', 'skill');
