//! Transcript ingestion (#73) — backfill the assistant/user prose the hook
//! stream lacks, from agent transcripts. Resumable per-adapter workers: each
//! adapter knows a source's cache layout + id scheme and parses files into
//! turns; ingestion advances a per-file cursor so re-runs only touch changed
//! files. Ingest is LLM-free — the analyzer's LLM tiers consume the corpus
//! selectively.
//!
//! Chunked execution: `IngestCaptures` is a *dispatcher* that enqueues one
//! `IngestCapture` task per changed transcript, so ingestion interleaves
//! with other work (scans, etc.) and one huge/bad file can't block the rest.

use sensei_store::pg_store::HookEventRow;
use std::path::PathBuf;

pub mod consent;

use sensei_transcript::{
    ParsedTranscript, TranscriptAdapter, TranscriptGranularity, claude_root, copilot_home,
    cursor_transcript_root, muse_sessions_root, opencode_db_path, vscode_user_root, zed_db_path,
};
use sensei_transcript::{claude, copilot_cli, cursor, muse, opencode, vscode, zed};

#[cfg(test)]
#[derive(Debug, Default, PartialEq)]
pub struct BackfillReport {
    pub files_seen: u32,
    pub files_ingested: u32,
    pub files_skipped: u32,
    pub turns_upserted: u32,
}

/// Outcome of ingesting one transcript file.
pub struct IngestOutcome {
    #[cfg_attr(not(test), allow(dead_code))] // read by backfill_all (test helper)
    pub skipped: bool,
    pub turns: u32,
    /// Workspace to (re)analyze because a historical session was synthesized (#75).
    pub analyze_workspace: Option<uuid::Uuid>,
    /// The client session whose turns were written, when any were.
    pub session_id: Option<String>,
}

impl IngestOutcome {
    fn skipped() -> Self {
        Self { skipped: true, turns: 0, analyze_workspace: None, session_id: None }
    }
}

/// Transcript watch targets for the consented sources: (path, source,
/// granularity), existing paths only. Unconsented sources are never even
/// listed; missing adapter dirs are not watched. Roots resolve under the
/// transcript home, so test mode watches fixtures and never real dirs.
pub fn transcript_watch_targets(
    consented: &std::collections::HashSet<String>,
) -> Vec<(PathBuf, &'static str, TranscriptGranularity)> {
    let mut out = Vec::new();
    let mut consider = |source: &'static str, path: PathBuf, granularity: TranscriptGranularity| {
        if consented.contains(source) && path.exists() {
            out.push((path, source, granularity));
        }
    };
    consider("claude_code", claude_root(), TranscriptGranularity::PerFile);
    consider("cursor", cursor_transcript_root(), TranscriptGranularity::PerFile);
    consider("copilot_cli", copilot_home(), TranscriptGranularity::PerFile);
    consider("muse", muse_sessions_root(), TranscriptGranularity::PerFile);
    consider("zed", zed_db_path(), TranscriptGranularity::WholeDb);
    consider("opencode", opencode_db_path(), TranscriptGranularity::WholeDb);
    for user in vscode::VARIANTS.iter().filter_map(|v| vscode_user_root(v)) {
        if !consented.contains("vscode") {
            break;
        }
        if user.is_dir() {
            out.push((user.clone(), "vscode", TranscriptGranularity::PerFile));
        }
        if let Some(db) = vscode::otel_db_path(&user) {
            out.push((db, "vscode", TranscriptGranularity::WholeDb));
        }
    }
    out
}

/// All configured transcript adapters.
fn adapters() -> Vec<Box<dyn TranscriptAdapter>> {
    vec![
        Box::new(claude::ClaudeAdapter::new(claude_root())),
        Box::new(zed::ZedAdapter::new(zed_db_path())),
        Box::new(opencode::OpenCodeAdapter::new(opencode_db_path())),
        Box::new(cursor::CursorAdapter::new(cursor_transcript_root())),
        Box::new(vscode::VscodeAdapter::installed()),
        Box::new(copilot_cli::CopilotCliAdapter::new(copilot_home())),
        Box::new(muse::MuseAdapter::new(muse_sessions_root())),
    ]
}

/// The adapters the user has consented to (#218) — and ONLY those. `dispatch`
/// walks this, never `adapters()` directly.
pub fn consented_adapters(
    consented: &std::collections::HashSet<String>,
) -> Vec<Box<dyn TranscriptAdapter>> {
    adapters().into_iter().filter(|a| consented.contains(a.source())).collect()
}

/// Resolve an adapter for a capture source (used by the per-unit handler — the
/// root/db-path only matters for `units`, which the per-unit path doesn't use).
pub fn adapter_for_source(source: &str) -> Option<Box<dyn TranscriptAdapter>> {
    match source {
        "claude_code" => Some(Box::new(claude::ClaudeAdapter::new(claude_root()))),
        "zed" => Some(Box::new(zed::ZedAdapter::new(zed_db_path()))),
        "opencode" => Some(Box::new(opencode::OpenCodeAdapter::new(opencode_db_path()))),
        "cursor" => Some(Box::new(cursor::CursorAdapter::new(cursor_transcript_root()))),
        "vscode" => Some(Box::new(vscode::VscodeAdapter::installed())),
        "copilot_cli" => Some(Box::new(copilot_cli::CopilotCliAdapter::new(copilot_home()))),
        "muse" => Some(Box::new(muse::MuseAdapter::new(muse_sessions_root()))),
        _ => None,
    }
}

/// Ingest one transcript unit (a file for Claude, a thread row for Zed): skip if
/// unchanged since last ingest (cursor) or gone/oversized, else parse + upsert
/// turns + advance the cursor. Idempotent.
pub async fn ingest_one(
    pg: &sensei_store::pg_store::PgStore,
    adapter: &dyn TranscriptAdapter,
    key: &str,
) -> Result<IngestOutcome, String> {
    let Some(session_id) = adapter.session_id_for(key) else {
        return Ok(IngestOutcome::skipped());
    };
    let Some(stamp) = adapter.stamp_for(key) else {
        return Ok(IngestOutcome::skipped()); // unit gone
    };
    // The cursor gates the expensive PROSE re-ingest; synthesis (#75) gates on
    // whether the session has events yet (so an already-prose-ingested but
    // never-synthesized historical session still gets imported). Load the
    // content only if there's something to do.
    //
    // Every gate read PROPAGATES its error: read as a default, a database fault
    // decided "fresh", "has events" or "needs no backfill" and the ingest
    // reported a skip — a success — so the session's tokens were never written
    // and nothing said why (#280). A failed read fails the task, which retries.
    let prev = pg.get_capture_watermark(adapter.source(), key).await?;
    // Read before and ignored as untracked (#125), and unchanged since: there is
    // nothing new to decide until the file changes or a repository is registered.
    if matches!(prev, Some(w) if w.untracked && w.mtime_ns >= stamp) {
        return Ok(IngestOutcome::skipped());
    }
    let prose_fresh = matches!(prev, Some(w) if !w.untracked && w.mtime_ns >= stamp);
    let needs_synth = !pg.session_has_events(&session_id).await?;
    // A session captured before token-capture existed still needs its model + token
    // usage backfilled from the transcript — force a metadata refresh for it even
    // when prose + events are already fresh. `false` for new sessions (synthesis
    // sets their metadata) and for sessions already attempted (skip the re-read,
    // even a token-less source), keyed on the `meta_synced_at` marker.
    let needs_meta = pg.session_needs_meta_backfill(&session_id).await?;
    // Fresh means nothing to do only for a session in scope. One with no row
    // may be an orphan written before the scope rule (#125); it is read once
    // more, so the scope gate below can ignore it and record the skip.
    let has_row = pg.session_exists(&session_id).await?;
    if prose_fresh && !needs_synth && !needs_meta && has_row {
        // The file is live (its stamp read) and in scope (its session has a
        // row): advance its backup's sighting so retention never expires a
        // present file. No content re-read — fresh means bytes unchanged.
        // Best-effort, like every backup write: it must never fail the ingest.
        if let Err(e) = pg.touch_transcript_raw(adapter.source(), key).await {
            tracing::warn!(error = %e, source = adapter.source(), file = key, "transcript_raw: touch failed");
        }
        return Ok(IngestOutcome::skipped());
    }
    // Adapter owns the read + its own oversize/format guards (returns None to skip).
    // Read and parse ONCE into the common structure (the adapter owns the read and
    // its guards; a line-based source streams, so size is not a reason to skip);
    // every persistence step below reads from `parsed` — the adapter→persistence seam.
    let Some(parsed) = adapter.parse_file(key) else {
        return Ok(IngestOutcome::skipped());
    };
    // Ingestion is scoped to the folders under the watch roots (#125, user
    // decision 2026-10-25). A session is in scope when it has a row (hooks
    // attributed it) or one of its cwds is a tracked folder (synthesis will).
    // Hook EVENTS are not attribution: hooks record them for any cwd. Out of
    // scope, the transcript is ignored — its turns are not kept, so no turn set
    // is left without its session.
    if !has_row && tracked_folder(pg, &parsed.cwds).await?.is_none() {
        pg.ignore_untracked_transcript(adapter.source(), key, &session_id, stamp).await?;
        return Ok(IngestOutcome::skipped());
    }
    // 1. prose turns (#73) — only when stale.
    let mut turns = 0u32;
    if !prose_fresh {
        let (provider, model_name) = match &parsed.model {
            Some((p, m)) => (Some(p.as_str()), Some(m.as_str())),
            None => (None, None),
        };
        turns = pg
            .upsert_transcript_turns(
                &sensei_store::pg_store::TranscriptSource {
                    source: adapter.source(),
                    session_id: &session_id,
                    family: adapter.family(),
                    provider,
                    model: model_name,
                },
                &parsed.turns,
            )
            .await?;
        // The session's API responses, each once (session-api-cost C2). Only a
        // source that reports per response writes them; the rest have none to replace.
        if !parsed.messages.is_empty() {
            pg.upsert_transcript_messages(adapter.source(), &session_id, &parsed.messages).await?;
        }
        // The count recorded is what was WRITTEN, not what was parsed. Recording
        // `parsed.turns.len()` made the stored number incapable of disagreeing
        // with reality, so a watermark claiming turns that no longer exist was
        // undetectable — 1,986 Zed turns were claimed against an empty table for
        // two days (#125). With the real count, that mismatch is queryable.
        pg.set_capture_watermark(&sensei_store::pg_store::CaptureWatermarkRow {
            source: adapter.source(),
            file_path: key,
            session_id: Some(&session_id),
            mtime_ns: stamp,
            turns: turns as i32,
        })
        .await?;
    }
    // 1b. raw backup: the file's bytes as read, gzipped + keyed by sha, so a
    // rotated file stays recoverable for the retention window. Re-reads via
    // `load_content` — the parse above may have streamed without keeping the
    // bytes — so units too large to hold whole simply get no backup.
    // Best-effort: a backup failure warns and the ingest continues; the next
    // tick retries.
    if let Some(content) = adapter.load_content(key)
        && let Err(e) =
            pg.upsert_transcript_raw(adapter.source(), key, &session_id, content.as_bytes()).await
    {
        tracing::warn!(error = %e, source = adapter.source(), file = key, "transcript_raw: backup failed");
    }
    // 2. historical-bootstrap: synthesize the session + events if not already
    // captured (#75), so the existing enricher can derive its metrics.
    let analyze_workspace = if needs_synth {
        synthesize_session(pg, &parsed, &session_id, adapter.family()).await
    } else {
        None
    };
    // 3. session metadata (inference model + token usage): refresh from the
    //    transcript whether the session was just synthesized or already existed, so
    //    a re-run backfills columns added after the session was first captured.
    //    Idempotent; a miss leaves the column untouched (never a fabricated value).
    set_session_metadata(pg, &session_id, &parsed, adapter.host()).await;
    let session_id = (turns > 0).then(|| session_id.clone());
    Ok(IngestOutcome { skipped: false, turns, analyze_workspace, session_id })
}

/// Persist a session's inference model + token usage from the already-parsed
/// [`ParsedTranscript`]. The coordinator owns this write centrally (adapters stay
/// pure parsers). Only supplies a value the source actually carries — an absent
/// model/usage leaves the column as-is (never a fabricated default) — and always
/// stamps `meta_synced_at` so the attempt is made at most once per session.
async fn set_session_metadata(
    pg: &sensei_store::pg_store::PgStore,
    session_id: &str,
    parsed: &ParsedTranscript,
    host: Option<&str>,
) {
    let (provider, model_name) = match &parsed.model {
        Some((p, m)) => (Some(p.as_str()), Some(m.as_str())),
        None => (None, None),
    };
    // `bigint` columns: a long session's input passes 2³¹ (1.96 billion tokens,
    // nearly all cache, was measured in one), which the old `integer` columns —
    // and an `i32::try_from` that dropped what did not fit — could not hold (#280).
    // `tokens_in` keeps its established meaning — ALL input the model processed —
    // so existing consumers are unaffected; the split rides alongside in its own
    // columns rather than changing what the old one means.
    let t = parsed.tokens;
    let (tokens_in, tokens_out) = match &t {
        Some(t) => (Some(t.total_input()), Some(t.output + t.reasoning.unwrap_or(0))),
        None => (None, None),
    };
    if let Err(e) = pg
        .set_session_metadata(
            session_id,
            &sensei_store::pg_store::SessionMetadataPatch {
                provider,
                model: model_name,
                tokens_in,
                tokens_out,
                split: t.as_ref(),
                host,
            },
        )
        .await
    {
        tracing::warn!(error = %e, session = %session_id, "set_session_metadata: write failed");
    }
    // Then the per-turn sum (#280): where the session has turn rows — this
    // transcript's, and any hook turns — they decide its tokens, so a turn both
    // sources saw counts once and a subagent's hook-only turn counts at all.
    if let Err(e) = pg.refresh_session_tokens(session_id).await {
        tracing::warn!(error = %e, session = %session_id, "refresh_session_tokens failed");
    }
}

/// The tracked folder a session's cwds belong to: the first cwd that IS a
/// folder, else the first whose nearest tracked ANCESTOR is one — so a
/// subdirectory cwd, or one under a renamed path (both lookups are
/// alias-aware), still resolves. `None` when no cwd is under a tracked folder.
async fn tracked_folder(
    pg: &sensei_store::pg_store::PgStore,
    cwds: &[String],
) -> Result<Option<(String, uuid::Uuid, Option<uuid::Uuid>)>, String> {
    for cwd in cwds {
        if let Some((folder_id, workspace_id)) = pg.get_folder_ids_by_path(cwd).await? {
            return Ok(Some((cwd.clone(), folder_id, workspace_id)));
        }
    }
    for cwd in cwds {
        if let Some((folder_id, workspace_id)) = pg.find_folder_for_path(cwd).await? {
            return Ok(Some((cwd.clone(), folder_id, workspace_id)));
        }
    }
    Ok(None)
}

/// Historical-bootstrap (#75): if this session has no events yet (not
/// live-captured / not already imported), reconstruct it from the transcript —
/// resolve the workspace from a cwd, create the session, and synthesize its event
/// stream so `analyze_workspace` can enrich it. Returns the workspace to analyze.
async fn synthesize_session(
    pg: &sensei_store::pg_store::PgStore,
    parsed: &ParsedTranscript,
    session_id: &str,
    family: &str,
) -> Option<uuid::Uuid> {
    // A source that can't reconstruct events (empty) has no session to synthesize.
    if parsed.events.is_empty() {
        return None;
    }
    // dedup: never double-count a live-captured / already-imported session.
    match pg.session_has_events(session_id).await {
        Ok(true) => return None,
        Ok(false) => {}
        Err(e) => {
            tracing::warn!(error = %e, "synthesize_session: events check failed");
            return None;
        }
    }
    // workspace mapping: first cwd that is a tracked folder (exact) wins. Both the
    // exact lookup and the ancestor fallback are alias-aware, so a cwd recorded
    // under a since-renamed path resolves to the current folder. When no cwd is an
    // exact folder, fall back to the nearest tracked ANCESTOR — so a subdirectory
    // cwd (or a subdir of a renamed repo covered by a single root alias) still
    // attributes to the right workspace instead of being dropped.
    let resolved = match tracked_folder(pg, &parsed.cwds).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, session = %session_id, "synthesize_session: folder lookup failed");
            return None;
        }
    };
    let Some((cwd, folder_id, workspace_id)) = resolved else {
        tracing::debug!(session = %session_id, "synthesize_session: no tracked folder for cwds — skipping");
        return None;
    };
    if let Err(e) = pg
        .record_session_event(&sensei_store::pg_store::SessionEventRow {
            client_session_id: session_id,
            folder_id: &folder_id,
            workspace_id: workspace_id.as_ref(),
            family,
            is_end: true,
        })
        .await
    {
        tracing::warn!(error = %e, "synthesize_session: record_session_event failed");
        return None;
    }
    let started = parsed.events.iter().map(|e| e.ts).min().unwrap_or(0);
    let completed = parsed.events.iter().map(|e| e.ts).max().unwrap_or(0);
    // Session start/completed timestamps power the "Duration" column
    // on the observatory. If this write fails silently the row still
    // shows up but with a blank duration — surface the failure so the
    // observability isn't itself invisible.
    if let Err(e) = pg.set_session_history(session_id, started, completed).await {
        tracing::warn!(error = %e, session = %session_id, "synthesize_session: set_session_history failed");
    }
    // Model + token usage are refreshed by the caller (`set_session_metadata`) so a
    // re-run backfills sessions synthesized before those columns existed.
    for ev in &parsed.events {
        let payload = match ev.event_type.as_str() {
            "UserPromptSubmit" => serde_json::json!({ "prompt": ev.prompt }),
            // Carry the FULL tool_input (bash command / skill / agent params) so the
            // enrich worker derives call_info/plugin/method just like a live event;
            // fall back to the file_path-only shape when the transcript lacked an input.
            "PostToolUse" => serde_json::json!({
                "tool_input": ev.tool_input.clone()
                    .unwrap_or_else(|| serde_json::json!({ "file_path": ev.file_path })),
            }),
            _ => serde_json::json!({}),
        };
        if let Err(e) = pg
            .insert_hook_event(&HookEventRow {
                session_id,
                assistant_family: family,
                event_type: &ev.event_type,
                tool_name: ev.tool_name.as_deref(),
                cwd: Some(&cwd),
                ts: ev.ts,
                success: None,
                payload: &payload,
            })
            .await
        {
            tracing::warn!(error = %e, session = %session_id, "synthesize_session: insert_hook_event failed");
        }
    }
    tracing::info!(session = %session_id, events = parsed.events.len(), "synthesize_session: imported historical session");
    workspace_id
}

/// Ingest every file across all adapters in-process (no queue). Test helper
/// exercising the ingest+skip path end-to-end; the production path is the
/// chunked dispatcher (`run_backfill` -> per-file `run_ingest_capture`).
#[cfg(test)]
pub async fn backfill_all(
    pg: &sensei_store::pg_store::PgStore,
    adapters: &[Box<dyn TranscriptAdapter>],
) -> BackfillReport {
    let mut report = BackfillReport::default();
    for ad in adapters {
        for unit in ad.units() {
            report.files_seen += 1;
            match ingest_one(pg, ad.as_ref(), &unit.key).await {
                Ok(o) if o.skipped => report.files_skipped += 1,
                Ok(o) => {
                    report.files_ingested += 1;
                    report.turns_upserted += o.turns;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "transcript backfill: ingest failed");
                    report.files_skipped += 1;
                }
            }
        }
    }
    report
}

/// Both session repairs, run together — the ONE place either is invoked.
///
/// There are two entry points to a transcript backfill (the scheduled task and
/// the HTTP trigger), and they had drifted: the trigger called only the
/// events-based repair, so a fix added to the task path silently did not apply to
/// the button. Sharing one function is what makes "part of the backfill" true of
/// both rather than of whichever path happened to be edited.
///
/// Order matters. The events-based repair runs first because an event carries a
/// cwd per record — a stronger attribution signal than the transcript's
/// thread-level one — so anything it can resolve is resolved better there.
///
/// Both are idempotent and cheap: each only looks at sessions that do not exist,
/// so re-running converges rather than duplicating. Neither is fatal — a repair
/// failure logs and lets the ingest stand.
pub async fn repair_sessions(pg: &sensei_store::pg_store::PgStore) -> u32 {
    let mut repaired = 0u32;
    match pg.repair_orphaned_sessions().await {
        Ok(n) => {
            if n > 0 {
                tracing::info!(repaired = n, "repair_sessions: re-attached orphaned sessions");
            }
            repaired += n;
        }
        Err(e) => tracing::warn!(error = %e, "repair_sessions: repair_orphaned_sessions failed"),
    }
    // Transcripts whose prose was ingested but whose session was never
    // synthesized (no reconstructable events, or no cwd resolved at the time). A
    // folder tracked LATER makes an earlier cwd resolvable, so this converges on
    // every backfill instead of needing a one-off sweep.
    match pg.repair_sessions_from_transcripts().await {
        Ok(n) => {
            if n > 0 {
                tracing::info!(repaired = n, "repair_sessions: created sessions from transcripts");
            }
            repaired += n;
        }
        Err(e) => {
            tracing::warn!(error = %e, "repair_sessions: repair_sessions_from_transcripts failed")
        }
    }
    // Then tokens (#280): every session with turn rows to its sums. A transcript
    // already ingested is skipped as fresh, so this is what brings a session
    // captured before turn_usage existed — or one re-attached above — to it.
    match pg.refresh_all_session_tokens().await {
        Ok(n) if n > 0 => tracing::info!(sessions = n, "repair_sessions: token sums refreshed"),
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "repair_sessions: refresh_all_session_tokens failed"),
    }
    repaired
}

/// A two-prompt Claude Code transcript, shared by this module's tests and
/// the transcript task handlers'.
#[cfg(test)]
pub const SAMPLE: &str = r#"
{"type":"user","timestamp":"2026-06-22T10:00:00.000Z","message":{"role":"user","content":"add a login page"}}
{"type":"assistant","timestamp":"2026-06-22T10:00:02.000Z","message":{"role":"assistant","content":[{"type":"text","text":"On it."}]}}
{"type":"user","timestamp":"2026-06-22T10:00:04.000Z","message":{"role":"user","content":[{"type":"tool_result","content":"ok"}]}}
{"type":"user","timestamp":"2026-06-22T10:01:00.000Z","message":{"role":"user","content":"now wire it up"}}
{"type":"assistant","timestamp":"2026-06-22T10:01:01.000Z","message":{"role":"assistant","content":[{"type":"text","text":"Wired."}]}}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use sensei_transcript::UnitRef;

    /// Env guard: the tests below mutate `SENSEI_TRANSCRIPT_TEST_ROOT`, and
    /// cargo runs tests in parallel threads — both hold this while they do.
    static ENV_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Test mode redirects EVERY adapter root under `SENSEI_TRANSCRIPT_TEST_ROOT`
    /// — the e2e harness flag that lets transcript scenarios run against
    /// fixtures.
    #[test]
    fn test_root_redirects_all_adapter_roots() {
        let _guard = ENV_GUARD.lock().unwrap();
        // SAFETY: guarded — the only two tests touching this var hold the lock.
        unsafe { std::env::set_var("SENSEI_TRANSCRIPT_TEST_ROOT", "/tmp/tx-test-root") };
        let t = PathBuf::from("/tmp/tx-test-root");
        assert_eq!(claude_root(), t.join(".claude/projects"));
        assert_eq!(zed_db_path(), t.join("Library/Application Support/Zed/threads/threads.db"));
        assert_eq!(opencode_db_path(), t.join(".local/share/opencode/opencode.db"));
        assert_eq!(cursor_transcript_root(), t.join(".cursor/projects"));
        assert_eq!(copilot_home(), t.join(".copilot"));
        assert_eq!(vscode_user_root("Code"), Some(t.join("Code/User")));
        // SAFETY: guarded (see above).
        unsafe { std::env::remove_var("SENSEI_TRANSCRIPT_TEST_ROOT") };
        assert_eq!(claude_root(), sensei_model::paths::home().join(".claude/projects"));
    }

    /// Watch targets: consented sources with existing paths only — an
    /// unconsented source is never even listed, a missing adapter dir is
    /// not watched. Db-backed sources watch the db file (whole-db
    /// granularity); file sources watch their dirs.
    #[test]
    fn watch_targets_cover_consented_existing_sources_only() {
        let _guard = ENV_GUARD.lock().unwrap();
        let root = std::env::temp_dir().join(format!("sensei-tx-watch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".claude/projects")).unwrap();
        std::fs::create_dir_all(root.join(".local/share/opencode")).unwrap();
        std::fs::write(root.join(".local/share/opencode/opencode.db"), b"sqlite").unwrap();
        // SAFETY: guarded (see above).
        unsafe {
            std::env::set_var("SENSEI_TRANSCRIPT_TEST_ROOT", root.to_string_lossy().to_string())
        };

        let consented: std::collections::HashSet<String> =
            ["claude_code", "opencode", "cursor"].into_iter().map(str::to_string).collect();
        let targets = transcript_watch_targets(&consented);
        let by_source: std::collections::HashMap<_, _> =
            targets.iter().map(|(_, s, g)| (*s, *g)).collect();
        use sensei_transcript::TranscriptGranularity;
        assert_eq!(by_source.get("claude_code"), Some(&TranscriptGranularity::PerFile));
        assert_eq!(by_source.get("opencode"), Some(&TranscriptGranularity::WholeDb));
        assert!(!by_source.contains_key("cursor"), "missing dir is not watched");
        assert!(!by_source.contains_key("zed"), "unconsented is never listed");

        unsafe { std::env::remove_var("SENSEI_TRANSCRIPT_TEST_ROOT") };
        std::fs::remove_dir_all(&root).ok();
    }

    /// #280: a backfill's repair pass brings existing sessions to their turn sums.
    /// A fully-ingested transcript is skipped as fresh, so without this pass a
    /// session captured before turn_usage existed keeps its old figures for ever.
    ///
    /// MUTATION: drop the token step from `repair_sessions` — tokens stay NULL.
    #[tokio::test]
    async fn the_repair_pass_sets_session_tokens_from_their_turns() {
        let pg = sensei_store::pg_store::PgStore::test_store().await;
        let sid = format!("_test-repair-tokens-{}", uuid::Uuid::new_v4());
        sqlx_core::query::query("INSERT INTO activity.sessions (client_session_id) VALUES ($1)")
            .bind(&sid)
            .execute(pg.pool())
            .await
            .unwrap();
        sqlx_core::query::query(
            "INSERT INTO activity.transcript_turns
                 (source, session_id, family, turn_index, started_at, tokens_in, cache_read, cache_write, tokens_out)
             VALUES ('claude_code', $1, 'claude', 1, now(), 5, 100, 0, 2)",
        )
        .bind(&sid)
        .execute(pg.pool())
        .await
        .unwrap();

        repair_sessions(&pg).await;

        let (tokens_in,): (Option<i64>,) = sqlx_core::query_as::query_as(
            "SELECT tokens_in FROM activity.sessions WHERE client_session_id = $1",
        )
        .bind(&sid)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(tokens_in, Some(105));
        for sql in [
            "DELETE FROM activity.transcript_turns WHERE session_id = $1",
            "DELETE FROM activity.sessions WHERE client_session_id = $1",
        ] {
            sqlx_core::query::query(sql).bind(&sid).execute(pg.pool()).await.unwrap();
        }
    }

    /// A transcript whose content is gone, so `ingest_one` returns as soon as its
    /// gates are decided — which isolates what the gates do with a failed read.
    struct GoneTranscript;
    impl TranscriptAdapter for GoneTranscript {
        fn source(&self) -> &'static str {
            "claude_code"
        }
        fn family(&self) -> &'static str {
            "claude"
        }
        fn host(&self) -> Option<&'static str> {
            None
        }
        fn units(&self) -> Vec<UnitRef> {
            vec![]
        }
        fn stamp_for(&self, _key: &str) -> Option<i64> {
            Some(1)
        }
        fn session_id_for(&self, _key: &str) -> Option<String> {
            Some("gone-session".to_string())
        }
        fn load_content(&self, _key: &str) -> Option<String> {
            None
        }
        fn parse(&self, _content: &str) -> ParsedTranscript {
            ParsedTranscript::default()
        }
    }

    /// #280: the ingest's gates turned a failed read into a decision —
    /// `session_has_events(..).unwrap_or(true)` and
    /// `session_needs_meta_backfill(..).unwrap_or(false)` — so a database fault
    /// reported "skipped", a success, and the session's tokens were never written.
    /// A failed read must fail the task, which retries.
    #[tokio::test]
    async fn a_failed_read_fails_the_ingest_instead_of_skipping_it() {
        let pg = sensei_store::pg_store::PgStore::test_store().await;
        pg.close().await;
        let got = ingest_one(&pg, &GoneTranscript, "/gone.jsonl").await;
        assert!(got.is_err(), "a read that failed was reported as {:?}", got.map(|o| o.skipped));
    }

    /// The live-file guarantee: a present file's raw backup must never expire
    /// while the file is there. The first ingest captures the bytes; the second
    /// ingest skips as fresh — and that skip still advances the backup's
    /// sighting, without re-reading content (fresh ⇒ bytes unchanged).
    ///
    /// Mutation that must break this: drop the touch on the fresh-skip path.
    #[tokio::test]
    async fn a_fresh_skip_advances_the_raw_backup_sighting() {
        let pg = sensei_store::pg_store::PgStore::test_store().await;
        let dir = std::env::temp_dir().join(format!("sensei-rawtouch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let sid = format!("_test-rawtouch-{}", uuid::Uuid::new_v4());
        let file = dir.join(format!("{sid}.jsonl"));
        std::fs::write(&file, SAMPLE).unwrap();
        let key = file.to_string_lossy().to_string();
        sqlx_core::query::query("INSERT INTO activity.sessions (client_session_id) VALUES ($1)")
            .bind(&sid)
            .execute(pg.pool())
            .await
            .unwrap();
        // One hook-captured event: the session needs no synthesis, so the
        // second ingest reaches the fresh-skip path instead of the content one.
        sqlx_core::query::query(
            "INSERT INTO activity.assistant_events (session_id, event_type, ts) VALUES ($1, 'prompt', 0)",
        )
        .bind(&sid)
        .execute(pg.pool())
        .await
        .unwrap();
        let adapter = claude::ClaudeAdapter::new(dir.clone());
        let backed_up = || async {
            let (n,): (i64,) = sqlx_core::query_as::query_as(
                "SELECT count(*) FROM activity.transcript_raw WHERE source = 'claude_code' AND file_path = $1",
            )
            .bind(&key)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            n
        };

        let first = ingest_one(&pg, &adapter, &key).await.unwrap();
        assert!(!first.skipped && first.turns > 0, "first ingest captures turns");
        assert_eq!(backed_up().await, 1, "first ingest captures the raw bytes");
        sqlx_core::query::query(
            "UPDATE activity.transcript_raw SET last_seen_at = now() - interval '10 days'
              WHERE source = 'claude_code' AND file_path = $1",
        )
        .bind(&key)
        .execute(pg.pool())
        .await
        .unwrap();

        let second = ingest_one(&pg, &adapter, &key).await.unwrap();
        assert!(second.skipped, "unchanged file skips as fresh");
        let (seen,): (chrono::DateTime<chrono::Utc>,) = sqlx_core::query_as::query_as(
            "SELECT last_seen_at FROM activity.transcript_raw
                  WHERE source = 'claude_code' AND file_path = $1",
        )
        .bind(&key)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert!(
            seen > chrono::Utc::now() - chrono::Duration::days(9),
            "the fresh skip advanced the sighting ({seen})"
        );

        for sql in [
            "DELETE FROM activity.transcript_turns WHERE session_id = $1",
            "DELETE FROM activity.assistant_events WHERE session_id = $1",
            "DELETE FROM activity.sessions WHERE client_session_id = $1",
        ] {
            sqlx_core::query::query(sql).bind(&sid).execute(pg.pool()).await.ok();
        }
        sqlx_core::query::query(
            "DELETE FROM activity.transcript_raw WHERE source = 'claude_code' AND file_path = $1",
        )
        .bind(&key)
        .execute(pg.pool())
        .await
        .ok();
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `dispatch` walks only what was consented to. Mutation that must break
    /// this: return `adapters()` unfiltered.
    #[test]
    fn only_consented_sources_are_walked() {
        let none = std::collections::HashSet::new();
        assert!(consented_adapters(&none).is_empty(), "no consent, nothing read");
        let zed = std::collections::HashSet::from(["zed".to_string()]);
        let got: Vec<&str> = consented_adapters(&zed).iter().map(|a| a.source()).collect();
        assert_eq!(got, vec!["zed"]);
    }

    /// #123 A5: a test that needs a real-data sample must not pass by skipping.
    /// `let Ok(dir) = env::var("SENSEI_…_SAMPLE") else { return; }` reports `ok`
    /// while executing nothing, and no Makefile or workflow sets those
    /// variables, so A2 and A4 survived the very tests meant to catch them.
    /// Such a test is `#[ignore]` with its reason (visible as "ignored" in every
    /// run) and fails loudly when run without its sample.
    #[test]
    fn no_sample_test_passes_by_skipping() {
        fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    rust_files(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let mut files = Vec::new();
        rust_files(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
        // Spelled at runtime so this test's own text never matches itself.
        let skip = ["_SAMPLE\")", " else {"].concat();
        let mut found = Vec::new();
        for f in &files {
            let text = std::fs::read_to_string(f).unwrap();
            for (i, line) in text.lines().enumerate() {
                let code = line.trim_start();
                if !code.starts_with("//") && code.contains(&skip) && code.contains("SENSEI_") {
                    found.push(format!("{}:{}", f.display(), i + 1));
                }
            }
        }
        assert!(found.is_empty(), "sample tests that pass by skipping: {found:#?}");
    }

    /// The Claude adapter, counting how often a transcript is parsed.
    struct CountingClaude {
        inner: claude::ClaudeAdapter,
        parses: std::sync::atomic::AtomicUsize,
    }
    impl TranscriptAdapter for CountingClaude {
        fn source(&self) -> &'static str {
            self.inner.source()
        }
        fn family(&self) -> &'static str {
            self.inner.family()
        }
        fn host(&self) -> Option<&'static str> {
            self.inner.host()
        }
        fn units(&self) -> Vec<UnitRef> {
            self.inner.units()
        }
        fn stamp_for(&self, key: &str) -> Option<i64> {
            self.inner.stamp_for(key)
        }
        fn session_id_for(&self, key: &str) -> Option<String> {
            self.inner.session_id_for(key)
        }
        fn load_content(&self, key: &str) -> Option<String> {
            self.inner.load_content(key)
        }
        fn parse(&self, content: &str) -> ParsedTranscript {
            self.inner.parse(content)
        }
        fn parse_file(&self, key: &str) -> Option<ParsedTranscript> {
            self.parses.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.parse_file(key)
        }
    }

    /// #125 (user decision, 2026-10-25): ingestion is scoped to the folders under
    /// the watch roots. A transcript whose session has no row and none of whose
    /// cwds is a tracked folder is IGNORED: its turns are not kept (an orphan set
    /// already written is removed), the skip is recorded at the transcript's stamp
    /// so it is not re-parsed every pass, and nothing else changes.
    ///
    /// Hook events are not attribution: hooks record events for any cwd, and a
    /// session in an untracked repository has thousands of them and no row —
    /// which is how 53 of the 54 traceable orphan turn sets came to exist.
    #[tokio::test]
    async fn a_transcript_from_an_untracked_folder_is_ignored_and_not_reparsed() {
        let pg = sensei_store::pg_store::PgStore::test_store().await;
        let sid = format!("_test-untracked-{}", uuid::Uuid::new_v4());
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("proj")).unwrap();
        let file = root.path().join("proj").join(format!("{sid}.jsonl"));
        let cwd = format!("/nowhere/untracked-{}", uuid::Uuid::new_v4());
        let head = format!(
            r#"{{"type":"user","cwd":"{cwd}","timestamp":"2026-06-22T09:59:00.000Z","message":{{"role":"user","content":[{{"type":"tool_result","content":"ok"}}]}}}}"#
        );
        std::fs::write(&file, format!("{head}{SAMPLE}")).unwrap();
        let key = file.to_string_lossy().to_string();
        pg.insert_hook_event(&HookEventRow {
            session_id: &sid,
            assistant_family: "claude",
            event_type: "Stop",
            tool_name: None,
            cwd: Some(&cwd),
            ts: 1,
            success: None,
            payload: &serde_json::json!({}),
        })
        .await
        .unwrap();
        // An orphan set written before this rule.
        sqlx_core::query::query(
            "INSERT INTO activity.transcript_turns (source, session_id, family, turn_index, started_at)
             VALUES ('claude_code', $1, 'claude', 1, now())",
        )
        .bind(&sid)
        .execute(pg.pool())
        .await
        .unwrap();

        let ad = CountingClaude {
            inner: claude::ClaudeAdapter::new(root.path().to_path_buf()),
            parses: Default::default(),
        };
        let first = ingest_one(&pg, &ad, &key).await.unwrap();
        assert!(first.skipped, "an untracked transcript is ignored");
        let turns: (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM activity.transcript_turns WHERE session_id = $1",
        )
        .bind(&sid)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(turns.0, 0, "its turns are not kept, the old orphan set included");
        let mark: (bool,) = sqlx_core::query_as::query_as(
            "SELECT untracked FROM activity.capture_watermarks WHERE source = 'claude_code' AND file_path = $1",
        )
        .bind(&key)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert!(mark.0, "the skip is recorded as untracked");

        ingest_one(&pg, &ad, &key).await.unwrap();
        assert_eq!(
            ad.parses.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "an unchanged untracked transcript is not parsed again"
        );

        // Widen the roots: a repository at the transcript's cwd is registered.
        // That alone re-opens the skip — no ingest code is told — and the next
        // pass reads the transcript again and keeps its turns.
        let rid = pg.add_watch_root("/nowhere", "nowhere", &serde_json::json!([])).await.unwrap();
        pg.upsert_repo_kind(&rid, "git", "untracked", &cwd).await.unwrap();
        let attributed = ingest_one(&pg, &ad, &key).await.unwrap();
        assert_eq!(attributed.turns, 2, "a transcript its new repository owns is ingested");
        assert_eq!(ad.parses.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// #125, found on the released daemon: an orphan whose transcript had
    /// ALREADY been ingested before the scope rule — fresh watermark, hook
    /// events, no session row — was skipped as "fresh" before the scope gate
    /// ran, so it stayed orphaned until its file changed (4 left on live data,
    /// none of them changing). Fresh is not a reason to keep a turn set that has
    /// no session: such a transcript is read once more and ignored.
    #[tokio::test]
    async fn an_already_ingested_orphan_is_ignored_though_its_file_is_unchanged() {
        let pg = sensei_store::pg_store::PgStore::test_store().await;
        let sid = format!("_test-fresh-orphan-{}", uuid::Uuid::new_v4());
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("proj")).unwrap();
        let file = root.path().join("proj").join(format!("{sid}.jsonl"));
        let cwd = format!("/nowhere/fresh-orphan-{}", uuid::Uuid::new_v4());
        let head = format!(
            r#"{{"type":"user","cwd":"{cwd}","timestamp":"2026-06-22T09:59:00.000Z","message":{{"role":"user","content":[{{"type":"tool_result","content":"ok"}}]}}}}"#
        );
        std::fs::write(&file, format!("{head}{SAMPLE}")).unwrap();
        let key = file.to_string_lossy().to_string();
        let ad = claude::ClaudeAdapter::new(root.path().to_path_buf());
        pg.insert_hook_event(&HookEventRow {
            session_id: &sid,
            assistant_family: "claude",
            event_type: "Stop",
            tool_name: None,
            cwd: Some(&cwd),
            ts: 1,
            success: None,
            payload: &serde_json::json!({}),
        })
        .await
        .unwrap();
        // Ingested before the rule: its turns and a watermark at the file's stamp.
        sqlx_core::query::query(
            "INSERT INTO activity.transcript_turns (source, session_id, family, turn_index, started_at)
             VALUES ('claude_code', $1, 'claude', 1, now())",
        )
        .bind(&sid)
        .execute(pg.pool())
        .await
        .unwrap();
        let stamp = ad.stamp_for(&key).unwrap();
        pg.set_capture_watermark(&sensei_store::pg_store::CaptureWatermarkRow {
            source: "claude_code",
            file_path: &key,
            session_id: Some(&sid),
            mtime_ns: stamp,
            turns: 1,
        })
        .await
        .unwrap();
        // Its metadata pass is done too, so nothing else asks for a re-read.
        sqlx_core::query::query(
            "UPDATE activity.sessions SET meta_synced_at = now() WHERE client_session_id = $1",
        )
        .bind(&sid)
        .execute(pg.pool())
        .await
        .unwrap();

        let got = ingest_one(&pg, &ad, &key).await.unwrap();
        assert!(got.skipped);
        let turns: (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM activity.transcript_turns WHERE session_id = $1",
        )
        .bind(&sid)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(turns.0, 0, "the orphan set is dropped although the file did not change");
        let w = pg.get_capture_watermark("claude_code", &key).await.unwrap().unwrap();
        assert!(w.untracked, "and the skip is recorded, so the next pass does not read it");
    }

    #[tokio::test]
    async fn backfill_ingests_then_skips_unchanged() {
        let pg = sensei_store::pg_store::PgStore::connect_test().await.unwrap();
        let sid = format!("_test-tx-{}", uuid::Uuid::new_v4());
        // temp transcript: <root>/proj/<sid>.jsonl (mirrors ~/.claude layout)
        let root = std::env::temp_dir().join(format!("sensei-tx-{}", uuid::Uuid::new_v4()));
        let proj = root.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join(format!("{sid}.jsonl")), SAMPLE).unwrap();

        // pre-existing event and session row ⇒ session already captured (as a
        // hook-attributed session is), so this test isolates the PROSE
        // cursor-skip path (synthesis is a dedup no-op).
        sqlx_core::query::query("INSERT INTO activity.sessions (client_session_id) VALUES ($1)")
            .bind(&sid)
            .execute(pg.pool())
            .await
            .unwrap();
        pg.insert_hook_event(&HookEventRow {
            session_id: &sid,
            assistant_family: "claude",
            event_type: "Stop",
            tool_name: None,
            cwd: None,
            ts: 1,
            success: None,
            payload: &serde_json::json!({}),
        })
        .await
        .unwrap();

        let ads: Vec<Box<dyn TranscriptAdapter>> =
            vec![Box::new(claude::ClaudeAdapter::new(root.clone()))];

        // first run ingests the two turns
        let r1 = backfill_all(&pg, &ads).await;
        assert_eq!(r1.files_ingested, 1);
        assert_eq!(r1.turns_upserted, 2);

        let row: (i64, String, String) = sqlx_core::query_as::query_as(
            "SELECT count(*), max(source), max(assistant_text) FILTER (WHERE turn_index=2)
             FROM activity.transcript_turns WHERE session_id=$1",
        )
        .bind(&sid)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(row.0, 2, "two turns stored");
        assert_eq!(row.1, "claude_code", "tagged with capture source");
        assert_eq!(row.2, "Wired.", "assistant prose captured per turn");

        // re-run: unchanged file ⇒ skipped via the cursor, no new work
        let r2 = backfill_all(&pg, &ads).await;
        assert_eq!(r2.files_skipped, 1);
        assert_eq!(r2.files_ingested, 0);

        // cleanup
        let pool = pg.pool();
        sqlx_core::query::query("DELETE FROM activity.assistant_events WHERE session_id=$1")
            .bind(&sid)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM activity.transcript_turns WHERE session_id=$1")
            .bind(&sid)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM activity.capture_watermarks WHERE session_id=$1")
            .bind(&sid)
            .execute(pool)
            .await
            .ok();
        std::fs::remove_dir_all(&root).ok();
    }

    #[tokio::test]
    async fn synthesize_imports_historical_session() {
        let pg = sensei_store::pg_store::PgStore::connect_test().await.unwrap();
        let pid = pg
            .create_workspace(&format!("_test:imp-{}", uuid::Uuid::new_v4()), None, None)
            .await
            .unwrap();
        let root = pg
            .add_watch_root(
                &format!("/_test/imp-root-{}", uuid::Uuid::new_v4()),
                "t",
                &serde_json::json!([]),
            )
            .await
            .unwrap();
        let repo_path = format!("/_test/imp-repo-{}", uuid::Uuid::new_v4());
        let fid = sensei_store::pg_store::test_support::seed_repo_folder(
            &pg, &root, "imp-repo", &repo_path,
        )
        .await
        .unwrap();
        // link folder → workspace (scan/reconcile does this in production; the
        // importer resolves workspace_id from the folder via cwd).
        pg.set_folder_workspace(&fid, &pid, "root", None).await.unwrap();
        let sid = format!("_test-imp-{}", uuid::Uuid::new_v4());

        // a historical transcript whose cwd == the tracked folder's abs_path
        let content = format!(
            "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"timestamp\":\"2026-06-20T10:00:00.000Z\",\"message\":{{\"role\":\"user\",\"content\":\"add the parser\"}}}}\n\
             {{\"type\":\"assistant\",\"cwd\":\"{cwd}\",\"timestamp\":\"2026-06-20T10:00:05.000Z\",\"message\":{{\"role\":\"assistant\",\"model\":\"claude-opus-4-8\",\"usage\":{{\"input_tokens\":100,\"cache_read_input_tokens\":50,\"output_tokens\":20}},\"content\":[{{\"type\":\"tool_use\",\"name\":\"Edit\",\"input\":{{\"file_path\":\"{cwd}/src/x.rs\"}}}}]}}}}\n\
             {{\"type\":\"assistant\",\"cwd\":\"{cwd}\",\"timestamp\":\"2026-06-20T10:00:06.000Z\",\"message\":{{\"role\":\"assistant\",\"model\":\"claude-opus-4-8\",\"usage\":{{\"input_tokens\":5,\"output_tokens\":8}},\"content\":[{{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{{\"command\":\"cargo test\",\"description\":\"run tests\"}}}}]}}}}\n",
            cwd = repo_path
        );
        let root_dir = std::env::temp_dir().join(format!("sensei-imp-{}", uuid::Uuid::new_v4()));
        let proj = root_dir.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join(format!("{sid}.jsonl")), &content).unwrap();

        let ads: Vec<Box<dyn TranscriptAdapter>> =
            vec![Box::new(claude::ClaudeAdapter::new(root_dir.clone()))];
        backfill_all(&pg, &ads).await;

        // session synthesized, attributed to the workspace, flagged backfilled,
        // with a historical started_at (not "today").
        // Named alias + a destructuring bind: the row is eight columns, and read
        // positionally (`s.5`, `s.6`) you have to count to know which is which.
        type SessionRow = (
            Option<uuid::Uuid>, // workspace_id
            bool,               // backfilled
            bool,               // started_at is historical
            Option<String>,     // provider
            Option<String>,     // model
            Option<i64>,        // tokens_in
            Option<i64>,        // tokens_out
            bool,               // meta_synced_at IS NOT NULL
        );
        let (workspace_id, backfilled, historical, provider, model, tokens_in, tokens_out, meta_synced):
            SessionRow = sqlx_core::query_as::query_as(
            "SELECT workspace_id, backfilled, (started_at < now() - interval '1 day'), provider, model, tokens_in, tokens_out, meta_synced_at IS NOT NULL FROM activity.sessions WHERE client_session_id=$1"
        ).bind(&sid).fetch_one(pg.pool()).await.unwrap();
        assert_eq!(workspace_id, Some(pid), "attributed to the workspace resolved from cwd");
        assert!(backfilled, "flagged backfilled");
        assert!(historical, "started_at set from the transcript timestamp, not now()");
        assert_eq!(provider.as_deref(), Some("anthropic"), "provider captured at synthesis");
        assert_eq!(model.as_deref(), Some("claude-opus-4-8"), "model captured from the transcript");
        // token usage summed across assistant records: in=(100+50)+5=155, out=20+8=28
        assert_eq!(tokens_in, Some(155), "tokens_in = input + cache tokens across the session");
        assert_eq!(tokens_out, Some(28), "tokens_out = output tokens across the session");
        assert!(meta_synced, "meta_synced_at stamped so the metadata backfill runs at most once");

        // events synthesized: prompt + tool-edit + terminal Stop.
        let kinds: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT event_type FROM activity.assistant_events WHERE session_id=$1 ORDER BY ts",
        )
        .bind(&sid)
        .fetch_all(pg.pool())
        .await
        .unwrap();
        let kinds: Vec<&str> = kinds.iter().map(|k| k.0.as_str()).collect();
        assert!(
            kinds.contains(&"UserPromptSubmit")
                && kinds.contains(&"PostToolUse")
                && kinds.contains(&"Stop"),
            "got {kinds:?}"
        );
        let n_before = kinds.len();

        // The Bash tool_use's FULL input survives into the synthesized event's payload
        // (not just file_path), so the enrich worker can derive call_info from a
        // backfilled event exactly as from a live one.
        let bash_cmd: (Option<String>,) = sqlx_core::query_as::query_as(
            "SELECT payload->'tool_input'->>'command' FROM activity.assistant_events \
              WHERE session_id=$1 AND tool_name='Bash'",
        )
        .bind(&sid)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(
            bash_cmd.0.as_deref(),
            Some("cargo test"),
            "the full tool_input (bash command) is carried into the backfilled event"
        );

        // re-run: file unchanged ⇒ cursor-skip, no duplicate events.
        backfill_all(&pg, &ads).await;
        let n: (i64,) = sqlx_core::query_as::query_as(
            "SELECT count(*) FROM activity.assistant_events WHERE session_id=$1",
        )
        .bind(&sid)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(n.0, n_before as i64, "re-run does not duplicate events");

        // cleanup
        let pool = pg.pool();
        sqlx_core::query::query("DELETE FROM activity.assistant_events WHERE session_id=$1")
            .bind(&sid)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM activity.transcript_turns WHERE session_id=$1")
            .bind(&sid)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM activity.capture_watermarks WHERE session_id=$1")
            .bind(&sid)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM activity.sessions WHERE client_session_id=$1")
            .bind(&sid)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM sensei.folders WHERE id=$1")
            .bind(fid)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM sensei.folders_to_watch WHERE id=$1")
            .bind(root)
            .execute(pool)
            .await
            .ok();
        sqlx_core::query::query("DELETE FROM sensei.workspaces WHERE id=$1")
            .bind(pid)
            .execute(pool)
            .await
            .ok();
        std::fs::remove_dir_all(&root_dir).ok();
    }

    #[test]
    fn adapter_for_source_dispatches_all_new_sources() {
        assert!(adapter_for_source("cursor").is_some(), "cursor");
        assert!(adapter_for_source("vscode").is_some(), "vscode");
        assert!(adapter_for_source("copilot_cli").is_some(), "copilot_cli");
        assert!(adapter_for_source("claude_code").is_some(), "claude_code");
        assert!(adapter_for_source("zed").is_some(), "zed");
        assert!(adapter_for_source("opencode").is_some(), "opencode");
        assert!(adapter_for_source("unknown_source").is_none(), "unknown returns None");
    }

    #[test]
    fn backfill_all_includes_new_adapters() {
        let ads = adapters();
        let sources: Vec<&str> = ads.iter().map(|a| a.source()).collect();
        assert!(sources.contains(&"cursor"), "cursor in adapters(): {sources:?}");
        assert!(sources.contains(&"vscode"), "vscode in adapters(): {sources:?}");
        assert!(sources.contains(&"copilot_cli"), "copilot_cli in adapters(): {sources:?}");
        assert!(sources.contains(&"muse"), "muse in adapters(): {sources:?}");
        assert_eq!(ads.len(), 7, "all 7 adapters registered");
    }

    /// Every adapter's `family()` must be a value `sensei.assistant_family` can
    /// store.
    ///
    /// It could not, for two of them. `copilot_cli` returns `"copilot"` and
    /// `vscode` returns `"vscode"`, and the enum held neither — so
    /// `insert_assistant_event`, which casts to it, would fail outright for
    /// either adapter. It stayed hidden because the two halves disagree:
    /// `transcript_turns.family` is plain `text` and would have accepted them,
    /// and neither adapter had ever ingested a row, so nothing exercised the
    /// path that casts.
    ///
    /// Read from the DDL rather than from a list repeated here. A hardcoded copy
    /// is a second thing to keep in step, and it would pass while the database
    /// rejected the value — which is the exact failure being guarded against.
    #[test]
    fn every_adapter_family_is_a_value_the_enum_can_store() {
        let ddl = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../database/ddl/enum/sensei/assistant_family.ddl");
        let text =
            std::fs::read_to_string(&ddl).unwrap_or_else(|e| panic!("read {}: {e}", ddl.display()));
        // Strip `--` comments BEFORE looking for quoted values. Without it an
        // apostrophe in ordinary prose — "a value's ordinal" — reads as the start
        // of a literal and shifts every value after it by one, so the parse
        // returns nonsense while still looking like a list. Found by writing
        // exactly that sentence into the DDL.
        let sql: String =
            text.lines().map(|l| l.split("--").next().unwrap_or("")).collect::<Vec<_>>().join("\n");
        let allowed: Vec<String> = sql.split('\'').skip(1).step_by(2).map(str::to_string).collect();
        assert!(
            allowed.len() >= 8,
            "parsed only {} values from assistant_family.ddl — the parse is wrong, \
             not the enum: {allowed:?}",
            allowed.len()
        );
        for a in adapters() {
            assert!(
                allowed.iter().any(|v| v == a.family()),
                "adapter {:?} returns family {:?}, which sensei.assistant_family \
                 cannot store — assistant_events.family casts to that enum, so \
                 ingesting this source would fail. Allowed: {allowed:?}",
                a.source(),
                a.family()
            );
        }
    }

    /// The daemon reads VS Code through the installed scan. An explicit root is
    /// for a shared folder only; production code never builds one.
    #[test]
    fn production_reads_vscode_through_the_installed_scan() {
        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/transcript/mod.rs"),
        )
        .unwrap();
        let production = &src[..src.find("\nmod tests").unwrap_or(src.len())];
        assert!(
            !production.contains(&["VscodeAdapter", "::new("].concat()),
            "production builds an explicit root"
        );
        assert!(production.contains(&["VscodeAdapter", "::installed()"].concat()));
    }

    // ── the anonymised fixture corpus (Tier 2) ───────────────────────────────
    //
    // The tests above build their input from inline literals, which is safe but
    // is a HAND-WRITTEN GUESS at a format that changes without notice: a tool
    // ships a schema tweak and every one of them stays green while ingestion
    // breaks. These two cover what a literal cannot — a real capture's shape.
    //
    // The fixtures are machine-generated by `scripts/anonymize-transcript.py`
    // and must never be hand-written, because a hand-copied session is exactly
    // what put a contributor's username and their employer's workspace path into
    // a public repo. `check-no-leaks.sh` carves this directory out of its
    // transcript-path rule, so THESE TESTS ARE THAT CARVE-OUT'S OTHER HALF.

    fn fixture_root() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../transcript/tests/fixtures/transcripts")
    }

    fn fixtures() -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        let Ok(families) = std::fs::read_dir(fixture_root()) else {
            return out;
        };
        for fam in families.flatten() {
            let Ok(cases) = std::fs::read_dir(fam.path()) else { continue };
            for c in cases.flatten() {
                if c.path().extension().is_some_and(|e| e == "jsonl") {
                    out.push(c.path());
                }
            }
        }
        out.sort();
        out
    }

    /// Every fixture states where it came from, and still matches that statement.
    ///
    /// The `fixture_sha256` check is the load-bearing one: it makes a hand-edit
    /// fail. Without it the meta is a comment, and a comment cannot stop someone
    /// pasting a real session over a generated file — which is the single move
    /// this whole arrangement exists to prevent. The tool version is required
    /// for a duller reason: a fixture that does not say which version of which
    /// tool produced it cannot be told apart from a stale one.
    #[test]
    fn transcript_fixtures_carry_provenance() {
        use sha2::{Digest, Sha256};
        let all = fixtures();
        for f in &all {
            let meta_path = f.with_extension("meta.json");
            assert!(
                meta_path.is_file(),
                "{} has no sibling .meta.json — regenerate it with \
                 scripts/anonymize-transcript.py rather than adding one by hand",
                f.display()
            );
            let meta: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap())
                    .unwrap_or_else(|e| panic!("{} is not valid JSON: {e}", meta_path.display()));
            for key in ["family", "case", "tool_version", "anonymiser_version", "fixture_sha256"] {
                assert!(
                    meta.get(key).and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty()),
                    "{} is missing '{key}'",
                    meta_path.display()
                );
            }
            let family_dir = f.parent().unwrap().file_name().unwrap().to_string_lossy();
            assert_eq!(
                meta["family"].as_str().unwrap(),
                family_dir,
                "{} claims a family its directory contradicts",
                meta_path.display()
            );
            let body = std::fs::read_to_string(f).unwrap();
            let got = format!("{:x}", Sha256::digest(body.as_bytes()));
            assert_eq!(
                meta["fixture_sha256"].as_str().unwrap(),
                got,
                "{} was edited after it was generated — regenerate it instead",
                f.display()
            );
        }
    }

    /// The Claude adapter reads a real capture's shape, and the capture carries
    /// no real identity.
    ///
    /// Both halves matter and they pull in opposite directions: an anonymiser
    /// that removed enough would also destroy the structure, and one that kept
    /// the structure might keep a home directory with it. Asserting them
    /// together is what makes the fixture trustworthy AND useful.
    #[test]
    fn the_anonymised_claude_fixture_parses_and_carries_no_identity() {
        let path = fixture_root().join("claude/session-with-tools.jsonl");
        if !path.is_file() {
            println!("no claude fixture present — nothing to check");
            return;
        }
        let content = std::fs::read_to_string(&path).unwrap();
        let parsed = sensei_transcript::claude::ClaudeAdapter::new(fixture_root()).parse(&content);

        assert!(!parsed.turns.is_empty(), "the fixture parsed to zero turns");
        assert!(!parsed.cwds.is_empty(), "the fixture parsed to zero cwds");

        for cwd in &parsed.cwds {
            assert!(
                cwd.starts_with("/Users/dev/") || cwd.starts_with("/home/user/"),
                "cwd {cwd:?} is not a synthetic path — the anonymiser missed it"
            );
        }
        // The JSON-KEY case. Claude Code keys `trackedFileBackups` BY FILE PATH,
        // and the first version of the anonymiser preserved every key verbatim —
        // which wrote a real home directory, and a client name inside it, into
        // the first fixture it produced. Nothing above would have caught that,
        // because those keys never reach `cwds`.
        // Checked per OCCURRENCE, not per line. A line-level "contains a
        // synthetic path" test passes a line that holds a synthetic path AND a
        // real one, which is the exact shape of the bug: `trackedFileBackups`
        // sits on a line already full of legitimate paths.
        for (i, line) in content.lines().enumerate() {
            for (at, _) in line.match_indices("/Users/") {
                let user: String = line[at + "/Users/".len()..]
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '.' || *c == '_' || *c == '-')
                    .collect();
                assert_eq!(
                    user, "dev",
                    "line {i} carries the home directory of '{user}' — the \
                     anonymiser let a real identity through"
                );
            }
        }
    }

    // ── The session's host: the editor it ran in (#455) ──────────────────

    #[test]
    fn every_adapter_declares_its_host() {
        let p = std::path::PathBuf::from("/nowhere");
        assert_eq!(cursor::CursorAdapter::new(p.clone()).host(), Some("cursor"));
        assert_eq!(zed::ZedAdapter::new(p.clone()).host(), Some("zed"));
        assert_eq!(vscode::VscodeAdapter::new(p.clone()).host(), Some("vscode"));
        assert_eq!(claude::ClaudeAdapter::new(p.clone()).host(), None);
        assert_eq!(copilot_cli::CopilotCliAdapter::new(p.clone()).host(), None);
        assert_eq!(opencode::OpenCodeAdapter::new(p).host(), None);
    }

    /// Cursor, with the model a transcript carries when its source reports one
    /// (Cursor's JSONL does not; the host write must not depend on that).
    struct ModelCursor(cursor::CursorAdapter);
    impl TranscriptAdapter for ModelCursor {
        fn source(&self) -> &'static str {
            self.0.source()
        }
        fn family(&self) -> &'static str {
            self.0.family()
        }
        fn host(&self) -> Option<&'static str> {
            self.0.host()
        }
        fn units(&self) -> Vec<UnitRef> {
            self.0.units()
        }
        fn stamp_for(&self, key: &str) -> Option<i64> {
            self.0.stamp_for(key)
        }
        fn session_id_for(&self, key: &str) -> Option<String> {
            self.0.session_id_for(key)
        }
        fn load_content(&self, key: &str) -> Option<String> {
            self.0.load_content(key)
        }
        fn parse(&self, content: &str) -> ParsedTranscript {
            let mut p = self.0.parse(content);
            p.model = Some(("anthropic".into(), "claude-sonnet-4-5".into()));
            p
        }
    }

    /// A Cursor transcript under a tracked repository, written to a temp root.
    async fn cursor_transcript(
        pg: &sensei_store::pg_store::PgStore,
    ) -> (tempfile::TempDir, String, String) {
        let stem = format!("_test-host-{}", uuid::Uuid::new_v4());
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("proj-hash").join("agent-transcripts");
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = format!("/nowhere/host-{}", uuid::Uuid::new_v4());
        let rid = pg.add_watch_root("/nowhere", "nowhere", &serde_json::json!([])).await.unwrap();
        pg.upsert_repo_kind(&rid, "git", "host", &cwd).await.unwrap();
        let body = format!(
            r#"{{"type":"user","cwd":"{cwd}","timestamp":"2026-06-22T10:00:00.000Z","message":{{"role":"user","content":"add a login page"}}}}
{{"type":"assistant","cwd":"{cwd}","timestamp":"2026-06-22T10:00:02.000Z","message":{{"role":"assistant","content":[{{"type":"text","text":"On it."}}]}}}}
"#
        );
        let file = dir.join(format!("{stem}.jsonl"));
        std::fs::write(&file, body).unwrap();
        (root, file.to_string_lossy().to_string(), format!("cursor-{stem}"))
    }

    async fn host_and_model(
        pg: &sensei_store::pg_store::PgStore,
        sid: &str,
    ) -> (Option<String>, Option<String>) {
        sqlx_core::query_as::query_as(
            "SELECT host, model FROM activity.sessions WHERE client_session_id = $1",
        )
        .bind(sid)
        .fetch_one(pg.pool())
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_new_cursor_session_gets_its_host_and_model() {
        let pg = sensei_store::pg_store::PgStore::test_store().await;
        let (root, key, sid) = cursor_transcript(&pg).await;
        let ad = ModelCursor(cursor::CursorAdapter::new(root.path().to_path_buf()));
        ingest_one(&pg, &ad, &key).await.unwrap();
        assert_eq!(
            host_and_model(&pg, &sid).await,
            (Some("cursor".into()), Some("claude-sonnet-4-5".into()))
        );
    }

    #[tokio::test]
    async fn an_existing_cursor_session_awaiting_its_metadata_gets_its_host() {
        let pg = sensei_store::pg_store::PgStore::test_store().await;
        let (root, key, sid) = cursor_transcript(&pg).await;
        let ad = ModelCursor(cursor::CursorAdapter::new(root.path().to_path_buf()));
        ingest_one(&pg, &ad, &key).await.unwrap();
        // Captured before hosts existed: no host, metadata not yet synced.
        sqlx_core::query::query(
            "UPDATE activity.sessions SET host = NULL, model = NULL, meta_synced_at = NULL
              WHERE client_session_id = $1",
        )
        .bind(&sid)
        .execute(pg.pool())
        .await
        .unwrap();
        ingest_one(&pg, &ad, &key).await.unwrap();
        assert_eq!(
            host_and_model(&pg, &sid).await,
            (Some("cursor".into()), Some("claude-sonnet-4-5".into()))
        );
    }

    #[tokio::test]
    async fn a_claude_code_session_has_no_host() {
        let pg = sensei_store::pg_store::PgStore::test_store().await;
        let sid = format!("_test-nohost-{}", uuid::Uuid::new_v4());
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("proj")).unwrap();
        let cwd = format!("/nowhere/nohost-{}", uuid::Uuid::new_v4());
        let rid = pg.add_watch_root("/nowhere", "nowhere", &serde_json::json!([])).await.unwrap();
        pg.upsert_repo_kind(&rid, "git", "nohost", &cwd).await.unwrap();
        let head = format!(
            r#"{{"type":"user","cwd":"{cwd}","timestamp":"2026-06-22T09:59:00.000Z","message":{{"role":"user","content":[{{"type":"tool_result","content":"ok"}}]}}}}"#
        );
        let file = root.path().join("proj").join(format!("{sid}.jsonl"));
        std::fs::write(&file, format!("{head}{SAMPLE}")).unwrap();
        let ad = claude::ClaudeAdapter::new(root.path().to_path_buf());
        ingest_one(&pg, &ad, &file.to_string_lossy()).await.unwrap();
        let (host, _) = host_and_model(&pg, &sid).await;
        assert_eq!(host, None, "a terminal session is never given a host");
    }
    /// C-14: a new assistant family joins through the adapter seam —
    /// implementing `TranscriptAdapter` is the WHOLE job; ingest,
    /// persistence and dispatch need no changes (they consume
    /// `ParsedTranscript`, never raw content).
    #[test]
    fn a_new_family_joins_through_the_adapter_seam() {
        struct FakeFamilyAdapter;
        impl sensei_transcript::TranscriptAdapter for FakeFamilyAdapter {
            fn source(&self) -> &'static str {
                "fake_family"
            }
            fn family(&self) -> &'static str {
                "fake"
            }
            fn host(&self) -> Option<&'static str> {
                None // terminal harness — decided explicitly, never guessed
            }
            fn units(&self) -> Vec<sensei_transcript::UnitRef> {
                vec![sensei_transcript::UnitRef { key: "fake-1".into(), stamp: 1 }]
            }
            fn stamp_for(&self, _key: &str) -> Option<i64> {
                Some(1)
            }
            fn session_id_for(&self, key: &str) -> Option<String> {
                Some(key.to_string())
            }
            fn load_content(&self, _key: &str) -> Option<String> {
                Some("fake-content".to_string())
            }
            fn parse(&self, _content: &str) -> sensei_transcript::ParsedTranscript {
                sensei_transcript::ParsedTranscript {
                    turns: vec![],
                    cwds: vec![],
                    events: vec![],
                    model: Some(("fake".into(), "fake-1".into())),
                    tokens: Some(sensei_transcript::SessionTokens {
                        input: 3,
                        output: 4,
                        cache_read: None,
                        cache_write: None,
                        reasoning: None,
                        cost: None,
                    }),
                    messages: vec![],
                }
            }
        }
        let adapter: Box<dyn sensei_transcript::TranscriptAdapter> = Box::new(FakeFamilyAdapter);
        assert_eq!(adapter.source(), "fake_family");
        assert_eq!(adapter.family(), "fake");
        assert_eq!(adapter.host(), None);
        let parsed = adapter.parse("fake-content");
        assert_eq!(
            parsed.model.as_ref().map(|(a, b)| (a.as_str(), b.as_str())),
            Some(("fake", "fake-1"))
        );
        assert_eq!(parsed.tokens.expect("tokens").input, 3);
    }
}
