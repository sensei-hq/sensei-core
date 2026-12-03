//! Hierarchical task queue for scanning, indexing, and watching.
//!
//! Tasks form a dependency tree:
//!   scan_root → process_git_folder → process_folder → process_file → resolve_libs → build_connections → detect_communities
//!
//! FQN call edges, and LOCAL import edges, resolve to their target node AT EMIT
//! (Phase 7.1) — so there is no `resolve_edges` pass, and adding one would be the
//! wrong shape. Emit-time resolution is order-independent because a miss creates a
//! stub on the target's own fqn which the target's later definition enriches in
//! place, keeping the id.
//!
//! EXTERNAL import edges stay unresolved by design and keep `target_name`: the
//! package name IS the useful answer to "what does this file depend on", and it is
//! the only place that string survives (a resolved edge has a NULL `target_name`).
//! This sentence previously claimed ALL import edges resolved at emit, which was
//! false for every one of them — `process.rs` passed `target_id = None`
//! unconditionally, so 0 of 162,690 resolved.
//!
//! Barrier tasks (resolve_libs, build_connections, detect_communities) wait for all
//! dependencies to complete.

pub mod activity_pruner;
pub mod advance_run_scheduler;
pub mod analyzer_scheduler;
pub mod capture_drain;
pub mod code_index;
pub mod contribute_scheduler;
pub mod dojo_delivery;
pub mod dojo_sync;
pub mod executor;
pub mod federation_pull;
pub mod forge_token_check;
pub mod git_history_pruner;
pub mod graph_push;
pub mod handlers;
pub mod index_audit;
pub mod index_report;
pub mod library_update_scheduler;
pub mod log_pruner;
pub mod metrics_scheduler;
pub mod processors;
pub mod progress;
pub mod progress_emitter;
pub mod queue;
pub mod reconcile_scheduler;
pub mod relay_health;
pub mod relay_janitor;
pub mod relay_lease_sweep;
pub mod resume;
pub mod retention;
pub mod retry;
pub mod schema_deploy;
pub mod session_signals;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod ticker;
pub mod tracker_sync;
pub mod transcript_scheduler;
pub mod verdict_classifier;
pub mod version_rescan;
pub mod watchdog_scheduler;

use serde::{Deserialize, Serialize};
use std::time::Instant;

// ── Task kinds ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    ScanRoot,
    /// Walk one checkout's git history into repository facts (#224).
    ScanGitHistory,
    ProcessGitFolder,
    ProcessFolder,
    ProcessFile,
    /// One per package MANIFEST in a repo. Resolves the placement (package +
    /// module) that `index_file` needs before it can mint an fqn.
    ///
    /// Distinct from [`TaskKind::ExtractDeps`], which is repo-wide and feeds
    /// the library index: different grain, different output.
    ProcessManifest,
    /// The manifest→files GATE, one per repo.
    ///
    /// Carries no work list. It is enqueued `blocked_by` every
    /// [`TaskKind::ProcessManifest`] of its repo, using the queue's ORDINARY
    /// dependency barrier — no counter of its own, because `complete` and
    /// `fail` already drop the dep and promote the task when the list empties.
    /// When it runs it reads the repo's supported files back from `files` and
    /// fans out one [`TaskKind::ProcessFile`] each.
    ProcessRepoFiles,
    /// Compile a repository's projects through each language's compiler, ONCE
    /// per scan, ahead of its file tasks (docs/history/plan/2026-10-13-indexer-full-call-placement.md).
    /// Its own task because a compile runs for minutes: inside a file task the
    /// watchdog abandoned it, dropping the compile, and the next file restarted
    /// it — for ever. Every `ProcessFile` of the scan is `blocked_by` it.
    CompileProjects,
    /// Extract a repository's active-branch commit into `~/.sensei/cores/` and
    /// index it as a `core` folder: the bottom layer every checkout of the
    /// repository will read through (overlay design D3).
    BuildCore,
    DeleteFile,
    DeleteFolder,
    ResolveLibs,
    ImportLib,
    BranchSwitch,
    EmbedNodes,
    IndexLibrary,
    IndexLibraryPage,
    DetectCommunities,
    /// One dbd design's structure into the schema store (#251), behind the
    /// repo's file tasks so the detail lands on the walked nodes.
    ImportDbdSchema,
    /// An ORM's mapped database, derived from the walks into the schema store
    /// (#251 §7c) — behind the file tasks, like the dbd import.
    DeriveOrmSchema,
    ExtractDeps,
    MeasureVerdicts,
    /// Re-reconcile a workspace root's identity from its README frontmatter
    /// (watcher-triggered on a root README change). Lightweight: no file walk.
    ReconcileRepoMetadata,
    /// Enrich a workspace's sessions from the captured hook-event stream —
    /// derive turns/corrections/outcome/ftr/duration/module (analyzer L0, #66).
    AnalyzeWorkspace,
    /// LLM process-quality pass over a workspace's un-scored transcripts — spec
    /// depth/deviation + refuted-findings + incomplete-analysis into
    /// `sessions.props.process` + evidence (spec 2026-08-20). Local reasoning
    /// chain, batch-capped, watermark-gated; `path` carries the workspace id.
    /// Enqueued on the analyzer scheduler's daily full-refresh window.
    AnalyzeSessionProcess,
    /// Scan a workspace's doc nodes for backtick identifier mentions that no
    /// longer resolve to a live code node, materialising `inference.drift_items`
    /// (analyzer-driven counterpart to the manual `/drift/scan` endpoint).
    /// Per-workspace: `path` carries the workspace id, exactly like `AnalyzeWorkspace`.
    ScanDocDrift,
    /// Dispatcher: enqueue one `IngestCapture` per changed transcript
    /// so ingestion chunks + interleaves with other work (#73).
    IngestCaptures,
    /// Ingest one transcript file into activity.transcript_turns (resumable,
    /// per-file cursor). folder_path = capture source, path = file (#73).
    IngestCapture,
    /// Transcript-wave barrier: enqueued by `IngestCaptures` blocked on every
    /// child it dispatched, so it runs exactly when the wave settles and
    /// emits the wave's terminal transcript frame. The dispatcher's task id
    /// rides in `parent_task_id`; idempotent (a re-run re-emits the same
    /// terminal frame, which applies idempotently by key+done).
    FinalizeTranscriptWave,
    /// Reconstruct historical coverage for one workspace: check out sampled past
    /// commits and run the configured `metrics.coverage_command` in each.
    /// `path` = workspace id, `folder_path` = week bound ("" = all history).
    ///
    /// Deliberately ONE task per workspace rather than a dispatcher + per-commit
    /// children, which is the shape `IngestCaptures` uses. Coverage runs the
    /// workspace's REAL TEST SUITE per commit, and the executor runs N workers — so
    /// per-commit children would put N test suites on the machine at once. The
    /// serial loop inside one task is the concurrency control.
    BackfillCoverage,
    /// Fetch tickets a tracker's board has but sensei hasn't synced yet, named in
    /// newly ingested sessions, and link them (tracker spec R11). `path` = tracker id.
    TrackerDiscover,
    /// Read a DEPENDENCY's `sensei.library.json` from its repository and register
    /// the library (#341). `path` = `owner/repo`; `url` = the
    /// `libraries::dependencies::DependencyRepo` as JSON.
    DiscoverLibrary,
    /// Measure a repository's function complexity with local qlty, at HEAD
    /// (Code map). `folder_path` = the repository root; `path` = its id.
    MeasureComplexity,
    /// Global: cluster recurring corrective prompts across all workspaces into
    /// inference.corrections (analyzer #65 step 5). Enqueued once per scheduler tick.
    AggregateCorrections,
    /// Global: label user turns by intent — correction / principle / neither — with
    /// the measured local classifier (#447). Rides the analyzer's daily window and
    /// queues itself again while candidates remain (the history backfill drains so).
    ClassifyTurnIntent,
    /// Global: snapshot the per-tool signal cards (unused / warn / opportunity /
    /// win) into sensei.tool_insights so the observatory Insights tab reads a
    /// cached row per tool instead of re-computing on every request (T2 Slice D).
    /// Enqueued once per scheduler tick alongside AggregateCorrections.
    AggregateToolInsights,
    /// Global: classify per-tool-call usage verdicts for sessions with a recent
    /// `PostToolUse` that have no rows in `sensei.tool_call_verdicts` yet —
    /// gap-filling the sessions never opened in Replay so the Health-tab
    /// aggregate reflects the whole window. Enqueued each tick BEFORE
    /// `AggregateToolInsights` so the same tick's aggregate reads the fresh
    /// verdicts. Reuses the idempotent `verdict_classifier::classify_session`.
    ClassifyPendingVerdicts,
    /// Global: governance Tier-2 consolidation — merge the always-on global rules
    /// into one `proposed` consolidated ruleset via the model, skipped when the
    /// Tier-1 input is unchanged (source-hash guard). Enqueued once per scheduler
    /// tick alongside the other global passes; the manual path is
    /// `POST /api/knowledge/rules/consolidate`.
    ConsolidateGovernance,
    /// Global: **eagerly** pre-generate the mentor-voice insight copy for pending
    /// recommendations (via [`crate::analysis::narration_cache::generate_and_cache`])
    /// so the Insights / Today board reads cached copy on the FIRST view — no
    /// fallback→warm text transition, no inference on the wire. Idempotent
    /// (cached recs skipped) and bounded per tick; enqueued each analyzer tick.
    WarmInsightCopy,
    /// Global: §9 learning loop — attribute confirmed `playbook_run`s' outcomes
    /// from `activity.sessions`, aggregate per-(axes×playbook) FTR stats, run the
    /// pure `sensei_model::playbook::learn` policy (bounded reweight + propose), and
    /// apply the plan (UPDATE priorities off `base_priority`; UPSERT
    /// `source='learned', enabled=false` proposals). Idempotent; enqueued once
    /// per scheduler tick alongside the other global passes.
    LearnPlaybooks,
    /// Relay segment-publish (A2): project a session's latest `TodoWrite` into
    /// the relay outline and push it to every enrolled Dōjō. The assistant
    /// `session_id` is carried in `task.path` (and used directly as the relay
    /// `run_id`). Enqueued by `ingest_hook_event` on each `TodoWrite`.
    PublishRelaySegments,
    /// Relay-engine (P3.2): advance one autonomous run by a tick — the run id is
    /// carried in `task.path`. Enqueued each scheduler tick per active run (and
    /// per just-resumed run). P3.2 only heartbeats + logs a housekeeping event;
    /// the agent spawn/drive plugs in at the `// P3.3 SEAM` in the handler.
    AdvanceRun,
    /// Relay run→relay publish bridge (P1): federate one daemon-owned run
    /// (`activity.runs`) to `dojo.relay_sessions` so Dev can watch the build —
    /// the run id is carried in `task.path`. Enqueued each scheduler tick per
    /// active run (beside `AdvanceRun`). STATUS only (publishes status + heartbeat
    /// + stall + plan segments); never drives the run.
    PublishRun,
    /// Metrics pipeline (watermark engine): the per-(workspace, group) CHILD —
    /// compute ONE base metric group for ONE workspace. The group (the registry
    /// `task_name`, e.g. `"session_outcomes"`) rides in `task.path`, the workspace
    /// id in `task.folder_path`, and the frozen `as_of` in `task.as_of` — one kind
    /// handles every group (the group is payload, not enum), which is why there is
    /// no `TaskKind` per group. Enqueued by the `ComputeWorkspaceMetrics` parent;
    /// dispatched to `handlers::metrics::compute_group`, which schedules + seals
    /// each day via `sensei.metric_watermarks`.
    ComputeGroupMetrics,
    /// Metrics pipeline (watermark engine): the per-workspace HEALTH barrier — a
    /// SEPARATE kind from [`TaskKind::ComputeGroupMetrics`] because it must run
    /// AFTER the base groups land. The `ComputeWorkspaceMetrics` parent enqueues it
    /// `blocked_by` the workspace's `ComputeGroupMetrics` child ids (workspace id in
    /// `task.folder_path`); dispatched to `handlers::metrics::compute_health`.
    ComputeHealth,
    /// Metrics pipeline (watermark engine): the per-workspace PARENT. The workspace id
    /// rides in `task.folder_path`. It FREEZES one `as_of` (`super::today`) shared
    /// by every child, enqueues one `ComputeGroupMetrics{as_of}` per active base
    /// group, then enqueues `ComputeHealth` `blocked_by` those child ids. Each
    /// child schedules its own days off the per-(repo, group) watermark cursor in
    /// `sensei.metric_watermarks`, so a re-tick recomputes only today + any gaps.
    /// Enqueued each tick by `metrics_scheduler`; dispatched to
    /// `handlers::metrics::compute_workspace`.
    ComputeWorkspaceMetrics,
}

impl std::fmt::Display for TaskKind {
    /// The wire/log name, from [`TaskKind::info`] — one definition, so a rename
    /// cannot drift between the log, the database enum, and the code.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.info().name)
    }
}

// ── Kind metadata ───────────────────────────────────────────────────────────

/// Which pipeline a task kind belongs to.
///
/// The pipelines already existed as convention — nothing in the code named them,
/// so "which stage is this" lived only in reviewers' heads and in the ordering of
/// a `match`. Naming them makes grouping queryable and gives a new kind an
/// obvious home.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pipeline {
    /// Walk a checkout into the code graph.
    Index,
    /// Resolve and index third-party library docs.
    Library,
    /// Ingest and enrich assistant activity.
    Activity,
    /// Compute metric values from the above.
    Metrics,
    /// Distil signals, learn, and publish.
    Inference,
}

/// Where in its pipeline a kind sits.
///
/// `Coordinate` is the load-bearing one: a coordinator decides WHAT needs doing
/// and enqueues workers, so it finishes in milliseconds having done none of the
/// work. Anything reporting on a coordinator has to look at its children.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Decides what needs doing and enqueues workers. Does no work itself.
    Coordinate,
    /// Finds the units to process.
    Discover,
    /// Reads one unit into the store.
    Ingest,
    /// Computes from what was ingested.
    Derive,
    /// Combines derived values across units.
    Aggregate,
    /// Sends results outward.
    Publish,
}

/// Everything the system needs to know about a kind, in ONE place.
///
/// Before this, adding a kind meant editing five: the enum, `Display`, the
/// watchdog match, `queue::kind_priority`, and `retry::is_retryable` — plus a
/// test list that enforced nothing. Four of those were `match` arms that a new
/// variant silently fell through to a default on. Now [`TaskKind::info`] is the
/// single exhaustive match, so the compiler refuses to build until a new kind
/// declares its budget, priority and retry policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KindInfo {
    /// Wire/log name. Must match `sensei.task_execution_kind` — a test asserts it.
    pub name: &'static str,
    pub pipeline: Pipeline,
    pub stage: Stage,
    /// Watchdog budget. A wedged handler would otherwise hold its worker forever,
    /// keep its task `running`, and block the folder's barrier — freezing the pool.
    pub budget_secs: u64,
    /// Whether a failure is worth re-driving. False for kinds that fail for
    /// permanent reasons (a missing URL, a bad id, a deleted root) — retrying
    /// those just burns cycles.
    pub retryable: bool,
    /// At most this many of this kind run at once, machine-wide; the rest wait
    /// in the queue, before their watchdog budget starts. `None` = no cap
    /// beyond the queue's per-repository one.
    pub max_running: Option<usize>,
}

impl TaskKind {
    /// Every kind. Kept beside [`Self::info`] and checked against both the
    /// descriptor and the database enum by `all_task_kinds_match_the_database_enum`,
    /// so a kind cannot be half-added.
    pub const ALL: &'static [TaskKind] = &[
        Self::ScanRoot,
        Self::ScanGitHistory,
        Self::ProcessGitFolder,
        Self::ProcessFolder,
        Self::ProcessFile,
        Self::ProcessManifest,
        Self::ProcessRepoFiles,
        Self::CompileProjects,
        Self::BuildCore,
        Self::DeleteFile,
        Self::DeleteFolder,
        Self::BranchSwitch,
        Self::ExtractDeps,
        Self::EmbedNodes,
        Self::DetectCommunities,
        Self::ImportDbdSchema,
        Self::DeriveOrmSchema,
        Self::ResolveLibs,
        Self::ImportLib,
        Self::IndexLibrary,
        Self::IndexLibraryPage,
        Self::IngestCaptures,
        Self::IngestCapture,
        Self::FinalizeTranscriptWave,
        Self::AnalyzeWorkspace,
        Self::AnalyzeSessionProcess,
        Self::ReconcileRepoMetadata,
        Self::ComputeWorkspaceMetrics,
        Self::ComputeGroupMetrics,
        Self::ComputeHealth,
        Self::BackfillCoverage,
        Self::TrackerDiscover,
        Self::DiscoverLibrary,
        Self::MeasureComplexity,
        Self::MeasureVerdicts,
        Self::ClassifyPendingVerdicts,
        Self::AggregateCorrections,
        Self::ClassifyTurnIntent,
        Self::AggregateToolInsights,
        Self::ConsolidateGovernance,
        Self::WarmInsightCopy,
        Self::LearnPlaybooks,
        Self::ScanDocDrift,
        Self::PublishRelaySegments,
        Self::AdvanceRun,
        Self::PublishRun,
    ];

    /// The single source of per-kind truth.
    pub const fn info(&self) -> KindInfo {
        match self {
            Self::ScanRoot => KindInfo {
                name: "scan_root",
                pipeline: Pipeline::Index,
                stage: Stage::Discover,
                budget_secs: 600,
                retryable: false,
                max_running: None,
            },
            Self::ScanGitHistory => KindInfo {
                name: "scan_git_history",
                pipeline: Pipeline::Index,
                stage: Stage::Discover,
                // A first walk reads the whole log — 4,000 commits and 24,500
                // touches for sensei. Retryable: every failure here is
                // transient and the walk is idempotent, so a repeat inserts
                // nothing rather than duplicating.
                budget_secs: 900,
                retryable: true,
                max_running: None,
            },
            Self::ProcessGitFolder => KindInfo {
                name: "process_git_folder",
                pipeline: Pipeline::Index,
                stage: Stage::Discover,
                budget_secs: 600,
                retryable: true,
                max_running: None,
            },
            Self::ProcessFolder => KindInfo {
                name: "process_folder",
                pipeline: Pipeline::Index,
                stage: Stage::Discover,
                budget_secs: 180,
                retryable: true,
                max_running: None,
            },
            Self::ProcessFile => KindInfo {
                name: "process_file",
                pipeline: Pipeline::Index,
                stage: Stage::Ingest,
                budget_secs: 180,
                retryable: true,
                max_running: None,
            },
            Self::ProcessManifest => KindInfo {
                name: "process_manifest",
                pipeline: Pipeline::Index,
                stage: Stage::Ingest,
                budget_secs: 60,
                retryable: true,
                max_running: None,
            },
            Self::ProcessRepoFiles => KindInfo {
                name: "process_repo_files",
                pipeline: Pipeline::Index,
                stage: Stage::Ingest,
                // A gate that only fans out. Its own work is one query plus an
                // enqueue loop; the budget belongs to the tasks it creates.
                budget_secs: 60,
                retryable: true,
                max_running: None,
            },
            Self::CompileProjects => KindInfo {
                name: "compile_projects",
                pipeline: Pipeline::Index,
                stage: Stage::Ingest,
                // rust-analyzer over a large workspace, once per platform, is
                // minutes — measured ~100s each on sensei, slower under a scan's
                // load. Bounded, so a compiler that never returns cannot hold
                // the repository's files for ever.
                budget_secs: 1800,
                // A project that does not compile stays so until it is edited;
                // its files then say engine_not_run.
                retryable: false,
                // One compiler's memory and CPU each: the machine's compile slots
                // are taken in the QUEUE, so a waiting compile does not spend its
                // budget queued (#586).
                max_running: Some(sensei_indexer::compiler_session::MAX_CONCURRENT_COMPILES),
            },
            Self::BuildCore => KindInfo {
                name: "build_core",
                pipeline: Pipeline::Index,
                stage: Stage::Discover,
                // `git archive` of the whole tree plus the structure walk; the
                // parse runs in the file tasks it fans out.
                budget_secs: 900,
                retryable: true,
                // A whole-tree extraction is the machine's disk and git's I/O:
                // one at a time, waiting in the queue (#586's cap).
                max_running: Some(1),
            },
            Self::DeleteFile => KindInfo {
                name: "delete_file",
                pipeline: Pipeline::Index,
                stage: Stage::Ingest,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
            Self::DeleteFolder => KindInfo {
                name: "delete_folder",
                pipeline: Pipeline::Index,
                stage: Stage::Ingest,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
            Self::BranchSwitch => KindInfo {
                name: "branch_switch",
                pipeline: Pipeline::Index,
                stage: Stage::Ingest,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
            Self::ExtractDeps => KindInfo {
                name: "extract_deps",
                pipeline: Pipeline::Index,
                stage: Stage::Derive,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
            Self::EmbedNodes => KindInfo {
                name: "embed_nodes",
                pipeline: Pipeline::Index,
                stage: Stage::Derive,
                budget_secs: 600,
                retryable: false,
                max_running: None,
            },
            Self::ImportDbdSchema => KindInfo {
                name: "import_dbd_schema",
                pipeline: Pipeline::Index,
                stage: Stage::Ingest,
                budget_secs: 300,
                // A design that does not parse stays broken until it is edited.
                retryable: false,
                max_running: None,
            },
            Self::DeriveOrmSchema => KindInfo {
                name: "derive_orm_schema",
                pipeline: Pipeline::Index,
                stage: Stage::Derive,
                budget_secs: 300,
                retryable: false,
                max_running: None,
            },
            Self::DetectCommunities => KindInfo {
                name: "detect_communities",
                pipeline: Pipeline::Index,
                stage: Stage::Aggregate,
                budget_secs: 1800,
                retryable: true,
                max_running: None,
            },
            Self::ResolveLibs => KindInfo {
                name: "resolve_libs",
                pipeline: Pipeline::Library,
                stage: Stage::Discover,
                budget_secs: 600,
                retryable: false,
                max_running: None,
            },
            Self::ImportLib => KindInfo {
                name: "import_lib",
                pipeline: Pipeline::Library,
                stage: Stage::Ingest,
                budget_secs: 600,
                retryable: false,
                max_running: None,
            },
            Self::IndexLibrary => KindInfo {
                name: "index_library",
                pipeline: Pipeline::Library,
                stage: Stage::Ingest,
                budget_secs: 600,
                retryable: false,
                max_running: None,
            },
            Self::IndexLibraryPage => KindInfo {
                name: "index_library_page",
                pipeline: Pipeline::Library,
                stage: Stage::Ingest,
                budget_secs: 600,
                retryable: false,
                max_running: None,
            },
            Self::IngestCaptures => KindInfo {
                name: "ingest_captures",
                pipeline: Pipeline::Activity,
                stage: Stage::Coordinate,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
            Self::IngestCapture => KindInfo {
                name: "ingest_capture",
                pipeline: Pipeline::Activity,
                stage: Stage::Ingest,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
            Self::FinalizeTranscriptWave => KindInfo {
                name: "finalize_transcript_wave",
                pipeline: Pipeline::Activity,
                stage: Stage::Aggregate,
                budget_secs: 60,
                retryable: true,
                max_running: None,
            },
            Self::AnalyzeWorkspace => KindInfo {
                name: "analyze_workspace",
                pipeline: Pipeline::Activity,
                stage: Stage::Derive,
                budget_secs: 600,
                retryable: false,
                max_running: None,
            },
            Self::AnalyzeSessionProcess => KindInfo {
                name: "analyze_session_process",
                pipeline: Pipeline::Activity,
                stage: Stage::Derive,
                budget_secs: 600,
                retryable: false,
                max_running: None,
            },
            Self::ReconcileRepoMetadata => KindInfo {
                name: "reconcile_repo_metadata",
                pipeline: Pipeline::Activity,
                stage: Stage::Derive,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
            Self::ComputeWorkspaceMetrics => KindInfo {
                name: "compute_workspace_metrics",
                pipeline: Pipeline::Metrics,
                stage: Stage::Coordinate,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
            Self::ComputeGroupMetrics => KindInfo {
                name: "compute_group_metrics",
                pipeline: Pipeline::Metrics,
                stage: Stage::Derive,
                budget_secs: 600,
                retryable: true,
                max_running: None,
            },
            Self::ComputeHealth => KindInfo {
                name: "compute_health",
                pipeline: Pipeline::Metrics,
                stage: Stage::Aggregate,
                budget_secs: 600,
                retryable: true,
                max_running: None,
            },
            Self::BackfillCoverage => KindInfo {
                name: "backfill_coverage",
                pipeline: Pipeline::Metrics,
                stage: Stage::Ingest,
                budget_secs: 7200,
                retryable: false,
                max_running: None,
            },
            Self::TrackerDiscover => KindInfo {
                name: "tracker_discover",
                pipeline: Pipeline::Activity,
                stage: Stage::Ingest,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
            Self::DiscoverLibrary => KindInfo {
                name: "discover_library",
                pipeline: Pipeline::Library,
                stage: Stage::Ingest,
                budget_secs: 300,
                retryable: false,
                max_running: None,
            },
            Self::MeasureComplexity => KindInfo {
                name: "measure_complexity",
                pipeline: Pipeline::Index,
                stage: Stage::Derive,
                // 9.4s for sensei's 912 files; a large repository takes longer.
                budget_secs: 600,
                retryable: false,
                max_running: None,
            },
            Self::MeasureVerdicts => KindInfo {
                name: "measure_verdicts",
                pipeline: Pipeline::Inference,
                stage: Stage::Derive,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
            Self::ClassifyPendingVerdicts => KindInfo {
                name: "classify_pending_verdicts",
                pipeline: Pipeline::Inference,
                stage: Stage::Derive,
                budget_secs: 600,
                retryable: false,
                max_running: None,
            },
            Self::AggregateCorrections => KindInfo {
                name: "aggregate_corrections",
                pipeline: Pipeline::Inference,
                stage: Stage::Aggregate,
                budget_secs: 600,
                retryable: false,
                max_running: None,
            },
            Self::ClassifyTurnIntent => KindInfo {
                name: "classify_turn_intent",
                pipeline: Pipeline::Inference,
                stage: Stage::Aggregate,
                budget_secs: 1800,
                retryable: false,
                max_running: None,
            },
            Self::AggregateToolInsights => KindInfo {
                name: "aggregate_tool_insights",
                pipeline: Pipeline::Inference,
                stage: Stage::Aggregate,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
            Self::ConsolidateGovernance => KindInfo {
                name: "consolidate_governance",
                pipeline: Pipeline::Inference,
                stage: Stage::Aggregate,
                budget_secs: 600,
                retryable: false,
                max_running: None,
            },
            Self::WarmInsightCopy => KindInfo {
                name: "warm_narration_cache",
                pipeline: Pipeline::Inference,
                stage: Stage::Derive,
                budget_secs: 600,
                retryable: false,
                max_running: None,
            },
            Self::LearnPlaybooks => KindInfo {
                name: "learn_playbooks",
                pipeline: Pipeline::Inference,
                stage: Stage::Derive,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
            Self::ScanDocDrift => KindInfo {
                name: "scan_doc_drift",
                pipeline: Pipeline::Inference,
                stage: Stage::Derive,
                budget_secs: 600,
                retryable: false,
                max_running: None,
            },
            Self::PublishRelaySegments => KindInfo {
                name: "publish_relay_segments",
                pipeline: Pipeline::Inference,
                stage: Stage::Publish,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
            Self::AdvanceRun => KindInfo {
                name: "advance_run",
                pipeline: Pipeline::Inference,
                stage: Stage::Publish,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
            Self::PublishRun => KindInfo {
                name: "publish_run",
                pipeline: Pipeline::Inference,
                stage: Stage::Publish,
                budget_secs: 180,
                retryable: false,
                max_running: None,
            },
        }
    }

    pub const fn pipeline(&self) -> Pipeline {
        self.info().pipeline
    }
    pub const fn stage(&self) -> Stage {
        self.info().stage
    }
    pub const fn is_retryable(&self) -> bool {
        self.info().retryable
    }

    /// Watchdog cap for this kind.
    pub const fn watchdog_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.info().budget_secs)
    }

    /// The kind for a wire/log name, or `None` when nothing declares it.
    /// Linear scan over [`Self::ALL`] — kinds are few and retries are rare.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|k| k.info().name == name).cloned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Blocked, // has unmet dependencies
    Running,
    Completed,
    Failed,
}

// ── Task ────────────────────────────────────────────────────────────────────

/// What a scan was asked to examine — and, critically, whether that set is
/// EXHAUSTIVE.
///
/// Travels ON THE TASK because the queue is in memory: `QueueState` holds
/// `Task` values directly, so a path list costs nothing to carry and needs no
/// side table, no JSON column and no schema change.
///
/// The variants are not two modes to branch on at every stage. They answer ONE
/// question — may absence be read as deletion? — and that question has exactly
/// one consumer per level: the repo diff and the file diff. Everything else
/// treats a scope as a candidate list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Scope {
    /// Walk everything under the target. Absence from the walk means DELETED,
    /// and a removal cascades nodes, edges and files.
    #[default]
    Full,
    /// Only these paths changed. Absence proves NOTHING: a path not listed was
    /// never looked at. `deleted` is carried separately because a delete is an
    /// OBSERVED event, not an inference from absence — it is the only way a
    /// non-exhaustive scan may remove anything.
    Events { changed: Vec<std::path::PathBuf>, deleted: Vec<std::path::PathBuf> },
}

impl Scope {
    /// Whether absence may be read as deletion.
    pub fn is_exhaustive(&self) -> bool {
        matches!(self, Scope::Full)
    }

    pub fn deleted(&self) -> &[std::path::PathBuf] {
        match self {
            Scope::Full => &[],
            Scope::Events { deleted, .. } => deleted,
        }
    }

    /// The same scope narrowed to one subtree — what a root scan hands each
    /// repository it fans out to.
    pub fn under(&self, root: &std::path::Path) -> Scope {
        match self {
            Scope::Full => Scope::Full,
            Scope::Events { changed, deleted } => Scope::Events {
                changed: changed.iter().filter(|p| p.starts_with(root)).cloned().collect(),
                deleted: deleted.iter().filter(|p| p.starts_with(root)).cloned().collect(),
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct Task {
    pub id: u64,
    pub kind: TaskKind,
    pub folder_path: String, // git folder abs path — used for grouping and DB lookups
    pub path: String,        // file/folder/root path (what this task operates on)
    pub parent_task_id: Option<u64>, // for hierarchy tracking
    pub module_id: Option<String>, // for process_file: which module this file belongs to
    pub branch: Option<String>, // git branch name (for branch-aware indexing)
    pub url: Option<String>, // for import_lib: library docs URL
    /// Target `computed_on` day for a metrics compute (`ComputeGroupMetrics`).
    /// `None` = the incremental "today" run (rolling-window behavior preserved).
    /// `Some(D)` = compute the single historical day `D` (the backfill/gap-fill
    /// path) — see `handlers::metrics`. Carried through `retry()` so an interrupted
    /// backfill resumes on the same day.
    pub as_of: Option<chrono::NaiveDate>,
    /// Re-index everything under this task's path, ignoring the mtime/hash
    /// gate. The override for "the graph is wrong and I want it rebuilt" — see
    /// `indexer::structure::scan_baseline`. Deleting `files` rows by hand was
    /// the only way before, and that takes the nodes and edges with it.
    pub force: bool,
    /// Work for files changing now (a watcher batch, and every task it fans out
    /// to): the queue runs it ahead of all other work. Carried down the index
    /// chain like `force`.
    pub live: bool,
    /// A placement pass: this parse waits for its project's compile rather than
    /// indexing ahead of it (add-two-phase-placement D2). Carried by `retry()`,
    /// so a retried placement pass still waits instead of going provisional.
    pub awaits_compile: bool,
    pub status: TaskStatus,
    pub depends_on: Vec<u64>, // won't run until these complete
    /// What this scan may look at, and whether that set is exhaustive.
    /// [`Scope::Full`] for a boot/reconcile/new-root scan; [`Scope::Events`]
    /// for a watcher batch.
    pub scope: Scope,
    pub error: Option<String>,
    pub retry_number: u32, // 0 = first attempt; bumped per bounded retry (D6c)
    /// Crash/manual-retry lineage: the execution row id this task retries.
    /// None for first runs and in-session retries (those share the task id).
    pub retried_from: Option<uuid::Uuid>,
    pub created_at: Instant,
    pub started_at: Option<Instant>,
    pub completed_at: Option<Instant>,
}

impl Task {
    pub fn new(kind: TaskKind, folder_path: &str, path: &str) -> Self {
        Self {
            id: 0, // assigned by queue
            kind,
            folder_path: folder_path.to_string(),
            path: path.to_string(),
            parent_task_id: None,
            module_id: None,
            branch: None,
            url: None,
            as_of: None,
            force: false,
            live: false,
            awaits_compile: false,
            status: TaskStatus::Pending,
            depends_on: Vec::new(),
            scope: Scope::default(),
            error: None,
            retry_number: 0,
            retried_from: None,
            created_at: Instant::now(),
            started_at: None,
            completed_at: None,
        }
    }

    // ── Typed payload ───────────────────────────────────────────────────
    //
    // `folder_path` and `path` are two untyped strings that mean something
    // different for almost every kind. The code says so itself — there are
    // comments reading "lib name stored in path field", "library UUID stored in
    // folder_path", "page title stored in path" — and `BackfillCoverage` went as
    // far as putting a WEEK COUNT in `folder_path`.
    //
    // The consequence is that nothing checks an enqueue. Pass a workspace id where
    // a folder path belongs and it fails much later, inside a handler, as a parse
    // error or (worse) a lookup miss that reads as "no data". Every handler also
    // re-parsed its own inputs with its own error text: four different phrasings
    // of "invalid workspace id" existed.
    //
    // These constructors and accessors are the contract. The storage is still the
    // two columns — a jsonb payload is a later, separate change — but both ends
    // now name what they carry, in one place.

    /// A task about one WORKSPACE. The id rides in `path`.
    pub fn for_workspace(kind: TaskKind, workspace_id: &uuid::Uuid) -> Self {
        Self::new(kind, "", &workspace_id.to_string())
    }

    /// A task about one FOLDER on disk — the git checkout root it operates in.
    /// A task about one FILE within a folder.
    pub fn for_file(kind: TaskKind, folder_abs_path: &str, file_abs_path: &str) -> Self {
        Self::new(kind, folder_abs_path, file_abs_path)
    }

    pub fn for_folder(kind: TaskKind, abs_path: &str) -> Self {
        Self::new(kind, abs_path, abs_path)
    }

    /// A task about one captured unit — a transcript file or thread — from a
    /// named capture source (`claude_code`, `zed`, `opencode`).
    pub fn for_capture(kind: TaskKind, source: &str, unit: &str) -> Self {
        Self::new(kind, source, unit)
    }

    /// A coverage backfill for one workspace, optionally bounded to the most recent
    /// `weeks` sampled anchors.
    ///
    /// The bound used to be stringified into `folder_path` at the call site, which
    /// is exactly the kind of thing this constructor exists to stop being ad hoc.
    pub fn for_coverage_backfill(workspace_id: &uuid::Uuid, weeks: Option<u32>) -> Self {
        Self::new(
            TaskKind::BackfillCoverage,
            &weeks.map(|w| w.to_string()).unwrap_or_default(),
            &workspace_id.to_string(),
        )
    }

    /// The workspace id this task is about.
    ///
    /// One parse, one error phrasing. Handlers previously each wrote their own —
    /// "ScanDocDrift: invalid workspace id", "AnalyzeSessionProcess: invalid workspace
    /// id", "coverage: bad workspace id" — so the same failure read three ways
    /// depending on which handler hit it.
    pub fn workspace_id(&self) -> Result<uuid::Uuid, String> {
        uuid::Uuid::parse_str(&self.path).map_err(|e| {
            format!("{}: expected a workspace id in `path`, got {:?} ({e})", self.kind, self.path)
        })
    }

    /// The folder abs path this task operates in.
    pub fn folder_abs_path(&self) -> &str {
        &self.folder_path
    }

    /// The capture source this task's unit came from.
    pub fn capture_source(&self) -> &str {
        &self.folder_path
    }

    /// `as_of` as a capture change-stamp (epoch nanoseconds), for kinds that
    /// ingest units carrying an mtime-style stamp.
    ///
    /// `as_of` already meant "the day this task is for" on the metrics side. Using
    /// the SAME field for captures is the point of the phase: a backfill is a
    /// date parameter on the normal work, not a separate kind — so both pipelines
    /// express "from this day" the same way rather than inventing a second idiom.
    ///
    /// `None` = no bound = ingest everything (the cursor still skips unchanged
    /// units, so this stays correct, just less selective).
    pub fn as_of_stamp_ns(&self) -> Option<i64> {
        self.as_of.map(|d| {
            d.and_hms_opt(0, 0, 0)
                .map(|dt| dt.and_utc().timestamp_nanos_opt().unwrap_or(0))
                .unwrap_or(0)
        })
    }

    /// The week bound on a coverage backfill: `None` = all history.
    ///
    /// An unparseable bound is an ERROR, not a fallback to `None`. Defaulting
    /// would silently run the workspace's real test suite across its entire history
    /// because a string was malformed — far more work than was asked for.
    pub fn coverage_weeks(&self) -> Result<Option<u32>, String> {
        match self.folder_path.as_str() {
            "" => Ok(None),
            w => w.parse::<u32>().map(Some).map_err(|e| {
                format!("{}: expected a week count in `folder_path`, got {w:?} ({e})", self.kind)
            }),
        }
    }

    /// The next retry attempt for a failed task (D6c): same identity
    /// (kind/paths/module/branch/url/parent), `retry_number` incremented, and
    /// all runtime state reset — the queue assigns a fresh `id` on re-enqueue,
    /// and a retry carries no inherited deps (a re-driven leaf runs on its own).
    pub fn retry(&self) -> Self {
        Self {
            id: 0,
            kind: self.kind.clone(),
            folder_path: self.folder_path.clone(),
            path: self.path.clone(),
            parent_task_id: self.parent_task_id,
            module_id: self.module_id.clone(),
            branch: self.branch.clone(),
            url: self.url.clone(),
            as_of: self.as_of,
            force: false,
            live: self.live,
            awaits_compile: self.awaits_compile,
            status: TaskStatus::Pending,
            depends_on: Vec::new(),
            scope: Scope::default(),
            error: None,
            retry_number: self.retry_number + 1,
            // Cross-task lineage survives: a boot-requeued task that fails
            // retryably in-session still names the attempt it retries.
            retried_from: self.retried_from,
            created_at: Instant::now(),
            started_at: None,
            completed_at: None,
        }
    }

    pub fn with_parent(mut self, parent_id: u64) -> Self {
        self.parent_task_id = Some(parent_id);
        self
    }

    pub fn with_branch(mut self, branch: &str) -> Self {
        self.branch = Some(branch.to_string());
        self
    }

    #[allow(dead_code)]
    pub fn with_url(mut self, url: &str) -> Self {
        self.url = Some(url.to_string());
        self
    }

    /// Set the target `computed_on` day for a metrics compute (`ComputeGroupMetrics`).
    /// `None` (the default) is the incremental "today" run; `Some(D)` targets the
    /// single historical day `D`. The `ComputeWorkspaceMetrics` parent stamps the
    /// frozen `as_of` here on every `ComputeGroupMetrics` child.
    #[allow(dead_code)]
    pub fn with_as_of(mut self, as_of: chrono::NaiveDate) -> Self {
        self.as_of = Some(as_of);
        self
    }

    /// Derive folder name from folder_path (basename).
    pub fn folder_name(&self) -> &str {
        std::path::Path::new(&self.folder_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
    }

    /// Narrow (or widen) what this task may examine.
    pub fn with_scope(mut self, scope: Scope) -> Self {
        self.scope = scope;
        self
    }

    /// Carry a forced rescan down the chain. A no-op when false, so a caller
    /// that does not care writes nothing.
    pub fn forced(mut self, force: bool) -> Self {
        self.force = force;
        self
    }

    /// Mark this task as work for files changing now (see [`Task::live`]).
    pub fn live(mut self, live: bool) -> Self {
        self.live = live;
        self
    }

    /// Mark this parse as a placement pass (see [`Task::awaits_compile`]).
    pub fn awaiting_compile(mut self, awaits: bool) -> Self {
        self.awaits_compile = awaits;
        self
    }

    pub fn blocked_by(mut self, deps: Vec<u64>) -> Self {
        if !deps.is_empty() {
            self.status = TaskStatus::Blocked;
            self.depends_on = deps;
        }
        self
    }

    #[allow(dead_code)]
    pub fn is_runnable(&self) -> bool {
        self.status == TaskStatus::Pending
    }

    #[allow(dead_code)]
    pub fn is_barrier(&self) -> bool {
        matches!(self.kind, TaskKind::ResolveLibs | TaskKind::DetectCommunities)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_creation() {
        let t = Task::new(TaskKind::ProcessFile, "/code/myrepo", "/code/myrepo/src/file.ts");
        assert_eq!(t.kind, TaskKind::ProcessFile);
        assert_eq!(t.folder_path, "/code/myrepo");
        assert_eq!(t.path, "/code/myrepo/src/file.ts");
        assert_eq!(t.folder_name(), "myrepo");
        assert_eq!(t.status, TaskStatus::Pending);
        assert!(t.is_runnable());
        assert!(!t.is_barrier());
    }

    #[test]
    fn blocked_task() {
        let t = Task::new(TaskKind::DetectCommunities, "/code/myrepo", "/code/myrepo")
            .blocked_by(vec![1, 2, 3]);
        assert_eq!(t.status, TaskStatus::Blocked);
        assert!(!t.is_runnable());
        assert!(t.is_barrier());
        assert_eq!(t.depends_on, vec![1, 2, 3]);
    }

    #[test]
    fn new_task_starts_at_retry_zero() {
        assert_eq!(Task::new(TaskKind::ProcessFile, "r", "p").retry_number, 0);
    }

    #[test]
    fn task_kind_display() {
        assert_eq!(TaskKind::ScanRoot.to_string(), "scan_root");
        assert_eq!(TaskKind::ProcessFile.to_string(), "process_file");
        assert_eq!(TaskKind::ResolveLibs.to_string(), "resolve_libs");
        assert_eq!(TaskKind::IndexLibrary.to_string(), "index_library");
        assert_eq!(TaskKind::IndexLibraryPage.to_string(), "index_library_page");
        assert_eq!(TaskKind::DetectCommunities.to_string(), "detect_communities");
        assert_eq!(TaskKind::ExtractDeps.to_string(), "extract_deps");
        assert_eq!(TaskKind::MeasureVerdicts.to_string(), "measure_verdicts");
        assert_eq!(TaskKind::ScanDocDrift.to_string(), "scan_doc_drift");
        assert_eq!(TaskKind::ClassifyPendingVerdicts.to_string(), "classify_pending_verdicts");
        assert_eq!(TaskKind::AdvanceRun.to_string(), "advance_run");
        assert_eq!(TaskKind::PublishRelaySegments.to_string(), "publish_relay_segments");
        assert_eq!(TaskKind::ComputeGroupMetrics.to_string(), "compute_group_metrics");
        assert_eq!(TaskKind::ComputeHealth.to_string(), "compute_health");
        assert_eq!(TaskKind::ComputeWorkspaceMetrics.to_string(), "compute_workspace_metrics");
    }

    #[test]
    fn watchdog_timeout_is_bounded_and_tiered() {
        // Light per-file tasks get the short cap; heavy/whole-repo/network tasks
        // get the long cap. Spot-checks of the tiering, now read off the descriptor.
        let short = std::time::Duration::from_secs(180);
        let long = std::time::Duration::from_secs(600);
        assert_eq!(TaskKind::ProcessFile.watchdog_timeout(), short);
        assert_eq!(TaskKind::ScanRoot.watchdog_timeout(), long);
        assert_eq!(TaskKind::ComputeGroupMetrics.watchdog_timeout(), long);
        // The per-workspace parent only freezes as_of + enqueues → short bucket.
        assert_eq!(TaskKind::ComputeWorkspaceMetrics.watchdog_timeout(), short);
        // The terminal barrier gets a WIDER budget: community detection on a huge
        // edge-heavy folder legitimately runs many minutes and must not be
        // watchdog-killed into a retry-timeout loop.
        assert!(TaskKind::DetectCommunities.watchdog_timeout() > long);
        // Coverage runs the workspace's real test suite per commit — the widest.
        assert!(
            TaskKind::BackfillCoverage.watchdog_timeout()
                > TaskKind::DetectCommunities.watchdog_timeout()
        );

        // Iterating ALL rather than a hand-copied list: the old version repeated
        // every variant here, so a new kind was covered only if someone
        // remembered to add it in two places.
        for k in TaskKind::ALL {
            assert!(k.watchdog_timeout().as_secs() > 0, "{k} must have a positive cap");
        }
    }

    #[test]
    fn every_kind_is_in_all_exactly_once() {
        // `info()` is exhaustive, so the compiler already forces a new variant to
        // declare a descriptor. This catches the other half — that it also lands
        // in ALL, which nothing else enforces.
        let mut names: Vec<&str> = TaskKind::ALL.iter().map(|k| k.info().name).collect();
        let total = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), total, "a kind appears twice in ALL");
        assert_eq!(total, 46, "ALL is missing a kind — add it beside its info() arm");
    }

    #[test]
    fn kind_names_are_snake_case_and_stable() {
        // The name is the wire value written to activity.task_executions.task_kind,
        // which is a Postgres enum. A name that does not match a value there fails
        // at INSERT, on a fire-and-forget path that only logs — so drift would be
        // invisible until someone read the log. Check the shape here.
        for k in TaskKind::ALL {
            let n = k.info().name;
            assert!(!n.is_empty(), "{k} has an empty name");
            assert!(
                n.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "{k} name {n:?} must be snake_case to match the DB enum"
            );
            assert_eq!(k.to_string(), n, "Display must be the descriptor name");
        }
    }

    #[test]
    fn pipelines_and_stages_are_assigned_coherently() {
        // Coordinators do no work themselves — they enqueue and finish in
        // milliseconds — so a coordinator with a long budget is a modelling
        // mistake worth catching.
        for k in TaskKind::ALL {
            let i = k.info();
            if i.stage == Stage::Coordinate {
                assert!(
                    i.budget_secs <= 180,
                    "{k} coordinates but claims a {}s budget — coordinators enqueue, they do not work",
                    i.budget_secs
                );
            }
        }
    }

    /// A retried placement pass is still a placement pass: dropping the flag on
    /// retry would turn it into a provisional parse, which queues another
    /// placement pass — a loop for as long as the compile stays stale.
    ///
    /// Breaking mutation: reset `awaits_compile` in `retry()`.
    #[test]
    fn a_retried_placement_pass_still_awaits_the_compile() {
        let t = Task::for_file(TaskKind::ProcessFile, "/repo", "/repo/a.rs")
            .live(true)
            .awaiting_compile(true);
        let again = t.retry();
        assert!(again.awaits_compile, "still a placement pass");
        assert!(again.live, "still live");
        assert!(!Task::for_file(TaskKind::ProcessFile, "/repo", "/repo/a.rs").awaits_compile);
    }

    #[test]
    fn typed_constructors_and_accessors_round_trip() {
        let pid = uuid::Uuid::new_v4();
        let t = Task::for_workspace(TaskKind::AnalyzeWorkspace, &pid);
        assert_eq!(t.workspace_id().unwrap(), pid, "a workspace task reads its id back");

        let t = Task::for_capture(TaskKind::IngestCapture, "zed", "thread-1");
        assert_eq!(t.capture_source(), "zed");
        assert_eq!(t.path, "thread-1");

        let t = Task::for_file(TaskKind::ProcessFile, "/repo", "/repo/a.rs");
        assert_eq!(t.folder_abs_path(), "/repo");
        assert_eq!(t.path, "/repo/a.rs");
    }

    #[test]
    fn a_wrong_payload_is_an_error_not_a_silent_miss() {
        // The failure this contract exists to surface. Before it, a folder path
        // handed to a workspace-scoped kind parsed as garbage deep inside a handler
        // — or worse, looked up nothing and read as "no data".
        let t = Task::new(TaskKind::AnalyzeWorkspace, "", "/not/a/uuid");
        let err = t.workspace_id().unwrap_err();
        assert!(err.contains("expected a workspace id"), "got: {err}");
        assert!(err.contains("analyze_workspace"), "the error names the kind: {err}");
    }

    #[test]
    fn a_malformed_week_bound_refuses_rather_than_running_all_history() {
        // Defaulting to None here would silently run the workspace's real test suite
        // across its ENTIRE history because a string was malformed — far more work
        // than was asked for, and expensive.
        let pid = uuid::Uuid::new_v4();
        assert_eq!(Task::for_coverage_backfill(&pid, Some(4)).coverage_weeks().unwrap(), Some(4));
        assert_eq!(Task::for_coverage_backfill(&pid, None).coverage_weeks().unwrap(), None);

        let bad = Task::new(TaskKind::BackfillCoverage, "not-a-number", &pid.to_string());
        assert!(bad.coverage_weeks().is_err(), "a malformed bound must not default to all history");
    }

    #[test]
    fn as_of_is_the_one_way_a_task_says_from_this_day() {
        // The phase's claim, as a test: a backfill is a DATE PARAMETER on the
        // normal work, not a separate kind. Metrics already used `as_of` this way;
        // captures now read the same field rather than inventing a second idiom.
        let mut t = Task::new(TaskKind::IngestCaptures, "", "");
        assert_eq!(t.as_of_stamp_ns(), None, "unbounded by default — ingest everything");

        t.as_of = chrono::NaiveDate::from_ymd_opt(2026, 6, 1);
        let stamp = t.as_of_stamp_ns().expect("a bounded task yields a stamp");
        // 2026-06-01T00:00:00Z in epoch nanoseconds.
        let expected = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_nanos_opt()
            .unwrap();
        assert_eq!(stamp, expected, "the bound is the day's UTC midnight, in ns");

        // The units it must compare against are mtime nanoseconds, so a unit from
        // the day before the bound sorts below it and a later one above.
        let day_before = expected - 86_400_000_000_000;
        assert!(day_before < stamp, "an older unit is skipped by the bound");
        assert!(expected + 1 > stamp, "a newer unit is kept");
    }
}
