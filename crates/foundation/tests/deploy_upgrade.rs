//! An installed daemon upgrades its database with `database::deploy_to`. These
//! tests start from a database an OLDER release left behind and deploy this
//! release's design over it — the path every `brew upgrade` takes, which a
//! deploy onto an empty database never exercises.
//!
//! Each test makes its own scratch database on the `TEST_DATABASE_URL` server
//! (default `sensei_test`'s, the monorepo's throwaway) and drops it after. They
//! are `#[ignore]`d because bootstrap's suite runs without Postgres elsewhere
//! (the no-DB coverage job). No CI job runs them since the core split; run them by
//! hand: `cargo test -p sensei-foundation --test deploy_upgrade -- --ignored`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn server_url() -> String {
    std::env::var("TEST_DATABASE_URL").unwrap_or_else(|_| {
        format!("postgresql://localhost:{}/sensei_test", sensei_foundation::DEFAULT_POSTGRES_PORT)
    })
}

/// `server_url` with its database swapped for `db`.
fn url_for(db: &str) -> String {
    let url = server_url();
    let (base, _) = url.rsplit_once('/').expect("a database URL names its database");
    format!("{base}/{db}")
}

fn psql(db: &str, sql: &str) -> String {
    let out = Command::new("psql")
        .args([&url_for(db), "-v", "ON_ERROR_STOP=1", "-Atc", sql])
        .output()
        .expect("psql runs");
    assert!(out.status.success(), "psql failed on {sql}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A scratch database, dropped when the test ends.
struct Scratch(String);

impl Scratch {
    fn new(name: &str) -> Self {
        let db = format!("sensei_deploy_{name}_{}", std::process::id());
        psql("postgres", &format!("drop database if exists {db}"));
        psql("postgres", &format!("create database {db}"));
        Scratch(db)
    }
    fn url(&self) -> String {
        url_for(&self.0)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = Command::new("psql")
            .args([
                &url_for("postgres"),
                "-c",
                &format!("drop database if exists {} with (force)", self.0),
            ])
            .output();
    }
}

fn design_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../database")
}

#[tokio::test]
#[ignore = "needs Postgres — run by hand with --ignored; no CI job runs these"]
async fn an_enum_an_older_release_created_gains_the_values_this_release_added() {
    let db = Scratch::new("enum");
    let backups = tempfile::tempdir().unwrap();
    // v0.11.0's model_capability: no `decision`, which this release's seed uses.
    psql(
        &db.0,
        "create schema sensei; \
         create type sensei.model_capability as enum \
           ('chat', 'reasoning', 'embed', 'classify', 'summarize', 'vision', 'audio', 'image')",
    );

    sensei_foundation::database::deploy_to(&db.url(), &design_dir(), backups.path())
        .await
        .expect("an upgrade deploys over the older database");

    let values = psql(&db.0, "select enum_range(null::sensei.model_capability)::text");
    assert!(values.contains("decision"), "model_capability after the upgrade: {values}");
}

// Issue #33: the four `apply/before` enum hooks add their value before the
// reconcile runs, and the reconcile's own planned `ADD VALUE` (no
// `IF NOT EXISTS`) then fails on databases predating the value. One test
// per hooked enum, each starting from the type without its hooked value.
#[tokio::test]
#[ignore = "needs Postgres — rust.yml runs these with --ignored"]
async fn a_tracker_kind_without_gitlab_or_github_gains_both_on_upgrade() {
    let db = Scratch::new("tracker_kind");
    let backups = tempfile::tempdir().unwrap();
    psql(&db.0, "create schema sensei; create type sensei.tracker_kind as enum ('jira')");

    sensei_foundation::database::deploy_to(&db.url(), &design_dir(), backups.path())
        .await
        .expect("an upgrade deploys over the older database");

    let values = psql(&db.0, "select enum_range(null::sensei.tracker_kind)::text");
    assert_eq!(values, "{jira,gitlab,github}", "tracker_kind after the upgrade: {values}");
}

#[tokio::test]
#[ignore = "needs Postgres — rust.yml runs these with --ignored"]
async fn a_writeback_status_without_not_private_gains_it_on_upgrade() {
    let db = Scratch::new("writeback");
    let backups = tempfile::tempdir().unwrap();
    psql(
        &db.0,
        "create schema sensei; create type sensei.tracker_writeback_status as enum \
           ('ok', 'forbidden', 'field_invalid', 'comment_removed', 'not_found', \
            'rate_limited', 'error')",
    );

    sensei_foundation::database::deploy_to(&db.url(), &design_dir(), backups.path())
        .await
        .expect("an upgrade deploys over the older database");

    let values = psql(&db.0, "select enum_range(null::sensei.tracker_writeback_status)::text");
    assert!(values.ends_with("not_private}"), "tracker_writeback_status after: {values}");
}

#[tokio::test]
#[ignore = "needs Postgres — rust.yml runs these with --ignored"]
async fn a_task_kind_without_classify_turn_intent_gains_it_on_upgrade() {
    let db = Scratch::new("task_kind");
    let backups = tempfile::tempdir().unwrap();
    psql(
        &db.0,
        "create schema sensei; create type sensei.task_execution_kind as enum \
           ('scan_root', 'scan_git_history', 'process_git_folder', 'process_folder', \
            'process_file', 'process_manifest', 'process_repo_files', 'compile_projects', \
            'build_core', 'delete_file', 'delete_folder', 'branch_switch', 'extract_deps', \
            'embed_nodes', 'detect_communities', 'resolve_libs', 'import_lib', \
            'index_library', 'index_library_page', 'ingest_captures', 'ingest_capture', \
            'finalize_transcript_wave', 'analyze_workspace', 'analyze_session_process', \
            'reconcile_repo_metadata', 'compute_workspace_metrics', 'compute_group_metrics', \
            'compute_health', 'backfill_coverage', 'measure_verdicts', \
            'classify_pending_verdicts', 'aggregate_corrections', 'aggregate_tool_insights', \
            'consolidate_governance', 'warm_narration_cache', 'learn_playbooks', \
            'scan_doc_drift', 'publish_relay_segments', 'advance_run', 'publish_run', \
            'tracker_discover', 'discover_library', 'measure_complexity', \
            'build_connections', 'resolve_edges', 'plan_metric_days', 'compute_metrics', \
            'reconcile_identity', 'backfill_transcripts', 'backfill_transcript_file', \
            'import_dbd_schema', 'derive_orm_schema')",
    );

    sensei_foundation::database::deploy_to(&db.url(), &design_dir(), backups.path())
        .await
        .expect("an upgrade deploys over the older database");

    let values = psql(&db.0, "select enum_range(null::sensei.task_execution_kind)::text");
    assert!(values.ends_with("classify_turn_intent}"), "task_execution_kind after: {values}");
}

#[tokio::test]
#[ignore = "needs Postgres — run by hand with --ignored; no CI job runs these"]
async fn a_session_signal_kind_an_older_release_created_gains_the_phase_kinds() {
    let db = Scratch::new("signal_kind");
    let backups = tempfile::tempdir().unwrap();
    // The 15 labels before ticket phase inference (spec ticket-phase-inference P1).
    psql(
        &db.0,
        "create schema sensei; \
         create type sensei.session_signal_kind as enum \
           ('slice', 'prompt', 'code_edit', 'build_ok', 'build_fail', 'test_ok', 'test_fail', \
            'run_unknown', 'unclassified_fail', 'unmatched_call', 'pr_created', 'pushed', \
            'task_tick', 'review', 'review_fix')",
    );

    sensei_foundation::database::deploy_to(&db.url(), &design_dir(), backups.path())
        .await
        .expect("an upgrade deploys over the older database");

    let values = psql(&db.0, "select enum_range(null::sensei.session_signal_kind)::text");
    assert!(
        values.ends_with(",phase_marker,spec_edit}"),
        "session_signal_kind after the upgrade: {values}"
    );
}

#[tokio::test]
#[ignore = "needs Postgres — run by hand with --ignored; no CI job runs these"]
async fn a_tracker_metric_an_older_release_created_gains_the_phase_metrics() {
    let db = Scratch::new("tracker_metric");
    let backups = tempfile::tempdir().unwrap();
    // The 34 labels before ticket phase inference (spec ticket-phase-inference P7).
    psql(
        &db.0,
        "create schema sensei; \
         create type sensei.tracker_metric as enum \
           ('sessions', 'active_hours', 'claude_hours', 'user_hours', 'wall_hours', \
            'cycle_hours', 'tokens_fresh', 'cache_read', 'cache_write', 'tokens_out', \
            'tokens_reasoning', 'metered_cost', 'api_cost', 'compile_defects', 'test_defects', \
            'review_fixes', 'escaped_task_defects', 'review_defects', 'total_defects', \
            'build_runs', 'rework_cycles', 'prompts', 'testing_efficiency', 'review_efficiency', \
            'build_failure_rate', 'on_hold_ratio', 'post_review_rework_ratio', \
            'mean_build_recovery_minutes', 'on_hold_minutes', 'rework_minutes', \
            'worked_minutes', 'execution_hours', 'lead_hours', 'cost_per_prompt_cycle')",
    );

    sensei_foundation::database::deploy_to(&db.url(), &design_dir(), backups.path())
        .await
        .expect("an upgrade deploys over the older database");

    let values = psql(&db.0, "select enum_range(null::sensei.tracker_metric)::text");
    assert!(
        values.ends_with(
            ",cost_per_prompt_cycle,analyze_minutes,plan_minutes,execute_minutes,review_minutes}"
        ),
        "tracker_metric after the upgrade: {values}"
    );
}

#[tokio::test]
#[ignore = "needs Postgres — run by hand with --ignored; no CI job runs these"]
async fn a_fresh_install_from_the_schema_inside_the_binary_gets_the_whole_schema_and_its_seed() {
    // What an installed binary deploys: the schema compiled into it, not the
    // repo's database/ folder (which a user does not have) and not a download
    // from the private source repo (which a user cannot reach).
    let db = Scratch::new("embedded");
    let backups = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let schema = sensei_foundation::schema::materialize(&scratch.path().join("v0.0.0"))
        .expect("the embedded schema is written out");

    sensei_foundation::database::deploy_to(&db.url(), &schema, backups.path())
        .await
        .expect("the embedded schema deploys onto an empty database");

    assert_eq!(psql(&db.0, "select to_regclass('sensei.folders') is not null"), "t");
    assert_eq!(psql(&db.0, "select to_regclass('sensei.graph_placement') is not null"), "t");
    assert_eq!(psql(&db.0, "select count(*) > 0 from sensei.reason_codes"), "t");
    assert_eq!(psql(&db.0, "select count(*) > 0 from sensei.rule_packs"), "t");
}

#[tokio::test]
#[ignore = "needs Postgres — run by hand with --ignored; no CI job runs these"]
async fn a_fresh_install_gets_the_whole_schema_and_its_seed() {
    let db = Scratch::new("fresh");
    let backups = tempfile::tempdir().unwrap();

    sensei_foundation::database::deploy_to(&db.url(), &design_dir(), backups.path())
        .await
        .expect("a deploy onto an empty database succeeds");

    // A table, a view, a function and seeded rows: every kind of object the
    // install path has to create, not only the tables reconcile diffs.
    assert_eq!(psql(&db.0, "select to_regclass('sensei.folders') is not null"), "t");
    assert_eq!(psql(&db.0, "select to_regclass('sensei.graph_placement') is not null"), "t");
    assert_eq!(
        psql(&db.0, "select count(*) > 0 from pg_proc where proname = 'resolution_quality'"),
        "t"
    );
    assert_eq!(psql(&db.0, "select count(*) > 0 from sensei.reason_codes"), "t");
}

#[tokio::test]
#[ignore = "needs Postgres — run by hand with --ignored; no CI job runs these"]
async fn a_column_the_design_dropped_is_backed_up_before_it_goes() {
    let db = Scratch::new("drop");
    let backups = tempfile::tempdir().unwrap();
    let (url, design) = (db.url(), design_dir());
    let deploy = || sensei_foundation::database::deploy_to(&url, &design, backups.path());
    deploy().await.expect("the first deploy");
    // A column an older release had and this design no longer declares.
    psql(
        &db.0,
        "alter table sensei.reason_codes add column retired_note text; \
         update sensei.reason_codes set retired_note = 'kept-by-the-backup'",
    );

    deploy().await.expect("the upgrade drops the retired column");

    let column = psql(
        &db.0,
        "select count(*) from pg_attribute \
         where attrelid = 'sensei.reason_codes'::regclass and attname = 'retired_note' and not attisdropped",
    );
    assert_eq!(column, "0", "the retired column is gone");
    let saved: Vec<_> = walk(backups.path())
        .into_iter()
        .filter(|f| {
            std::fs::read(f)
                .is_ok_and(|b| String::from_utf8_lossy(&b).contains("kept-by-the-backup"))
        })
        .collect();
    assert_eq!(
        saved.len(),
        1,
        "one backup holds the dropped column's data: {:?}",
        walk(backups.path())
    );
    // The file is the table's CSV and nothing else: psql's own status line
    // (`COPY n`) shares its stdout, so a lost `-q` would corrupt the backup.
    let csv = std::fs::read_to_string(&saved[0]).unwrap();
    assert!(csv.starts_with("domain,code,"), "a CSV header first: {csv}");
    assert!(!csv.lines().any(|l| l.starts_with("COPY ")), "no psql status line: {csv}");
}

#[tokio::test]
#[ignore = "needs Postgres — run by hand with --ignored; no CI job runs these"]
async fn a_deploy_that_drops_nothing_writes_no_backup() {
    let db = Scratch::new("nodrop");
    let backups = tempfile::tempdir().unwrap();
    sensei_foundation::database::deploy_to(&db.url(), &design_dir(), backups.path()).await.unwrap();
    sensei_foundation::database::deploy_to(&db.url(), &design_dir(), backups.path()).await.unwrap();
    assert!(walk(backups.path()).is_empty(), "backups: {:?}", walk(backups.path()));
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// A design of one table and one view over it, in `dir`: v1's table has
/// `legacy`, and its view reads it; v2 drops the column and the view no longer
/// reads it — the shape of `folders.project_id` between 0.11 and 0.12, which
/// thirteen of 0.11's views read.
fn small_design(dir: &Path, legacy: bool) {
    let ddl = dir.join("ddl");
    std::fs::create_dir_all(ddl.join("table/app")).unwrap();
    std::fs::create_dir_all(ddl.join("view/app")).unwrap();
    std::fs::write(
        dir.join("design.yaml"),
        "project:\n  name: upgrade_fixture\nsource:\n  dialect: postgresql\nschemas:\n  - app\n",
    )
    .unwrap();
    let (column, read) = if legacy { (", legacy text", ", legacy") } else { ("", "") };
    std::fs::write(
        ddl.join("table/app/items.ddl"),
        format!("create table if not exists app.items (\n  id int primary key\n{column}\n);\n"),
    )
    .unwrap();
    std::fs::write(
        ddl.join("view/app/item_list.ddl"),
        format!("create or replace view app.item_list as\nselect id{read} from app.items;\n"),
    )
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Postgres — run by hand with --ignored; no CI job runs these"]
async fn a_column_an_older_release_s_views_read_is_dropped_once_they_are_replaced() {
    let db = Scratch::new("viewdep");
    let backups = tempfile::tempdir().unwrap();
    let (v1, v2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    small_design(v1.path(), true);
    small_design(v2.path(), false);
    sensei_foundation::database::deploy_to(&db.url(), v1.path(), backups.path())
        .await
        .expect("v1 deploys");
    psql(&db.0, "insert into app.items values (1, 'from-v1')");

    sensei_foundation::database::deploy_to(&db.url(), v2.path(), backups.path())
        .await
        .expect("v2 replaces the view, then drops the column it no longer reads");

    assert_eq!(
        psql(
            &db.0,
            "select string_agg(attname, ',') from pg_attribute where attrelid = 'app.items'::regclass and attnum > 0 and not attisdropped"
        ),
        "id"
    );
    let saved = walk(backups.path());
    assert_eq!(saved.len(), 1, "{saved:?}");
    assert!(std::fs::read_to_string(&saved[0]).unwrap().contains("from-v1"));
}

/// A design of one table, in `dir`: v2 adds a column and comments on it, in the
/// same file — the shape of `sensei.trackers.level` in 0.20.0.
fn commented_design(dir: &Path, added: bool) {
    let ddl = dir.join("ddl");
    std::fs::create_dir_all(ddl.join("table/app")).unwrap();
    std::fs::write(
        dir.join("design.yaml"),
        "project:\n  name: upgrade_fixture\nsource:\n  dialect: postgresql\nschemas:\n  - app\n",
    )
    .unwrap();
    let (column, comment) = if added {
        (", added text", "\ncomment on column app.things.added is 'added by v2';\n")
    } else {
        ("", "")
    };
    std::fs::write(
        ddl.join("table/app/things.ddl"),
        format!(
            "create table if not exists app.things (\n  id int primary key\n{column}\n);\n{comment}"
        ),
    )
    .unwrap();
}

/// 0.20.0 shipped a daemon whose upgrade failed: `apply` re-ran the table's file
/// for a table that already existed, so its `comment on column` ran before
/// `reconcile` had added the column ("column \"level\" of relation \"trackers\"
/// does not exist"), and the daemon kept the previous schema.
#[tokio::test]
#[ignore = "needs Postgres — run by hand with --ignored; no CI job runs these"]
async fn a_column_this_release_adds_and_comments_on_is_added_before_its_comment_runs() {
    let db = Scratch::new("addcomment");
    let backups = tempfile::tempdir().unwrap();
    let (v1, v2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    commented_design(v1.path(), false);
    commented_design(v2.path(), true);
    sensei_foundation::database::deploy_to(&db.url(), v1.path(), backups.path())
        .await
        .expect("v1 deploys");
    psql(&db.0, "insert into app.things values (1)");

    sensei_foundation::database::deploy_to(&db.url(), v2.path(), backups.path())
        .await
        .expect("v2 adds the column, then comments on it");

    assert_eq!(psql(&db.0, "select col_description('app.things'::regclass, 2)"), "added by v2");
    assert_eq!(psql(&db.0, "select count(*) from app.things"), "1", "the row stays");
}

/// A design of one table and a view over it, in `dir`: v2 adds two generated
/// columns, a CASE among them, and the view reads them — the shape of
/// `activity.assistant_events.tool_use_id` / `duration_ms` (#298).
fn generated_design(dir: &Path, added: bool) {
    let ddl = dir.join("ddl");
    std::fs::create_dir_all(ddl.join("table/app")).unwrap();
    std::fs::create_dir_all(ddl.join("view/app")).unwrap();
    std::fs::write(
        dir.join("design.yaml"),
        "project:\n  name: upgrade_fixture\nsource:\n  dialect: postgresql\nschemas:\n  - app\n",
    )
    .unwrap();
    let (columns, reads) = if added {
        (
            ",\n  key text generated always as (payload->>'key') stored\
             ,\n  ms bigint generated always as (\
                case when jsonb_typeof(payload->'ms') = 'number' \
                then (payload->>'ms')::numeric::bigint end) stored",
            "key, ms",
        )
    } else {
        ("", "payload->>'key' as key")
    };
    std::fs::write(
        ddl.join("table/app/events.ddl"),
        format!(
            "create table if not exists app.events (\n  id int primary key,\n  payload jsonb not null{columns}\n);\n"
        ),
    )
    .unwrap();
    std::fs::write(
        ddl.join("view/app/event_keys.ddl"),
        format!("create or replace view app.event_keys as select id, {reads} from app.events;\n"),
    )
    .unwrap();
}

/// A generated column a release adds arrives GENERATED through the daemon's own
/// deploy, computed for the rows already there. dbd-core before 0.27.6 added a
/// new generated column as a plain one — NULL in every row, so #298's view
/// would have paired nothing — and reported a generated CASE as drifted forever
/// (sensei-hq/dbd#104).
#[tokio::test]
#[ignore = "needs Postgres — run by hand with --ignored; no CI job runs these"]
async fn a_generated_column_this_release_adds_is_generated_for_the_rows_already_there() {
    let db = Scratch::new("generated");
    let backups = tempfile::tempdir().unwrap();
    let (v1, v2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    generated_design(v1.path(), false);
    generated_design(v2.path(), true);
    sensei_foundation::database::deploy_to(&db.url(), v1.path(), backups.path())
        .await
        .expect("v1 deploys");
    psql(
        &db.0,
        r#"insert into app.events values (1, '{"key":"k1","ms":12}'), (2, '{"ms":"n/a"}')"#,
    );

    for pass in ["v2 adds the generated columns", "v2 again changes nothing"] {
        sensei_foundation::database::deploy_to(&db.url(), v2.path(), backups.path())
            .await
            .expect(pass);
    }

    assert_eq!(
        psql(
            &db.0,
            "select string_agg(attname || '=' || attgenerated::text, ',' order by attname) from pg_attribute \
              where attrelid = 'app.events'::regclass and attname in ('key', 'ms')"
        ),
        "key=s,ms=s",
        "both columns are generated, not plain"
    );
    assert_eq!(
        psql(
            &db.0,
            "select string_agg(concat_ws(':', id, key, ms), ',' order by id) from app.event_keys"
        ),
        "1:k1:12,2",
        "computed for the rows already there; a non-number is NULL"
    );
}

/// A design of an enum, a table with a column of it, and a view over the
/// table, in `dir` — the miniature of the live shape behind #397 (owned views
/// over tables a later tree alters, rows holding enum values a later tree
/// drops). v2 drops the enum value AND the column; v3 keeps the enum but
/// breaks the reconcile another way (a default calling a missing function).
fn red397_design(dir: &Path, version: u8) {
    let ddl = dir.join("ddl");
    std::fs::create_dir_all(ddl.join("enum/red397")).unwrap();
    std::fs::create_dir_all(ddl.join("table/red397")).unwrap();
    std::fs::create_dir_all(ddl.join("view/red397")).unwrap();
    std::fs::create_dir_all(ddl.join("table/sensei")).unwrap();
    std::fs::write(
        dir.join("design.yaml"),
        "project:\n  name: red397\nsource:\n  dialect: postgresql\nschemas:\n  - red397\n  - sensei\n",
    )
    .unwrap();
    let values = if version == 2 { "'a'" } else { "'a', 'b'" };
    std::fs::write(
        ddl.join("enum/red397/e.ddl"),
        format!("set search_path to red397;\n\ncreate type e as enum ({values});\n"),
    )
    .unwrap();
    let extra = match version {
        1 => ",\n  dropme text",
        3 => ",\n  broken text not null default red397_nope()",
        _ => "",
    };
    std::fs::write(
        ddl.join("table/red397/t.ddl"),
        format!(
            "set search_path to red397;\n\ncreate table if not exists t (\n  id serial primary key,\n  e red397.e not null{extra}\n);\n"
        ),
    )
    .unwrap();
    std::fs::write(
        ddl.join("view/red397/v.ddl"),
        "set search_path to red397;\n\ncreate or replace view red397.v as select id, e from red397.t;\n",
    )
    .unwrap();
    // The version-gate record lives in sensei.config in production; the
    // fixture carries the same table so the gate test records for real.
    std::fs::write(
        ddl.join("table/sensei/config.ddl"),
        "set search_path to sensei;\n\ncreate table if not exists config (\n  key text primary key,\n  value text not null\n);\n",
    )
    .unwrap();
}

/// #397: the upgrade flow deployed the release tag tree onto a live database
/// whose schema had moved ahead of it — the preview came back destructive, the
/// views over the altered tables came down, and the reconcile then died (live
/// rows held an enum value the tag tree drops) before the re-apply could
/// restore them. A deploy that cannot run refuses BEFORE it drops anything.
#[tokio::test]
#[ignore = "needs Postgres — run by hand with --ignored; no CI job runs these"]
async fn a_deploy_whose_reconcile_cannot_run_refuses_before_dropping_anything() {
    let db = Scratch::new("precheck");
    let backups = tempfile::tempdir().unwrap();
    let (v1, v2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    red397_design(v1.path(), 1);
    red397_design(v2.path(), 2);
    sensei_foundation::database::deploy_to(&db.url(), v1.path(), backups.path())
        .await
        .expect("v1 deploys");
    psql(&db.0, "insert into red397.t (e) values ('b')");

    let err = sensei_foundation::database::deploy_to(&db.url(), v2.path(), backups.path())
        .await
        .expect_err("v2 cannot run while a row holds 'b'");
    assert!(err.contains("refusing to deploy"), "aborts before dropping: {err}");
    assert_eq!(
        psql(&db.0, "select count(*) from pg_views where schemaname = 'red397' and viewname = 'v'"),
        "1",
        "the view is never dropped on a refused deploy"
    );
    assert_eq!(psql(&db.0, "select count(*) from red397.t"), "1", "rows untouched");
}

/// #397, second half: when a later phase still fails after the drop, the
/// deploy recreates the views it dropped and says so in the error.
#[tokio::test]
#[ignore = "needs Postgres — run by hand with --ignored; no CI job runs these"]
async fn a_failed_deploy_restores_the_views_it_dropped() {
    let db = Scratch::new("restore");
    let backups = tempfile::tempdir().unwrap();
    let (v1, v3) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    red397_design(v1.path(), 1);
    red397_design(v3.path(), 3);
    sensei_foundation::database::deploy_to(&db.url(), v1.path(), backups.path())
        .await
        .expect("v1 deploys");

    let err = sensei_foundation::database::deploy_to(&db.url(), v3.path(), backups.path())
        .await
        .expect_err("v3's broken default fails the deploy");
    assert!(err.contains("view restore"), "error reports the restore outcome: {err}");
    assert_eq!(
        psql(&db.0, "select count(*) from pg_views where schemaname = 'red397' and viewname = 'v'"),
        "1",
        "dropped views come back even though the deploy failed"
    );
}

/// #397, third half: a deploy at the recorded version is a no-op (the
/// self-perpetuating trigger), and a successful deploy records its version.
#[test]
#[ignore = "needs Postgres — run by hand with --ignored; no CI job runs these"]
fn a_deploy_at_the_recorded_version_skips_without_reading_its_source() {
    let db = Scratch::new("gate");
    let backups = tempfile::tempdir().unwrap();
    let tree = tempfile::tempdir().unwrap();
    red397_design(tree.path(), 1);

    sensei_foundation::database::deploy_with_source(
        &db.0,
        "9.9.397",
        &tree.path().display().to_string(),
        backups.path(),
    )
    .expect("the first deploy records the version");
    assert_eq!(
        psql(&db.0, "select value from sensei.config where key = 'schema_deployed_version'"),
        "9.9.397"
    );

    // Corrupt the source: a gated second deploy never reads it.
    std::fs::remove_file(tree.path().join("design.yaml")).unwrap();
    sensei_foundation::database::deploy_with_source(
        &db.0,
        "9.9.397",
        &tree.path().display().to_string(),
        backups.path(),
    )
    .expect("the second deploy at the same version skips");
}
