set search_path to sensei, extensions;

-- Memory scope ladder (#569 slice 1, D56): global < user < organization <
-- workspace < repository. The user rung is the single local user (implicit,
-- no instance row); organization and repository memories attach via
-- namespace_id to their governance namespace instance. Appended, never
-- reordered — enum order is not compared anywhere (equality only).
create type memory_scope
    as enum ('global', 'workspace', 'stack', 'task_type', 'module',
             'user', 'repository', 'organization');
