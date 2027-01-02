use super::*;

/// The `mtime` a BARRIER-seeded `files` row carries.
///
/// Zero, and deliberately not a real timestamp. Stage 3's barrier (R14) writes
/// a row to say "this file exists and is queued", not to claim it has been
/// read — and the two must be distinguishable, because the parse handler
/// advances a file's fingerprint as its record of "this file was processed".
///
/// **LOAD-BEARING, not tidy.** `process_git_folder`'s `prior_state` carries
/// only `(mtime, hash)` and `plan_reindex` never reads `parsed_at`, so a
/// barrier row bearing the file's TRUE mtime would be classified UNCHANGED on
/// the very next pass and the file would never be indexed at all. Zero cannot
/// be a real mtime, so the file stays a candidate until a parse advances it.
///
/// Lived in the `#[cfg(test)]` `graph_seed` module while the barrier existed
/// only in fixtures; it is production's now, and `graph_seed` re-exports THIS
/// one so there is a single definition.
pub const BARRIER_MTIME: i64 = 0;

/// The `content_hash` a BARRIER-seeded row carries: empty, because nothing has
/// been read. The column is `not null`, and an empty string can never equal a
/// real sha256 — so the content gate keeps the file a candidate rather than
/// matching a fabricated fingerprint (R4).
pub const BARRIER_HASH: &str = "";

/// Provenance of a `sensei.repositories_in_workspaces` row (#14): whether the
/// code scan derived the membership (README `workspace:` frontmatter or the
/// folder name) or a user assigned it. The distinction is load-bearing — a
/// rescan whose derived workspace changed removes the repo's previous
/// scan-derived rows but never a manual one, and a scan link never
/// downgrades a manual row it happens to re-derive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceMembershipSource {
    Scan,
    Manual,
}

impl WorkspaceMembershipSource {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Scan => "scan",
            Self::Manual => "manual",
        }
    }
}

/// A resolved repo anchor for an absolute path (spec 2026-08-18): the durable repo a
/// session/transcript attaches to — the nearest repo-kind ancestor (git/subtree/
/// standalone-workspace-root), alias-aware, deepest+live wins.
#[derive(Debug, Clone)]
pub struct RepoAnchor {
    pub repo_folder_id: uuid::Uuid,
    pub workspace_id: Option<uuid::Uuid>,
    pub repo_abs_path: String,
    /// "live" (a current abs_path) or "alias" (a former path, after a move/rename).
    pub matched_via: String,
}

/// Resolve ONE stored exclusion entry against its root.
///
/// Stored entries are RELATIVE to the root (`"Code"`, `"archive/old"`) — see
/// `root_exclusion_prefixes_resolves_relative_entries_against_root`. This is the
/// single place that turns one into the absolute prefix the watcher compares and
/// the pruner deletes under.
///
/// It exists because there were briefly two copies: `root_exclusion_prefixes`
/// (feeding the live watcher) and a closure in `update_watch_root` (feeding the
/// prune). Two copies of a path formula is how a stored exclusion comes to gate
/// the watcher while pruning nothing.
pub fn resolve_exclusion(root_path: &str, entry: &str) -> String {
    let root = root_path.trim_end_matches('/');
    format!("{root}/{}", entry.trim_start_matches('/').trim_end_matches('/'))
}

/// Rebase one inner-root exclusion entry onto the absorbing parent root.
///
/// Both sides resolve through [`resolve_exclusion`], so the absolute subtree
/// covered is IDENTICAL before and after — only the spelling changes, from
/// inner-relative to parent-relative. Scanner and watcher resolve the same
/// way, so neither can tell the move happened. `None` for a blank entry,
/// which covers nothing anywhere.
pub fn rebase_exclusion(parent_path: &str, inner_path: &str, entry: &str) -> Option<String> {
    if entry.trim().is_empty() {
        return None;
    }
    let absolute = resolve_exclusion(inner_path, entry);
    let rebased = absolute.strip_prefix(&format!("{}/", parent_path.trim_end_matches('/')))?;
    if rebased.is_empty() { None } else { Some(rebased.to_string()) }
}

/// A watch root absorbed by a newly added parent: the row is gone, its
/// folders and exclusions moved to the parent. Returned so the caller can
/// say what happened — and unregister the path from the live watcher.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AbsorbedWatchRoot {
    pub id: uuid::Uuid,
    pub path: String,
    pub status: String,
}

#[allow(dead_code, clippy::type_complexity)]
impl PgStore {
    /// The absolute-path exclusion prefixes for a watch root — each `excluded`
    /// entry resolved against `root_path` (`root/entry`). Consumed by the scan
    /// (to skip classification) and the watcher (to ignore events).
    pub async fn root_exclusion_prefixes(&self, root_path: &str) -> Result<Vec<String>, String> {
        // Fail closed: a DB error must NOT read as "no exclusions" — that would
        // let the scanner/watcher/grep process folders the user explicitly
        // excluded (indexing/leaking excluded content). Propagate instead.
        let row: Option<(serde_json::Value,)> = sqlx_core::query_as::query_as(
            "SELECT excluded FROM sensei.folders_to_watch WHERE path = $1",
        )
        .bind(root_path)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let root = root_path.trim_end_matches('/');
        Ok(row
            .and_then(|(v,)| v.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|e| e.as_str().map(str::to_string))
            .filter(|e| !e.is_empty())
            .map(|e| resolve_exclusion(root, &e))
            .collect())
    }

    /// Watch root's path + its raw (relative) `excluded` list, by id — for the
    /// update handler to diff old-vs-new and prune added / re-scan removed.
    pub async fn get_watch_root(
        &self,
        id: &uuid::Uuid,
    ) -> Result<Option<(String, Vec<String>)>, String> {
        let row: Option<(String, serde_json::Value)> = sqlx_core::query_as::query_as(
            "SELECT path, excluded FROM sensei.folders_to_watch WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|(path, ex)| {
            let list = ex
                .as_array()
                .map(|a| a.iter().filter_map(|e| e.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            (path, list)
        }))
    }

    /// Delete every folder at or under `prefix` (cascade nodes/edges/files).
    /// Used when an exclusion is added; the emptied workspaces are then removed by
    /// [`Self::prune_empty_workspaces`]. `starts_with` is exact-prefix (no LIKE
    /// wildcard hazard). Returns folders deleted.
    pub async fn prune_under_prefix(&self, prefix: &str) -> Result<u64, String> {
        let p = prefix.trim_end_matches('/');
        let res = sqlx_core::query::query(
            "DELETE FROM sensei.folders f
              WHERE sensei.path_is_within(f.abs_path, $1)",
        )
        .bind(p)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// Register a git repo as a folder. Equivalent to old upsert_repo_basic.
    pub async fn upsert_repo(
        &self,
        root_id: &uuid::Uuid,
        name: &str,
        abs_path: &str,
    ) -> Result<uuid::Uuid, String> {
        self.upsert_folder(&crate::pg_store::FolderRow {
            root_id,
            kind: "git",
            name,
            path: name,
            abs_path,
            parent_id: None,
            workspace_root_id: None,
        })
        .await
    }

    /// What a core is built from: the checkout at `abs_path`, its watch root,
    /// repository and store. `None` when no folder row exists at that path.
    pub async fn checkout_store(
        &self,
        abs_path: &str,
    ) -> Result<Option<(uuid::Uuid, uuid::Uuid, Option<uuid::Uuid>, Option<String>)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT id, root_id, repository_id, git_common_dir FROM sensei.folders WHERE abs_path = $1",
        )
        .bind(abs_path)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("checkout_store: {e}"))
    }

    /// The commit the core at `abs_path` holds, if a core is recorded there.
    pub async fn core_commit_at(&self, abs_path: &str) -> Result<Option<String>, String> {
        let row: Option<(Option<String>,)> = sqlx_core::query_as::query_as(
            "SELECT props->>'core_commit' FROM sensei.folders
              WHERE abs_path = $1 AND kind = 'core'::sensei.folder_kind",
        )
        .bind(abs_path)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("core_commit_at: {e}"))?;
        Ok(row.and_then(|(c,)| c))
    }

    /// Record a core (overlay design D3): the `core` folder sensei extracted an
    /// active branch's commit into, with its repository, store, branch, commit
    /// (`props.core_commit`) and the layer below it (`core_folder_id`: the
    /// `main` core under `develop`'s). Keyed on its path; a re-run that changes
    /// nothing writes nothing.
    pub async fn upsert_core_folder(&self, core: &CoreFolder<'_>) -> Result<uuid::Uuid, String> {
        let &CoreFolder { root_id, repository_id, git_common_dir, branch, abs_path, commit, below } =
            core;
        let name = format!("core:{branch}");
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "WITH written AS (
                 INSERT INTO sensei.folders(root_id, kind, name, path, abs_path, repository_id,
                                            git_common_dir, branch, core_folder_id, props)
                 VALUES ($1, 'core'::sensei.folder_kind, $2, $2, $3, $4, $5, $6, $7,
                         jsonb_build_object('core_commit', $8::text))
                 ON CONFLICT (abs_path) DO UPDATE SET
                     repository_id  = EXCLUDED.repository_id,
                     git_common_dir = EXCLUDED.git_common_dir,
                     branch         = EXCLUDED.branch,
                     core_folder_id = EXCLUDED.core_folder_id,
                     props          = folders.props || jsonb_build_object('core_commit', $8::text),
                     modified_at    = now()
                  WHERE (folders.repository_id, folders.git_common_dir, folders.branch,
                         folders.core_folder_id, folders.props->>'core_commit')
                        IS DISTINCT FROM ($4, $5, $6, $7, $8::text)
                 RETURNING id
             )
             SELECT id FROM written
             UNION ALL
             SELECT id FROM sensei.folders WHERE abs_path = $3 AND NOT EXISTS (SELECT 1 FROM written)",
        )
        .bind(root_id)
        .bind(&name)
        .bind(abs_path)
        .bind(repository_id)
        .bind(git_common_dir)
        .bind(branch)
        .bind(below)
        .bind(commit)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| format!("upsert_core_folder: {e}"))?;
        Ok(row.0)
    }

    /// Register a workspace root with an explicit folder kind — `git` for real
    /// repos, `standalone` for quasi-repos (non-git workspace roots).
    ///
    /// Unlike [`upsert_folder`]'s sticky-kind upsert, a root's git↔standalone
    /// classification is **authoritative on every scan**: a repo that lost its
    /// `.git` (now a quasi-repo) is relabelled `standalone`, and one that gained
    /// a `.git` flips back to `git`. `subtree`/`folder` kinds are never clobbered
    /// here — those are owned by subtree detection and tree materialisation.
    pub async fn upsert_repo_kind(
        &self,
        root_id: &uuid::Uuid,
        kind: &str,
        name: &str,
        abs_path: &str,
    ) -> Result<uuid::Uuid, String> {
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.folders(root_id, kind, name, path, abs_path)
             VALUES($1, $2::sensei.folder_kind, $3, $3, $4)
             ON CONFLICT(abs_path) DO UPDATE SET
                kind = CASE WHEN folders.kind IN ('git'::sensei.folder_kind, 'standalone'::sensei.folder_kind)
                            THEN EXCLUDED.kind ELSE folders.kind END,
                name = EXCLUDED.name,
                modified_at = now()
             RETURNING id"
        )
            .bind(root_id).bind(kind).bind(name).bind(abs_path)
            .fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Upsert a structural subfolder with an explicit `kind` — `folder` (the
    /// navigable filesystem-tree row) or `module` (a manifest-bearing build
    /// unit, D5a). Status is terminal (`indexed`) — these rows model the tree,
    /// not scan progress. On conflict the kind is relabelled ONLY between the
    /// two structural kinds (`folder`↔`module`); a path that is actually a
    /// (nested) workspace ROOT (`git`/`standalone`/`subtree`) is never
    /// reclassified.
    pub async fn upsert_subfolder(&self, sub: &SubfolderRow<'_>) -> Result<uuid::Uuid, String> {
        let &SubfolderRow { root_id, kind, name, path, abs_path, parent_id } = sub;
        // THE REPOSITORY IS INHERITED FROM THE REPO ANCHOR, never taken on trust.
        //
        // `pipeline.rs` already states the intent — "a module belongs to its
        // repo's workspace … the modules inheriting rather than each minting its
        // own" — but took the value from the caller, so the intent could be
        // violated. It was: the client-q `documentation` checkout ended with its
        // root in workspace `client-q` and its 362 subfolders in `documentation`.
        //
        // The caller's value is the FALLBACK, used only when no anchor exists to
        // inherit from (the repo root's own upsert, which is where the workspace is
        // legitimately decided). Anything beneath an anchor takes the anchor's.
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "WITH inherited AS (
               SELECT anchor.repository_id
                 FROM sensei.repo_anchor_for($5) ra
                 JOIN sensei.folders anchor ON anchor.id = ra.repo_folder_id
                WHERE anchor.abs_path <> $5
                LIMIT 1
             )
             INSERT INTO sensei.folders(root_id, kind, status, name, path, abs_path, parent_id, repository_id)
             VALUES($1, $2::sensei.folder_kind, 'indexed'::sensei.folder_status, $3, $4, $5, $6,
                    (SELECT repository_id FROM inherited))
             ON CONFLICT(abs_path) DO UPDATE SET
                kind = CASE WHEN folders.kind IN ('folder'::sensei.folder_kind, 'module'::sensei.folder_kind)
                            THEN EXCLUDED.kind ELSE folders.kind END,
                name = EXCLUDED.name,
                parent_id = COALESCE(EXCLUDED.parent_id, folders.parent_id),
                -- COALESCE, so an ANCHOR's own repository_id is never cleared:
                -- its `inherited` CTE is empty by construction (it excludes the
                -- folder itself), and overwriting with NULL would unlink the one
                -- row that actually owns the link.
                repository_id = COALESCE((SELECT repository_id FROM inherited),
                                         folders.repository_id),
                modified_at = now()
             RETURNING id"
        )
            .bind(root_id).bind(kind).bind(name).bind(path).bind(abs_path).bind(parent_id)
            .fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Get a repo (folder with kind='git'/'subtree') by abs_path.
    pub async fn get_repo_by_path(
        &self,
        abs_path: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let row: Option<(uuid::Uuid, uuid::Uuid, String, String, String, Option<uuid::Uuid>, serde_json::Value, Vec<String>, chrono::DateTime<chrono::Utc>)> =
            sqlx_core::query_as::query_as(
                "SELECT id, root_id, kind::text, name, abs_path, sensei.sole_workspace_of(id), props, tags, modified_at FROM sensei.folders WHERE abs_path = $1"
            ).bind(abs_path).fetch_optional(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.map(|(id, root_id, kind, name, abs, pid, props, tags, modified)| {
            serde_json::json!({
                "id": id, "root_id": root_id, "kind": kind, "name": name, "abs_path": abs,
                "workspace_id": pid, "props": props, "tags": tags,
                "modified_at": modified.to_rfc3339(),
            })
        }))
    }

    /// Get a repo by name (for backward compat with repo_id lookups).
    pub async fn get_repo_by_name(&self, name: &str) -> Result<Option<serde_json::Value>, String> {
        let row: Option<(uuid::Uuid, String, String, Option<uuid::Uuid>, serde_json::Value, chrono::DateTime<chrono::Utc>)> =
            sqlx_core::query_as::query_as(
                "SELECT id, name, abs_path, sensei.sole_workspace_of(id), props, modified_at FROM sensei.folders WHERE name = $1 AND kind IN ('git'::sensei.folder_kind, 'subtree'::sensei.folder_kind, 'standalone'::sensei.folder_kind) LIMIT 1"
            ).bind(name).fetch_optional(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.map(|(id, name, abs, pid, props, modified)| {
            serde_json::json!({ "id": id, "name": name, "abs_path": abs, "workspace_id": pid, "props": props, "modified_at": modified.to_rfc3339() })
        }))
    }

    /// Record the git common dir a checkout reads from (`scan_logic::Gitlink`).
    /// Guarded so a re-scan of the same checkout changes 0 rows.
    pub async fn set_folder_git_common_dir(
        &self,
        folder_id: &uuid::Uuid,
        common_dir: &str,
    ) -> Result<u64, String> {
        let res = sqlx_core::query::query(
            "UPDATE sensei.folders SET git_common_dir = $2, modified_at = now()
              WHERE id = $1 AND git_common_dir IS DISTINCT FROM $2",
        )
        .bind(folder_id)
        .bind(common_dir)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("set_folder_git_common_dir: {e}"))?;
        Ok(res.rows_affected())
    }

    /// Record the checked-out branch in the TYPED column.
    ///
    /// `folders.branch` was declared and never written — NULL in all 7,772 rows —
    /// while `process_git_folder` put the value in `props->>'branch'`. Two stores
    /// for one fact, and the dead one was the typed, indexable, queryable one.
    ///
    /// It is a genuine partition key rather than a label, because the design is one
    /// folder per checkout ("develop vs main = two folders, one repository") and
    /// that is already live: fitness, strategos and website each have two folder
    /// rows on two branches, so their graphs are already separate. Filtering
    /// `sensei.graph_nodes` by branch therefore separates real graphs — no
    /// branch-in-node-identity needed, which would have cost ~2.1 GB per extra
    /// branch (nodes is 2,150 MB, dominated by embeddings).
    ///
    /// Guarded so a re-index to the same branch changes 0 rows.
    pub async fn set_folder_branch(
        &self,
        folder_id: &uuid::Uuid,
        branch: &str,
    ) -> Result<u64, String> {
        let res = sqlx_core::query::query(
            "UPDATE sensei.folders SET branch = $2, modified_at = now()
              WHERE id = $1 AND branch IS DISTINCT FROM $2",
        )
        .bind(folder_id)
        .bind(branch)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("set_folder_branch: {e}"))?;
        Ok(res.rows_affected())
    }

    /// Set folder props (metadata like stack, libs, indexed_at, etc.).
    pub async fn set_folder_props(
        &self,
        folder_id: &uuid::Uuid,
        props: &serde_json::Value,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE sensei.folders SET props = props || $2, modified_at = now() WHERE id = $1",
        )
        .bind(folder_id)
        .bind(props)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Assign a folder to a workspace with role/label.
    pub async fn set_folder_workspace(
        &self,
        folder_id: &uuid::Uuid,
        workspace_id: &uuid::Uuid,
        role: &str,
        label: Option<&str>,
    ) -> Result<(), String> {
        let props = serde_json::json!({"role": role, "label": label});
        // The folder row carries the ROLE and LABEL; it no longer carries the
        // workspace. `folders.workspace_id` is gone (#211) — membership lives once,
        // in the junction, which is the next statement.
        sqlx_core::query::query(
            "UPDATE sensei.folders SET props = props || $2, modified_at = now() WHERE id = $1",
        )
        .bind(folder_id)
        .bind(props)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        self.link_workspace_repository_for_folder(folder_id, workspace_id).await
    }

    /// Record that `repository_id` belongs to `workspace_id`, with provenance.
    ///
    /// The upsert rule is the whole design (#14):
    /// - a **scan** link inserts a `scan` row and changes nothing on
    ///   conflict — a manual row is never downgraded by a rescan that
    ///   happens to re-derive the same workspace;
    /// - a **manual** link inserts a `manual` row and, on conflict with a
    ///   `scan` row, *upgrades* it to `manual` — a hand assignment protects
    ///   the membership from later scan flips.
    ///
    /// Idempotent either way, so a rescan with no change costs one INSERT.
    pub async fn link_workspace_repository_with_source(
        &self,
        workspace_id: &uuid::Uuid,
        repository_id: &uuid::Uuid,
        source: WorkspaceMembershipSource,
    ) -> Result<(), String> {
        let sql = match source {
            WorkspaceMembershipSource::Scan => {
                "INSERT INTO sensei.repositories_in_workspaces (workspace_id, repository_id, source) \
                 VALUES ($1, $2, $3) ON CONFLICT DO NOTHING"
            }
            WorkspaceMembershipSource::Manual => {
                "INSERT INTO sensei.repositories_in_workspaces (workspace_id, repository_id, source) \
                 VALUES ($1, $2, $3) \
                 ON CONFLICT (workspace_id, repository_id) \
                 DO UPDATE SET source = EXCLUDED.source"
            }
        };
        sqlx_core::query::query(sql)
            .bind(workspace_id)
            .bind(repository_id)
            .bind(source.as_str())
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Record that `repository_id` belongs to `workspace_id` — the manual
    /// form of [`Self::link_workspace_repository_with_source`]. Kept as the
    /// entry point for user-path and fixture callers; the scan paths use
    /// [`Self::reconcile_scan_membership_for_repository`] instead.
    pub async fn link_workspace_repository(
        &self,
        workspace_id: &uuid::Uuid,
        repository_id: &uuid::Uuid,
    ) -> Result<(), String> {
        self.link_workspace_repository_with_source(
            workspace_id,
            repository_id,
            WorkspaceMembershipSource::Manual,
        )
        .await
    }

    /// Record that the repository owning `folder_id` belongs to `workspace_id`.
    ///
    /// Reads `folders.repository_id` directly. It used to walk ancestors through
    /// `repo_anchor_for` because the column was set ONLY on the repo-root folder
    /// (I16) — that is no longer true: every folder carries its repository,
    /// inherited from its anchor at write time, which is what made
    /// `folder_workspaces` indexable. The walk is now redundant work for the same
    /// answer.
    ///
    /// A folder under no tracked repository records NOTHING rather than guessing
    /// an anchor — the miss stays a miss.
    pub async fn link_workspace_repository_for_folder(
        &self,
        folder_id: &uuid::Uuid,
        workspace_id: &uuid::Uuid,
    ) -> Result<(), String> {
        // The manual form (see link_workspace_repository_with_source): a
        // user assignment upgrades a scan-derived row to manual so a later
        // scan flip cannot take it away (#14).
        let res = sqlx_core::query::query(
            "INSERT INTO sensei.repositories_in_workspaces (workspace_id, repository_id, source) \
             SELECT $2, f.repository_id, 'manual' FROM sensei.folders f \
              WHERE f.id = $1 AND f.repository_id IS NOT NULL \
             ON CONFLICT (workspace_id, repository_id) \
             DO UPDATE SET source = 'manual'",
        )
        .bind(folder_id)
        .bind(workspace_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        // RECORDING NOTHING IS NOT THE SAME AS SUCCEEDING. Zero rows means
        // either the membership already existed (fine, this is idempotent) or
        // the folder carries no repository — in which case the caller asked to
        // put a folder in a workspace and nothing happened. That second case used
        // to be silent, and silence is what let fixtures "assign" a workspace and
        // then find no membership at all.
        if res.rows_affected() == 0 {
            let (has_repo,): (bool,) = sqlx_core::query_as::query_as(
                "SELECT repository_id IS NOT NULL FROM sensei.folders WHERE id = $1",
            )
            .bind(folder_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| e.to_string())?
            .unwrap_or((false,));
            if !has_repo {
                tracing::warn!(
                    folder = %folder_id, workspace = %workspace_id,
                    "set_folder_workspace: folder carries no repository, so no membership \
                     was recorded — membership is the REPOSITORY's since #211"
                );
            }
        }
        Ok(())
    }

    /// Reconcile a repository's scan-derived membership to `keep_workspace_id`
    /// in ONE transaction (#14): insert the scan row for the kept workspace,
    /// then delete this repository's `scan` rows for every OTHER workspace.
    /// Returns the workspace ids the repository was removed from (possibly
    /// empty — a no-change rescan).
    ///
    /// Atomic because the two statements as separate calls can interleave
    /// across concurrent scans (pipeline vs. the repo_scan reconcile, or two
    /// checkouts of one canonical repo) and transiently delete the repo to
    /// zero memberships. Manual rows are never touched: multi-workspace
    /// membership a user created by hand survives any flip.
    pub async fn reconcile_scan_membership_for_repository(
        &self,
        repository_id: &uuid::Uuid,
        keep_workspace_id: &uuid::Uuid,
    ) -> Result<Vec<uuid::Uuid>, String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;

        sqlx_core::query::query(
            "INSERT INTO sensei.repositories_in_workspaces (workspace_id, repository_id, source) \
             VALUES ($1, $2, 'scan') ON CONFLICT DO NOTHING",
        )
        .bind(keep_workspace_id)
        .bind(repository_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        let removed: Vec<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "DELETE FROM sensei.repositories_in_workspaces \
              WHERE repository_id = $1 AND source = 'scan' AND workspace_id <> $2 \
              RETURNING workspace_id",
        )
        .bind(repository_id)
        .bind(keep_workspace_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(removed.into_iter().map(|(w,)| w).collect())
    }

    /// Folder form of [`Self::reconcile_scan_membership_for_repository`]:
    /// resolves the folder's repository first. A folder carrying no
    /// repository reconciles nothing (empty vec — the miss stays a miss,
    /// same posture as the folder link).
    pub async fn reconcile_scan_membership_for_folder(
        &self,
        folder_id: &uuid::Uuid,
        keep_workspace_id: &uuid::Uuid,
    ) -> Result<Vec<uuid::Uuid>, String> {
        let repository_id: Option<uuid::Uuid> = sqlx_core::query_scalar::query_scalar(
            "SELECT repository_id FROM sensei.folders WHERE id = $1",
        )
        .bind(folder_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?
        .flatten();
        match repository_id {
            Some(rid) => {
                self.reconcile_scan_membership_for_repository(&rid, keep_workspace_id).await
            }
            None => Ok(Vec::new()),
        }
    }

    /// Remove the `(workspace_id, repository_id)` membership row. Returns
    /// whether a row was actually removed — the paired primitive to
    /// [`Self::link_workspace_repository`], for user-initiated removal
    /// (sensei #36's DELETE handler). Ignores `source`: it is only called
    /// from an explicit user action.
    pub async fn unlink_workspace_repository(
        &self,
        workspace_id: &uuid::Uuid,
        repository_id: &uuid::Uuid,
    ) -> Result<bool, String> {
        let res = sqlx_core::query::query(
            "DELETE FROM sensei.repositories_in_workspaces \
              WHERE workspace_id = $1 AND repository_id = $2",
        )
        .bind(workspace_id)
        .bind(repository_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected() > 0)
    }

    /// Folder form of [`Self::unlink_workspace_repository`]: resolves the
    /// folder's repository the same way the folder link does. A folder
    /// carrying no repository — or no membership in the workspace —
    /// unlinks nothing (`false`).
    pub async fn unlink_workspace_repository_for_folder(
        &self,
        folder_id: &uuid::Uuid,
        workspace_id: &uuid::Uuid,
    ) -> Result<bool, String> {
        let res = sqlx_core::query::query(
            "DELETE FROM sensei.repositories_in_workspaces \
              WHERE workspace_id = $1 AND repository_id = ( \
                SELECT repository_id FROM sensei.folders WHERE id = $2)",
        )
        .bind(workspace_id)
        .bind(folder_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected() > 0)
    }

    /// How many repositories the junction says belong to `workspace_id`.
    /// The count the empty-workspace report in the scan paths keys on.
    pub async fn workspace_membership_count(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<i64, String> {
        let (n,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM sensei.repositories_in_workspaces WHERE workspace_id = $1",
        )
        .bind(workspace_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(n)
    }

    /// Update only the `role` column on a folder. Used by the Workspaces
    /// setup stage when the user picks a role from the dropdown — distinct
    /// from set_folder_workspace (which also reassigns workspace membership).
    pub async fn update_folder_role(
        &self,
        folder_id: &uuid::Uuid,
        role: Option<&str>,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE sensei.folders SET role = $2::sensei.folder_role, modified_at = now() WHERE id = $1"
        ).bind(folder_id).bind(role).execute(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Tag as `quality` each repository root among `folder_ids` whose parsed
    /// code is entirely tests (#269): at least one non-module node, and every one
    /// of them `is_test`. Only where no role is set, so a role the user (or a
    /// manifest/README) chose is never overridden. Returns the folders tagged.
    pub async fn assign_quality_roles(&self, folder_ids: &[uuid::Uuid]) -> Result<u64, String> {
        let res = sqlx_core::query::query(
            "UPDATE sensei.folders f SET role = 'quality'::sensei.folder_role, modified_at = now()
              WHERE f.id = ANY($1)
                AND f.role IS NULL
                AND f.kind IN ('git', 'subtree')
                AND EXISTS (SELECT 1 FROM sensei.nodes n
                             WHERE n.folder_id = f.id AND n.kind::text <> 'module')
                AND NOT EXISTS (SELECT 1 FROM sensei.nodes n
                                 WHERE n.folder_id = f.id AND n.kind::text <> 'module'
                                   AND NOT n.is_test)",
        )
        .bind(folder_ids)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// All folders belonging to a workspace, ordered by path. Used to enrich
    /// /api/workspaces responses with folder membership so the Workspaces setup
    /// page can render per-folder details.
    pub async fn list_folders_by_workspace(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        self.query_folders_by_workspace(workspace_id, false).await
    }

    /// Repo-root folders only (`kind IN ('git','standalone')`) for a workspace —
    /// the compact folder set the folder-scoped `find_workspaces` view (`GET
    /// /api/workspaces?under=…`) needs. Drops the hundreds of nested
    /// `kind:'folder'` descendant rows that pushed that response past the MCP
    /// client's token cap (~72K chars for sensei). The repo roots are kept so
    /// the MCP proxy's `resolve_from_cwd_in` longest-prefix cwd→workspace match
    /// still resolves any deep working directory (a deep cwd still
    /// `starts_with` the repo root).
    pub async fn list_root_folders_by_workspace(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        self.query_folders_by_workspace(workspace_id, true).await
    }

    /// The absolute paths of a workspace's indexed checkouts (`git` and
    /// `standalone` folders) whose communities are due: the input the analyzer
    /// scheduler needs to enqueue `DetectCommunities` per checkout. Files and
    /// nodes hang off the checkout row, so a subfolder row has nothing to detect.
    /// Only `indexed` checkouts are listed (others have no code nodes yet).
    ///
    /// A checkout is due when it has no communities, when a file was parsed
    /// after its last detection, or when the communities count more members
    /// than nodes still carry one (a deleted file leaves no `parsed_at` behind).
    pub async fn checkouts_due_for_community_refresh(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<String>, String> {
        let rows: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT f.abs_path
             FROM sensei.folders f
             JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id
             LEFT JOIN LATERAL (
                 SELECT min(computed_at) AS detected_at, sum(node_count) AS members
                   FROM inference.communities WHERE folder_id = f.id
             ) c ON true
             WHERE fp.workspace_id = $1 AND f.status = 'indexed'::sensei.folder_status
               AND f.kind IN ('git'::sensei.folder_kind, 'standalone'::sensei.folder_kind)
               AND (c.detected_at IS NULL
                    OR EXISTS (SELECT 1 FROM sensei.files fi
                                WHERE fi.folder_id = f.id AND fi.parsed_at > c.detected_at)
                    OR c.members <> (SELECT count(*) FROM sensei.nodes n
                                      WHERE n.folder_id = f.id AND n.community_id IS NOT NULL))
             ORDER BY f.abs_path",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(p,)| p).collect())
    }

    /// Resolve a workspace's canonical working-directory path — the `abs_path` of
    /// its shallowest repo-root folder (`kind IN ('git','standalone')`). Used by
    /// the relay run driver (P3.3b) to pick the cwd it spawns the agent in.
    ///
    /// Shortest `abs_path` wins so a monorepo workspace resolves to the repo root
    /// rather than a nested sub-package. `None` when the workspace has no
    /// repo-root folder (e.g. a workspace deleted out from under a run). The
    /// caller must still confirm the path exists on disk before spawning.
    pub async fn workspace_root_path(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Option<String>, String> {
        let row: Option<(String,)> = sqlx_core::query_as::query_as(
            "SELECT f.abs_path
             FROM sensei.folders f
             JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id
             WHERE fp.workspace_id = $1 AND f.kind::text IN ('git','standalone')
             ORDER BY length(f.abs_path), f.abs_path
             LIMIT 1",
        )
        .bind(workspace_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|(p,)| p))
    }

    /// Flip a folder to `indexed` and stamp `props.indexed_at`. The dedicated
    /// writer of the `indexed` status, called at the terminal community barrier
    /// (D4.1). Detected libs are folder metadata stamped separately via
    /// `set_folder_props` by the resolve/build barriers, so this need not carry
    /// them — keeping "communities computed → indexed" as the single meaning of
    /// this write.
    pub async fn mark_folder_indexed(&self, folder_id: &uuid::Uuid) -> Result<(), String> {
        let props = serde_json::json!({"indexed_at": chrono::Utc::now().to_rfc3339()});
        sqlx_core::query::query(
            "UPDATE sensei.folders SET status = 'indexed'::sensei.folder_status, props = props || $2, modified_at = now() WHERE id = $1"
        ).bind(folder_id).bind(&props).execute(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Set a folder's lifecycle status (D6a). The general setter behind the
    /// `discovered → queued → indexing → indexed | failed` lifecycle;
    /// `mark_folder_indexed` remains the dedicated writer of `indexed` (it also
    /// stamps `props.indexed_at`). A scan marks `indexing` at start so a
    /// crash leaves a recoverable state (resume re-enqueues non-terminal folders).
    pub async fn update_folder_status(
        &self,
        folder_id: &uuid::Uuid,
        status: &str,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE sensei.folders SET status = $2::sensei.folder_status, modified_at = now() WHERE id = $1"
        ).bind(folder_id).bind(status).execute(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Read a folder's index status (`sensei.folders.status`). `None` when no
    /// such folder row exists — an honest miss, never a fabricated status. Used
    /// by the fail-closed barrier (D6d) to leave a folder with a recorded fatal
    /// failure `failed` rather than advancing it to `indexed`.
    pub async fn get_folder_status(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<Option<String>, String> {
        let row: Option<(String,)> =
            sqlx_core::query_as::query_as("SELECT status::text FROM sensei.folders WHERE id = $1")
                .bind(folder_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
        Ok(row.map(|r| r.0))
    }

    /// Append a tag to a folder's `tags` array, idempotently (no duplicates).
    /// Used by the scan reconcile to flag a former workspace root that still has
    /// on-disk content but no live owner (`stale`) for the user to triage,
    /// rather than deleting content the scan can't account for.
    pub async fn tag_folder(&self, folder_id: &uuid::Uuid, tag: &str) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE sensei.folders
                SET tags = array(SELECT DISTINCT unnest(tags || ARRAY[$2])),
                    modified_at = now()
              WHERE id = $1",
        )
        .bind(folder_id)
        .bind(tag)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Remove a tag from a folder's `tags` array (no-op if absent). Pairs with
    /// [`tag_folder`] so the scan can keep a derived flag (e.g. `needs-review`)
    /// in sync — clearing it when a folder no longer qualifies.
    pub async fn untag_folder(&self, folder_id: &uuid::Uuid, tag: &str) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE sensei.folders SET tags = array_remove(tags, $2), modified_at = now() WHERE id = $1",
        )
        .bind(folder_id)
        .bind(tag)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Delete a folder (cascade deletes nodes, edges, files, etc.).
    pub async fn delete_repo_by_name(&self, name: &str) -> Result<(), String> {
        sqlx_core::query::query(
            "DELETE FROM sensei.folders WHERE name = $1 AND kind IN ('git'::sensei.folder_kind, 'subtree'::sensei.folder_kind, 'standalone'::sensei.folder_kind)"
        ).bind(name).execute(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(())
    }

    // ── Nodes ─────────────────────────────────────────────────────────

    pub async fn upsert_folder(&self, folder: &FolderRow<'_>) -> Result<uuid::Uuid, String> {
        let &FolderRow { root_id, kind, name, path, abs_path, parent_id, workspace_root_id } =
            folder;
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            // `kind` IS refreshed on conflict. It is DERIVED — from whether an
            // ancestor manifest declares this directory (03 S1) — so a folder
            // that leaves a workspace's member list must stop reading as a
            // member. Leaving it stale was why every folder here kept the
            // `workspace_member` an earlier run wrote, and the derivation
            // silently had no effect.
            // THE CALLER CANNOT NAME A WORKSPACE. There is no parameter, because
            // since #211 there is no column: membership belongs to the
            // REPOSITORY (`folders.repository_id` → `repositories_in_workspaces`),
            // and the only writer is `link_workspace_repository`. Taking a
            // workspace from the caller is what let the client-q checkout put 362
            // subfolders in a workspace its repository does not belong to.
            //
            // What IS inherited here is the repository, from the repo anchor —
            // which is the same fact, resolved one level up where it is true.
            "WITH inherited AS (
               SELECT anchor.repository_id
                 FROM sensei.repo_anchor_for($5) ra
                 JOIN sensei.folders anchor ON anchor.id = ra.repo_folder_id
                WHERE anchor.abs_path <> $5
                LIMIT 1
             )
             INSERT INTO sensei.folders(root_id, kind, name, path, abs_path, parent_id, workspace_root_id, repository_id)
             VALUES($1, $2::sensei.folder_kind, $3, $4, $5, $6, $7,
                    (SELECT repository_id FROM inherited))
             ON CONFLICT(abs_path) DO UPDATE SET
               kind = EXCLUDED.kind,
               name = EXCLUDED.name,
               parent_id = COALESCE(EXCLUDED.parent_id, folders.parent_id),
               -- See `upsert_subfolder`: COALESCE so an anchor keeps its own.
               repository_id = COALESCE((SELECT repository_id FROM inherited),
                                        folders.repository_id),
               -- ASSIGNED, not COALESCEd. Membership is derived, so a module
               -- dropped from a `workspaces` array must stop reading as a
               -- member; COALESCE would pin the first answer forever.
               workspace_root_id = EXCLUDED.workspace_root_id,
               modified_at = now()
             RETURNING id",
        )
        .bind(root_id)
        .bind(kind)
        .bind(name)
        .bind(path)
        .bind(abs_path)
        .bind(parent_id)
        .bind(workspace_root_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Just the folder IDs under one watch root — the scope a root-level
    /// reconcile step needs to hand to a `_scoped` query.
    ///
    /// Separate from [`Self::list_folders_by_root`] because that returns the full
    /// row as JSON for every folder (7,642 of them under this machine's
    /// `Developer` root), and a caller that only needs a scope array would be
    /// paying for eight columns plus JSON construction per folder to throw all of
    /// it away.
    pub async fn folder_ids_for_root(
        &self,
        root_id: &uuid::Uuid,
    ) -> Result<Vec<uuid::Uuid>, String> {
        let rows: Vec<(uuid::Uuid,)> =
            sqlx_core::query_as::query_as("SELECT id FROM sensei.folders WHERE root_id = $1")
                .bind(root_id)
                .fetch_all(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }

    pub async fn list_folders_by_root(
        &self,
        root_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, String, String, String, Option<uuid::Uuid>, serde_json::Value, String)> = sqlx_core::query_as::query_as(
            "SELECT id, kind::text, name, path, abs_path, sensei.sole_workspace_of(id), remote_urls, status::text FROM sensei.folders WHERE root_id = $1 ORDER BY path"
        ).bind(root_id).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, kind, name, path, abs, pid, remotes, status)| {
            serde_json::json!({ "id": id, "kind": kind, "name": name, "path": path, "abs_path": abs, "workspace_id": pid, "remote_urls": remotes, "status": status })
        }).collect())
    }

    pub async fn delete_folder_tree(&self, folder_id: &uuid::Uuid) -> Result<(), String> {
        // CASCADE will handle children via parent_id FK
        sqlx_core::query::query("DELETE FROM sensei.folders WHERE id = $1")
            .bind(folder_id)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// A live workspace root that shares a git remote URL with `remotes` — the signal
    /// that a since-vanished root was RENAMED/MOVED rather than deleted. Restricted
    /// to workspace-root kinds whose `abs_path` is in `live_abs` (the paths this scan
    /// just discovered) so we only ever remap onto a freshly-confirmed folder.
    /// Returns the first match's id, or `None`. Empty `remotes` → `None` (a folder
    /// with no remote can't be remote-matched). DB-only; pure lookup.
    pub async fn find_live_root_by_remote(
        &self,
        remotes: &[String],
        live_abs: &[String],
    ) -> Result<Option<uuid::Uuid>, String> {
        if remotes.is_empty() || live_abs.is_empty() {
            return Ok(None);
        }
        let row: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT f.id FROM sensei.folders f \
             WHERE f.abs_path = ANY($2) \
               AND f.kind IN ('git'::sensei.folder_kind, 'standalone'::sensei.folder_kind, 'subtree'::sensei.folder_kind) \
               AND EXISTS (SELECT 1 FROM jsonb_array_elements(f.remote_urls) e WHERE e->>'url' = ANY($1)) \
             LIMIT 1",
        )
        .bind(remotes)
        .bind(live_abs)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|(id,)| id))
    }

    /// Whether a folder carries history worth keeping — i.e. any `activity.sessions`
    /// row is attached to it. Drives archive-not-delete on a vanished root.
    pub async fn folder_has_sessions(&self, folder_id: &uuid::Uuid) -> Result<bool, String> {
        // Check BOTH the durable repo anchor and the raw cwd folder (spec 2026-08-18):
        // post-P1 a repo's sessions attach via repo_folder_id, so keying on folder_id
        // alone would report a history-bearing repo as empty → the reconcile would
        // hard-delete it instead of archiving it (I3). This gates archive-not-delete.
        let row: Option<(i32,)> = sqlx_core::query_as::query_as(
            "SELECT 1 FROM activity.sessions WHERE repo_folder_id = $1 OR folder_id = $1 LIMIT 1",
        )
        .bind(folder_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.is_some())
    }

    /// Re-point a renamed/moved root's history onto its new folder, then drop the
    /// now-empty old row. Order matters: (1) record the old path as an alias of the
    /// new folder so future events under old paths resolve forward; (2) move the
    /// old folder's sessions to the new folder BEFORE deleting (delete_folder_tree
    /// cascades sessions, so this must precede it); (3) delete the old husk. The
    /// alias is the durable mapping — even if a session slips through, the orphan
    /// repair re-attaches it via the alias.
    pub async fn remap_folder(
        &self,
        old_folder_id: &uuid::Uuid,
        old_abs_path: &str,
        new_folder_id: &uuid::Uuid,
    ) -> Result<(), String> {
        self.add_folder_path_alias(old_abs_path, new_folder_id, "rename").await?;
        // Repoint BOTH the durable anchor and the raw folder to the moved repo BEFORE the
        // old row is deleted — otherwise delete_folder_tree would SET NULL repo_folder_id
        // and orphan the session from its repo (spec 2026-08-18, move/rename edge E3).
        sqlx_core::query::query(
            "UPDATE activity.sessions
                SET folder_id      = CASE WHEN folder_id      = $1 THEN $2 ELSE folder_id END,
                    repo_folder_id = CASE WHEN repo_folder_id = $1 THEN $2 ELSE repo_folder_id END
              WHERE folder_id = $1 OR repo_folder_id = $1",
        )
        .bind(old_folder_id)
        .bind(new_folder_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        self.delete_folder_tree(old_folder_id).await
    }

    /// Retain a vanished, history-bearing root as `archived` instead of deleting it:
    /// its directory is gone but its sessions/transcripts stay attached. The vanish
    /// prune and reconcile skip `archived` folders thereafter.
    pub async fn archive_folder(&self, folder_id: &uuid::Uuid) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE sensei.folders SET status = 'archived'::sensei.folder_status WHERE id = $1",
        )
        .bind(folder_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// The folder registered at EXACTLY this absolute path (no alias resolution),
    /// or `None`. Distinct from [`Self::get_folder_ids_by_path`], which also follows
    /// aliases — the manual `remap` needs to know whether `old` is itself a real
    /// folder row (to re-point) versus already gone (alias-only).
    pub async fn folder_id_by_abs_path(
        &self,
        abs_path: &str,
    ) -> Result<Option<uuid::Uuid>, String> {
        let row: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT id FROM sensei.folders WHERE abs_path = $1 LIMIT 1",
        )
        .bind(abs_path)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|(id,)| id))
    }

    /// Write a git root's remotes (`[{name,url}]`) into `folders.remote_urls` — the
    /// producing half of git-remote rename detection, called during scan. Without
    /// this the column stays `'[]'` and [`Self::find_live_root_by_remote`] can never
    /// match, so auto-remap is inert (that was the pre-existing prod state).
    pub async fn update_folder_remotes(
        &self,
        folder_id: &uuid::Uuid,
        remotes: &serde_json::Value,
    ) -> Result<(), String> {
        sqlx_core::query::query("UPDATE sensei.folders SET remote_urls = $2 WHERE id = $1")
            .bind(folder_id)
            .bind(remotes)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Populate the canonical `sensei.repositories` registry + `folders.repository_id`
    /// for the git/subtree CHECKOUT-ROOT folders under `root_id` (D10, the repo-grain
    /// metric grain). For each such folder that has a git remote, derive the canonical
    /// key via [`super::repo_key::normalize_repo_key`] from its first `remote_urls` entry, upsert
    /// the GLOBAL `sensei.repositories` row (keyed on `repo_key`), and point
    /// `folders.repository_id` at it — so two clones / a rename / a re-checkout of one
    /// remote all resolve to ONE repository and metric history survives a folder move.
    /// A folder with no parseable remote is left `repository_id = NULL` (a local-only
    /// repo has no canonical identity and is never federated — never an abs_path
    /// fallback). Only git/subtree roots carry `repository_id` (I16); a subfolder
    /// resolves via its nearest ancestor. Idempotent: re-running upserts the same
    /// repository row and only re-points folders whose `repository_id` actually
    /// changed. Returns the number of folders (re)pointed this pass.
    pub async fn assign_repositories(&self, root_id: &uuid::Uuid) -> Result<u64, String> {
        let rows: Vec<(uuid::Uuid, String, Option<String>)> = sqlx_core::query_as::query_as(
            "SELECT id, name, remote_urls->0->>'url' \
               FROM sensei.folders \
              WHERE root_id = $1 AND kind IN ('git', 'subtree')",
        )
        .bind(root_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        let mut assigned = 0u64;
        for (folder_id, name, url) in rows {
            // No remote / unparseable → local-only: leave repository_id NULL.
            let Some(key) = url.as_deref().and_then(super::repo_key::normalize_repo_key) else {
                continue;
            };
            let repo_id: (uuid::Uuid,) = sqlx_core::query_as::query_as(
                "INSERT INTO sensei.repositories (repo_key, remote_url, name) VALUES ($1, $2, $3) \
                 ON CONFLICT (repo_key) DO UPDATE SET remote_url = EXCLUDED.remote_url, modified_at = now() \
                 RETURNING id"
            ).bind(&key).bind(url.as_deref()).bind(&name)
             .fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
            // Re-point only when it changes, so a no-op re-run stays cheap.
            let res = sqlx_core::query::query(
                "UPDATE sensei.folders SET repository_id = $2 \
                  WHERE id = $1 AND repository_id IS DISTINCT FROM $2",
            )
            .bind(folder_id)
            .bind(repo_id.0)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
            assigned += res.rows_affected();
        }
        Ok(assigned)
    }

    /// Every folder under `root_id` that could take part in symlink de-duplication,
    /// as `(id, abs_path, repository_id)`.
    ///
    /// Deliberately NOT filtered to `kind IN ('git','subtree')` the way
    /// `assign_repositories` is: the symlinked twin of a git checkout is
    /// classified `standalone` (it has no `.git` of its own to find), and
    /// excluding it is exactly why nothing ever linked
    /// `~/Developer/sensei-hq/gateway` to `~/Developer/gateway`.
    pub async fn folder_identities_for_root(
        &self,
        root_id: &uuid::Uuid,
    ) -> Result<Vec<(uuid::Uuid, String, Option<uuid::Uuid>)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT id, abs_path, repository_id FROM sensei.folders \
              WHERE root_id = $1 AND parent_id IS NULL",
        )
        .bind(root_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    /// Point each folder at the given repository. Returns the rows actually
    /// changed, so a settled registry reports 0 rather than churning.
    pub async fn link_folders_to_repositories(
        &self,
        links: &[(uuid::Uuid, uuid::Uuid)],
    ) -> Result<u64, String> {
        let mut changed = 0u64;
        for (folder_id, repository_id) in links {
            let res = sqlx_core::query::query(
                "UPDATE sensei.folders SET repository_id = $2, modified_at = now() \
                  WHERE id = $1 AND repository_id IS DISTINCT FROM $2",
            )
            .bind(folder_id)
            .bind(repository_id)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
            changed += res.rows_affected();
        }
        Ok(changed)
    }

    /// Folders indexed TWICE because one is registered inside another and BOTH
    /// hold nodes for the same files — `(outer_path, inner_path, files_in_both,
    /// inner_files)`.
    ///
    /// Distinct from `detect_nested_standalone_roots`, which only matches a
    /// `standalone` folder inside a `git` one. The live case is git-inside-git:
    /// `acme-corp/documentation` is its own checkout (its own remote) sitting inside
    /// the `acme-corp` repo, so 469 files carry nodes under both folders.
    ///
    /// KEYED ON NODES, NOT `files`, and that distinction is the whole
    /// accuracy of this check. A first version compared `files.content_hash`
    /// and reported SEVEN cases; six were false. `heal_nested_standalone_roots`
    /// deletes a mis-scoped root's NODES and re-classifies the folder but leaves
    /// its `files` rows behind, so a folder that was healed long ago still
    /// looks fully duplicated by content while holding a single module container
    /// node. Measured: `cluster/server` 1 node against 1,970 stale `files`
    /// rows, `cluster/scheduler` 1 against 1,816, `sensei/marketplace` 1 against
    /// 77. Only `acme-corp/documentation` (4,311 own nodes) was real.
    ///
    /// Asking "does the same FILE have nodes under both folders" answers the
    /// question the report actually makes — this content is in the graph twice —
    /// and is immune to stale bookkeeping. Measured 0.20s over the live index.
    ///
    /// Read-only, and it must stay that way: a nested checkout can be deliberate
    /// (a git subtree, a vendored dependency), and nothing here tells that apart
    /// from an accident.
    pub async fn contained_duplicate_folders(
        &self,
    ) -> Result<Vec<(String, String, i64, i64)>, String> {
        sqlx_core::query_as::query_as(
            // BOTH sides are narrowed to folders that actually hold a
            // file-bearing node BEFORE the pair join. Without that the join is a
            // self-cross-product over every folder row — measured 70s against a
            // test database holding 107,230 folders, where the live index's 9,131
            // hid the cost entirely.
            // The paths come from `sensei.node_paths`, the one owner of the
            // files/folders join and the repo-relative grain rule (R13). Asking
            // `nodes` for a path directly is what this used to do, and the
            // column is gone — the FACT it named now needs the view.
            "WITH nf AS (SELECT DISTINCT folder_id FROM sensei.nodes \
                          WHERE file_id IS NOT NULL), \
                  f AS (SELECT fo.id, fo.abs_path FROM sensei.folders fo \
                          JOIN nf ON nf.folder_id = fo.id), \
                  pair AS ( \
                SELECT o.id AS oid, o.abs_path AS opath, i.id AS iid, i.abs_path AS ipath, \
                       substring(sensei.canonical_path(i.abs_path) from length(o.abs_path) + 2) AS rel \
                  FROM f o JOIN f i \
                    ON i.id <> o.id AND sensei.path_is_below(i.abs_path, o.abs_path)) \
             SELECT p.opath, p.ipath, \
                    count(DISTINCT npi.file_path) AS files_both, \
                    (SELECT count(DISTINCT np2.file_path) FROM sensei.node_paths np2 \
                      WHERE np2.folder_id = p.iid) AS inner_files \
               FROM pair p \
               JOIN sensei.node_paths npi ON npi.folder_id = p.iid \
               JOIN sensei.node_paths npo ON npo.folder_id = p.oid \
                                    AND npo.file_path = p.rel || '/' || npi.file_path \
              GROUP BY p.opath, p.ipath, p.iid \
              ORDER BY files_both DESC, p.ipath",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    /// Repositories registered at MORE THAN ONE folder path — a clone, a symlink
    /// or a stale checkout left behind. Read-only: the caller reports it and
    /// recommends removing one, because which copy is canonical is the user's
    /// call, not the daemon's.
    ///
    /// Returns `(repository name, remote_url, paths)` ordered by how many paths
    /// claim the repository.
    pub async fn duplicate_repository_paths(
        &self,
    ) -> Result<Vec<(String, Option<String>, Vec<String>)>, String> {
        let rows: Vec<(String, Option<String>, Vec<String>)> = sqlx_core::query_as::query_as(
            "SELECT r.name, r.remote_url, array_agg(f.abs_path ORDER BY f.abs_path) \
               FROM sensei.folders f \
               JOIN sensei.repositories r ON r.id = f.repository_id \
              GROUP BY r.id, r.name, r.remote_url \
             HAVING count(*) > 1 \
              ORDER BY count(*) DESC, r.name",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// The repositories a workspace spans — the distinct `repository_id`s on its
    /// git/subtree checkout folders (D2: a workspace is a GROUP of repositories). The
    /// repo-grain compute iterates THIS instead of the single `workspace_root_path`
    /// (killing the multi-repo blind spot). Ordered by folder path so the "primary"
    /// (shallowest) repository is first and iteration is deterministic. Honest-empty
    /// when the workspace has no repository-linked folder.
    pub async fn repositories_for_workspace(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<uuid::Uuid>, String> {
        let rows: Vec<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT f.repository_id \
               FROM sensei.folders f \
               JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id \
              WHERE fp.workspace_id = $1 AND f.repository_id IS NOT NULL \
              GROUP BY f.repository_id \
              ORDER BY min(length(f.abs_path))",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(r,)| r).collect())
    }

    /// The workspace's CANONICAL (primary) repository — the repository of its
    /// shallowest checkout folder (the root repo). Workspace-level metrics that have no
    /// natural per-repo grain (`knowledge`, `tool`) are attributed here so they fit
    /// the repo-grain identity. `None` when the workspace has no repository-linked
    /// folder (a repo-less quasi-repo) — those metrics are then honest-empty.
    pub async fn primary_repository_for_workspace(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Option<uuid::Uuid>, String> {
        let row: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT f.repository_id \
               FROM sensei.folders f \
               JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id \
              WHERE fp.workspace_id = $1 AND f.repository_id IS NOT NULL \
              ORDER BY length(f.abs_path) ASC \
              LIMIT 1",
        )
        .bind(workspace_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|(r,)| r))
    }

    /// The repository ROOTS a workspace spans — one `(repository_id, abs_path)` per
    /// distinct `repository_id`, where `abs_path` is the SHALLOWEST (shortest-path)
    /// checkout folder for that repository (its root working tree). The repo-grain
    /// churn/quality compute iterates THIS to run the git-log / qlty walk once per
    /// repository in the workspace's actual checkout on disk (D2: a workspace is a GROUP
    /// of repositories). Ordered by path length so the primary (shallowest) repository
    /// is first and iteration is deterministic. Honest-empty when the workspace has no
    /// repository-linked folder — those repositories are then skipped, never faked (I-E).
    /// The three repo-wide sets the resolver's `World` needs, for the workspace
    /// owning `folder_id`: member NAMES, member IDENTITIES, and declared types.
    ///
    /// Read from a COMPLETED pass, which is the contract. `World` is documented
    /// as a barrier artifact; a file resolves against what the PREVIOUS pass
    /// learned, which is what makes resolution independent of scan order (R6).
    /// Reading the database gives exactly that and nothing newer.
    ///
    /// `declared_members` comes from the `owns` RELATION, not from a node-kind
    /// filter. `members_declared_by`'s own doc says a `SymbolKind` filter
    /// "cannot be stood in for without getting a different answer in each
    /// language", and the gap is not subtle — measured on sensei 2026-09-30, the
    /// kind filter answers 8,911 and the relation answers 1,806.
    ///
    /// `returns` is normalised through [`sensei_model::model::code_graph::fqn::stated_return_type`],
    /// the SAME function the fresh-parse builder uses, so a type read back out
    /// of the database cannot drift from one read off source.
    ///
    /// SCOPED BY `repository_id`, NOT BY WALKING THE PATH. All three used to
    /// resolve the repo through `repo_anchor_for` and then collect its folders
    /// with `f.abs_path LIKE a.repo_abs_path || '/%'` — a function scan feeding
    /// a prefix match over all 13,724 folders, which is the exact pair that made
    /// `folder_workspaces` unusable before #210. Every folder now carries its own
    /// `repository_id`, so the same set is one indexed lookup.
    ///
    /// The identities query also gets `edges_owns_folder_idx`, partial on the
    /// `owns` relation and covering `target_id`. Without it the plan seq-scans
    /// all 3.18M edges for the 408,335 `owns` rows and filters by folder
    /// AFTERWARDS. Measured 2026-10-02 forced serial: 397,888 buffers before,
    /// 41,535 after — 9.6x, verified to return the identical 1,812 fqns.
    ///
    /// This is not a micro-optimisation. Fifteen of these were observed running
    /// CONCURRENTLY for over 40 minutes each, blocking DDL — one World rebuild
    /// per folder being scanned, each scanning a 3.9 GB table.
    pub async fn world_sets_for_folder(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<
        (
            std::collections::BTreeSet<String>,
            std::collections::BTreeSet<String>,
            std::collections::BTreeMap<String, String>,
        ),
        String,
    > {
        // Member NAMES — the weaker question, and a kind filter IS the rule here
        // (`member_names_of` filters on SymbolKind).
        let names: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT DISTINCT n.name FROM sensei.nodes n \
              WHERE n.folder_id IN (SELECT f2.id FROM sensei.folders f2 \
                     WHERE f2.repository_id = (SELECT f1.repository_id \
                                                 FROM sensei.folders f1 WHERE f1.id = $1)) \
                AND n.kind IN ('method', 'field', 'property') \
                AND n.name <> ''",
        )
        .bind(folder_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("world member names: {e}"))?;

        // Member IDENTITIES — the `owns` relation, which is the vocabulary.
        let declared: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT DISTINCT tn.fqn FROM sensei.edges e \
               JOIN sensei.nodes tn ON tn.id = e.target_id \
              WHERE e.folder_id IN (SELECT f2.id FROM sensei.folders f2 \
                     WHERE f2.repository_id = (SELECT f1.repository_id \
                                                 FROM sensei.folders f1 WHERE f1.id = $1)) \
                AND e.props->>'relation' = 'owns' \
                AND tn.fqn IS NOT NULL",
        )
        .bind(folder_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("world declared members: {e}"))?;

        // Declared types, normalised by the shared rule.
        let stated: Vec<(String, String, String)> = sqlx_core::query_as::query_as(
            "SELECT n.fqn, n.name, n.props->>'declared_type' FROM sensei.nodes n \
              WHERE n.folder_id IN (SELECT f2.id FROM sensei.folders f2 \
                     WHERE f2.repository_id = (SELECT f1.repository_id \
                                                 FROM sensei.folders f1 WHERE f1.id = $1)) \
                AND n.fqn IS NOT NULL \
                AND coalesce(n.props->>'declared_type', '') <> ''",
        )
        .bind(folder_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("world returns: {e}"))?;

        let returns = stated
            .into_iter()
            .filter_map(|(fqn, name, ty)| {
                sensei_model::model::code_graph::fqn::stated_return_type(&fqn, &name, &ty)
                    .map(|t| (fqn, t))
            })
            .collect();

        Ok((
            names.into_iter().map(|(n,)| n).collect(),
            declared.into_iter().map(|(f,)| f).collect(),
            returns,
        ))
    }

    /// Every package the workspace owning `folder_id` declares — the resolver's
    /// `World::first_party`.
    ///
    /// FROM THE MANIFESTS, WHICH IS THE CONTRACT. `World::first_party` is
    /// documented as "Every package this scan owns the source of, from the
    /// manifests — NOT from what has been read so far", and `ProcessManifest`
    /// already writes exactly that: one `folders` row per manifest with
    /// `kind = 'module'`, whose `name` IS the package name. Reading packages back
    /// out of resolved fqns instead would be circular — a package no file has
    /// resolved into yet could never enter its own first-party set.
    ///
    /// `kind = 'module'` IS THE WHOLE FILTER, and it is load-bearing. Ordinary
    /// `folder` rows are directories; admitting them would make every directory a
    /// "package", so an import naming any directory would resolve local.
    ///
    /// Scoped to the WORKSPACE, not the folder: a workspace member must count its
    /// siblings as first-party or no edge can cross a package boundary. Measured
    /// on sensei 2026-09-30 before this existed — 16 packages, and ZERO placed
    /// edges whose source and target packages differ.
    pub async fn first_party_packages(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<std::collections::BTreeSet<String>, String> {
        let rows: Vec<(String,)> = sqlx_core::query_as::query_as(
            "WITH anchor AS (SELECT ra.repo_abs_path FROM sensei.folders f \
                 CROSS JOIN LATERAL sensei.repo_anchor_for(f.abs_path) ra \
                WHERE f.id = $1) \
             SELECT DISTINCT m.name \
               FROM sensei.folders m \
              WHERE m.kind = 'module'::sensei.folder_kind \
                AND EXISTS (SELECT 1 FROM anchor a \
                             WHERE sensei.path_is_within(m.abs_path, a.repo_abs_path))",
        )
        .bind(folder_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(n,)| n).collect())
    }

    pub async fn repository_roots_for_workspace(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<(uuid::Uuid, String)>, String> {
        let rows: Vec<(uuid::Uuid, String)> = sqlx_core::query_as::query_as(
            "SELECT roots.repository_id, roots.abs_path FROM ( \
               SELECT DISTINCT ON (f.repository_id) f.repository_id, f.abs_path \
                 FROM sensei.folders f \
                 JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id \
                WHERE fp.workspace_id = $1 AND f.repository_id IS NOT NULL \
                ORDER BY f.repository_id, length(f.abs_path) ASC \
             ) roots \
             ORDER BY length(roots.abs_path) ASC",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// The repository's FIRST AI-transcript day — the earliest captured activity
    /// anchored to it: `least(min(sessions.started_at), min(assistant_events.ts))`,
    /// both resolved to the repository via a session's `repo_folder_id →
    /// folders.repository_id`. This is the floor the git-cadence metrics
    /// (`churn`/`quality`) start at by DEFAULT (spec D17: measure the user+AI
    /// interaction, not the repo's whole pre-AI git history). `None` when the
    /// repository has NO captured AI activity — those metrics are then honest-empty
    /// for it (nothing to measure), unless a pre-AI baseline is opted in. Propagates
    /// the read error; never masks it.
    pub async fn repo_ai_start(
        &self,
        repository_id: &uuid::Uuid,
    ) -> Result<Option<chrono::NaiveDate>, String> {
        let row: (Option<chrono::NaiveDate>,) = sqlx_core::query_as::query_as(
            "SELECT least( \
               (SELECT min(date_trunc('day', s.started_at)::date) \
                  FROM activity.sessions s \
                  JOIN sensei.folders    f ON f.id = s.repo_folder_id \
                 WHERE f.repository_id = $1), \
               (SELECT min(date_trunc('day', to_timestamp(ae.ts / 1000.0))::date) \
                  FROM activity.assistant_events ae \
                  JOIN activity.sessions        s ON s.client_session_id = ae.session_id \
                  JOIN sensei.folders           f ON f.id = s.repo_folder_id \
                 WHERE f.repository_id = $1))",
        )
        .bind(repository_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// List folders in a non-terminal (recoverable) index state, for startup
    /// resume: `discovered` (scan ran, ProcessGitFolder hadn't started),
    /// `queued` (enqueued, not started), `indexing` (a scan was in-flight when
    /// the daemon stopped — its in-memory task was lost, D6a), and `failed`
    /// (errored, should retry). `indexed` (done) and `archived` (directory
    /// gone, history kept) are terminal and excluded.
    ///
    /// Called once at daemon startup to rebuild the in-memory queue, which
    /// otherwise loses every task on restart. Re-enqueuing an already-running
    /// folder is deduped by the single-writer guard (`enqueue_unique`).
    pub async fn list_pending_folders(&self) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, uuid::Uuid, String, String, String, String)> =
            sqlx_core::query_as::query_as(
                "SELECT id, root_id, kind::text, name, abs_path, status::text \
             FROM sensei.folders \
             WHERE status IN ('discovered'::sensei.folder_status, 'queued'::sensei.folder_status, \
                              'indexing'::sensei.folder_status, 'failed'::sensei.folder_status) \
             ORDER BY abs_path",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(id, root_id, kind, name, abs_path, status)| {
                serde_json::json!({
                    "id": id,
                    "root_id": root_id,
                    "kind": kind,
                    "name": name,
                    "abs_path": abs_path,
                    "status": status,
                })
            })
            .collect())
    }

    /// Count folders belonging to a workspace that have not yet reached a terminal
    /// index state. Returns 0 when all folders are `indexed` or `failed`.
    pub async fn count_unindexed_folders(&self, workspace_id: uuid::Uuid) -> Result<i64, String> {
        let row: (i64,) = sqlx_core::query_as::query_as(
            "SELECT COUNT(*) FROM sensei.folders f
               JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id
              WHERE fp.workspace_id = $1
                AND f.status NOT IN ('indexed'::sensei.folder_status, 'failed'::sensei.folder_status)"
        ).bind(workspace_id).fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    // ── Benchmark Reports ────────────────────────────────────────────

    pub async fn list_repositories(&self) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, String, String)> = sqlx_core::query_as::query_as(
            "SELECT id, name, abs_path, kind::text FROM sensei.folders WHERE kind IN ('git'::sensei.folder_kind, 'subtree'::sensei.folder_kind, 'standalone'::sensei.folder_kind) ORDER BY name"
        ).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, name, abs_path, kind)| {
            serde_json::json!({ "id": id, "name": name, "abs_path": abs_path, "kind": kind })
        }).collect())
    }

    // ── Memories ──────────────────────────────────────────────────────

    pub async fn add_watch_root(
        &self,
        path: &str,
        name: &str,
        excluded: &serde_json::Value,
    ) -> Result<uuid::Uuid, String> {
        Ok(self.add_watch_root_consolidated(path, name, excluded).await?.0)
    }

    /// Upsert a watch root, then absorb every root it encloses (consolidation).
    ///
    /// Adding a parent supersedes the inner roots its scan covers: keeping
    /// them nests roots, splits one tree's folders across root_ids, and leaves
    /// paused rows the user thought they removed. Every creation path funnels
    /// through here, so the invariant "roots stay top-level" holds by
    /// construction — including for re-POSTs (the upsert path consolidates a
    /// nested tree created before this existed).
    ///
    /// Returns the root id plus the absorbed rows, so the caller can report
    /// them and unregister their paths from the live watcher.
    pub async fn add_watch_root_consolidated(
        &self,
        path: &str,
        name: &str,
        excluded: &serde_json::Value,
    ) -> Result<(uuid::Uuid, Vec<AbsorbedWatchRoot>), String> {
        // On conflict, PRESERVE the existing `excluded` — exclusions are managed
        // by `update_watch_root` (the roots API), and a re-scan passes `[]`, which
        // must never wipe the user's exclusions. `excluded` here is the seed for
        // the first insert only.
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.folders_to_watch(path, name, excluded) VALUES($1, $2, $3)
             ON CONFLICT(path) DO UPDATE SET name = EXCLUDED.name, modified_at = now()
             RETURNING id",
        )
        .bind(path)
        .bind(name)
        .bind(excluded)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let absorbed = self.consolidate_watch_roots(&row.0, path).await?;
        Ok((row.0, absorbed))
    }

    /// Absorb every watch root strictly enclosed by `parent_path` into
    /// `parent_id`: their ROWS go, their DATA stays.
    ///
    /// Folders are re-pointed at the parent — never pruned — because the
    /// `folders.root_id` delete cascade would otherwise take the indexed data
    /// with the rows. Exclusions are rebased onto the parent
    /// ([`rebase_exclusion`]), so the same absolute subtrees stay skipped; an
    /// exclusion is a privacy boundary, and dropping it would index content
    /// the user explicitly excluded.
    ///
    /// Retry-safe: a failure partway leaves moved folders already parented
    /// and unmerged exclusions deduped, so re-running (re-POSTing the parent)
    /// finishes the job rather than doubling it.
    pub async fn consolidate_watch_roots(
        &self,
        parent_id: &uuid::Uuid,
        parent_path: &str,
    ) -> Result<Vec<AbsorbedWatchRoot>, String> {
        let parent = parent_path.trim_end_matches('/');
        let inners: Vec<(uuid::Uuid, String, String, serde_json::Value)> =
            sqlx_core::query_as::query_as(
                // `starts_with`, never `LIKE path || '/%'`: a `_` in a path is
                // a LIKE wildcard, and a prefix-sharing sibling (`/x/ab` under
                // parent `/x/a`) is not an enclosed root — the trailing slash
                // is the whole distinction.
                "SELECT id, path, status::text, excluded FROM sensei.folders_to_watch
                  WHERE path != $1 AND sensei.path_is_below(path, $1)
                  ORDER BY path",
            )
            .bind(parent)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        if inners.is_empty() {
            return Ok(Vec::new());
        }

        // The parent's CURRENT exclusions: the upsert preserves them on
        // conflict, so the insert seed is not what is stored. Everything
        // merges into this list, deduped by resolved absolute.
        let (_, mut merged) = self
            .get_watch_root(parent_id)
            .await?
            .ok_or_else(|| "consolidate_watch_roots: parent row vanished mid-add".to_string())?;
        let mut seen: std::collections::HashSet<String> =
            merged.iter().map(|e| resolve_exclusion(parent, e)).collect();

        let mut absorbed = Vec::with_capacity(inners.len());
        for (id, path, status, excluded) in &inners {
            // Re-point BEFORE deleting: the delete cascades folders.
            sqlx_core::query::query("UPDATE sensei.folders SET root_id = $1 WHERE root_id = $2")
                .bind(parent_id)
                .bind(id)
                .execute(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
            if let Some(list) = excluded.as_array() {
                for raw in list.iter().filter_map(|e| e.as_str()) {
                    if let Some(rebased) = rebase_exclusion(parent, path, raw)
                        && seen.insert(resolve_exclusion(parent, &rebased))
                    {
                        merged.push(rebased);
                    }
                }
            }
            absorbed.push(AbsorbedWatchRoot {
                id: *id,
                path: path.clone(),
                status: status.clone(),
            });
        }

        let merged_json = serde_json::Value::Array(
            merged.iter().map(|s| serde_json::Value::String(s.clone())).collect(),
        );
        self.update_watch_root(parent_id, None, Some(&merged_json)).await?;
        for (id, _, _, _) in &inners {
            self.remove_watch_root(id).await?;
        }
        Ok(absorbed)
    }

    /// Every watch root, paused ones included — what the settings screen lists,
    /// so a paused root can still be resumed or removed.
    pub async fn list_watch_roots(&self) -> Result<Vec<serde_json::Value>, String> {
        self.watch_roots(false).await
    }

    /// The roots to SYNC: every root that is not `paused` (#247). Boot, the
    /// reconcile tick, the version rescan and the index audit enumerate through
    /// this, so a root the user stopped syncing stays stopped across restarts
    /// while its data stays readable.
    pub async fn list_watch_roots_to_sync(&self) -> Result<Vec<serde_json::Value>, String> {
        self.watch_roots(true).await
    }

    async fn watch_roots(&self, only_synced: bool) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, String, String, serde_json::Value, chrono::DateTime<chrono::Utc>)> =
            sqlx_core::query_as::query_as(
                "SELECT id, path, name, status::text, excluded, modified_at FROM sensei.folders_to_watch
                  WHERE NOT ($1 AND status = 'paused'::sensei.watch_status)
                  ORDER BY path"
            ).bind(only_synced).fetch_all(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, path, name, status, excluded, modified)| {
            serde_json::json!({ "id": id, "path": path, "name": name, "status": status, "excluded": excluded, "modified_at": modified.to_rfc3339() })
        }).collect())
    }

    /// The watch root that contains `path` — the exact root, or the nearest
    /// ancestor root when `path` sits inside one. Lets `scan_root` reuse an
    /// existing top-level root instead of registering a redundant sub-root (watch
    /// roots stay top-level; a change resolves to its repo via
    /// [`Self::repo_root_for_path`]). `None` when `path` is under no watch root.
    pub async fn enclosing_watch_root(
        &self,
        path: &str,
    ) -> Result<Option<(uuid::Uuid, String)>, String> {
        sqlx_core::query_as::query_as(
            // `starts_with`, never `LIKE path || '/%'`: a `_` in a root's path
            // is a LIKE wildcard, so `/x/my_dir` claimed `/x/myXdir/…` (#247).
            "SELECT id, path FROM sensei.folders_to_watch
              WHERE sensei.path_is_within($1, path)
              ORDER BY length(path) DESC LIMIT 1",
        )
        .bind(path)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    pub async fn update_watch_status(&self, id: &uuid::Uuid, status: &str) -> Result<(), String> {
        sqlx_core::query::query("UPDATE sensei.folders_to_watch SET status = $2::sensei.watch_status, modified_at = now() WHERE id = $1")
            .bind(id).bind(status).execute(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Update a watch root's name and/or exclusions. Passing `None` for a
    /// field leaves it unchanged; passing `Some(x)` replaces the current
    /// value with `x`. Path is deliberately not mutable — a rename would
    /// need to remove + re-add (folders_to_watch.path is UNIQUE and the
    /// materialised sensei.folders subtree references it). #41.
    pub async fn update_watch_root(
        &self,
        id: &uuid::Uuid,
        name: Option<&str>,
        excluded: Option<&serde_json::Value>,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE sensei.folders_to_watch
                SET name     = COALESCE($2, name),
                    excluded = COALESCE($3, excluded),
                    modified_at = now()
              WHERE id = $1",
        )
        .bind(id)
        .bind(name)
        .bind(excluded)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn remove_watch_root(&self, id: &uuid::Uuid) -> Result<(), String> {
        sqlx_core::query::query("DELETE FROM sensei.folders_to_watch WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// The watch root that COVERS `path` — the longest registered root path
    /// that is a proper ancestor of it (#19 1.6). `None` when no root
    /// encloses the path (detach is then not honourable). A root never
    /// covers itself: the match requires a `/` boundary below the root.
    pub async fn covering_watch_root(&self, path: &str) -> Result<Option<uuid::Uuid>, String> {
        let p = path.trim_end_matches('/');
        sqlx_core::query_scalar::query_scalar(
            "SELECT id FROM sensei.folders_to_watch \
              WHERE sensei.path_is_below($1, path) \
              ORDER BY length(path) DESC LIMIT 1",
        )
        .bind(p)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    /// DETACH a watch root (#19 1.6): hand every folder it owns to the
    /// covering parent root, then delete the row — one transaction, so the
    /// `folders_root_id_fkey` cascade can never take the folders with it.
    /// The caller resolves the parent via [`Self::covering_watch_root`]
    /// first; this trusts it. Returns how many folders moved.
    pub async fn detach_watch_root(
        &self,
        id: &uuid::Uuid,
        parent_id: &uuid::Uuid,
    ) -> Result<u64, String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        let moved =
            sqlx_core::query::query("UPDATE sensei.folders SET root_id = $2 WHERE root_id = $1")
                .bind(id)
                .bind(parent_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        sqlx_core::query::query("DELETE FROM sensei.folders_to_watch WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(moved.rows_affected())
    }

    // ── Scan State ───────────────────────────────────────────────────

    /// Record that a file was indexed at this fingerprint (clears any prior
    /// skip reason — a file that used to be unscannable and now parses is
    /// indexed normally).
    pub async fn upsert_scan_state(&self, fp: &FileFingerprint<'_>) -> Result<(), String> {
        self.upsert_file_row(fp, None).await.map(|_| ())
    }

    /// Record that a file was EXAMINED at this fingerprint but deliberately not
    /// indexed, and why.
    ///
    /// Writing the fingerprint is the point: `plan_reindex` treats a file with
    /// no prior row as changed, so a skip that isn't fingerprinted is re-enqueued
    /// on every reconcile forever. Keying the skip to the fingerprint also makes
    /// it self-healing — fix the file and the mtime/hash change re-triggers it.
    pub async fn upsert_scan_state_skipped(
        &self,
        fp: &FileFingerprint<'_>,
        reason: sensei_model::classifiers::ScanSkipReason,
    ) -> Result<(), String> {
        self.upsert_file_row(fp, Some(reason)).await.map(|_| ())
    }

    // ── indexer stages 1-3 (docs/spec/indexer/01..03) ────────────────────

    /// Upsert a `sensei.repositories` row keyed on the NORMALIZED REMOTE
    /// (stage 1, S4/S5).
    ///
    /// `repo_key` is the identity, never the path, so two clones, a rename or
    /// a re-checkout all resolve to ONE row and its metric history survives a
    /// folder move. A remote-less repo gets `repo_key = NULL`: the column is
    /// UNIQUE with nulls distinct, so many local-only repos coexist.
    ///
    /// NEVER mints a synthetic key from the path (S5). That would make a
    /// repo's identity change when it moves, which is the one thing this key
    /// exists to prevent — and it is the D10 leak `normalize_repo_key`
    /// already refuses at the parsing layer.
    pub async fn upsert_repository(
        &self,
        name: &str,
        remote: Option<&str>,
    ) -> Result<uuid::Uuid, String> {
        let key = remote.and_then(super::repo_key::normalize_repo_key);
        if let Some(k) = key.as_deref() {
            let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
                "INSERT INTO sensei.repositories(repo_key, remote_url, name)
                 VALUES($1, $2, $3)
                 ON CONFLICT(repo_key) DO UPDATE SET
                   remote_url = COALESCE(EXCLUDED.remote_url, repositories.remote_url),
                   name = EXCLUDED.name, modified_at = now()
                 RETURNING id",
            )
            .bind(k)
            .bind(remote)
            .bind(name)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
            return Ok(row.0);
        }
        // No remote: nulls are distinct, so this inserts a fresh local-only
        // row rather than colliding with every other keyless repo.
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.repositories(repo_key, name) VALUES(NULL, $1) RETURNING id",
        )
        .bind(name)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// The repository of the checkout at `folder_id` (#271).
    ///
    /// With a parseable remote this is [`Self::upsert_repository`]: the remote is
    /// the identity, so every clone resolves to one row. WITHOUT one, the
    /// checkout's identity is the folder itself, so the keyless repository the
    /// folder already points at is reused. `upsert_repository` alone inserts a
    /// fresh keyless row on every call (nulls never collide), and the reconcile
    /// rescans every ~300s: that minted 13,346 keyless rows for 2 checkouts.
    pub async fn repository_for_checkout(
        &self,
        folder_id: &uuid::Uuid,
        name: &str,
        remote: Option<&str>,
    ) -> Result<uuid::Uuid, String> {
        if remote.and_then(super::repo_key::normalize_repo_key).is_some() {
            return self.upsert_repository(name, remote).await;
        }
        let own: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "UPDATE sensei.repositories r SET name = $2, modified_at = now()
               FROM sensei.folders f
              WHERE f.id = $1 AND r.id = f.repository_id AND r.repo_key IS NULL
          RETURNING r.id",
        )
        .bind(folder_id)
        .bind(name)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        match own {
            Some((id,)) => Ok(id),
            None => self.upsert_repository(name, None).await,
        }
    }

    /// Delete keyless repositories no folder references, older than
    /// `grace_secs` (#271). A keyless repository's only identity IS its folder,
    /// so once no folder points at it nothing can reach it again; its workspace
    /// links and per-repository rows cascade with it. A keyed repository is kept:
    /// its `repo_key` carries metric history and the dōjō identity. The grace
    /// spares a row a concurrent scan inserted and has not linked yet.
    pub async fn prune_orphan_keyless_repositories(&self, grace_secs: i32) -> Result<u64, String> {
        let res = sqlx_core::query::query(
            "DELETE FROM sensei.repositories r
              WHERE r.repo_key IS NULL
                AND r.created_at < now() - make_interval(secs => $1)
                AND NOT EXISTS (SELECT 1 FROM sensei.folders f WHERE f.repository_id = r.id)",
        )
        .bind(grace_secs)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// Point a repo-root FOLDER at its repository (stage 1, S4/S6).
    ///
    /// Only the root folder carries `repository_id`; subfolders resolve by
    /// nearest ancestor. S6 asserts both directions after a scan — every root
    /// has one, and every repository has a folder — because this repo's own
    /// row had ZERO linked folders before the assertion existed.
    pub async fn link_folder_to_repository(
        &self,
        folder_id: &uuid::Uuid,
        repository_id: &uuid::Uuid,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE sensei.folders SET repository_id = $2, modified_at = now() WHERE id = $1",
        )
        .bind(folder_id)
        .bind(repository_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Create or refresh a `files` row and RETURN its id (stage 3, S2).
    ///
    /// The id is the point: `nodes.file_id` references it, and persistence
    /// LOOKS IT UP rather than get-or-creating (R13). A node naming an
    /// untracked file must fail closed — get-or-create there would mint a
    /// phantom `files` row with no mtime, no hash and no indexed_at, which is
    /// the 8,147-ORPHANED problem one table over and worse, because the
    /// foreign key would then certify it.
    ///
    /// Called by the WALK, before any parse task exists (S1). That ordering
    /// is what removes the race rather than locking around it.
    ///
    /// A CONTENT CHANGE RESETS `parsed_at` to NULL — the file returns to
    /// `discovered`, because the previous parse described bytes that are gone.
    /// Carrying the old timestamp forward would leave a changed file counted as
    /// decided by `folder_completeness` while its declarations are stale. An
    /// unchanged file (a `touch`, or a re-run) keeps its timestamp, which is
    /// what stops a re-scan from re-reporting the whole tree as unparsed.
    ///
    /// `skip_reason` is ASSIGNED on conflict, never left stale, so a file moves
    /// between indexed and skipped in either direction. `upsert_scan_state` and
    /// `upsert_scan_state_skipped` are this writer with the id dropped.
    pub async fn upsert_file_row(
        &self,
        fp: &FileFingerprint<'_>,
        skip_reason: Option<sensei_model::classifiers::ScanSkipReason>,
    ) -> Result<uuid::Uuid, String> {
        let &FileFingerprint { folder_id, file_path, mtime, content_hash } = fp;
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.files(folder_id, file_path, mtime, content_hash, skip_reason)
             VALUES($1, $2, $3, $4, $5::sensei.scan_skip_reason)
             ON CONFLICT(folder_id, file_path) DO UPDATE SET
               mtime = EXCLUDED.mtime, content_hash = EXCLUDED.content_hash,
               skip_reason = EXCLUDED.skip_reason, indexed_at = now(), modified_at = now(),
               parsed_at = CASE
                   WHEN sensei.files.content_hash IS DISTINCT FROM EXCLUDED.content_hash
                   THEN NULL ELSE sensei.files.parsed_at END
             RETURNING id",
        )
        .bind(folder_id)
        .bind(file_path)
        .bind(mtime)
        .bind(content_hash)
        .bind(skip_reason.map(|r| r.as_db()))
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Resolve a caller's `(folder, path)` to the `files.id` that `nodes.file_id`
    /// needs — FAILING CLOSED (06 S6, R13).
    ///
    /// `None` means no such file is tracked. The caller must treat that as an
    /// error, never as licence to create one: a get-or-create here would mint a
    /// `files` row with no mtime, no hash and no parse outcome, which is the
    /// 8,147-ORPHANED problem one table over and worse, because the foreign key
    /// would then certify it.
    ///
    /// **The caller's OWN folder wins, then the absolute path.** Two rules, in
    /// that order, and the order is the whole of it.
    ///
    /// The absolute-path rule exists because the two sides use different grains:
    /// a caller holding the REPO folder and a repo-relative path
    /// (`crates/senseid/src/lib.rs`) is naming a file that belongs to the
    /// `crates/senseid` MODULE folder under the folder-relative `src/lib.rs`.
    /// Matching `(folder_id, file_path)` alone would miss every file in a module
    /// — 17 of this repo's 18 folders — while looking like an ordinary "not
    /// indexed" answer. Anchoring both sides to the absolute path makes the two
    /// grains meet.
    ///
    /// But that rule ALONE resolves across folders, and two folders can hold a
    /// row for the same file on purpose: a nested duplicate checkout is exactly
    /// the state [`Self::contained_duplicate_folders`] reports on. Absolute-path
    /// matching then picks either row arbitrarily, and a node in the inner
    /// folder ends up keyed to the outer folder's file — after which the node
    /// reports a path assembled from the wrong folder. MEASURED: a node in
    /// `crates/member` read back as `crates/member/crates/member/src/lib.rs`.
    ///
    /// Trying the caller's own folder first removes the arbitrariness without
    /// giving up the grain bridge: an exact `(folder_id, file_path)` hit is the
    /// most specific answer there is, and it is also the cheapest (it is the
    /// table's unique key). The absolute-path rule stays as the fallback, which
    /// is the only case it was ever for.
    pub async fn file_id_for(
        &self,
        folder_id: &uuid::Uuid,
        path: &str,
    ) -> Result<Option<uuid::Uuid>, String> {
        let row: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "WITH anchor AS (SELECT abs_path FROM sensei.folders WHERE id = $1),
                  own AS (SELECT id FROM sensei.files
                           WHERE folder_id = $1 AND file_path = $2),
                  anywhere AS (
                    SELECT fi.id
                      FROM sensei.files fi
                      JOIN sensei.folders fo ON fo.id = fi.folder_id
                     WHERE sensei.canonical_path(fo.abs_path || '/' || fi.file_path) =
                           sensei.canonical_path(CASE WHEN sensei.path_is_absolute($2) THEN $2
                                ELSE (SELECT abs_path FROM anchor) || '/' || $2 END))
             SELECT id FROM (
               SELECT id, 0 AS rank FROM own
               UNION ALL
               SELECT id, 1 AS rank FROM anywhere) candidates
              ORDER BY rank
              LIMIT 1",
        )
        .bind(folder_id)
        .bind(path)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("file_id_for({path}): {e}"))?;
        Ok(row.map(|r| r.0))
    }

    /// Record that a parse RAN for this file and succeeded (03 S4).
    ///
    /// This is the only thing that moves a file from `discovered` to `parsed`,
    /// and `sensei.folder_completeness` counts exactly these plus deliberate
    /// skips. Creating the file row is DISCOVERY — the walk saying "this
    /// exists" — and must not be mistaken for a verdict; that conflation is
    /// what made the view report every folder complete before any work ran.
    ///
    /// Clears `skip_reason`/`skip_detail`: a file that previously failed to
    /// parse and now parses is fixed, and leaving the old reason behind would
    /// keep reporting it as broken.
    ///
    /// Returns the number of rows touched, so a caller naming a file that has
    /// no row can tell — 0 means the walk never saw it, which is a pipeline
    /// bug and not something to paper over (R13).
    pub async fn mark_file_parsed(
        &self,
        folder_id: &uuid::Uuid,
        file_path: &str,
    ) -> Result<u64, String> {
        let r = sqlx_core::query::query(
            "UPDATE sensei.files
                SET parsed_at = now(), skip_reason = NULL, skip_detail = NULL,
                    modified_at = now()
              WHERE folder_id = $1 AND file_path = $2",
        )
        .bind(folder_id)
        .bind(file_path)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(r.rows_affected())
    }

    pub async fn get_stale_files(
        &self,
        folder_id: &uuid::Uuid,
        current_files: &[(String, i64)],
    ) -> Result<Vec<String>, String> {
        // Return files where mtime has changed
        let mut stale = Vec::new();
        for (path, mtime) in current_files {
            let row: Option<(i64,)> = sqlx_core::query_as::query_as(
                "SELECT mtime FROM sensei.files WHERE folder_id = $1 AND file_path = $2",
            )
            .bind(folder_id)
            .bind(path)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
            match row {
                None => stale.push(path.clone()), // new file
                Some((old_mtime,)) if old_mtime != *mtime => stale.push(path.clone()),
                _ => {}
            }
        }
        Ok(stale)
    }

    /// The number of indexable files this folder had on disk at its last walk —
    /// the DENOMINATOR for deciding whether the folder is fully indexed.
    ///
    /// `None` means "never walked", which is deliberately NOT zero: zero is a
    /// legitimate value meaning "walked, and it holds no indexable files", i.e.
    /// complete. Collapsing the two would mark every unvisited folder complete.
    pub async fn folder_expected_files(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<Option<i64>, String> {
        let row: Option<(Option<i64>,)> = sqlx_core::query_as::query_as(
            "SELECT (props->>'expected_files')::bigint FROM sensei.folders WHERE id = $1",
        )
        .bind(folder_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("folder_expected_files: {e}"))?;
        Ok(row.and_then(|(v,)| v))
    }

    /// Record the folder's indexable-file count, set by the walk that counted it.
    ///
    /// Folder status is currently decided by the task queue reaching
    /// `DetectCommunities`, which is not dependable — the daily analyzer enqueues
    /// that task UNBLOCKED (`analyzer_scheduler.rs:252`), so it can run against a
    /// partially-indexed folder. Completeness derived from persisted per-file
    /// facts is trustworthy instead, but needs something to count against:
    /// counting only the `files` rows that EXIST is vacuous, because a walk
    /// that died at file 40 of 100 leaves 40 decided rows and 60 with no row.
    ///
    /// Writes a single key with `||`, so the folder's identity props
    /// (label/role/summary/frontmatter) survive. Always overwrites rather than
    /// taking a max: a re-walk that finds FEWER files must lower the bar, or
    /// deleting files would leave the folder permanently short of a denominator
    /// it can never meet.
    pub async fn set_folder_expected_files(
        &self,
        folder_id: &uuid::Uuid,
        expected: i64,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE sensei.folders
                SET props = coalesce(props, '{}'::jsonb)
                           || jsonb_build_object('expected_files', $2::bigint)
              WHERE id = $1",
        )
        .bind(folder_id)
        .bind(expected)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("set_folder_expected_files: {e}"))?;
        Ok(())
    }

    /// Invalidate the per-file gate under a watch root, so the next scan
    /// re-derives the graph instead of skipping unchanged files. Returns rows
    /// invalidated.
    ///
    /// This is what makes a version rescan actually rescan. `plan_reindex`
    /// compares `(rel_path, mtime)` and then a content hash — there is NO
    /// indexer-version component — so a content-identical file is skipped no
    /// matter how much the PRODUCER changed. `version_rescan` enqueued one
    /// `ScanRoot` per root and its doc claimed "the code graph rebuilds under the
    /// new binary", but the fan-out hit that gate and rebuilt nothing: observed
    /// `process_git_folder: OmniRoute — 0 changed files, 9822 unchanged`. Every
    /// measurement of an indexer fix this cycle needed a manual
    /// `DELETE FROM sensei.files` first, which is the same admission.
    ///
    /// INVALIDATED IN PLACE, NEVER DELETED (#36). `nodes.file_id` references
    /// `files(id)` ON DELETE RESTRICT, so deleting the rows was refused on every
    /// root that had been indexed at all — the version never recorded and every
    /// boot retried. Instead the fingerprint is set to one no file on disk can
    /// have (`mtime` -1, empty hash), so the walk re-hashes every file and
    /// `upsert_file_row` sees a content change; and `parsed_at` is cleared, so
    /// `list_unparsed_files` offers every file to a parse task directly. The
    /// row's id, and every node's `file_id`, keep their identity — the same
    /// non-destructive force [`Self::mark_folder_unparsed`] uses.
    ///
    /// Scoped to the root being rescanned and driven only by a binary-version
    /// change, so an ordinary reconcile keeps its cheap stat-only path.
    pub async fn clear_scan_state_for_root(&self, root_id: &uuid::Uuid) -> Result<u64, String> {
        let res = sqlx_core::query::query(
            "UPDATE sensei.files s
                SET mtime = -1, content_hash = '', parsed_at = NULL, modified_at = now()
               FROM sensei.folders f
              WHERE s.folder_id = f.id AND f.root_id = $1",
        )
        .bind(root_id)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("clear_scan_state_for_root: {e}"))?;
        Ok(res.rows_affected())
    }

    /// Drop a folder's scan-state rows — and first its nodes: `nodes.file_id`
    /// references `files(id)` ON DELETE RESTRICT, so deleting files under
    /// live nodes fails (#64; heal_nested_standalone_roots logged and moved
    /// on, leaving stale state). Edges cascade from nodes, so the node
    /// delete needs no edge handling. Heal already deletes nodes before
    /// calling this; folding it in makes the function correct standalone.
    pub async fn delete_scan_state(&self, folder_id: &uuid::Uuid) -> Result<(), String> {
        self.delete_nodes_by_folder(folder_id).await?;
        sqlx_core::query::query("DELETE FROM sensei.files WHERE folder_id = $1")
            .bind(folder_id)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Remove scan state for every file at or under `rel_prefix` (a
    /// folder-relative path like `generated/sub`) inside ONE folder (#87):
    /// nodes first (the #64 RESTRICT reference), then files; edges go with
    /// their nodes. Siblings — including a `generated2` neighbour the
    /// prefix must not swallow — and survivors' community assignments are
    /// untouched. Containment is the ONE rule (`path_is_within` over the
    /// joined absolute path, #39): a Windows folder's backslash relative
    /// paths canonicalise against the prefix instead of slipping past a
    /// hand-written `/` test. Returns file rows removed; idempotent (a
    /// second call reports 0).
    pub async fn delete_scan_state_under(
        &self,
        folder_id: &uuid::Uuid,
        rel_prefix: &str,
    ) -> Result<u64, String> {
        let p = rel_prefix.trim_matches(['/', '\\']);
        if p.is_empty() {
            return Ok(0);
        }
        let folder_abs: Option<(String,)> =
            sqlx_core::query_as::query_as("SELECT abs_path FROM sensei.folders WHERE id = $1")
                .bind(folder_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
        let Some((folder_abs,)) = folder_abs else {
            return Err(format!("delete_scan_state_under: no folder {folder_id}"));
        };
        let abs_prefix =
            format!("{}/{}", folder_abs.trim_end_matches(['/', '\\']), p.replace('\\', "/"));
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        sqlx_core::query::query(
            "DELETE FROM sensei.nodes n USING sensei.files f
               JOIN sensei.folders fo ON fo.id = f.folder_id
              WHERE n.file_id = f.id AND f.folder_id = $1
                AND sensei.path_is_within(fo.abs_path || '/' || f.file_path, $2)",
        )
        .bind(folder_id)
        .bind(&abs_prefix)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        let res = sqlx_core::query::query(
            "DELETE FROM sensei.files f USING sensei.folders fo
              WHERE fo.id = f.folder_id AND f.folder_id = $1
                AND sensei.path_is_within(fo.abs_path || '/' || f.file_path, $2)",
        )
        .bind(folder_id)
        .bind(&abs_prefix)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// Prune scan state for an absolute excluded prefix (#87): every folder
    /// STRICTLY containing `abs_prefix` loses the subtree under it (each
    /// containing folder prunes its own relative view, computed in SQL by
    /// the canonical-substring pattern so Windows forms strip correctly).
    /// A prefix equal to a folder is the whole-folder case —
    /// `prune_repository_root` owns it; this removes nothing for it.
    /// Returns total file rows removed.
    pub async fn prune_excluded_subtree(&self, abs_prefix: &str) -> Result<u64, String> {
        let rows: Vec<(uuid::Uuid, String)> = sqlx_core::query_as::query_as(
            "SELECT f.id,
                    substring(sensei.canonical_path($1)
                              from length(sensei.canonical_path(f.abs_path)) + 2) AS rel
               FROM sensei.folders f
              WHERE sensei.path_is_within($1, f.abs_path)
                AND sensei.canonical_path(f.abs_path) <> sensei.canonical_path($1)",
        )
        .bind(abs_prefix)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let mut total = 0u64;
        for (folder_id, rel) in rows {
            total += self.delete_scan_state_under(&folder_id, &rel).await?;
        }
        Ok(total)
    }

    /// Folders whose `root_id` names a watch root their `abs_path` is not under.
    ///
    /// `folders.root_id` caches a derivable fact, and an unchecked cache of a
    /// derivable fact is how `folders.workspace_id` came to let one repository's
    /// folders name two different workspaces (#210). This is the check that the
    /// cache still agrees with the path.
    ///
    /// ASKS THE CHEAP DIRECTION. The tempting query — "find the longest watch
    /// root prefixing this path, compare" — searches every root for every
    /// folder. That is fine against the live DB's 2 roots and pathological
    /// against a test database that has accumulated 37,000 of them. Checking a
    /// folder against ITS OWN root instead is one indexed join and O(folders),
    /// and it catches the drift that matters: a folder stamped with a root it
    /// does not live under.
    ///
    /// What it deliberately does NOT catch is a folder correctly under root A
    /// while a MORE specific root B also contains it. Nested watch roots are
    /// prevented upstream — `resolve_watch_root` always picks the longest
    /// existing root rather than creating one inside another — so that shape
    /// should not arise, and looking for it is what costs the full search.
    ///
    /// Returns `(abs_path, root_path)` so a report can show the disagreement.
    pub async fn misrooted_folders(&self) -> Result<Vec<(String, String)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT f.abs_path, w.path
               FROM sensei.folders f
               JOIN sensei.folders_to_watch w ON w.id = f.root_id
              WHERE NOT sensei.path_is_within(f.abs_path, w.path)",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    /// Every folder at or under `repo_abs`, as `abs_path -> id`.
    ///
    /// What the manifest pass needs to turn a `link:`/`workspace:` sibling
    /// dependency into a real folder→folder edge: the target is a PATH, and the
    /// edge needs the id of the row at that path.
    pub async fn folder_ids_under(
        &self,
        repo_abs: &str,
    ) -> Result<std::collections::BTreeMap<std::path::PathBuf, uuid::Uuid>, String> {
        let rows: Vec<(String, uuid::Uuid)> = sqlx_core::query_as::query_as(
            "SELECT abs_path, id FROM sensei.folders
              WHERE sensei.path_is_within(abs_path, $1)",
        )
        .bind(repo_abs)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(p, id)| (std::path::PathBuf::from(p), id)).collect())
    }

    /// The files that still need a parse: examined, not deliberately skipped,
    /// and with no parse outcome recorded yet — the `files` lifecycle's
    /// DISCOVERED state (`parsed_at NULL, skip_reason NULL`).
    ///
    /// This is what `ProcessRepoFiles` fans out over once the manifest gate
    /// opens. Reading it back from the table rather than carrying a work list
    /// on the task is what makes the gate IDEMPOTENT: a re-run enqueues only
    /// what is still unparsed, because `parsed_at` advanced for everything the
    /// previous run got through.
    ///
    /// `skip_reason IS NOT NULL` is excluded deliberately, not forgotten — an
    /// unsupported or unparseable file HAS a row so the skip sticks, and
    /// re-enqueueing it every pass is the infinite re-index loop that
    /// fingerprinting the skip exists to prevent.
    /// Mark every file in a folder unparsed, so the next pass re-reads it.
    ///
    /// THE FORCE OVERRIDE. `list_unparsed_files` gates on `parsed_at IS NULL`,
    /// so clearing the column is all "re-index this repository" needs — and it
    /// is the non-destructive way to say it. The alternative, deleting `files`
    /// rows, takes the nodes and edges those files own with it and leaves the
    /// graph emptier than it found it if the scan then fails.
    ///
    /// A SKIPPED FILE IS NOT REOPENED, and needs no clause here to stay that
    /// way. `mark_file_parsed` clears `skip_reason` when it sets `parsed_at`,
    /// so the two states are mutually exclusive: a skipped file has a NULL
    /// `parsed_at` and this UPDATE never touches it. A `skip_reason IS NULL`
    /// guard was written here first and removed once a mutation probe showed
    /// it could not fire — an unreachable condition reads as a rule someone
    /// must preserve.
    ///
    /// Re-offering a skipped file every forced pass would re-derive the same
    /// answer at the same cost anyway; changing a skip rule is a different
    /// operation from rebuilding a graph.
    ///
    /// Returns the row count, because a force that matched nothing should be
    /// visible to its caller rather than looking like success.
    pub async fn mark_folder_unparsed(&self, folder_id: &uuid::Uuid) -> Result<u64, String> {
        let done = sqlx_core::query::query(
            "UPDATE sensei.files SET parsed_at = NULL
              WHERE folder_id = $1 AND parsed_at IS NOT NULL",
        )
        .bind(folder_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(done.rows_affected())
    }

    pub async fn list_unparsed_files(&self, folder_id: &uuid::Uuid) -> Result<Vec<String>, String> {
        let rows: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT file_path FROM sensei.files
              WHERE folder_id = $1 AND skip_reason IS NULL AND parsed_at IS NULL
              ORDER BY file_path",
        )
        .bind(folder_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(p,)| p).collect())
    }

    /// All scan-state fingerprints for a folder as `(file_path, mtime,
    /// content_hash)`. Loaded once per scan so the indexer can run the two-tier
    /// change-detection (cheap mtime gate → content-hash gate) entirely in
    /// memory instead of N per-file queries. The `content_hash` lets a re-scan
    /// short-circuit a *touched-but-identical* file (mtime drifted, bytes same)
    /// without reindexing it. See [`sensei_indexer::scan_logic::plan_reindex`].
    pub async fn list_scan_state_full(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<Vec<(String, i64, String)>, String> {
        let rows: Vec<(String, i64, String)> = sqlx_core::query_as::query_as(
            "SELECT file_path, mtime, content_hash FROM sensei.files WHERE folder_id = $1",
        )
        .bind(folder_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// All scan-state fingerprints for a folder as `(file_path, mtime)`. A thin
    /// projection over [`Self::list_scan_state_full`] for callers that only need
    /// the mtime (removed-file diff, tests).
    pub async fn list_scan_state(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<Vec<(String, i64)>, String> {
        Ok(self
            .list_scan_state_full(folder_id)
            .await?
            .into_iter()
            .map(|(p, m, _)| (p, m))
            .collect())
    }

    /// Drop a single file's scan-state row (used when a file no longer exists on
    /// disk, e.g. it was deleted or removed by a branch switch).
    /// Drop one file's scan-state row. Same RESTRICT reference as
    /// [`Self::delete_scan_state`]: the file's nodes go first (#64) —
    /// prune paths call this for vanished files that still hold nodes.
    pub async fn delete_scan_state_file(
        &self,
        folder_id: &uuid::Uuid,
        file_path: &str,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "DELETE FROM sensei.nodes WHERE file_id IN \
             (SELECT id FROM sensei.files WHERE folder_id = $1 AND file_path = $2)",
        )
        .bind(folder_id)
        .bind(file_path)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        sqlx_core::query::query("DELETE FROM sensei.files WHERE folder_id = $1 AND file_path = $2")
            .bind(folder_id)
            .bind(file_path)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ── Services ─────────────────────────────────────────────────────

    /// Nearest-ancestor folder for an absolute path: the folder whose `abs_path`
    /// is the path itself or its closest parent. Attributes a hook event (which
    /// carries a `cwd`) to the indexed folder it ran in. `None` when uncovered.
    /// Containment is `sensei.path_is_within`, so a Windows cwd matches
    /// whatever its separator or drive-letter case (#34).
    pub async fn find_folder_for_path(
        &self,
        path: &str,
    ) -> Result<Option<(uuid::Uuid, Option<uuid::Uuid>)>, String> {
        // Nearest ancestor over current abs_paths AND former paths (aliases), so a
        // hook cwd recorded under an old path (pre-rename) still attributes to the
        // current folder. A live abs_path and an alias of equal length tie-break to
        // the live folder (abs_path row sorts first).
        let row: Option<(uuid::Uuid, Option<uuid::Uuid>)> = sqlx_core::query_as::query_as(
            // `workspace_id` is the SOLE member of the folder's resolved set, or
            // NULL when its repository serves more than one workspace — the same
            // rule every migrated view applies. A session cannot be attributed
            // to one of two equally-true workspaces, so it is attributed to
            // neither and the repository carries it instead.
            "SELECT id, sensei.sole_workspace_of(id) FROM (
                 SELECT id, abs_path AS p, 1 AS live FROM sensei.folders
                 UNION ALL
                 SELECT f.id, a.alias_abs_path AS p, 0 AS live
                   FROM sensei.folder_path_aliases a
                   JOIN sensei.folders f ON f.id = a.folder_id
             ) c
             WHERE sensei.path_is_within($1, c.p)
             ORDER BY length(c.p) DESC, c.live DESC
             LIMIT 1",
        )
        .bind(path)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row)
    }

    /// Resolve a filesystem path to its owning INDEXED REPO ROOT — the nearest
    /// `git`/`standalone`/`subtree` ancestor folder — returning `(abs_path,
    /// workspace_id)`. The file watcher uses this to enqueue incremental tasks
    /// against the correct repo (a change in `~/Dev/kavach/src/x.ts` resolves to
    /// the kavach repo root), exactly as the full scan shapes ProcessFile.
    /// Structural subdirs (workspace_member / folder) are skipped so the one-owner
    /// repo root wins. `None` when the path is under no indexed repo.
    pub async fn repo_root_for_path(
        &self,
        path: &str,
    ) -> Result<Option<(String, Option<uuid::Uuid>)>, String> {
        let row: Option<(String, Option<uuid::Uuid>)> = sqlx_core::query_as::query_as(
            // `sole_workspace_of` rather than a join: a repository shared by two
            // workspaces has no single answer, and this returns ONE row. NULL is
            // the honest value there, and the same one an unattributed folder
            // gives — both mean "no workspace resolves for this path".
            "SELECT f.abs_path, sensei.sole_workspace_of(f.id) FROM sensei.folders f
              WHERE f.kind IN ('git','standalone','subtree')
                AND sensei.path_is_within($1, f.abs_path)
              ORDER BY length(f.abs_path) DESC
              LIMIT 1",
        )
        .bind(path)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row)
    }

    /// Resolve `(folder_id, workspace_id)` for a repo path — the importer's
    /// workspace mapping from a transcript's cwd. Matches the folder whose current
    /// `abs_path` is the path, OR (fallback) whose `folder_path_aliases` includes it
    /// — so a transcript recorded under an OLD path (before a rename/move) still
    /// resolves to the current folder + workspace. A live abs_path match wins over an
    /// alias. None if the path isn't a tracked folder or a known former path.
    pub async fn get_folder_ids_by_path(
        &self,
        abs_path: &str,
    ) -> Result<Option<(uuid::Uuid, Option<uuid::Uuid>)>, String> {
        let row: Option<(uuid::Uuid, Option<uuid::Uuid>)> = sqlx_core::query_as::query_as(
            "SELECT f.id, sensei.sole_workspace_of(f.id) FROM sensei.folders f
             WHERE f.abs_path = $1
                OR f.id = (SELECT folder_id FROM sensei.folder_path_aliases WHERE alias_abs_path = $1)
             ORDER BY (f.abs_path = $1) DESC
             LIMIT 1"
        ).bind(abs_path).fetch_optional(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row)
    }

    /// THE shared repo-anchor mapper (spec 2026-08-18): resolve an absolute path to its
    /// owning repo via the canonical `sensei.repo_anchor_for` SQL function — the ONE
    /// implementation, shared by hook attribution, transcript import, cold-start
    /// synthesis, orphan repair, and the file watcher, so per-event attribution and
    /// batch backfills can never diverge. Nearest repo-kind ancestor (git/subtree/
    /// standalone-workspace-root; monorepo members roll up to the git root), alias-aware,
    /// deepest+live wins. `None` for a path under no tracked repo (a container dir, an
    /// untracked repo, or a foreign cwd) — the caller decides the unattached policy; it
    /// never fabricates a repo. Retires find_folder_for_path / repo_root_for_path /
    /// get_folder_ids_by_path for attribution.
    pub async fn resolve_repo_anchor(&self, abs_path: &str) -> Result<Option<RepoAnchor>, String> {
        let row: Option<(uuid::Uuid, Option<uuid::Uuid>, String, String)> =
            sqlx_core::query_as::query_as(
                "SELECT repo_folder_id, workspace_id, repo_abs_path, matched_via \
                 FROM sensei.repo_anchor_for($1)",
            )
            .bind(abs_path)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(row.map(|(repo_folder_id, workspace_id, repo_abs_path, matched_via)| RepoAnchor {
            repo_folder_id,
            workspace_id,
            repo_abs_path,
            matched_via,
        }))
    }

    /// Register a former absolute path for a folder (`folder_path_aliases`), so a
    /// transcript/hook cwd recorded at the old path still resolves to this folder +
    /// its workspace after a rename/move. Idempotent (re-registering an alias updates
    /// its reason). `reason` is `rename` (explicit) or `detected` (git-remote match).
    pub async fn add_folder_path_alias(
        &self,
        alias_abs_path: &str,
        folder_id: &uuid::Uuid,
        reason: &str,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "INSERT INTO sensei.folder_path_aliases (alias_abs_path, folder_id, reason)
             VALUES ($1, $2, $3)
             ON CONFLICT (alias_abs_path) DO UPDATE SET folder_id = EXCLUDED.folder_id, reason = EXCLUDED.reason",
        )
        .bind(alias_abs_path)
        .bind(folder_id)
        .bind(reason)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ── Metrics: value store + active registry (Phase 3) ──────────────────

    /// Resolve an absolute folder path to its `(folder_id, workspace_id)` for
    /// workspace-scoped metric attribution. Thin wrapper over
    /// [`Self::get_folder_ids_by_path`] (matches `folders.abs_path`, then falls
    /// back to a `folder_path_aliases.alias_abs_path`) that additionally REQUIRES a
    /// workspace: a folder not yet attached to a workspace can't own a workspace-scoped
    /// metric, so it resolves to `None` — an honest miss, never a fabricated
    /// workspace id. Reuses the shared resolver rather than duplicating the
    /// folders/alias SQL.
    pub async fn resolve_folder_by_path(
        &self,
        folder_path: &str,
    ) -> Result<Option<(uuid::Uuid, uuid::Uuid)>, String> {
        Ok(self
            .get_folder_ids_by_path(folder_path)
            .await?
            .and_then(|(folder_id, workspace_id)| workspace_id.map(|p| (folder_id, p))))
    }

    /// A folder's repository, or `None` when it carries none.
    ///
    /// `None` is a real answer, not a miss to paper over: `folders.repository_id`
    /// is nullable, and a caller that needs a repository must decide what to do
    /// without one rather than be handed a substitute.
    pub async fn repository_id_for_folder(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<Option<uuid::Uuid>, String> {
        let row: Option<(Option<uuid::Uuid>,)> =
            sqlx_core::query_as::query_as("SELECT repository_id FROM sensei.folders WHERE id = $1")
                .bind(folder_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
        Ok(row.and_then(|(rid,)| rid))
    }

    /// Link a REPOSITORY to a namespace it belongs to. Idempotent.
    ///
    /// Keyed on the repository, not on a folder: a namespace states a fact
    /// about the checkout ("this repo uses svelte"), and keying it on a
    /// directory let two clones of one repository disagree about which rules
    /// governed them. Never pass a `workspace`-scope namespace — workspace
    /// membership is `repositories_in_workspaces`, and a second writer for it is
    /// what this grain exists to prevent.
    pub async fn link_repository_namespace(
        &self,
        repository_id: &uuid::Uuid,
        namespace_id: &uuid::Uuid,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "INSERT INTO sensei.repository_namespaces(repository_id, namespace_id)
             VALUES($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(repository_id)
        .bind(namespace_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Merge icon metadata onto a folder (icons column is jsonb {emoji,devicon,custom}).
    pub async fn set_folder_icons(
        &self,
        folder_id: &uuid::Uuid,
        icons: &serde_json::Value,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE sensei.folders SET icons = icons || $2, modified_at = now() WHERE id = $1",
        )
        .bind(folder_id)
        .bind(icons)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// The workspace a folder belongs to, or `None` (unattributed folder).
    pub async fn folder_workspace_id(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<Option<uuid::Uuid>, String> {
        let row: Option<(Option<uuid::Uuid>,)> = sqlx_core::query_as::query_as(
            "SELECT sensei.sole_workspace_of(id) FROM sensei.folders WHERE id = $1",
        )
        .bind(folder_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.and_then(|(pid,)| pid))
    }

    /// The pending set of a scope: files in `folder_ids` discovered but with no
    /// parse outcome yet (not skipped), united with `extra` (paths the queue and
    /// the watcher hold). How many, each counted once, and the first `limit`
    /// paths, sorted.
    pub async fn pending_files_in_scope(
        &self,
        folder_ids: &[uuid::Uuid],
        extra: &[String],
        limit: i64,
    ) -> Result<(i64, Vec<String>), String> {
        let rows: Vec<(i64, String)> = sqlx_core::query_as::query_as(
            "WITH pending AS (
                 SELECT f.abs_path || '/' || fi.file_path AS path
                   FROM sensei.files fi
                   JOIN sensei.folders f ON f.id = fi.folder_id
                  WHERE fi.folder_id = ANY($1)
                    AND fi.parsed_at IS NULL AND fi.skip_reason IS NULL
                 UNION
                 SELECT unnest($2::text[])
             )
             SELECT count(*) OVER (), path FROM pending ORDER BY path LIMIT $3",
        )
        .bind(folder_ids)
        .bind(extra)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("unparsed_files_in_scope: {e}"))?;
        let count = rows.first().map_or(0, |(n, _)| *n);
        Ok((count, rows.into_iter().map(|(_, p)| p).collect()))
    }

    /// The checkout roots (git or standalone folders) among `folder_ids`.
    pub async fn checkout_roots(&self, folder_ids: &[uuid::Uuid]) -> Result<Vec<String>, String> {
        let rows: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT abs_path FROM sensei.folders
              WHERE id = ANY($1)
                AND kind IN ('git'::sensei.folder_kind, 'standalone'::sensei.folder_kind)
              ORDER BY abs_path",
        )
        .bind(folder_ids)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("checkout_roots: {e}"))?;
        Ok(rows.into_iter().map(|(p,)| p).collect())
    }

    /// Files with a parse outcome in `folder_ids`, and when the latest file was
    /// examined.
    pub async fn scope_index_summary(
        &self,
        folder_ids: &[uuid::Uuid],
    ) -> Result<(i64, Option<chrono::DateTime<chrono::Utc>>), String> {
        sqlx_core::query_as::query_as(
            "SELECT count(*) FILTER (WHERE parsed_at IS NOT NULL), max(indexed_at)
               FROM sensei.files WHERE folder_id = ANY($1)",
        )
        .bind(folder_ids)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| format!("scope_index_summary: {e}"))
    }

    /// Where each of `node_ids` lives: its checkout root, branch, absolute file
    /// and indexed mtime. Ids with no file are absent.
    pub async fn node_provenance(
        &self,
        node_ids: &[uuid::Uuid],
    ) -> Result<
        std::collections::HashMap<
            uuid::Uuid,
            sensei_model::model::code_read::provenance::Provenance,
        >,
        String,
    > {
        type Row = (uuid::Uuid, String, Option<String>, String, i64);
        // The checkout is the deepest git (or standalone) folder at or above the
        // file's folder — the one that carries the branch.
        let rows: Vec<Row> = sqlx_core::query_as::query_as(
            "SELECT n.id, r.abs_path, r.branch, f.abs_path || '/' || fi.file_path, fi.mtime
               FROM sensei.nodes n
               JOIN sensei.files fi ON fi.id = n.file_id
               JOIN sensei.folders f ON f.id = fi.folder_id
               JOIN LATERAL (
                    SELECT abs_path, branch FROM sensei.folders r
                     WHERE r.kind IN ('git'::sensei.folder_kind, 'standalone'::sensei.folder_kind)
                       AND (sensei.path_is_within(f.abs_path, r.abs_path))
                     ORDER BY length(r.abs_path) DESC LIMIT 1
               ) r ON true
              WHERE n.id = ANY($1)",
        )
        .bind(node_ids)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("node_provenance: {e}"))?;
        Ok(rows
            .into_iter()
            .map(|(id, checkout, branch, file, indexed_mtime)| {
                (
                    id,
                    sensei_model::model::code_read::provenance::Provenance {
                        checkout,
                        branch,
                        file,
                        indexed_mtime,
                    },
                )
            })
            .collect())
    }

    /// The registered checkout (a repo-root folder) at `abs_path`: its id and branch.
    pub async fn checkout_folder_by_path(
        &self,
        abs_path: &str,
    ) -> Result<Option<(uuid::Uuid, Option<String>)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT id, branch FROM sensei.folders
              WHERE abs_path = $1 AND kind <> 'folder'::sensei.folder_kind
              ORDER BY modified_at DESC LIMIT 1",
        )
        .bind(abs_path)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("checkout_folder_by_path: {e}"))
    }

    /// The checkouts (main and linked) that share a repository store with any
    /// of `folder_ids`, each with its branch, sorted by path.
    pub async fn sibling_checkouts(
        &self,
        folder_ids: &[uuid::Uuid],
    ) -> Result<Vec<(String, Option<String>)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT abs_path, branch FROM sensei.folders
              WHERE git_common_dir IN (
                  SELECT git_common_dir FROM sensei.folders
                   WHERE id = ANY($1) AND git_common_dir IS NOT NULL)
              ORDER BY abs_path",
        )
        .bind(folder_ids)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("sibling_checkouts: {e}"))
    }

    /// The main checkout of the repository store at `common_dir`: its id,
    /// abs_path and branch. `None` when that checkout is not registered.
    pub async fn main_checkout_of_store(
        &self,
        common_dir: &str,
    ) -> Result<Option<(uuid::Uuid, String, Option<String>)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT id, abs_path, branch FROM sensei.folders
              WHERE git_common_dir = $1 AND sensei.canonical_path(git_common_dir) = sensei.canonical_path(abs_path) || '/.git'
              ORDER BY modified_at DESC LIMIT 1",
        )
        .bind(common_dir)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("main_checkout_of_store: {e}"))
    }

    /// The root folder of the linked worktree at `abs_path`, when it is one
    /// whose main checkout is indexed (`sensei.linked_worktree_folders`).
    pub async fn linked_worktree_by_path(
        &self,
        abs_path: &str,
    ) -> Result<Option<uuid::Uuid>, String> {
        let row: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT DISTINCT l.worktree_id
               FROM sensei.linked_worktree_folders l
               JOIN sensei.folders w ON w.id = l.worktree_id
              WHERE w.abs_path = $1",
        )
        .bind(abs_path)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("linked_worktree_by_path: {e}"))?;
        Ok(row.map(|(id,)| id))
    }

    /// Every folder of the linked worktree rooted at `worktree_id`, root included.
    /// Empty when `worktree_id` is not a linked worktree root.
    pub async fn linked_worktree_folder_ids(
        &self,
        worktree_id: &uuid::Uuid,
    ) -> Result<Vec<uuid::Uuid>, String> {
        let rows: Vec<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT folder_id FROM sensei.linked_worktree_folders WHERE worktree_id = $1",
        )
        .bind(worktree_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("linked_worktree_folder_ids: {e}"))?;
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }

    /// Resolve a scope identifier (workspace name, workspace UUID, or folder name)
    /// to the set of folder ids to query.  A workspace expands to ALL its folders
    /// (children included).  A bare folder name that has a workspace expands to
    /// that workspace's folders; a folder with no workspace falls back to just
    /// itself.  Returns an empty Vec if nothing matches.
    ///
    /// Resolution order:
    ///   0. `ident` is the abs_path of a linked worktree → that worktree's folders.
    ///   1. `ident` matches a workspace by name → all that workspace's folder ids.
    ///   2. `ident` is a valid UUID + workspace with that id exists → its folders.
    ///   3. `ident` matches a repo/folder by name → if folder has a workspace_id,
    ///      return that workspace's folders; else return `[folder.id]`.
    ///   4. No match → empty Vec.
    ///
    /// Note: a bare child-folder name (kind='folder') is not resolvable here —
    /// `get_repo_by_name` only matches git/subtree/standalone roots — so it falls
    /// through to the empty Vec. Callers pass a workspace name/UUID or a repo name.
    pub async fn scope_folder_ids(&self, ident: &str) -> Result<Vec<uuid::Uuid>, String> {
        // (0) A linked worktree, named by its path: that worktree alone.
        if std::path::Path::new(ident).is_absolute()
            && let Some(wt) = self.linked_worktree_by_path(ident).await?
        {
            return self.linked_worktree_folder_ids(&wt).await;
        }

        // (1) Try workspace name lookup first.
        if let Some(proj) = self.get_workspace_by_name(ident).await? {
            let pid = sensei_model::util::json_uuid(&proj["id"]).ok_or_else(|| {
                format!("scope_folder_ids: workspace row missing id for '{}'", ident)
            })?;
            return self.folder_ids_for_workspace(&pid).await;
        }

        // (2) Try parsing ident as a UUID and look up the workspace directly.
        if let Ok(uid) = uuid::Uuid::parse_str(ident)
            && self.get_workspace(&uid).await?.is_some()
        {
            return self.folder_ids_for_workspace(&uid).await;
        }

        // (3) Try folder/repo lookup by name.
        if let Some(folder) = self.get_repo_by_name(ident).await? {
            let fid = sensei_model::util::json_uuid(&folder["id"]).ok_or_else(|| {
                format!("scope_folder_ids: folder row missing id for '{}'", ident)
            })?;
            // A linked worktree named by its folder name: that worktree alone.
            let worktree = self.linked_worktree_folder_ids(&fid).await?;
            if !worktree.is_empty() {
                return Ok(worktree);
            }
            if let Some(pid) = sensei_model::util::json_uuid(&folder["workspace_id"]) {
                return self.folder_ids_for_workspace(&pid).await;
            }
            return Ok(vec![fid]);
        }

        // (4) No match.
        Ok(vec![])
    }

    /// Repo-root abs_paths (git / subtree / standalone folders) among the given
    /// scope folder ids — the directories a content grep should walk. Distinct
    /// and path-ordered for determinism. Structural (workspace_member / doc /
    /// component / hook) folders are excluded so we walk repo roots, not subdirs.
    pub async fn scope_repo_roots(&self, ids: &[uuid::Uuid]) -> Result<Vec<String>, String> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let rows: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT DISTINCT abs_path FROM sensei.folders
             WHERE id = ANY($1)
               AND kind IN ('git'::sensei.folder_kind, 'subtree'::sensei.folder_kind, 'standalone'::sensei.folder_kind)
             ORDER BY abs_path",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(p,)| p).collect())
    }

    // ── Workspace-scoped query variants (#60) ───────────────────────────

    /// Folder rows for a set of folder ids (7.2) — the structural skeleton of the
    /// `/tree` endpoint: `kind`/`role`/`parent_id` drive the folder hierarchy
    /// (repo root → sub-workspaces/subtrees → subfolders) that the node subtrees
    /// hang off.
    pub async fn get_folders_scoped(
        &self,
        folder_ids: &[uuid::Uuid],
    ) -> Result<Vec<serde_json::Value>, String> {
        if folder_ids.is_empty() {
            return Ok(vec![]);
        }
        let rows: Vec<(uuid::Uuid, String, Option<String>, String, String, Option<uuid::Uuid>)> =
            sqlx_core::query_as::query_as(
                "SELECT id, kind::text, role::text, name, abs_path, parent_id FROM sensei.folders
              WHERE id = ANY($1) ORDER BY abs_path",
            )
            .bind(folder_ids)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(id, kind, role, name, abs_path, parent_id)| {
            serde_json::json!({ "id": id, "kind": kind, "role": role, "name": name, "abs_path": abs_path, "parent_id": parent_id })
        }).collect())
    }
}
