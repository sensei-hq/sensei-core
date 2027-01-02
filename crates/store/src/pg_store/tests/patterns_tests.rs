use super::*;

// ── Detected Patterns tests ────────────────────────────────────────

#[tokio::test]
async fn pattern_upsert_and_list() {
    let s = pg_store().await;
    let suffix = format!("pat_upsert_{}", uuid::Uuid::new_v4());
    let (proj_id, fid) = create_test_workspace_and_folder(&s, &suffix).await;
    let instances =
        serde_json::json!([{"file":"src/lib.rs","line":10},{"file":"src/main.rs","line":20}]);
    let pat_id = s
        .upsert_pattern(&crate::pg_store::PatternRow {
            workspace_id: &proj_id,
            folder_id: Some(&fid),
            name: "_test:Adapter",
            is_anti: false,
            confidence: Some(0.85),
            instances: &instances,
        })
        .await
        .unwrap();
    let patterns = s.list_patterns_by_folder(&fid).await.unwrap();
    assert!(patterns.iter().any(|p| p["name"] == "_test:Adapter" && p["instance_count"] == 2));
    // cleanup
    sqlx_core::query::query("DELETE FROM inference.detected_patterns WHERE id = $1")
        .bind(pat_id)
        .execute(s.pool())
        .await
        .unwrap();
    sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
        .bind(proj_id)
        .execute(s.pool())
        .await
        .ok();
}

#[tokio::test]
async fn pattern_promote() {
    let s = pg_store().await;
    let suffix = format!("pat_promote_{}", uuid::Uuid::new_v4());
    let (proj_id, fid) = create_test_workspace_and_folder(&s, &suffix).await;
    let pat_id = s
        .upsert_pattern(&crate::pg_store::PatternRow {
            workspace_id: &proj_id,
            folder_id: Some(&fid),
            name: "_test:Factory",
            is_anti: false,
            confidence: None,
            instances: &serde_json::json!([]),
        })
        .await
        .unwrap();
    s.promote_pattern(&pat_id, "rule").await.unwrap();
    let patterns = s.list_patterns_by_folder(&fid).await.unwrap();
    let p = patterns.iter().find(|p| p["id"] == pat_id.to_string()).unwrap();
    assert_eq!(p["lifecycle"], "rule");
    sqlx_core::query::query("DELETE FROM inference.detected_patterns WHERE id = $1")
        .bind(pat_id)
        .execute(s.pool())
        .await
        .unwrap();
    sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
        .bind(proj_id)
        .execute(s.pool())
        .await
        .ok();
}

#[tokio::test]
async fn pattern_upsert_updates_existing() {
    let s = pg_store().await;
    let suffix = format!("pat_dup_{}", uuid::Uuid::new_v4());
    let (proj_id, fid) = create_test_workspace_and_folder(&s, &suffix).await;
    let id1 = s
        .upsert_pattern(&crate::pg_store::PatternRow {
            workspace_id: &proj_id,
            folder_id: Some(&fid),
            name: "_test:Singleton",
            is_anti: false,
            confidence: Some(0.5),
            instances: &serde_json::json!([{"file":"a.rs"}]),
        })
        .await
        .unwrap();
    let id2 = s
        .upsert_pattern(&crate::pg_store::PatternRow {
            workspace_id: &proj_id,
            folder_id: Some(&fid),
            name: "_test:Singleton",
            is_anti: false,
            confidence: Some(0.9),
            instances: &serde_json::json!([{"file":"a.rs"},{"file":"b.rs"}]),
        })
        .await
        .unwrap();
    assert_eq!(id1, id2); // same row updated
    let patterns = s.list_patterns_by_folder(&fid).await.unwrap();
    let p = patterns.iter().find(|p| p["name"] == "_test:Singleton").unwrap();
    assert_eq!(p["instance_count"], 2);
    sqlx_core::query::query("DELETE FROM inference.detected_patterns WHERE id = $1")
        .bind(id1)
        .execute(s.pool())
        .await
        .unwrap();
    sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
        .bind(proj_id)
        .execute(s.pool())
        .await
        .ok();
}

#[tokio::test]
async fn pattern_upsert_merges_across_folders_in_same_workspace() {
    // #82: patterns are workspace-scoped. Two folders in the same workspace
    // upserting the same pattern name collapse into a single row — the
    // second upsert updates the first row's instances/folder_id locus.
    let s = pg_store().await;
    let suffix = format!("pat_workspace_scope_{}", uuid::Uuid::new_v4());
    let (proj_id, fid_a) = create_test_workspace_and_folder(&s, &suffix).await;
    let fid_b = create_test_folder(&s, &format!("{}_b", suffix)).await;
    s.set_folder_workspace(&fid_b, &proj_id, "root", None).await.unwrap();

    let id_a = s
        .upsert_pattern(&crate::pg_store::PatternRow {
            workspace_id: &proj_id,
            folder_id: Some(&fid_a),
            name: "_test:Shared",
            is_anti: false,
            confidence: None,
            instances: &serde_json::json!([{"file":"a.rs"}]),
        })
        .await
        .unwrap();
    let id_b = s
        .upsert_pattern(&crate::pg_store::PatternRow {
            workspace_id: &proj_id,
            folder_id: Some(&fid_b),
            name: "_test:Shared",
            is_anti: false,
            confidence: None,
            instances: &serde_json::json!([{"file":"b.rs"},{"file":"b2.rs"}]),
        })
        .await
        .unwrap();
    assert_eq!(id_a, id_b, "same (workspace_id, name) must merge into one row");

    // The row's instances reflect the latest upsert; folder_id follows too.
    let (count, locus): (i32, uuid::Uuid) = sqlx_core::query_as::query_as(
        "SELECT instance_count, folder_id FROM inference.detected_patterns WHERE id = $1",
    )
    .bind(id_a)
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert_eq!(count, 2);
    assert_eq!(locus, fid_b, "folder_id is the latest upsert's locus");

    // cleanup
    sqlx_core::query::query("DELETE FROM inference.detected_patterns WHERE id = $1")
        .bind(id_a)
        .execute(s.pool())
        .await
        .unwrap();
    sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
        .bind(proj_id)
        .execute(s.pool())
        .await
        .ok();
}

// ── Corrections aggregation tests ──────────────────────────────────

#[tokio::test]
async fn correction_upsert_is_idempotent_by_signature() {
    // Prunes by keep-set, which deletes every OTHER test's corrections.
    let s = pg_store().await;
    let p = uuid::Uuid::new_v4();
    let sig = format!("corr-test-{}", uuid::Uuid::new_v4());
    let row = sensei_model::corrections::CorrectionRow {
        signature: sig.clone(),
        text: "Use $state for reactive locals".into(),
        suggestion: Some("Reinforce the svelte5 memory".into()),
        count: 3,
        workspace_ids: vec![p],
        last_seen: chrono::Utc::now(),
        memory_id: None,
        instances: serde_json::json!([{"session_id": "s1", "ts": 1, "prompt": "use $state"}]),
    };
    let id1 = s.upsert_correction(&row).await.unwrap();
    let mut row2 = row.clone();
    row2.count = 4;
    let id2 = s.upsert_correction(&row2).await.unwrap();
    assert_eq!(id1, id2, "same signature updates the same row");

    let global = s.list_corrections().await.unwrap();
    let found = global["corrections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id1.to_string())
        .unwrap()
        .clone();
    assert_eq!(found["count"], 4);
    assert_eq!(found["text"], "Use $state for reactive locals");

    // the workspace-scoped read exercises the `$1 = ANY(workspace_ids)` filter.
    let scoped = s.list_corrections_for_workspace(&p).await.unwrap();
    assert!(
        scoped["corrections"].as_array().unwrap().iter().any(|c| c["id"] == id1.to_string()),
        "per-workspace read returns a correction tagged with that workspace"
    );

    // prune keeping our signature → the row survives.
    s.delete_corrections_not_in(std::slice::from_ref(&sig)).await.unwrap();
    let kept = s.list_corrections().await.unwrap();
    assert!(
        kept["corrections"].as_array().unwrap().iter().any(|c| c["id"] == id1.to_string()),
        "a kept signature survives the prune"
    );

    // prune excluding our signature → the row is deleted (also leaves the
    // test DB clean — this clears the derived corrections table).
    s.delete_corrections_not_in(&["corr-nope".to_string()]).await.unwrap();
    let after = s.list_corrections().await.unwrap();
    assert!(
        !after["corrections"].as_array().unwrap().iter().any(|c| c["id"] == id1.to_string()),
        "a signature not in the keep set is pruned"
    );
}

/// The Metrics read asked the narration cache once per metric — 28 sequential
/// `UPDATE … RETURNING` per page load (median 1.37 s each in the slow log). One
/// statement now reads every key: each hit's copy, keyed, its `last_used_at`
/// bumped so hot copy stays warm; a miss is absent.
#[tokio::test]
async fn the_narration_cache_reads_many_keys_in_one_statement_and_bumps_the_hits() {
    let s = pg_store().await;
    let kind = format!("_test_kind_{}", uuid::Uuid::new_v4());
    for (hash, detail) in [("h1", "one"), ("h2", "two")] {
        s.upsert_narration_cache(&crate::pg_store::NarrationRow {
            kind: &kind,
            facts_hash: hash,
            title: "t",
            detail,
            model_provider: None,
            model_id: None,
        })
        .await;
    }
    sqlx_core::query::query(
        "UPDATE sensei.narration_cache SET last_used_at = now() - interval '1 day' WHERE kind = $1",
    )
    .bind(&kind)
    .execute(s.pool())
    .await
    .unwrap();

    let got = s.get_narration_cache_many(&[(&kind, "h1"), (&kind, "missing"), (&kind, "h2")]).await;
    let fresh: Vec<(String, bool)> = query_as(
        "SELECT facts_hash, last_used_at > now() - interval '1 minute' FROM sensei.narration_cache
          WHERE kind = $1 ORDER BY facts_hash",
    )
    .bind(&kind)
    .fetch_all(s.pool())
    .await
    .unwrap();
    sqlx_core::query::query("DELETE FROM sensei.narration_cache WHERE kind = $1")
        .bind(&kind)
        .execute(s.pool())
        .await
        .ok();

    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(
        got.get(&(kind.clone(), "h1".to_string())),
        Some(&("t".to_string(), "one".to_string()))
    );
    assert_eq!(
        got.get(&(kind.clone(), "h2".to_string())),
        Some(&("t".to_string(), "two".to_string()))
    );
    assert_eq!(fresh, vec![("h1".to_string(), true), ("h2".to_string(), true)]);
}

#[tokio::test]
async fn derived_patterns_auto_promote_after_consistent_usage_store() {
    // M10/#103: suggested patterns at/over the instance threshold
    // auto-promote to rule; below-threshold and user-overridden (gap)
    // rows are untouched.
    let s = pg_store().await;
    let suffix = format!("pat_auto_{}", uuid::Uuid::new_v4());
    let (proj_id, fid) = create_test_workspace_and_folder(&s, &suffix).await;
    let seed = |name: &'static str, n: usize| {
        let s = &s;
        let instances: Vec<serde_json::Value> =
            (0..n).map(|i| serde_json::json!({"i": i})).collect();
        let instances = serde_json::Value::Array(instances);
        async move {
            s.upsert_pattern(&crate::pg_store::PatternRow {
                workspace_id: &proj_id,
                folder_id: Some(&fid),
                name,
                is_anti: false,
                confidence: None,
                instances: &instances,
            })
            .await
            .unwrap()
        }
    };
    let hot = seed("_test:derived-hot", 6).await;
    let thin = seed("_test:derived-thin", 2).await;
    let overridden = seed("_test:derived-gap", 9).await;
    s.promote_pattern(&overridden, "gap").await.unwrap();

    let promoted = s.auto_promote_derived_patterns(&proj_id, 5).await.unwrap();
    assert_eq!(promoted, 1, "only the hot suggested row promotes");
    let patterns = s.list_patterns_by_folder(&fid).await.unwrap();
    let lc = |id: uuid::Uuid| {
        patterns
            .iter()
            .find(|p| p["id"] == id.to_string())
            .map(|p| p["lifecycle"].as_str().unwrap_or_default().to_string())
    };
    assert_eq!(lc(hot).as_deref(), Some("rule"));
    assert_eq!(lc(thin).as_deref(), Some("suggested"), "below threshold stays");
    assert_eq!(lc(overridden).as_deref(), Some("gap"), "user override wins over threshold");

    for id in [hot, thin, overridden] {
        sqlx_core::query::query("DELETE FROM inference.detected_patterns WHERE id = $1")
            .bind(id)
            .execute(s.pool())
            .await
            .ok();
    }
    sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
        .bind(proj_id)
        .execute(s.pool())
        .await
        .ok();
}

#[tokio::test]
async fn pattern_choice_read_back_and_never_reasked() {
    // M10/#112: record a choice, read it back (the next session's
    // lookup), and confirm a re-choice replaces the single row.
    let s = pg_store().await;
    let suffix = format!("pat_choice_{}", uuid::Uuid::new_v4());
    let (proj_id, _fid) = create_test_workspace_and_folder(&s, &suffix).await;
    assert_eq!(s.pattern_choice(&proj_id, "caching-layer").await.unwrap(), None);

    s.record_pattern_choice(&proj_id, "caching-layer", "redis").await.unwrap();
    assert_eq!(
        s.pattern_choice(&proj_id, "caching-layer").await.unwrap().as_deref(),
        Some("redis"),
        "read back instead of re-asked"
    );

    s.record_pattern_choice(&proj_id, "caching-layer", "in-process lru").await.unwrap();
    assert_eq!(
        s.pattern_choice(&proj_id, "caching-layer").await.unwrap().as_deref(),
        Some("in-process lru"),
        "a new choice replaces the old one"
    );
    let n: (i64,) = sqlx_core::query_as::query_as(
        "SELECT count(*) FROM sensei.pattern_choices WHERE workspace_id = $1 AND decision_key = $2",
    )
    .bind(proj_id)
    .bind("caching-layer")
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert_eq!(n.0, 1, "still one row per decision key");

    sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id = $1")
        .bind(proj_id)
        .execute(s.pool())
        .await
        .ok();
}
