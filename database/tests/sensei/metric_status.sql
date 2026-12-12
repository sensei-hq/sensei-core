-- A repository under no watch root reads `not_watched`, never `behind` (#25).
--
-- `sensei.metric_status` states whether each (repository × metric) should
-- compute and why it is not current. A folderless repository has no scanned
-- checkout on this machine, so its metrics can never compute — `behind`
-- would send the reader to debug the metric group. Watched-ness is
-- `exists (folders.repository_id = repo)`: every folder's root_id FK pins
-- it under a `folders_to_watch` root, and root removal cascades folders.
--
-- WHAT BREAKS THIS TEST: `behind`/`never_computed` winning over
-- `not_watched` for a folderless repo; `deactivated` losing to
-- `not_watched`; the watched repo's precedence changing; the
-- `metric_computation/not_watched` reason row missing or silent.
--
-- Run from database/tests/ (`run.sh`, or psql $SENSEI_DATABASE_URL -f sensei/metric_status.sql).
-- The reason seed is loaded here through the real path (JSONL → staging →
-- proc) and the whole file rolls back.

begin;
set local client_min_messages = warning;

create temp table reason_seed (line text);
\copy reason_seed from '../import/staging/reason_codes.jsonl' with (format csv, quote e'\x01', delimiter e'\x02')
truncate staging.reason_codes;
insert into staging.reason_codes (domain, code, kind, precedence, summary, detail, remedy, actor, modified_at)
  select line::jsonb->>'domain'
       , line::jsonb->>'code'
       , line::jsonb->>'kind'
       , (line::jsonb->>'precedence')::smallint
       , line::jsonb->>'summary'
       , line::jsonb->>'detail'
       , line::jsonb->>'remedy'
       , line::jsonb->>'actor'
       , (line::jsonb->>'modified_at')::timestamptz
    from reason_seed;
call staging.import_reason_codes();

do $$
declare
  root_id    uuid;
  repo_w     uuid;
  repo_u     uuid;
  repo_ud    uuid;
  repo_unw   uuid;
  got        text;
begin
  insert into sensei.folders_to_watch (path, name)
  values ('/zz-b7-fixture-root', 'zz-b7-fixture') returning id into root_id;

  insert into sensei.metrics (key, name, description, family, type, direction, purpose, how_to_read, formula, task_name)
  values ('zz_b7_metric', 'zz_b7_metric', 'fixture metric', 'outcome', 'pct', 'higher_better',
          'fixture purpose', 'fixture how', 'fixture formula', 'zz_b7_task');

  insert into sensei.repositories (name) values ('zz-b7-watched') returning id into repo_w;
  insert into sensei.repositories (name) values ('zz-b7-unwatched') returning id into repo_u;
  insert into sensei.repositories (name) values ('zz-b7-unwatched-deactivated') returning id into repo_ud;
  insert into sensei.repositories (name) values ('zz-b7-unwatched-nowm') returning id into repo_unw;

  insert into sensei.folders (root_id, name, path, abs_path, repository_id)
  values (root_id, 'zz-b7-watched', 'zz-b7-watched', '/zz-b7-fixture-root/zz-b7-watched', repo_w);

  insert into sensei.metric_watermarks (repository_id, metric_group, sealed_through)
  values (repo_w, 'zz_b7_task', current_date - 30),
         (repo_u, 'zz_b7_task', current_date - 30),
         (repo_ud, 'zz_b7_task', current_date - 30);

  insert into sensei.metric_deactivations (repository_id, metric_key)
  values (repo_ud, 'zz_b7_metric');

  -- watched repo: unchanged precedence (old watermark → behind)
  select reason_code into got from sensei.metric_status
   where repository_id = repo_w and metric = 'zz_b7_metric';
  if got is distinct from 'behind' then
    raise exception 'watched repo should read behind, saw %', got;
  end if;

  -- folderless repo: absent input outranks coverage
  select reason_code into got from sensei.metric_status
   where repository_id = repo_u and metric = 'zz_b7_metric';
  if got is distinct from 'not_watched' then
    raise exception 'folderless repo should read not_watched, saw %', got;
  end if;

  -- folderless + deactivated: deliberate choice wins
  select reason_code into got from sensei.metric_status
   where repository_id = repo_ud and metric = 'zz_b7_metric';
  if got is distinct from 'deactivated' then
    raise exception 'deactivated should outrank not_watched, saw %', got;
  end if;

  -- folderless, no watermark: not_watched outranks never_computed
  select reason_code into got from sensei.metric_status
   where repository_id = repo_unw and metric = 'zz_b7_metric';
  if got is distinct from 'not_watched' then
    raise exception 'folderless no-watermark repo should read not_watched, saw %', got;
  end if;

  -- the seeded reason row resolves with remedy (kind='refusal')
  select summary into got from sensei.reason_codes
   where domain = 'metric_computation' and code = 'not_watched';
  if got is null or got = '' then
    raise exception 'not_watched reason row must carry a summary';
  end if;
  if not exists (select 1 from sensei.reason_codes
                  where domain = 'metric_computation' and code = 'not_watched'
                    and kind = 'refusal' and remedy is not null and actor is not null) then
    raise exception 'not_watched reason row must be kind=refusal with remedy+actor';
  end if;
end $$;

rollback;
