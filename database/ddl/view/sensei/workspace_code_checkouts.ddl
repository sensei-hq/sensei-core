set search_path to sensei, extensions;

-- THE CHECKOUT ROOTS OF A WORKSPACE'S CODE SCOPE: the folders that own its
-- nodes and edges. Every edge is written against its checkout's root folder
-- (live 2026-12-01: 152 of 152 edge-owning folders are `git`), so a reader that
-- looks edges up per folder drives from here, not from every subfolder.
create or replace view workspace_code_checkouts as
select fp.*
  from sensei.workspace_code_folders fp
  join sensei.folders f
    on f.id = fp.folder_id
   and f.kind in ('git'::sensei.folder_kind, 'standalone'::sensei.folder_kind);

comment on view workspace_code_checkouts is
'The checkout roots among a workspace''s code folders (`workspace_code_folders` where `folders.kind` is git or standalone): the folders edges and nodes are written against. structure_edges and component_zones look edges up per folder; driven from all 804 folders of sensei, 803 lookups found nothing and the planner, estimating 17,279 edges per folder, hash-joined all 943,000 nodes (24 s cold). Driven from here: one lookup, index joins, 1.3 s, same rows. The invariant is guarded by a test (every edge belongs to a checkout root).';
