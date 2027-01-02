set search_path to sensei, extensions;

-- Where a recorded production deployment came from (#108 D-1). Enumerated
-- so a retired source cannot leave rows nothing reads.
create type deployment_source as enum (
    'github_actions'
  , 'azure_pipelines'
  , 'tags'
);
