set search_path to sensei, extensions;

-- THE WORKSPACE SCOPE OF THE CODE GRAPH: `folder_workspaces` without the folders
-- of a linked worktree whose main checkout is indexed. One copy of each
-- repository's code per workspace — the main checkout's — as code reads already
-- scope it (`folder_ids_for_workspace`); every code-graph view drives from here.
-- Repository-level reads (metrics, libraries, drift) stay on `folder_workspaces`.
create or replace view workspace_code_folders as
select fw.*
  from sensei.folder_workspaces fw
 where not exists (
         select 1 from sensei.linked_worktree_folders l where l.folder_id = fw.folder_id
       );

comment on view workspace_code_folders is
'The folders whose code a workspace reads: `folder_workspaces` minus every folder of a linked worktree whose main checkout is indexed (`linked_worktree_folders`). A worktree with no indexed main checkout stays, since it is the only copy. Every code-graph view (graph_nodes, symbols, call_graph, structure_*, module_edges, file_tags, doc_coverage, graph_placement, component_zones, resolution_quality) drives from this, so a workspace diagram draws each symbol once (live 2026-12-01: three checkouts of sensei drawn together). Part of openspec/changes/add-worktree-overlay-index (design D7).';
