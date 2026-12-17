//! Workspace identity for a scanned repository: which workspace a repo belongs
//! to, from its README frontmatter and its folder name.

use std::path::Path;

/// The workspace this repo belongs to, created if it does not exist yet.
///
/// Every repository root is its own workspace, named after itself. Grouping several
/// folders into one workspace is OPT-IN via README frontmatter `workspace:` — never
/// by parent directory, which once conflated every unrelated repo under a scan
/// root into a single "Developer" workspace. A git SUBTREE (composite folder name
/// `parent:sub`) inherits its parent repository's workspace unless its own README
/// overrides. Scanning never writes identity back; its one write is D31's
/// one-time key migration, run BEFORE the read: a README still on `project:` is
/// rewritten to `workspace:`, the only key the reader understands. A README that
/// cannot be migrated fails this repo (retried next tick) rather than regrouping
/// it under its folder name.
///
/// FAILS rather than fabricating: minting a synthetic `p-<name>` id here once
/// pushed a phantom workspace into the UI that matched no row and never
/// reconciled. An error aborts this repo and the scan retries next tick.
///
/// Reuse is by NAME only when the grouping is certain: an explicit README
/// `workspace:` (opt-in) or a subtree inheriting its parent's workspace.
/// The default folder-name path reuses only a same-name workspace the new
/// repo nests with — otherwise it mints a distinct row, so unrelated
/// same-named repos never merge (#541).
///
/// One precedence above all of that (#19 phase 2.1): a STORED junction
/// membership — set by team connect or the workspace UI — wins over every
/// scan-derived grouping, frontmatter included. The scan proposes; the
/// user's placement disposes, and a re-scan never undoes it.
pub async fn resolve_workspace(
    pg: &sensei_store::pg_store::PgStore,
    repo_path: &Path,
    folder_name: &str,
) -> Result<(uuid::Uuid, bool), String> {
    sensei_indexer::adapters::metadata::migrate_readme_workspace_key(repo_path)?;
    // Manual placement first (#19 2.1): a hand-made junction row for this
    // repo's canonical repository outranks every hint the scan derives
    // from disk. A SCAN-derived row does not: it must yield when the
    // repo's own declaration changes, or the first scan's guess sticks
    // forever (#14 flip — the reconcile below then moves the row).
    if let Some(stored) =
        pg.manual_workspace_for_repository_path(&repo_path.to_string_lossy()).await?
    {
        return Ok((stored, false));
    }
    let fm = sensei_indexer::adapters::metadata::read_frontmatter(repo_path).unwrap_or_default();
    let (name, reuse_by_name): (String, bool) = match folder_name.split_once(':') {
        Some((parent_repo, _)) if fm.workspace.is_none() => {
            let parent_workspace = pg
                .get_repo_by_name(parent_repo)
                .await
                .ok()
                .flatten()
                .and_then(|f| sensei_model::util::json_uuid(&f["workspace_id"]));
            let parent_name = match parent_workspace {
                Some(pid) => pg
                    .get_workspace(&pid)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|p| p["name"].as_str().map(String::from))
                    .unwrap_or_else(|| parent_repo.to_string()),
                None => parent_repo.to_string(),
            };
            (parent_name, true)
        }
        _ => (
            fm.workspace.clone().unwrap_or_else(|| folder_name.to_string()),
            fm.workspace.is_some(),
        ),
    };
    if reuse_by_name {
        pg.get_or_create_workspace_by_name(&name).await
    } else {
        pg.get_or_create_workspace_for_repo(&name, &repo_path.to_string_lossy()).await
    }
}
