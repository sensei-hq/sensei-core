use super::*;
use crate::pg_store::WorkflowStatePatch;

// ── Extensions tests ───────────────────────────────────────────────

#[tokio::test]
async fn extension_create_and_list() {
    let s = pg_store().await;
    let name = format!("_test:ext_{}", uuid::Uuid::new_v4());
    let id = s
        .create_extension(&crate::pg_store::ExtensionRow {
            kind: "skill",
            name: &name,
            description: Some("test skill"),
            content: Some("# content"),
            scope: "global",
            source: "local",
        })
        .await
        .unwrap();
    let skills = s.list_extensions_by_kind("skill").await.unwrap();
    assert!(skills.iter().any(|e| e["name"] == name));
    s.delete_extension(&id).await.unwrap();
}

#[tokio::test]
async fn extension_historize_trigger() {
    let s = pg_store().await;
    let name = format!("_test:ext_hist_{}", uuid::Uuid::new_v4());
    let id = s
        .create_extension(&crate::pg_store::ExtensionRow {
            kind: "skill",
            name: &name,
            description: Some("v1"),
            content: None,
            scope: "global",
            source: "local",
        })
        .await
        .unwrap();
    s.update_extension(&id, Some("v2"), None).await.unwrap();
    let history = s.get_extension_history(&id).await.unwrap();
    assert!(history.len() >= 2, "historize trigger should create INSERT + UPDATE entries");
    s.delete_extension(&id).await.unwrap();
}

// ── Benchmark Reports tests ──────────────────────────────────────

#[tokio::test]
async fn benchmark_create_and_list() {
    let s = pg_store().await;
    let id = s
        .create_benchmark_report(&crate::pg_store::BenchmarkReportRow {
            folder_id: None,
            run_name: "_test:bench",
            strategy: "strategy_a",
            score: Some(95.5),
            tokens: Some(1000),
            elapsed_ms: Some(5000),
        })
        .await
        .unwrap();
    let reports = s.list_benchmark_reports().await.unwrap();
    assert!(reports.iter().any(|r| r["run_name"] == "_test:bench"));
    sqlx_core::query::query("DELETE FROM sensei.benchmark_reports WHERE id = $1")
        .bind(id)
        .execute(s.pool())
        .await
        .unwrap();
}

// ── Views tests ──────────────────────────────────────────────────

#[tokio::test]
async fn repositories_view() {
    let s = pg_store().await;
    // list_repositories returns git+subtree folders
    let repos = s.list_repositories().await.unwrap();
    // Just verify it doesn't error — content depends on seeded data
    // Just verify the query succeeds — content depends on seeded data
    let _ = repos;
}

// ── Reasoning Traces tests ───────────────────────────────────────

#[tokio::test]
async fn reasoning_trace_insert_and_get() {
    let s = pg_store().await;
    let pid = s.create_workspace("_test:rt_proj", None, None).await.unwrap();
    let tid = s
        .insert_reasoning_trace(&crate::pg_store::ReasoningTraceRow { workspace_id: Some(&pid), trigger_event: "pattern_emerging", trigger_detail: &serde_json::json!({}), models_used: &["gemma4:27b".into()], exchanges: &serde_json::json!([{"model":"gemma4","role":"proposer","content":"analyze"}]), consensus: &serde_json::json!({"conclusion":"adopt adapter pattern","confidence":0.9}) })
        .await
        .unwrap();
    let traces = s.get_reasoning_traces_by_workspace(&pid).await.unwrap();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0]["consensus"]["confidence"], 0.9);
    assert_eq!(traces[0]["trigger_event"], "pattern_emerging");
    sqlx_core::query::query("DELETE FROM inference.reasoning_traces WHERE id = $1")
        .bind(tid)
        .execute(s.pool())
        .await
        .unwrap();
    s.delete_workspace(&pid).await.unwrap();
}

// ── Services tests ───────────────────────────────────────────────

#[tokio::test]
async fn service_upsert_and_list() {
    let s = pg_store().await;
    let name = format!("_test:svc_{}", uuid::Uuid::new_v4());
    let id = s
        .upsert_service(&crate::pg_store::ServiceRow {
            name: &name,
            display_name: "Test MCP",
            kind: "data",
            protocol: "mcp",
            config: &serde_json::json!({"url":"http://localhost"}),
        })
        .await
        .unwrap();
    let svcs = s.list_services().await.unwrap();
    assert!(svcs.iter().any(|sv| sv["name"] == name));
    s.delete_service(&name).await.unwrap();
    let _ = id;
}

// ── Snapshots tests ──────────────────────────────────────────────

#[tokio::test]
async fn snapshot_create_and_get_latest() {
    let s = pg_store().await;
    let fid = create_test_folder(&s, &format!("snap_{}", uuid::Uuid::new_v4())).await;
    let sid = s.create_session(&fid, "snapshot test", None).await.unwrap();
    s.create_snapshot(&crate::pg_store::SnapshotRow {
        session_id: &sid,
        folder_id: &fid,
        kind: "manual",
        progress: "Step 1 done",
        next_step: Some("Do step 2"),
        completed_steps: &["Step 1".into()],
    })
    .await
    .unwrap();
    s.create_snapshot(&crate::pg_store::SnapshotRow {
        session_id: &sid,
        folder_id: &fid,
        kind: "checkpoint",
        progress: "Step 2 done",
        next_step: None,
        completed_steps: &["Step 1".into(), "Step 2".into()],
    })
    .await
    .unwrap();
    let latest = s.get_latest_snapshot(&sid).await.unwrap().unwrap();
    assert_eq!(latest["progress_summary"], "Step 2 done");
    assert_eq!(latest["kind"], "checkpoint");
    assert_eq!(latest["completed_steps"].as_array().unwrap().len(), 2);
}

// ── Workflow State tests ────────────────────────────────────────────

#[tokio::test]
async fn wf_upsert_and_get() {
    let s = pg_store().await;
    let p = "_test:wf:upsert";
    s.delete_workflow_state(p).await.unwrap();
    assert!(s.get_workflow_state(p).await.unwrap().is_none());
    s.upsert_workflow_state(
        p,
        &WorkflowStatePatch {
            phase: Some("ideate"),
            plan: None,
            task: None,
            issue: None,
            checkpoint: None,
            rules_hash: None,
        },
    )
    .await
    .unwrap();
    let state = s.get_workflow_state(p).await.unwrap().unwrap();
    assert_eq!(state["active_phase"], "ideate");
    assert!(state["active_task"].is_null());
    s.delete_workflow_state(p).await.unwrap();
}

#[tokio::test]
async fn wf_partial_update_preserves() {
    let s = pg_store().await;
    let p = "_test:wf:partial";
    s.delete_workflow_state(p).await.unwrap();
    s.upsert_workflow_state(
        p,
        &WorkflowStatePatch {
            phase: Some("build"),
            plan: Some("plan.md"),
            task: Some("task 1"),
            issue: Some(42),
            checkpoint: None,
            rules_hash: Some("hash123"),
        },
    )
    .await
    .unwrap();
    s.upsert_workflow_state(
        p,
        &WorkflowStatePatch {
            phase: Some("validate"),
            plan: None,
            task: None,
            issue: None,
            checkpoint: None,
            rules_hash: None,
        },
    )
    .await
    .unwrap();
    let state = s.get_workflow_state(p).await.unwrap().unwrap();
    assert_eq!(state["active_phase"], "validate");
    assert_eq!(state["active_plan"], "plan.md");
    assert_eq!(state["active_task"], "task 1");
    assert_eq!(state["active_issue"], 42);
    s.delete_workflow_state(p).await.unwrap();
}

#[tokio::test]
async fn wf_nonexistent_returns_none() {
    let s = pg_store().await;
    assert!(s.get_workflow_state("_test:wf:none").await.unwrap().is_none());
}

#[tokio::test]
async fn wf_delete() {
    let s = pg_store().await;
    let p = "_test:wf:delete";
    s.upsert_workflow_state(
        p,
        &WorkflowStatePatch {
            phase: Some("ideate"),
            plan: None,
            task: None,
            issue: None,
            checkpoint: None,
            rules_hash: None,
        },
    )
    .await
    .unwrap();
    s.delete_workflow_state(p).await.unwrap();
    assert!(s.get_workflow_state(p).await.unwrap().is_none());
}

// ── Tags tests ────────────────────────────────────────────────────

#[tokio::test]
async fn tag_add_and_list() {
    let s = pg_store().await;
    let tag = "_test:tag_add:rust";
    s.add_tag(tag, Some("stack")).await.unwrap();
    let tags = s.list_tags().await.unwrap();
    assert!(tags.iter().any(|(t, c)| t == tag && c.as_deref() == Some("stack")));
    s.remove_tag(tag).await.unwrap();
}

#[tokio::test]
async fn tag_add_without_category() {
    let s = pg_store().await;
    let tag = "_test:tag_nocat:misc";
    s.add_tag(tag, None).await.unwrap();
    let tags = s.list_tags().await.unwrap();
    assert!(tags.iter().any(|(t, c)| t == tag && c.is_none()));
    s.remove_tag(tag).await.unwrap();
}

#[tokio::test]
async fn tag_add_duplicate_is_upsert() {
    let s = pg_store().await;
    let tag = "_test:tag_dup:ts";
    s.add_tag(tag, Some("stack")).await.unwrap();
    s.add_tag(tag, Some("language")).await.unwrap(); // update category
    let tags = s.list_tags().await.unwrap();
    let found: Vec<_> = tags.iter().filter(|(t, _)| t == tag).collect();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].1.as_deref(), Some("language"));
    s.remove_tag(tag).await.unwrap();
}

#[tokio::test]
async fn tag_remove() {
    let s = pg_store().await;
    let tag = "_test:tag_rm:go";
    s.add_tag(tag, Some("stack")).await.unwrap();
    s.remove_tag(tag).await.unwrap();
    let tags = s.list_tags().await.unwrap();
    assert!(!tags.iter().any(|(t, _)| t == tag));
}

#[tokio::test]
async fn tag_remove_nonexistent_is_noop() {
    let s = pg_store().await;
    s.remove_tag("_test:tag_rm_noop:xyz").await.unwrap();
}

#[tokio::test]
async fn tag_list_by_category() {
    let s = pg_store().await;
    let t1 = "_test:tag_cat:rust";
    let t2 = "_test:tag_cat:ts";
    let t3 = "_test:tag_cat:active";
    s.add_tag(t1, Some("stack")).await.unwrap();
    s.add_tag(t2, Some("stack")).await.unwrap();
    s.add_tag(t3, Some("status")).await.unwrap();
    let stack_tags = s.list_tags_by_category("stack").await.unwrap();
    assert!(stack_tags.contains(&t1.to_string()));
    assert!(stack_tags.contains(&t2.to_string()));
    assert!(!stack_tags.contains(&t3.to_string()));
    s.remove_tag(t1).await.unwrap();
    s.remove_tag(t2).await.unwrap();
    s.remove_tag(t3).await.unwrap();
}

// ── Schema tests ─────────────────────────────────────────────────

#[tokio::test]
async fn memories_table_exists() {
    let store = PgStore::connect_test().await.unwrap();
    let row: (bool,) = query_as(
            "SELECT EXISTS(SELECT 1 FROM information_schema.tables WHERE table_schema = 'sensei' AND table_name = 'memories')"
        )
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert!(row.0, "sensei.memories table must exist — run `dbd apply` first");
}

// ── Knowledge Sources tests ───────────────────────────────────────

#[tokio::test]
async fn knowledge_source_crud_roundtrip() {
    let pg = PgStore::test_store().await;
    let id = pg
        .create_knowledge_source(&NewKnowledgeSource {
            kind: "hive_mind".into(),
            name: "Org Dōjō".into(),
            url: "https://dojo.example".into(),
            namespace_id: None,
            direction: "both".into(),
        })
        .await
        .unwrap();

    let all = pg.list_knowledge_sources().await.unwrap();
    assert!(all.iter().any(|s| s.id == id && s.last_seq == 0 && s.enabled));

    pg.set_source_cursor(&id, 42).await.unwrap();
    let one = pg.get_knowledge_source(&id).await.unwrap().unwrap();
    assert_eq!(one.last_seq, 42);
    assert_eq!(one.direction, "both");

    assert!(pg.delete_knowledge_source(&id).await.unwrap());
    assert!(pg.get_knowledge_source(&id).await.unwrap().is_none());
}

// ── Orphaned backends ─────────────────────────────────────────────

/// A query whose daemon is gone must not keep running on the server.
///
/// Postgres only notices a vanished client when it next writes to it, so a
/// long statement outlives the process that issued it. On 2026-11-27 a folder
/// delete from a daemon that had already exited ran for 47 minutes, and its
/// locks held the restarted daemon's boot (and with it every HTTP request)
/// for as long. The pool's connections must ask Postgres to check.
#[tokio::test]
async fn a_query_whose_client_is_gone_is_aborted_by_the_server() {
    use sqlx_core::connection::Connection;
    let s = pg_store().await;
    let tag = format!("orphan-probe-{}", uuid::Uuid::now_v7().simple());
    let conn = s.pool().acquire().await.unwrap().detach();
    let sql = format!("select pg_sleep(120), '{tag}'");
    let running = tokio::spawn(async move {
        let mut conn = conn;
        let _ = sqlx_core::query::query(&sql).execute(&mut conn).await;
        let _ = conn.close().await;
    });
    let count = |s: &crate::pg_store::PgStore, tag: String| {
        let pool = s.pool().clone();
        async move {
            let (n,): (i64,) = sqlx_core::query_as::query_as(
                "select count(*) from pg_stat_activity
                  where query like '%' || $1 || '%' and pid <> pg_backend_pid()",
            )
            .bind(tag)
            .fetch_one(&pool)
            .await
            .unwrap();
            n
        }
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while count(&s, tag.clone()).await == 0 {
        assert!(std::time::Instant::now() < deadline, "the probe query never started");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    // The client vanishes mid-statement: its socket closes, nothing is sent.
    running.abort();
    let _ = running.await;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if count(&s, tag.clone()).await == 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the server kept running a query whose client is gone"
        );
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

/// #545: a foreign key that cascades (or nulls) on delete runs one lookup on
/// the referencing table per deleted parent row. Without an index whose leading
/// columns are the key's, each lookup is a sequential scan, and removing one
/// worktree's folder (tens of thousands of nodes) took 47 minutes on
/// `call_sites.from_node_id`. Every such key in the daemon's schemas is indexed.
#[tokio::test]
async fn every_cascading_foreign_key_has_a_covering_index() {
    let s = pg_store().await;
    let unindexed: Vec<String> = sqlx_core::query_scalar::query_scalar(
        "select format('%s(%s) -> %s', c.conrelid::regclass, cols.names, c.confrelid::regclass)
           from pg_constraint c
           join pg_namespace n on n.oid = c.connamespace
           cross join lateral (
             select string_agg(a.attname, ', ' order by k.ord) as names
               from unnest(c.conkey) with ordinality k(attnum, ord)
               join pg_attribute a on a.attrelid = c.conrelid and a.attnum = k.attnum) cols
          where c.contype = 'f'
            and c.confdeltype in ('c', 'n', 'd')
            and n.nspname in ('sensei', 'activity', 'inference', 'relay', 'relay_archive')
            and not exists (
              select 1 from pg_index i
               where i.indrelid = c.conrelid
                 and (i.indkey::int2[])[0:cardinality(c.conkey) - 1] @> c.conkey
                 and (i.indkey::int2[])[0:cardinality(c.conkey) - 1] <@ c.conkey)
          order by 1",
    )
    .fetch_all(s.pool())
    .await
    .unwrap();
    assert!(
        unindexed.is_empty(),
        "cascading foreign keys without a covering index: {unindexed:#?}"
    );
}
