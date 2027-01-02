set search_path to sensei, extensions;

-- Recorded production deployments (#108 D-1), grain: one forge run (or
-- one release tag under the fallback). Feeds engine::dora keys
-- (DeploymentFrequency, LeadTime, CFR via incident linkage). Readers
-- are read-only against the forge; this table is the only write.
create table if not exists sensei.deployments (
  id                 uuid                  primary key default gen_random_uuid()
, repository_id      uuid                  not null references sensei.repositories(id) on delete cascade
, environment        text                  not null default 'production'
, external_id        text                  not null
, source             sensei.deployment_source not null
, outcome            sensei.deployment_outcome not null default 'unknown'
, commit_sha         text
, commit_at          timestamptz
, deployed_at        timestamptz           not null
, closes_bug_ticket  boolean               not null default false
, tag_derived        boolean               not null default false
, recorded_at        timestamptz           not null default now()
, constraint deployments_one_per_external unique (repository_id, source, external_id)
);

create index if not exists deployments_repo_deployed_idx
    on sensei.deployments (repository_id, deployed_at);

comment on table sensei.deployments is
'Production deployments recorded by read-only forge readers (GitHub Actions, Azure Pipelines) or the release-tag fallback (#108 D-1). Idempotent per (repository, source, external_id); re-sync updates the outcome in place.';

comment on column sensei.deployments.tag_derived
     is 'True when the row came from a git release tag rather than a forge deployment record — DORA readings over tag-derived rows are labelled as such.';
comment on column sensei.deployments.external_id
     is 'The forge run/release id as text; the tag name for the tags fallback.';
