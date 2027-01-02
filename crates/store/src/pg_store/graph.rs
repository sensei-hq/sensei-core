use super::*;

// ── row shapes ───────────────────────────────────────────────────────────────
//
// `query_as` decodes into a positional tuple, so a wide projection is a wide
// tuple and the columns are told apart by POSITION alone. Naming each shape
// once puts the column order in one place: a `SELECT` and its decode target
// that drift apart still compile, and the failure is a value read out of the
// wrong column rather than a type error.

/// `(return_type, parent_fqn)` for a method probe — either half may be absent.
type ReturnAndParent = (Option<String>, Option<String>);

/// `(fqn, return_type, parent_fqn, language)`.
type MethodHintRow = (String, Option<String>, Option<String>, Option<String>);

/// `(id, name, file_path, signature, line_start)`.
type FunctionRow = (uuid::Uuid, String, String, Option<String>, Option<i32>);

/// [`FunctionRow`] plus the cosine distance the search ordered by.
type SemanticNodeRow = (uuid::Uuid, String, String, Option<String>, Option<i32>, f64);

/// `(id, name, file_path, signature, line_start, locality)`.
type LocatedNodeRow = (uuid::Uuid, String, String, Option<String>, Option<i32>, String);

/// `(id, source_id, target_id, target_name, kind)`.
type StoredEdge = (uuid::Uuid, uuid::Uuid, Option<uuid::Uuid>, Option<String>, String);

/// The whole-graph projection the Atlas reads: `(id, kind, name, file_path,
/// parent_id, line_start, line_end, community_id, folder_id, language, fqn,
/// resolved, is_test)`.
type AtlasNodeRow = (
    uuid::Uuid,
    String,
    String,
    Option<String>,
    Option<uuid::Uuid>,
    Option<i32>,
    Option<i32>,
    Option<i32>,
    uuid::Uuid,
    Option<String>,
    Option<String>,
    bool,
    bool,
    bool,
);

/// True only for a unique violation on `nodes_unique_identity` — the structural
/// identity index `(folder_id, file_path, kind, name, parent_id, line_start)`.
///
/// Matched by constraint NAME rather than by the generic 23505 code so the
/// adopt-by-identity fallback can never silently absorb a different conflict
/// (notably `nodes_unique_fqn`, which the ON CONFLICT clause already handles).
fn is_identity_conflict(e: &sqlx_core::error::Error) -> bool {
    matches!(
        e,
        sqlx_core::error::Error::Database(db) if db.constraint() == Some("nodes_unique_identity")
    )
}

/// The fqn is already held by a DIFFERENT row in this folder — several files
/// declaring one symbol, which an fqn is allowed to name. See the recovery in
/// [`PgStore::upsert_node_by_fqn`] for why that is not an error.
fn is_fqn_conflict(e: &sqlx_core::error::Error) -> bool {
    matches!(
        e,
        sqlx_core::error::Error::Database(db) if db.constraint() == Some("nodes_unique_fqn")
    )
}

/// Which side of a `calls` relation a coverage count is about — incoming edges
/// (who calls this) or outgoing ones (what this calls). A closed enum rather
/// than a string so [`PgStore::call_coverage`] picks its filter column at
/// compile time and no caller input ever reaches the SQL text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallDirection {
    Incoming,
    Outgoing,
}

/// The identity a receiver's concrete type carries in the graph.
///
/// Through `indexer::fqn::refer`, like every other lookup key, because the
/// alternative is what this replaced: `languages::fqn::item` joins four
/// segments and every node carries five, the fifth being the reach. The
/// receiver chase therefore probed an fqn no node has ever had and could only
/// ever miss — which is why `receiver_type_unknown` is a top fault code.
///
/// `None` when the parts do not form a nameable identity; the caller treats
/// that as "not placeable", which is what it is.
pub(super) fn receiver_type_fqn(package: &str, module: &str, name: &str) -> Option<String> {
    use sensei_model::model::code_graph::facts::Language;
    use sensei_model::model::code_graph::fqn::{Form, Reach, refer};

    refer(&Form::Item { lang: Language::Rust, package, module, name, reach: Reach::Item })
        .ok()
        .map(|fqn| fqn.to_string())
}

/// What placed a callee row — the one fact the two paths in
/// [`PgStore::get_callees_by_name`] disagree on, made explicit instead of
/// inferred from which keys happen to be present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    /// The indexer's ladder decided, and `sensei.call_graph` reduced the
    /// per-use verdicts into this pair. Exactly one side is ever set: a placed
    /// edge names the rung that placed it, a missed one names where the ladder
    /// stopped.
    Indexed { resolved_via: Option<String>, unresolved_reason: Option<String> },
    /// The read-path receiver chase placed it just now, from the type the call
    /// site recorded for its receiver.
    ///
    /// It claims NO rung, deliberately. The stored edge is still unresolved and
    /// still carries the reason the ladder stopped, and reporting that reason
    /// beside `resolved: true` would be one edge described two contradictory
    /// ways in a single payload — the exact disagreement `call_coverage` refuses
    /// to create by declining to heal the incoming side. The row says
    /// `placed_by: "receiver_chain"` instead, which is both true and checkable.
    ReceiverChain,
}

#[allow(dead_code, clippy::type_complexity)]
use sensei_model::languages::fqn::{sql_is_external, sql_is_not_external};

/// `(id, kind, name, parent_id, line_start)` — one node as
/// [`PgStore::get_nodes_by_file`] projects it, before it becomes JSON.
type NodeOutline = (uuid::Uuid, String, String, Option<uuid::Uuid>, Option<i32>);

/// The fields of one callee row, whichever query supplied them — see
/// [`PgStore::callee_row`].
pub(super) struct Callee<'a> {
    /// The callee's node, when the graph placed it.
    pub id: Option<uuid::Uuid>,
    pub name: &'a str,
    pub kind: Option<&'a str>,
    pub file: Option<&'a str>,
    pub line: Option<i32>,
    pub locality: &'a str,
    pub edge_kind: &'a str,
}

/// One `upsert_node_by_fqn` write, its file already resolved: what the insert
/// writes and, on an identity collision, what the adoption searches and sets.
/// One row for both, each destructuring it EXHAUSTIVELY (#161), so a column
/// added here does not compile until both have placed it.
struct FqnNodeRow<'a> {
    folder_id: &'a uuid::Uuid,
    fqn: &'a str,
    kind: &'a str,
    name: &'a str,
    language: Option<&'a str>,
    /// A definition (`true`) or a reference's stub (`false`).
    resolved: bool,
    file_id: Option<uuid::Uuid>,
    signature: Option<&'a str>,
    line_start: Option<i32>,
    line_end: Option<i32>,
    is_exported: bool,
    parent_id: Option<&'a uuid::Uuid>,
}

/// How many files [`PgStore::get_files_by_tag`] returns; the total rides beside them.
pub const FILES_BY_TAG_LIMIT: i64 = 200;

/// Mirrors `sensei.canonical_path` (SQL) exactly — see
/// `graph_version_path_tests` for the pinned cases. `workspace_graph_version`
/// replicates `linked_worktree_folders`' exclusion with these instead of
/// expanding that view (#132).
fn canonical_path(p: &str) -> String {
    let mut chars = p.chars();
    let first = chars.next();
    let drive = matches!((first, chars.next()), (Some(c), Some(':')) if c.is_ascii_alphabetic());
    if drive {
        let c = first.expect("drive letter checked");
        let mut out = c.to_ascii_uppercase().to_string();
        out.push_str(&p[c.len_utf8()..].replace('\\', "/"));
        out
    } else if p.starts_with("\\\\") || p.starts_with("//") {
        p.replace('\\', "/")
    } else {
        p.to_string()
    }
}

/// Mirrors `sensei.path_is_below` (SQL) exactly.
fn path_is_below(p: &str, ancestor: &str) -> bool {
    let cp = canonical_path(p);
    let ca_t = canonical_path(ancestor);
    let ca_t = ca_t.trim_end_matches('/');
    cp.trim_end_matches('/') != ca_t && cp.starts_with(&format!("{ca_t}/"))
}

impl PgStore {
    /// BM25-style keyword ranking: matches nodes by name/signature/docstring.
    pub async fn rank_bm25(
        &self,
        folder_id: &uuid::Uuid,
        query: &str,
    ) -> Result<Vec<(String, f64)>, String> {
        let rows: Vec<(String, f64)> =
            sqlx_core::query_as::query_as("SELECT file_path, score FROM sensei.rank_bm25($1, $2)")
                .bind(folder_id)
                .bind(query)
                .fetch_all(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    // ── Graph (typed wrappers) ─────────────────────────────────────────

    pub async fn merge_file(
        &self,
        folder_id: &uuid::Uuid,
        name: &str,
        file_path: &str,
    ) -> Result<uuid::Uuid, String> {
        self.upsert_node(&NodeRow {
            folder_id,
            kind: "file",
            name,
            file_path,
            parent_id: None,
            signature: None,
            line_start: None,
            line_end: None,
            is_exported: false,
        })
        .await
    }

    pub async fn merge_doc(
        &self,
        folder_id: &uuid::Uuid,
        name: &str,
        file_path: &str,
    ) -> Result<uuid::Uuid, String> {
        self.upsert_node(&NodeRow {
            folder_id,
            kind: "doc",
            name,
            file_path,
            parent_id: None,
            signature: None,
            line_start: None,
            line_end: None,
            is_exported: false,
        })
        .await
    }

    pub async fn workspace_exists(&self, folder_id: &uuid::Uuid) -> Result<bool, String> {
        let row: (bool,) = sqlx_core::query_as::query_as(
            "SELECT EXISTS(SELECT 1 FROM sensei.nodes WHERE folder_id = $1)",
        )
        .bind(folder_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    pub async fn search_functions(
        &self,
        folder_id: &uuid::Uuid,
        query: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        self.search_functions_scoped(std::slice::from_ref(folder_id), query).await
    }

    pub async fn search_types(
        &self,
        folder_id: &uuid::Uuid,
        query: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        self.search_types_scoped(std::slice::from_ref(folder_id), query).await
    }

    pub async fn count_nodes_by_kind(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<std::collections::HashMap<String, i64>, String> {
        self.count_nodes_by_kind_scoped(std::slice::from_ref(folder_id)).await
    }

    pub async fn delete_node(&self, node_id: &uuid::Uuid) -> Result<(), String> {
        sqlx_core::query::query("DELETE FROM sensei.nodes WHERE id = $1")
            .bind(node_id)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn delete_nodes_by_file(
        &self,
        folder_id: &uuid::Uuid,
        file_path: &str,
    ) -> Result<(), String> {
        // An untracked file owns no nodes, so there is nothing to delete and
        // saying so is not a failure — a caller deleting a file the walk never
        // recorded has already got what it asked for.
        let Some(file_id) = self.file_id_for(folder_id, file_path).await? else {
            return Ok(());
        };
        sqlx_core::query::query("DELETE FROM sensei.nodes WHERE folder_id = $1 AND file_id = $2")
            .bind(folder_id)
            .bind(file_id)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Distinct file paths (repo-relative) that a folder has indexed nodes for.
    /// Excludes `module` nodes — those record an ABSOLUTE directory path (not a
    /// file) and are re-derived structurally, so mixing them into a rel-path
    /// comparison would be wrong. Used by the reconcile's `prune_vanished` safety
    /// net to find nodes whose file no longer exists on disk.
    pub async fn list_indexed_files(&self, folder_id: &uuid::Uuid) -> Result<Vec<String>, String> {
        let rows: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT DISTINCT np.file_path FROM sensei.nodes n
               JOIN sensei.node_paths np ON np.node_id = n.id
              WHERE n.folder_id = $1 AND n.kind::text <> 'module' AND np.file_path <> ''",
        )
        .bind(folder_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(p,)| p).collect())
    }

    pub async fn clear_all_nodes(&self, folder_id: &uuid::Uuid) -> Result<(), String> {
        self.delete_nodes_by_folder(folder_id).await
    }

    // ── Repo (folders with kind='git'/'subtree') ──────────────────────

    /// Merge into a node's `props` jsonb (D5b): used to stamp a `section` node's
    /// `level` and real `line_start` (the identity key carries a NULL line so
    /// section identity is line-independent — 0.4). Idempotent (`props || $2`).
    pub async fn set_node_props(
        &self,
        node_id: &uuid::Uuid,
        props: &serde_json::Value,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE sensei.nodes SET props = props || $2, modified_at = now() WHERE id = $1",
        )
        .bind(node_id)
        .bind(props)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// A definition's declared return type, read back off the node.
    ///
    /// `None` means the node carries no return type — nothing was ever written,
    /// or the function returns nothing. A node id that names no row also reads
    /// as `None`: a lookup miss is an absence, not a value. The write side is
    /// where a bad node id is surfaced ([`Self::set_node_return_type`] errors
    /// rather than losing the fact silently).
    pub async fn node_return_type(&self, node_id: &uuid::Uuid) -> Result<Option<String>, String> {
        let row: Option<(Option<String>,)> = sqlx_core::query_as::query_as(
            "SELECT props->>'return_type' FROM sensei.nodes WHERE id = $1",
        )
        .bind(node_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("node_return_type: {e}"))?;
        Ok(row.and_then(|(v,)| v))
    }

    /// Record a definition's return type on its node, VERBATIM.
    ///
    /// This is the one hop of the transitive receiver chain nothing else can
    /// answer: `ctx.pg().method()` can only name WHICH `method` once the graph
    /// knows `pg` returns a `PgStore`. `signature` is not a substitute — it
    /// holds the declaration LINE only, and MEASURED on the live graph 1,092 of
    /// 3,841 rust methods (28%) wrap their signature so the `->` never appears
    /// in it.
    ///
    /// Verbatim (`&crate::pg_store::PgStore`, `Arc<PgStore>`) because the
    /// module path is what says WHICH `PgStore` is meant. Unwrapping wrappers is
    /// `base_type_name`'s rule and it already owns it.
    ///
    /// Writes the ONE key with `||` — the `set_folder_expected_files` idiom — so
    /// props another writer owns (a section's `level`/`line_start`, a
    /// rationale's `marker`) survive. `props` is deliberately absent from
    /// [`Self::upsert_node_by_fqn`]'s DO UPDATE set-list and from
    /// `adopt_node_by_identity`, which is what lets this land on a
    /// reference-minted stub and survive the definition merging into the same
    /// row.
    ///
    /// A `return_type` that names no type (`()`, or blank) REMOVES the key
    /// rather than storing a placeholder: absence already means "returns
    /// nothing", and no-op'ing instead would leave the previous scan's type on a
    /// function that no longer returns it — a fact the receiver chain would go
    /// on resolving against.
    ///
    /// The write is SKIPPED when the stored value already equals the new one.
    /// The caller runs this on every function and method of every re-scan
    /// (108,438 of the 136,583 definitions in the live index), and an
    /// unconditional `SET … modified_at = now()` would make every one of them
    /// report a modification on a scan that changed nothing. Still one round
    /// trip: the guard is a CTE, and the row count it returns is what
    /// distinguishes "already identical" from "no such node" — an UPDATE's
    /// `rows_affected` alone cannot, once a matched row may go unwritten.
    pub async fn set_node_return_type(
        &self,
        node_id: &uuid::Uuid,
        return_type: &str,
    ) -> Result<(), String> {
        let named = return_type.trim();
        let named = (!named.is_empty() && named != "()").then_some(named);
        let (found,): (i64,) = sqlx_core::query_as::query_as(
            "WITH hit AS (
                 SELECT id, props->>'return_type' AS stored FROM sensei.nodes WHERE id = $1
             ), upd AS (
                 UPDATE sensei.nodes n
                    SET props = CASE WHEN $2::text IS NULL
                                     THEN n.props - 'return_type'
                                     ELSE n.props || jsonb_build_object('return_type', $2::text) END,
                        modified_at = now()
                   FROM hit
                  WHERE n.id = hit.id AND hit.stored IS DISTINCT FROM $2::text
                 RETURNING 1
             )
             SELECT count(*) FROM hit",
        )
        .bind(node_id)
        .bind(named)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| format!("set_node_return_type: {e}"))?;
        // An UPDATE matching nothing reports success, so a mistyped id would
        // drop the return type and read back exactly like a function the parser
        // found none for.
        if found == 0 {
            return Err(format!("set_node_return_type: no node {node_id}"));
        }
        Ok(())
    }

    /// Close the transitive receiver chain: turn each `(receiver hint, member
    /// name)` into the member's node id, or `None` where any hop misses.
    ///
    /// This is the hop no import can name. Measured on the live graph, ALL
    /// 28,069 unresolved rust `calls` edges have a lowercase `target_name` —
    /// they are member calls, and `imports` is already 3,718 resolved / 0
    /// unresolved, so the receiver IS the whole remaining gap. `ctx.pg().m()`
    /// needs `pg`'s return type to know which `m`; the producer records the
    /// `pg` hop as a [`ReceiverHint`] and this reads the rest out of the graph.
    ///
    /// **Two queries regardless of batch size**, because the read path calls it
    /// with a whole call list: one to read the hinted nodes, one to resolve
    /// every distinct `(type, member)` pair through `unnest`. Per-row probes
    /// would put a symbol with a thousand unresolved callers at a thousand
    /// round trips.
    ///
    /// **The TYPE is matched on its FQN whenever the return type carries a
    /// path**, and only on its bare name when the text carries nothing else.
    /// The return type is stored verbatim precisely because the module path says
    /// WHICH `PgStore` is meant, and reducing it to a leaf threw that away twice
    /// over: two unrelated first-party types of one name became a coin flip, and
    /// `reqwest::blocking::Client` became a lookup for a FIRST-PARTY `Client` —
    /// the producer refuses to hint an external receiver for exactly this reason
    /// (`lib·` nodes hold no definition) and the leaf reopened the hole one level
    /// down. A dependency's path names a module this crate does not have, so it
    /// matches nothing, which is the answer.
    ///
    /// **The member is found by joining on the PARENT TYPE, never by minting
    /// `<type_fqn>·<member>`.** Minting looks cheaper (0.12 ms index scan vs
    /// 0.42 ms join) and is wrong: measured live, `PgStore` is TWENTY nodes in
    /// one folder — one `struct` plus 19 `impl`-block `class` nodes anchored on
    /// their own file's module because `use super::*;` defeats the use-map — and
    /// 1,552 of 3,837 rust method fqns (40%) carry a trait segment a call site
    /// cannot name. The minted string misses both, and a miss on the EMIT path
    /// mints a stub: 659 such ghosts with 2,305 inbound edges are already in the
    /// graph. A lookup that finds nothing is the honest answer here; a lookup
    /// that invents a node is the bug.
    ///
    /// Every hop is uniqueness-gated, and the gate counts TYPES as well as
    /// members. Counting members alone let two same-named types with DISJOINT
    /// member sets through — the normal case for unrelated types sharing a name
    /// (`verdicts::Verdict` has `as_wire`, `verdict_classifier::Verdict` has
    /// `as_str`) — because only one of them carried the member, so the count was
    /// 1 and the call linked to whichever type owned it. Ambiguous type ⇒
    /// unresolved, however unambiguous the member. Two definitions in scope →
    /// `None`, never a pick: that is `sole_definition_id_by_name` bare-name
    /// matching, which this graph refuses everywhere else for the same reason.
    /// Stubs are excluded (`file_path IS NOT NULL`) so an unresolved call cannot
    /// be laundered into a resolved one by pointing it at a placeholder.
    ///
    /// Both hops gate on `language = 'rust'`. The grammar that turns a return
    /// type into a type name is Rust's, so an answer from a node of any other
    /// language is an answer to a question that was never asked.
    pub async fn resolve_receiver_calls(
        &self,
        folder_ids: &[uuid::Uuid],
        calls: &[(sensei_model::languages::fqn::ReceiverHint, String)],
    ) -> Result<Vec<Option<uuid::Uuid>>, String> {
        use std::collections::{HashMap, HashSet};

        use sensei_model::languages::fqn::{ReceiverHint, SEP};
        use sensei_model::languages::rust_receiver::ReceiverType;
        use sensei_model::model::code_graph::facts::Language;

        // The language's own label, from the enum that owns it — not a `const
        // RUST_LANG` in a legacy walker, which is a second place for the string
        // `"rust"` to be decided.
        let rust = Language::Rust.as_str();

        if calls.is_empty() || folder_ids.is_empty() {
            return Ok(vec![None; calls.len()]);
        }

        // ── Hop 1: what type does the receiver have? ────────────────────────
        // The hint names the method whose declared return type answers it, so
        // each distinct one needs a node read: the return type itself, and the
        // method's own type (what `Self` means).
        let probes: Vec<String> = calls
            .iter()
            .map(|(ReceiverHint::ReturnOf(fqn), _)| fqn.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        // `None` = the fqn matched rows that DISAGREE (the same symbol indexed
        // in two scoped folders with different return types). Refused, not
        // averaged.
        //
        // The PARENT's fqn, not its name: it is what `Self` means, and naming
        // the type outright is stronger than naming it by a leaf that twenty
        // nodes in one folder can share.
        let mut hinted: HashMap<String, Option<ReturnAndParent>> = HashMap::new();
        if !probes.is_empty() {
            let rows: Vec<MethodHintRow> = sqlx_core::query_as::query_as(
                "SELECT m.fqn, m.props->>'return_type', t.fqn, m.language
                       FROM sensei.nodes m
                       LEFT JOIN sensei.nodes t ON t.id = m.parent_id
                      WHERE m.folder_id = ANY($1) AND m.fqn = ANY($2)",
            )
            .bind(folder_ids)
            .bind(&probes)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| format!("resolve_receiver_calls (hint probe): {e}"))?;
            for (fqn, return_type, self_fqn, language) in rows {
                // The return-type grammar below is Rust's. Reading a TypeScript
                // or Java return type with it would apply the wrong unwrapping
                // rules, so a non-rust node answers nothing.
                let fact = (language.as_deref() == Some(rust)).then_some((return_type, self_fqn));
                match hinted.entry(fqn) {
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(fact);
                    }
                    std::collections::hash_map::Entry::Occupied(mut e) => {
                        if e.get() != &fact {
                            e.insert(None);
                        }
                    }
                }
            }
        }

        // The type to look under, as an exact FQN where the text gave one and as
        // a bare name only where it did not. Both are carried per want-row so one
        // `unnest` serves the batch; exactly one of the two is ever set.
        type Want = (Option<String>, Option<String>, String);
        let wanted: Vec<Option<Want>> = calls
            .iter()
            .map(|(hint, member)| {
                let ReceiverHint::ReturnOf(fqn) = hint;
                let (return_type, self_fqn) = hinted.get(fqn)?.as_ref()?;
                // `<lang>·<package>·…` — the package of the method whose return
                // type this is, which is the crate any relative path in it is
                // relative to.
                let package = fqn.split(SEP).nth(1).filter(|p| !p.is_empty())?;
                let (tfqn, tname) =
                    match sensei_model::languages::rust_receiver::concrete_receiver_type(
                        return_type.as_deref()?,
                        package,
                    )? {
                        ReceiverType::SelfType => (Some(self_fqn.clone()?), None),
                        ReceiverType::Qualified { module, name } => {
                            (receiver_type_fqn(package, &module, &name), None)
                        }
                        ReceiverType::Bare(name) => (None, Some(name)),
                    };
                Some((tfqn, tname, member.clone()))
            })
            .collect();

        // ── Hop 2: the member under that type ───────────────────────────────
        let pairs: Vec<Want> =
            wanted.iter().flatten().cloned().collect::<HashSet<_>>().into_iter().collect();
        if pairs.is_empty() {
            return Ok(vec![None; calls.len()]);
        }
        let mut type_fqns: Vec<Option<String>> = Vec::with_capacity(pairs.len());
        let mut type_names: Vec<Option<String>> = Vec::with_capacity(pairs.len());
        let mut member_names: Vec<String> = Vec::with_capacity(pairs.len());
        for (f, n, m) in pairs {
            type_fqns.push(f);
            type_names.push(n);
            member_names.push(m);
        }
        // LEFT JOIN, so `n_types` counts every type the want matches whether or
        // not it carries the member. An inner join counted only the types that
        // did, which is what let a disjoint-member pair through.
        type MemberRow = (Option<String>, Option<String>, String, Option<uuid::Uuid>, i64, i64);
        let rows: Vec<MemberRow> = sqlx_core::query_as::query_as(
            "WITH want(tfqn, tname, mname) AS (
                 SELECT * FROM unnest($2::text[], $3::text[], $4::text[])
             )
             SELECT w.tfqn, w.tname, w.mname,
                    (array_agg(m.id) FILTER (WHERE m.id IS NOT NULL))[1],
                    count(DISTINCT m.id), count(DISTINCT t.id)
               FROM want w
               JOIN sensei.nodes t
                 ON t.folder_id = ANY($1)
                AND t.language = 'rust'
                AND t.file_id IS NOT NULL
                AND t.kind::text IN ('struct', 'enum', 'class', 'interface')
                AND ((w.tfqn IS NULL AND t.name = w.tname) OR t.fqn = w.tfqn)
               LEFT JOIN sensei.nodes m
                 ON m.parent_id = t.id
                AND m.folder_id = ANY($1)
                AND m.language = 'rust'
                AND m.file_id IS NOT NULL
                AND m.kind::text IN ('method', 'function')
                AND m.name = w.mname
              GROUP BY w.tfqn, w.tname, w.mname",
        )
        .bind(folder_ids)
        .bind(&type_fqns)
        .bind(&type_names)
        .bind(&member_names)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("resolve_receiver_calls (member probe): {e}"))?;

        let sole: HashMap<Want, uuid::Uuid> = rows
            .into_iter()
            .filter(|(_, _, _, _, members, types)| *members == 1 && *types == 1)
            .filter_map(|(f, n, m, id, _, _)| id.map(|id| ((f, n, m), id)))
            .collect();
        Ok(wanted.iter().map(|w| w.as_ref().and_then(|k| sole.get(k).copied())).collect())
    }

    /// A node that names a DIRECTORY rather than a file — the structural
    /// `module` node the folder pass writes, one per source directory.
    ///
    /// Separate from [`Self::upsert_node`] because the two name different KINDS
    /// of thing and only the caller knows which. R13 made `nodes.file_id` a
    /// foreign key into `sensei.files`; a directory has no `files` row and never
    /// will, so a directory-named node carries `file_id = NULL`. Routing it
    /// through the file writer would make that writer either fail on a correct
    /// call or stop failing closed on an incorrect one — and the second is how
    /// an untracked file gets a node again.
    ///
    /// The directory is kept in `props.dir`. It was the `file_path` column
    /// before, so dropping it would lose the one fact that tells two structural
    /// module nodes apart when their names collide across a monorepo.
    pub async fn upsert_dir_node(
        &self,
        folder_id: &uuid::Uuid,
        kind: &str,
        name: &str,
        dir: &str,
    ) -> Result<uuid::Uuid, String> {
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.nodes(folder_id, kind, name, props)
             VALUES($1, $2::sensei.node_kind, $3, jsonb_build_object('dir', $4::text))
             ON CONFLICT (folder_id, kind, name) WHERE file_id IS NULL AND fqn IS NULL
             DO UPDATE
               SET props = sensei.nodes.props || jsonb_build_object('dir', $4::text),
                   modified_at = now()
             RETURNING id",
        )
        .bind(folder_id)
        .bind(kind)
        .bind(name)
        .bind(dir)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| format!("upsert_dir_node({name}): {e}"))?;
        Ok(row.0)
    }

    /// Upsert a node carrying `is_exported` (the code-symbol path passes the
    /// parser's `pub`/`export` visibility). `is_exported` is written on INSERT and
    /// refreshed on the D3 upsert-then-prune conflict, so a symbol that flips
    /// pub↔private is kept current.
    pub async fn upsert_node(&self, row: &NodeRow<'_>) -> Result<uuid::Uuid, String> {
        // EXHAUSTIVE (#161). A field added to `NodeRow` stops this compiling
        // until someone binds it, and `clippy -D warnings` makes binding it
        // without using it fail too. The nine positional arguments this replaced
        // had neither property — which is how `extract_return_type` ran on every
        // rust function for months while no return type reached a column.
        let NodeRow {
            folder_id,
            kind,
            name,
            file_path,
            parent_id,
            signature,
            line_start,
            line_end,
            is_exported,
        } = row;
        // ON CONFLICT targets nodes_unique_identity (folder_id, file_id, kind, name,
        // parent_id, line_start NULLS NOT DISTINCT). DO UPDATE keeps the row STABLE on
        // re-scans — same UUID whether just inserted or pre-existing (D3 upsert-then-
        // prune) — preserving community_id and degree. It refreshes signature/line_end,
        // and re-nulls `embedding` ONLY when the signature changed: `embed_text` is a
        // function of (kind, name, signature, file), and on a same-identity
        // conflict the first three-of-four are fixed by the key, so `signature` is the
        // only embed input that can change — nulling on that (and preserving it
        // otherwise) keeps embeddings fresh without a separate content_hash column.
        // `language` is derived from the file extension at write time (the single
        // shared mapping). Populating it on THIS legacy path too — every non-Rust +
        // file/section/rationale node flows through here for the whole FQN
        // transition — is what gives the same-language bare-name fallback (plan 0.8)
        // something to filter on. COALESCE on conflict backfills pre-existing rows.
        let language = sensei_model::languages::language_for_path(file_path);
        // R13 / 06 S6: the file row is LOOKED UP and this FAILS CLOSED. A node
        // naming an untracked file is a pipeline bug — stage 3's barrier creates
        // every file row before any parse task exists — and get-or-creating here
        // would mint a `files` row with no mtime, no hash and no parse outcome
        // that the foreign key then certifies.
        //
        // The path stays the parameter because that is what every caller holds;
        // `file_id_for` handles the repo-relative/folder-relative grain change.
        let Some(file_id) = self.file_id_for(folder_id, file_path).await? else {
            return Err(format!(
                "upsert_node({name}): no files row for {file_path} — the walk never \
                 recorded it, so a node naming it cannot be written"
            ));
        };
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.nodes(folder_id, kind, name, file_id, parent_id, signature, line_start, line_end, is_exported, language)
             VALUES($1, $2::sensei.node_kind, $3, $4, $5, $6, $7, $8, $9, $10)
             ON CONFLICT (folder_id, file_id, kind, name, parent_id, line_start) WHERE file_id IS NOT NULL DO UPDATE
               SET signature   = EXCLUDED.signature,
                   line_end    = EXCLUDED.line_end,
                   is_exported = EXCLUDED.is_exported,
                   language    = COALESCE(EXCLUDED.language, nodes.language),
                   embedding   = CASE WHEN nodes.signature IS DISTINCT FROM EXCLUDED.signature
                                      THEN NULL ELSE nodes.embedding END,
                   modified_at = now()
             RETURNING id"
        ).bind(folder_id).bind(kind).bind(name).bind(file_id)
            .bind(parent_id).bind(signature).bind(line_start).bind(line_end).bind(is_exported).bind(language)
            .fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// LOOK UP a node by fqn without creating anything — `None` when absent.
    ///
    /// The counterpart [`Self::upsert_node_by_fqn`] get-or-CREATES, which makes it
    /// unusable for multi-candidate matching: creating a stub on candidate 1 would
    /// satisfy candidate 1 forever, so the real target sitting at candidate 2
    /// could never be found. An import specifier has several plausible fqns (a
    /// `src/`-stripped variant, an unstable language segment), so it needs a
    /// non-mutating probe first and a create only after every candidate misses.
    ///
    /// Folder-scoped, and that scope is load-bearing: fqns are only unique per
    /// folder (`nodes_unique_fqn` is `(folder_id, fqn)`), so an unscoped lookup
    /// would resolve an import to an identically-named module in a DIFFERENT
    /// checkout — and 5 repos here have two checkouts each.
    pub async fn node_id_by_fqn(
        &self,
        folder_id: &uuid::Uuid,
        fqn: &str,
    ) -> Result<Option<uuid::Uuid>, String> {
        let row: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT id FROM sensei.nodes WHERE folder_id = $1 AND fqn = $2",
        )
        .bind(folder_id)
        .bind(fqn)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("node_id_by_fqn: {e}"))?;
        Ok(row.map(|(id,)| id))
    }

    /// The `file` node for a repo-relative path — what a doc's file reference
    /// points at. `None` when the path names nothing indexed.
    ///
    /// Repo-relative on purpose: a doc reference is written relative to the repo
    /// and [`sensei.node_paths`] reports the same grain, so the two match
    /// directly. A path that names nothing indexed simply will not match, which
    /// is the correct answer rather than a failure.
    /// A file's module node — the identity of the file itself (#246). v2 mints
    /// no `kind = 'file'` node, so the old lookup by that kind answered None
    /// for every production file and the doc file-ref arm never resolved.
    /// Resolves ONLY when the file declares exactly one module: inline
    /// submodules make the file's identity ambiguous, and picking one would
    /// publish a guess — the same sole rule as `sole_definition_id_by_name`.
    /// A `.svelte` file's identity is its component symbol (`Function` kind
    /// at the `·mod` FQN, #26), matched by suffix alongside modules.
    pub async fn module_node_id_by_file(
        &self,
        folder_id: &uuid::Uuid,
        rel_path: &str,
    ) -> Result<Option<uuid::Uuid>, String> {
        let rows: Vec<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT n.id FROM sensei.nodes n
               JOIN sensei.node_paths np ON np.node_id = n.id
              WHERE n.folder_id = $1 AND np.file_path = $2
                AND (n.kind = 'module'::sensei.node_kind OR n.fqn LIKE '%·mod')
              LIMIT 2",
        )
        .bind(folder_id)
        .bind(rel_path)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("module_node_id_by_file: {e}"))?;
        Ok(if rows.len() == 1 { Some(rows[0].0) } else { None })
    }

    /// A definition node for `name`, but ONLY when exactly one exists in the
    /// folder. `None` when the name is absent OR ambiguous.
    ///
    /// A doc says `` `handleAuth` `` with no signature and no module path, so an
    /// ambiguous name cannot be resolved — it can only be GUESSED. Picking the
    /// first of several would attach the doc to an arbitrary same-named symbol
    /// and read as a fact; the honest answer is to leave the edge unresolved and
    /// let `target_name` carry the mention. That is why this returns `None` on
    /// ambiguity rather than a best match: two rows means "I don't know which",
    /// which is not the same as an answer.
    ///
    /// Stubs are excluded (`file_path IS NOT NULL`): a doc mention must land on a
    /// definition, not on another unresolved reference to the same name.
    pub async fn sole_definition_id_by_name(
        &self,
        folder_id: &uuid::Uuid,
        name: &str,
    ) -> Result<Option<uuid::Uuid>, String> {
        let rows: Vec<(uuid::Uuid,)> = sqlx_core::query_as::query_as(&format!(
            "SELECT id FROM sensei.nodes
              WHERE folder_id = $1 AND name = $2 AND file_id IS NOT NULL
                AND kind NOT IN ('file'::sensei.node_kind, 'section'::sensei.node_kind)
                AND {ext}
              LIMIT 2",
            ext = sql_is_not_external("fqn"),
        ))
        .bind(folder_id)
        .bind(name)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("sole_definition_id_by_name: {e}"))?;
        // LIMIT 2 is the whole trick: one row is unambiguous, two means ambiguous
        // and we stop counting — no full scan just to learn "more than one".
        Ok(if rows.len() == 1 { Some(rows[0].0) } else { None })
    }

    /// The fqn a node id carries, for a writer that resolved a target by a
    /// lookup and must now hand the merge machinery an identity rather than
    /// an id — a doc mention settled onto a sole definition is the caller.
    pub async fn fqn_by_node_id(&self, node_id: &uuid::Uuid) -> Result<Option<String>, String> {
        let row: Option<(Option<String>,)> =
            sqlx_core::query_as::query_as("SELECT fqn FROM sensei.nodes WHERE id = $1")
                .bind(node_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| format!("fqn_by_node_id: {e}"))?;
        Ok(row.and_then(|(fqn,)| fqn))
    }

    /// Get-or-create a node by its fully-qualified name (SCIP/LSIF moniker model).
    /// A REFERENCE (`def = None`) creates — or returns — an unresolved STUB
    /// (`resolved=false`, NULL `file_id`). A DEFINITION (`def = Some`) creates or
    /// ENRICHES the same `(folder_id, fqn)` node in place: flips `resolved=true` and
    /// fills `file_id`/`signature`/`line_start`/`line_end`/`is_exported`/`parent_id`.
    ///
    /// Monotone + idempotent: a reference NEVER downgrades an already-resolved node
    /// (`resolved = OLD OR NEW`; def-only columns are kept unless the incoming row is
    /// itself a definition), and re-enrichment re-nulls the embedding only when the
    /// signature changed — the same freshness rule as `upsert_node_ex`. Arbiter is
    /// the partial `nodes_unique_fqn` index, so this coexists with the line-based
    /// `nodes_unique_identity`.
    pub async fn upsert_node_by_fqn(&self, node: FqnNode<'_>) -> Result<uuid::Uuid, String> {
        let FqnNode { folder_id, fqn, kind, name, language, def } = node;
        let resolved = def.is_some();
        // A DEFINITION must name a tracked file (R13, 06 S6) — resolved here and
        // FAILING CLOSED. A REFERENCE has no file by construction: it is the
        // unresolved stub, and `file_id` NULL is what makes it one.
        let file_id = match def.as_ref() {
            Some(d) => Some(self.file_id_for(folder_id, d.file_path).await?.ok_or_else(|| {
                format!(
                    "upsert_node_by_fqn({fqn}): no files row for {} — a definition cannot \
                     name an untracked file",
                    d.file_path
                )
            })?),
            None => None,
        };
        let node = FqnNodeRow {
            folder_id,
            fqn,
            kind,
            name,
            language,
            resolved,
            file_id,
            signature: def.as_ref().and_then(|d| d.signature),
            line_start: def.as_ref().and_then(|d| d.line_start),
            line_end: def.as_ref().and_then(|d| d.line_end),
            is_exported: def.as_ref().is_some_and(|d| d.is_exported),
            parent_id: def.as_ref().and_then(|d| d.parent_id),
        };
        let FqnNodeRow {
            folder_id,
            fqn,
            kind,
            name,
            language,
            resolved,
            file_id,
            signature,
            line_start,
            line_end,
            is_exported,
            parent_id,
        } = &node;

        let inserted: Result<(uuid::Uuid,), sqlx_core::error::Error> = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.nodes
                 (folder_id, fqn, kind, name, language, resolved,
                  file_id, signature, line_start, line_end, is_exported, parent_id)
             VALUES($1, $2, $3::sensei.node_kind, $4, $5, $6, $7, $8, $9, $10, $11, $12)
             ON CONFLICT (folder_id, fqn) WHERE fqn IS NOT NULL DO UPDATE
               SET resolved    = nodes.resolved OR EXCLUDED.resolved,
                   kind        = CASE WHEN EXCLUDED.resolved THEN EXCLUDED.kind ELSE nodes.kind END,
                   file_id     = COALESCE(EXCLUDED.file_id, nodes.file_id),
                   signature   = CASE WHEN EXCLUDED.resolved THEN EXCLUDED.signature ELSE nodes.signature END,
                   line_start  = CASE WHEN EXCLUDED.resolved THEN EXCLUDED.line_start ELSE nodes.line_start END,
                   line_end    = CASE WHEN EXCLUDED.resolved THEN EXCLUDED.line_end ELSE nodes.line_end END,
                   is_exported = CASE WHEN EXCLUDED.resolved THEN EXCLUDED.is_exported ELSE nodes.is_exported END,
                   parent_id   = COALESCE(EXCLUDED.parent_id, nodes.parent_id),
                   language    = COALESCE(EXCLUDED.language, nodes.language),
                   embedding   = CASE WHEN EXCLUDED.resolved
                                       AND nodes.signature IS DISTINCT FROM EXCLUDED.signature
                                      THEN NULL ELSE nodes.embedding END,
                   modified_at = now()
             RETURNING id"
        )
        .bind(folder_id).bind(fqn).bind(kind).bind(name).bind(language).bind(resolved)
        .bind(file_id).bind(signature).bind(line_start).bind(line_end).bind(is_exported).bind(parent_id)
        .fetch_one(&self.pool).await;

        let row: (uuid::Uuid,) = match inserted {
            Ok(r) => r,
            Err(e) if is_identity_conflict(&e) => {
                // The row already exists under a DIFFERENT fqn: `ON CONFLICT
                // (folder_id, fqn)` above can't see it, so the insert fell through
                // to a raw INSERT and hit `nodes_unique_identity`
                // (folder_id, file_id, kind, name, parent_id, line_start).
                //
                // This happens whenever a node's fqn SHAPE changes for a file that
                // was already indexed — e.g. the module container's fqn language
                // segment is derived from the parse output, so it flips when a parse
                // stops yielding top-level defs. Without this branch the write fails
                // forever: process_file returns Err, fail_folder withholds the
                // `files` row, the reconcile re-drives the folder every tick, and the
                // folder never leaves `failed`.
                //
                // Adopt the existing row by re-pointing its fqn at the new value.
                // Keyed on the identity columns so we update exactly the row that
                // blocked us — NULLS NOT DISTINCT mirrors the index semantics.
                match self.adopt_node_by_identity(&node).await {
                    Ok(r) => r,
                    // ANOTHER FILE IN THIS FOLDER ALREADY OWNS THIS FQN, so the
                    // adoption cannot re-point this row at it.
                    //
                    // That is not a corruption to reject — it is what an fqn
                    // MEANS. A reference mints its target from what the call site
                    // can see (for kotlin, the package and the name) with no
                    // knowledge of which file holds the definition, so the
                    // definition side cannot add path information to
                    // disambiguate without making the two sides mint different
                    // strings and never match. N files therefore legitimately
                    // map to one fqn, and one fqn must resolve to one node.
                    //
                    // Android build variants are the real case: one `Color.kt`
                    // per variant, each declaring `val colorPrimary` in one
                    // package. Measured over a 245-file repo: 423 top-level
                    // declarations, 26 colliding, all 26 `val`.
                    //
                    // Erroring here was a POISON PILL, not a safeguard:
                    // `process_file` returned Err, `fail_folder` withheld the
                    // `files` row, the reconcile re-drove the folder every tick,
                    // and the whole repo never finished indexing.
                    // Reuses the existing `node_id_by_fqn`. A holder that the
                    // constraint just reported but the SELECT cannot find is a
                    // genuine inconsistency, so it errors rather than invents an id.
                    Err(e) if is_fqn_conflict(&e) => {
                        let id = self.node_id_by_fqn(folder_id, fqn).await?.ok_or_else(|| {
                            format!("fqn {fqn} reported as taken but no holder found ({name})")
                        })?;
                        (id,)
                    }
                    // THE IDENTITY SEARCH CAN COME BACK EMPTY, and that is not
                    // a corruption — it is the two update rules disagreeing.
                    //
                    // The `DO UPDATE` above sets
                    // `parent_id = COALESCE(EXCLUDED.parent_id, nodes.parent_id)`
                    // and guards `kind`/`line_start` on `resolved`, so the row
                    // it BECOMES — and therefore the row it collides with on
                    // `nodes_unique_identity` — can carry old values where the
                    // adopt below searches with new ones. It then matches
                    // nothing.
                    //
                    // `fetch_one` turned that into `RowNotFound` and failed the
                    // WHOLE FILE: `fail_folder` withheld the `files` row and the
                    // reconcile re-drove the folder every tick. MEASURED at 44
                    // files in one day. Exactly the poison pill the arm above
                    // describes, on the path that did not get the treatment.
                    //
                    // The answer does not need to know WHICH column disagreed:
                    // `ON CONFLICT (folder_id, fqn)` already matched a row by
                    // fqn, so that row is the one this upsert is about.
                    Err(sqlx_core::error::Error::RowNotFound) => {
                        let id = self.node_id_by_fqn(folder_id, fqn).await?.ok_or_else(|| {
                            format!(
                                "adopt node by identity ({name}): no row holds {fqn} either — \
                                 the conflict and the graph disagree"
                            )
                        })?;
                        (id,)
                    }
                    Err(e) => return Err(format!("adopt node by identity ({name}): {e}")),
                }
            }
            Err(e) => return Err(e.to_string()),
        };
        Ok(row.0)
    }

    /// Re-point an existing node's `fqn` when an fqn-keyed upsert collided with
    /// `nodes_unique_identity`. Matches on the identity columns using
    /// `IS NOT DISTINCT FROM` so NULL `parent_id`/`line_start` compare equal, the
    /// same way the index's `NULLS NOT DISTINCT` does.
    async fn adopt_node_by_identity(
        &self,
        node: &FqnNodeRow<'_>,
    ) -> Result<(uuid::Uuid,), sqlx_core::error::Error> {
        let FqnNodeRow {
            folder_id,
            fqn,
            kind,
            name,
            language,
            resolved,
            file_id,
            signature,
            line_start,
            line_end,
            is_exported,
            parent_id,
        } = node;
        sqlx_core::query_as::query_as(
            "UPDATE sensei.nodes SET
                 fqn         = $2,
                 resolved    = resolved OR $6,
                 kind        = CASE WHEN $6 THEN $3::sensei.node_kind ELSE kind END,
                 signature   = CASE WHEN $6 THEN $8 ELSE signature END,
                 line_end    = CASE WHEN $6 THEN $10 ELSE line_end END,
                 is_exported = CASE WHEN $6 THEN $11 ELSE is_exported END,
                 language    = COALESCE($5, language),
                 embedding   = CASE WHEN $6 AND signature IS DISTINCT FROM $8
                                    THEN NULL ELSE embedding END,
                 modified_at = now()
               WHERE folder_id = $1
                 AND file_id    IS NOT DISTINCT FROM $7
                 AND kind       = $3::sensei.node_kind
                 AND name       = $4
                 AND parent_id  IS NOT DISTINCT FROM $12
                 AND line_start IS NOT DISTINCT FROM $9
             RETURNING id",
        )
        .bind(folder_id)
        .bind(fqn)
        .bind(kind)
        .bind(name)
        .bind(language)
        .bind(resolved)
        .bind(file_id)
        .bind(signature)
        .bind(line_start)
        .bind(line_end)
        .bind(is_exported)
        .bind(parent_id)
        .fetch_one(&self.pool)
        .await
    }

    /// Get-or-create a first-class `lib_symbol` node for an EXTERNAL reference (a
    /// dependency's symbol), grouped under a per-package `lib_package` container so
    /// the graph shows "what we depend on and how much" (blueprint Fix 1, case 2).
    /// Both are `resolved=true` (the external symbol IS its own definition) with
    /// NULL `file_path` (no local file); the symbol's `parent_id` is its container.
    /// Owned by the referencing repo-root `folder_id` so they cascade with it.
    /// Stable ids across repeated references (arbiter = `nodes_unique_fqn`).
    /// Distinct import targets with their edge and resolved counts.
    ///
    /// DISTINCT on purpose: 136,484 import edges reduce to 15,533 distinct targets,
    /// so the caller classifies 15k strings instead of 136k rows. The
    /// classification itself stays in Rust
    /// ([`sensei_model::languages::import_target::classify_import`]) — one owner. A SQL
    /// copy of the rule is how the scan exclusion resolver came to gate the watcher
    /// while pruning nothing.
    ///
    /// Propagates a read failure: an empty breakdown would report a codebase with
    /// no dependencies, which no codebase has.
    pub async fn import_target_counts(&self) -> Result<Vec<(Option<String>, i64, i64)>, String> {
        // `target_name` IS NULL for a resolved import, and the count of those is
        // not small: resolving ERASES the name (the `target_id` xor
        // `target_name` invariant), so 25,788 of 136,573 import edges carry no
        // name at all.
        //
        // This used to `COALESCE(target_name, '')`, justified by a comment
        // reading "MEASURED non-null on all 136,484 import edges". That was true
        // when written — imports were 0% resolved then. As imports began
        // resolving, every resolved row collapsed into one `target = ''` group,
        // and `classify_import("")` reported the lot as a single external
        // package: `/api/graph/imports` said external 136,329 / local 244 when
        // the truth was 110,785 / 25,788. A measurement that drifts as the thing
        // it measures improves is worse than none.
        //
        // `None` therefore MEANS resolved, and the caller must not classify it
        // as a string. Grouped by target rather than by class so the
        // classification stays in Rust (`classify_import`) with one owner.
        sqlx_core::query_as::query_as(
            "SELECT target_name AS target,
                    count(*) AS edges,
                    count(*) FILTER (WHERE target_id IS NOT NULL) AS resolved
               FROM sensei.edges
              WHERE kind = 'imports'
              GROUP BY 1",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("import_target_counts: {e}"))
    }

    pub async fn upsert_lib_node_by_fqn(
        &self,
        lib_node: &LibNodeRow<'_>,
    ) -> Result<uuid::Uuid, String> {
        let &LibNodeRow { folder_id, fqn, name, package, language } = lib_node;
        // One `package` container per dependency (fqn = `lib·<package>`).
        //
        // D12: the kind says WHAT — a package is a package whether it is ours or
        // a dependency's. The `lib·` fqn prefix is what says it came from
        // outside, and `fqn::SQL_IS_EXTERNAL` is the one test for that.
        let pkg_fqn = format!("lib{}{}", sensei_model::languages::fqn::SEP, package);
        let container: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.nodes
                 (folder_id, fqn, kind, name, resolved, props, language)
             VALUES($1, $2, 'package'::sensei.node_kind, $3, true,
                    jsonb_build_object('package', $3::text), $4)
             ON CONFLICT (folder_id, fqn) WHERE fqn IS NOT NULL DO UPDATE
               SET resolved = true,
                   language = COALESCE(nodes.language, EXCLUDED.language),
                   -- Moved only when this write CHANGED something. A bare
                   -- `now()` made every re-scan of an unchanged file churn two
                   -- rows per external dependency; nothing noticed while only
                   -- calls reached library surface, and imports placing there
                   -- (#242) is what surfaced it.
                   --
                   -- `DO UPDATE ... WHERE` would be the shorter spelling and is
                   -- wrong here: a skipped update returns no row, and the
                   -- RETURNING is what the caller parents the symbol on.
                   modified_at = CASE
                     WHEN nodes.resolved IS NOT TRUE
                       OR (nodes.language IS NULL AND EXCLUDED.language IS NOT NULL)
                     THEN now() ELSE nodes.modified_at END
             RETURNING id",
        )
        .bind(folder_id)
        .bind(&pkg_fqn)
        .bind(package)
        .bind(language)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        // The symbol, parented under its package container.
        //
        // `unknown` and not a guessed kind (D12): this mints a node for an
        // import target that resolved to nothing first-party, and an import
        // names a thing without saying what KIND of thing it is. `unknown` is a
        // value that MEANS not-yet-known; reusing a real kind here would state
        // something the use site never revealed.
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.nodes
                 (folder_id, fqn, kind, name, resolved, parent_id, props, language)
             VALUES($1, $2, 'unknown'::sensei.node_kind, $3, true, $4,
                    jsonb_build_object('package', $5::text), $6)
             ON CONFLICT (folder_id, fqn) WHERE fqn IS NOT NULL DO UPDATE
               SET resolved    = true,
                   parent_id   = COALESCE(EXCLUDED.parent_id, nodes.parent_id),
                   props       = nodes.props || jsonb_build_object('package', $5::text),
                   -- First writer wins: a lib fqn is language-scoped by
                   -- construction, so a later NULL must not erase it.
                   language    = COALESCE(nodes.language, EXCLUDED.language),
                   -- Moved only when this write CHANGED something — see the
                   -- container insert above. Each arm names the SET expression
                   -- directly below it, so a column that stops being written
                   -- cannot leave a stale condition behind.
                   modified_at = CASE
                     WHEN nodes.resolved IS NOT TRUE
                       OR (nodes.parent_id IS NULL AND EXCLUDED.parent_id IS NOT NULL)
                       OR (nodes.language IS NULL AND EXCLUDED.language IS NOT NULL)
                       OR nodes.props IS DISTINCT FROM
                            (nodes.props || jsonb_build_object('package', $5::text))
                     THEN now() ELSE nodes.modified_at END
             RETURNING id",
        )
        .bind(folder_id)
        .bind(fqn)
        .bind(name)
        .bind(container.0)
        .bind(package)
        .bind(language)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// External dependencies referenced by a repo — one row per `lib_package` with
    /// how many of its symbols the repo actually uses (`{package, symbol_count}`).
    /// The graph-visible "what we depend on and how much".
    pub async fn list_dependencies(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(String, i64)> = sqlx_core::query_as::query_as(&format!(
            "SELECT p.name, count(s.id)
               FROM sensei.nodes p
               LEFT JOIN sensei.nodes s
                 ON s.folder_id = p.folder_id
                AND s.parent_id = p.id
                AND {symbol_ext}
              WHERE p.folder_id = $1 AND {package_ext}
                AND p.kind = 'package'::sensei.node_kind
              GROUP BY p.name
              ORDER BY count(s.id) DESC, p.name",
            symbol_ext = sql_is_external("s.fqn"),
            package_ext = sql_is_external("p.fqn"),
        ))
        .bind(folder_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(package, symbol_count)| {
            serde_json::json!({ "package": package, "symbol_count": symbol_count })
        }).collect())
    }

    pub async fn get_nodes_by_folder(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        self.get_nodes_scoped(std::slice::from_ref(folder_id)).await
    }

    /// Nodes in a folder that still need an embedding, restricted to the kinds
    /// worth embedding (code symbols + files + doc sections). Returns
    /// `(id, kind, name, signature, file_path)` — the fields needed to build the
    /// embedding text. Used by the `EmbedNodes` task.
    pub async fn nodes_without_embeddings(
        &self,
        folder_id: &uuid::Uuid,
        limit: i64,
    ) -> Result<Vec<(uuid::Uuid, String, String, Option<String>, String)>, String> {
        let rows: Vec<(uuid::Uuid, String, String, Option<String>, String)> =
            sqlx_core::query_as::query_as(
                "SELECT n.id, n.kind::text, n.name, n.signature, np.file_path
                   FROM sensei.nodes n
                   JOIN sensei.node_paths np ON np.node_id = n.id
                  WHERE n.folder_id = $1
                    AND n.embedding IS NULL
                    AND n.kind IN ('file','function','method','class','interface',
                                   'type','const','enum','enum_variant','section',
                                   'struct','component','hook','doc','extension')
                  ORDER BY np.file_path, n.line_start
                  LIMIT $2",
            )
            .bind(folder_id)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// Store a node's vector embedding. The slice is rendered to pgvector's text
    /// form (`[v1,v2,...]`) and cast to `vector`, so no pgvector crate is needed.
    pub async fn set_node_embedding(
        &self,
        node_id: &uuid::Uuid,
        embedding: &[f32],
    ) -> Result<(), String> {
        let buf = vector_literal(embedding);
        sqlx_core::query::query("UPDATE sensei.nodes SET embedding = $1::vector WHERE id = $2")
            .bind(buf)
            .bind(node_id)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Semantic nearest-neighbour search over node embeddings, scoped to the
    /// given folders + node kinds. Reuses the same pgvector cosine-distance
    /// operator (`<=>`), ordering by ascending distance so
    /// the most semantically similar nodes come first. The query embedding is
    /// rendered with `vector_literal` and cast to `vector`, matching how
    /// `set_node_embedding` stores node vectors. Bounded by `limit` so it never
    /// materially slows the common query path. Returns
    /// `(id, name, file_path, signature, line_start)` — the fields the query
    /// handler projects into function/type hits for fusion with lexical results.
    /// Embedding nearest-neighbour search, bounded by cosine distance.
    ///
    /// `max_distance` is not optional and not cosmetic. An ANN query returns its
    /// `limit` nearest neighbours HOWEVER FAR AWAY they are, so without a bound a
    /// query naming a symbol that does not exist still yields a full, confident
    /// list of whatever happened to be closest — a fabricated answer the caller
    /// cannot tell from a real one. The bound is what makes "nothing matched"
    /// expressible.
    ///
    /// The distance is returned alongside each row rather than discarded: rank
    /// position cannot tell a caller whether hit #1 is an exact match or merely
    /// the least-bad of a bad set, and only the score can.
    pub async fn semantic_search_nodes(
        &self,
        q: &NodeSearch<'_>,
    ) -> Result<Vec<(uuid::Uuid, String, String, Option<String>, Option<i32>, f64)>, String> {
        let &NodeSearch { folder_ids, query_embedding, kinds, limit, max_distance } = q;
        if folder_ids.is_empty() || query_embedding.is_empty() || kinds.is_empty() {
            return Ok(Vec::new());
        }
        let vec_literal = vector_literal(query_embedding);
        let kind_strs: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
        let rows: Vec<SemanticNodeRow> = sqlx_core::query_as::query_as(
            "SELECT n.id, n.name, np.file_path, n.signature, n.line_start,
                        (n.embedding <=> $2::vector)::float8 AS distance
                   FROM sensei.nodes n
                   LEFT JOIN sensei.node_paths np ON np.node_id = n.id
                  WHERE n.folder_id = ANY($1::uuid[])
                    AND n.kind::text = ANY($3::text[])
                    AND n.embedding IS NOT NULL
                    AND (n.embedding <=> $2::vector) <= $5
                  ORDER BY n.embedding <=> $2::vector
                  LIMIT $4",
        )
        .bind(folder_ids)
        .bind(vec_literal)
        .bind(kind_strs)
        .bind(limit)
        .bind(max_distance)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// The structural arm of hybrid search (sensei-core#93): nodes
    /// adjacent to any seed in the call graph — callees AND callers,
    /// since "where do we do X" is answered by both directions —
    /// weighted by edge count, seeds themselves excluded.
    ///
    /// Empty seeds (or folders, or kinds) are an empty answer, never an
    /// error: a query whose other arms produced nothing has no seeds to
    /// expand, and the fusion layer degrades to those arms alone.
    /// Ranking by weight is the arm's whole opinion; reciprocal-rank
    /// fusion (`engine::analysis::fusion`) turns this order into the
    /// structural contribution.
    pub async fn structural_neighbours(
        &self,
        q: &StructuralNeighbours<'_>,
    ) -> Result<Vec<(uuid::Uuid, String, Option<String>, i64)>, String> {
        let &StructuralNeighbours { folder_ids, seed_ids, kinds, limit } = q;
        if folder_ids.is_empty() || seed_ids.is_empty() || kinds.is_empty() || limit <= 0 {
            return Ok(Vec::new());
        }
        let kind_strs: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
        let rows: Vec<(uuid::Uuid, String, Option<String>, i64)> = sqlx_core::query_as::query_as(
            "SELECT n.id, n.name, np.file_path, count(*)::bigint AS weight
                   FROM sensei.edges e
                   JOIN sensei.nodes n
                     ON n.id = CASE WHEN e.source_id = ANY($2::uuid[]) THEN e.target_id
                                    ELSE e.source_id END
                   LEFT JOIN sensei.node_paths np ON np.node_id = n.id
                  WHERE e.folder_id = ANY($1::uuid[])
                    AND n.folder_id = ANY($1::uuid[])
                    AND n.kind::text = ANY($3::text[])
                    AND n.id <> ALL($2::uuid[])
                    AND (e.source_id = ANY($2::uuid[]) OR e.target_id = ANY($2::uuid[]))
                  GROUP BY n.id, n.name, np.file_path
                  ORDER BY weight DESC, n.name
                  LIMIT $4",
        )
        .bind(folder_ids)
        .bind(seed_ids)
        .bind(kind_strs)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("structural_neighbours: {e}"))?;
        Ok(rows)
    }

    /// Cosine distance from `query_embedding` to each of `node_ids`.
    ///
    /// The lexical search arm matches by substring, so it returns rows carrying
    /// no notion of how good a hit is. Every searchable node has an embedding,
    /// which means the same measure that ranks a semantic candidate can score a
    /// lexical one — and that is what lets a coincidental substring collision be
    /// told apart from the real answer.
    ///
    /// A row with no embedding is simply absent from the result rather than
    /// defaulted: the caller keeps such a hit unscored, because "cannot judge"
    /// and "scored badly" are different answers.
    pub async fn embedding_distances(
        &self,
        node_ids: &[uuid::Uuid],
        query_embedding: &[f32],
    ) -> Result<Vec<(uuid::Uuid, f64)>, String> {
        if node_ids.is_empty() || query_embedding.is_empty() {
            return Ok(Vec::new());
        }
        let vec_literal = vector_literal(query_embedding);
        let rows: Vec<(uuid::Uuid, f64)> = sqlx_core::query_as::query_as(
            "SELECT id, (embedding <=> $2::vector)::float8 AS distance
               FROM sensei.nodes
              WHERE id = ANY($1::uuid[]) AND embedding IS NOT NULL",
        )
        .bind(node_ids)
        .bind(vec_literal)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// Resolve nodes to their on-disk locations for snippet extraction, keyed by
    /// id. Returns `(id, abs_path, file_path, line_start, line_end, kind, name,
    /// signature)` — the repo's `abs_path` joined with the node `file_path` is the
    /// file to read, and the line range bounds the snippet. Missing line info
    /// falls back to line 1 (a one-line snippet). Used by `context_pack`.
    #[allow(clippy::type_complexity)]
    pub async fn node_locations(
        &self,
        ids: &[uuid::Uuid],
    ) -> Result<Vec<(uuid::Uuid, String, String, i32, i32, String, String, Option<String>)>, String>
    {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        sqlx_core::query_as::query_as(
            "SELECT n.id, f.abs_path, np.file_path,
                    COALESCE(n.line_start, 1),
                    COALESCE(n.line_end, n.line_start, 1),
                    n.kind::text, n.name, n.signature
               FROM sensei.nodes n
               JOIN sensei.node_paths np ON np.node_id = n.id
               JOIN sensei.folders f ON f.id = n.folder_id
              WHERE n.id = ANY($1::uuid[])",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    /// Abs paths of folders that still have embeddable nodes without an
    /// embedding. Used by the backfill endpoint to enqueue `EmbedNodes` for
    /// already-indexed folders (which a normal incremental scan won't revisit).
    pub async fn folders_with_pending_embeddings(&self) -> Result<Vec<String>, String> {
        let rows: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT DISTINCT f.abs_path
               FROM sensei.nodes n
               JOIN sensei.folders f ON f.id = n.folder_id
              WHERE n.embedding IS NULL
                AND n.file_id IS NOT NULL
                AND n.kind IN ('file','function','method','class','interface',
                               'type','const','enum','enum_variant','section',
                               'struct','component','hook','doc','extension')",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(p,)| p).collect())
    }

    pub async fn get_nodes_by_file(
        &self,
        folder_id: &uuid::Uuid,
        file_path: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<NodeOutline> = sqlx_core::query_as::query_as(
            "SELECT n.id, n.kind::text, n.name, n.parent_id, n.line_start
               FROM sensei.nodes n
               JOIN sensei.node_paths np ON np.node_id = n.id
              WHERE n.folder_id = $1 AND np.file_path = $2
              ORDER BY n.line_start",
        )
        .bind(folder_id)
        .bind(file_path)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, kind, name, pid, ls)| {
            serde_json::json!({ "id": id, "kind": kind, "name": name, "parent_id": pid, "line_start": ls })
        }).collect())
    }

    pub async fn delete_nodes_by_folder(&self, folder_id: &uuid::Uuid) -> Result<(), String> {
        sqlx_core::query::query("DELETE FROM sensei.nodes WHERE folder_id = $1")
            .bind(folder_id)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn update_node_community(
        &self,
        node_id: &uuid::Uuid,
        community_id: i32,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE sensei.nodes SET community_id = $2, modified_at = now() WHERE id = $1",
        )
        .bind(node_id)
        .bind(community_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ── Edges ────────────────────────────────────────────────────────

    /// Insert (or upsert) an edge (D1). Edges carry an identity via two partial
    /// unique indexes, so a repeated identical insert returns the SAME row
    /// instead of duplicating. Branches on `target_id`: a resolved edge is keyed
    /// by its target node; an unresolved edge by `(target_name, target_file)`.
    /// `DO UPDATE SET modified_at = now()` (not `DO NOTHING`) so `RETURNING id`
    /// is always the surviving row's id.
    /// Insert an edge with no props. Thin wrapper over
    /// [`Self::insert_edge_with_props`] so there is exactly ONE pair of
    /// edge-INSERT statements in the tree.
    pub async fn insert_edge(
        &self,
        folder_id: &uuid::Uuid,
        source_id: &uuid::Uuid,
        target: EdgeTarget<'_>,
        kind: &str,
    ) -> Result<uuid::Uuid, String> {
        self.insert_edge_with_props(&EdgeRow {
            folder_id,
            source_id,
            target,
            kind,
            props: &serde_json::json!({}),
        })
        .await
    }

    /// Insert an edge carrying `props`.
    ///
    /// `props` MERGES (`edges.props || EXCLUDED.props`) rather than replacing,
    /// the same idiom `set_node_props` uses. An edge is re-inserted on every
    /// rescan, so a later caller that knows less about it must not erase what an
    /// earlier one recorded.
    ///
    /// Needed because `implements` carries two distinct facts — Java-style
    /// interface implementation and a Rust trait impl — told apart only by
    /// `props.relation`. Before this, no code path named the column at all.
    pub async fn insert_edge_with_props(&self, edge: &EdgeRow<'_>) -> Result<uuid::Uuid, String> {
        let &EdgeRow { folder_id, source_id, target, kind, props } = edge;
        let row: (uuid::Uuid,) = if let EdgeTarget::Node(tid) = target {
            sqlx_core::query_as::query_as(
                // The verdict is DERIVED HERE, not left to the merge path. A
                // first insert never goes through `merge_occurrences`, so the
                // column stayed NULL on every edge the indexer created and only
                // filled in if something later merged into it. Measured while
                // fixing this: of 130,614 edges touched in ten minutes, 14,217
                // carried a verdict.
                //
                // On conflict it recomputes from `edges.props || EXCLUDED.props`
                // — the SAME expression the props column is set to, spelled once
                // per statement — because a verdict derived from only the new
                // half would contradict the props it claims to summarise.
                "INSERT INTO sensei.edges(folder_id, source_id, target_id, kind, props,
                                          resolved_via, unresolved_reason)
                 VALUES($1, $2, $3, $4::sensei.edge_kind, $5,
                        sensei.edge_verdict($5 -> 'occurrences', 'code_graph_rung', 'rung'),
                        sensei.edge_verdict($5 -> 'occurrences', 'code_graph', 'reason'))
                 ON CONFLICT (folder_id, source_id, target_id, kind) WHERE target_id IS NOT NULL
                   DO UPDATE SET modified_at = now()
                               , props = edges.props || EXCLUDED.props
                               , resolved_via = sensei.edge_verdict(
                                     (edges.props || EXCLUDED.props) -> 'occurrences',
                                     'code_graph_rung', 'rung')
                               , unresolved_reason = sensei.edge_verdict(
                                     (edges.props || EXCLUDED.props) -> 'occurrences',
                                     'code_graph', 'reason')
                 RETURNING id",
            )
            .bind(folder_id)
            .bind(source_id)
            .bind(tid)
            .bind(kind)
            .bind(props)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| e.to_string())?
        } else {
            let EdgeTarget::Unresolved { name: target_name, file: target_file } = target else {
                unreachable!("the resolved target took the branch above")
            };
            sqlx_core::query_as::query_as(
                // Same derivation as the resolved branch above; the two must stay
                // in step. An UNRESOLVED edge is the one that most needs its
                // reason on the column — it is the population every gap report
                // groups by, and grouping four million rows through a jsonpath
                // reduction in a view is what promoting it to a column avoided.
                "INSERT INTO sensei.edges(folder_id, source_id, target_name, target_file, kind, props,
                                          resolved_via, unresolved_reason)
                 VALUES($1, $2, $3, $4, $5::sensei.edge_kind, $6,
                        sensei.edge_verdict($6 -> 'occurrences', 'code_graph_rung', 'rung'),
                        sensei.edge_verdict($6 -> 'occurrences', 'code_graph', 'reason'))
                 ON CONFLICT (folder_id, source_id, target_name, target_file, kind) WHERE target_id IS NULL
                   DO UPDATE SET modified_at = now()
                               , props = edges.props || EXCLUDED.props
                               , resolved_via = sensei.edge_verdict(
                                     (edges.props || EXCLUDED.props) -> 'occurrences',
                                     'code_graph_rung', 'rung')
                               , unresolved_reason = sensei.edge_verdict(
                                     (edges.props || EXCLUDED.props) -> 'occurrences',
                                     'code_graph', 'reason')
                 RETURNING id"
            ).bind(folder_id).bind(source_id).bind(target_name).bind(target_file).bind(kind).bind(props)
                .fetch_one(&self.pool).await.map_err(|e| e.to_string())?
        };
        Ok(row.0)
    }

    pub async fn get_callers(
        &self,
        node_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, uuid::Uuid, String)> = sqlx_core::query_as::query_as(
            "SELECT e.id, e.source_id, e.kind::text FROM sensei.edges e WHERE e.target_id = $1 AND e.kind = 'calls'::sensei.edge_kind"
        ).bind(node_id).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, src, kind)| {
            serde_json::json!({ "edge_id": id, "caller_id": src, "kind": kind })
        }).collect())
    }

    pub async fn get_callees(
        &self,
        node_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, Option<uuid::Uuid>, Option<String>, String)> = sqlx_core::query_as::query_as(
            "SELECT e.id, e.target_id, e.target_name, e.kind::text FROM sensei.edges e WHERE e.source_id = $1 AND e.kind = 'calls'::sensei.edge_kind"
        ).bind(node_id).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, tgt, name, kind)| {
            serde_json::json!({ "edge_id": id, "callee_id": tgt, "callee_name": name, "kind": kind })
        }).collect())
    }

    /// Promote an unresolved edge to a resolved `target_id` (D1) — conflict-safe
    /// against `edges_unique_resolved`. If a resolved edge with the same
    /// `(folder_id, source_id, target_id, kind)` already exists, updating this
    /// row into it would violate the unique index; instead we MERGE — the UPDATE
    /// is guarded by a `NOT EXISTS`, and when it changes 0 rows (a dup exists, or
    /// the edge is already gone) we delete this now-redundant unresolved edge.
    ///
    /// The guard-then-delete is not one transaction, which is safe under the
    /// single-writer-per-folder invariant (W5/D6e): a folder's graph writes run as
    /// one barrier task at a time and the unique index is folder-scoped — so no
    /// concurrent resolve can race the `NOT EXISTS`.
    pub async fn resolve_edge(
        &self,
        edge_id: &uuid::Uuid,
        target_id: &uuid::Uuid,
    ) -> Result<(), String> {
        let res = sqlx_core::query::query(
            "UPDATE sensei.edges e
                SET target_id = $2, modified_at = now()
              WHERE e.id = $1
                AND NOT EXISTS (
                    SELECT 1 FROM sensei.edges d
                     WHERE d.folder_id = e.folder_id
                       AND d.source_id = e.source_id
                       AND d.target_id = $2
                       AND d.kind = e.kind
                       AND d.id <> e.id)",
        )
        .bind(edge_id)
        .bind(target_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        if res.rows_affected() == 0 {
            // A resolved edge to the same target already exists (or this edge is
            // already gone): this unresolved edge is redundant — drop it so the
            // graph converges to the single resolved edge.
            sqlx_core::query::query("DELETE FROM sensei.edges WHERE id = $1")
                .bind(edge_id)
                .execute(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Replace a folder's entire edge set of one `kind` with `edges`, in ONE
    /// transaction (D2): DELETE every edge of that kind for the folder, then
    /// insert the current set. This makes a derived kind (e.g. `covers`) a pure
    /// function of the current tree — stale relations vanish instead of
    /// accumulating — and the single transaction means a crash can't leave the
    /// folder with a half-replaced (or empty) set: it either fully commits the
    /// new set or rolls back to the old one. Idempotent: re-running with the same
    /// set yields the same rows (the per-edge `ON CONFLICT` also absorbs a
    /// duplicate pair within the input set).
    pub async fn replace_edges_of_kind(
        &self,
        folder_id: &uuid::Uuid,
        kind: &str,
        edges: &[EdgeSpec],
    ) -> Result<(), String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        sqlx_core::query::query(
            "DELETE FROM sensei.edges WHERE folder_id = $1 AND kind = $2::sensei.edge_kind",
        )
        .bind(folder_id)
        .bind(kind)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        for e in edges {
            if let Some(tid) = e.target_id {
                sqlx_core::query::query(
                    "INSERT INTO sensei.edges(folder_id, source_id, target_id, kind)
                     VALUES($1, $2, $3, $4::sensei.edge_kind)
                     ON CONFLICT (folder_id, source_id, target_id, kind) WHERE target_id IS NOT NULL
                       DO UPDATE SET modified_at = now()",
                )
                .bind(folder_id)
                .bind(e.source_id)
                .bind(tid)
                .bind(kind)
                .execute(&mut *tx)
                .await
                .map_err(|e2| e2.to_string())?;
            } else {
                sqlx_core::query::query(
                    "INSERT INTO sensei.edges(folder_id, source_id, target_name, target_file, kind)
                     VALUES($1, $2, $3, $4, $5::sensei.edge_kind)
                     ON CONFLICT (folder_id, source_id, target_name, target_file, kind) WHERE target_id IS NULL
                       DO UPDATE SET modified_at = now()"
                ).bind(folder_id).bind(e.source_id).bind(e.target_name.as_deref()).bind(e.target_file.as_deref()).bind(kind)
                    .execute(&mut *tx).await.map_err(|e2| e2.to_string())?;
            }
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Collect unresolved reference stubs that nothing points at any more.
    ///
    /// A stub is a node with NO `file_path` and a kind other than
    /// `lib_symbol`/`lib_package` — the `unknown` locality in
    /// `sensei.graph_nodes`. It is minted by `upsert_node_by_fqn` when a reference
    /// resolves to a name no definition backs, and until now nothing could remove
    /// one: `prune_file_nodes` filters `file_path = $2`, which no stub can match.
    /// 84,446 accumulated. That absence is also why "stub count → 0" could not be
    /// driven by fixing the parsers alone — they stopped CREATING stubs, but the
    /// existing rows had no exit.
    ///
    /// TWO GUARDS, both load-bearing:
    ///
    /// * **Still referenced.** A stub with any edge is evidence that a reference
    ///   exists, even though its target is unknown. Dropping it would silently
    ///   lose the reference; it becomes collectable once the referencing file is
    ///   reindexed (`delete_edges_from_sources` drops the old edge, and the fixed
    ///   resolvers do not create a replacement). Measured 2026-09-01: 27,740 of
    ///   84,446 are already edge-free, the rest convert as their callers reindex.
    ///
    /// * **Has children.** `nodes.parent_id` cascades on delete, and live there are
    ///   42 stub parents carrying 574 REAL internal method nodes with file paths.
    ///   An unguarded delete would destroy all 574. The stub parent is wrong, but
    ///   it is load-bearing until its children are re-parented.
    ///
    /// Folder-scoped and idempotent — 84ms on this repo's largest folder (141,186
    /// nodes). Returns rows deleted.
    pub async fn prune_orphan_stubs(&self, folder_id: &uuid::Uuid) -> Result<u64, String> {
        self.prune_orphan_stubs_scoped(std::slice::from_ref(folder_id)).await
    }

    /// [`Self::prune_orphan_stubs`] across several folders in one statement — the
    /// form the scan_root reconcile needs.
    ///
    /// It exists because the reconcile's `dedup_structural_folder_nodes` CREATES
    /// this garbage: deleting a structural duplicate cascades its edges away, and
    /// an edge pointing at a stub is exactly what made that stub ineligible. The
    /// per-folder pass already ran at the community barrier by then, so nothing
    /// collected the newly-orphaned rows — measured 9,863 of them, every one in a
    /// `kind='folder'` folder, the dedup's exact target set.
    ///
    /// One statement rather than a loop over folders: the reconcile is
    /// root-scoped and a watch root here holds 7,642 folders, so per-folder round
    /// trips would dominate a pass that is otherwise a single indexed delete.
    /// Write ONE edge fact, applying its miss policy.
    ///
    /// Per-fact rather than batched, deliberately. No `.begin()` exists anywhere
    /// under `tasks/` and no graph method is executor-generic, so a batching
    /// variant would need either transaction-taking copies of every helper or a
    /// second copy of the merge SQL. More importantly the import arm probes
    /// against whatever stubs exist AT THAT INSTANT, so batching would change
    /// resolution — a behaviour change wearing a performance costume.
    ///
    /// Zero new SQL: this composes `upsert_lib_node_by_fqn`,
    /// `upsert_node_by_fqn` and `insert_edge_with_props`. It is a policy
    /// executor, not a second write path.
    ///
    /// `known` is the caller's already-resolved fqn→id map (today `fqn_ids`, the
    /// current file's own defs). Consulting it FIRST is load-bearing: an
    /// in-file target must not be re-upserted, because
    /// `language = COALESCE(EXCLUDED.language, nodes.language)` is
    /// last-writer-wins and a reference from another language would relabel it.
    #[allow(dead_code)]
    pub async fn persist_edge_fact(
        &self,
        folder_id: &uuid::Uuid,
        fact: &sensei_model::graph_facts::EdgeFact,
        known: &std::collections::HashMap<String, uuid::Uuid>,
        language: Option<&str>,
    ) -> Result<uuid::Uuid, String> {
        use sensei_model::graph_facts::{OnMiss, TargetRef};

        let (target_id, target_name) = match &fact.target {
            TargetRef::Lib { fqn, name, package } => {
                #[cfg(any(test, feature = "test-support"))]
                sensei_model::graph_facts::arm_tally::bump(fact.kind, "lib");
                let id = self
                    .upsert_lib_node_by_fqn(&crate::pg_store::LibNodeRow {
                        folder_id,
                        fqn,
                        name,
                        package,
                        language,
                    })
                    .await?;
                (Some(id), None)
            }
            TargetRef::Internal { fqn, name, on_miss } => match known.get(fqn) {
                Some(id) => {
                    // The in-file fast path. Instrumented because it is
                    // INDISTINGUISHABLE from the stub path in final state —
                    // demonstrated by probe, both end as a resolved edge to an
                    // enriched node — so nothing else can prove it still runs.
                    #[cfg(any(test, feature = "test-support"))]
                    sensei_model::graph_facts::arm_tally::bump(fact.kind, "in-file");
                    (Some(*id), None)
                }
                None => match on_miss {
                    OnMiss::CreateStub { kind } => {
                        #[cfg(any(test, feature = "test-support"))]
                        sensei_model::graph_facts::arm_tally::bump(fact.kind, "stub");
                        let id = self
                            .upsert_node_by_fqn(crate::pg_store::FqnNode {
                                folder_id,
                                fqn,
                                kind,
                                name,
                                language,
                                def: None,
                            })
                            .await?;
                        (Some(id), None)
                    }
                    // A probe that misses leaves the NAME, never an invented row.
                    // A probe that misses leaves the NAME, never an invented row.
                    OnMiss::LeaveUnresolved => match self.node_id_by_fqn(folder_id, fqn).await? {
                        Some(id) => (Some(id), None),
                        None => (None, Some(name.clone())),
                    },
                },
            },
            TargetRef::Unresolvable { name } => {
                #[cfg(any(test, feature = "test-support"))]
                sensei_model::graph_facts::arm_tally::bump(fact.kind, "unresolvable");
                (None, Some(name.clone()))
            }
        };

        let target = EdgeTarget::from_parts(target_id.as_ref(), target_name.as_deref(), None);
        self.insert_edge_with_props(&EdgeRow {
            folder_id,
            source_id: &fact.source_id,
            target,
            kind: fact.kind,
            props: &fact.props,
        })
        .await
    }

    /// Remove the mislabelled containment rows that the retired `parent_refs`
    /// emit wrote under the `extends` kind.
    ///
    /// That emit produced `file -> (unresolved type declared in that same
    /// file)`: 7,916 rows in the live graph, every one unresolved, all
    /// duplicating containment that `nodes.parent_id` already carries at
    /// 60,201/60,201 method nodes. The emit is gone, so nothing creates more;
    /// this collects what was already written.
    ///
    /// The discriminant is the WHOLE predicate, deliberately. Every edge the
    /// inheritance path writes carries `props.relation`, and before
    /// `insert_edge_with_props` no code path could write props at all — so
    /// "unstamped `extends`" identifies the legacy rows exactly.
    ///
    /// An earlier version also required a file source and a null target. Both
    /// were dropped: mutation-probing showed each was redundant given the
    /// others, so no test could isolate them, and an unpinned clause in a
    /// DELETE is a liability rather than safety. In particular a file source
    /// would have been WRONG — the inheritance emit anchors on the file node
    /// when a child fqn is missing, so a real relation can legitimately be
    /// file-sourced and unresolved.
    ///
    /// Returns the number removed, for the reconcile summary.
    pub async fn prune_mislabelled_containment_extends(
        &self,
        folder_ids: &[uuid::Uuid],
    ) -> Result<u64, String> {
        if folder_ids.is_empty() {
            return Ok(0); // genuine: no folders in scope
        }
        let res = sqlx_core::query::query(
            "DELETE FROM sensei.edges e
              WHERE e.folder_id = ANY($1)
                AND e.kind = 'extends'::sensei.edge_kind
                AND e.props->>'relation' IS NULL",
        )
        .bind(folder_ids)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("prune_mislabelled_containment_extends: {e}"))?;
        Ok(res.rows_affected())
    }

    /// Collect lib nodes nothing points at.
    ///
    /// `prune_orphan_stubs_scoped` deliberately EXCLUDES the lib kinds, and no
    /// other path deletes them — `delete_nodes_by_file` and `prune_file_nodes`
    /// both key on `file_path`, which a lib node does not have. So until this
    /// existed, a lib node once minted was permanent, and a wrong derivation
    /// could only be undone by hand-written SQL against the live graph.
    ///
    /// That is why this lands BEFORE externals-as-lib_symbol mints anything:
    /// the mint is reversible only if the collector exists first.
    ///
    /// TWO STATEMENTS, in this order and not combinable. Symbols go first;
    /// containers go second, and only once empty. A `lib_package` whose symbols
    /// are still referenced must survive, or the next scan re-mints it and the
    /// pair churns every pass. Doing containers first would delete a parent
    /// whose children are about to be judged.
    ///
    /// Returns the total removed, for the reconcile summary.
    pub async fn prune_unreferenced_lib_nodes_scoped(
        &self,
        folder_ids: &[uuid::Uuid],
    ) -> Result<u64, String> {
        if folder_ids.is_empty() {
            return Ok(0); // genuine: no folders in scope
        }
        // Symbols with no edge in either direction and no children.
        let symbols = sqlx_core::query::query(&format!(
            "DELETE FROM sensei.nodes n
              WHERE n.folder_id = ANY($1)
                AND {ext}
                AND n.kind <> 'package'::sensei.node_kind
                AND NOT EXISTS (
                    SELECT 1 FROM sensei.edges e
                     WHERE e.target_id = n.id OR e.source_id = n.id)
                AND NOT EXISTS (
                    SELECT 1 FROM sensei.nodes c WHERE c.parent_id = n.id)",
            ext = sql_is_external("n.fqn"),
        ))
        .bind(folder_ids)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("prune_unreferenced_lib_nodes (symbols): {e}"))?;

        // Containers left with no children and no edges of their own.
        let containers = sqlx_core::query::query(&format!(
            "DELETE FROM sensei.nodes n
              WHERE n.folder_id = ANY($1)
                AND {ext}
                AND n.kind = 'package'::sensei.node_kind
                AND NOT EXISTS (
                    SELECT 1 FROM sensei.nodes c WHERE c.parent_id = n.id)
                AND NOT EXISTS (
                    SELECT 1 FROM sensei.edges e
                     WHERE e.target_id = n.id OR e.source_id = n.id)",
            ext = sql_is_external("n.fqn"),
        ))
        .bind(folder_ids)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("prune_unreferenced_lib_nodes (containers): {e}"))?;

        Ok(symbols.rows_affected() + containers.rows_affected())
    }

    pub async fn prune_orphan_stubs_scoped(
        &self,
        folder_ids: &[uuid::Uuid],
    ) -> Result<u64, String> {
        if folder_ids.is_empty() {
            return Ok(0); // genuine: no folders in scope, nothing to collect
        }
        let res = sqlx_core::query::query(&format!(
            // A node the schema store DESCRIBES is referenced by it: an ORM's
            // table has no file and often no edge, and is not an orphan (#251).
            "DELETE FROM sensei.nodes n
              WHERE n.folder_id = ANY($1)
                AND n.file_id IS NULL
                AND {ext}
                AND NOT EXISTS (
                    SELECT 1 FROM sensei.edges e
                     WHERE e.target_id = n.id OR e.source_id = n.id)
                AND NOT EXISTS (
                    SELECT 1 FROM sensei.nodes c WHERE c.parent_id = n.id)
                AND NOT EXISTS (
                    SELECT 1 FROM sensei.schema_entities se WHERE se.node_id = n.id)",
            ext = sql_is_not_external("n.fqn"),
        ))
        .bind(folder_ids)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("prune_orphan_stubs: {e}"))?;

        // Clean up after ourselves. Deleting nodes here happens OUTSIDE the detect
        // transaction, so a community whose every member was an orphan stub is left
        // as a row describing nothing — measured 27,693 of them immediately after
        // the first GC pass, and `list_communities` / the Atlas communities/info
        // endpoint read them as phantom communities with a stale node_count. A
        // derived row with nothing left to describe is garbage by the same rule as
        // the stubs. `description` is not at risk: an emptied community has no
        // cluster left to caption.
        if res.rows_affected() > 0
            && let Err(e) = sqlx_core::query::query(
                "DELETE FROM inference.communities c
                  WHERE c.folder_id = ANY($1)
                    AND NOT EXISTS (
                        SELECT 1 FROM sensei.nodes n
                         WHERE n.folder_id = c.folder_id
                           AND n.community_id = c.community_id)",
            )
            .bind(folder_ids)
            .execute(&self.pool)
            .await
        {
            // Non-fatal: the next detect replaces the folder's community set
            // anyway. Reclaiming garbage must not fail the caller.
            tracing::warn!(error = %e, "prune_orphan_stubs: emptied-community cleanup failed");
        }
        Ok(res.rows_affected())
    }

    /// Prune a file's nodes that vanished from the latest parse (D3 upsert-then-
    /// prune): every node for `(folder, file_path)` whose id is NOT in `kept_ids`.
    /// First unresolve inbound edges pointing at them (clear `target_id`, KEEP
    /// `target_name` as an honest unresolved residual — the caller re-emits a
    /// resolved FQN edge when it is next processed, and a full reindex heals it;
    /// Phase 7.1 retired the `resolve_edges` re-point pass), then delete the nodes
    /// (their out-edges cascade via the `source_id` FK). One transaction. Returns
    /// nodes pruned. An empty `kept_ids` prunes ALL of the file's nodes.
    pub async fn prune_file_nodes(
        &self,
        folder_id: &uuid::Uuid,
        file_path: &str,
        kept_ids: &[uuid::Uuid],
    ) -> Result<u64, String> {
        // Resolved ONCE, outside the transaction, and the id keys both
        // statements — so the unresolve and the delete cannot disagree about
        // which file they are pruning (R13).
        //
        // A file the walk never recorded owns no nodes: nothing to prune, and 0
        // is the true count rather than a swallowed failure.
        let Some(file_id) = self.file_id_for(folder_id, file_path).await? else {
            return Ok(0);
        };
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        sqlx_core::query::query(
            "UPDATE sensei.edges SET target_id = NULL, modified_at = now()
              WHERE folder_id = $1
                AND target_name IS NOT NULL
                AND target_id IN (
                    SELECT id FROM sensei.nodes
                     WHERE folder_id = $1 AND file_id = $2 AND id <> ALL($3))",
        )
        .bind(folder_id)
        .bind(file_id)
        .bind(kept_ids)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        let res = sqlx_core::query::query(
            "DELETE FROM sensei.nodes WHERE folder_id = $1 AND file_id = $2 AND id <> ALL($3)",
        )
        .bind(folder_id)
        .bind(file_id)
        .bind(kept_ids)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// Delete every out-edge sourced from `source_ids` in a folder (D3 per-file
    /// reconcile). A symbol that SURVIVES a re-index keeps its node id, so its
    /// stale out-edges (e.g. a call it no longer makes) aren't cascade-deleted —
    /// clear them so the caller can re-insert the current set (replace, not
    /// append). Returns rows deleted; an empty `source_ids` is a no-op.
    pub async fn delete_edges_from_sources(
        &self,
        folder_id: &uuid::Uuid,
        source_ids: &[uuid::Uuid],
    ) -> Result<u64, String> {
        if source_ids.is_empty() {
            return Ok(0);
        }
        let res = sqlx_core::query::query(
            "DELETE FROM sensei.edges WHERE folder_id = $1 AND source_id = ANY($2)",
        )
        .bind(folder_id)
        .bind(source_ids)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// Un-resolve edges that point INTO a file's nodes: clear `target_id` while
    /// keeping `target_name`. Called before re-indexing a changed file so the
    /// inbound cross-file edges survive (they'd otherwise be cascade-deleted when
    /// the target nodes are dropped). They become an honest unresolved residual,
    /// re-pointed when the calling file is next processed (FQN edges resolve at
    /// emit — Phase 7.1 retired the resolve_edges pass). Returns edges un-resolved.
    pub async fn unresolve_edges_to_file(
        &self,
        folder_id: &uuid::Uuid,
        file_path: &str,
    ) -> Result<u64, String> {
        // No `files` row means no nodes for that file, so no edge can point at
        // one — 0 unresolved is the true count (R13).
        let Some(file_id) = self.file_id_for(folder_id, file_path).await? else {
            return Ok(0);
        };
        let res = sqlx_core::query::query(
            "UPDATE sensei.edges SET target_id = NULL, modified_at = now()
              WHERE folder_id = $1
                AND target_id IN (SELECT id FROM sensei.nodes
                                   WHERE folder_id = $1 AND file_id = $2)
                AND target_name IS NOT NULL",
        )
        .bind(folder_id)
        .bind(file_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    pub async fn get_edges_by_kind(
        &self,
        folder_id: &uuid::Uuid,
        kind: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        self.get_edges_scoped(std::slice::from_ref(folder_id), kind).await
    }

    // ── View-based graph queries ────────────────────────────────────

    /// Where a symbol is DEFINED within a scope — the lookup that separates
    /// "no such symbol" from "symbol with no callers". Returns one entry per
    /// definition site (a name can be defined in several folders of a
    /// monorepo), empty only when the name genuinely is not in the graph.
    ///
    /// Stubs are excluded (`file_path IS NOT NULL`): an unresolved reference
    /// stub carries the name but is not a definition, so counting it as one
    /// would report `found` for a symbol that was only ever mentioned.
    pub async fn symbol_definitions(
        &self,
        folder_ids: &[uuid::Uuid],
        name: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, String, Option<i32>)> = sqlx_core::query_as::query_as(
            "SELECT n.id, n.kind::text, np.file_path, n.line_start
               FROM sensei.nodes n
               JOIN sensei.node_paths np ON np.node_id = n.id
              WHERE n.folder_id = ANY($1) AND n.name = $2
              ORDER BY np.file_path, n.line_start LIMIT 20",
        )
        .bind(folder_ids)
        .bind(name)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(id, kind, file, line)| {
                serde_json::json!({ "node_id": id, "kind": kind, "file_path": file, "line_start": line })
            })
            .collect())
    }

    /// Resolution coverage as `(resolved, unresolved)` for one symbol's `calls`
    /// edges. This is the number that tells a caller how much to trust a
    /// caller/callee list: an unresolved count above zero means the graph knows
    /// a call happened but could not place both ends, so the list is incomplete
    /// and grep is still worth running.
    ///
    /// Counted with its own query rather than tallied from the returned list,
    /// because those lists are `LIMIT 100` — deriving coverage from a truncated
    /// list would under-report exactly when completeness matters most.
    /// WHY the unresolved half of [`Self::call_coverage`] is unresolved, with
    /// the prose that makes it actionable.
    ///
    /// Coverage says a caller list is incomplete; it cannot say what to do
    /// about it, so the only next step it leaves a reader is "grep everything".
    /// A reason narrows that: receivers the walk could not type is a different
    /// job from names with no import in scope, and `external_boundary` is not a
    /// job at all — it is the graph correctly declining to follow a call into a
    /// library.
    ///
    /// Ordered by `reason_precedence`, which is the registry's own answer to
    /// "which of these should a reader deal with first". A code with no seeded
    /// prose sorts LAST and keeps its row: the reason is reported as `null`
    /// rather than invented, because a producer that records no reason is a
    /// different state from one that records `unplaced`, and collapsing them
    /// would put a specific claim where there is no information.
    pub async fn call_coverage_reasons(
        &self,
        folder_ids: &[uuid::Uuid],
        name: &str,
        direction: CallDirection,
    ) -> Result<Vec<serde_json::Value>, String> {
        // The filter column comes from a closed enum, never from caller input,
        // so this stays static SQL with the name passed as a bind parameter.
        let sql = match direction {
            CallDirection::Incoming => {
                "SELECT reason_code, reason_kind::text, reason_summary, reason_remedy,
                        min(reason_precedence), count(*)
                   FROM sensei.graph_boundary
                  WHERE folder_id = ANY($1) AND names = $2 AND edge_kind = 'calls'
                  GROUP BY 1, 2, 3, 4
                  ORDER BY 5 NULLS LAST, 6 DESC"
            }
            CallDirection::Outgoing => {
                "SELECT reason_code, reason_kind::text, reason_summary, reason_remedy,
                        min(reason_precedence), count(*)
                   FROM sensei.graph_boundary
                  WHERE folder_id = ANY($1) AND source_name = $2 AND edge_kind = 'calls'
                  GROUP BY 1, 2, 3, 4
                  ORDER BY 5 NULLS LAST, 6 DESC"
            }
        };
        type ReasonRow =
            (Option<String>, Option<String>, Option<String>, Option<String>, Option<i16>, i64);
        let rows: Vec<ReasonRow> = sqlx_core::query_as::query_as(sql)
            .bind(folder_ids)
            .bind(name)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(code, kind, summary, remedy, _, count)| {
                serde_json::json!({
                    "reason":      code,
                    "kind":        kind,
                    "explanation": summary,
                    "remedy":      remedy,
                    "count":       count,
                })
            })
            .collect())
    }

    /// Every symbol that reaches `name` within `depth` hops — the blast radius
    /// of changing it.
    ///
    /// Breadth-first over `calls` edges in reverse. `union` in the recursive
    /// term deduplicates, which is both what reports a symbol once at its
    /// SHORTEST distance and what makes a cycle terminate instead of running to
    /// the recursion limit.
    ///
    /// `truncated` distinguishes "the graph ended" from "the query ended", and
    /// the distinction is not cosmetic: a reader told a complete answer might be
    /// partial will re-run a deeper query it did not need, and one told nothing
    /// will trust a partial answer. It is true only when a symbol AT the limit
    /// has a caller of its own — the limit being reached is not by itself
    /// evidence that anything lies beyond it.
    ///
    /// This is the PLACED half of the answer. The other half is
    /// [`Self::call_coverage_reasons`]: sites that name something in the radius
    /// and could not be placed. A radius without it reads as exact.
    pub async fn impact_of_symbol(
        &self,
        folder_ids: &[uuid::Uuid],
        name: &str,
        depth: i32,
    ) -> Result<serde_json::Value, String> {
        // Clamped rather than trusted. `depth` reaches this from an MCP
        // argument, and the recursive term is bounded by nothing else.
        let depth = depth.clamp(1, 10);
        /// One symbol in the radius: name, kind, where, how far out, and
        /// whether anything beyond it reaches in.
        type RadiusRow = (uuid::Uuid, String, String, Option<String>, Option<i32>, i32, bool);
        let rows: Vec<RadiusRow> = sqlx_core::query_as::query_as(
            "WITH RECURSIVE seed AS (
                     SELECT n.id FROM sensei.nodes n
                      WHERE n.folder_id = ANY($1) AND n.name = $2
                 ), radius AS (
                     SELECT e.source_id AS node_id, 1 AS depth
                       FROM sensei.edges e JOIN seed s ON e.target_id = s.id
                      WHERE e.folder_id = ANY($1) AND e.kind = 'calls'
                        AND e.source_id <> s.id
                     UNION
                     SELECT e.source_id, r.depth + 1
                       FROM sensei.edges e JOIN radius r ON e.target_id = r.node_id
                      WHERE e.folder_id = ANY($1) AND e.kind = 'calls' AND r.depth < $3
                        AND e.source_id NOT IN (SELECT id FROM seed)
                 ), nearest AS (
                     SELECT node_id, min(depth) AS depth FROM radius GROUP BY node_id
                 )
                 SELECT n.id, n.name, n.kind::text, f.file_path, n.line_start, x.depth
                      -- A caller ALREADY IN the radius cannot extend it. Without
                      -- the two NOT INs a cycle back to the seed makes every
                      -- limit-depth symbol look like it has more beyond it, and
                      -- a complete answer reports itself truncated.
                      , EXISTS (SELECT 1 FROM sensei.edges e2
                                 WHERE e2.folder_id = ANY($1) AND e2.kind = 'calls'
                                   AND e2.target_id = x.node_id
                                   AND e2.source_id NOT IN (SELECT node_id FROM nearest)
                                   AND e2.source_id NOT IN (SELECT id FROM seed)
                               ) AS has_unseen_callers
                   FROM nearest x
                   JOIN sensei.nodes n ON n.id = x.node_id
                   LEFT JOIN sensei.files f ON f.id = n.file_id
                  ORDER BY x.depth, f.file_path, n.line_start
                  LIMIT 500",
        )
        .bind(folder_ids)
        .bind(name)
        .bind(depth)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        let truncated =
            rows.iter().any(|(_, _, _, _, _, d, has_unseen)| *d == depth && *has_unseen);
        let reached: Vec<serde_json::Value> = rows
            .into_iter()
            .map(|(id, name, kind, file, line, depth, _)| {
                serde_json::json!({
                    "node_id": id, "name": name, "kind": kind, "file_path": file,
                    "line_start": line, "depth": depth,
                })
            })
            .collect();
        Ok(serde_json::json!({ "reached": reached, "truncated": truncated, "depth": depth }))
    }

    pub async fn call_coverage(
        &self,
        folder_ids: &[uuid::Uuid],
        name: &str,
        direction: CallDirection,
    ) -> Result<(i64, i64), String> {
        // The filter column comes from a closed enum, never from caller input,
        // so this stays static SQL with the name passed as a bind parameter.
        let sql = match direction {
            CallDirection::Incoming => {
                "SELECT count(target_id), count(*) - count(target_id)
                   FROM sensei.call_graph
                  WHERE folder_id = ANY($1) AND target_symbol = $2 AND edge_kind = 'calls'"
            }
            CallDirection::Outgoing => {
                "SELECT count(target_id), count(*) - count(target_id)
                   FROM sensei.call_graph
                  WHERE folder_id = ANY($1) AND source_name = $2 AND edge_kind = 'calls'"
            }
        };
        let (resolved, unresolved): (i64, i64) = sqlx_core::query_as::query_as(sql)
            .bind(folder_ids)
            .bind(name)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| e.to_string())?;

        // A member call the receiver chain CAN place is a placed call, and the
        // OUTGOING list this number qualifies now shows it as one. Counting it
        // unresolved here would tell a caller the list is incomplete while it is
        // not — exactly the misreport `coverage` exists to prevent, inverted.
        //
        // INCOMING is deliberately NOT healed: `get_callers_by_name` reports
        // `resolved` straight off `target_id` and does no chasing, so healing
        // this side would put "complete: true" in the same MCP payload as a
        // caller row flagged `resolved: false` — the two describing one edge and
        // disagreeing. Coverage's whole job is to say how far the list beside it
        // can be trusted, so it answers about THAT list or it answers nothing.
        // The caller side heals when `get_callers_by_name` learns to, not before.
        let healed = match direction {
            CallDirection::Outgoing => self.heal_count(folder_ids, name).await?,
            CallDirection::Incoming => 0,
        };
        Ok((resolved + healed, unresolved - healed))
    }

    /// How many of a symbol's UNRESOLVED outgoing `calls` edges the receiver
    /// chain can place — the same chase `get_callees_by_name` runs, over the
    /// same rows and by the same rules, so a row cannot be placed in one and
    /// unresolved in the other. Only hint-bearing rows are fetched, so a symbol
    /// with a thousand hintless unresolved callees costs one indexed count, not
    /// a thousand.
    ///
    /// Counted over the WHOLE population while the list is `LIMIT 100`, which is
    /// what coverage is for — the two numbers describe every recorded edge, and
    /// the list is a page of them. What must not happen is the list being unable
    /// to show a healed row at all, which is why hint-bearing rows sort first
    /// there.
    async fn heal_count(&self, folder_ids: &[uuid::Uuid], name: &str) -> Result<i64, String> {
        let rows: Vec<(Option<String>, serde_json::Value)> = sqlx_core::query_as::query_as(
            "SELECT target_symbol, props FROM sensei.call_graph
              WHERE folder_id = ANY($1) AND source_name = $2 AND edge_kind = 'calls'
                AND target_id IS NULL AND props ? 'receiver_return_of'",
        )
        .bind(folder_ids)
        .bind(name)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let (_, calls) = Self::hinted_calls(&rows);
        Ok(self.resolve_receiver_calls(folder_ids, &calls).await?.iter().flatten().count() as i64)
    }

    /// The chase-able calls among a batch of rows: their positions in `rows`,
    /// and the `(hint, member name)` pairs [`Self::resolve_receiver_calls`]
    /// takes. A row missing either half carries no chain to follow and is
    /// dropped — it stays exactly as unresolved as it already was.
    ///
    /// Returns the positions rather than filtering in place because the caller
    /// has to put each answer back on the row it came from, and re-deriving
    /// "which rows had hints" on the way back is where the two would drift.
    #[allow(clippy::type_complexity)]
    fn hinted_calls(
        rows: &[(Option<String>, serde_json::Value)],
    ) -> (Vec<usize>, Vec<(sensei_model::languages::fqn::ReceiverHint, String)>) {
        rows.iter()
            .enumerate()
            .filter_map(|(i, (name, props))| {
                Some((
                    i,
                    (sensei_model::languages::fqn::ReceiverHint::from_props(props)?, name.clone()?),
                ))
            })
            .unzip()
    }

    /// Find callers of a function by name via the call_graph view.
    /// `scope` is resolved via [`scope_folder_ids`]: a workspace name/UUID expands
    /// to all of that workspace's folders; a bare folder name falls back to just
    /// that folder.
    ///
    /// Filters `target_symbol`, NOT `target_name`. `target_name` is `tgt.name`
    /// off the view's LEFT JOIN and is therefore NULL for every unresolved
    /// edge, so the old filter silently dropped 117,201 of 335,756 `calls`
    /// edges and returned an empty list for 8,680 symbol names that had
    /// callers. See the `target_symbol` column comment.
    pub async fn get_callers_by_name(
        &self,
        scope: &str,
        target: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        let folder_ids = self.scope_folder_ids(scope).await?;
        if folder_ids.is_empty() {
            return Ok(vec![]);
        }
        type CallerRow = (
            Option<uuid::Uuid>,
            String,
            String,
            String,
            Option<i32>,
            bool,
            Option<String>,
            Option<String>,
            String,
        );
        // `resolved_via` and `unresolved_reason` are the view's own reductions
        // over the per-use verdicts — see the column comments on
        // `sensei.call_graph`. Selected rather than re-derived here: the
        // reduction rule is "lowest precedence wins" over `reason_codes`, and a
        // second copy of it in Rust is exactly how the two would drift.
        //
        // Exactly one of the pair is ever non-null, which is what lets a reader
        // treat them as one answer: a placed edge says which rung placed it, a
        // missed one says where the ladder stopped. `resolved: bool` alone
        // flattens `declared_here` and `in_the_prelude` into the same claim, and
        // on the live graph those are 77,462 and 36,832 edges that a reader
        // should not trust equally.
        let rows: Vec<CallerRow> = sqlx_core::query_as::query_as(
            "SELECT source_id, source_name, source_kind::text, source_file, source_line,
                    target_id IS NOT NULL, resolved_via, unresolved_reason, edge_kind::text
               FROM sensei.call_graph
              WHERE folder_id = ANY($1) AND target_symbol = $2 AND edge_kind = 'calls'
              ORDER BY source_file, source_line LIMIT 100",
        )
        .bind(&folder_ids[..])
        .bind(target)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(id, name, kind, file, line, resolved, via, reason, edge_kind)| {
                serde_json::json!({
                    "node_id": id, "name": name, "kind": kind, "file_path": file, "line_start": line,
                    "resolved": resolved, "resolved_via": via, "unresolved_reason": reason,
                    "edge_kind": edge_kind,
                })
            })
            .collect())
    }

    /// One callee row, whichever path produced it.
    ///
    /// Both paths used to build their own object and they did not agree: the
    /// chased one came from `nodes_display` and carried no `resolved` key at
    /// all, so a consumer reading `row["resolved"]` got `false` for a call that
    /// had just been successfully placed. One builder, one shape.
    ///
    /// `pub(super)` so the shape contract can be asserted without a database —
    /// the point of extracting it is that the guarantee holds whichever query
    /// supplied the fields, and a test that has to go through Postgres to check
    /// that is testing the query instead.
    pub(super) fn callee_row(callee: Callee<'_>, placement: &Placement) -> serde_json::Value {
        let Callee { id, name, kind, file, line, locality, edge_kind } = callee;
        let (resolved, via, reason, placed_by) = match placement {
            Placement::Indexed { resolved_via, unresolved_reason } => {
                (resolved_via.is_some(), resolved_via.clone(), unresolved_reason.clone(), "indexer")
            }
            Placement::ReceiverChain => (true, None, None, "receiver_chain"),
        };
        serde_json::json!({
            "node_id": id, "name": name, "kind": kind, "file_path": file, "line_start": line,
            "locality": locality, "edge_kind": edge_kind,
            "resolved": resolved, "resolved_via": via, "unresolved_reason": reason,
            "placed_by": placed_by,
        })
    }

    /// Find callees of a function by name via the call_graph view.
    /// `scope` is resolved via [`scope_folder_ids`]: a workspace name/UUID expands
    /// to all of that workspace's folders; a bare folder name falls back to just
    /// that folder.
    ///
    /// Every row carries [`Placement`], so a reader can tell a call the indexer
    /// placed from one this read path chased — see [`Self::callee_row`].
    pub async fn get_callees_by_name(
        &self,
        scope: &str,
        source: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        let folder_ids = self.scope_folder_ids(scope).await?;
        if folder_ids.is_empty() {
            return Ok(vec![]);
        }
        // `target_symbol` is the view's coalesce of the resolved and unresolved
        // name, so the display name is no longer stitched together here — one
        // owner for that rule.
        //
        // `locality` is READ FROM `sensei.graph_nodes`, never recomputed here. A
        // second SQL copy of that three-branch judgement is precisely what the
        // graph_nodes comment warns about, so internal/external come from the
        // owning view and the only thing this query decides is the edge-level
        // fact the owner cannot know: an unresolved edge has NO target node, so
        // there is no row to classify and it is `unknown`. That is what the
        // COALESCE means — "no target node", not a reimplementation of the rule.
        //
        // `props` comes along because an unresolved MEMBER call carries the one
        // thing that can still place it: what the call site saw of its receiver.
        // The chain is completed HERE, on the read path, not at emit — a
        // definition indexed after its caller would otherwise never link, and
        // the scan pipeline deliberately has no second pass to catch up.
        //
        // HINT-BEARING ROWS SORT FIRST, ahead of `target_file`. An unresolved
        // edge has `target_file IS NULL`, which sorts LAST in Postgres ascending
        // — so under a plain file sort the only rows the heal below can improve
        // are exactly the ones `LIMIT 100` throws away. Measured on the live
        // graph, 240 of 44,946 calling symbols have more than 100 `calls` edges
        // (the largest has 3,742), and for every one of them the chain would
        // have been dead code.
        //
        // `resolved_via` / `unresolved_reason` come from the view's own
        // reduction over the per-use verdicts, for the same reason the caller
        // side selects them: `resolved: bool` cannot tell `declared_here` from
        // `in_the_prelude`, and a reader triaging a gap needs to know which of
        // the two kinds of "no" they are looking at.
        type CalleeRow = (
            String,
            Option<String>,
            Option<String>,
            Option<i32>,
            String,
            serde_json::Value,
            Option<String>,
            Option<String>,
            String,
            Option<uuid::Uuid>,
        );
        let rows: Vec<CalleeRow> = sqlx_core::query_as::query_as(
            "SELECT cg.target_symbol, cg.target_kind::text, cg.target_file, cg.target_line,
                        coalesce(gn.locality, 'unknown'), cg.props,
                        cg.resolved_via, cg.unresolved_reason, cg.edge_kind::text, cg.target_id
                   FROM sensei.call_graph        cg
                   LEFT JOIN sensei.graph_nodes  gn ON gn.id = cg.target_id
                  WHERE cg.folder_id = ANY($1) AND cg.source_name = $2
                    AND cg.edge_kind = 'calls' AND cg.target_symbol IS NOT NULL
                  ORDER BY (cg.target_id IS NULL AND cg.props ? 'receiver_return_of') DESC,
                           cg.target_file, cg.target_line LIMIT 100",
        )
        .bind(&folder_ids[..])
        .bind(source)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        // Index-aligned with `rows`: an already-placed row offers no member
        // name, so it is not a candidate. `unknown` locality is the view's way
        // of saying there was no target node to classify.
        let candidates: Vec<(Option<String>, serde_json::Value)> =
            rows.iter().map(|r| ((r.4 == "unknown").then(|| r.0.clone()), r.5.clone())).collect();
        let (at, calls) = Self::hinted_calls(&candidates);
        let placed = self.resolve_receiver_calls(&folder_ids, &calls).await?;
        let healed: std::collections::HashMap<usize, uuid::Uuid> =
            at.into_iter().zip(placed).filter_map(|(i, p)| p.map(|id| (i, id))).collect();

        let found = self.nodes_display(&healed.values().copied().collect::<Vec<_>>()).await?;
        Ok(rows
            .into_iter()
            .enumerate()
            .map(|(i, (name, kind, file, line, locality, _, via, reason, edge_kind, target))| {
                match healed.get(&i).and_then(|id| found.get(id).map(|row| (id, row))) {
                    // The chase found a definition, so the row describes THAT
                    // node — not the unresolved target the edge recorded.
                    Some((id, (n, k, f, l, loc))) => Self::callee_row(
                        Callee {
                            id: Some(*id),
                            name: n,
                            kind: Some(k),
                            file: f.as_deref(),
                            line: *l,
                            locality: loc,
                            edge_kind: &edge_kind,
                        },
                        &Placement::ReceiverChain,
                    ),
                    None => Self::callee_row(
                        Callee {
                            id: target,
                            name: &name,
                            kind: kind.as_deref(),
                            file: file.as_deref(),
                            line,
                            locality: &locality,
                            edge_kind: &edge_kind,
                        },
                        &Placement::Indexed { resolved_via: via, unresolved_reason: reason },
                    ),
                }
            })
            .collect())
    }

    /// The facts `get_callees_by_name` needs about nodes named by id.
    ///
    /// Reads `locality` off `sensei.graph_nodes` like the list query does, so a
    /// call placed by the receiver chain is described by the SAME owner as one
    /// placed at emit — a second copy of that judgement here is how
    /// `library_calls` would start mis-partitioning.
    ///
    /// Returns the FIELDS, not a finished row. Building the JSON here is what
    /// let the two paths' shapes drift apart: this one had no `resolved` key, so
    /// a chased call — placed, by definition — read as unplaced to anyone
    /// checking that field. [`Self::callee_row`] is now the only builder.
    #[allow(clippy::type_complexity)]
    async fn nodes_display(
        &self,
        ids: &[uuid::Uuid],
    ) -> Result<
        std::collections::HashMap<
            uuid::Uuid,
            (String, String, Option<String>, Option<i32>, String),
        >,
        String,
    > {
        if ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let rows: Vec<LocatedNodeRow> = sqlx_core::query_as::query_as(
            "SELECT id, name, kind, file_path, line_start, locality
                   FROM sensei.graph_nodes WHERE id = ANY($1)",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(id, name, kind, file, line, locality)| (id, (name, kind, file, line, locality)))
            .collect())
    }

    /// Every file in the given folders, by its repo-relative path.
    pub async fn list_file_paths_scoped(
        &self,
        folder_ids: &[uuid::Uuid],
    ) -> Result<Vec<String>, String> {
        let rows: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT sensei.repo_relative_path(f.kind, f.path, fi.file_path)
               FROM sensei.files fi
               JOIN sensei.folders f ON f.id = fi.folder_id
              WHERE fi.folder_id = ANY($1)
              ORDER BY 1",
        )
        .bind(folder_ids)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("list_file_paths_scoped: {e}"))?;
        Ok(rows.into_iter().map(|(p,)| p).collect())
    }

    /// The files a workspace holds under a tag, by repo-relative path — at most
    /// [`FILES_BY_TAG_LIMIT`], with how many there are in all.
    pub async fn get_files_by_tag(
        &self,
        workspace: &str,
        tag: &str,
    ) -> Result<(Vec<serde_json::Value>, i64), String> {
        let rows: Vec<(uuid::Uuid, String, Vec<String>, i64)> = sqlx_core::query_as::query_as(
            "SELECT id, file_path, tags, count(*) OVER () FROM sensei.file_tags
              WHERE $1 = ANY(workspaces) AND $2 = ANY(tags)
              ORDER BY file_path LIMIT $3",
        )
        .bind(workspace)
        .bind(tag)
        .bind(FILES_BY_TAG_LIMIT)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let total = rows.first().map_or(0, |r| r.3);
        Ok((
            rows.into_iter()
                .map(|(id, fp, tags, _)| serde_json::json!({ "id": id, "file_path": fp, "tags": tags }))
                .collect(),
            total,
        ))
    }

    /// Get doc coverage with drift detection via the doc_coverage view.
    pub async fn get_doc_drift(&self, folder_name: &str) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(String, String, String, String, bool)> = sqlx_core::query_as::query_as(
            "SELECT doc_name, doc_file, code_name, code_file, drifted
               FROM sensei.doc_coverage
              WHERE folder = $1
              ORDER BY drifted DESC, doc_file LIMIT 200",
        )
        .bind(folder_name)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(doc_name, doc_file, code_name, code_file, drifted)| {
            serde_json::json!({ "doc": doc_name, "docFile": doc_file, "code": code_name, "codeFile": code_file, "drifted": drifted })
        }).collect())
    }

    /// Count all edges across multiple folders (workspace-scoped variant).
    pub async fn count_edges_scoped(&self, folder_ids: &[uuid::Uuid]) -> Result<i64, String> {
        let row: (i64,) = sqlx_core::query_as::query_as(
            "SELECT COUNT(*) FROM sensei.edges WHERE folder_id = ANY($1)",
        )
        .bind(folder_ids)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Count all edges for a folder.
    pub async fn count_edges(&self, folder_id: &uuid::Uuid) -> Result<i64, String> {
        self.count_edges_scoped(&[*folder_id]).await
    }

    /// Delete nodes whose repo-relative path starts with a prefix (folder deletion).
    pub async fn delete_nodes_by_path_prefix(
        &self,
        folder_id: &uuid::Uuid,
        prefix: &str,
    ) -> Result<u64, String> {
        let result = sqlx_core::query::query(
            "DELETE FROM sensei.nodes n
              WHERE n.folder_id = $1
                AND EXISTS (SELECT 1 FROM sensei.node_paths np
                             WHERE np.node_id = n.id AND np.file_path LIKE $2 || '%')",
        )
        .bind(folder_id)
        .bind(prefix)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(result.rows_affected())
    }

    pub async fn upsert_community(
        &self,
        folder_id: &uuid::Uuid,
        community_id: i32,
        label: &str,
        node_count: i32,
    ) -> Result<uuid::Uuid, String> {
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO inference.communities(folder_id, community_id, label, node_count)
             VALUES($1, $2, $3, $4)
             ON CONFLICT(folder_id, community_id) DO UPDATE SET label = EXCLUDED.label, node_count = EXCLUDED.node_count, modified_at = now()
             RETURNING id"
        ).bind(folder_id).bind(community_id).bind(label).bind(node_count)
            .fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Set `is_test` for every node of a file (folder-scoped) to the file's
    /// test-ness (`languages::is_test_path`). `is_test` is a FILE-level property —
    /// all of a file's nodes (file/symbol/section/rationale/fqn-def) share it — so
    /// this runs once per file after emit rather than threading a param through
    /// every upsert. Guarded by `IS DISTINCT FROM` so a steady-state re-scan
    /// changes 0 rows (cheap) while a test↔prod rename flips them. External
    /// (`lib·`) nodes carry no `file_id`, so they are never matched — a
    /// dependency is not test code. Returns rows changed.
    /// Correct the language stamp for one file's nodes.
    ///
    /// `upsert_node_ex` derives `language` from the file EXTENSION at write time,
    /// which is right for code and cannot work for `.txt`: `docs/llms/index.txt` is
    /// markdown (rokkit's corpus — headings, tables, fenced code) while
    /// `docs/License.txt` is prose, and only the CONTENT distinguishes them.
    ///
    /// A post-write correction rather than a new parameter on every node write,
    /// mirroring [`Self::set_nodes_is_test_for_file`]: the extension remains the
    /// default and the doc path, which has the content, overrides it. Threading a
    /// language through `upsert_node_ex` would touch every caller for one file type.
    ///
    /// Returns rows changed. The `IS DISTINCT FROM` guard makes a re-index a no-op
    /// rather than a write, so this does not churn `modified_at`.
    pub async fn set_nodes_language_for_file(
        &self,
        folder_id: &uuid::Uuid,
        file_path: &str,
        language: &str,
    ) -> Result<u64, String> {
        // An untracked file has no nodes to correct — 0 changed, which is true.
        let Some(file_id) = self.file_id_for(folder_id, file_path).await? else {
            return Ok(0);
        };
        let res = sqlx_core::query::query(
            "UPDATE sensei.nodes SET language = $3, modified_at = now()
              WHERE folder_id = $1 AND file_id = $2 AND language IS DISTINCT FROM $3",
        )
        .bind(folder_id)
        .bind(file_id)
        .bind(language)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("set_nodes_language_for_file: {e}"))?;
        Ok(res.rows_affected())
    }

    pub async fn set_nodes_is_test_for_file(
        &self,
        folder_id: &uuid::Uuid,
        file_path: &str,
        is_test: bool,
    ) -> Result<u64, String> {
        // An untracked file has no nodes to stamp — 0 changed, which is true.
        let Some(file_id) = self.file_id_for(folder_id, file_path).await? else {
            return Ok(0);
        };
        let res = sqlx_core::query::query(
            "UPDATE sensei.nodes SET is_test = $3, modified_at = now()
              WHERE folder_id = $1 AND file_id = $2 AND is_test IS DISTINCT FROM $3",
        )
        .bind(folder_id)
        .bind(file_id)
        .bind(is_test)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// Replace a folder's ENTIRE community assignment in one transaction (D4):
    /// delete its community rows, clear every node's `community_id`, then insert
    /// the new communities and set their members' `community_id`. This makes
    /// `inference.communities` + `nodes.community_id` a pure function of the
    /// current graph — no stale community rows, no stranded/orphaned
    /// `community_id`s (invariant 5) — and atomic (a crash can't leave a
    /// half-assigned folder). An empty `communities` just clears the folder.
    pub async fn replace_communities_for_folder(
        &self,
        folder_id: &uuid::Uuid,
        communities: &[CommunityAssignment],
    ) -> Result<u64, String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        // Drop only the communities that VANISHED. This used to delete every row for
        // the folder and re-insert with `description = NULL`, so each re-detect
        // discarded model-authored prose — and `enrich_community_descriptions` is
        // capped at 25 communities per folder, so it could not replace what the
        // refresh wiped. A steady-state re-scan therefore burned model calls
        // regenerating text it had just thrown away.
        let surviving: Vec<i32> = communities.iter().map(|c| c.community_id).collect();
        sqlx_core::query::query(
            "DELETE FROM inference.communities WHERE folder_id = $1 AND community_id <> ALL($2)",
        )
        .bind(folder_id)
        .bind(&surviving)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        // Assign members FIRST, each guarded by `IS DISTINCT FROM`, THEN NULL only
        // the leftovers (nodes that had a community but are in none of the new ones)
        // — instead of null-all-then-reset. `community_id` is deterministic for an
        // identical graph (tasks::code_index::community, invariant 2), so an unchanged
        // re-detect rewrites 0 node rows. The committed state is identical to the
        // old clear-all-then-reset — a pure function of the graph (invariant 5),
        // atomic in one tx — but a steady-state re-scan no longer rewrites every
        // community node twice, which (like the unguarded degree recompute) piled
        // dead tuples into sensei.nodes on every DetectCommunities pass. Returns the
        // node rows actually changed.
        let mut changed: u64 = 0;
        let mut all_members: Vec<uuid::Uuid> = Vec::new();
        for c in communities {
            // Authoritative write for the DERIVED columns. `description` is not
            // derived — it costs a model call — so it is written once by
            // `enrich_community_descriptions` (off-barrier) and preserved here.
            //
            // Preserved only when this is demonstrably the SAME cluster, evidenced by
            // an identical hub set. `community_id` is positional (rank+1), so on a
            // changed graph id 3 can be an entirely different cluster; keeping its old
            // prose would caption the wrong thing. Differing hubs → the description is
            // discarded and enrichment regenerates it. Fails closed on doubt rather
            // than mislabelling.
            sqlx_core::query::query(
                "INSERT INTO inference.communities(folder_id, community_id, label, node_count, god_node_ids, description, props)
                 VALUES($1, $2, $3, $4, $5, NULL, '{\"source\":\"null\"}'::jsonb)
                 ON CONFLICT (folder_id, community_id) DO UPDATE
                   SET label        = EXCLUDED.label,
                       node_count   = EXCLUDED.node_count,
                       god_node_ids = EXCLUDED.god_node_ids,
                       description  = CASE WHEN communities.god_node_ids = EXCLUDED.god_node_ids
                                           THEN communities.description END,
                       props        = CASE WHEN communities.god_node_ids = EXCLUDED.god_node_ids
                                           THEN communities.props
                                           ELSE '{\"source\":\"null\"}'::jsonb END,
                       computed_at  = now(),
                       modified_at  = now()"
            ).bind(folder_id).bind(c.community_id).bind(&c.label).bind(c.member_node_ids.len() as i32)
                .bind(&c.god_node_ids)
                .execute(&mut *tx).await.map_err(|e| e.to_string())?;
            if !c.member_node_ids.is_empty() {
                let res = sqlx_core::query::query(
                    "UPDATE sensei.nodes SET community_id = $2, modified_at = now()
                      WHERE folder_id = $1 AND id = ANY($3) AND community_id IS DISTINCT FROM $2",
                )
                .bind(folder_id)
                .bind(c.community_id)
                .bind(&c.member_node_ids)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
                changed += res.rows_affected();
                all_members.extend_from_slice(&c.member_node_ids);
            }
        }
        // Clear any node still carrying a community_id but no longer a member of any
        // community (removed/renamed symbols, or an empty `communities` that clears
        // the whole folder). `id <> ALL('{}')` is TRUE for every row, so an empty
        // member set nulls all assigned nodes — matching the old clear-all.
        let cleared = sqlx_core::query::query(
            "UPDATE sensei.nodes SET community_id = NULL, modified_at = now()
              WHERE folder_id = $1 AND community_id IS NOT NULL AND id <> ALL($2)",
        )
        .bind(folder_id)
        .bind(&all_members)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        changed += cleared.rows_affected();
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(changed)
    }

    pub async fn list_communities(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, i32)> = sqlx_core::query_as::query_as(
            "SELECT id, label, node_count FROM inference.communities WHERE folder_id = $1 ORDER BY node_count DESC"
        ).bind(folder_id).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, label, count)| {
            serde_json::json!({ "id": id, "label": label, "node_count": count })
        }).collect())
    }

    /// Communities across ALL folders of a workspace scope (one query). Communities
    /// are stored per-folder and the repo root usually owns them, so a caller must
    /// aggregate over every scope folder — a single-folder lookup (a leaf) misses
    /// them (the #G5a `get_communities` bug).
    pub async fn list_communities_scoped(
        &self,
        folder_ids: &[uuid::Uuid],
    ) -> Result<Vec<serde_json::Value>, String> {
        if folder_ids.is_empty() {
            return Ok(vec![]);
        }
        let rows: Vec<(uuid::Uuid, String, i32)> = sqlx_core::query_as::query_as(
            "SELECT id, label, node_count FROM inference.communities WHERE folder_id = ANY($1) ORDER BY node_count DESC"
        ).bind(folder_ids).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, label, count)| {
            serde_json::json!({ "id": id, "label": label, "node_count": count })
        }).collect())
    }

    /// Communities across a workspace scope with LIVE membership counts (7.3): the
    /// `node_count` is computed from the real `nodes.community_id` join, not the
    /// denormalized `communities.node_count` — so the overview reflects the
    /// current graph (a node whose community changed since the last detect is
    /// counted where it actually is now). Also carries `god_node_ids`. Ordered by
    /// live count desc. This is what turns the flat "scattered circles" overview
    /// into one sized by real per-community membership.
    pub async fn list_communities_live_scoped(
        &self,
        folder_ids: &[uuid::Uuid],
    ) -> Result<Vec<serde_json::Value>, String> {
        if folder_ids.is_empty() {
            return Ok(vec![]);
        }
        let rows: Vec<(uuid::Uuid, Option<String>, i64, Vec<uuid::Uuid>)> =
            sqlx_core::query_as::query_as(
                "SELECT c.id, c.label, count(n.id) AS live_count, c.god_node_ids
               FROM inference.communities c
               LEFT JOIN sensei.nodes n
                 ON n.folder_id = c.folder_id AND n.community_id = c.community_id
              WHERE c.folder_id = ANY($1)
              GROUP BY c.id, c.label, c.god_node_ids
              ORDER BY live_count DESC, c.id",
            )
            .bind(folder_ids)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, label, count, gods)| {
            serde_json::json!({ "id": id, "label": label.unwrap_or_default(), "node_count": count, "god_node_ids": gods })
        }).collect())
    }

    /// The folder's communities with their `god_node_ids`, largest first — the
    /// input to description enrichment (D4.5). Bounded by `limit` so a huge cold
    /// repo enriches only its most significant clusters per detect run.
    pub async fn list_communities_with_god_nodes(
        &self,
        folder_id: &uuid::Uuid,
        limit: i64,
    ) -> Result<Vec<(i32, String, i32, Vec<uuid::Uuid>)>, String> {
        let rows: Vec<(i32, Option<String>, i32, Vec<uuid::Uuid>)> = sqlx_core::query_as::query_as(
            "SELECT community_id, label, node_count, god_node_ids
               FROM inference.communities
              WHERE folder_id = $1
              ORDER BY node_count DESC, community_id
              LIMIT $2",
        )
        .bind(folder_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(cid, label, n, gods)| (cid, label.unwrap_or_default(), n, gods))
            .collect())
    }

    /// `(id, name, kind)` for a set of node ids — builds community description
    /// facts from the god-node hubs. Empty input is a no-op.
    pub async fn get_node_name_kind(
        &self,
        ids: &[uuid::Uuid],
    ) -> Result<Vec<(uuid::Uuid, String, String)>, String> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let rows: Vec<(uuid::Uuid, String, String)> = sqlx_core::query_as::query_as(
            "SELECT id, name, kind::text FROM sensei.nodes WHERE id = ANY($1)",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// Stamp a community's model-authored `description` + its provenance
    /// (`props.source`), replacing the honest-empty placeholder from the
    /// authoritative write (D4.5). Only called on a successful narration-cache
    /// generation — a failure leaves the honest-empty NULL/`'null'` as written.
    pub async fn set_community_description(
        &self,
        folder_id: &uuid::Uuid,
        community_id: i32,
        description: &str,
        source: &str,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE inference.communities
                SET description = $3,
                    props = props || jsonb_build_object('source', $4::text),
                    modified_at = now()
              WHERE folder_id = $1 AND community_id = $2",
        )
        .bind(folder_id)
        .bind(community_id)
        .bind(description)
        .bind(source)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ── Reasoning Traces (inference) ─────────────────────────────────

    /// Upsert the current code-symbol names into the global `symbol_names`
    /// registry (monotonic — never prunes). The doc-drift scan reads this history
    /// to tell a REMOVED symbol (real drift) from an identifier that was never a
    /// symbol (prose/config — not drift). Returns the number of names recorded.
    pub async fn record_symbol_names(&self) -> Result<u64, String> {
        let sql = format!(
            "INSERT INTO sensei.symbol_names (name)
             SELECT DISTINCT name FROM sensei.nodes
              WHERE kind IN ({kinds}) AND name <> ''
             ON CONFLICT (name) DO UPDATE SET last_seen = now()",
            kinds = Self::DRIFT_SYMBOL_KINDS
        );
        let res =
            sqlx_core::query::query(&sql).execute(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    pub async fn scan_workspace_doc_drift(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<serde_json::Value, String> {
        use sensei_model::model::analysis::doc_drift::{
            extract_identifier_mentions, extract_mention_from_detail, is_broken_drift,
        };

        // 1. Load every doc node in this workspace along with its folder id
        //    and the absolute path so we can read the file content off disk.
        //    `n.content` is intentionally not stored for doc nodes today —
        //    the file remains the source of truth — so this scan reads the
        //    on-disk content each pass. Capped at 500 docs per run so a
        //    heavy workspace doesn't stall the request.
        #[allow(clippy::type_complexity)]
        let doc_rows: Vec<(uuid::Uuid, uuid::Uuid, String, String)> =
            sqlx_core::query_as::query_as(
                // `folders` is joined for `abs_path` and `folder_workspaces` for
                // the membership — two joins now, because they are two facts.
                // The migration replaced the single folders join with the
                // junction and left `f.abs_path` behind it, which Postgres
                // rejects as a missing FROM-clause entry rather than silently.
                "SELECT n.id, n.folder_id, f.abs_path, np.file_path
               FROM sensei.nodes n
               JOIN sensei.node_paths np ON np.node_id = n.id
               JOIN sensei.folders f ON f.id = n.folder_id
               JOIN sensei.workspace_code_folders fp ON fp.folder_id = n.folder_id
              WHERE fp.workspace_id = $1
                AND n.kind = 'doc'
              LIMIT 500",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;

        let scanned_docs = doc_rows.len();

        // 2. Load known code identifier names into a set once, so the
        //    per-mention lookup is a HashSet::contains (cheap) rather than a DB
        //    round-trip per mention. Two deliberate widenings vs the original
        //    (which over-fired ~all mentions as broken):
        //    - ALL code-symbol kinds, not just 7 — the old whitelist predated
        //      struct/enum/hook/component/extension, so real workspace symbols of
        //      those kinds were wrongly flagged.
        //    - GLOBAL, not per-workspace — a doc legitimately references its
        //      indexed dependencies' symbols (e.g. a rokkit component). Those
        //      resolve to a real node in another workspace, so their mention is
        //      not drift. (Cross-workspace name collisions can mask a removed
        //      same-named symbol — an accepted precision tradeoff to kill the
        //      dependency-reference false positives.)
        let code_names: Vec<(String,)> = sqlx_core::query_as::query_as(&format!(
            "SELECT DISTINCT name FROM sensei.nodes WHERE kind IN ({kinds})",
            kinds = Self::DRIFT_SYMBOL_KINDS
        ))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let mut known: std::collections::HashSet<String> =
            code_names.into_iter().map(|(n,)| n).collect();

        // Also treat DB schema identifiers as known: docs legitimately reference
        // table / column / view names and enum labels (`workspace_id`, `created_at`,
        // `tool_usage_stats`, `assistant_family`), which are real identifiers, not
        // drift — but they are never indexed as code-symbol nodes. Own-schemas
        // only (skip pg_catalog / information_schema noise).
        let schema_names: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT table_name AS name FROM information_schema.tables
              WHERE table_schema IN ('sensei','inference','activity','governance','staging')
             UNION
             SELECT column_name FROM information_schema.columns
              WHERE table_schema IN ('sensei','inference','activity','governance','staging')
             UNION
             SELECT e.enumlabel
               FROM pg_enum e JOIN pg_type t ON t.oid = e.enumtypid
               JOIN pg_namespace ns ON ns.oid = t.typnamespace
              WHERE ns.nspname IN ('sensei','inference','activity','governance')",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        known.extend(schema_names.into_iter().map(|(n,)| n));

        // 2b. Refresh the symbol-name history (monotonic upsert of the current
        //     symbols) so a symbol removed since a prior scan stays "known to have
        //     existed", then load the full history. The drift gate flags a mention
        //     ONLY when it was a real symbol (in `ever_symbols`) and no longer
        //     resolves (`known`) — so identifiers that were never symbols (enum
        //     variants, serde camelCase fields, string-dispatched tool names) are
        //     not drift. This is what removes the ~408 false positives.
        if let Err(e) = self.record_symbol_names().await {
            tracing::warn!(error = %e, "scan_workspace_doc_drift: record_symbol_names failed — history not refreshed this pass");
        }
        let ever_rows: Vec<(String,)> =
            sqlx_core::query_as::query_as("SELECT name FROM sensei.symbol_names")
                .fetch_all(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
        let ever_symbols: std::collections::HashSet<String> =
            ever_rows.into_iter().map(|(n,)| n).collect();

        // 2c. Section nodes (M4, sensei-core#102): `section` kind nodes the
        //     markdown indexer minted, keyed by (file_path, line_start) so a
        //     doc section can be matched to its code-graph section node.
        //     The section pass below attributes drift to the SECTION node
        //     and carries expected (section signature) + actual (mention)
        //     signatures; the file pass stays for section-less docs (and
        //     file-level mentions outside any matched section).
        let section_rows: Vec<(String, i32, uuid::Uuid, Option<String>)> =
            sqlx_core::query_as::query_as(
                "SELECT np.file_path, n.line_start, n.id, n.signature
                   FROM sensei.nodes n
                   JOIN sensei.node_paths np ON np.node_id = n.id
                   JOIN sensei.workspace_code_folders fp ON fp.folder_id = n.folder_id
                  WHERE fp.workspace_id = $1 AND n.kind = 'section'
                    AND n.line_start IS NOT NULL",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        let mut sections_by_file: std::collections::HashMap<
            String,
            Vec<(i64, uuid::Uuid, Option<String>)>,
        > = std::collections::HashMap::new();
        for (file_path, line_start, id, signature) in section_rows {
            sections_by_file.entry(file_path).or_default().push((line_start as i64, id, signature));
        }

        // 3. Fan the mentions out per doc, inserting `broken` drift rows for
        //    mentions that were a real symbol and no longer resolve. We check for
        //    an existing broken row via a subquery to avoid duplicates.
        let mut new_broken: i64 = 0;
        for (doc_id, folder_id, abs_path, file_path) in &doc_rows {
            // Read the doc content off disk. Unreadable files (deleted,
            // permission denied) silently skip — we never fail the whole
            // scan for one bad file.
            let full_path = std::path::Path::new(abs_path).join(file_path);
            let content = match std::fs::read_to_string(&full_path) {
                Ok(text) => text,
                Err(_) => continue,
            };
            // 3a. Section pass (M4): mentions inside a matched section
            //     attribute to that section's node, with signatures.
            if let Some(section_nodes) = sections_by_file.get(file_path) {
                let lines: Vec<&str> = content.lines().collect();
                let ir_sections = sensei_indexer::doc_indexer::extract_sections_pub(&content);
                for (idx, ir) in ir_sections.iter().enumerate() {
                    let Some((_, section_id, section_sig)) = section_nodes
                        .iter()
                        .find(|(line_start, _, _)| *line_start == ir.line_start as i64)
                    else {
                        continue;
                    };
                    let end_line = ir_sections
                        .get(idx + 1)
                        .map_or(lines.len(), |next| (next.line_start as usize).saturating_sub(1));
                    let start = (ir.line_start as usize).saturating_sub(1);
                    if start >= lines.len() {
                        continue;
                    }
                    let slice = lines[start..end_line.min(lines.len())].join("\n");
                    for mention in extract_identifier_mentions(&slice) {
                        if !is_broken_drift(&mention, &known, &ever_symbols) {
                            continue;
                        }
                        let detail = format!("Mentions `{mention}` which is not in the code.");
                        let existing: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
                            "SELECT id FROM inference.drift_items
                              WHERE doc_node_id = $1 AND detail = $2 AND resolved_at IS NULL
                              LIMIT 1",
                        )
                        .bind(section_id)
                        .bind(&detail)
                        .fetch_optional(&self.pool)
                        .await
                        .map_err(|e| e.to_string())?;
                        if existing.is_some() {
                            continue;
                        }
                        let expected = section_sig
                            .clone()
                            .unwrap_or_else(|| format!("section:{}", ir.heading));
                        sqlx_core::query::query(
                            "INSERT INTO inference.drift_items
                                (folder_id, doc_node_id, code_node_id, status, detail, expected_signature, actual_signature)
                             VALUES ($1, $2, $2, 'broken', $3, $4, $5)",
                        )
                        .bind(folder_id)
                        .bind(section_id)
                        .bind(&detail)
                        .bind(&expected)
                        .bind(&mention)
                        .execute(&self.pool)
                        .await
                        .map_err(|e| e.to_string())?;
                        new_broken += 1;
                    }
                }
            }
            let mentions = extract_identifier_mentions(&content);
            for mention in mentions {
                // Flag only names that WERE a real symbol and no longer resolve.
                if !is_broken_drift(&mention, &known, &ever_symbols) {
                    continue;
                }
                let detail = format!("Mentions `{mention}` which is not in the code.");
                // Skip if we already logged this same drift signal.
                let existing: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
                    "SELECT id FROM inference.drift_items
                      WHERE doc_node_id = $1 AND detail = $2 AND resolved_at IS NULL
                      LIMIT 1",
                )
                .bind(doc_id)
                .bind(&detail)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
                if existing.is_some() {
                    continue;
                }
                // The `doc_node_id -> code_node_id` invariant requires a code
                // node — the DDL enforces NOT NULL on the FK. Use the doc node
                // as a self-reference so the FK stays satisfied without a
                // dedicated "unresolved" sentinel. Callers rely on
                // `code_node_id` matching `doc_node_id` to mean "broken".
                sqlx_core::query::query(
                    "INSERT INTO inference.drift_items
                        (folder_id, doc_node_id, code_node_id, status, detail)
                     VALUES ($1, $2, $2, 'broken', $3)",
                )
                .bind(folder_id)
                .bind(doc_id)
                .bind(&detail)
                .execute(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
                new_broken += 1;
            }
        }

        // 4. Resolve any existing broken rows whose mention now RESOLVES —
        //    the doc got fixed or the code got added since the last scan.
        //    We re-parse each open row's detail to recover the mention name.
        let open_rows: Vec<(uuid::Uuid, String)> = sqlx_core::query_as::query_as(
            "SELECT di.id, di.detail
               FROM inference.drift_items di
               JOIN sensei.workspace_code_folders fp ON fp.folder_id = di.folder_id
              WHERE fp.workspace_id = $1
                AND di.status = 'broken'
                AND di.resolved_at IS NULL",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        let mut resolved: i64 = 0;
        for (drift_id, detail) in open_rows {
            // Clear an open row once it's no longer drift: the code came back /
            // the doc was fixed (now in `known`) OR the mention was never a real
            // symbol (absent from history) — the false-positive backlog.
            if let Some(mention) = extract_mention_from_detail(&detail)
                && !is_broken_drift(&mention, &known, &ever_symbols)
            {
                sqlx_core::query::query(
                    "UPDATE inference.drift_items
                        SET status = 'current', resolved_at = now()
                      WHERE id = $1",
                )
                .bind(drift_id)
                .execute(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
                resolved += 1;
            }
        }

        Ok(serde_json::json!({
            "scannedDocs": scanned_docs,
            "newBroken":   new_broken,
            "resolved":    resolved,
        }))
    }

    // ── Service registry + per-workspace scoping (T2 Slice B) ──────────────

    /// Enforce one-node-one-owner: a `folder`-kind (structural) subfolder must
    /// not carry a node that the workspace's canonical ROOT owner
    /// (git/standalone/subtree) already holds. Deletes each such duplicate —
    /// TWIN-GUARDED by identical `kind` AND a path-suffix match on BOTH
    /// `file_path` and `name`: the root node's repo-relative value must end in
    /// the structural node's subfolder-relative value (`right(...)` suffix, no
    /// LIKE wildcard hazard). For code symbols the `name` suffix collapses to an
    /// exact match (symbol names have no `/`, so the `'/' ||` separator can't
    /// spuriously match); for `file`/`module` nodes (where `name` is itself a
    /// path) the suffix catches the differing subfolder prefix. A node held
    /// UNIQUELY under a structural folder is therefore never removed — only
    /// proven duplicates are. Self-heals the pre-fix double-index residue (#101:
    /// members promoted to second index owners on 2026-07-13) and, run every
    /// scan, prevents future accumulation. Scoped to `root_id`. Edges cascade
    /// with the deleted nodes. Returns rows pruned.
    pub async fn dedup_structural_folder_nodes(&self, root_id: &uuid::Uuid) -> Result<u64, String> {
        let res = sqlx_core::query::query(
            "DELETE FROM sensei.nodes s
               USING sensei.folders sf
              WHERE s.folder_id = sf.id
                AND sf.kind IN ('folder'::sensei.folder_kind, 'module'::sensei.folder_kind)
                AND sf.root_id = $1
                AND EXISTS (
                  SELECT 1
                    FROM sensei.nodes g
                    JOIN sensei.folders gf ON gf.id = g.folder_id
                   -- The two folders SHARE a workspace. Membership is a set
                   -- now, so this is an intersection rather than an equality,
                   -- and a repository serving two workspaces makes that a real
                   -- difference rather than a spelling one.
                   WHERE EXISTS (SELECT 1
                                   FROM sensei.folder_workspaces a
                                   JOIN sensei.folder_workspaces b
                                     ON b.workspace_id = a.workspace_id
                                  WHERE a.folder_id = gf.id
                                    AND b.folder_id = sf.id)
                     AND gf.kind IN ('git'::sensei.folder_kind,
                                     'standalone'::sensei.folder_kind,
                                     'subtree'::sensei.folder_kind)
                     AND g.kind = s.kind
                     AND (g.name = s.name
                          OR right(g.name, char_length(s.name) + 1)
                             = ('/' || s.name))
                     -- Where each node LIVES, whichever way it records that.
                     -- A file-backed node reports it through `node_paths`; a
                     -- structural `module` node names a DIRECTORY and keeps it
                     -- in `props.dir`, because a directory has no `files` row to
                     -- key on (R13). Both are compared the same way: equal, or
                     -- the member's path is a suffix of the root's.
                     AND EXISTS (
                       SELECT 1 FROM (
                         SELECT COALESCE((SELECT gp.file_path FROM sensei.node_paths gp
                                           WHERE gp.node_id = g.id),
                                         g.props ->> 'dir') AS root_at
                              , COALESCE((SELECT sp.file_path FROM sensei.node_paths sp
                                           WHERE sp.node_id = s.id),
                                         s.props ->> 'dir') AS member_at
                       ) at
                        WHERE at.root_at IS NOT NULL AND at.member_at IS NOT NULL
                          AND (at.root_at = at.member_at
                               OR right(at.root_at, char_length(at.member_at) + 1)
                                  = ('/' || at.member_at))))",
        )
        .bind(root_id)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("dedup_structural_folder_nodes: {e}"))?;
        Ok(res.rows_affected())
    }

    /// Populate framework-pattern tags on files (`sensei.files.tags`) so
    /// `get_patterns` / `get_file_tags` return real files — they read
    /// `sensei.file_tags`, the view over them. (They were written to `kind='file'`
    /// nodes until the indexer stopped writing any, and were empty since.)
    ///
    /// The signal is the classifier's own node kinds: a file is tagged with the
    /// framework kinds of the symbols it contains (`hook`, `component`). This
    /// reuses the existing per-node classification — no separate tagger — and
    /// recomputes the full set per file (so a file that loses its last hook is
    /// cleared), scoped to one watch root. Runs in the scan reconcile. Returns
    /// files whose tags changed.
    pub async fn tag_files_by_framework_kind(&self, root_id: &uuid::Uuid) -> Result<u64, String> {
        // Tag each file (`sensei.files`) with the framework roles it plays, so `get_patterns`
        // / `get_file_tags` answer "which files are components / hooks / routes /
        // middleware". Two signals, merged into `tags` and recomputed each scan
        // (self-correcting — adds AND removes):
        //   • symbol-kind — the `hook`/`component` node-kinds the classifier emits
        //     for symbols the file contains.
        //   • file-role (path convention, per-framework) — a whole file that *is* a
        //     route or middleware. `route`/`middleware` aren't node kinds, they are
        //     file-level roles, so a path convention is the right per-adapter
        //     detector: SvelteKit `+page`/`+layout`/`+server`/`+error` + Next
        //     `page`/`route` → `route`; SvelteKit `hooks.{server,client}` + Next
        //     `middleware` → `middleware`.
        // A CTE computes the desired tag set once per file; only rows whose set
        // actually changes are written (idempotent, accurate `rows_affected`).
        let res = sqlx_core::query::query(
            r"WITH desired AS (
                SELECT fi.id,
                       COALESCE((
                         SELECT array_agg(DISTINCT tag ORDER BY tag) FROM (
                           SELECT s.kind::text AS tag
                             FROM sensei.nodes s
                            WHERE s.file_id = fi.id
                              AND s.kind IN ('hook','component')
                           UNION ALL
                           SELECT 'route'
                            WHERE fi.file_path ~ '(^|/)\+(page|layout|server|error)\.'
                               OR fi.file_path ~ '(^|/)(page|route)\.(tsx?|jsx?)$'
                           UNION ALL
                           SELECT 'middleware'
                            WHERE fi.file_path ~ '(^|/)hooks\.(server|client)\.(tsx?|jsx?)$'
                               OR fi.file_path ~ '(^|/)hooks\.(tsx?|jsx?)$'
                               OR fi.file_path ~ '(^|/)middleware\.(tsx?|jsx?)$'
                         ) src
                       ), '{}') AS tags
                  FROM sensei.files fi
                  JOIN sensei.folders f ON f.id = fi.folder_id
                 WHERE f.root_id = $1
              )
              UPDATE sensei.files fi
                 SET tags = d.tags
                FROM desired d
               WHERE fi.id = d.id
                 AND fi.tags IS DISTINCT FROM d.tags",
        )
        .bind(root_id)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("tag_files_by_framework_kind: {e}"))?;
        Ok(res.rows_affected())
    }

    /// Search functions across multiple folders (workspace-scoped variant).
    pub async fn search_functions_scoped(
        &self,
        folder_ids: &[uuid::Uuid],
        query: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<FunctionRow> = sqlx_core::query_as::query_as(
            "SELECT n.id, n.name, np.file_path, n.signature, n.line_start FROM sensei.nodes n
             JOIN sensei.node_paths np ON np.node_id = n.id
             WHERE n.folder_id = ANY($1) AND n.kind IN ('function'::sensei.node_kind, 'method'::sensei.node_kind)
             AND (n.name ILIKE '%' || $2 || '%' OR n.signature ILIKE '%' || $2 || '%')
             ORDER BY n.name LIMIT 50"
        ).bind(folder_ids).bind(query).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, name, fp, sig, line)| {
            serde_json::json!({ "id": id, "name": name, "file_path": fp, "signature": sig, "line_start": line })
        }).collect())
    }

    /// Search types across multiple folders (workspace-scoped variant).
    pub async fn search_types_scoped(
        &self,
        folder_ids: &[uuid::Uuid],
        query: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, String, Option<i32>)> = sqlx_core::query_as::query_as(
            "SELECT n.id, n.name, np.file_path, n.line_start FROM sensei.nodes n
             JOIN sensei.node_paths np ON np.node_id = n.id
             WHERE n.folder_id = ANY($1) AND n.kind IN ('class'::sensei.node_kind, 'struct'::sensei.node_kind, 'interface'::sensei.node_kind, 'enum'::sensei.node_kind, 'type'::sensei.node_kind)
             AND n.name ILIKE '%' || $2 || '%'
             ORDER BY n.name LIMIT 50"
        ).bind(folder_ids).bind(query).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, name, fp, line)| {
            serde_json::json!({ "id": id, "name": name, "file_path": fp, "line_start": line })
        }).collect())
    }

    /// Per-edge-kind resolution coverage for a scope: `(kind, resolved, total)`.
    ///
    /// This is how much the graph-navigation tools can actually be trusted, and
    /// until now nothing reported it — `get_workspace_summary` answered "10,614
    /// functions" while 43% of this workspace's `calls` edges were unresolved and
    /// `imports`/`extends`/`references` were at 0%, so a caller had no way to
    /// know a caller list might be partial or that a whole edge kind was empty.
    /// Surfacing it lets a reader decide to grep BEFORE trusting a lookup,
    /// instead of inferring it from a suspiciously short answer.
    pub async fn edge_resolution_by_kind(
        &self,
        folder_ids: &[uuid::Uuid],
    ) -> Result<Vec<(String, i64, i64)>, String> {
        let rows: Vec<(String, i64, i64)> = sqlx_core::query_as::query_as(
            "SELECT kind::text, count(target_id), count(*)
               FROM sensei.edges
              WHERE folder_id = ANY($1)
              GROUP BY kind
              ORDER BY count(*) DESC",
        )
        .bind(folder_ids)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// Count nodes by kind across multiple folders (workspace-scoped variant).
    pub async fn count_nodes_by_kind_scoped(
        &self,
        folder_ids: &[uuid::Uuid],
    ) -> Result<std::collections::HashMap<String, i64>, String> {
        let rows: Vec<(String, i64)> = sqlx_core::query_as::query_as(
            "SELECT kind::text, COUNT(*) FROM sensei.nodes WHERE folder_id = ANY($1) GROUP BY kind",
        )
        .bind(folder_ids)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().collect())
    }

    /// Get all nodes across multiple folders (workspace-scoped variant).
    pub async fn get_nodes_scoped(
        &self,
        folder_ids: &[uuid::Uuid],
    ) -> Result<Vec<serde_json::Value>, String> {
        // file_path is Option: reference stubs + lib_symbol nodes have none. The
        // whole-graph projection must decode them without erroring (they serialize
        // to a null file_path); NULLs sort last under ORDER BY file_path.
        // `fqn`/`resolved` are projected (7.2) so the Atlas can key symbols by
        // moniker and distinguish enriched defs from reference stubs. `fqn` is NULL
        // for pre-FQN/legacy rows; `resolved` is NOT NULL (defaults false).
        let rows: Vec<AtlasNodeRow> = sqlx_core::query_as::query_as(
            "SELECT n.id, n.kind::text, n.name, np.file_path, n.parent_id, n.line_start, n.line_end, n.community_id, n.folder_id, n.language, n.fqn, n.resolved, n.is_test, n.is_exported \
               FROM sensei.nodes n LEFT JOIN sensei.node_paths np ON np.node_id = n.id \
              WHERE n.folder_id = ANY($1) ORDER BY np.file_path, n.line_start, n.parent_id, n.id"
        ).bind(folder_ids).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, kind, name, fp, pid, ls, le, community_id, folder_id, language, fqn, resolved, is_test, is_exported)| {
            serde_json::json!({ "id": id, "kind": kind, "name": name, "file_path": fp, "parent_id": pid, "line_start": ls, "line_end": le, "community_id": community_id, "folder_id": folder_id, "language": language, "fqn": fqn, "resolved": resolved, "is_test": is_test, "is_exported": is_exported })
        }).collect())
    }

    /// Get edges by kind across multiple folders (workspace-scoped variant).
    pub async fn get_edges_scoped(
        &self,
        folder_ids: &[uuid::Uuid],
        kind: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        self.get_edges_scoped_kinds(folder_ids, &[kind]).await
    }

    /// Get edges of ANY of `kinds` across multiple folders (7.1) — the graph
    /// layout set is `calls,imports,extends` (+`implements` once emitted), not the
    /// single `calls` the node view used to fetch. Each row carries its `kind` so
    /// the client can style/overlay per relationship type.
    pub async fn get_edges_scoped_kinds(
        &self,
        folder_ids: &[uuid::Uuid],
        kinds: &[&str],
    ) -> Result<Vec<serde_json::Value>, String> {
        let kinds_owned: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
        let rows: Vec<StoredEdge> = sqlx_core::query_as::query_as(
            "SELECT id, source_id, target_id, target_name, kind::text FROM sensei.edges
              WHERE folder_id = ANY($1) AND kind::text = ANY($2)",
        )
        .bind(folder_ids)
        .bind(&kinds_owned)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, src, tgt, name, kind)| {
            serde_json::json!({ "id": id, "source_id": src, "target_id": tgt, "target_name": name, "kind": kind })
        }).collect())
    }

    // ── Gateway fallback chains + role assignments ──────────────────────
    //
    // Reads and writes for the Model Assignments wizard step. The DDL
    // model puts an optional `role` on `gateway.fallback_chains` (unique
    // when set); a chain-with-a-role IS the role assignment. Utility
    // chains (consensus-*) keep role=null and stay invisible to the
    // wizard.
}

// ── Structure diagram (#205) ────────────────────────────────────────────────

/// `(id, label, package, module, top_module, language, files, symbols)` — the
/// Structure diagram's node row. Named rather than spelled inline because it is
/// a wide projection and the columns are told apart by POSITION.
type StructureNodeRow =
    (String, String, Option<String>, Option<String>, Option<String>, Option<String>, i64, i64);

/// One node of the Structure diagram, at whichever level was asked for.
///
/// `id` is the GROUPING KEY and is what edges reference, so the same struct
/// serves all three levels: a file path at `file`, `package/top-module` at
/// `module`, the package alone at `package`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct StructureNode {
    pub id: String,
    pub label: String,
    pub package: String,
    pub module: String,
    pub language: Option<String>,
    /// The containment chain the diagram draws its rim from: package -> top
    /// module -> leaf, truncated at whatever level this node IS.
    ///
    /// FROM THE FQN, NEVER THE FILESYSTEM. A workspace member sits at a
    /// directory path that says nothing about the package it declares, so a
    /// directory-derived tree disagrees with the call graph for every one of
    /// them. Derived here rather than client-side so three consumers cannot
    /// each re-derive it differently.
    pub path: Vec<String>,
    /// Files rolled into this node — 1 at `file` level, the group size above it.
    pub files: i64,
    /// Symbols declared beneath it. The node's weight on the diagram.
    pub symbols: i64,
}

/// The `component_zones` select list, in order. A tuple because this crate
/// depends on `sqlx-core` alone and so has no `FromRow` derive — the same shape
/// [`StructureNodeRow`] uses, and the reason the `SELECT` names its columns
/// explicitly rather than using `*`.
type ZoneRow = (String, i64, i64, i64, i64, Option<f64>, Option<f64>, Option<f64>, Option<String>);

/// One module's position on Martin's main sequence.
///
/// Every derived field is `Option` on purpose — see
/// [`PgStore::component_zones`].
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Zone {
    pub component: String,
    /// Type-declaring symbols. The denominator of `A`, and the point's area.
    pub types: i64,
    pub abstract_types: i64,
    /// Afferent coupling: distinct internal modules depending on this one.
    pub ca: i64,
    /// Efferent coupling: distinct internal modules plus library packages.
    pub ce: i64,
    /// `abstract_types / types`, or `None` when the module declares no type.
    pub abstractness: Option<f64>,
    /// `ce / (ca + ce)`, or `None` when the module has no coupling at all.
    pub instability: Option<f64>,
    /// `|A + I − 1|`. `None` when either input is.
    pub distance: Option<f64>,
    /// `pain` | `useless` | `risk` | `main`, or `None` with no distance.
    pub zone: Option<String>,
}

/// One bundled edge between two [`StructureNode`]s at the requested level.
#[derive(Debug, Clone, serde::Serialize)]
pub struct StructureEdge {
    pub source: String,
    pub target: String,
    pub kind: String,
    /// `in_module` | `cross_module` | `cross_package`, from `structure_edges`.
    /// Computed in the view so three consumers cannot each re-derive it.
    pub span: String,
    pub occurrences: i64,
}

/// THE LEVEL EXPRESSION, in one place.
///
/// `module` DELEGATES to `sensei.module_of`, which is where the module identity
/// now lives (#222). The expression used to be spelled out here, and `module_edges`
/// needs the identical one — the Layers screen draws nodes from this rollup and
/// edges from that view, so two spellings would put a node on one screen and its
/// dependencies on another. `module_of` is IMMUTABLE and PostgreSQL inlines it,
/// so the plan is unchanged; its doc comment carries the measurements behind the
/// first-segment choice (150 groups over 1,751 files against 1,446 whole-path
/// ones) and behind taking the package as well as the module.
/// The CTE `ws_files(m, repository_id, path)`: every file of workspace `$1`
/// with its module and its REPOSITORY-relative path. A file's own path is
/// relative to its folder, which for a monorepo member sits below the
/// repository root, so the folder's offset from the root is put back — the
/// spelling git and qlty use. Shared by the co-change and complexity reads.
fn workspace_file_paths_cte() -> String {
    let module = structure_group_sql("module", "sg.");
    format!(
        "ws_files AS (
           SELECT DISTINCT {module} AS m, f.repository_id,
                  CASE WHEN f.abs_path = root.abs_path THEN fi.file_path
                       ELSE substr(f.abs_path, length(root.abs_path) + 2) || '/' || fi.file_path END AS path
             FROM sensei.structure_graph sg
             JOIN sensei.files fi ON fi.id = sg.file_id
             JOIN sensei.folders f ON f.id = fi.folder_id
             JOIN sensei.folders root ON root.repository_id = f.repository_id AND root.kind = 'git'
            WHERE sg.workspace_id = $1 AND f.repository_id IS NOT NULL
         )"
    )
}

fn structure_group_sql(level: &str, prefix: &str) -> String {
    match level {
        "package" => format!("{prefix}package"),
        "module" => format!("sensei.module_of({prefix}package, {prefix}module)"),
        // `file` and anything unrecognised. The caller validates; this stays
        // total so a bad level can never produce a SQL fragment that is wrong
        // rather than merely narrow.
        _ => format!("{prefix}file_path"),
    }
}

impl PgStore {
    /// Nodes of the Structure diagram for one workspace, rolled up to `level`.
    ///
    /// Reads `sensei.structure_graph`, which is already internal-only and
    /// already resolves membership through `folder_workspaces` — so a repository
    /// serving two workspaces contributes its files to BOTH, and neither sees the
    /// other's.
    pub async fn structure_nodes(
        &self,
        workspace_id: &uuid::Uuid,
        level: &str,
    ) -> Result<Vec<StructureNode>, String> {
        let group = structure_group_sql(level, "");
        // The module's top segment, spelled by the SAME helper the `module`
        // level uses, so the path and the grouping can never disagree about
        // where a module begins.
        let top = structure_group_sql("module", "");
        // `mode()` for the descriptive columns: at file level there is exactly
        // one row per group so it is the identity, and above it the modal value
        // is the honest summary of a group that spans several.
        let sql = format!(
            "SELECT {group} AS id
                  , {group} AS label
                  , mode() within group (order by package)  AS package
                  , mode() within group (order by module)   AS module
                  , mode() within group (order by {top})    AS top_module
                  , mode() within group (order by language) AS language
                  , count(*)::bigint                        AS files
                  , coalesce(sum(symbols), 0)::bigint       AS symbols
               FROM sensei.structure_graph
              WHERE workspace_id = $1
              GROUP BY 1, 2
              ORDER BY symbols DESC, id"
        );
        let rows: Vec<StructureNodeRow> = sqlx_core::query_as::query_as(&sql)
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(id, label, package, module, top_module, language, files, symbols)| {
                let package = package.unwrap_or_default();
                // `top_module` already carries `package/top`, which is the
                // module level's own id — take its tail so the chain does not
                // repeat the package it is nested under.
                let top = top_module
                    .as_deref()
                    .and_then(|t| t.rsplit('/').next())
                    .unwrap_or_default()
                    .to_string();
                let path = match level {
                    "package" => vec![package.clone()],
                    "module" => vec![package.clone(), top],
                    _ => vec![package.clone(), top, id.clone()],
                };
                StructureNode {
                    id,
                    label,
                    package,
                    module: module.unwrap_or_default(),
                    language,
                    path,
                    files,
                    symbols,
                }
            })
            .collect())
    }

    /// Edges of the Structure diagram for one workspace, rolled up to `level` and
    /// restricted to `kinds`.
    ///
    /// A self-loop produced BY the rollup is dropped: two files of one module
    /// calling each other is an edge at file level and nothing at module level,
    /// and drawing it as a loop asserts a relationship the module does not have
    /// with itself.
    /// WHEN THIS WORKSPACE'S GRAPH LAST CHANGED — the version every cached
    /// diagram payload is keyed on (#233).
    ///
    /// The latest `files.indexed_at` across the workspace's folders. That column
    /// moves whenever a file is walked and its nodes and edges are rewritten,
    /// which is the only way anything behind `structure_edges` changes, so a
    /// matching version means a cached payload is still the right answer.
    ///
    /// NOT `folders.modified_at`, which was the cheaper candidate and is the
    /// wrong one. Measured 2026-10-06 mid-scan on workspace `sensei`: the folder
    /// row said 20:53 while its newest indexed file said 20:20 — the folder row
    /// moves for reasons that are not a graph change, and a version that moves
    /// without the data is a cache that never hits.
    ///
    /// `None` IS A VERSION, not a failure: a workspace whose folders hold no
    /// indexed file has no graph yet, and two such states are the same state.
    /// A failure is an `Err` and is never flattened into it.
    ///
    /// 93 ms over 101,266 `files` rows, against the 1.5-74 s read it guards.
    ///
    /// Measured 2026-12-31 this probe itself took 6.5 s on workspace `sensei`
    /// (1,053 folders): joining `workspace_code_folders` drags in the
    /// `linked_worktree_folders` view, whose self-join over `folders` with
    /// per-row `canonical_path` calls costs seconds before the max is even
    /// taken — on EVERY diagram request, cache hit or miss. So the folder set
    /// is taken from `folder_workspaces` (a plain join, ~7 ms) and the
    /// linked-worktree exclusion is replicated over just those rows in Rust
    /// ([`canonical_path`]/[`path_is_below`] mirror the SQL functions the view
    /// uses; main-checkout detection stays in SQL over git folders only).
    /// The folder set is identical, so the version — and the cache contract
    /// above — is unchanged (worktree_scope_tests pin it).
    pub async fn workspace_graph_version(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Option<chrono::DateTime<chrono::Utc>>, String> {
        let rows: Vec<(uuid::Uuid, String, String, Option<String>)> =
            sqlx_core::query_as::query_as(
                "SELECT fw.folder_id, f.abs_path, f.kind::text, f.git_common_dir
                   FROM sensei.folder_workspaces fw
                   JOIN sensei.folders f ON f.id = fw.folder_id
                  WHERE fw.workspace_id = $1",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| format!("workspace_graph_version: folders: {e}"))?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mains: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT git_common_dir FROM sensei.folders
              WHERE kind = 'git' AND git_common_dir IS NOT NULL
                AND sensei.canonical_path(git_common_dir)
                    = sensei.canonical_path(abs_path) || '/.git'",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("workspace_graph_version: mains: {e}"))?;
        let main_gcds: std::collections::HashSet<&str> =
            mains.iter().map(|(g,)| g.as_str()).collect();
        let worktrees: Vec<(uuid::Uuid, &str)> = rows
            .iter()
            .filter(|(_, abs, kind, gcd)| {
                kind == "git"
                    && gcd.as_deref().is_some_and(|g| {
                        main_gcds.contains(g)
                            && canonical_path(g) != format!("{}/.git", canonical_path(abs))
                    })
            })
            .map(|(id, abs, _, _)| (*id, abs.as_str()))
            .collect();
        let folder_ids: Vec<uuid::Uuid> = rows
            .iter()
            .filter(|(id, abs, _, _)| {
                !worktrees.iter().any(|(wt_id, wt_abs)| id == wt_id || path_is_below(abs, wt_abs))
            })
            .map(|(id, _, _, _)| *id)
            .collect();
        if folder_ids.is_empty() {
            return Ok(None);
        }
        let row: (Option<chrono::DateTime<chrono::Utc>>,) = sqlx_core::query_as::query_as(
            "SELECT max(indexed_at) FROM sensei.files WHERE folder_id = ANY($1)",
        )
        .bind(&folder_ids)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| format!("workspace_graph_version: {e}"))?;
        Ok(row.0)
    }

    /// Every file of a workspace as `(module, path)`, the module grouped as
    /// [`Self::codemap_module_files`] groups it — what L0 counts by role (M17).
    pub async fn codemap_module_paths(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<(String, String)>, String> {
        let group = structure_group_sql("module", "");
        let sql = format!(
            "SELECT {group}, file_path
               FROM sensei.structure_graph
              WHERE workspace_id = $1"
        );
        sqlx_core::query_as::query_as(&sql)
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| format!("codemap_module_paths: {e}"))
    }

    /// One module's files, for the Code map's L1: `(file id, path, symbols)`,
    /// largest first. The module is matched by the same `module_of` identity
    /// the module level groups by, so L0's block and L1's files agree.
    pub async fn codemap_module_files(
        &self,
        workspace_id: &uuid::Uuid,
        module: &str,
    ) -> Result<Vec<(uuid::Uuid, String, i64)>, String> {
        let group = structure_group_sql("module", "");
        let sql = format!(
            "SELECT file_id, file_path, symbols::bigint
               FROM sensei.structure_graph
              WHERE workspace_id = $1 AND {group} = $2
              ORDER BY symbols DESC, file_path"
        );
        sqlx_core::query_as::query_as(&sql)
            .bind(workspace_id)
            .bind(module)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| format!("codemap_module_files: {e}"))
    }

    /// Each module's functions and how many exceed cyclomatic 10, from local
    /// qlty's last measurement (Code map, Complexity). A module none of whose
    /// files were measured is absent — not zero.
    pub async fn codemap_module_complexity(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<std::collections::HashMap<String, (i64, i64)>, String> {
        let ws_files = workspace_file_paths_cte();
        let sql = format!(
            "WITH {ws_files}
             SELECT w.m, sum(c.functions)::bigint, sum(c.complex)::bigint
               FROM ws_files w
               JOIN sensei.file_complexity c ON c.repository_id = w.repository_id AND c.path = w.path
              GROUP BY w.m"
        );
        let rows: Vec<(String, i64, i64)> = sqlx_core::query_as::query_as(&sql)
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| format!("codemap_module_complexity: {e}"))?;
        Ok(rows.into_iter().map(|(m, f, c)| (m, (f, c))).collect())
    }

    /// Every measured file in the workspace with its module: `(module, path,
    /// functions, complex, max_cyclo)`, from local qlty's last measurement — the
    /// Complexity tree's leaves. A file never measured is absent, not zero.
    pub async fn codemap_file_complexity(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<(String, String, i64, i64, i64)>, String> {
        let ws_files = workspace_file_paths_cte();
        let sql = format!(
            "WITH {ws_files}
             SELECT w.m, w.path, c.functions::bigint, c.complex::bigint, c.max_cyclo::bigint
               FROM ws_files w
               JOIN sensei.file_complexity c ON c.repository_id = w.repository_id AND c.path = w.path
              ORDER BY w.m, w.path"
        );
        sqlx_core::query_as::query_as(&sql)
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| format!("codemap_file_complexity: {e}"))
    }

    /// Replace a repository's measured complexity with one HEAD's measurement.
    pub async fn replace_file_complexity(
        &self,
        repository_id: &uuid::Uuid,
        sha: &str,
        files: &std::collections::HashMap<String, sensei_model::qlty::FileComplexity>,
    ) -> Result<u64, String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        sqlx_core::query::query("DELETE FROM sensei.file_complexity WHERE repository_id = $1")
            .bind(repository_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| format!("replace_file_complexity: clear: {e}"))?;
        let (paths, functions, complex, max): (Vec<&str>, Vec<i32>, Vec<i32>, Vec<i32>) =
            files.iter().fold((vec![], vec![], vec![], vec![]), |mut acc, (p, f)| {
                acc.0.push(p.as_str());
                acc.1.push(f.functions);
                acc.2.push(f.complex);
                acc.3.push(f.max_cyclo);
                acc
            });
        let res = sqlx_core::query::query(
            "INSERT INTO sensei.file_complexity (repository_id, path, functions, complex, max_cyclo, measured_sha)
             SELECT $1, p, f, c, m, $6
               FROM unnest($2::text[], $3::int[], $4::int[], $5::int[]) AS t(p, f, c, m)",
        )
        .bind(repository_id)
        .bind(&paths)
        .bind(&functions)
        .bind(&complex)
        .bind(&max)
        .bind(sha)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("replace_file_complexity: insert: {e}"))?;
        tx.commit().await.map_err(|e| format!("replace_file_complexity: commit: {e}"))?;
        Ok(res.rows_affected())
    }

    /// The HEAD a repository's complexity was last measured at, if ever.
    pub async fn complexity_sha(
        &self,
        repository_id: &uuid::Uuid,
    ) -> Result<Option<String>, String> {
        let row: Option<(String,)> = sqlx_core::query_as::query_as(
            "SELECT measured_sha FROM sensei.file_complexity WHERE repository_id = $1 LIMIT 1",
        )
        .bind(repository_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("complexity_sha: {e}"))?;
        Ok(row.map(|r| r.0))
    }

    /// Replace a repository's duplicate groups with one measurement's, whole.
    pub async fn replace_duplicates(
        &self,
        repository_id: &uuid::Uuid,
        sha: &str,
        groups: &[sensei_model::qlty::DuplicateGroup],
    ) -> Result<u64, String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        sqlx_core::query::query("DELETE FROM sensei.code_duplicates WHERE repository_id = $1")
            .bind(repository_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| format!("replace_duplicates: clear: {e}"))?;
        let rows = serde_json::to_value(groups).map_err(|e| e.to_string())?;
        let res = sqlx_core::query::query(
            "INSERT INTO sensei.code_duplicates (repository_id, hash, identical, mass, lines, copies, measured_sha)
             SELECT $1, g->>'hash', (g->>'identical')::boolean, (g->>'mass')::real,
                    (g->>'lines')::int, g->'copies', $3
               FROM jsonb_array_elements($2) AS g",
        )
        .bind(repository_id)
        .bind(&rows)
        .bind(sha)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("replace_duplicates: insert: {e}"))?;
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// A workspace's duplicate groups, largest first — at most `limit`, with
    /// the total, how many of its repositories have been measured, and how many
    /// it has. A repository is measured once qlty has run at its HEAD
    /// (`file_complexity` carries that measurement's commit).
    pub async fn workspace_duplicates(
        &self,
        workspace_id: &uuid::Uuid,
        limit: i64,
    ) -> Result<(Vec<serde_json::Value>, i64, i64, i64), String> {
        let groups: Vec<(serde_json::Value,)> = sqlx_core::query_as::query_as(
            "SELECT jsonb_build_object('repository', r.name, 'hash', d.hash, 'identical', d.identical,
                                       'mass', d.mass, 'lines', d.lines, 'copies', d.copies,
                                       'measured_sha', d.measured_sha)
               FROM sensei.code_duplicates d
               JOIN sensei.repositories_in_workspaces rw ON rw.repository_id = d.repository_id
               JOIN sensei.repositories r ON r.id = d.repository_id
              WHERE rw.workspace_id = $1
              ORDER BY d.mass DESC, d.hash
              LIMIT $2",
        )
        .bind(workspace_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("workspace_duplicates: {e}"))?;
        let (total, measured, repos): (i64, i64, i64) = sqlx_core::query_as::query_as(
            "SELECT (SELECT count(*) FROM sensei.code_duplicates d
                       JOIN sensei.repositories_in_workspaces rw ON rw.repository_id = d.repository_id
                      WHERE rw.workspace_id = $1),
                    (SELECT count(*) FROM sensei.repositories_in_workspaces rw
                      WHERE rw.workspace_id = $1
                        AND EXISTS (SELECT 1 FROM sensei.file_complexity c WHERE c.repository_id = rw.repository_id)),
                    (SELECT count(*) FROM sensei.repositories_in_workspaces rw WHERE rw.workspace_id = $1)",
        )
        .bind(workspace_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| format!("workspace_duplicates: counts: {e}"))?;
        Ok((groups.into_iter().map(|g| g.0).collect(), total, measured, repos))
    }

    /// Module pairs that changed in the same commits (Code map, Hidden coupling):
    /// `(a, b, together, a's changes, b's changes)` for pairs together at least
    /// `min_together` times, and how many commits touched the workspace's code.
    ///
    /// A commit's paths are relative to its REPOSITORY; a file's to its folder,
    /// which for a monorepo member sits below the repository root — so the
    /// folder's own offset from the root is put back before matching. A commit
    /// that touched more than `max_modules` modules (a rename sweep, a format
    /// pass) says nothing about which modules belong together and is left out.
    pub async fn codemap_cochange(
        &self,
        workspace_id: &uuid::Uuid,
        max_modules: i64,
        min_together: i64,
    ) -> Result<(Vec<(String, String, i64, i64, i64)>, i64), String> {
        let ws_files = workspace_file_paths_cte();
        let touched = format!(
            "WITH {ws_files}, touched AS (
               SELECT DISTINCT cf.repository_id, cf.sha, w.m
                 FROM sensei.commit_files cf
                 JOIN ws_files w ON w.repository_id = cf.repository_id AND w.path = cf.path
             )"
        );
        let pairs_sql = format!(
            "{touched}, sized AS (
               SELECT t.*, count(*) OVER (PARTITION BY t.repository_id, t.sha) AS n FROM touched t
             ), pairs AS (
               SELECT a.m AS a, b.m AS b, count(*)::bigint AS together
                 FROM sized a
                 JOIN sized b ON a.repository_id = b.repository_id AND a.sha = b.sha AND a.m < b.m
                WHERE a.n <= $2
                GROUP BY 1, 2
             ), changes AS (SELECT m, count(*)::bigint AS n FROM touched GROUP BY m)
             SELECT p.a, p.b, p.together, ca.n, cb.n
               FROM pairs p JOIN changes ca ON ca.m = p.a JOIN changes cb ON cb.m = p.b
              WHERE p.together >= $3"
        );
        let pairs: Vec<(String, String, i64, i64, i64)> = sqlx_core::query_as::query_as(&pairs_sql)
            .bind(workspace_id)
            .bind(max_modules)
            .bind(min_together)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| format!("codemap_cochange: {e}"))?;
        let count_sql =
            format!("{touched} SELECT count(DISTINCT (repository_id, sha))::bigint FROM touched");
        let (commits,): (i64,) = sqlx_core::query_as::query_as(&count_sql)
            .bind(workspace_id)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| format!("codemap_cochange: {e}"))?;
        Ok((pairs, commits))
    }

    /// A file's path, when the file is this workspace's (Code map L2).
    pub async fn codemap_file_path(
        &self,
        workspace_id: &uuid::Uuid,
        file_id: &uuid::Uuid,
    ) -> Result<Option<String>, String> {
        let row: Option<(String,)> = sqlx_core::query_as::query_as(
            "SELECT fi.file_path FROM sensei.files fi
               JOIN sensei.workspace_code_folders fw ON fw.folder_id = fi.folder_id
              WHERE fi.id = $2 AND fw.workspace_id = $1
              LIMIT 1",
        )
        .bind(workspace_id)
        .bind(file_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("codemap_file_path: {e}"))?;
        Ok(row.map(|r| r.0))
    }

    /// A file's symbols, in source order: `(id, name, kind, line)`.
    pub async fn codemap_file_symbols(
        &self,
        file_id: &uuid::Uuid,
    ) -> Result<Vec<(uuid::Uuid, String, String, Option<i32>)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT id, name, kind::text, line_start FROM sensei.nodes
              WHERE file_id = $1 ORDER BY line_start NULLS LAST, name",
        )
        .bind(file_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("codemap_file_symbols: {e}"))
    }

    /// The symbols one call away from a file, outside it and inside the
    /// workspace: its callers (`inbound`) or callees, heaviest first, at most
    /// `limit`. Each row is `(id, name, file, calls, how many there are in all)`.
    pub async fn codemap_file_neighbours(
        &self,
        workspace_id: &uuid::Uuid,
        file_id: &uuid::Uuid,
        inbound: bool,
        limit: i64,
    ) -> Result<Vec<(uuid::Uuid, String, Option<String>, i64, i64)>, String> {
        let (inside, outside) =
            if inbound { ("target_id", "source_id") } else { ("source_id", "target_id") };
        let sql = format!(
            "SELECT o.id, o.name, ofi.file_path, count(*)::bigint AS calls,
                    count(*) OVER ()::bigint AS total
               FROM sensei.edges e
               JOIN sensei.nodes i ON i.id = e.{inside}
               JOIN sensei.nodes o ON o.id = e.{outside}
               JOIN sensei.workspace_code_folders fw ON fw.folder_id = o.folder_id AND fw.workspace_id = $1
               LEFT JOIN sensei.files ofi ON ofi.id = o.file_id
              WHERE i.file_id = $2 AND o.file_id IS DISTINCT FROM $2 AND e.kind = 'calls'
              GROUP BY o.id, o.name, ofi.file_path
              ORDER BY calls DESC, o.name
              LIMIT $3"
        );
        sqlx_core::query_as::query_as(&sql)
            .bind(workspace_id)
            .bind(file_id)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| format!("codemap_file_neighbours: {e}"))
    }

    pub async fn structure_edges(
        &self,
        workspace_id: &uuid::Uuid,
        level: &str,
        kinds: &[String],
    ) -> Result<Vec<StructureEdge>, String> {
        let src = structure_group_sql(level, "source_");
        let tgt = structure_group_sql(level, "target_");
        // `source_file`/`target_file` are the path columns on this view, so the
        // file-level grouping key has to name them rather than `file_path`.
        let (src, tgt) = if level == "file" || !matches!(level, "module" | "package") {
            ("source_file".to_string(), "target_file".to_string())
        } else {
            (src, tgt)
        };
        let sql = format!(
            "SELECT {src} AS source
                  , {tgt} AS target
                  , kind
                  , mode() within group (order by span) AS span
                  , sum(occurrences)::bigint            AS occurrences
               FROM sensei.structure_edges
              WHERE workspace_id = $1
                AND kind = ANY($2)
                AND {src} <> {tgt}
              GROUP BY 1, 2, 3
              ORDER BY occurrences DESC"
        );
        let rows: Vec<(String, String, String, Option<String>, i64)> =
            sqlx_core::query_as::query_as(&sql)
                .bind(workspace_id)
                .bind(kinds)
                .fetch_all(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(source, target, kind, span, occurrences)| StructureEdge {
                source,
                target,
                kind,
                span: span.unwrap_or_else(|| "cross_module".to_string()),
                occurrences,
            })
            .collect())
    }

    /// The dependency graph one Layers or Cycles screen ranks, at `level`.
    ///
    /// Returns [`sensei_model::model::analysis::layering::Dep`] directly rather than a third
    /// near-identical row struct: `(source, target, occurrences)` is already
    /// what the analysis takes, and a transform in between would be a place for
    /// the two to drift.
    ///
    /// ## Why the grain branches, and why that is not two definitions
    ///
    /// `module` reads `sensei.module_edges`, which KEEPS a module's dependency
    /// on itself. `file` reads `sensei.structure_edges`, where a file depending
    /// on itself does not exist — the view drops it at source, because at file
    /// grain it is the largest population and draws nothing. So the diagonal is
    /// present at one grain and absent at the other as a property of the DATA,
    /// not of this function, and `self_deps` is correctly empty for `file`.
    ///
    /// `PgStore::structure_edges` cannot serve the module case: it drops every
    /// self-dependency produced by the rollup, which the Structure diagram needs
    /// (a module looping to itself draws nothing) and the layering lane must
    /// not have done for it — a module whose only dependency is on itself would
    /// otherwise vanish, and 9 modules of workspace `sensei` are in that state.
    ///
    /// Both grains name their units with `sensei.module_of` / the file path, the
    /// same expressions [`structure_group_sql`] uses, so the units this returns
    /// are exactly the ones [`PgStore::structure_nodes`] places.
    pub async fn dependency_graph(
        &self,
        workspace_id: &uuid::Uuid,
        level: &str,
        kinds: &[String],
    ) -> Result<Vec<sensei_model::model::analysis::layering::Dep>, String> {
        let sql = if level == "module" {
            "SELECT source_module, target_module, sum(occurrences)::bigint
               FROM sensei.module_edges
              WHERE workspace_id = $1 AND kind = ANY($2)
              GROUP BY 1, 2
              ORDER BY 3 DESC, 1, 2"
                .to_string()
        } else {
            let src = structure_group_sql(level, "source_");
            let tgt = structure_group_sql(level, "target_");
            let (src, tgt) = if level == "package" {
                (src, tgt)
            } else {
                ("source_file".to_string(), "target_file".to_string())
            };
            format!(
                "SELECT {src}, {tgt}, sum(occurrences)::bigint
                   FROM sensei.structure_edges
                  WHERE workspace_id = $1 AND kind = ANY($2)
                  GROUP BY 1, 2
                  ORDER BY 3 DESC, 1, 2"
            )
        };
        let rows: Vec<(Option<String>, Option<String>, i64)> = sqlx_core::query_as::query_as(&sql)
            .bind(workspace_id)
            .bind(kinds)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        // A NULL unit means the symbol carried no package, so `module_of`
        // propagated. Skipped rather than coalesced to "": a bucket named ""
        // would collect every unplaceable symbol in the workspace into one
        // invented module and sit at the bottom of every layering.
        Ok(rows
            .into_iter()
            .filter_map(|(s, t, w)| match (s, t) {
                (Some(source), Some(target)) => {
                    Some(sensei_model::model::analysis::layering::Dep {
                        source,
                        target,
                        occurrences: w,
                    })
                }
                _ => None,
            })
            .collect())
    }

    /// One module's position on Martin's main sequence, for the Zones diagram.
    ///
    /// `abstractness`, `instability`, `distance` and `zone` are `Option` and
    /// that is the whole contract: `sensei.component_zones` returns NULL rather
    /// than 0 when a denominator is empty, because a module declaring no type is
    /// not "maximally concrete" and one nothing touches is not "maximally
    /// stable". Decoding into a non-optional field would quietly restore the
    /// fabrication the view exists to refuse.
    ///
    /// Ordered worst-first — a diagram shows every point, but every list beside
    /// it wants the ones furthest off the sequence, and NULLs last so an
    /// unplaceable module never heads the table.
    ///
    /// `component_zones` is a FUNCTION taking the workspace, not a view filtered
    /// by one. Its four halves are outer-joined so a module with no coupling
    /// survives, and PostgreSQL will not push a predicate across an outer join —
    /// as a view, each nullable side was computed for the whole corpus and the
    /// query had not returned after eleven minutes.
    pub async fn component_zones(&self, workspace_id: &uuid::Uuid) -> Result<Vec<Zone>, String> {
        let rows: Vec<ZoneRow> = sqlx_core::query_as::query_as(
            "SELECT component, types::bigint, abstract_types::bigint, ca::bigint, ce::bigint,
                    abstractness, instability, distance, zone
               FROM sensei.component_zones($1)
              ORDER BY distance DESC NULLS LAST, component",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    component,
                    types,
                    abstract_types,
                    ca,
                    ce,
                    abstractness,
                    instability,
                    distance,
                    zone,
                )| Zone {
                    component,
                    types,
                    abstract_types,
                    ca,
                    ce,
                    abstractness,
                    instability,
                    distance,
                    zone,
                },
            )
            .collect())
    }

    /// How many edges of these kinds COULD NOT be placed, for the coverage line.
    ///
    /// `target_id IS NULL` is the definition: the resolver reached no
    /// conclusion, so the edge names a relationship the index cannot point at
    /// and the diagram must not draw. Counted straight off `edges` scoped by
    /// `folder_workspaces`.
    ///
    /// NOT from `graph_placement`, and that is a correction rather than a
    /// preference. Asking it for `outcome <> 'resolved'` matched EVERY row,
    /// because its outcomes are `placed` / `missed` / `no verdict` and none of
    /// them is `resolved` — so the screen reported the workspace's total edge
    /// count as its unplaced one (69,747 of 69,747 on sensei, where the truth
    /// is 38,578). It was also the whole cost: filtering that view by workspace
    /// cannot push past its window functions, which took 107 of the endpoint's
    /// 122 seconds against 2.9 for this.
    ///
    /// `drawn` is NOT computed here. It is how many edges the payload actually
    /// carries at the requested level, which only the caller knows — deriving a
    /// second number for it here would let the line disagree with the picture
    /// beside it.
    pub async fn structure_unplaced(
        &self,
        workspace_id: &uuid::Uuid,
        kinds: &[String],
    ) -> Result<i64, String> {
        let (unplaced,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*)::bigint FROM sensei.edges ed
               JOIN sensei.workspace_code_checkouts fp ON fp.folder_id = ed.folder_id
              WHERE fp.workspace_id = $1
                AND ed.kind::text = ANY($2)
                AND ed.target_id IS NULL",
        )
        .bind(workspace_id)
        .bind(kinds)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(unplaced)
    }
}

#[cfg(test)]
mod graph_version_path_tests {
    use super::{canonical_path, path_is_below};

    // These mirror sensei.canonical_path / sensei.path_is_below (SQL) exactly:
    // workspace_graph_version replicates linked_worktree_folders' exclusion
    // in Rust over the workspace's folder set (#132), so the helpers must not
    // drift from the functions the view uses.

    #[test]
    fn canonicalizes_drive_letter_paths() {
        assert_eq!(canonical_path(r"c:\Users\dev\repo"), "C:/Users/dev/repo");
        assert_eq!(canonical_path("C:/Users/dev/repo"), "C:/Users/dev/repo");
        assert_eq!(canonical_path(r"d:\x"), "D:/x");
    }

    #[test]
    fn canonicalizes_unc_paths_only() {
        assert_eq!(canonical_path(r"\\server\share\repo"), "//server/share/repo");
        assert_eq!(canonical_path("//server/share/repo"), "//server/share/repo");
    }

    #[test]
    fn leaves_posix_and_relative_paths_alone() {
        assert_eq!(canonical_path("/home/dev/repo"), "/home/dev/repo");
        assert_eq!(canonical_path("relative/repo"), "relative/repo");
        // A backslash mid-path without drive/UNC prefix is NOT rewritten.
        assert_eq!(canonical_path(r"foo\bar"), r"foo\bar");
    }

    #[test]
    fn path_is_below_excludes_equal_and_siblings() {
        assert!(path_is_below("/repo/lane-a/sub", "/repo/lane-a"));
        assert!(path_is_below("/repo/lane-a/sub/", "/repo/lane-a/"));
        assert!(!path_is_below("/repo/lane-a", "/repo/lane-a"), "equal is not below");
        assert!(!path_is_below("/repo/lane-ab", "/repo/lane-a"), "prefix sibling is not below");
        assert!(!path_is_below("/repo/lane-a", "/repo/lane-a/sub"), "ancestor is not below");
    }

    #[test]
    fn path_is_below_canonicalizes_both_sides() {
        assert!(path_is_below(r"c:\repo\lane\src", "C:/repo/lane"));
        assert!(path_is_below("C:/repo/lane/src", r"c:\repo\lane"));
    }
}
