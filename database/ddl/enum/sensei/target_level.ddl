set search_path to sensei, extensions;

-- Target rungs, least to most specific (D48). The enum ORDER is the
-- specificity order resolution walks. There is deliberately no team
-- rung (D13): a team owns no targets.
create type target_level as enum ('dojo', 'workspace', 'repository', 'sprint', 'task_type', 'task');
