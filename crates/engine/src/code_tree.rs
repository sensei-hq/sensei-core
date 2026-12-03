//! The hierarchy tree (spec 7.2) built from flat folder and node rows: folders,
//! then the files, symbols and sections each holds. Pure over its inputs, so the
//! API's `/tree` and the indexer's end-to-end test build the same tree.

/// Recursively build a node subtree from a `parent_id → children` index (7.2).
/// Depth is bounded by the graph (file→class→method, doc→H1→H2→H3).
fn build_node_subtree(
    idx: usize,
    nodes: &[serde_json::Value],
    node_children: &std::collections::HashMap<String, Vec<usize>>,
) -> serde_json::Value {
    let n = &nodes[idx];
    let children: Vec<serde_json::Value> = n["id"]
        .as_str()
        .and_then(|id| node_children.get(id))
        .into_iter()
        .flatten()
        .map(|&c| build_node_subtree(c, nodes, node_children))
        .collect();
    serde_json::json!({
        "id": n["id"], "name": n["name"], "kind": n["kind"],
        "line_start": n["line_start"], "children": children,
    })
}

/// Recursively build a folder subtree: nested subfolders + this folder's
/// root-level node subtrees (7.2).
#[allow(clippy::too_many_arguments)]
fn build_folder_subtree(
    idx: usize,
    folders: &[serde_json::Value],
    nodes: &[serde_json::Value],
    folder_children: &std::collections::HashMap<String, Vec<usize>>,
    root_nodes_by_folder: &std::collections::HashMap<String, Vec<usize>>,
    node_children: &std::collections::HashMap<String, Vec<usize>>,
) -> serde_json::Value {
    let f = &folders[idx];
    let id = f["id"].as_str().unwrap_or("");
    let child_folders: Vec<serde_json::Value> = folder_children
        .get(id)
        .into_iter()
        .flatten()
        .map(|&c| {
            build_folder_subtree(
                c,
                folders,
                nodes,
                folder_children,
                root_nodes_by_folder,
                node_children,
            )
        })
        .collect();
    let folder_nodes: Vec<serde_json::Value> = root_nodes_by_folder
        .get(id)
        .into_iter()
        .flatten()
        .map(|&ni| build_node_subtree(ni, nodes, node_children))
        .collect();
    serde_json::json!({
        "id": f["id"], "name": f["name"], "kind": f["kind"], "role": f["role"],
        "folders": child_folders, "nodes": folder_nodes,
    })
}

/// Assemble the hierarchy tree (7.2) from flat folder + node rows. Pure over its
/// inputs so it's unit-testable without a DB. A node whose `parent_id` falls
/// outside the scoped set (or is NULL) becomes a root node of its folder — never
/// silently dropped. A folder whose `parent_id` is outside the scoped set is a
/// root of the tree.
pub fn build_tree(folders: &[serde_json::Value], nodes: &[serde_json::Value]) -> serde_json::Value {
    use std::collections::{HashMap, HashSet};

    let node_ids: HashSet<&str> = nodes.iter().filter_map(|n| n["id"].as_str()).collect();
    let mut node_children: HashMap<String, Vec<usize>> = HashMap::new();
    let mut root_nodes_by_folder: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, n) in nodes.iter().enumerate() {
        match n["parent_id"].as_str() {
            Some(pid) if node_ids.contains(pid) => {
                node_children.entry(pid.to_string()).or_default().push(i)
            }
            _ => {
                let fid = n["folder_id"].as_str().unwrap_or("").to_string();
                root_nodes_by_folder.entry(fid).or_default().push(i);
            }
        }
    }

    let folder_ids: HashSet<&str> = folders.iter().filter_map(|f| f["id"].as_str()).collect();
    let mut folder_children: HashMap<String, Vec<usize>> = HashMap::new();
    let mut root_folders: Vec<usize> = Vec::new();
    for (i, f) in folders.iter().enumerate() {
        match f["parent_id"].as_str() {
            Some(pid) if folder_ids.contains(pid) => {
                folder_children.entry(pid.to_string()).or_default().push(i)
            }
            _ => root_folders.push(i),
        }
    }

    let tree: Vec<serde_json::Value> = root_folders
        .iter()
        .map(|&i| {
            build_folder_subtree(
                i,
                folders,
                nodes,
                &folder_children,
                &root_nodes_by_folder,
                &node_children,
            )
        })
        .collect();
    serde_json::json!({ "tree": tree })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn build_tree_nests_folders_files_symbols_and_sections() {
        // 7.2: folder tree (kind/role) → file → class → method; doc → section tree.
        // fol_root (git) contains fol_pkg (workspace_member); the root folder owns
        // the file/doc nodes; a class has a method child; a doc has a section child.
        let folders = vec![
            json!({"id":"fol_root","name":"repo","kind":"git","role":null,"parent_id":null}),
            json!({"id":"fol_pkg","name":"pkg","kind":"module","role":"library","parent_id":"fol_root"}),
        ];
        let nodes = vec![
            // A code file with a class → method (parent_id chain).
            json!({"id":"n_file","name":"lib.rs","kind":"file","parent_id":null,"line_start":1,"folder_id":"fol_root"}),
            json!({"id":"n_class","name":"Widget","kind":"class","parent_id":"n_file","line_start":2,"folder_id":"fol_root"}),
            json!({"id":"n_method","name":"render","kind":"method","parent_id":"n_class","line_start":3,"folder_id":"fol_root"}),
            // A doc file with a section.
            json!({"id":"n_doc","name":"design.md","kind":"doc","parent_id":null,"line_start":1,"folder_id":"fol_root"}),
            json!({"id":"n_sec","name":"Overview","kind":"section","parent_id":"n_doc","line_start":3,"folder_id":"fol_root"}),
        ];
        let tree = build_tree(&folders, &nodes);
        let roots = tree["tree"].as_array().unwrap();
        assert_eq!(roots.len(), 1, "one root folder (fol_root); fol_pkg nests under it");
        let root = &roots[0];
        assert_eq!(root["kind"], "git");
        // subfolder nested by parent_id, carrying kind + role.
        let subs = root["folders"].as_array().unwrap();
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0]["kind"], "module");
        assert_eq!(subs[0]["role"], "library");
        // the file + doc are root-level nodes of fol_root.
        let fnodes = root["nodes"].as_array().unwrap();
        let file = fnodes.iter().find(|n| n["name"] == "lib.rs").unwrap();
        let class =
            file["children"].as_array().unwrap().iter().find(|n| n["name"] == "Widget").unwrap();
        assert_eq!(class["kind"], "class");
        let method = class["children"].as_array().unwrap()[0].clone();
        assert_eq!(method["name"], "render");
        assert_eq!(method["kind"], "method");
        let doc = fnodes.iter().find(|n| n["name"] == "design.md").unwrap();
        assert_eq!(doc["children"].as_array().unwrap()[0]["name"], "Overview");
    }

    #[test]
    fn build_tree_keeps_node_with_out_of_scope_parent_as_root() {
        // A node whose parent_id isn't in the scoped set is NOT dropped — it
        // becomes a root node of its folder (no silent loss).
        let folders =
            vec![json!({"id":"f","name":"repo","kind":"git","role":null,"parent_id":null})];
        let nodes = vec![
            json!({"id":"orphan","name":"stray","kind":"function","parent_id":"missing","line_start":1,"folder_id":"f"}),
        ];
        let tree = build_tree(&folders, &nodes);
        let fnodes = tree["tree"][0]["nodes"].as_array().unwrap();
        assert_eq!(fnodes.len(), 1, "a node with an out-of-scope parent survives as a folder root");
        assert_eq!(fnodes[0]["name"], "stray");
    }
}
