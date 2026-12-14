use std::collections::HashMap;

/// Run Leiden community detection for a folder.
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
    // UUID) so both Leiden and the community-id remap below are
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

/// The communities of one folder's nodes: Leiden over the weighted semantic
/// edges, then each node Leiden left alone folded into its file's
/// community, so every node carries one (D4.4, invariant 5). Returns the
/// deduplicated adjacency (its degrees rank the god nodes) and each
/// node's label. Pure.
fn assign_labels(
    nodes: &[serde_json::Value],
    id_to_idx: &HashMap<String, usize>,
    pairs: &[(usize, usize)],
) -> (Vec<Vec<usize>>, Vec<u32>) {
    // Weighted edges, deduplicated by node pair: duplicate semantic pairs
    // add weight instead of double-counting neighbours (persist.rs flags
    // the old unweighted count for weighting modules twice). Self-pairs
    // carry no community signal and are dropped.
    let mut weights: HashMap<(usize, usize), f64> = HashMap::new();
    for &(a, b) in pairs {
        if a != b {
            *weights.entry((a.min(b), a.max(b))).or_insert(0.0) += 1.0;
        }
    }
    // parent_id containment — connect each node to its enclosing parent. #149
    // measured dropping it (2026-10-20): the >50-file communities did not break
    // up (4 → 8 holding 22,484 → 24,258 nodes in this repository's folder; the
    // largest 17,301 → 17,201). They are dense call/reference cores, not
    // containment chains, so the edges stay.
    for (i, node) in nodes.iter().enumerate() {
        if let Some(pid) = node["parent_id"].as_str()
            && let Some(&pi) = id_to_idx.get(pid)
            && pi != i
        {
            *weights.entry((i.min(pi), i.max(pi))).or_insert(0.0) += 1.0;
        }
    }

    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut wadj: Vec<Vec<(usize, f64)>> = vec![Vec::new(); nodes.len()];
    let mut edges: Vec<((usize, usize), f64)> = weights.into_iter().collect();
    edges.sort_unstable_by_key(|&((a, b), _)| (a, b));
    for ((a, b), w) in edges {
        adj[a].push(b);
        adj[b].push(a); // undirected
        wadj[a].push((b, w));
        wadj[b].push((a, w));
    }

    let mut labels = leiden_communities(&wadj, nodes.len());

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

/// Weighted undirected graph for Leiden. `adj` is symmetric with no
/// self-entries; `self_weight[v]` is v's internalised edge weight (zero
/// outside aggregation) and counts twice in v's degree, as an undirected
/// self-loop does in modularity. `total` is 2m, the sum of all degrees.
struct LeidenGraph {
    adj: Vec<Vec<(usize, f64)>>,
    self_weight: Vec<f64>,
    degree: Vec<f64>,
    total: f64,
}

impl LeidenGraph {
    fn new(adj: Vec<Vec<(usize, f64)>>, self_weight: Vec<f64>) -> Self {
        let degree: Vec<f64> = adj
            .iter()
            .enumerate()
            .map(|(v, nbrs)| nbrs.iter().map(|&(_, w)| w).sum::<f64>() + 2.0 * self_weight[v])
            .collect();
        let total = degree.iter().sum();
        Self { adj, self_weight, degree, total }
    }

    fn node_count(&self) -> usize {
        self.adj.len()
    }
}

/// Leiden local moving: repeatedly move each node to the neighbouring
/// community with the best modularity gain over staying, in fixed index
/// order (the reference algorithm shuffles; D4 invariant 2 forbids the
/// variance). A move needs strictly positive gain (past a float epsilon),
/// ties keep the current community, then the smallest community id.
/// `allowed`, when given (the refinement phase), restricts joins to
/// neighbours whose base community equals the node's own.
///
/// Modularity gain of joining community c is scored as
/// `k_in(c) - sumtot(c) * k_v / 2m` with v already removed from its own
/// community; standing alone scores 0. Self-weight never enters a gain:
/// it is internal to whichever community v sits in.
fn leiden_local_moving(graph: &LeidenGraph, partition: &mut [u32], allowed: Option<&[u32]>) {
    let n = graph.node_count();
    if n == 0 || graph.total <= 0.0 {
        return;
    }
    const EPS: f64 = 1e-12;
    let mut sumtot: HashMap<u32, f64> = HashMap::new();
    for (v, &c) in partition.iter().enumerate() {
        *sumtot.entry(c).or_insert(0.0) += graph.degree[v];
    }
    let mut next_id: u32 = partition.iter().max().map(|&m| m + 1).unwrap_or(0);

    // Strictly-positive-gain moves strictly raise Q, so this terminates;
    // the pass cap only bounds pathological float churn.
    for _pass in 0..1000 {
        let mut moved = false;
        for v in 0..n {
            let kv = graph.degree[v];
            if kv <= 0.0 {
                continue;
            }
            let c0 = partition[v];
            // Remove v from its community, then group edge weight by the
            // community of each neighbour (ascending id for tie-breaks).
            let remaining = {
                let s = sumtot.get_mut(&c0).expect("own community has a sum");
                *s -= kv;
                *s
            };
            let mut kin: Vec<(u32, f64)> = Vec::new();
            for &(u, w) in &graph.adj[v] {
                if let Some(base) = allowed
                    && base[u] != base[v]
                {
                    continue;
                }
                let cu = partition[u];
                match kin.iter_mut().find(|(c, _)| *c == cu) {
                    Some((_, acc)) => *acc += w,
                    None => kin.push((cu, w)),
                }
            }
            kin.sort_unstable_by_key(|&(c, _)| c);

            // Incumbent: staying in c0 (if it still has members), else alone.
            let c0_empty = remaining <= EPS;
            let mut best: Option<u32> = if c0_empty { None } else { Some(c0) };
            let mut best_score = if c0_empty {
                0.0
            } else {
                let kin_c0 = kin.iter().find(|(c, _)| *c == c0).map(|&(_, w)| w).unwrap_or(0.0);
                kin_c0 - remaining * kv / graph.total
            };
            for &(c, w_in) in &kin {
                if Some(c) == best {
                    continue;
                }
                let score = w_in - sumtot.get(&c).copied().unwrap_or(0.0) * kv / graph.total;
                if score > best_score + EPS {
                    best = Some(c);
                    best_score = score;
                }
            }

            let target = match best {
                Some(c) => c,
                None => {
                    // Standing alone: keep c0's id if v was its last member,
                    // else take a fresh id that cannot collide.
                    if c0_empty {
                        c0
                    } else {
                        let fresh = next_id;
                        next_id += 1;
                        fresh
                    }
                }
            };
            if target != c0 {
                if sumtot.get(&c0).copied().unwrap_or(0.0) <= EPS {
                    sumtot.remove(&c0);
                }
                *sumtot.entry(target).or_insert(0.0) += kv;
                partition[v] = target;
                moved = true;
            } else {
                // Staying: undo the temporary removal (covers both the
                // alone-in-c0 and the still-populated c0 cases).
                *sumtot.entry(c0).or_insert(0.0) += kv;
            }
        }
        if !moved {
            break;
        }
    }
}

/// Leiden refinement: reset each base community's members to singletons
/// and re-run local moving restricted inside the base community. Every
/// join follows an existing edge, so by induction from singletons each
/// refined sub-community is connected — the guarantee Louvain lacks.
fn leiden_refine(graph: &LeidenGraph, base: &[u32]) -> Vec<u32> {
    let mut partition: Vec<u32> = (0..graph.node_count() as u32).collect();
    leiden_local_moving(graph, &mut partition, Some(base));
    partition
}

/// Contract each community into one supernode: inter-community edge
/// weights sum, internal weight becomes the supernode's self-weight.
/// Returns the aggregated graph and each node's supernode index
/// (communities numbered by ascending base id, deterministically).
fn leiden_aggregate(graph: &LeidenGraph, partition: &[u32]) -> (LeidenGraph, Vec<usize>) {
    let mut ids: Vec<u32> = partition.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let remap: HashMap<u32, usize> = ids.iter().enumerate().map(|(i, &c)| (c, i)).collect();
    let member: Vec<usize> = partition.iter().map(|&c| remap[&c]).collect();
    let mut self_weight = vec![0.0f64; ids.len()];
    let mut weights: HashMap<(usize, usize), f64> = HashMap::new();
    for v in 0..graph.node_count() {
        self_weight[member[v]] += graph.self_weight[v];
        for &(u, w) in &graph.adj[v] {
            if u <= v {
                continue; // each undirected edge once
            }
            let (a, b) = (member[v], member[u]);
            if a == b {
                self_weight[a] += w;
            } else {
                *weights.entry((a.min(b), a.max(b))).or_insert(0.0) += w;
            }
        }
    }
    let mut adj: Vec<Vec<(usize, f64)>> = vec![Vec::new(); ids.len()];
    let mut edges: Vec<((usize, usize), f64)> = weights.into_iter().collect();
    edges.sort_unstable_by_key(|&((a, b), _)| (a, b));
    for ((a, b), w) in edges {
        adj[a].push((b, w));
        adj[b].push((a, w));
    }
    (LeidenGraph::new(adj, self_weight), member)
}

/// Canonical relabel: first-occurrence order to 0..k, so two partitions
/// can be compared for equivalence by slice equality.
fn leiden_canonical(partition: &[u32]) -> Vec<u32> {
    let mut map: HashMap<u32, u32> = HashMap::new();
    let mut next: u32 = 0;
    let mut out = Vec::with_capacity(partition.len());
    for &c in partition {
        let id = *map.entry(c).or_insert_with(|| {
            let id = next;
            next += 1;
            id
        });
        out.push(id);
    }
    out
}

/// Leiden community detection over a weighted adjacency (symmetric, no
/// self-entries): local moving, refinement, then aggregation rounds
/// until the partition stops changing (cap 10). Deterministic: fixed
/// node order, strictly-positive-gain moves, smallest-id tie-breaks
/// (D4 invariant 2). Returns canonical labels 0..k.
fn leiden_communities(adjacency: &[Vec<(usize, f64)>], n: usize) -> Vec<u32> {
    if n == 0 {
        return Vec::new();
    }
    let graph = LeidenGraph::new(adjacency.to_vec(), vec![0.0; n]);
    if graph.total <= 0.0 {
        return (0..n as u32).collect();
    }
    let mut partition: Vec<u32> = (0..n as u32).collect();
    leiden_local_moving(&graph, &mut partition, None);
    partition = leiden_refine(&graph, &partition);
    for _ in 0..10 {
        let (agg, member) = leiden_aggregate(&graph, &partition);
        if agg.node_count() <= 1 {
            break;
        }
        let mut sub: Vec<u32> = (0..agg.node_count() as u32).collect();
        leiden_local_moving(&agg, &mut sub, None);
        let refined = leiden_refine(&agg, &sub);
        let composed_raw: Vec<u32> = member.iter().map(|&s| refined[s]).collect();
        if leiden_canonical(&composed_raw) == leiden_canonical(&partition) {
            break;
        }
        partition = composed_raw;
    }
    leiden_canonical(&partition)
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
