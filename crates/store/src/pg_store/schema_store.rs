//! The schema store (#251): columns, indexes and column-level foreign keys of
//! the database objects the graph holds as nodes.
//!
//! The rules for what lands — which producer, which node, what replaces what —
//! live in `crate::tasks::code_index::persist::write_schema`; this file is the SQL.
//! Spec: `docs/spec/indexer/20-schema-entities.md`.

use super::*;
use sensei_model::model::code_graph::facts::{SchemaCheck, SchemaColumn, SchemaFact, SchemaIndex};

/// A foreign key whose referenced object has no `schema_entities` row in the
/// folder, so there is nothing for `schema_refs.to_node_id` to point at.
///
/// Returned rather than dropped: the line an ER diagram would draw is missing,
/// and a caller that cannot see that has lost a fact without knowing it. The
/// same reference is also recorded in `schema_pending_refs`, where the
/// post-scan resolver can place it once its target has been described.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnplacedRef {
    pub from: String,
    pub from_column: String,
    pub to: String,
}

/// What one resolver pass did with a folder's pending schema references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRefResolution {
    pub resolved: usize,
    pub remaining: Vec<UnplacedRef>,
}

/// One object's detail as the store holds it. Labels raw, as `indexer.rs`'s
/// reads are: decoding them is `persist`'s job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSchemaEntity {
    pub fqn: String,
    /// The node's name — the object's own, unqualified.
    pub name: String,
    pub kind: String,
    pub db_schema: String,
    pub source: String,
    pub naming: String,
    pub note: Option<String>,
    pub note_md: Option<String>,
    /// The module declaring it (dbd v3, #20); `None` outside a workspace design.
    pub module: Option<String>,
    pub columns: Vec<SchemaColumn>,
    pub indexes: Vec<SchemaIndex>,
    pub checks: Vec<SchemaCheck>,
    pub refs: Vec<StoredSchemaRef>,
    /// An enum's values, in declaration order; empty for every other kind.
    pub enum_values: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSchemaRef {
    pub from_column: String,
    pub to: String,
    pub to_column: String,
    pub on_delete: Option<String>,
}

/// One dependency the graph holds from a described object: a view reading a
/// table, a routine calling a routine. `to` is the target's fqn when the target
/// is an object the store describes; otherwise `None`, with the name it is known
/// by in `target_name` — a renderer dims it rather than drops it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredDep {
    pub from: String,
    pub to: Option<String>,
    pub target_name: Option<String>,
    /// The occurrence kind as the indexer spells it (`reads`, `writes`,
    /// `calls`, `type_use`).
    pub kind: String,
}

type IndexTuple = (uuid::Uuid, Option<String>, String, bool, Option<String>);

type ColumnTuple = (
    uuid::Uuid,
    String,
    String,
    bool,
    bool,
    bool,
    bool,
    bool,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

impl PgStore {
    /// Replace the detail of every object in `objects` — each paired with the
    /// node it describes — in ONE transaction.
    ///
    /// Replace, not merge: an object's columns, indexes and outgoing refs are
    /// deleted and rewritten, so a column dropped from the DDL disappears. Refs
    /// go last, after every object of the batch has its entity row, so a key
    /// between two objects of one batch never depends on their order.
    ///
    /// `retire` names objects to drop from the store in the same transaction —
    /// ones the source no longer describes. Their columns, indexes and refs go
    /// with them by cascade; the NODES stay, because the walk owns those.
    pub async fn replace_schema_detail(
        &self,
        folder_id: &uuid::Uuid,
        objects: &[(uuid::Uuid, &SchemaFact)],
        retire: &[uuid::Uuid],
    ) -> Result<Vec<UnplacedRef>, String> {
        let mut tx = self.pool.begin().await.map_err(|e| format!("schema store: begin: {e}"))?;
        sqlx_core::query::query("DELETE FROM sensei.schema_entities WHERE node_id = ANY($1)")
            .bind(retire)
            .execute(&mut *tx)
            .await
            .map_err(|e| format!("schema store: retire: {e}"))?;

        for (node, fact) in objects {
            let at = fact.fqn.as_str();
            sqlx_core::query::query(
                "INSERT INTO sensei.schema_entities
                        (node_id, kind, db_schema, source, naming, note, note_md, module, enum_values)
                 VALUES ($1, $2::sensei.schema_object_kind, $3, $4::sensei.schema_source,
                         $5::sensei.schema_naming, $6, $7, $8, $9)
                 ON CONFLICT (node_id) DO UPDATE
                    SET kind = EXCLUDED.kind, db_schema = EXCLUDED.db_schema,
                        source = EXCLUDED.source, naming = EXCLUDED.naming,
                        note = EXCLUDED.note, note_md = EXCLUDED.note_md,
                        module = EXCLUDED.module,
                        enum_values = EXCLUDED.enum_values,
                        modified_at = now()",
            )
            .bind(node)
            .bind(fact.kind.as_label())
            .bind(&fact.db_schema)
            .bind(fact.source.as_label())
            .bind(fact.naming.as_label())
            .bind(&fact.note)
            .bind(&fact.note_md)
            .bind(&fact.module)
            .bind(&fact.enum_values)
            .execute(&mut *tx)
            .await
            .map_err(|e| format!("schema store: entity {at}: {e}"))?;

            for table in [
                "schema_columns",
                "schema_indexes",
                "schema_checks",
                "schema_refs",
                "schema_pending_refs",
            ] {
                let key = if table == "schema_refs" || table == "schema_pending_refs" {
                    "from_node_id"
                } else {
                    "node_id"
                };
                sqlx_core::query::query(&format!("DELETE FROM sensei.{table} WHERE {key} = $1"))
                    .bind(node)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| format!("schema store: clear {table} of {at}: {e}"))?;
            }

            for (ordinal, c) in fact.columns.iter().enumerate() {
                let ordinal = i32::try_from(ordinal + 1).unwrap_or(i32::MAX);
                sqlx_core::query::query(
                    "INSERT INTO sensei.schema_columns
                            (node_id, ordinal, name, sql_type, primary_key, not_null,
                             unique_key, foreign_key, enum_typed, default_expr, identity,
                             generated, note)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
                )
                .bind(node)
                .bind(ordinal)
                .bind(&c.name)
                .bind(&c.sql_type)
                .bind(c.primary_key)
                .bind(c.not_null)
                .bind(c.unique_key)
                .bind(c.foreign_key)
                .bind(c.enum_typed)
                .bind(&c.default_expr)
                .bind(&c.identity)
                .bind(&c.generated)
                .bind(&c.note)
                .execute(&mut *tx)
                .await
                .map_err(|e| format!("schema store: column {at}.{}: {e}", c.name))?;
            }

            for index in &fact.indexes {
                sqlx_core::query::query(
                    "INSERT INTO sensei.schema_indexes
                            (node_id, name, definition, unique_index, predicate)
                     VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(node)
                .bind(&index.name)
                .bind(&index.definition)
                .bind(index.unique)
                .bind(&index.predicate)
                .execute(&mut *tx)
                .await
                .map_err(|e| format!("schema store: index on {at}: {e}"))?;
            }

            for check in &fact.checks {
                sqlx_core::query::query(
                    "INSERT INTO sensei.schema_checks (node_id, name, expression)
                     VALUES ($1, $2, $3)",
                )
                .bind(node)
                .bind(&check.name)
                .bind(&check.expression)
                .execute(&mut *tx)
                .await
                .map_err(|e| format!("schema store: check on {at}: {e}"))?;
            }
        }

        let mut unplaced = Vec::new();
        for (node, fact) in objects {
            for r in &fact.refs {
                // The target is placed HERE, against the store, and not looked up
                // beforehand: an object written earlier in this transaction is
                // visible to this statement and to nothing outside it.
                let placed: Option<(i64,)> = sqlx_core::query_as::query_as(
                    "INSERT INTO sensei.schema_refs
                            (from_node_id, from_column, to_node_id, to_column, on_delete)
                     SELECT $1, $2, se.node_id, $4, $5::sensei.fk_action
                       FROM sensei.nodes n
                       JOIN sensei.schema_entities se ON se.node_id = n.id
                      WHERE n.folder_id = $6 AND n.fqn = $3
                     RETURNING id",
                )
                .bind(node)
                .bind(&r.from_column)
                .bind(r.to.as_str())
                .bind(&r.to_column)
                .bind(r.on_delete.map(|a| a.as_label()))
                .bind(folder_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| {
                    format!("schema store: ref {}.{}: {e}", fact.fqn.as_str(), r.from_column)
                })?;
                if placed.is_none() {
                    // Record the miss durably in the same transaction. Write
                    // order alone may be why the target is absent; dropping
                    // the only copy of the intended target would make that
                    // order permanent.
                    sqlx_core::query::query(
                        "INSERT INTO sensei.schema_pending_refs
                                (folder_id, from_node_id, from_column, to_fqn, to_column, on_delete)
                         VALUES ($1, $2, $3, $4, $5, $6::sensei.fk_action)",
                    )
                    .bind(folder_id)
                    .bind(node)
                    .bind(&r.from_column)
                    .bind(r.to.as_str())
                    .bind(&r.to_column)
                    .bind(r.on_delete.map(|a| a.as_label()))
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| {
                        format!(
                            "schema store: pending ref {}.{}: {e}",
                            fact.fqn.as_str(),
                            r.from_column
                        )
                    })?;
                    unplaced.push(UnplacedRef {
                        from: fact.fqn.as_str().to_string(),
                        from_column: r.from_column.clone(),
                        to: r.to.as_str().to_string(),
                    });
                }
            }
        }

        tx.commit().await.map_err(|e| format!("schema store: commit: {e}"))?;
        Ok(unplaced)
    }

    /// Settle this folder's pending references against the schema objects now
    /// in the store.
    ///
    /// A pending row is placed only when its exact target FQN belongs to a
    /// `schema_entities` row in the same folder. Remaining rows stay pending;
    /// this method does not infer a different target from a similar name.
    pub async fn resolve_pending_refs(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<PendingRefResolution, String> {
        let mut tx = self.pool.begin().await.map_err(|e| format!("schema store: begin: {e}"))?;

        type Candidate = (i64, uuid::Uuid, String, uuid::Uuid, String, Option<String>);
        let candidates: Vec<Candidate> = sqlx_core::query_as::query_as(
            "SELECT p.id, p.from_node_id, p.from_column, target.id, p.to_column, p.on_delete::text
               FROM sensei.schema_pending_refs p
               JOIN sensei.nodes target
                 ON target.folder_id = p.folder_id
                AND target.fqn = p.to_fqn
               JOIN sensei.schema_entities entity
                 ON entity.node_id = target.id
              WHERE p.folder_id = $1
                AND NOT EXISTS (
                    SELECT 1 FROM sensei.schema_refs placed
                     WHERE placed.from_node_id = p.from_node_id
                       AND placed.from_column = p.from_column
                       AND placed.to_node_id = target.id
                       AND placed.to_column = p.to_column
                       AND placed.on_delete IS NOT DISTINCT FROM p.on_delete
                )
              ORDER BY p.id",
        )
        .bind(folder_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| format!("schema store: pending candidates: {e}"))?;

        let mut seen = std::collections::HashSet::new();
        let mut resolved = 0usize;
        for (_, from_node_id, from_column, to_node_id, to_column, on_delete) in &candidates {
            if !seen.insert((
                *from_node_id,
                from_column.clone(),
                *to_node_id,
                to_column.clone(),
                on_delete.clone(),
            )) {
                continue;
            }
            sqlx_core::query::query(
                "INSERT INTO sensei.schema_refs
                        (from_node_id, from_column, to_node_id, to_column, on_delete)
                 VALUES ($1, $2, $3, $4, $5::sensei.fk_action)",
            )
            .bind(from_node_id)
            .bind(from_column)
            .bind(to_node_id)
            .bind(to_column)
            .bind(on_delete)
            .execute(&mut *tx)
            .await
            .map_err(|e| format!("schema store: resolve pending ref: {e}"))?;
            resolved += 1;
        }

        if !candidates.is_empty() {
            // Delete by the placed relationship rather than by candidate IDs:
            // exact duplicate pending rows settle together, and a pending row
            // whose relationship was placed by a rewrite does not linger.
            sqlx_core::query::query(
                "DELETE FROM sensei.schema_pending_refs p
                  WHERE p.folder_id = $1
                    AND EXISTS (
                        SELECT 1
                          FROM sensei.nodes target
                          JOIN sensei.schema_refs placed
                            ON placed.to_node_id = target.id
                         WHERE target.folder_id = p.folder_id
                           AND target.fqn = p.to_fqn
                           AND placed.from_node_id = p.from_node_id
                           AND placed.from_column = p.from_column
                           AND placed.to_column = p.to_column
                           AND placed.on_delete IS NOT DISTINCT FROM p.on_delete
                    )",
            )
            .bind(folder_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| format!("schema store: clear resolved pending refs: {e}"))?;
        }

        type Remaining = (String, String, String);
        let remaining: Vec<Remaining> = sqlx_core::query_as::query_as(
            "SELECT from_node.fqn, p.from_column, p.to_fqn
               FROM sensei.schema_pending_refs p
               JOIN sensei.nodes from_node ON from_node.id = p.from_node_id
              WHERE p.folder_id = $1
              ORDER BY p.id",
        )
        .bind(folder_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| format!("schema store: remaining pending refs: {e}"))?;

        tx.commit().await.map_err(|e| format!("schema store: commit: {e}"))?;
        Ok(PendingRefResolution {
            resolved,
            remaining: remaining
                .into_iter()
                .map(|(from, from_column, to)| UnplacedRef { from, from_column, to })
                .collect(),
        })
    }

    /// Every object the store describes in `folder_id`. See [`Self::schema_detail_in`].
    pub async fn schema_detail(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<Vec<StoredSchemaEntity>, String> {
        self.schema_detail_in(std::slice::from_ref(folder_id)).await
    }

    /// The folders whose schema a workspace's diagram shows: the ones placed in
    /// it (`sensei.folder_workspaces`), in a stable order.
    pub async fn schema_folders_of_workspace(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<uuid::Uuid>, String> {
        let rows: Vec<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT DISTINCT folder_id FROM sensei.folder_workspaces
              WHERE workspace_id = $1 ORDER BY folder_id",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("schema store: folders of workspace {workspace_id}: {e}"))?;
        Ok(rows.into_iter().map(|(f,)| f).collect())
    }

    /// The objects one SOURCE has described in `folder_id` — the candidates a
    /// new batch from that source may retire.
    pub async fn schema_objects_of_source(
        &self,
        folder_id: &uuid::Uuid,
        source: &str,
    ) -> Result<Vec<(uuid::Uuid, String)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT se.node_id, n.fqn
               FROM sensei.schema_entities se
               JOIN sensei.nodes n ON n.id = se.node_id
              WHERE n.folder_id = $1 AND se.source = $2::sensei.schema_source",
        )
        .bind(folder_id)
        .bind(source)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("schema store: objects of {source}: {e}"))
    }

    /// When the detail of `folders` was last written — `None` when nothing in
    /// them is described.
    ///
    /// The diagram cache needs it beside the graph's version: the import writes
    /// AFTER the file tasks and touches no `files` row, so a payload cached
    /// between the two would otherwise outlive the import.
    pub async fn schema_version_of(
        &self,
        folders: &[uuid::Uuid],
    ) -> Result<Option<chrono::DateTime<chrono::Utc>>, String> {
        let (v,): (Option<chrono::DateTime<chrono::Utc>>,) = sqlx_core::query_as::query_as(
            "SELECT max(se.modified_at)
               FROM sensei.schema_entities se
               JOIN sensei.nodes n ON n.id = se.node_id
              WHERE n.folder_id = ANY($1)",
        )
        .bind(folders)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| format!("schema store: version: {e}"))?;
        Ok(v)
    }

    /// The dependencies the GRAPH holds from objects the store describes in
    /// `folders` — one per (from, to, kind), whatever number of sites.
    ///
    /// A target the store does not describe — a sequence, a type, an object in
    /// an unscanned schema — cannot be drawn as a node, so it comes back with
    /// `to: None` and the name it is known by: schema-qualified when the graph
    /// placed it on a SQL node, the written name when it placed nothing.
    pub async fn schema_deps_in(&self, folders: &[uuid::Uuid]) -> Result<Vec<StoredDep>, String> {
        let rows: Vec<(String, Option<String>, Option<String>, String)> =
            sqlx_core::query_as::query_as(
                "SELECT DISTINCT src.fqn
                      , CASE WHEN ts.node_id IS NOT NULL THEN tn.fqn END
                      , CASE WHEN ts.node_id IS NOT NULL THEN NULL
                             WHEN tn.id IS NULL THEN e.target_name
                             WHEN tn.language = 'sql'
                               THEN split_part(tn.fqn, '·', 3) || '.' || tn.name
                             ELSE tn.name END
                      , o->>'kind'
                   FROM sensei.edges e
                   JOIN sensei.schema_entities fs ON fs.node_id = e.source_id
                   JOIN sensei.nodes src ON src.id = e.source_id
                   LEFT JOIN sensei.nodes tn ON tn.id = e.target_id
                   LEFT JOIN sensei.schema_entities ts ON ts.node_id = e.target_id
                  CROSS JOIN LATERAL jsonb_each(e.props->'occurrences') f(file, sites)
                  CROSS JOIN LATERAL jsonb_array_elements(f.sites) o
                  WHERE src.folder_id = ANY($1)
                    AND o->>'kind' IN ('reads', 'writes', 'calls', 'type_use')
                  ORDER BY 1, 2, 3, 4",
            )
            .bind(folders)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| format!("schema store: read deps: {e}"))?;
        Ok(rows
            .into_iter()
            .map(|(from, to, target_name, kind)| StoredDep { from, to, target_name, kind })
            .collect())
    }

    /// Every object the store describes in `folders`, with its columns in
    /// declaration order and its indexes and refs in write order.
    pub async fn schema_detail_in(
        &self,
        folders: &[uuid::Uuid],
    ) -> Result<Vec<StoredSchemaEntity>, String> {
        type EntityTuple = (
            uuid::Uuid,
            String,
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Vec<String>,
            Option<String>,
        );
        let entities: Vec<EntityTuple> = sqlx_core::query_as::query_as(
            "SELECT se.node_id, n.fqn, n.name, se.kind::text, se.db_schema, se.source::text,
                    se.naming::text, se.note, se.note_md, se.enum_values, se.module
               FROM sensei.schema_entities se
               JOIN sensei.nodes n ON n.id = se.node_id
              WHERE n.folder_id = ANY($1)
              ORDER BY n.fqn",
        )
        .bind(folders)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("schema store: read entities: {e}"))?;

        let columns: Vec<ColumnTuple> = sqlx_core::query_as::query_as(
            "SELECT c.node_id, c.name, c.sql_type, c.primary_key, c.not_null, c.unique_key,
                    c.foreign_key, c.enum_typed, c.default_expr, c.note, c.identity, c.generated
               FROM sensei.schema_columns c
               JOIN sensei.nodes n ON n.id = c.node_id
              WHERE n.folder_id = ANY($1)
              ORDER BY c.node_id, c.ordinal",
        )
        .bind(folders)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("schema store: read columns: {e}"))?;

        let indexes: Vec<IndexTuple> = sqlx_core::query_as::query_as(
            "SELECT i.node_id, i.name, i.definition, i.unique_index, i.predicate
                   FROM sensei.schema_indexes i
                   JOIN sensei.nodes n ON n.id = i.node_id
                  WHERE n.folder_id = ANY($1)
                  ORDER BY i.id",
        )
        .bind(folders)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("schema store: read indexes: {e}"))?;

        let checks: Vec<(uuid::Uuid, Option<String>, String)> = sqlx_core::query_as::query_as(
            "SELECT k.node_id, k.name, k.expression
                   FROM sensei.schema_checks k
                   JOIN sensei.nodes n ON n.id = k.node_id
                  WHERE n.folder_id = ANY($1)
                  ORDER BY k.id",
        )
        .bind(folders)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("schema store: read checks: {e}"))?;

        let refs: Vec<(uuid::Uuid, String, String, String, Option<String>)> =
            sqlx_core::query_as::query_as(
                "SELECT r.from_node_id, r.from_column, t.fqn, r.to_column, r.on_delete::text
                   FROM sensei.schema_refs r
                   JOIN sensei.nodes n ON n.id = r.from_node_id
                   JOIN sensei.nodes t ON t.id = r.to_node_id
                  WHERE n.folder_id = ANY($1)
                  ORDER BY r.id",
            )
            .bind(folders)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| format!("schema store: read refs: {e}"))?;

        Ok(entities
            .into_iter()
            .map(
                |(
                    node,
                    fqn,
                    name,
                    kind,
                    db_schema,
                    source,
                    naming,
                    note,
                    note_md,
                    enum_values,
                    module,
                )| {
                    StoredSchemaEntity {
                        fqn,
                        name,
                        kind,
                        db_schema,
                        source,
                        naming,
                        note,
                        note_md,
                        module,
                        enum_values,
                        columns: columns
                            .iter()
                            .filter(|c| c.0 == node)
                            .map(|c| SchemaColumn {
                                name: c.1.clone(),
                                sql_type: c.2.clone(),
                                primary_key: c.3,
                                not_null: c.4,
                                unique_key: c.5,
                                foreign_key: c.6,
                                enum_typed: c.7,
                                default_expr: c.8.clone(),
                                identity: c.10.clone(),
                                generated: c.11.clone(),
                                note: c.9.clone(),
                            })
                            .collect(),
                        indexes: indexes
                            .iter()
                            .filter(|i| i.0 == node)
                            .map(|i| SchemaIndex {
                                name: i.1.clone(),
                                definition: i.2.clone(),
                                unique: i.3,
                                predicate: i.4.clone(),
                            })
                            .collect(),
                        checks: checks
                            .iter()
                            .filter(|k| k.0 == node)
                            .map(|k| SchemaCheck { name: k.1.clone(), expression: k.2.clone() })
                            .collect(),
                        refs: refs
                            .iter()
                            .filter(|r| r.0 == node)
                            .map(|r| StoredSchemaRef {
                                from_column: r.1.clone(),
                                to: r.2.clone(),
                                to_column: r.3.clone(),
                                on_delete: r.4.clone(),
                            })
                            .collect(),
                    }
                },
            )
            .collect())
    }
}
