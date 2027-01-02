//! Person-profile materialization (B4 wiring + B5 drive, sensei-core#46):
//! per workspace, resolve the subject from the workspace's git identity,
//! fold scored sessions into the derived profile (`skill_profile`), persist
//! the derived row, then run the gap detector and emit guideline proposals
//! into memory triage. Enqueued by `metrics_scheduler` on the metrics wave
//! cadence; `task.path` carries the workspace id (ScanDocDrift shape).
//!
//! Honest-empty rules: no workspace folder, no git identity, or zero scored
//! episodes ⇒ nothing is materialised (a profile over no evidence would be
//! seven facets of `none` pretending to be a person). Gap inputs the episode
//! rows cannot carry yet (corrections-after-principle totals, corrections by
//! stage) feed the detector as zero — those gap types simply do not fire
//! until the rows grow the B3b deterministic signals.

use super::super::Task;
use super::super::executor::TaskContext;
use crate::skill_gaps::{DetectedGap, GapInput, detect_gaps, propose_gap_guidelines};
use crate::skill_profile::{build_profile, episode_from_parts};
use std::collections::BTreeMap;

/// Handler for `TaskKind::MaterializePersonProfile`. Returns the number of
/// guideline proposals newly inserted into triage (0 when nothing was
/// materialised or no gaps were detected).
pub async fn materialize_person_profile(ctx: &TaskContext, task: &Task) -> Result<u32, String> {
    let workspace_id = task.workspace_id()?;
    let pg = ctx.pg();

    let Some(root_path) = pg.workspace_root_path(&workspace_id).await? else {
        tracing::debug!(workspace = %workspace_id, "person_profile: no workspace root folder — nothing to attribute");
        return Ok(0);
    };
    let Some(email) = crate::git_identity::read_git_user(std::path::Path::new(&root_path)).email
    else {
        tracing::debug!(workspace = %workspace_id, "person_profile: no git user.email at workspace root — no subject");
        return Ok(0);
    };
    let subject = format!("git:{email}");

    let rows = pg.skill_episodes(&workspace_id).await?;
    if rows.is_empty() {
        tracing::debug!(workspace = %workspace_id, subject = %subject, "person_profile: no scored episodes — nothing to materialise");
        return Ok(0);
    }
    let episodes: Vec<_> = rows
        .iter()
        .map(|r| {
            episode_from_parts(
                &r.session_ref,
                r.started_at,
                r.stage.clone(),
                &r.facets,
                r.friction_tags.clone(),
                r.accepted,
                r.tokens,
                r.files_edited.clone(),
            )
        })
        .collect();

    let now = chrono::Utc::now();
    // Previous profile (before overwrite) feeds stagnation detection.
    let prev_top_friction: Vec<String> = match pg.get_person_profile(&subject, &workspace_id).await
    {
        Ok(Some((prev, _))) => prev["friction_top"]
            .as_array()
            .map(|arr| arr.iter().filter_map(|v| v["tag"].as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        Ok(None) => vec![],
        Err(e) => {
            tracing::warn!(error = %e, "person_profile: previous profile unreadable — stagnation input empty");
            vec![]
        }
    };

    let profile = build_profile(&subject, &episodes, now);
    pg.save_person_profile(&subject, &workspace_id, &profile).await?;

    let gaps = gaps_from(&episodes, &profile, &prev_top_friction, now);
    let proposed = propose_gap_guidelines(pg, &workspace_id, &gaps).await?;
    if proposed > 0 {
        tracing::info!(
            workspace = %workspace_id, subject = %subject, proposed,
            "person_profile: gap guideline proposals into triage"
        );
    }
    Ok(proposed as u32)
}

/// Assemble detector inputs from the profile + episodes. Friction counts
/// and window size come from in-window (90d) episodes; unexercised facets
/// from the profile's `none` badges. Correction-loop / stage inputs are
/// zero until episode rows carry B3b deterministic signals (see module doc).
fn gaps_from(
    episodes: &[crate::skill_profile::Episode],
    profile: &serde_json::Value,
    prev_top_friction: &[String],
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<DetectedGap> {
    let window_start = now - chrono::Duration::days(90);
    let in_window: Vec<_> = episodes.iter().filter(|e| e.started_at >= window_start).collect();

    let mut friction_episodes: BTreeMap<String, usize> = BTreeMap::new();
    for ep in &in_window {
        for tag in ep.friction_tags.iter().collect::<std::collections::HashSet<_>>() {
            *friction_episodes.entry(tag.clone()).or_default() += 1;
        }
    }

    let unexercised_facets: Vec<String> = profile["facets"]
        .as_object()
        .map(|facets| {
            facets
                .iter()
                .filter(|(_, v)| v["badge"].as_str() == Some("none"))
                .map(|(id, _)| id.clone())
                .collect()
        })
        .unwrap_or_default();

    detect_gaps(&GapInput {
        friction_episodes,
        corrections_after_principle: 0,
        unexercised_facets,
        corrections_by_stage: BTreeMap::new(),
        prev_window_top_friction: prev_top_friction.to_vec(),
        window_episodes: in_window.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::TaskKind;
    use crate::tasks::test_support::make_ctx;

    fn git_init_with_identity(dir: &std::path::Path) {
        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .expect("git runs")
                .status
                .success()
        };
        assert!(run(&["init", "-q"]));
        assert!(run(&["config", "user.email", "dev@sensei.test"]));
        assert!(run(&["config", "user.name", "Dev"]));
    }

    #[tokio::test]
    async fn materializes_profile_and_proposes_repeated_friction_guideline() {
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        use sensei_store::pg_store::graph_seed::SeedGraph;
        let dir = tempfile::tempdir().unwrap();
        git_init_with_identity(dir.path());
        let abs = dir.path().to_string_lossy().to_string();

        let pid = pg
            .create_workspace(&format!("_test:prof-{}", uuid::Uuid::new_v4()), None, None)
            .await
            .unwrap();
        let root = pg
            .add_watch_root(
                &format!("/_test/prof-root-{}", uuid::Uuid::new_v4()),
                "t",
                &serde_json::json!([]),
            )
            .await
            .unwrap();
        let fid =
            sensei_store::pg_store::test_support::seed_repo_folder(pg, &root, "prof-repo", &abs)
                .await
                .unwrap();
        pg.set_folder_workspace(&fid, &pid, "primary", None).await.unwrap();
        let _ = pg.seed_only_file(&fid, "src/lib.rs").await;

        // 5 scored sessions, same friction tag 4× → repeated-friction gap.
        let now = chrono::Utc::now();
        for i in 0..5 {
            let csid = format!("prof-sess-{i}-{}", uuid::Uuid::new_v4());
            sqlx_core::query::query(
                "INSERT INTO activity.sessions (client_session_id, workspace_id, folder_id, started_at, props)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(&csid)
            .bind(pid)
            .bind(fid)
            .bind(now - chrono::Duration::days(i * 8))
            .bind(serde_json::json!({"process": {"facets": {"F08": {"level": "L2"}}}}))
            .execute(pg.pool())
            .await
            .unwrap();
            if i < 4 {
                sqlx_core::query::query(
                    "INSERT INTO activity.session_facet_tags (session_id, kind, value)
                     VALUES ($1, 'friction', 'silent_assumption')",
                )
                .bind(&csid)
                .execute(pg.pool())
                .await
                .unwrap();
            }
        }

        let task = Task::new(TaskKind::MaterializePersonProfile, "", &pid.to_string());
        let proposed = materialize_person_profile(&ctx, &task).await.unwrap();
        assert!(proposed >= 1, "repeated friction proposes a guideline");

        let (profile, _) = pg
            .get_person_profile("git:dev@sensei.test", &pid)
            .await
            .unwrap()
            .expect("profile materialised under the git subject");
        assert_eq!(profile["subject"], "git:dev@sensei.test");
        assert_eq!(profile["facets"]["F08"]["level"], 2);

        // Cleanup (workspace delete cascades sessions/tags; guidelines are
        // memories under the workspace — delete via workspace cascade check).
        sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
            .bind(pid)
            .execute(pg.pool())
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM sensei.folders_to_watch WHERE id = $1")
            .bind(root)
            .execute(pg.pool())
            .await
            .ok();
    }

    #[tokio::test]
    async fn no_scored_episodes_materializes_nothing() {
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        let pid = pg
            .create_workspace(&format!("_test:prof-empty-{}", uuid::Uuid::new_v4()), None, None)
            .await
            .unwrap();
        let task = Task::new(TaskKind::MaterializePersonProfile, "", &pid.to_string());
        assert_eq!(materialize_person_profile(&ctx, &task).await.unwrap(), 0);
        sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
            .bind(pid)
            .execute(pg.pool())
            .await
            .ok();
    }
}
