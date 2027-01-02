set search_path to sensei, extensions;

-- The verdict on one evaluated target (TG4, #114). `not_measured` is a
-- first-class outcome with a reason code — never a silent absence.
create type target_verdict as enum (
    'met'
  , 'missed'
  , 'not_measured'
);
