use super::*;

#[allow(dead_code, clippy::type_complexity)]
impl PgStore {
    /// Link one canonical repository into a workspace (#19 1.3 team
    /// connect). Idempotent: `true` only when the junction row is new.
    /// `source` is check-constrained by the DDL to `scan`/`manual` —
    /// a user-confirmed connect is `manual`.
    pub async fn link_repository_to_workspace(
        &self,
        workspace_id: &uuid::Uuid,
        repository_id: &uuid::Uuid,
        source: &str,
    ) -> Result<bool, String> {
        let r = sqlx_core::query::query(
            "INSERT INTO sensei.repositories_in_workspaces (workspace_id, repository_id, source) \
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(workspace_id)
        .bind(repository_id)
        .bind(source)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(r.rows_affected() > 0)
    }

    /// Remove one repository from a workspace (#19 phase 2.1): deletes the
    /// junction row only — the repository, its folders and other
    /// workspaces' claims are untouched. `true` when a row was removed;
    /// an empty workspace left behind is the pruner's business, not
    /// unlink's (a just-emptied workspace may be about to gain members).
    pub async fn unlink_repository_from_workspace(
        &self,
        workspace_id: &uuid::Uuid,
        repository_id: &uuid::Uuid,
    ) -> Result<bool, String> {
        let r = sqlx_core::query::query(
            "DELETE FROM sensei.repositories_in_workspaces \
              WHERE workspace_id = $1 AND repository_id = $2",
        )
        .bind(workspace_id)
        .bind(repository_id)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(r.rows_affected() > 0)
    }

    /// The MANUAL workspace stored for the repository at `abs_path`, if
    /// any (#19 2.1 precedence, corrected): a hand placement outranks
    /// every hint the scan derives from disk, but a SCAN-derived row does
    /// not — it must yield when the repo's own declaration changes
    /// (the #14 README flip), or the first scan's guess sticks forever.
    /// `None` when no manual row exists — scan-derived grouping applies.
    pub async fn manual_workspace_for_repository_path(
        &self,
        abs_path: &str,
    ) -> Result<Option<uuid::Uuid>, String> {
        sqlx_core::query_scalar::query_scalar(
            "SELECT w.id FROM sensei.folders f \
               JOIN sensei.repositories_in_workspaces j ON j.repository_id = f.repository_id \
               JOIN sensei.workspaces w ON w.id = j.workspace_id \
              WHERE f.abs_path = $1 AND f.repository_id IS NOT NULL AND j.source = 'manual' \
              LIMIT 1",
        )
        .bind(abs_path)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    /// The workspace a repository at `abs_path` is STORED as belonging to
    /// (#19 phase 2.1 precedence): the junction row for the folder's
    /// canonical repository, preferring a folder-bearing workspace when a
    /// repository serves several (the phantom-avoidance rule
    /// `get_or_create_workspace_by_name` documents). `None` when the
    /// folder/repo is unknown or unlinked — scan-derived grouping applies.
    pub async fn workspace_for_repository_path(
        &self,
        abs_path: &str,
    ) -> Result<Option<uuid::Uuid>, String> {
        sqlx_core::query_scalar::query_scalar(
            "SELECT w.id FROM sensei.folders f \
               JOIN sensei.repositories_in_workspaces j ON j.repository_id = f.repository_id \
               JOIN sensei.workspaces w ON w.id = j.workspace_id \
              WHERE f.abs_path = $1 AND f.repository_id IS NOT NULL \
              ORDER BY EXISTS ( \
                SELECT 1 FROM sensei.folders f2 \
                  JOIN sensei.repositories_in_workspaces j2 \
                    ON j2.repository_id = f2.repository_id \
                 WHERE j2.workspace_id = w.id) DESC \
              LIMIT 1",
        )
        .bind(abs_path)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    pub async fn create_workspace(
        &self,
        name: &str,
        description: Option<&str>,
        client: Option<&str>,
    ) -> Result<uuid::Uuid, String> {
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.workspaces(name, description, client) VALUES($1, $2, $3) RETURNING id"
        ).bind(name).bind(description).bind(client)
            .fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Race-safe get-or-create of a workspace by name — the scan-time assignment
    /// path ([`crate::tasks::handlers::process_git_folder`]) calls this instead
    /// of a bare SELECT-then-INSERT. That earlier pattern raced across the
    /// concurrent scan workers: two folders resolving to the same workspace name
    /// both saw "no such workspace" and both called [`Self::create_workspace`],
    /// minting a second same-name row — the 0-folder "phantom" workspace that then
    /// made name resolution ambiguous.
    ///
    /// A transaction-scoped advisory lock keyed on the name serializes only
    /// concurrent creators of the SAME name (distinct names hash to distinct
    /// keys and never contend), closing the select-then-insert window WITHOUT a
    /// `UNIQUE(name)` constraint — which would be wrong, since two DIFFERENT
    /// repos may legitimately share a name (a workspace's identity is its folder
    /// path, not its name).
    ///
    /// When the name already has rows, the folder-bearing one is preferred, so a
    /// pre-existing phantom is never adopted over the real workspace (the phantom
    /// is pruned separately by [`Self::heal_duplicate_name_workspaces`]). Returns
    /// `(id, created)`; `created` is true only when a new row was minted, letting
    /// the caller emit its `workspace_add` event exactly once.
    pub async fn get_or_create_workspace_by_name(
        &self,
        name: &str,
    ) -> Result<(uuid::Uuid, bool), String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        // Serialize concurrent creators of this exact name. The lock is
        // transaction-scoped (auto-released on commit/rollback); hashtext maps
        // the name into the advisory key space.
        sqlx_core::query::query("SELECT pg_advisory_xact_lock(hashtext($1)::int8)")
            .bind(name)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;

        // Prefer the folder-bearing row so a not-yet-healed phantom is never
        // adopted over the real workspace; `id` is the stable tiebreak.
        let existing: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT p.id FROM sensei.workspaces p
              WHERE p.name = $1
              ORDER BY (SELECT count(*) FROM sensei.folder_workspaces fp WHERE fp.workspace_id = p.id) DESC, p.id
              LIMIT 1",
        )
        .bind(name)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        if let Some((id,)) = existing {
            tx.commit().await.map_err(|e| e.to_string())?;
            return Ok((id, false));
        }

        let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.workspaces(name) VALUES($1) RETURNING id",
        )
        .bind(name)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok((id, true))
    }

    /// Nesting-aware get-or-create for the scan's DEFAULT (folder-name) path
    /// (#541): a same-name workspace is reused ONLY when one of its anchors
    /// nests with `repo_abs_path` (either direction, incl. equality — a
    /// re-scan always reuses its own workspace). Otherwise a DISTINCT row is
    /// minted under the same name: a workspace's identity is its folder path,
    /// not its name (see [`Self::heal_duplicate_name_workspaces`], which
    /// deliberately leaves two folder-bearing same-name workspaces alone).
    ///
    /// The explicit frontmatter path does NOT come here — a README
    /// `workspace:` declaration is opt-in grouping and reuses by name
    /// unconditionally, as does a subtree inheriting its parent's workspace
    /// (see the scan's `resolve_workspace`).
    ///
    /// Race behaviour mirrors [`Self::get_or_create_workspace_by_name`]: the
    /// advisory lock on the name serializes concurrent minters. Two workers
    /// first-scanning two same-named non-nested repos both mint — correct,
    /// each repo joins the row it minted. (A same-repo concurrent re-scan
    /// landing between another worker's mint and link could mint a second row
    /// the repo then also joins; that needs one repo scanned twice
    /// concurrently with an unlucky interleave, and the dual membership is
    /// union-harmless.)
    ///
    /// Returns `(id, created)` like the by-name primitive.
    pub async fn get_or_create_workspace_for_repo(
        &self,
        name: &str,
        repo_abs_path: &str,
    ) -> Result<(uuid::Uuid, bool), String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        sqlx_core::query::query("SELECT pg_advisory_xact_lock(hashtext($1)::int8)")
            .bind(name)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;

        // The same-name workspace (if any) whose anchors the new path nests
        // with — `id` is the stable tiebreak when several nest (converging
        // nested paths, e.g. a subtree scanned before its parent).
        let existing: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT w.id FROM sensei.workspaces w
              WHERE w.name = $1
                AND EXISTS (
                  SELECT 1 FROM sensei.folders f
                  JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id
                 WHERE fp.workspace_id = w.id
                   AND f.kind::text NOT IN ('folder', 'module')
                   AND (sensei.path_is_within($2, f.abs_path)
                        OR sensei.path_is_below(f.abs_path, $2))
                )
              ORDER BY w.id
              LIMIT 1",
        )
        .bind(name)
        .bind(repo_abs_path)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        if let Some((id,)) = existing {
            tx.commit().await.map_err(|e| e.to_string())?;
            return Ok((id, false));
        }

        let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.workspaces(name) VALUES($1) RETURNING id",
        )
        .bind(name)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok((id, true))
    }

    /// Update a workspace's derived identity props (from README frontmatter or
    /// best-guess). Only overwrites description/client when provided; replaces
    /// stack only when a non-empty stack is given; unions tags.
    pub async fn set_workspace_identity(
        &self,
        id: &uuid::Uuid,
        identity: &WorkspaceIdentity<'_>,
    ) -> Result<(), String> {
        let &WorkspaceIdentity { description, client, stack, tags } = identity;
        let stack_json = serde_json::json!(stack);
        let tags_vec: Vec<String> = tags.to_vec();
        sqlx_core::query::query(
            "UPDATE sensei.workspaces
                SET description = COALESCE($2, description),
                    client      = COALESCE($3, client),
                    stack       = CASE WHEN jsonb_array_length($4) > 0 THEN $4 ELSE stack END,
                    tags        = array(SELECT DISTINCT unnest(tags || $5)),
                    modified_at = now()
              WHERE id = $1",
        )
        .bind(id)
        .bind(description)
        .bind(client)
        .bind(&stack_json)
        .bind(&tags_vec)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Overwrite a workspace's `icon` jsonb with a deterministically inferred icon
    /// ([[pipeline/workspace-icon]]). The caller guards against clobbering an
    /// author choice; this setter just persists the value.
    pub async fn set_workspace_icon(
        &self,
        id: &uuid::Uuid,
        icon: &serde_json::Value,
    ) -> Result<(), String> {
        sqlx_core::query::query(
            "UPDATE sensei.workspaces SET icon = $2, modified_at = now() WHERE id = $1",
        )
        .bind(id)
        .bind(icon)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// The repository's own namespace on the `repository` rung, made on first use
    /// and bound to it (`sensei.repository_namespace`, #318 R6): slugged by its
    /// repo_key, or its id when it has no remote. Errors for an unknown repository.
    pub async fn repository_namespace(
        &self,
        repository_id: &uuid::Uuid,
    ) -> Result<uuid::Uuid, String> {
        let (id,): (uuid::Uuid,) =
            sqlx_core::query_as::query_as("SELECT sensei.repository_namespace($1)")
                .bind(repository_id)
                .fetch_one(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// A stack detected on a repository adopts its `stack:<slug>` pack at the
    /// repository's own namespace (`sensei.adopt_stack_pack`, #318 R6, D29/D33):
    /// a stack is a pack applied at a level, not a level. Additive and
    /// idempotent; returns the pack's id. The same function converted the retired
    /// `technology` rung on upgrade, so detection and the upgrade cannot disagree.
    pub async fn adopt_stack_pack(
        &self,
        repository_id: &uuid::Uuid,
        stack_slug: &str,
        stack_name: &str,
    ) -> Result<uuid::Uuid, String> {
        let (id,): (uuid::Uuid,) =
            sqlx_core::query_as::query_as("SELECT sensei.adopt_stack_pack($1, $2, $3)")
                .bind(repository_id)
                .bind(stack_slug)
                .bind(stack_name)
                .fetch_one(&self.pool)
                .await
                .map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// Get-or-create a namespace instance by (scope_key, slug). Returns its id.
    pub async fn upsert_namespace(
        &self,
        scope_key: &str,
        name: &str,
        slug: &str,
    ) -> Result<uuid::Uuid, String> {
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.namespaces(scope_key, name, slug)
             VALUES($1, $2, $3)
             ON CONFLICT (scope_key, slug) DO UPDATE SET name = EXCLUDED.name, modified_at = now()
             RETURNING id",
        )
        .bind(scope_key)
        .bind(name)
        .bind(slug)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.0)
    }

    /// Self-healing reconcile: tag discovery workspaces with no member folders as
    /// `orphaned` (for the user to resolve), and clear the tag from any that
    /// regained folders. Never deletes. Returns rows changed.
    pub async fn mark_orphaned_workspaces(&self) -> Result<u64, String> {
        let res = sqlx_core::query::query(
            "UPDATE sensei.workspaces p
                SET tags = CASE
                      WHEN NOT EXISTS (SELECT 1 FROM sensei.folder_workspaces fp WHERE fp.workspace_id = p.id)
                        THEN array(SELECT DISTINCT unnest(p.tags || ARRAY['orphaned']))
                      ELSE array_remove(p.tags, 'orphaned')
                    END,
                    modified_at = now()
              WHERE p.maturity = 'discovery'
                AND ((NOT EXISTS (SELECT 1 FROM sensei.folder_workspaces fp WHERE fp.workspace_id = p.id))
                     <> ('orphaned' = ANY(p.tags)))",
        )
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    /// Self-healing reconcile: DELETE `discovery` workspaces that hold nothing — no
    /// folders, no sessions, no learned artifacts (recommendations / memories).
    /// These are phantom rows left when a promoted crate/subfolder was later
    /// reconciled away (pre-#101 residue: names like `logger`, `senseid`,
    /// `gateway-embedded`). `mark_orphaned_workspaces` only tags them; this removes
    /// the provably-empty ones so they never reach the UI. A workspace mid-scan has
    /// its git/standalone folder already, so it never matches.
    ///
    /// `grace_secs` guards `modified_at`: scan reconcile passes 60 so a workspace
    /// just created but whose folder is still being attached in a concurrent step
    /// isn't deleted mid-population (also fixes a shared-test-DB FK race). A
    /// *deliberate* caller — the exclusion handler, which already deleted the
    /// subtree's folders — passes 0: those workspaces are provably orphaned, not
    /// in-flight, and a boot re-scan may have freshly bumped their `modified_at`.
    /// Returns rows deleted.
    pub async fn prune_empty_workspaces(&self, grace_secs: i32) -> Result<u64, String> {
        self.prune_empty_workspaces_among(grace_secs, None).await
    }

    /// [`Self::prune_empty_workspaces`], limited to `among` when given — the ONE
    /// rule for what an empty workspace is, with a scope.
    ///
    /// The pruner (#247) passes the workspaces linked to the repositories it just
    /// deleted, so it removes what IT emptied and nothing else. Unscoped with no
    /// grace, it deleted every empty discovery workspace in the database,
    /// including one the user had just created and not yet given a repository.
    pub async fn prune_empty_workspaces_among(
        &self,
        grace_secs: i32,
        among: Option<&[uuid::Uuid]>,
    ) -> Result<u64, String> {
        let res = sqlx_core::query::query(
            "DELETE FROM sensei.workspaces p
              WHERE p.maturity = 'discovery'
                AND ($2::uuid[] IS NULL OR p.id = ANY($2))
                AND p.modified_at < now() - make_interval(secs => $1)
                AND NOT EXISTS (SELECT 1 FROM sensei.folder_workspaces fp WHERE fp.workspace_id = p.id)
                AND NOT EXISTS (SELECT 1 FROM activity.sessions s     WHERE s.workspace_id = p.id)
                AND NOT EXISTS (SELECT 1 FROM inference.recommendations r WHERE r.workspace_id = p.id)
                AND NOT EXISTS (SELECT 1 FROM sensei.memories m       WHERE m.workspace_id = p.id)",
        )
        .bind(grace_secs)
        .bind(among)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(res.rows_affected())
    }

    pub async fn get_workspace(
        &self,
        id: &uuid::Uuid,
    ) -> Result<Option<serde_json::Value>, String> {
        #[allow(clippy::type_complexity)]
        let row: Option<(uuid::Uuid, String, Option<String>, Option<String>, String, Option<String>, serde_json::Value, serde_json::Value, serde_json::Value, Vec<String>, chrono::DateTime<chrono::Utc>)> =
            sqlx_core::query_as::query_as(
                "SELECT id, name, description, client, maturity::text, goal, icon, stack, links, tags, modified_at FROM sensei.workspaces WHERE id = $1"
            ).bind(id).fetch_optional(&self.pool).await.map_err(|e| e.to_string())?;

        Ok(row.map(|(id, name, desc, client, maturity, goal, icon, stack, links, tags, modified)| {
            serde_json::json!({
                "id": id, "name": name, "description": desc, "client": client,
                "maturity": maturity, "goal": goal, "icon": icon, "stack": stack, "links": links,
                "tags": tags, "modified_at": modified.to_rfc3339(),
            })
        }))
    }

    /// Overview stat scalars for a workspace in one round trip: active (non-
    /// archived) memory count, 7-day session + corrected counts, and open
    /// doc-drift + distinct-referenced-doc counts.
    ///
    /// `readyToShare` / `toMerge` are DERIVED from existing columns (no invented
    /// status — [[pipeline/memory]] defines a scope *ladder*, not new statuses):
    /// - `readyToShare` = established memories (status active/reinforced/
    ///   battle_tested) whose `scope` is narrower than the widest rung
    ///   (`global`) — i.e. promotable up the ladder (workspace→…→global).
    /// - `toMerge` = memories that share a normalized `title` with at least one
    ///   other memory in the workspace (dedup candidates). There is no signature
    ///   column, so a case/whitespace-folded title is the merge-candidate proxy.
    pub async fn get_workspace_overview_stats(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<serde_json::Value, String> {
        let (mem_total, sessions_7d, sessions_7d_corrected, drift_open, referenced_docs, ready_to_share, to_merge):
            (i64, i64, i64, i64, i64, i64, i64) = sqlx_core::query_as::query_as(
            "SELECT
               (SELECT count(*) FROM sensei.memories
                  WHERE workspace_id = $1 AND status != 'archived'),
               (SELECT count(*) FROM activity.sessions
                  WHERE workspace_id = $1 AND started_at > now() - interval '7 days'),
               (SELECT count(*) FROM activity.sessions
                  WHERE workspace_id = $1 AND started_at > now() - interval '7 days' AND corrections > 0),
               (SELECT count(*) FROM sensei.workspace_drift
                  WHERE workspace_id = $1 AND status::text IN ('drifted','broken')),
               (SELECT count(DISTINCT di.doc_node_id) FROM inference.drift_items di
                  JOIN sensei.folder_workspaces fp ON fp.folder_id = di.folder_id WHERE fp.workspace_id = $1),
               (SELECT count(*) FROM sensei.memories
                  WHERE workspace_id = $1
                    AND status::text IN ('active','reinforced','battle_tested')
                    AND scope::text <> 'global'),
               (SELECT coalesce(sum(c), 0)::bigint FROM (
                    SELECT count(*) AS c FROM sensei.memories
                      WHERE workspace_id = $1 AND status != 'archived'
                      GROUP BY lower(btrim(title)) HAVING count(*) > 1) g)"
        ).bind(workspace_id).fetch_one(&self.pool).await
            .map_err(|e| { tracing::error!(error = %e, "get_workspace_overview_stats failed"); e.to_string() })?;
        Ok(serde_json::json!({
            "sessions7d": sessions_7d,
            "sessions7dCorrected": sessions_7d_corrected,
            "memories": { "total": mem_total, "readyToShare": ready_to_share, "toMerge": to_merge },
            "docDrift": { "open": drift_open, "referencedDocs": referenced_docs },
        }))
    }

    pub async fn get_workspace_by_name(
        &self,
        name: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let row: Option<(uuid::Uuid, String, Option<String>, Option<String>, String, Option<String>, serde_json::Value, serde_json::Value, Vec<String>, chrono::DateTime<chrono::Utc>)> =
            sqlx_core::query_as::query_as(
                "SELECT id, name, description, client, maturity::text, goal, stack, links, tags, modified_at FROM sensei.workspaces WHERE name = $1"
            ).bind(name).fetch_optional(&self.pool).await.map_err(|e| e.to_string())?;

        Ok(row.map(|(id, name, desc, client, maturity, goal, stack, links, tags, modified)| {
            serde_json::json!({
                "id": id, "name": name, "description": desc, "client": client,
                "maturity": maturity, "goal": goal, "stack": stack, "links": links,
                "tags": tags, "modified_at": modified.to_rfc3339(),
            })
        }))
    }

    pub async fn list_workspaces(&self) -> Result<Vec<serde_json::Value>, String> {
        self.list_workspaces_under(None).await
    }

    /// The workspaces with a folder under a root that is being watched — the
    /// ones whose code is current, and so the ones a tool can run in.
    pub async fn watched_workspace_ids(
        &self,
    ) -> Result<std::collections::HashSet<uuid::Uuid>, String> {
        let rows: Vec<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT DISTINCT fw.workspace_id
               FROM sensei.folder_workspaces fw
               JOIN sensei.folders f ON f.id = fw.folder_id
               JOIN sensei.folders_to_watch w ON w.id = f.root_id
              WHERE w.status::text = 'watching'",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("watched_workspace_ids: {e}"))?;
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }

    /// Like [`list_workspaces`], optionally scoped to a folder. When `under` is
    /// `Some(path)`, only workspaces that own at least one folder whose `abs_path`
    /// is `path` itself OR lives beneath `path` are returned — path-boundary-safe,
    /// so a sibling `path-other` is NOT matched (the boundary test is
    /// `left(abs_path, len(path)+1) = path || '/'`, never a raw `LIKE` prefix
    /// that would let `_`/`%` in the path act as wildcards). `None` returns every
    /// workspace (unchanged behavior). The path is a bound parameter — never
    /// interpolated.
    pub async fn list_workspaces_under(
        &self,
        under: Option<&str>,
    ) -> Result<Vec<serde_json::Value>, String> {
        self.list_workspaces_where(under, None).await
    }

    /// One workspace exactly as `list_workspaces_under` lists it — the window
    /// reading its own workspace, not all of them. `None` when there is no such
    /// workspace.
    pub async fn workspace_listing(
        &self,
        id: &uuid::Uuid,
    ) -> Result<Option<serde_json::Value>, String> {
        Ok(self.list_workspaces_where(None, Some(id)).await?.into_iter().next())
    }

    async fn list_workspaces_where(
        &self,
        under: Option<&str>,
        only: Option<&uuid::Uuid>,
    ) -> Result<Vec<serde_json::Value>, String> {
        // Additive: also returns icon/stack/vision(goal) plus repos_count /
        // libs_count / last_session_at / sessions7d so the Workspaces index can
        // render its card + list layouts without a per-workspace fanout. Existing
        // consumers (e.g. the Today loader) keep working — nothing is removed.
        // repos_count counts only real repos (folders.kind git|standalone), NOT
        // the ~10k nested `folder` rows.
        #[allow(clippy::type_complexity)]
        let rows: Vec<(
            uuid::Uuid, String, Option<String>, Option<String>, String, Vec<String>,
            chrono::DateTime<chrono::Utc>, Option<serde_json::Value>, Option<serde_json::Value>,
            Option<String>, Option<uuid::Uuid>, i64, i64, Option<chrono::DateTime<chrono::Utc>>, i64,
        )> = sqlx_core::query_as::query_as(
                // Each count aggregated ONCE and joined (user, 2026-10-28: the list
                // was slow). It used to be four subqueries per workspace, the repo
                // count through the `folder_workspaces` view — a scan of every
                // folder for every workspace. Same answers (the counts test).
                "WITH repos AS (
                     SELECT riw.workspace_id, count(*) AS n
                       FROM sensei.repositories_in_workspaces riw
                       JOIN sensei.folders f ON f.repository_id = riw.repository_id
                      WHERE f.kind::text IN ('git','standalone')
                      GROUP BY riw.workspace_id),
                 libs AS (
                     SELECT workspace_id, count(*) AS n FROM sensei.library_enablement
                      WHERE workspace_id IS NOT NULL GROUP BY workspace_id),
                 sess AS (
                     SELECT workspace_id,
                            max(coalesce(completed_at, started_at)) AS last_at,
                            count(*) FILTER (WHERE coalesce(completed_at, started_at) > now() - interval '7 days') AS n7d
                       FROM activity.sessions WHERE workspace_id IS NOT NULL GROUP BY workspace_id)
                 SELECT p.id, p.name, p.description, p.client, p.maturity::text, p.tags, p.modified_at,
                        p.icon, p.stack, p.goal, p.dojo_id,
                        coalesce(r.n, 0)::bigint AS repos_count,
                        coalesce(l.n, 0)::bigint AS libs_count,
                        s.last_at AS last_session_at,
                        coalesce(s.n7d, 0)::bigint AS sessions7d
                   FROM sensei.workspaces p
                   LEFT JOIN repos r ON r.workspace_id = p.id
                   LEFT JOIN libs l ON l.workspace_id = p.id
                   LEFT JOIN sess s ON s.workspace_id = p.id
                  WHERE ($1::text IS NULL OR EXISTS (
                          SELECT 1 FROM sensei.folder_workspaces fp
                           WHERE fp.workspace_id = p.id
                             AND (fp.folder_abs_path = $1::text
                               OR left(fp.folder_abs_path, length($1::text) + 1) = $1::text || '/')))
                    AND ($2::uuid IS NULL OR p.id = $2)
                  ORDER BY p.name"
            ).bind(under).bind(only).fetch_all(&self.pool).await
            .map_err(|e| { tracing::error!(error = %e, "list_workspaces failed"); e.to_string() })?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    id,
                    name,
                    desc,
                    client,
                    maturity,
                    tags,
                    modified,
                    icon,
                    stack,
                    vision,
                    dojo_id,
                    repos_count,
                    libs_count,
                    last_session_at,
                    sessions7d,
                )| {
                    serde_json::json!({
                        "id": id, "name": name, "description": desc, "client": client,
                        "maturity": maturity, "tags": tags, "modified_at": modified.to_rfc3339(),
                        "icon": icon, "stack": stack, "vision": vision,
                        "dojo_id": dojo_id,
                        "repos_count": repos_count, "libs_count": libs_count,
                        "last_session_at": last_session_at.map(|t| t.to_rfc3339()),
                        "sessions7d": sessions7d,
                    })
                },
            )
            .collect())
    }

    /// Partial-update a workspace's editable identity fields. Omitted (`None`)
    /// fields are left untouched via COALESCE, so a lossless patch from the
    /// About form only overwrites the columns the user actually edited. An
    /// unknown `maturity` is rejected up front (before the DB round trip)
    /// rather than allowed to fail as a raw Postgres enum-cast error.
    pub async fn update_workspace(
        &self,
        id: &uuid::Uuid,
        patch: &WorkspacePatch<'_>,
    ) -> Result<(), String> {
        if let Some(m) = patch.maturity
            && !WORKSPACE_MATURITIES.contains(&m)
        {
            return Err(format!(
                "invalid maturity '{m}': expected one of {WORKSPACE_MATURITIES:?}"
            ));
        }
        sqlx_core::query::query(
            "UPDATE sensei.workspaces SET
                 name          = COALESCE($2, name),
                 description   = COALESCE($3, description),
                 maturity      = COALESCE($4::sensei.workspace_maturity, maturity),
                 client        = COALESCE($5, client),
                 goal          = COALESCE($6, goal),
                 preferred_acp = COALESCE($7, preferred_acp),
                 icon          = COALESCE($8, icon),
                 stack         = COALESCE($9, stack),
                 links         = COALESCE($10, links),
                 modified_at   = now()
             WHERE id = $1",
        )
        .bind(id)
        .bind(patch.name)
        .bind(patch.description)
        .bind(patch.maturity)
        .bind(patch.client)
        .bind(patch.goal)
        .bind(patch.preferred_acp)
        .bind(patch.icon)
        .bind(patch.stack)
        .bind(patch.links)
        .execute(&self.pool)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "update_workspace failed");
            e.to_string()
        })?;
        Ok(())
    }

    pub async fn delete_workspace(&self, id: &uuid::Uuid) -> Result<(), String> {
        sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Merge one workspace into another (#41). All source-workspace folders +
    /// sessions + memories are reassigned to `target`, then the source
    /// workspace row is deleted; ON DELETE CASCADE cleans up the derived rows
    /// (detected_patterns, recommendations, reasoning_traces,
    /// impact_verdicts, memory_share_batches, service_workspaces,
    /// workspace_dependencies edges terminating at the source).
    ///
    /// Derived signals (patterns/recommendations) are dropped and
    /// regenerated by the analyzer on the next tick over the merged corpus
    /// — that's why we don't try to hand-merge them here (the unique keys
    /// on those tables would need collision handling that isn't worth the
    /// code for a delete-and-rederive path). User-authored memories DO
    /// survive because `memories.workspace_id` is nullable + non-unique;
    /// they simply move under the target.
    ///
    /// Runs inside a transaction so a mid-way failure doesn't leave the
    /// merge half-done. Refuses `source == target` (no-op guarded up front)
    /// and errors if either workspace id doesn't exist.
    pub async fn merge_workspaces(
        &self,
        source: &uuid::Uuid,
        target: &uuid::Uuid,
    ) -> Result<(), String> {
        if source == target {
            return Err("merge_workspaces: source and target must differ".into());
        }
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;

        // Verify both workspaces exist.
        let (exists,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT COUNT(*) FROM sensei.workspaces WHERE id = ANY($1::uuid[])",
        )
        .bind([*source, *target].as_slice())
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        if exists != 2 {
            return Err(format!(
                "merge_workspaces: expected source + target to exist, found {exists} of 2"
            ));
        }

        // Reassign the data-source rows. Order: folders first (they define
        // the corpus), then sessions, then memories (user-authored — must
        // survive the merge). Derived tables are left for CASCADE to trim.
        // `folders` is NOT in this list any more: a folder carries no workspace
        // (#211), so moving the corpus means moving the REPOSITORY memberships.
        // A merge is a union, not a move — the target may already own a
        // repository the source also claimed, and the source's rows are then
        // deleted with the workspace by CASCADE. Provenance rides along
        // (#14): carried rows keep their `source`, and on conflict manual
        // wins from either side, so a hand assignment merged into a target
        // where the scan also claimed the repo stays un-flippable.
        sqlx_core::query::query(
            "INSERT INTO sensei.repositories_in_workspaces (workspace_id, repository_id, source)
             SELECT $2, pr.repository_id, pr.source FROM sensei.repositories_in_workspaces pr
              WHERE pr.workspace_id = $1
             ON CONFLICT (workspace_id, repository_id)
             DO UPDATE SET source = CASE
               WHEN EXCLUDED.source = 'manual'
                 OR sensei.repositories_in_workspaces.source = 'manual'
               THEN 'manual' ELSE 'scan' END",
        )
        .bind(source)
        .bind(target)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("merge_workspaces: move repository membership: {e}"))?;

        for stmt in [
            "UPDATE activity.sessions SET workspace_id = $2 WHERE workspace_id = $1",
            "UPDATE sensei.memories   SET workspace_id = $2 WHERE workspace_id = $1",
        ] {
            sqlx_core::query::query(stmt)
                .bind(source)
                .bind(target)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        }

        // CASCADE deletes derived rows (detected_patterns / recommendations /
        // reasoning_traces / impact_verdicts / memory_share_batches /
        // service_workspaces / workspace_dependencies edges at either end).
        sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
            .bind(source)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;

        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Deterministic self-heal for name-duplicate phantom workspaces: when a name
    /// is shared by EXACTLY ONE folder-bearing workspace (the survivor) and one or
    /// more 0-folder `discovery` workspaces (phantoms — an earlier
    /// select-then-insert race minted them; now prevented by
    /// [`Self::get_or_create_workspace_by_name`]), each phantom is merged into the
    /// survivor via [`Self::merge_workspaces`] (folders/sessions/memories
    /// reassigned, derived rows CASCADE-trimmed — no FK row is left orphaned).
    /// Idempotent: once the phantoms are gone the candidate query returns
    /// nothing, so a re-run is a no-op.
    ///
    /// Deliberately conservative — a name shared by TWO folder-bearing workspaces
    /// (two different repos at different paths that happen to share a name) is
    /// LEFT ALONE: those are legitimately distinct workspaces (identity = path,
    /// not name) and must never be merged. All-empty same-name groups are also
    /// left untouched for [`Self::mark_orphaned_workspaces`] to tag. Returns the
    /// number of phantoms merged away.
    pub async fn heal_duplicate_name_workspaces(&self) -> Result<u64, String> {
        let pairs = self.duplicate_name_phantom_pairs().await?;

        let mut healed = 0u64;
        for (phantom, survivor) in pairs {
            match self.merge_workspaces(&phantom, &survivor).await {
                Ok(()) => {
                    healed += 1;
                    tracing::info!(phantom = %phantom, survivor = %survivor,
                        "heal_duplicate_name_workspaces: merged 0-folder phantom into folder-bearing survivor");
                }
                Err(e) => tracing::warn!(phantom = %phantom, survivor = %survivor, error = %e,
                    "heal_duplicate_name_workspaces: merge failed"),
            }
        }
        Ok(healed)
    }

    /// Read-only detection counterpart to [`Self::heal_duplicate_name_workspaces`]:
    /// the phantom workspace ids that WOULD be merged into their folder-bearing
    /// survivor. Shares the candidate query; performs no mutation. Used by the
    /// index integrity audit's read-only (`doctor`) pass.
    pub async fn detect_duplicate_name_phantoms(&self) -> Result<Vec<uuid::Uuid>, String> {
        Ok(self
            .duplicate_name_phantom_pairs()
            .await?
            .into_iter()
            .map(|(phantom, _)| phantom)
            .collect())
    }

    /// Read-only detection counterpart to [`Self::heal_merged_workspaces`]:
    /// workspaces holding MORE THAN ONE distinct top-level repository behind
    /// the same-name collision signature (>1 top-level anchor sharing the
    /// workspace's name) — the #541 merge the scan used to produce. Opt-in
    /// multi-repo grouping (anchor names differ from the workspace's) and
    /// one-repo checkouts are NOT merged. Used by the index audit's Class 8
    /// (read-only doctor pass + repair). Returns `{id, name, repos}` per
    /// merged workspace, ordered by name.
    pub async fn detect_merged_workspaces(&self) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, i64)> = sqlx_core::query_as::query_as(
            "WITH tops AS (
               SELECT fp.workspace_id, f.name, f.abs_path, f.repository_id
                 FROM sensei.folders f
                 JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id
                WHERE f.kind::text NOT IN ('folder', 'module')
                  AND f.repository_id IS NOT NULL
                  AND NOT EXISTS (
                    SELECT 1 FROM sensei.folders g
                    JOIN sensei.folder_workspaces gp ON gp.folder_id = g.id
                   WHERE gp.workspace_id = fp.workspace_id
                     AND g.kind::text NOT IN ('folder', 'module')
                     AND g.id <> f.id
                     AND sensei.path_is_below(f.abs_path, g.abs_path)
                  )
             )
             SELECT w.id, w.name, COUNT(DISTINCT t.repository_id)
               FROM sensei.workspaces w
               JOIN tops t ON t.workspace_id = w.id
              GROUP BY w.id, w.name
             HAVING COUNT(DISTINCT t.repository_id) > 1
                AND COUNT(*) FILTER (WHERE t.name = w.name) > 1
              ORDER BY w.name",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|(id, name, repos)| serde_json::json!({ "id": id, "name": name, "repos": repos }))
            .collect())
    }

    /// Split every merged workspace (#541 fix 4) one-per-top-level-REPOSITORY.
    /// The original row survives with the first repository (by anchor path —
    /// deterministic); each further repository moves to a freshly minted
    /// same-name row (identity is the path). Nested anchors follow their
    /// enclosing root's partition; sessions follow their folder's repository;
    /// memories cannot be attributed to one repo and stay with the survivor.
    /// Derived workspace rows are left for their recompute (membership edits
    /// do not trim them either). Idempotent: split workspaces hold one
    /// top-level repo each, so a re-run detects nothing. Returns the number
    /// of workspaces split.
    pub async fn heal_merged_workspaces(&self) -> Result<u64, String> {
        let merged = self.detect_merged_workspaces().await?;
        let mut healed = 0u64;
        for m in &merged {
            let Some(id) = m["id"].as_str().and_then(|s| uuid::Uuid::parse_str(s).ok()) else {
                continue;
            };
            match self.split_merged_workspace(&id).await {
                Ok(true) => {
                    healed += 1;
                    tracing::info!(workspace = %id, "heal_merged_workspaces: split merged workspace");
                }
                Ok(false) => {}
                Err(e) => tracing::warn!(workspace = %id, error = %e,
                    "heal_merged_workspaces: split failed"),
            }
        }
        Ok(healed)
    }

    /// Split one merged workspace; `Ok(true)` when a split happened,
    /// `Ok(false)` when a concurrent pass healed it first. One transaction
    /// per workspace (atomic move), serialized per workspace id.
    async fn split_merged_workspace(&self, ws: &uuid::Uuid) -> Result<bool, String> {
        let tops = self.get_workspace_top_level_repos(ws).await?;
        // Distinct repositories in first-anchor-path order; index 0 survives.
        let mut sorted = tops.clone();
        sorted.sort_by(|a, b| {
            a["path"].as_str().unwrap_or_default().cmp(b["path"].as_str().unwrap_or_default())
        });
        let mut order: Vec<uuid::Uuid> = Vec::new();
        for t in &sorted {
            let rid = t["repository_id"]
                .as_str()
                .and_then(|s| uuid::Uuid::parse_str(s).ok())
                .ok_or_else(|| {
                    "heal_merged_workspaces: top-level row without a repository".to_string()
                })?;
            if !order.contains(&rid) {
                order.push(rid);
            }
        }
        if order.len() < 2 {
            return Ok(false);
        }
        // Pure-nested repositories (no top anchor of their own) follow the top
        // enclosing their anchor. Nested under no top of THIS workspace = a
        // class-3 shape owned elsewhere — left alone.
        // Each with the paths of the anchors enclosing it, so the match to a
        // top below is path equality — containment stays sensei.path_is_below's.
        let nested: Vec<(uuid::Uuid, Vec<String>)> = sqlx_core::query_as::query_as(
            "SELECT * FROM (
               SELECT f.repository_id,
                      ARRAY(SELECT g.abs_path FROM sensei.folders g
                              JOIN sensei.folder_workspaces gp ON gp.folder_id = g.id
                             WHERE gp.workspace_id = $1
                               AND g.kind::text NOT IN ('folder', 'module')
                               AND g.id <> f.id
                               AND sensei.path_is_below(f.abs_path, g.abs_path)) AS enclosing
                 FROM sensei.folders f
                 JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id
                WHERE fp.workspace_id = $1
                  AND f.kind::text NOT IN ('folder', 'module')
                  AND f.repository_id IS NOT NULL) n
              WHERE cardinality(n.enclosing) > 0",
        )
        .bind(ws)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        // followers[i] = extra repository ids joining partition i.
        let mut followers: Vec<Vec<uuid::Uuid>> = vec![Vec::new(); order.len()];
        for (nrid, enclosing) in &nested {
            if order.contains(nrid) {
                continue;
            }
            for t in &sorted {
                let tabs = t["path"].as_str().unwrap_or_default();
                if tabs.is_empty() || !enclosing.iter().any(|e| e == tabs) {
                    continue;
                }
                // Tops don't nest, so the first (only) enclosing top wins.
                let trid = t["repository_id"].as_str().and_then(|s| uuid::Uuid::parse_str(s).ok());
                if let Some(idx) = trid.and_then(|r| order.iter().position(|o| *o == r))
                    && !followers[idx].contains(nrid)
                {
                    followers[idx].push(*nrid);
                }
                break;
            }
        }

        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        sqlx_core::query::query("SELECT pg_advisory_xact_lock(hashtext($1)::int8)")
            .bind(ws.to_string())
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        let name_row: Option<(String,)> =
            sqlx_core::query_as::query_as("SELECT name FROM sensei.workspaces WHERE id = $1")
                .bind(ws)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        let Some((wname,)) = name_row else {
            // Deleted concurrently — nothing to split.
            tx.rollback().await.map_err(|e| e.to_string())?;
            return Ok(false);
        };
        for (i, rid) in order.iter().enumerate().skip(1) {
            let (new_id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
                "INSERT INTO sensei.workspaces(name) VALUES($1) RETURNING id",
            )
            .bind(&wname)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
            let mut moving = vec![*rid];
            moving.extend(followers[i].iter().copied());
            // Capture provenance BEFORE the DELETE below removes the rows
            // (#14): a moved membership keeps its `source` in its new
            // workspace. A repository with no row here (not expected —
            // `moving` is derived from the junction) falls back to the
            // column default, manual.
            let carried: Vec<(uuid::Uuid, String)> = sqlx_core::query_as::query_as(
                "SELECT repository_id, source FROM sensei.repositories_in_workspaces \
                  WHERE workspace_id = $1 AND repository_id = ANY($2::uuid[])",
            )
            .bind(ws)
            .bind(&moving)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
            // Move (never copy) this workspace's claim on those repositories;
            // other workspaces' claims on the same repos are untouched.
            sqlx_core::query::query(
                "DELETE FROM sensei.repositories_in_workspaces WHERE workspace_id = $1 AND repository_id = ANY($2::uuid[])",
            )
            .bind(ws)
            .bind(&moving)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
            let sources: Vec<String> = moving
                .iter()
                .map(|rid| {
                    carried
                        .iter()
                        .find(|(id, _)| id == rid)
                        .map(|(_, source)| source.clone())
                        .unwrap_or_else(|| "manual".to_string())
                })
                .collect();
            sqlx_core::query::query(
                "INSERT INTO sensei.repositories_in_workspaces(workspace_id, repository_id, source) \
                 SELECT $1, r, s FROM unnest($2::uuid[], $3::text[]) AS t(r, s) ON CONFLICT DO NOTHING",
            )
            .bind(new_id)
            .bind(&moving)
            .bind(&sources)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
            // Sessions follow their folder's repository; unresolvable ones
            // (NULL folder, folder elsewhere) stay with the survivor.
            sqlx_core::query::query(
                "UPDATE activity.sessions SET workspace_id = $1 WHERE workspace_id = $2 AND folder_id IN (SELECT id FROM sensei.folders WHERE repository_id = ANY($3::uuid[]))",
            )
            .bind(new_id)
            .bind(ws)
            .bind(&moving)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// Self-heal Bug 3: re-absorb a `standalone` workspace root that was
    /// mis-scoped INSIDE an existing git repo (e.g. a moved `crates/*` sub-crate
    /// registered as its own workspace instead of a folder of the monorepo). For
    /// each standalone folder nested under a git-repo folder that belongs to a
    /// DIFFERENT workspace:
    ///
    /// 1. Its own (repo-relative-to-itself) nodes are dropped — the enclosing
    ///    repo re-indexes the subtree with repo-relative paths on its next
    ///    `ProcessGitFolder`, so no duplicate nodes survive. (Node deletion
    ///    cascades edges; it does NOT touch `activity.sessions`, which key on
    ///    `folder_id` — those are preserved.)
    /// 2. The folder row is re-classified `kind='folder'`, re-parented under the
    ///    repo, and re-pointed at the repo's workspace — so its code attributes to
    ///    the repo's workspace, exactly like `crates/hive-mind` used to.
    /// 3. When the mis-scoped workspace then lives ENTIRELY inside the repo, it is
    ///    folded into the repo's workspace via [`Self::merge_workspaces`] (moving any
    ///    sessions/memories, CASCADE-trimming derived rows, deleting the phantom).
    ///    A phantom that also owns unrelated folders elsewhere is left for
    ///    [`Self::mark_orphaned_workspaces`] rather than dragged in.
    ///
    /// Idempotent — once re-absorbed the candidate query returns nothing.
    /// Returns the number of roots re-absorbed.
    pub async fn heal_nested_standalone_roots(&self) -> Result<u64, String> {
        let pairs = self.nested_standalone_candidates().await?;

        let mut healed = 0u64;
        for (s_id, s_pid, g_id, g_pid, g_root, g_abs) in pairs {
            // 1. Drop the mis-scoped root's own nodes (repo re-indexes the subtree)
            //    AND its `files` rows, which describe an indexing unit that stops
            //    existing the moment step 2 re-classifies the folder.
            //
            //    Leaving those rows behind was a real defect, not housekeeping. A
            //    folder healed long ago still looked fully indexed BY CONTENT while
            //    holding no content nodes, because `files` is where per-file
            //    content hashes live. Measured live: `cluster/server` 1 node
            //    against 1,970 stale rows, `cluster/scheduler` 1/1,816,
            //    `client-a/web-portal` 1/912, `sensei/marketplace` 1/77 — enough to
            //    make a content-based duplicate check report six false positives
            //    out of seven before it was re-keyed onto nodes.
            if let Err(e) = self.delete_nodes_by_folder(&s_id).await {
                tracing::warn!(folder = %s_id, error = %e, "heal_nested_standalone_roots: delete_nodes_by_folder failed");
                continue;
            }
            if let Err(e) = self.delete_scan_state(&s_id).await {
                tracing::warn!(folder = %s_id, error = %e, "heal_nested_standalone_roots: delete_scan_state failed");
                continue;
            }
            // 2. Re-classify as a folder of the enclosing repo, under the repo's
            //    watch root (it may have been registered under another).
            //
            //    NO `workspace_id`: the folder does not carry one any more (#211).
            //    Its workspace is read through `folders.repository_id`, so the
            //    re-attribution is moving that anchor: the folder, and the
            //    descendants that inherited its repository, take the repo's. Then
            //    the workspace follows the repo's junction row whether or not the
            //    phantom merge below runs — it is skipped when the standalone had
            //    no workspace yet, and once re-absorbed the folder is never a
            //    candidate again (#328). `g_pid` is needed only for that merge.
            if let Err(e) = sqlx_core::query::query(
                "WITH s AS (SELECT repository_id AS old, abs_path FROM sensei.folders WHERE id = $1),
                      g AS (SELECT repository_id AS new FROM sensei.folders WHERE id = $2)
                 UPDATE sensei.folders f
                    SET repository_id = g.new, modified_at = now()
                   FROM s, g
                  WHERE (f.id = $1 OR sensei.path_is_below(f.abs_path, s.abs_path))
                    AND f.repository_id IS NOT DISTINCT FROM s.old",
            )
            .bind(s_id)
            .bind(g_id)
            .execute(&self.pool)
            .await
            {
                tracing::warn!(folder = %s_id, error = %e, "heal_nested_standalone_roots: re-anchor failed");
                continue;
            }
            if let Err(e) = sqlx_core::query::query(
                "UPDATE sensei.folders
                    SET kind = 'folder'::sensei.folder_kind,
                        parent_id = $2, root_id = $3, modified_at = now()
                  WHERE id = $1",
            )
            .bind(s_id)
            .bind(g_id)
            .bind(g_root)
            .execute(&self.pool)
            .await
            {
                tracing::warn!(folder = %s_id, error = %e, "heal_nested_standalone_roots: re-attribute failed");
                continue;
            }
            // 3. Fold the phantom workspace into the repo's workspace when it lives
            //    entirely inside the repo (the folder above was already re-pointed
            //    to g_pid, so it no longer counts against s_pid).
            // Needs BOTH: a phantom to fold, and a surviving workspace to fold it
            // into. A repo with no sole workspace has no survivor, so the phantom
            // is left alone rather than merged into a guess.
            if let (Some(s_pid), Some(g_pid)) = (s_pid.filter(|p| Some(*p) != g_pid), g_pid) {
                let outside: (i64,) = sqlx_core::query_as::query_as(
                    "SELECT count(*) FROM sensei.folders f
                       JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id
                      WHERE fp.workspace_id = $1
                        AND NOT sensei.path_is_below(f.abs_path, $2)",
                )
                .bind(s_pid)
                .bind(&g_abs)
                .fetch_one(&self.pool)
                .await
                .unwrap_or((1,));
                if outside.0 == 0 {
                    match self.merge_workspaces(&s_pid, &g_pid).await {
                        Ok(()) => tracing::info!(phantom = %s_pid, survivor = %g_pid,
                            "heal_nested_standalone_roots: merged phantom workspace into enclosing repo's workspace"),
                        Err(e) => tracing::warn!(phantom = %s_pid, survivor = %g_pid, error = %e,
                            "heal_nested_standalone_roots: merge_workspaces failed"),
                    }
                } else {
                    tracing::info!(phantom = %s_pid, outside = outside.0,
                        "heal_nested_standalone_roots: phantom has folders outside the repo — left for orphan-tagging");
                }
            }
            healed += 1;
            tracing::info!(folder = %s_id, workspace = ?g_pid, "heal_nested_standalone_roots: re-absorbed nested standalone root");
        }
        Ok(healed)
    }

    /// Read-only detection counterpart to [`Self::heal_nested_standalone_roots`]:
    /// the abs_paths of standalone roots currently mis-scoped inside a git repo
    /// (what the heal WOULD re-absorb). Shares the candidate query; performs no
    /// mutation. Used by the index integrity audit's read-only (`doctor`) pass.
    pub async fn detect_nested_standalone_roots(&self) -> Result<Vec<String>, String> {
        Ok(self.nested_standalone_candidates().await?.into_iter().map(|c| c.5).collect())
    }

    pub async fn get_workspace_drift(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<serde_json::Value, String> {
        // `expected_signature` and `actual_signature` power the Traceability
        // detail drawer's Expected-vs-Actual diff. Both are nullable — `broken`
        // rows carry no `actual`, `drifted` carries both, `current` may carry
        // neither depending on how the detector wrote the row.
        type DriftRow = (
            uuid::Uuid,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            chrono::DateTime<chrono::Utc>,
        );
        let rows: Vec<DriftRow> = sqlx_core::query_as::query_as(
            "SELECT id, status::text, detail, expected_signature, actual_signature, detected_at
                 FROM sensei.workspace_drift WHERE workspace_id = $1
                 ORDER BY detected_at DESC LIMIT 200",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        let total = rows.len();
        let drifted = rows.iter().filter(|r| r.1 == "drifted").count();
        let broken = rows.iter().filter(|r| r.1 == "broken").count();
        let items: Vec<_> = rows
            .into_iter()
            .map(|(id, status, detail, expected, actual, detected_at)| {
                serde_json::json!({
                    "id": id, "status": status, "detail": detail,
                    "expectedSignature": expected,
                    "actualSignature":   actual,
                    "detectedAt": detected_at.to_rfc3339(),
                })
            })
            .collect();

        // How many documents the scan had to check (#290): with none indexed, an
        // empty drift list means "nothing checked", not "no drift".
        let (indexed_docs,): (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*)::int8 FROM sensei.nodes n
               JOIN sensei.folder_workspaces fp ON fp.folder_id = n.folder_id
              WHERE fp.workspace_id = $1 AND n.kind = 'doc'::sensei.node_kind",
        )
        .bind(workspace_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        Ok(serde_json::json!({
            "items": items, "total": total, "drifted": drifted, "broken": broken,
            "indexedDocs": indexed_docs,
        }))
    }

    /// Resolve a local workspace by name → its id (scope-match for a workspace-scoped
    /// artifact). `None` = no such workspace on this install.
    pub async fn resolve_workspace_by_name(
        &self,
        name: String,
    ) -> Result<Option<uuid::Uuid>, String> {
        let row: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT id FROM sensei.workspaces WHERE name = $1 LIMIT 1",
        )
        .bind(&name)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|(id,)| id))
    }

    pub async fn ensure_test_workspace(&self, name: &str) -> Result<uuid::Uuid, String> {
        // Namespace fixtures under `_test:` so leaked rows are identifiable
        // (and filterable by the Workspaces screen) and never masquerade as real
        // workspaces. Find-or-create by name so repeated test runs reuse one row
        // instead of minting a fresh UUID each call (#34). Each fixture name is
        // owned by a single test, so the SELECT-then-INSERT is race-free here.
        let name = format!("_test:{name}");
        if let Some(row) = sqlx_core::query_as::query_as::<_, (uuid::Uuid,)>(
            "SELECT id FROM sensei.workspaces WHERE name = $1",
        )
        .bind(&name)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?
        {
            return Ok(row.0);
        }
        let id = uuid::Uuid::new_v4();
        sqlx_core::query::query(
            "INSERT INTO sensei.workspaces (id, name) VALUES ($1, $2) ON CONFLICT (id) DO NOTHING",
        )
        .bind(id)
        .bind(&name)
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// Inputs for the L3 maturity signal (#71): `(enriched_session_count,
    /// has_insights)`. `has_insights` is true once the analyzer has produced any
    /// recommendation or learned memory for the workspace.
    pub async fn get_workspace_maturity_inputs(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<(i64, bool), String> {
        let row: (i64, bool) = sqlx_core::query_as::query_as(
            "SELECT
               (SELECT count(*) FROM activity.sessions WHERE workspace_id = $1 AND analyzed_at IS NOT NULL),
               (EXISTS(SELECT 1 FROM inference.recommendations WHERE workspace_id = $1)
                OR EXISTS(SELECT 1 FROM sensei.memories WHERE workspace_id = $1 AND origin = 'learned'))"
        ).bind(workspace_id).fetch_one(&self.pool).await.map_err(|e| e.to_string())?;
        Ok(row)
    }

    /// Aggregate maturity inputs across all sessions/workspaces — powers the
    /// Observatory · Today maturity gate. Mirrors
    /// [`Self::get_workspace_maturity_inputs`] without the workspace filter.
    pub async fn get_global_maturity_inputs(&self) -> Result<(i64, bool), String> {
        let row: (i64, bool) = sqlx_core::query_as::query_as(
            "SELECT
               (SELECT count(*) FROM activity.sessions WHERE analyzed_at IS NOT NULL),
               (EXISTS(SELECT 1 FROM inference.recommendations)
                OR EXISTS(SELECT 1 FROM sensei.memories WHERE origin = 'learned'))",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row)
    }

    /// A folder's namespace memberships as `(scope_key, slug)` pairs — the stable
    /// cross-DB identity the Dōjō `rules/resolved` endpoint matches on (the daemon
    /// and Dōjō have separate namespace uuids). Excludes the always-on
    /// general/user scopes (no namespace row). Used to fold adopted-pack rules
    /// into `get_rules`.
    pub async fn folder_namespace_pairs(
        &self,
        folder_id: &uuid::Uuid,
    ) -> Result<Vec<(String, String)>, String> {
        let rows: Vec<(String, String)> = sqlx_core::query_as::query_as(
            "SELECT n.scope_key, n.slug
               FROM sensei.namespaces n
              WHERE n.id IN (SELECT sensei.namespaces_for_folder($1))",
        )
        .bind(folder_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// Resolve a repo's namespace at a governance scope — e.g. "this repo's
    /// `workspace` namespace" or "its `organization` namespace". Used when
    /// authoring a rule or setting a stance, so the caller can say "scope this to
    /// the workspace" and we attach the right namespace_id from the repo's
    /// memberships. Returns None for always-on scopes (`general`/`user`) or when
    /// the repo has no namespace at that scope.
    ///
    /// The `repository` rung is made on first use (#318 R6, D33): its identity is
    /// the repository's own ([`Self::repository_namespace`]), so — unlike an
    /// organization or a workspace — there is nothing for anyone to declare
    /// first. A folder with no repository has none: `None`.
    pub async fn namespace_for_folder_scope(
        &self,
        folder_id: &uuid::Uuid,
        scope_key: &str,
    ) -> Result<Option<uuid::Uuid>, String> {
        if matches!(scope_key, "general" | "user") {
            return Ok(None); // always-on scopes are unscoped (namespace_id NULL)
        }
        if scope_key == "repository" {
            return match self.repository_id_for_folder(folder_id).await? {
                Some(repository_id) => self.repository_namespace(&repository_id).await.map(Some),
                None => Ok(None),
            };
        }
        let row: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT n.id
               FROM sensei.namespaces n
              WHERE n.id IN (SELECT sensei.namespaces_for_folder($1))
                AND n.scope_key = $2
              LIMIT 1",
        )
        .bind(folder_id)
        .bind(scope_key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|(id,)| id))
    }

    /// Return the list of stack identifiers for a workspace.
    /// The `sensei.workspaces.stack` column is JSONB and may be an array of strings,
    /// an object with a recognisable array key, or absent — all cases return `[]`.
    pub async fn get_workspace_stack_ids(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<String>, String> {
        let row: Option<(serde_json::Value,)> =
            sqlx_core::query_as::query_as("SELECT stack FROM sensei.workspaces WHERE id = $1")
                .bind(workspace_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| e.to_string())?;

        let Some((stack_json,)) = row else {
            return Ok(vec![]);
        };

        // The stack jsonb may be an array of strings, an object with a "languages" key,
        // or empty. Be permissive: accept array-of-strings OR object-with-arrays, return [].
        match &stack_json {
            serde_json::Value::Array(arr) => {
                Ok(arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            }
            serde_json::Value::Object(obj) => {
                // Try common keys: languages, ids, items.
                for key in &["languages", "ids", "items"] {
                    if let Some(serde_json::Value::Array(arr)) = obj.get(*key) {
                        return Ok(arr
                            .iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect());
                    }
                }
                // No recognizable shape — return empty (no stack blending).
                Ok(vec![])
            }
            _ => Ok(vec![]),
        }
    }

    pub async fn get_workspace_repos(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        // Only workspace ROOTS are repos. `kind='folder'` (navigable subfolder
        // tree) AND `kind='module'` (manifest-bearing build units, D5a) are the
        // structural tree, NOT separate repos — listing them makes a
        // single-repo monorepo with N members render as an N+1-repo
        // "multi-repo" workspace (#62). The data is correct; this read path was
        // projecting the subfolder tree as repos.
        let rows: Vec<(uuid::Uuid, String, String, Option<String>)> =
            sqlx_core::query_as::query_as(
                "SELECT f.id, f.name, f.abs_path, f.kind::text FROM sensei.folders f
                   JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id
                 WHERE fp.workspace_id = $1 AND f.kind::text NOT IN ('folder', 'module')
                 ORDER BY f.name",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;

        Ok(rows.into_iter().map(|(id, name, path, kind)| {
            serde_json::json!({ "id": id, "name": name, "path": path, "kind": kind })
        }).collect())
    }

    /// A workspace's TOP-LEVEL repo anchors (`kind` git/standalone/subtree,
    /// minus anchors nested under another member anchor) with their
    /// repositories — what name-based rules resolution must decide over (#541).
    /// A nested subtree is not a second repo (it follows its enclosing root);
    /// structural `folder`/`module` rows never are (#62). Two checkouts of one
    /// repository share a `repository_id`, so the caller counts DISTINCT
    /// repositories for ambiguity, not rows. Ordered by folder name.
    pub async fn get_workspace_top_level_repos(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<serde_json::Value>, String> {
        let rows: Vec<(uuid::Uuid, String, String, String, uuid::Uuid)> =
            sqlx_core::query_as::query_as(
                "SELECT f.id, f.name, f.abs_path, f.kind::text, f.repository_id FROM sensei.folders f
                   JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id
                 WHERE fp.workspace_id = $1 AND f.kind::text NOT IN ('folder', 'module')
                   AND f.repository_id IS NOT NULL
                   AND NOT EXISTS (
                     SELECT 1 FROM sensei.folders g
                     JOIN sensei.folder_workspaces gp ON gp.folder_id = g.id
                    WHERE gp.workspace_id = $1
                      AND g.kind::text NOT IN ('folder', 'module')
                      AND g.id <> f.id
                      AND sensei.path_is_below(f.abs_path, g.abs_path)
                   )
                 ORDER BY f.name",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())?;

        Ok(rows.into_iter().map(|(id, name, path, kind, repository_id)| {
            serde_json::json!({ "id": id, "name": name, "path": path, "kind": kind, "repository_id": repository_id })
        }).collect())
    }

    /// The distinct git-remote owner slugs across a workspace's folders (lowercased,
    /// first-seen order) — e.g. a workspace whose repos are `github.com/sensei-hq/*`
    /// yields `["sensei-hq"]`. Feeds `dojo::routing::infer_binding` for the R3
    /// auto-bind suggestion. Reads `sensei.folders.remote_urls`; DB-only.
    pub async fn workspace_org_owners(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<Vec<String>, String> {
        let folders: Vec<(serde_json::Value,)> = sqlx_core::query_as::query_as(
            "SELECT f.remote_urls FROM sensei.folders f
               JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id
              WHERE fp.workspace_id = $1",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let mut owners: Vec<String> = Vec::new();
        for (remotes,) in folders {
            if let Some(arr) = remotes.as_array() {
                for r in arr {
                    if let Some(url) = r.get("url").and_then(serde_json::Value::as_str)
                        && let Some(owner) = remote_owner_slug(url)
                        && !owners.contains(&owner)
                    {
                        owners.push(owner);
                    }
                }
            }
        }
        Ok(owners)
    }

    /// Gather every KNOWN sensitive identifier for a workspace into a
    /// [`sensei_model::model::dojo::attribution::WorkspaceIdentifiers`] — the deterministic
    /// client-work dereference (C5) needs these to strip source references before
    /// anything leaves the machine. Reads only; the strip itself is DB-free.
    ///
    /// Sources: `sensei.workspaces.{name, client}`, `sensei.folders.{name,
    /// abs_path, remote_urls}` (repo name + git owner/repo parsed from remotes),
    /// and `activity.sessions.{id, client_session_id}`.
    pub async fn workspace_identifiers(
        &self,
        workspace_id: &uuid::Uuid,
    ) -> Result<sensei_model::model::dojo::attribution::WorkspaceIdentifiers, String> {
        use sensei_model::model::dojo::attribution::WorkspaceIdentifiers;

        let proj: Option<(String, Option<String>)> = sqlx_core::query_as::query_as(
            "SELECT name, client FROM sensei.workspaces WHERE id = $1",
        )
        .bind(workspace_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let (workspace_name, client_name) = match proj {
            Some((name, client)) => (Some(name), client),
            None => (None, None),
        };

        let folders: Vec<(String, String, serde_json::Value)> = sqlx_core::query_as::query_as(
            "SELECT f.name, f.abs_path, f.remote_urls FROM sensei.folders f
               JOIN sensei.folder_workspaces fp ON fp.folder_id = f.id
              WHERE fp.workspace_id = $1",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        let mut repo_names: Vec<String> = Vec::new();
        let mut folder_paths: Vec<String> = Vec::new();
        for (name, abs_path, remotes) in folders {
            if !name.trim().is_empty() {
                repo_names.push(name);
            }
            if !abs_path.trim().is_empty() {
                folder_paths.push(abs_path);
            }
            if let Some(arr) = remotes.as_array() {
                for r in arr {
                    if let Some(url) = r.get("url").and_then(serde_json::Value::as_str) {
                        repo_names.extend(repo_tokens_from_remote(url));
                    }
                }
            }
        }

        let sessions: Vec<(uuid::Uuid, Option<String>)> = sqlx_core::query_as::query_as(
            "SELECT id, client_session_id FROM activity.sessions WHERE workspace_id = $1",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let mut session_ids: Vec<String> = Vec::new();
        for (id, csid) in sessions {
            session_ids.push(id.to_string());
            if let Some(c) = csid.filter(|c| !c.trim().is_empty()) {
                session_ids.push(c);
            }
        }

        for v in [&mut repo_names, &mut folder_paths, &mut session_ids] {
            v.sort();
            v.dedup();
        }

        Ok(WorkspaceIdentifiers {
            workspace_name,
            client_name,
            repo_names,
            folder_paths,
            session_ids,
            // No reliable structured person-name source in the schema yet; C6 can
            // enrich this from session/transcript metadata if one lands.
            person_names: Vec::new(),
        })
    }

    // ── Federation ledger ─────────────────────────────────────────────
}
