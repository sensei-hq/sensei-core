set search_path to sensei, extensions;

-- A target's consequence. Resolution takes the strongest applicable
-- mode (block > warn > off); 'off' wins only through an authorised
-- loosening (D80, dojo.target_set step 2b).
create type target_mode as enum ('block', 'warn', 'off');
