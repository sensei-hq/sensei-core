//! Store-side helpers shared by the handler modules. The pure file helpers
//! live in [`sensei_model::fsutil`].

use super::super::executor::TaskContext;

/// Flip a folder to `indexed` at the terminal community barrier (D4.1),
/// fail-closed (D6d). Promotes ONLY from `indexing` — the in-flight state
/// `process_git_folder` sets at scan start:
/// - `failed` (a ProcessFile recorded a fatal error) → left `failed` for
///   boot-reconcile / bounded-retry to re-drive (the D6d guard).
/// - already `indexed` (the daily analyzer re-detect of a settled folder) →
///   left as-is, so `indexed_at` isn't spuriously bumped.
/// - status read fails, so we can't certify the folder in-flight → left as-is.
///
/// This is the SOLE writer of `indexed`: the resolve/build barriers stamp libs
/// via `set_folder_props` but never advance the status, so `indexed` implies the
/// whole chain — including community detection — completed.
pub async fn mark_folder_indexed_fail_closed(
    ctx: &TaskContext,
    folder_id: &uuid::Uuid,
    folder_name: &str,
) {
    match ctx.pg().get_folder_status(folder_id).await {
        Ok(Some(status)) if status == "indexing" => {}
        Ok(Some(status)) => {
            tracing::debug!(folder = %folder_name, %status,
                "terminal barrier (D4.1): folder not `indexing` — leaving status unchanged");
            return;
        }
        Ok(None) => {
            tracing::warn!(folder = %folder_name,
                "terminal barrier (D4.1): folder row missing — not marking indexed");
            return;
        }
        Err(e) => {
            tracing::warn!(error = %e, folder = %folder_name,
                "fail-closed (D6d): get_folder_status failed — not marking indexed");
            return;
        }
    }
    if let Err(e) = ctx.pg().mark_folder_indexed(folder_id).await {
        tracing::warn!(error = %e, folder = %folder_name, "mark_folder_indexed failed");
    }
}

/// Prune a folder that vanished from disk. Returns true when the caller
/// should skip (row deleted if present — cascades carry nodes, edges, and
/// files). Schedulers list rows, then run, and a folder deleted in between
/// must converge, not fail ×3 and alert per path. Uses scan's
/// `dir_present`: an errored existence check reads as present, so
/// permission errors never delete a live index. A present path returns
/// false — a missing ROW for a live path is still the caller's error.
pub async fn prune_if_folder_vanished(
    pg: &sensei_store::pg_store::PgStore,
    folder_path: &str,
) -> Result<bool, String> {
    if super::scan::dir_present(std::path::Path::new(folder_path)) {
        return Ok(false);
    }
    if let Some(row) = pg.get_repo_by_path(folder_path).await?
        && let Some(id) = sensei_model::util::json_uuid(&row["id"])
    {
        pg.delete_folder_tree(&id).await?;
        tracing::info!(path = folder_path, "pruned vanished folder tree (dir gone)");
    }
    Ok(true)
}
