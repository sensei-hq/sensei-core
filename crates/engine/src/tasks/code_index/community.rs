use std::collections::HashMap;

/// Run label propagation community detection for a folder.
/// Queries nodes and edges from the database, assigns community IDs,
/// and persists results to inference.communities + nodes.community_id.
///
/// This is the AUTHORITATIVE, deterministic step and the terminal scan barrier's
/// gate: it makes no model calls and writes each community with an honest-empty
/// description. The non-authoritative model-authored descriptions are filled in
/// afterwards, OFF this barrier, by [`enrich_community_descriptions`] — so a slow
/// or failing model can never block a folder from reaching `indexed` (spec W3).
pub async fn detect_communities_for_folder(
    pg: &sensei_store::pg_store::PgStore,
    folder_id: &uuid::Uuid,
) -> Result<u32, String> {
    // Load all nodes for this folder.
    let mut nodes = pg
        .get_nodes_by_folder(folder_id)
        .await
        .map_err(|e| format!("Failed to load nodes: {}", e))?;

    if nodes.is_empty() {
        // Clear any stale communities for a now-empty folder (D4 invariant 5).
        pg.replace_communities_for_folder(folder_id, &[]).await?;
        return Ok(0);
    }

    // D4: order nodes by a STABLE natural key (independent of the random node
    // UUID) so both label propagation and the community-id remap below are
    // deterministic for an identical tree (invariant 2).
    nodes.sort_by_key(natural_key);

    // Build node index: uuid -> position (in natural-key order).
    let mut id_to_idx: HashMap<String, usize> = HashMap::new();
    let mut node_ids: Vec<String> = Vec::with_capacity(nodes.len());
    for (i, node) in nodes.iter().enumerate() {
        let id = node["id"].as_str().unwrap_or("").to_string();
        id_to_idx.insert(id.clone(), i);
        node_ids.push(id);
    }

    let pairs = semantic_pairs(pg, folder_id, &id_to_idx, &nodes).await?;
    let (adjacency, labels) = assign_labels(&nodes, &id_to_idx, &pairs);
    let mut groups: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, &label) in labels.iter().enumerate() {
        groups.entry(label).or_default().push(i);
    }

    // D4 deterministic ids: KEEP EVERY group — singletons now belong to their
    // file community, so every node carries a community_id (invariant 5). Since
    // nodes are natural-key sorted, a community's MIN member index IS its min
    // natural key; rank by it and assign community_id = 1..k, so an identical
    // tree always yields the same ids regardless of raw label values (invariant 2).
    let mut kept: Vec<(usize, Vec<usize>)> = groups
        .into_values()
        .map(|mut members| {
            members.sort_unstable();
            (members[0], members)
        })
        .collect();
    kept.sort_by_key(|(min_idx, _)| *min_idx);

    let mut assignments = Vec::with_capacity(kept.len());
    for (rank, (_min_idx, members)) in kept.iter().enumerate() {
        let member_node_ids: Vec<uuid::Uuid> =
            members.iter().filter_map(|&idx| uuid::Uuid::parse_str(&node_ids[idx]).ok()).collect();
        // D4.5 god nodes: the community's top-5 members by degree (the hubs).
        //
        // Degree is counted from `adjacency`, which this function has already built
        // from every calls/imports/extends/references/implements edge plus parent
        // containment.
        // It used to be read from a `nodes.degree` column that a separate
        // `build_connections` barrier had to populate first — a cache of a
        // `count(*)`, whose only consumer was this loop, running immediately after
        // it. Measured live: 56 of 430,988 rows were stale and 19 were NULL, and
        // that drift produced wrong god nodes in 4 of 76,973 communities.
        //
        // The adjacency count is also the BETTER number here: it spans exactly the
        // semantic + containment edges that formed the community, where the column
        // counted every edge kind plus source-side occurrences of unresolved edges.
        //
        // Rank by degree desc, tie-break on member index asc (== natural key, since
        // nodes are sorted) so the set is deterministic for an unchanged graph.
        let mut by_degree = members.clone();
        by_degree
            .sort_by(|&a, &b| adjacency[b].len().cmp(&adjacency[a].len()).then_with(|| a.cmp(&b)));
        let label = generate_community_label(&nodes, members);
        let god_node_ids: Vec<uuid::Uuid> = by_degree
            .iter()
            .take(5)
            .filter_map(|&idx| uuid::Uuid::parse_str(&node_ids[idx]).ok())
            .collect();
        assignments.push(sensei_store::pg_store::CommunityAssignment {
            community_id: (rank + 1) as i32,
            label,
            member_node_ids,
            god_node_ids,
        });
    }

    // D4 durability: replace the folder's ENTIRE community set in one tx (kills
    // stale rows + orphaned community_ids — invariant 5).
    let community_count = assignments.len() as u32;
    pg.replace_communities_for_folder(folder_id, &assignments).await?;

    tracing::info!(
        "detect_communities: folder {} — {} communities from {} nodes",
        folder_id,
        community_count,
        nodes.len()
    );
    Ok(community_count)
}

/// Stable per-node ordering key so community detection and id assignment are
/// deterministic for an unchanged tree (D4 invariant 2). `parent_id` then `id` are
/// the final tiebreak (must-fix #8): once D5c nests symbols under their type/impl,
/// two symbols can share `(file_path, line_start, kind, name)` under DIFFERENT
/// parents — `parent_id` separates those, and `id` makes the order TOTAL so the
/// result never depends on the DB's unspecified row order for a tied key. Node ids
/// are stable across re-scans (get-or-create by fqn / upsert-then-prune), so this
/// stays deterministic across re-runs of an unchanged graph.
fn natural_key(node: &serde_json::Value) -> (String, i64, String, String, String, String) {
    (
        node["file_path"].as_str().unwrap_or("").to_string(),
        node["line_start"].as_i64().unwrap_or(-1),
        node["kind"].as_str().unwrap_or("").to_string(),
        node["name"].as_str().unwrap_or("").to_string(),
        node["parent_id"].as_str().unwrap_or("").to_string(),
        node["id"].as_str().unwrap_or("").to_string(),
    )
}

/// The edge kinds community detection walks.
///
/// Named so it can be pinned: a typo here does not error, it silently drops a
/// whole edge class from adjacency and quietly changes every community.
///
/// `implements` is here because inheritance is a real structural tie — a
/// subclass belongs with its supertype. Unresolved edges are skipped below, so
/// adding a kind with no resolved rows yet is inert rather than distorting.
/// Whether an edge of this kind, pointing at a node of that kind, is a
/// CODE-STRUCTURE tie for community purposes.
///
/// False only for an import of an EXTERNAL package. Two files that both
/// `import node:fs` are not one module — they share a dependency, not a
/// structure. Admitting those would make one external node a hub: `node:test`
/// alone has 3,365 importers and `java.util.List` 2,641, so resolving external
/// imports would merge thousands of unrelated files into single communities.
///
/// Deliberately narrow. A CALL into a library IS a structural tie — the caller
/// genuinely depends on that code path — and 54,816 such edges already inform
/// adjacency, so widening this to all lib targets would silently drop them.
/// The companion test pins that distinction.
///
/// Landed while measurably INERT: zero import edges point at a lib node today,
/// so this changes nothing now and prevents a regression the moment externals
/// start resolving.
///
/// Keyed on the target's FQN, not its kind. D12 removed `lib_symbol` and
/// `lib_package` from `sensei.node_kind` — kind says WHAT a node is, the FQN's
/// `lib` prefix says WHERE it came from ([`fqn::is_external`]). Left on the kind
/// this would have gone on compiling and silently stopped excluding anything,
/// which for a filter is the worst failure available: no error, and every
/// community quietly different.
fn admits_to_adjacency(edge_kind: &str, target_fqn: Option<&str>) -> bool {
    !(edge_kind == "imports" && target_fqn.is_some_and(sensei_model::languages::fqn::is_external))
}

const COMMUNITY_EDGE_KINDS: &[&str] = &["calls", "imports", "extends", "references", "implements"];

/// The semantic edges community detection runs over, as index pairs: the
/// resolved [`COMMUNITY_EDGE_KINDS`] between two nodes of the folder.
/// `implements` was excluded while it had 0 rows; slice 2 gives it a producer,
/// so it is back in the set.
async fn semantic_pairs(
    pg: &sensei_store::pg_store::PgStore,
    folder_id: &uuid::Uuid,
    id_to_idx: &HashMap<String, usize>,
    nodes: &[serde_json::Value],
) -> Result<Vec<(usize, usize)>, String> {
    let mut pairs = Vec::new();
    for kind in COMMUNITY_EDGE_KINDS {
        let edges = pg
            .get_edges_by_kind(folder_id, kind)
            .await
            .map_err(|e| format!("Failed to load {} edges: {}", kind, e))?;

        for edge in &edges {
            let src = edge["source_id"].as_str().unwrap_or("");
            let tgt = match edge["target_id"].as_str() {
                Some(t) => t,
                None => continue, // skip unresolved edges
            };

            if let (Some(&si), Some(&ti)) = (id_to_idx.get(src), id_to_idx.get(tgt)) {
                // The target's fqn is already projected by `get_nodes_scoped`,
                // so this costs no extra query.
                let tfqn = nodes[ti]["fqn"].as_str();
                if !admits_to_adjacency(kind, tfqn) {
                    continue;
                }
                pairs.push((si, ti));
            }
        }
    }
    Ok(pairs)
}

/// The communities of one folder's nodes: label propagation over the semantic
/// edges, then each node the propagation left alone folded into its file's
/// community, so every node carries one (D4.4, invariant 5). Returns the
/// adjacency (its degrees rank the god nodes) and each node's label. Pure.
fn assign_labels(
    nodes: &[serde_json::Value],
    id_to_idx: &HashMap<String, usize>,
    pairs: &[(usize, usize)],
) -> (Vec<Vec<usize>>, Vec<u32>) {
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for &(a, b) in pairs {
        adj[a].push(b);
        adj[b].push(a); // undirected
    }
    // parent_id containment — connect each node to its enclosing parent. #149
    // measured dropping it (2026-10-20): the >50-file communities did not break
    // up (4 → 8 holding 22,484 → 24,258 nodes in this repository's folder; the
    // largest 17,301 → 17,201). They are dense call/reference cores, not
    // containment chains, so the edges stay.
    for (i, node) in nodes.iter().enumerate() {
        if let Some(pid) = node["parent_id"].as_str()
            && let Some(&pi) = id_to_idx.get(pid)
        {
            adj[i].push(pi);
            adj[pi].push(i); // undirected
        }
    }

    let mut labels = label_propagation(&adj, nodes.len(), 20);

    // Group members by raw propagation label.
    let mut groups: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, &label) in labels.iter().enumerate() {
        groups.entry(label).or_default().push(i);
    }

    // D4.4 singleton assignment: a node the propagation left alone (its label
    // group has one member — no calls/imports/extends/references/implements
    // edge AND no parent inside the folder) inherits its enclosing FILE community rather than
    // being dropped, so coverage is ~100 % of nodes (invariant 5). Re-point each
    // such singleton's label at its file node's label; a lone file (no children,
    // no edges) keeps its own label and forms a one-node community.
    let singletons: Vec<usize> =
        groups.values().filter(|members| members.len() == 1).map(|members| members[0]).collect();
    if !singletons.is_empty() {
        let file_idx_by_path: HashMap<&str, usize> = nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node["kind"].as_str() == Some("file"))
            .filter_map(|(i, node)| node["file_path"].as_str().map(|fp| (fp, i)))
            .collect();
        for i in singletons {
            if nodes[i]["kind"].as_str() == Some("file") {
                continue; // a lone file forms its own community — nothing to inherit
            }
            if let Some(fp) = nodes[i]["file_path"].as_str()
                && let Some(&f) = file_idx_by_path.get(fp)
                && f != i
            {
                labels[i] = labels[f];
            }
        }
    }
    (adj, labels)
}

/// Label propagation: each node starts with its own label,
/// then iteratively adopts the most common label among neighbors.
fn label_propagation(adjacency: &[Vec<usize>], n: usize, max_iterations: usize) -> Vec<u32> {
    let mut labels: Vec<u32> = (0..n as u32).collect();

    for _iter in 0..max_iterations {
        let mut changed = false;

        for i in 0..n {
            if adjacency[i].is_empty() {
                continue;
            }

            // Count neighbor labels
            let mut counts: HashMap<u32, usize> = HashMap::new();
            for &neighbor in &adjacency[i] {
                *counts.entry(labels[neighbor]).or_insert(0) += 1;
            }

            // Pick the most frequent label (ties broken by smallest label)
            let best = counts
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                .map(|(label, _)| label)
                .unwrap_or(labels[i]);

            if best != labels[i] {
                labels[i] = best;
                changed = true;
            }
        }

        if !changed {
            break;
        }
    }

    labels
}

/// A community's label: its dominant node kind and the directory most of its
/// members live in, `"{kind} ({dir})"` — the shape the Atlas splits to colour by
/// kind and to show the directory.
///
/// The directory used to be the FIRST member's, which read "function ()" when
/// that member sat at the top level, so a repository's largest communities were
/// indistinguishable. Ties go to the lexically smallest kind and directory, so an
/// unchanged graph keeps its labels.
fn generate_community_label(nodes: &[serde_json::Value], members: &[usize]) -> String {
    let mut kinds: HashMap<&str, usize> = HashMap::new();
    let mut dirs: HashMap<&str, usize> = HashMap::new();
    for &idx in members {
        *kinds.entry(nodes[idx]["kind"].as_str().unwrap_or("unknown")).or_insert(0) += 1;
        let dir = nodes[idx]["file_path"]
            .as_str()
            .and_then(|f| std::path::Path::new(f).parent())
            .and_then(|p| p.to_str())
            .filter(|d| !d.is_empty());
        if let Some(d) = dir {
            *dirs.entry(d).or_insert(0) += 1;
        }
    }
    let pick = |m: HashMap<&str, usize>| -> Option<String> {
        m.into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
            .map(|(k, _)| k.to_string())
    };
    let kind = pick(kinds).unwrap_or_else(|| "mixed".to_string());
    let dir = pick(dirs).unwrap_or_default();
    format!("{kind} ({dir})")
}

/// How many communities (largest first) a single detect run will attempt to
/// describe. Bounds the synchronous, off-barrier enrichment so a huge cold repo
/// can't approach the DetectCommunities watchdog; smaller clusters stay
/// honest-empty and warm on a later re-detect.
const DESCRIPTION_ENRICH_CAP: i64 = 25;

/// D4.5 community-description enrichment — NON-authoritative and fail-open (spec
/// W3). Called AFTER `detect_communities_for_folder` has written the communities
/// and the folder has reached `indexed`, so nothing here can strand the folder:
/// every error/timeout is swallowed. For the folder's largest
/// [`DESCRIPTION_ENRICH_CAP`] communities it generates a one-line model summary
/// (cache-first, so a re-detect of an unchanged community reuses it) and stamps
/// `description` + `props.source='narration-cache'`; on any miss the honest-empty
/// NULL / `'null'` written by the authoritative step is left in place — never a
/// static template (never-fabricate).
pub async fn enrich_community_descriptions(
    pg: &sensei_store::pg_store::PgStore,
    gateway: &gateway::Gateway,
    folder_id: &uuid::Uuid,
) {
    let communities = match pg
        .list_communities_with_god_nodes(folder_id, DESCRIPTION_ENRICH_CAP)
        .await
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, folder = %folder_id, "enrich_community_descriptions: list failed");
            return;
        }
    };

    for (community_id, label, node_count, god_ids) in communities {
        // Facts: the cluster's hubs (name + kind, in god-node order) and size.
        let meta = pg.get_node_name_kind(&god_ids).await.unwrap_or_default();
        let by_id: HashMap<uuid::Uuid, (String, String)> =
            meta.into_iter().map(|(id, name, kind)| (id, (name, kind))).collect();
        let god: Vec<serde_json::Value> = god_ids
            .iter()
            .filter_map(|id| by_id.get(id))
            .map(|(name, kind)| serde_json::json!({ "name": name, "kind": kind }))
            .collect();
        let facts = serde_json::json!({ "label": label, "size": node_count, "god_nodes": god });

        // Only overwrite the honest-empty placeholder on a real model success.
        if let Some((text, source)) = generate_description(pg, gateway, &facts).await
            && let Err(e) =
                pg.set_community_description(folder_id, community_id, &text, source).await
        {
            tracing::warn!(error = %e, folder = %folder_id, community_id, "enrich_community_descriptions: set failed");
        }
    }
}

/// Generate one community's description via narration-cache, or honest-empty.
/// Returns `Some((prose, "narration-cache"))` only when the model authored a valid
/// summary; `None` on cache-miss + model failure / breaker back-off / validation
/// rejection — NEVER a static template. Cache-first so an unchanged community
/// reuses its copy (stable text across re-detects).
async fn generate_description(
    pg: &sensei_store::pg_store::PgStore,
    gateway: &gateway::Gateway,
    facts: &serde_json::Value,
) -> Option<(String, &'static str)> {
    use crate::analysis::narration_cache::{self, CopyLimits};
    use sensei_model::model::analysis::narration::InsightKind;

    let copy = match narration_cache::read_cached_copy(pg, InsightKind::CommunityDescription, facts)
        .await
    {
        Some(c) => Some(c),
        None => {
            narration_cache::generate_and_cache(
                pg,
                gateway,
                InsightKind::CommunityDescription,
                facts,
                CopyLimits::default(),
            )
            .await
        }
    };
    copy.map(|c| (c.detail, "narration-cache"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn community_ids_deterministic_under_nesting() {
        // must-fix #8 (guards D4a): once D5c nests symbols under their type/impl,
        // two symbols can share (file_path, line_start, kind, name) under DIFFERENT
        // parents. The natural key — which orders nodes for the deterministic
        // community-id assignment — must separate them (parent_id) and be TOTAL (id),
        // so the result never depends on the DB's unspecified row order for a tie.
        let mk = |parent: &str, id: &str| {
            serde_json::json!({
                "file_path": "a.rs", "line_start": 5, "kind": "method", "name": "fmt",
                "parent_id": parent, "id": id,
            })
        };
        // Same (file,line,kind,name), different enclosing type → distinct keys.
        assert_ne!(
            natural_key(&mk("p-A", "n-1")),
            natural_key(&mk("p-B", "n-2")),
            "different parents disambiguate an otherwise-identical key"
        );
        // Even a full tie on parent is broken by id → the order is total.
        assert_ne!(
            natural_key(&mk("p-A", "n-1")),
            natural_key(&mk("p-A", "n-2")),
            "id breaks a full tie so the sort order is total (deterministic)"
        );
        assert!(
            natural_key(&mk("p-A", "n-1")) < natural_key(&mk("p-A", "n-2")),
            "when all else ties, ordering is by id"
        );
    }

    /// A folder's nodes as detection sees them: `(id, parent, kind, file_path)`.
    fn tree(
        spec: &[(&str, Option<&str>, &str, &str)],
    ) -> (Vec<serde_json::Value>, HashMap<String, usize>) {
        let nodes = spec
            .iter()
            .map(|(id, parent, kind, fp)| {
                serde_json::json!({ "id": id, "parent_id": parent, "kind": kind, "file_path": fp })
            })
            .collect();
        let idx = spec.iter().enumerate().map(|(i, (id, ..))| (id.to_string(), i)).collect();
        (nodes, idx)
    }

    /// Every node lands in a community (D4.4): a node with no semantic edge
    /// joins its file's, and cross-file ties join two files.
    ///
    /// The tie here is structural (a calls b, b calls a, f1-f2): under
    /// modularity a single call edge no longer ties two files — splitting
    /// {f1,a,lone}|{f2,b} scores Q=0.22 against one community's Q=0 — while
    /// this bidirectional tie scores the split negative, so one community
    /// is correct. (Leiden, core #16; the single-edge form was the
    /// label-propagation expectation.)
    #[test]
    fn an_unconnected_symbol_joins_its_file_and_a_call_joins_two_files() {
        let (nodes, idx) = tree(&[
            ("f1", None, "file", "a.rs"),
            ("a", Some("f1"), "function", "a.rs"),
            ("lone", Some("f1"), "function", "a.rs"),
            ("f2", None, "file", "b.rs"),
            ("b", Some("f2"), "function", "b.rs"),
        ]);
        let (_, labels) = assign_labels(&nodes, &idx, &[(1, 4), (4, 1), (0, 3)]);
        assert_eq!(labels[1], labels[4], "a call ties two files");
        assert_eq!(labels[2], labels[0], "an unconnected symbol joins its file");
    }

    /// Weighted adjacency from an edge list (test graphs are simple).
    fn weighted(n: usize, edges: &[(usize, usize)]) -> Vec<Vec<(usize, f64)>> {
        let mut adj: Vec<Vec<(usize, f64)>> = vec![Vec::new(); n];
        for &(a, b) in edges {
            adj[a].push((b, 1.0));
            adj[b].push((a, 1.0));
        }
        adj
    }

    #[test]
    fn leiden_triangle_converges() {
        let adj = weighted(3, &[(0, 1), (1, 2), (0, 2)]);
        let labels = leiden_communities(&adj, 3);
        assert_eq!(labels[0], labels[1]);
        assert_eq!(labels[1], labels[2]);
    }

    #[test]
    fn leiden_disconnected_pairs_and_isolated_node() {
        // Two disconnected pairs (0-1, 2-3) and an isolated node 4.
        let adj = weighted(5, &[(0, 1), (2, 3)]);
        let labels = leiden_communities(&adj, 5);
        assert_eq!(labels[0], labels[1]);
        assert_eq!(labels[2], labels[3]);
        assert_ne!(labels[0], labels[2]);
        assert_ne!(labels[0], labels[4], "isolated node keeps its own group");
        assert_ne!(labels[2], labels[4]);
    }

    #[test]
    fn leiden_two_cliques_joined_by_a_matching_stay_split() {
        // The discriminator label propagation fails: majority adoption
        // collapses both cliques to one label across the matching edges,
        // while modularity scores the split Q=0.30 against 0.
        let mut edges: Vec<(usize, usize)> = Vec::new();
        for base in [0usize, 5] {
            for i in base..base + 5 {
                for j in i + 1..base + 5 {
                    edges.push((i, j));
                }
            }
        }
        for i in 0..5 {
            edges.push((i, i + 5));
        }
        let adj = weighted(10, &edges);
        let labels = leiden_communities(&adj, 10);
        assert!(labels[..5].iter().all(|&l| l == labels[0]), "first clique together: {labels:?}");
        assert!(labels[5..].iter().all(|&l| l == labels[5]), "second clique together: {labels:?}");
        assert_ne!(labels[0], labels[5], "cliques stay split: {labels:?}");
    }

    #[test]
    fn leiden_is_deterministic() {
        let mut edges: Vec<(usize, usize)> = Vec::new();
        for base in [0usize, 5] {
            for i in base..base + 5 {
                for j in i + 1..base + 5 {
                    edges.push((i, j));
                }
            }
        }
        for i in 0..5 {
            edges.push((i, i + 5));
        }
        let adj = weighted(10, &edges);
        assert_eq!(leiden_communities(&adj, 10), leiden_communities(&adj, 10));
    }

    #[test]
    fn a_community_is_labelled_by_where_most_of_it_lives() {
        // The first member sits at the top level, so labelling by it gave
        // "function ()": nothing a reader can tell apart.
        let nodes = vec![
            serde_json::json!({"kind": "function", "name": "main", "file_path": "main.rs"}),
            serde_json::json!({"kind": "function", "name": "build", "file_path": "build.rs"}),
            serde_json::json!({"kind": "function", "name": "parse_session", "file_path": "src/claude/parse.rs"}),
        ];
        // The top level is no directory: a real one names the community.
        assert_eq!(generate_community_label(&nodes, &[0, 1, 2]), "function (src/claude)");
    }

    #[test]
    fn a_community_with_no_directory_keeps_the_shape_the_atlas_splits() {
        let nodes = vec![
            serde_json::json!({"kind": "function", "name": "main", "file_path": "main.rs"}),
            serde_json::json!({"kind": "function", "name": "run"}),
        ];
        assert_eq!(generate_community_label(&nodes, &[0, 1]), "function ()");
    }
}

#[cfg(test)]
mod community_edge_kind_tests {
    use super::COMMUNITY_EDGE_KINDS;

    /// Every community edge kind must be a declared `edge_kind` label, and
    /// inheritance must be among them.
    ///
    /// `get_edges_by_kind` binds the label as text, so a typo returns zero rows
    /// instead of erroring — the community set would silently change with
    /// nothing to notice.
    ///
    /// Breaking mutation: drop `"implements"`, or misspell any entry.
    #[test]
    fn community_edge_kinds_are_declared_and_include_inheritance() {
        let declared = sensei_model::types::declared_edge_kinds();
        for k in COMMUNITY_EDGE_KINDS {
            assert!(declared.contains(k), "{k:?} is not an edge_kind label: {declared:?}");
        }
        assert!(
            COMMUNITY_EDGE_KINDS.contains(&"implements"),
            "inheritance is a structural tie and belongs in adjacency: {COMMUNITY_EDGE_KINDS:?}"
        );
    }
}

#[cfg(test)]
mod adjacency_policy_tests {
    use super::admits_to_adjacency;

    /// An external import is a DEPENDENCY tie, not a structural one.
    ///
    /// Without this, resolving external imports makes one external node a hub:
    /// `node:test` has 3,365 importers and `java.util.List` 2,641, so thousands
    /// of unrelated files would merge into single communities the moment
    /// externals start resolving.
    ///
    /// Breaking mutation: make `admits_to_adjacency` return `true`
    /// unconditionally.
    #[test]
    fn an_external_import_is_not_a_structural_tie() {
        assert!(!admits_to_adjacency("imports", Some("lib·node:fs··readFile")));
        assert!(!admits_to_adjacency("imports", Some("lib·serde")));
    }

    /// The exclusion is NARROW on purpose, and this is what stops it widening.
    ///
    /// A CALL into a library is a real structural tie — the caller depends on
    /// that code path — and 54,816 such edges already inform adjacency.
    /// Excluding all lib targets would silently drop every one of them.
    ///
    /// Breaking mutation: change the guard to exclude any lib target
    /// regardless of edge kind.
    #[test]
    fn a_call_into_a_library_is_still_a_structural_tie() {
        assert!(admits_to_adjacency("calls", Some("lib·node:fs··readFile")));
        assert!(admits_to_adjacency("references", Some("lib·node:fs··readFile")));
        // And a local import is unaffected.
        assert!(admits_to_adjacency("imports", Some("rust·senseid·api·routes")));
        // A node with no fqn cannot be external — a legacy row, not a dependency.
        assert!(admits_to_adjacency("imports", None));
    }
}
