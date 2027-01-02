set search_path to sensei, extensions;

-- How a recorded deployment ended (#108 D-1). 'unknown' for the tag
-- fallback, where a tag proves a release was cut, not that it deployed.
create type deployment_outcome as enum (
    'success'
  , 'failure'
  , 'cancelled'
  , 'unknown'
);
