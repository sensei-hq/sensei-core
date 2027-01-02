set search_path to activity, sensei, extensions;

-- Materialised person skill profiles (B4b, spec skill-capability doc 02/04):
-- one derived row per (git identity subject, workspace), holding the
-- exported profile JSON — facet levels, coverage badges, counts and
-- session refs ONLY. Transcript prose, prompts and evidence quotes never
-- enter this table: they stay in the local session/evidence rows, and
-- this table is the only profile artifact the sync path may read (and
-- only when the person's sharing stance is `derived` or higher).
-- Recomputed from activity.sessions + session_facets on demand (B4a
-- aggregation in the engine); a row here is a cache of that derivation
-- stamped with its generation time, never a second source of truth.
create table if not exists activity.person_profiles (
    subject      text        not null                  -- profile owner: 'git:<email>' subject (doc 02 export format)
  , workspace_id uuid        not null references sensei.workspaces(id) on delete cascade
  , profile      jsonb       not null                  -- doc-02 export shape: facets/outcomes/friction_top/generated_at
  , generated_at timestamptz not null default now()   -- when this derivation was computed (mirrors profile.generated_at)
  , created_at   timestamptz not null default now()
  , updated_at   timestamptz not null default now()
  , primary key (workspace_id, subject)   -- workspace first: covers the cascading FK index
);

comment on table activity.person_profiles is
'Materialised person skill profiles (B4b): one derived row per (subject, workspace). Derived rows carry facet levels, badges, counts and session refs only — no transcript prose, prompts, evidence quotes or repo contents. Sync (the only consumer outside the machine) is gated on the sharing stance resolving to derived; below that the row stays local and scoring is unaffected.';
comment on column activity.person_profiles.subject is
'The profile subject in doc-02 export form: git:<email>, resolved from the workspace git identity (get_user_for_workspace). Keyed with workspace_id because episodes aggregate per workspace.';
comment on column activity.person_profiles.workspace_id is
'The workspace whose scored sessions this profile was aggregated from (skill_episodes). Cascades: a deleted workspace takes its derived rows with it.';
comment on column activity.person_profiles.profile is
'The doc-02 export JSON (subject, window_days, facets with level/badge/episodes/stages/recency/evidence refs/opportunity, outcomes, friction_top, generated_at). Evidence entries are session refs only.';
comment on column activity.person_profiles.generated_at is
'When this derivation was computed. The profile expires under the dojo retention policy once synced; locally, a newer save simply replaces the row.';
