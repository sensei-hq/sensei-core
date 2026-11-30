set search_path to dojo, extensions;

create table if not exists dojo.plan_modules
( plan   text not null
, module text not null
, constraint plan_modules_pkey primary key (plan, module)
);

comment on table dojo.plan_modules
     is 'Which modules each plan grants (#549). The free tier is the manifest base (no rows); pro unlocks the v1-held modules. Seeded from the release (staging.plan_modules); readers join it with the tenant''s active voucher.';
