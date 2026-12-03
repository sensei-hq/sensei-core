//! `churn` metric group computer.
//!
//! Follows the `session_outcomes` template (resolve `key → metric_id` via the
//! active registry, write daily rows to `sensei.workspace_metrics`) but at the
//! REPOSITORY grain (spec 2026-08-18): metrics key on the GLOBAL `repository_id`,
//! not the workspace. Its two git-sourced churn metrics are sourced from **git**, not
//! the file-indexing feed:
//!
//! - `churn_rate` (count, per-repository daily): the number of DISTINCT source
//!   files touched by that day's commits — the real files-changed-over-time signal
//!   (GitClear's churn *definition*, measured first-party from `git log`). One row
//!   per (repository × scope × commit-day).
//! - `churn_concentration` (pct, per-repository daily): the share of the day's
//!   line-churn absorbed by the busiest 20% of files (Pareto) — `numerator` =
//!   line-churn of the top-20% files, `denominator` = total line-churn. A day with
//!   commits but zero line-churn (only binary/mode changes) has no denominator ⇒ NO
//!   concentration row (never a fabricated 0/0), though `churn_rate` still counts
//!   the touched files.
//! - `rework_density` (ratio, WORKSPACE-level, attributed to the workspace's PRIMARY
//!   repository): a forward-only snapshot of `inference.detected_patterns`
//!   (`name LIKE 'rework: %'`) over `sensei.nodes` workspace files. It has no natural
//!   per-repository git grain, so it is written ONCE per workspace against
//!   [`PgStore::primary_repository_for_workspace`] (`scope = 'user'`, `folder_id =
//!   NULL`). The former per-module (`folder_id`-set) rows are RETIRED — under the
//!   repo-grain identity (`workspace_metrics_identity`, which does NOT include
//!   `folder_id`) they would collide. It keeps its DB source and its
//!   historical-`as_of`-skip behavior.
//!
//! ## Dual derivation (I-B) — the whole-tree twin + the local-user value
//! For each repository the churn metrics are derived TWICE:
//! - `scope = 'repo'`: the whole-tree `git log` (ALL authors), `identity = NULL` —
//!   the repository-wide churn twin.
//! - `scope = 'user'`: `git log --author=<email>` per local git identity,
//!   `identity = <email>` — the local user's OWN churn. This is the value the
//!   default workspace read pools (the workspace view filters `scope = 'user'`).
//!
//! Local identities are the checkout's effective git author email (git's own
//! local→global precedence via [`crate::git_identity::read_git_user`]); sensei
//! models a single local user, so this is normally one email. A checkout with no
//! resolvable git identity yields NO `scope = 'user'` rows (honest-empty, never a
//! fabricated author).
//!
//! ## Git sourcing (why + how)
//! The two churn metrics were previously counted from `activity.task_executions`
//! (the file-INDEXING feed), so a re-index spiked `churn_rate` and only recent
//! history existed. Real churn is files-changed-over-time from GIT, so they now
//! read `git log` for EACH of the workspace's repository checkout roots — resolved
//! via [`PgStore::repository_roots_for_workspace`] (one `(repository_id, abs_path)`
//! per distinct repository, shallowest checkout wins). A workspace with no
//! repository-linked checkout, a root that is not a git repo, git being absent, or
//! a repo with no commits on the selected day all produce NO row: an honest "no git
//! churn data", never a fabricated value. This mirrors the git discipline already
//! used by `indexer/cross_repo` and `tasks/handlers/scan` (shell out to git,
//! tolerate its absence).
//!
//! Commits bucket on the COMMITTER date (`%cd --date=short`); both the planner's
//! per-day discovery ([`git_commit_days`]) and this computer read that same field,
//! so a planned commit-day maps to the day the compute buckets it under. Merges
//! are excluded (`--no-merges`).
//!
//! ## `as_of` (per-day, mirrors `session_outcomes`/`autonomy`)
//! `churn` is a PER-DAY planned group: the planner enqueues one
//! `ComputeGroupMetrics{as_of=Some(D)}` per git-commit-day plus the trailing window, so
//! churn backfills over real git history.
//! - `Some(D)` — compute ONLY day `D` from that day's commits, `computed_on = D`.
//! - `None` — the rolling window: every commit-day in the trailing
//!   [`metrics.window_days`] window through today.
//!
//! ## Capture-scope split (governance, #3)
//! Churn is GIT-derived, so it must NOT authorize the activity pruner's
//! capture-before-reclaim: a git-churn row for a day must never green-light
//! reclaiming that day's sessions before their session-anchored metrics (ftr /
//! throughput) are captured. The planner backfills churn per-day, but churn's
//! registry `capture_source` is `git` (not `session`), so the pruner's guard —
//! which authorizes reclaim only on `capture_source = 'session'` — excludes it.
//!
//! Never-fabricate: every DB call propagates `Err`; a git failure/miss produces NO
//! row (honest-empty). A ratio/pct with denominator 0 writes NO row. A repository
//! that cannot be resolved is SKIPPED, never a made-up repository (I-E).

use sensei_store::pg_store::MetricRow;

use std::collections::HashMap;

use chrono::NaiveDate;

use crate::tasks::executor::TaskContext;
use sensei_store::pg_store::PgStore;

use super::MetricGroup;

/// `sensei.metric_grain` text value (churn writes daily rows only — I-A).
const GRAIN_DAILY: &str = "daily";
/// `sensei.metric_source` text value — churn is measured, not estimated.
const SOURCE_MEASURED: &str = "measured";
/// `sensei.metric_scope` text values (I-B): the local-user value + the whole-tree twin.
const SCOPE_USER: &str = "user";
const SCOPE_REPO: &str = "repo";

/// The registry `key`s this computer produces.
const KEY_CHURN_RATE: &str = "churn_rate";
const KEY_CHURN_CONCENTRATION: &str = "churn_concentration";
const KEY_REWORK_DENSITY: &str = "rework_density";

/// Pareto cut for `churn_concentration`: the busiest 20% of files. `ceil`-rounded
/// so any day with ≥1 file has ≥1 file in the top set.
const CONCENTRATION_TOP_FRACTION: f64 = 0.20;

/// The date format `git log --date=short` emits (`%cd`) and both this computer and
/// the planner parse — the single place the committer-day format lives.
const GIT_DATE_FMT: &str = "%Y-%m-%d";
/// Run `git` in `root` with `args` and return stdout, or `None` when git is
/// unavailable, `root` is not a git repo / does not exist, the repo has no commits,
/// or the command otherwise fails. A `None` is an honest "no git data" (the caller
/// writes no row), never a fabricated value — matching the git discipline in
/// `indexer/cross_repo` and `tasks/handlers/scan` (shell out, tolerate absence).
/// Shared with the `quality` group (worktree/commit resolution) so the git shell-out
/// helper lives in exactly one place.
pub fn run_git(root: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").args(args).current_dir(root).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The local git author identities to attribute the `scope = 'user'` churn twin to.
/// sensei models a SINGLE local user, so this is the checkout's effective git author
/// email (git's own local→global precedence via
/// [`crate::git_identity::read_git_user`]), returned as a `Vec` so the caller loops
/// uniformly. A checkout with no resolvable git identity yields an EMPTY set → no
/// `scope = 'user'` rows for that repository (honest-empty, never a fabricated
/// author — I-E). Reuses the shared identity helper rather than re-reading git config.
fn local_identities(root: &str) -> Vec<String> {
    crate::git_identity::read_git_user(std::path::Path::new(root)).email.into_iter().collect()
}

/// The pre-AI history floor for one repository's git-cadence metrics — how far back a
/// commit-day may be computed. Shared by `churn` + `quality` so the baseline rule
/// lives in ONE place.
#[derive(Clone, Copy)]
pub(super) enum RepoFloor {
    /// No captured AI activity for this repository under the `off` policy → compute
    /// NOTHING (the git-cadence metrics measure the user+AI interaction).
    Skip,
    /// No floor — the repository's entire git history (`baseline = full`).
    All,
    /// Compute only commit-days on/after this floor day.
    From(NaiveDate),
}

/// Resolve the [`RepoFloor`] for `repository_id`/`root` under the `baseline` policy
/// (spec D17): by DEFAULT (`off`) the git-cadence metrics start at the repository's
/// first AI-transcript day ([`PgStore::repo_ai_start`]) — not its whole pre-AI git
/// history. `full` lifts the floor entirely; `N` extends it back N commits before the
/// first AI commit (a before/after baseline). A repository with no AI activity is
/// `Skip` under `off`/`N` (no reference point) and `All` under `full`. Never
/// fabricates a date; propagates the read error.
pub(super) async fn repo_history_floor(
    pg: &PgStore,
    repository_id: &uuid::Uuid,
    root: &str,
    baseline: crate::tasks::metrics_scheduler::BaselineHistory,
) -> Result<RepoFloor, String> {
    use crate::tasks::metrics_scheduler::BaselineHistory as B;
    if baseline == B::Full {
        return Ok(RepoFloor::All);
    }
    // `off` / `N` both anchor on the first AI transcript; no AI activity → no anchor.
    let Some(ai_start) = pg.repo_ai_start(repository_id).await? else {
        return Ok(RepoFloor::Skip);
    };
    Ok(match baseline {
        B::Off => RepoFloor::From(ai_start),
        // Extend the floor back N commits before the first AI commit; fewer than N
        // pre-AI commits (or git absent) → floor at the AI-start (no fabricated day).
        B::Commits(n) => {
            RepoFloor::From(nth_commit_day_before(root, ai_start, n).unwrap_or(ai_start))
        }
        B::Full => RepoFloor::All, // handled above; kept exhaustive.
    })
}

/// The committer-day of the Nth commit strictly before `day` (first-parent,
/// no-merges) — the pre-AI baseline floor for `baseline = N`. `None` when git is
/// unavailable, `root` is not a git repo, or there are fewer than 1 commit before
/// `day` (the caller then floors at `day`, never a fabricated earlier date).
fn nth_commit_day_before(root: &str, day: NaiveDate, n: u32) -> Option<NaiveDate> {
    let before = format!("{} 00:00:00", day.format(GIT_DATE_FMT));
    let out = run_git(
        root,
        &[
            "log",
            "--first-parent",
            "--no-merges",
            "--before",
            &before,
            "-n",
            &n.to_string(),
            "--date=short",
            "--pretty=format:%cd",
        ],
    )?;
    // The last line is the oldest of the (up to) N commits before `day` — the floor.
    out.lines().last().and_then(|l| NaiveDate::parse_from_str(l.trim(), GIT_DATE_FMT).ok())
}

/// Fold parsed commits into per-`(committer day, file)` line churn.
///
/// THE PARSER IS SHARED (#224). This used to own a second `--numstat` reader
/// that split non-`-z` output on tabs, and it was wrong in two measured ways:
/// of 24,496 records it stored 2,087 (8.51%) rename pseudo-paths like
/// `{barrier.rs => quality/reachability.rs}` and 30 C-quoted octal paths as if
/// they were file paths — 8.6% of what it called a path could not be one. It
/// also turned a binary file's UNKNOWN churn into a reported `0` via
/// `unwrap_or(0)`. Reading bytes under `-z` through
/// [`sensei_model::git::history`] fixes both at the source, and the DRY rule
/// means there is now exactly one such reader in the tree.
///
/// WHAT IS DELIBERATELY UNCHANGED, because churn's values must not move:
/// the bucket is the COMMITTER day (`%cI`, which is why the shared parser
/// carries it beside the author date), and a binary file still appears with
/// weight 0 rather than being dropped — it is a touched file, and
/// `churn_rate`'s distinct-file denominator counts it. `None` means unknown in
/// the parser; here that unknown is weighted 0, which is this metric's
/// long-standing choice rather than a fabrication introduced by the parser.
///
/// Pure over already-parsed commits so it is unit-testable without a git
/// subprocess, exactly as its predecessor was.
fn fold_churn_by_day(
    commits: &[sensei_model::git::history::Commit],
) -> HashMap<NaiveDate, HashMap<String, i64>> {
    let mut by_day: HashMap<NaiveDate, HashMap<String, i64>> = HashMap::new();
    for c in commits {
        let day = c.committed_day();
        for f in &c.files {
            // A path Postgres could not store is also a path this metric cannot
            // name. Skipping is honest; inventing a lossy decode is not.
            let Some(path) = f.path.as_str() else { continue };
            let weight = f.lines_changed.unwrap_or(0);
            *by_day.entry(day).or_default().entry(path.to_string()).or_insert(0) += weight;
        }
    }
    by_day
}

/// Distinct committer-days (`%cd --date=short`) across `root`'s whole history — the
/// churn DATA-day set the planner backfills over. Empty on a non-git root, an absent
/// git, or an empty repo (honest "no git churn", never a fabricated day). Shared with
/// the planner (`DayKeyedGroup::Churn::data_days`) so its per-day discovery and this
/// module's per-day compute read the SAME committer-day field and can't drift.
pub(super) fn git_commit_days(root: &str) -> Vec<NaiveDate> {
    let Some(out) = run_git(root, &["log", "--no-merges", "--date=short", "--pretty=format:%cd"])
    else {
        return Vec::new();
    };
    let mut days: std::collections::BTreeSet<NaiveDate> = std::collections::BTreeSet::new();
    for line in out.lines() {
        if let Ok(d) = NaiveDate::parse_from_str(line.trim(), GIT_DATE_FMT) {
            days.insert(d);
        }
    }
    days.into_iter().collect()
}

/// Per-`(day, file)` line-churn for the compute's day-set, read from `git log`.
/// `as_of = Some(D)` → the single committer-day `D`; `None` → the trailing
/// `window_days` window through `today`. `author` scopes the walk: `Some(email)`
/// adds `--author=<email>` (the `scope = 'user'` derivation — the local user's own
/// commits); `None` counts ALL authors (the `scope = 'repo'` whole-tree twin). The
/// scan is bounded with `--since`/`--until` (a ±2-day buffer that comfortably
/// absorbs a commit's timezone offset, which is < 1 day) and then filtered to the
/// EXACT `[lo, hi]` committer-day range on the parsed `%cd` date — so the bucketing
/// matches [`git_commit_days`] regardless of git's date-boundary interpretation.
/// Empty on a non-git root / absent git / no commits on the range (honest-empty).
fn git_day_file_churn(
    root: &str,
    window_days: u32,
    today: NaiveDate,
    as_of: Option<NaiveDate>,
    author: Option<&str>,
) -> HashMap<NaiveDate, HashMap<String, i64>> {
    let (lo, hi) = match as_of {
        Some(d) => (d, d),
        None => (today - chrono::Duration::days((window_days.max(1) - 1) as i64), today),
    };
    let since = (lo - chrono::Duration::days(2)).format(GIT_DATE_FMT).to_string();
    let until = (hi + chrono::Duration::days(2)).format(GIT_DATE_FMT).to_string();
    let author_flag = author.map(|email| format!("--author={email}"));
    // `-z -M` and the shared pretty format, so the ONE parser in the tree can
    // read this. The revision scope stays churn's own — no `--branches
    // --remotes --tags` here, because this metric is about the checked-out
    // branch's activity in a window, not the repository's whole tip set.
    let mut args: Vec<&str> = vec![
        "log",
        "--no-merges",
        "--no-show-signature",
        "-z",
        "-M",
        "--numstat",
        sensei_model::git::history::PRETTY_FORMAT,
        "--since",
        &since,
        "--until",
        &until,
    ];
    if let Some(ref a) = author_flag {
        args.push(a);
    }
    // Bytes, not a lossy string: a path is not guaranteed UTF-8 and
    // `from_utf8_lossy` would rename it to something that was never there.
    let Ok(out) = sensei_model::git::run_bytes(std::path::Path::new(root), &args) else {
        return HashMap::new();
    };
    let Ok(commits) = sensei_model::git::history::parse_log(&out) else {
        return HashMap::new();
    };
    let mut by_day = fold_churn_by_day(&commits);
    by_day.retain(|d, _| *d >= lo && *d <= hi);
    by_day
}

/// Compute the `churn` group for one workspace. `workspace_raw` is the workspace uuid
/// carried in `task.folder_path`. `as_of` is the target `computed_on` day:
/// - `churn_rate` / `churn_concentration` (git-sourced, per-repository): `Some(D)`
///   computes ONLY day `D`'s commits (`computed_on = D`, the backfill/gap-fill
///   path); `None` computes every commit-day in the trailing window.
/// - `rework_density` (forward-only snapshot): a historical `as_of` (`Some(D)`,
///   `D != today`) skips it (see [`super::is_historical`]).
///
/// Returns the number of `workspace_metrics` rows written (`0` = honest-empty: no git
/// churn on the day-set, no rework/file data, no resolvable repository, or none of
/// the group's metrics active). Idempotent — re-running backfills in place via the
/// upsert identity (`workspace_metrics_identity`).
pub(super) async fn compute(
    ctx: &TaskContext,
    workspace_raw: &str,
    as_of: Option<NaiveDate>,
) -> Result<u32, String> {
    let workspace_id = uuid::Uuid::parse_str(workspace_raw)
        .map_err(|e| format!("churn: bad workspace id {workspace_raw:?}: {e}"))?;
    let pg = ctx.pg();

    // Reuse the scheduler's window reader (config key + parser + default) — DRY.
    let window_days = crate::tasks::metrics_scheduler::window_days(pg).await;

    // Resolve key → metric_id for this group's ACTIVE metrics. A key absent from the
    // map is inactive (retired / not-yet-effective / unseeded) → skipped.
    let ids = pg.active_metric_ids(MetricGroup::Churn.as_str()).await?;
    if ids.is_empty() {
        return Ok(0);
    }
    let churn_rate_id = ids.get(KEY_CHURN_RATE).copied();
    let concentration_id = ids.get(KEY_CHURN_CONCENTRATION).copied();
    let rework_id = ids.get(KEY_REWORK_DENSITY).copied();

    let mut written = 0u32;

    // ── churn_rate + churn_concentration (git-sourced, per-repository, per-day) ──
    if churn_rate_id.is_some() || concentration_id.is_some() {
        // Iterate the workspace's repository roots (D2: a workspace is a GROUP of
        // repositories). Each root is the shallowest checkout dir for a repository —
        // the working tree we run the git-log numstat walk in. A workspace with no
        // repository-linked checkout yields no roots → honest-empty (no rows). A
        // repository is NEVER fabricated (I-E).
        let today = super::today(pg).await?;
        // Pre-AI baseline policy (spec D17): by DEFAULT the git-cadence metrics start
        // at each repository's first AI-transcript day — not its whole (years of,
        // all-authors) git history. `full`/`N` opt into pre-AI history.
        let baseline = crate::tasks::metrics_scheduler::baseline_history(pg).await;
        // Loaded once, not per repository: it is one config read and the ruling
        // does not change mid-pass.
        let gate = super::MetricGate::load(pg).await;
        for (repository_id, root) in pg.repository_roots_for_workspace(&workspace_id).await? {
            // Resolve this repository's history floor. A repo with no captured AI
            // activity is SKIPPED under the default (nothing to measure).
            let floor = repo_history_floor(pg, &repository_id, &root, baseline).await?;
            if matches!(floor, RepoFloor::Skip) {
                continue;
            }
            // Dual derivation (I-B): the whole-tree twin (scope=repo, ALL authors,
            // identity=NULL) then one author-filtered row per local git identity
            // (scope=user, identity=that email — the value the workspace view pools).
            // A checkout with no git identity contributes only the scope=repo twin.
            // The whole-tree twin is the expensive half — a `git log` over ALL
            // authors, and nothing outside the dōjō reads it. Skipped when every
            // consuming tenant has switched off BOTH of this group's repo-scope
            // metrics; one survivor pays for the log.
            let repo_key = pg.repo_key_for_repository(&repository_id).await.unwrap_or(None);
            let mut scopes: Vec<(&str, Option<String>)> = Vec::new();
            if gate.wants_any(repo_key.as_deref(), &[KEY_CHURN_RATE, KEY_CHURN_CONCENTRATION]) {
                scopes.push((SCOPE_REPO, None));
            } else {
                tracing::debug!(
                    repository_id = %repository_id,
                    "churn: whole-tree log skipped — every tenant disabled its repo-scope metrics"
                );
            }
            for email in local_identities(&root) {
                scopes.push((SCOPE_USER, Some(email)));
            }
            for (scope, author_email) in scopes {
                let author = author_email.as_deref();
                // identity mirrors the author on the scope=user twin, NULL on
                // scope=repo (I-C). commit_sha is NULL: a day-bucketed aggregate
                // spans many commits, so no single sha is meaningful (I-D; see the
                // contract_decisions note). folder_id/session_id are always NULL and
                // grain is always daily (I-A).
                for (day, files) in git_day_file_churn(&root, window_days, today, as_of, author) {
                    // Baseline floor (spec D17): skip a commit-day before this
                    // repository's history floor — pre-AI history is opt-in.
                    if let RepoFloor::From(f) = floor
                        && day < f
                    {
                        continue;
                    }
                    // churn_rate (count): # distinct files touched that day. A
                    // returned day always carries ≥1 file (the parser records a day
                    // only for a real numstat line), so this is ≥ 1 — never a
                    // fabricated 0. A count metric carries no numerator/denominator.
                    if let Some(mid) = churn_rate_id {
                        let no_props = serde_json::json!({});
                        pg.upsert_workspace_metric_repo(&MetricRow {
                            metric_id: &mid,
                            repository_id: &repository_id,
                            scope,
                            identity: author,
                            commit_sha: None,
                            computed_on: day,
                            grain: GRAIN_DAILY,
                            value: files.len() as f64,
                            props: &no_props,
                            source: SOURCE_MEASURED,
                        })
                        .await?;
                        written += 1;
                    }
                    // churn_concentration (pct): Σ top-20% files' line-churn / Σ all.
                    if let Some(mid) = concentration_id {
                        let total: i64 = files.values().sum();
                        if total == 0 {
                            // Commits touched files but with zero line-churn (all
                            // binary/mode) → no denominator → NO row (never a 0/0).
                            continue;
                        }
                        // Rank files by churn desc, path asc (deterministic ties),
                        // take the busiest ceil(20%) — ≥1 whenever there is ≥1 file.
                        let mut ranked: Vec<(&String, i64)> =
                            files.iter().map(|(p, &c)| (p, c)).collect();
                        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
                        let top_k =
                            ((ranked.len() as f64) * CONCENTRATION_TOP_FRACTION).ceil() as usize;
                        let top_k = top_k.max(1);
                        let numerator: i64 = ranked.iter().take(top_k).map(|(_, c)| *c).sum();
                        let value = numerator as f64 / total as f64;
                        // I-F: pct rows carry props.numerator + props.denominator.
                        let props =
                            serde_json::json!({ "numerator": numerator, "denominator": total });
                        pg.upsert_workspace_metric_repo(&MetricRow {
                            metric_id: &mid,
                            repository_id: &repository_id,
                            scope,
                            identity: author,
                            commit_sha: None,
                            computed_on: day,
                            grain: GRAIN_DAILY,
                            value,
                            props: &props,
                            source: SOURCE_MEASURED,
                        })
                        .await?;
                        written += 1;
                    }
                }
            }
        }
    }

    // ── rework_density (ratio): WORKSPACE-level snapshot, primary-repository grain ──
    // Forward-only: a rework snapshot reflects the CURRENT signal vs current workspace
    // files and cannot be reconstructed for a past day, so a historical `as_of`
    // (Some(D), D != today) skips it entirely — no fabricated historical snapshot.
    // This is the LAST block, so a `return` here is equivalent to skipping it.
    if let Some(mid) = rework_id {
        if super::is_historical(pg, as_of).await? {
            return Ok(written);
        }
        // Attribute the WORKSPACE-level rework snapshot to the workspace's PRIMARY
        // repository (the repo-grain identity). rework_density has no per-author or
        // per-repository git derivation — it is a whole-workspace count — so it is
        // written ONCE (scope=user, identity=NULL: attributing a workspace-wide value
        // to a single author would be a fabricated attribution, I-C/I-E). No
        // repository → honest-empty (no row). The former per-module (folder_id-set)
        // rows are retired (they collide under workspace_metrics_identity).
        if let Some(repository_id) = pg.primary_repository_for_workspace(&workspace_id).await? {
            let workspace_files = pg.churn_workspace_file_count(&workspace_id).await?;
            // 0 workspace files → no denominator → NO row (a real denominator of 0
            // would be a fabricated 0/0). 0 rework over real files → a real 0.0.
            if workspace_files > 0 {
                let rework_total = pg.churn_rework_flagged_file_count(&workspace_id).await?;
                let day = super::today(pg).await?;
                let value = rework_total as f64 / workspace_files as f64;
                // I-F: ratio rows carry props.numerator + props.denominator.
                let props = serde_json::json!({ "numerator": rework_total, "denominator": workspace_files });
                pg.upsert_workspace_metric_repo(&MetricRow {
                    metric_id: &mid,
                    repository_id: &repository_id,
                    scope: SCOPE_USER,
                    identity: None,
                    commit_sha: None,
                    computed_on: day,
                    grain: GRAIN_DAILY,
                    value,
                    props: &props,
                    source: SOURCE_MEASURED,
                })
                .await?;
                written += 1;
            }
        }
    }

    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::metrics_scheduler::BaselineHistory;
    use crate::tasks::test_support::{
        daily_workspace_metric_rows as daily_rows, make_ctx, seed_detected_pattern, seed_file_node,
        seed_git_workspace_folder, seed_repo_ai_start,
    };
    use sensei_model::git::test_support::git_commit_on_day;
    use sensei_store::pg_store::test_support::{
        cleanup_metrics_fixture, repository_for_folder, seed_metrics_workspace_folder,
    };
    use sqlx_core::query_as::query_as;

    /// Delete the fixture's default (2000-01-01) AI-start session so a floor test can
    /// install its OWN `repo_ai_start` — otherwise `least(...)` pins the floor to 2000.
    async fn clear_ai_sessions(pg: &PgStore, fid: &uuid::Uuid) {
        sqlx_core::query::query("DELETE FROM activity.sessions WHERE repo_folder_id = $1")
            .bind(fid)
            .execute(pg.pool())
            .await
            .unwrap();
    }

    // ── Pure: numstat parser ─────────────────────────────────────────────────

    /// The SAME day/file/weight arithmetic the hand-rolled parser produced —
    /// now folded from the shared reader (#224).
    ///
    /// The assertions are unchanged from the predecessor on purpose: this
    /// metric's values must not move because its parser did. What DID change is
    /// upstream and strictly better — a rename now yields the post-image path
    /// instead of a `{old => new}` string, and a non-UTF-8 path survives.
    ///
    /// MUTATION THAT MUST BREAK IT: bucket on `authored_day()` instead of
    /// `committed_day()`, or drop the `unwrap_or(0)` so a binary file stops
    /// counting as a touched file.
    #[test]
    fn churn_folds_line_churn_by_committer_day_and_file() {
        use sensei_model::git::history::parse_log;

        // Two commits on 2020-01-01 (a.rs +3/-1, b.rs +0/-2; then a.rs +2/-0)
        // and one on 2020-01-02 (a.rs +5/-0, bin.png binary). Author dates are
        // deliberately a DIFFERENT day, so bucketing on the wrong one fails.
        let mut log: Vec<u8> = Vec::new();
        let fixtures = [
            (b"a".repeat(40), "2020-01-01T10:00:00+00:00", "3\t1\ta.rs\u{0}0\t2\tb.rs"),
            (b"b".repeat(40), "2020-01-01T11:00:00+00:00", "2\t0\ta.rs"),
            (b"c".repeat(40), "2020-01-02T10:00:00+00:00", "5\t0\ta.rs\u{0}-\t-\tbin.png"),
        ];
        let last = fixtures.len() - 1;
        for (i, (sha, committed, body)) in fixtures.into_iter().enumerate() {
            log.push(0x01);
            log.extend_from_slice(&sha);
            log.push(0);
            log.extend_from_slice(b"2019-12-25T00:00:00+00:00"); // author day differs
            log.push(0);
            log.extend_from_slice(committed.as_bytes());
            log.push(0);
            log.extend_from_slice(b"dev@example.com\n");
            log.extend_from_slice(body.as_bytes());
            log.push(0);
            // The EMPTY record `format:` writes BETWEEN commits — and not after
            // the last one. Verified against real `git log` output rather than
            // assumed; a trailing separator desyncs the parser.
            if i != last {
                log.push(0);
            }
        }

        let commits = parse_log(&log).expect("fixture parses");
        let by_day = fold_churn_by_day(&commits);
        let d1 = NaiveDate::from_ymd_opt(2020, 1, 1).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2020, 1, 2).unwrap();
        assert_eq!(by_day[&d1]["a.rs"], 6, "a.rs day-1 churn = (3+1)+(2+0) = 6");
        assert_eq!(by_day[&d1]["b.rs"], 2, "b.rs day-1 churn = 0+2 = 2");
        assert_eq!(by_day[&d1].len(), 2, "two distinct files touched on day 1");
        assert_eq!(by_day[&d2]["a.rs"], 5, "a.rs day-2 churn = 5+0 = 5");
        assert_eq!(by_day[&d2]["bin.png"], 0, "binary file counts as a touched file (weight 0)");
        assert_eq!(by_day[&d2].len(), 2, "a.rs + bin.png distinct on day 2");
        assert!(
            !by_day.contains_key(&NaiveDate::from_ymd_opt(2019, 12, 25).unwrap()),
            "the AUTHOR day must not appear — churn buckets on the committer day"
        );
    }

    // ── Git-sourced churn (temp repo fixtures) ───────────────────────────────

    #[tokio::test]
    async fn churn_git_single_day_as_of_over_seeded_commits() {
        // THE re-sourcing test: churn_rate + churn_concentration come from `git log`
        // for the workspace's repository root, computed for a SINGLE historical day D
        // via as_of=Some(D), stamped computed_on=D (mirrors session_outcomes/autonomy).
        // Under repo grain the fixture repo (author test@sensei.test) yields a DUAL
        // derivation: the scope=repo whole-tree twin AND the scope=user author twin.
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        let uniq = uuid::Uuid::new_v4();
        let (pid, fid, repo) = seed_git_workspace_folder(pg, &uniq).await;

        // A commit on D (60 days ago, well outside the default 14-day window):
        // a.rs +4 lines, b.rs +2 lines. Line-churn a=4, b=2 (total 6); 2 files.
        let d = (chrono::Utc::now() - chrono::Duration::days(60)).date_naive();
        let day = d.format("%Y-%m-%d").to_string();
        git_commit_on_day(repo.path(), &day, &[("a.rs", "1\n2\n3\n4\n"), ("b.rs", "1\n2\n")]);

        // Incremental (as_of=None): D is outside the rolling window → NO churn rows
        // (honest-empty for the recent window, never a fabricated backfill). No file
        // nodes seeded → no rework_density row either.
        let incr = compute(&ctx, &pid.to_string(), None).await.unwrap();
        assert_eq!(
            incr, 0,
            "the 60-day-old commit-day is outside the rolling window → no incremental churn rows"
        );

        // Backfill (as_of=Some(D)): computes exactly that day's churn, DUAL scope —
        // scope=repo (rate+conc) + scope=user (rate+conc) = 4 rows. rework_density is
        // forward-only, so a historical backfill day skips it.
        let written = compute(&ctx, &pid.to_string(), Some(d)).await.unwrap();
        assert_eq!(written, 4, "churn_rate + churn_concentration × {{repo, user}} scope for day D");

        // The workspace read pools scope=user (daily_rows filters scope='user').
        let daily = daily_rows(pg, &pid).await;
        let rate = daily.iter().find(|r| r.0 == "churn_rate").expect("churn_rate scope=user row");
        assert!((rate.1 - 2.0).abs() < 1e-9, "churn_rate = 2 distinct files changed (a.rs, b.rs)");
        let conc =
            daily.iter().find(|r| r.0 == "churn_concentration").expect("churn_concentration row");
        // top ceil(20% of 2) = 1 busiest file = a.rs (4) / total line-churn 6.
        assert!(
            (conc.1 - 4.0 / 6.0).abs() < 1e-9,
            "concentration = top-file line-churn 4 / total 6"
        );
        assert_eq!(
            conc.2["numerator"].as_i64(),
            Some(4),
            "concentration numerator = busiest-20% line-churn"
        );
        assert_eq!(
            conc.2["denominator"].as_i64(),
            Some(6),
            "concentration denominator = total line-churn"
        );

        // computed_on is stamped to the true commit day D (60 days ago); the row is
        // keyed to the resolved repository at scope=user (I-A/I-B).
        let (rate_on_d,): (i64,) = query_as(
            "SELECT count(*) FROM sensei.workspace_metrics pm JOIN sensei.metrics m ON m.id = pm.metric_id \
              WHERE pm.workspace_id = $1 AND pm.grain = 'daily' AND pm.scope = 'user' \
                AND m.key = 'churn_rate' AND pm.computed_on = $2",
        )
        .bind(pid)
        .bind(d)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(
            rate_on_d, 1,
            "one scope=user churn_rate row stamped computed_on = the commit's day D"
        );

        // Idempotent: re-backfilling the same day upserts in place (still 4 rows).
        let again = compute(&ctx, &pid.to_string(), Some(d)).await.unwrap();
        assert_eq!(again, 4, "re-running the same day backfills in place");
        let (total,): (i64,) =
            query_as("SELECT count(*) FROM sensei.workspace_metrics WHERE workspace_id = $1")
                .bind(pid)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(
            total, 4,
            "idempotent upsert — still 4 rows (2 scope=repo + 2 scope=user) after a second backfill"
        );

        cleanup_metrics_fixture(pg, &pid, Some(&fid), &[]).await;
    }

    #[tokio::test]
    async fn churn_writes_dual_scope_repo_grain_rows() {
        // Pin the repo-grain identity contract (I-A..I-D) on the churn_rate rows: for
        // a single-author repository the compute writes EXACTLY two churn_rate rows —
        // the scope=repo whole-tree twin (identity NULL) and the scope=user author
        // twin (identity = the checkout's git email) — BOTH keyed on the resolved
        // repository_id, with folder_id/session_id/commit_sha NULL and grain=daily.
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        let uniq = uuid::Uuid::new_v4();
        let (pid, fid, repo) = seed_git_workspace_folder(pg, &uniq).await;
        let rid = repository_for_folder(pg, &fid).await;

        let d = (chrono::Utc::now() - chrono::Duration::days(45)).date_naive();
        let day = d.format("%Y-%m-%d").to_string();
        git_commit_on_day(repo.path(), &day, &[("a.rs", "1\n2\n3\n")]);

        compute(&ctx, &pid.to_string(), Some(d)).await.unwrap();

        // (scope, identity, repository_id, folder_id, session_id, commit_sha, grain)
        #[allow(clippy::type_complexity)]
        let rows: Vec<(
            String,
            Option<String>,
            Option<uuid::Uuid>,
            Option<String>,
            String,
        )> = query_as(
            "SELECT pm.scope::text, pm.identity, pm.repository_id, pm.commit_sha, pm.grain::text \
               FROM sensei.workspace_metrics pm JOIN sensei.metrics m ON m.id = pm.metric_id \
              WHERE pm.workspace_id = $1 AND m.key = 'churn_rate' \
              ORDER BY pm.scope",
        )
        .bind(pid)
        .fetch_all(pg.pool())
        .await
        .unwrap();

        assert_eq!(
            rows.len(),
            2,
            "one scope=repo twin + one scope=user twin for the single repository"
        );

        // scope=repo: whole-tree, all authors, identity NULL (sorts first).
        let (scope_r, ident_r, repo_r, sha_r, grain_r) = &rows[0];
        assert_eq!(scope_r, "repo", "the whole-tree twin is scope=repo");
        assert_eq!(*ident_r, None, "scope=repo identity is NULL (I-C)");
        assert_eq!(*repo_r, Some(rid), "keyed on the resolved repository_id (I-A)");
        assert_eq!(*sha_r, None, "commit_sha is NULL for a day-bucketed aggregate (I-D)");
        assert_eq!(grain_r, "daily", "grain is daily (I-A)");

        // scope=user: author-filtered, identity = the checkout's git email.
        let (scope_u, ident_u, repo_u, sha_u, grain_u) = &rows[1];
        assert_eq!(scope_u, "user", "the local-user value is scope=user");
        assert_eq!(
            ident_u.as_deref(),
            Some("test@sensei.test"),
            "scope=user identity = the checkout git email (I-C)"
        );
        assert_eq!(*repo_u, Some(rid), "keyed on the resolved repository_id (I-A)");
        assert_eq!(*sha_u, None, "commit_sha is NULL for a day-bucketed aggregate (I-D)");
        assert_eq!(grain_u, "daily", "grain is daily (I-A)");

        cleanup_metrics_fixture(pg, &pid, Some(&fid), &[]).await;
    }

    #[tokio::test]
    async fn churn_concentration_top_20_percent_rounds_up_over_git() {
        // Pin the ceil(20%) Pareto rule with N=6 files, where ceil(6×0.2)=2 diverges
        // from a floor-then-max(1) mutation (=1). One commit on day D with per-file
        // line-churn 4,3,1,1,1,1 (total 11); the top TWO busiest files (4+3=7) are
        // the numerator, NOT the top-1 (4). Read the pooled scope=user row.
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        let uniq = uuid::Uuid::new_v4();
        let (pid, fid, repo) = seed_git_workspace_folder(pg, &uniq).await;

        let d = (chrono::Utc::now() - chrono::Duration::days(30)).date_naive();
        let day = d.format("%Y-%m-%d").to_string();
        let lines = |n: usize| (0..n).map(|i| format!("{i}")).collect::<Vec<_>>().join("\n") + "\n";
        git_commit_on_day(
            repo.path(),
            &day,
            &[
                ("f1.rs", &lines(4)),
                ("f2.rs", &lines(3)),
                ("f3.rs", &lines(1)),
                ("f4.rs", &lines(1)),
                ("f5.rs", &lines(1)),
                ("f6.rs", &lines(1)),
            ],
        );

        compute(&ctx, &pid.to_string(), Some(d)).await.unwrap();

        let daily = daily_rows(pg, &pid).await;
        let rate = daily.iter().find(|r| r.0 == "churn_rate").expect("churn_rate row");
        assert!((rate.1 - 6.0).abs() < 1e-9, "churn_rate = 6 distinct files changed");
        let conc = daily.iter().find(|r| r.0 == "churn_concentration").expect("concentration row");
        assert_eq!(conc.2["denominator"].as_i64(), Some(11), "denominator = total line-churn (11)");
        assert_eq!(
            conc.2["numerator"].as_i64(),
            Some(7),
            "numerator = top ceil(6×0.2)=2 files (4+3=7), NOT top-1 (4)"
        );
        assert!((conc.1 - 7.0 / 11.0).abs() < 1e-9, "value = 7/11");

        cleanup_metrics_fixture(pg, &pid, Some(&fid), &[]).await;
    }

    #[tokio::test]
    async fn churn_non_git_workspace_writes_no_churn_rows_but_rework_still_computes() {
        // A workspace whose repository checkout folder is NOT a real git repo (the
        // synthetic `/_test/metrics-*` path, still repository-linked by the fixture) →
        // the git churn source misses → NO churn_rate / churn_concentration rows
        // (honest-empty, never a fabricated 0). rework_density is DB-sourced and
        // unaffected — it still computes its real 0.0 over real files, attributed to
        // the workspace's primary repository.
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        let uniq = uuid::Uuid::new_v4();
        let (pid, fid) = seed_metrics_workspace_folder(pg, &uniq).await; // synthetic, non-git path
        for f in ["a.rs", "b.rs", "c.rs"] {
            seed_file_node(pg, &fid, &format!("/_test/metrics-{uniq}/{f}")).await;
        }

        let written = compute(&ctx, &pid.to_string(), None).await.unwrap();
        assert_eq!(
            written, 1,
            "only the rework_density workspace row (0.0 over 3 files); no git churn rows"
        );

        let daily = daily_rows(pg, &pid).await;
        assert!(
            !daily.iter().any(|r| r.0 == "churn_rate"),
            "no churn_rate row for a non-git root (honest-empty)"
        );
        assert!(
            !daily.iter().any(|r| r.0 == "churn_concentration"),
            "no churn_concentration row for a non-git root"
        );
        let rd = daily
            .iter()
            .find(|r| r.0 == "rework_density")
            .expect("rework_density row IS written (DB-sourced)");
        assert!(rd.1.abs() < 1e-9, "rework_density = 0 rework over 3 real files = 0.0");

        cleanup_metrics_fixture(pg, &pid, Some(&fid), &[]).await;
    }

    // ── rework_density (workspace-level, primary-repository grain) ─────────────

    #[tokio::test]
    async fn churn_no_data_writes_zero_rows() {
        // Never-fabricate: a workspace with no repository-linked folder, no patterns,
        // and no files writes NO rows (not a defaulted 0).
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        let uniq = uuid::Uuid::new_v4();
        let pid =
            pg.create_workspace(&format!("_test:churn-empty:{uniq}"), None, None).await.unwrap();

        let written = compute(&ctx, &pid.to_string(), None).await.unwrap();
        assert_eq!(written, 0, "no repository / rework / files → zero rows written");

        let (total,): (i64,) =
            query_as("SELECT count(*) FROM sensei.workspace_metrics WHERE workspace_id = $1")
                .bind(pid)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(total, 0, "no workspace_metrics rows for an empty workspace (never fabricated)");

        cleanup_metrics_fixture(pg, &pid, None, &[]).await;
    }

    #[tokio::test]
    async fn churn_rework_density_ratio_and_zero_workspace_files() {
        // rework_density = # rework-flagged files ÷ # workspace files, with exact
        // props.numerator/denominator, written WORKSPACE-LEVEL ONLY (attributed to the
        // primary repository, scope=user) — no per-module rows. The 0-workspace-files
        // case writes NO row.
        let ctx = make_ctx().await;
        let pg = ctx.pg();

        // ── Workspace A: 2 rework files over 4 workspace files → 2/4 = 0.5 ──
        let uniq_a = uuid::Uuid::new_v4();
        let (pid_a, fid_a) = seed_metrics_workspace_folder(pg, &uniq_a).await;
        for f in ["a.rs", "b.rs", "c.rs", "d.rs"] {
            seed_file_node(pg, &fid_a, &format!("/_test/metrics-{uniq_a}/{f}")).await;
        }
        seed_detected_pattern(pg, &pid_a, Some(&fid_a), "rework: a.rs", true).await;
        seed_detected_pattern(pg, &pid_a, Some(&fid_a), "rework: b.rs", true).await;
        // A non-rework anti-pattern must NOT be counted.
        seed_detected_pattern(pg, &pid_a, Some(&fid_a), "correction-prone", true).await;

        let written_a = compute(&ctx, &pid_a.to_string(), None).await.unwrap();
        assert_eq!(
            written_a, 1,
            "one WORKSPACE-level rework_density row (non-git root → no churn rows; per-module rows retired)"
        );

        let daily_a = daily_rows(pg, &pid_a).await;
        let rd =
            daily_a.iter().find(|r| r.0 == "rework_density").expect("rework_density workspace row");
        assert!(
            (rd.1 - 0.5).abs() < 1e-9,
            "rework_density = 2 rework files / 4 workspace files = 0.5"
        );
        assert_eq!(
            rd.2["numerator"].as_i64(),
            Some(2),
            "numerator = # rework-flagged files (correction-prone excluded)"
        );
        assert_eq!(rd.2["denominator"].as_i64(), Some(4), "denominator = # workspace files");

        // Repo grain retires the per-module rows. This used to assert
        // `folder_id IS NOT NULL` returned nothing; the column has since been
        // dropped from the store, so the invariant is now STRUCTURAL — there is
        // no per-module column left to write. Asserting on a column that cannot
        // exist would be a test that can never fail.

        // ── Workspace B: rework flagged but ZERO workspace files → NO row ──
        let uniq_b = uuid::Uuid::new_v4();
        let (pid_b, fid_b) = seed_metrics_workspace_folder(pg, &uniq_b).await;
        seed_detected_pattern(pg, &pid_b, Some(&fid_b), "rework: x.rs", true).await;

        let written_b = compute(&ctx, &pid_b.to_string(), None).await.unwrap();
        assert_eq!(
            written_b, 0,
            "0 workspace files → no denominator → NO rework_density row (never a fabricated 0/0)"
        );
        let (total_b,): (i64,) =
            query_as("SELECT count(*) FROM sensei.workspace_metrics WHERE workspace_id = $1")
                .bind(pid_b)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(total_b, 0, "no rows at all for the zero-workspace-files workspace");

        cleanup_metrics_fixture(pg, &pid_a, Some(&fid_a), &[]).await;
        cleanup_metrics_fixture(pg, &pid_b, Some(&fid_b), &[]).await;
    }

    #[tokio::test]
    async fn churn_rework_density_writes_real_zero() {
        // A workspace with REAL workspace files but ZERO rework patterns → a rework_density
        // row IS written with value 0.0 / numerator 0 (a real zero over a real
        // denominator), never a suppressed row.
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        let uniq = uuid::Uuid::new_v4();
        let (pid, fid) = seed_metrics_workspace_folder(pg, &uniq).await;
        for f in ["a.rs", "b.rs", "c.rs"] {
            seed_file_node(pg, &fid, &format!("/_test/metrics-{uniq}/{f}")).await;
        }

        let written = compute(&ctx, &pid.to_string(), None).await.unwrap();
        assert_eq!(
            written, 1,
            "one WORKSPACE-level rework_density row (real 0.0); no churn rows on a non-git root"
        );

        let daily = daily_rows(pg, &pid).await;
        let rd = daily
            .iter()
            .find(|r| r.0 == "rework_density")
            .expect("rework_density row IS written for a REAL zero");
        assert!(
            rd.1.abs() < 1e-9,
            "value is a real 0.0 (0 rework over 3 real files), not a suppressed row"
        );
        assert_eq!(rd.2["numerator"].as_i64(), Some(0), "numerator = 0 (no rework-flagged files)");
        assert_eq!(
            rd.2["denominator"].as_i64(),
            Some(3),
            "denominator = 3 workspace files (real denominator → row written)"
        );

        cleanup_metrics_fixture(pg, &pid, Some(&fid), &[]).await;
    }

    #[tokio::test]
    async fn churn_rework_density_historical_as_of_skips() {
        // Forward-only guard: `rework_density` is a snapshot of the CURRENT rework
        // signal vs current workspace files and cannot be reconstructed for a past day,
        // so a historical `as_of` (Some(D), D != today) writes NO rework_density row —
        // never a fabricated historical snapshot. Seeds ONLY rework data (a non-git
        // root, so no git churn) so the row count isolates rework_density.
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        let uniq = uuid::Uuid::new_v4();
        let (pid, fid) = seed_metrics_workspace_folder(pg, &uniq).await;
        for f in ["a.rs", "b.rs", "c.rs", "d.rs"] {
            seed_file_node(pg, &fid, &format!("/_test/metrics-{uniq}/{f}")).await;
        }
        seed_detected_pattern(pg, &pid, Some(&fid), "rework: a.rs", true).await;
        seed_detected_pattern(pg, &pid, Some(&fid), "rework: b.rs", true).await;

        let past = chrono::NaiveDate::from_ymd_opt(2020, 1, 1).unwrap();
        let written = compute(&ctx, &pid.to_string(), Some(past)).await.unwrap();
        assert_eq!(
            written, 0,
            "historical as_of → rework_density (forward-only) skipped, non-git root → no churn → zero rows"
        );

        let (total,): (i64,) =
            query_as("SELECT count(*) FROM sensei.workspace_metrics WHERE workspace_id = $1")
                .bind(pid)
                .fetch_one(pg.pool())
                .await
                .unwrap();
        assert_eq!(
            total, 0,
            "no workspace_metrics rows for a historical as_of (never a fabricated snapshot)"
        );

        cleanup_metrics_fixture(pg, &pid, Some(&fid), &[]).await;
    }

    // ── Pre-AI baseline floor (spec D17) ──────────────────────────────────────

    #[tokio::test]
    async fn repo_ai_start_resolves_earliest_ai_day_and_none_when_absent() {
        // repo_ai_start = the EARLIEST captured AI day for the repository (least of the
        // session + assistant-event mins), or None when the repo has no AI activity.
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        let uniq = uuid::Uuid::new_v4();
        let (pid, fid, _repo) = seed_git_workspace_folder(pg, &uniq).await;
        let rid = repository_for_folder(pg, &fid).await;

        // The fixture seeds one AI-start session at 2000-01-01.
        let epoch = NaiveDate::from_ymd_opt(2000, 1, 1).unwrap();
        assert_eq!(
            pg.repo_ai_start(&rid).await.unwrap(),
            Some(epoch),
            "the fixture's default AI-start day is resolved",
        );

        // A LATER session never moves the floor forward (least = earliest).
        seed_repo_ai_start(pg, &fid, &pid, "2025-06-15T12:00:00Z").await;
        assert_eq!(
            pg.repo_ai_start(&rid).await.unwrap(),
            Some(epoch),
            "repo_ai_start = the EARLIEST captured AI day, not the latest",
        );

        // Every AI session removed → None (honest-empty; no reference point).
        clear_ai_sessions(pg, &fid).await;
        assert_eq!(pg.repo_ai_start(&rid).await.unwrap(), None, "no AI activity → no AI-start day");

        cleanup_metrics_fixture(pg, &pid, Some(&fid), &[]).await;
    }

    #[tokio::test]
    async fn repo_history_floor_off_full_commits_and_skip() {
        // The floor resolver: off → first AI day; full → no floor; N → N commits before
        // the first AI day (clamped to the oldest commit); no AI activity → Skip (off/N)
        // but still All under full.
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        let uniq = uuid::Uuid::new_v4();
        let (pid, fid, repo) = seed_git_workspace_folder(pg, &uniq).await;
        let rid = repository_for_folder(pg, &fid).await;
        let root = repo.path().to_string_lossy().to_string();

        // Three commits BEFORE a known AI-start day (2025-03-10), newest-last.
        clear_ai_sessions(pg, &fid).await;
        for (d, f) in [("2025-03-01", "f0.rs"), ("2025-03-03", "f1.rs"), ("2025-03-05", "f2.rs")] {
            git_commit_on_day(repo.path(), d, &[(f, "x\n")]);
        }
        seed_repo_ai_start(pg, &fid, &pid, "2025-03-10T00:00:00Z").await;
        let ai_day = NaiveDate::from_ymd_opt(2025, 3, 10).unwrap();

        // off → floor at the first AI day.
        match repo_history_floor(pg, &rid, &root, BaselineHistory::Off).await.unwrap() {
            RepoFloor::From(d) => {
                assert_eq!(d, ai_day, "off floors at the first AI transcript day")
            }
            _ => panic!("off → From(ai_start)"),
        }
        // full → no floor.
        assert!(
            matches!(
                repo_history_floor(pg, &rid, &root, BaselineHistory::Full).await.unwrap(),
                RepoFloor::All
            ),
            "full → All (no floor)",
        );
        // Commits(2) → the 2nd-newest commit before the AI day (2025-03-03).
        match repo_history_floor(pg, &rid, &root, BaselineHistory::Commits(2)).await.unwrap() {
            RepoFloor::From(d) => assert_eq!(
                d,
                NaiveDate::from_ymd_opt(2025, 3, 3).unwrap(),
                "N=2 → 2 commits before the AI day",
            ),
            _ => panic!("Commits(2) → From(nth-before)"),
        }
        // Commits(50), only 3 pre-AI commits → clamp to the OLDEST commit (never fabricated earlier).
        match repo_history_floor(pg, &rid, &root, BaselineHistory::Commits(50)).await.unwrap() {
            RepoFloor::From(d) => assert_eq!(
                d,
                NaiveDate::from_ymd_opt(2025, 3, 1).unwrap(),
                "N beyond history → the oldest commit day",
            ),
            _ => panic!("Commits(50) → oldest commit"),
        }

        // No AI activity: off/N → Skip, full → All.
        clear_ai_sessions(pg, &fid).await;
        assert!(
            matches!(
                repo_history_floor(pg, &rid, &root, BaselineHistory::Off).await.unwrap(),
                RepoFloor::Skip
            ),
            "no AI + off → Skip",
        );
        assert!(
            matches!(
                repo_history_floor(pg, &rid, &root, BaselineHistory::Commits(3)).await.unwrap(),
                RepoFloor::Skip
            ),
            "no AI + N → Skip",
        );
        assert!(
            matches!(
                repo_history_floor(pg, &rid, &root, BaselineHistory::Full).await.unwrap(),
                RepoFloor::All
            ),
            "no AI + full → All",
        );

        cleanup_metrics_fixture(pg, &pid, Some(&fid), &[]).await;
    }

    #[tokio::test]
    async fn churn_default_floors_pre_ai_commit_days() {
        // End-to-end: with the default (`off`) policy, backfilling a commit-day BEFORE
        // the repository's first AI transcript writes NOTHING, while a day on/after the
        // AI-start computes churn normally. (Same 60-day commit the re-sourcing test
        // computes when its AI-start is 2000 — here the floor is later, so it's excluded.)
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        let uniq = uuid::Uuid::new_v4();
        let (pid, fid, repo) = seed_git_workspace_folder(pg, &uniq).await;

        // Replace the fixture's 2000 AI-start with a MID anchor 40 days ago.
        clear_ai_sessions(pg, &fid).await;
        let ai_day = (chrono::Utc::now() - chrono::Duration::days(40)).date_naive();
        seed_repo_ai_start(pg, &fid, &pid, &format!("{}T00:00:00Z", ai_day.format("%Y-%m-%d")))
            .await;

        // A commit BEFORE the AI-start (60 days ago) and one AFTER (20 days ago).
        let pre = (chrono::Utc::now() - chrono::Duration::days(60)).date_naive();
        let post = (chrono::Utc::now() - chrono::Duration::days(20)).date_naive();
        git_commit_on_day(repo.path(), &pre.format("%Y-%m-%d").to_string(), &[("a.rs", "1\n2\n")]);
        git_commit_on_day(
            repo.path(),
            &post.format("%Y-%m-%d").to_string(),
            &[("b.rs", "1\n2\n3\n")],
        );

        // Default (off): the PRE-AI day is floored out → nothing written.
        let pre_written = compute(&ctx, &pid.to_string(), Some(pre)).await.unwrap();
        assert_eq!(
            pre_written, 0,
            "a commit-day before the first AI transcript is floored out by default"
        );

        // The POST-AI day computes normally (dual scope repo + user = 4 rows).
        let post_written = compute(&ctx, &pid.to_string(), Some(post)).await.unwrap();
        assert_eq!(
            post_written, 4,
            "a commit-day on/after the AI-start computes churn (repo + user scope)"
        );

        cleanup_metrics_fixture(pg, &pid, Some(&fid), &[]).await;
    }

    // ── assistant_events enrichment (base-insert + post-update worker) ───────

    #[tokio::test]
    async fn enrich_assistant_events_derives_attrs_from_own_payload() {
        // The EnrichAssistantEvents worker derives repository_id/plugin/method/
        // tool_kind/call_info from each raw event's own tool_name + payload->tool_input
        // + cwd. Insert raw events (enriched_at NULL) then enrich in one batch.
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        let uniq = uuid::Uuid::new_v4();
        let (pid, fid, repo) = seed_git_workspace_folder(pg, &uniq).await;
        let rid = repository_for_folder(pg, &fid).await;
        let root = repo.path().to_string_lossy().to_string();
        let sid = format!("_test:enrich:{uniq}");

        // (tool_name, cwd, payload) — an MCP plugin call in the repo, a Bash call, and a builtin.
        let events: [(&str, Option<&str>, serde_json::Value); 3] = [
            (
                "mcp__plugin_sensei_sensei__get_workspace_conventions",
                Some(root.as_str()),
                serde_json::json!({"tool_input": {"repoId": "sensei"}}),
            ),
            (
                "Bash",
                Some(root.as_str()),
                serde_json::json!({"tool_input": {"command": "cargo build", "description": "build"}}),
            ),
            ("Read", None, serde_json::json!({"tool_input": {"file_path": "/x"}})),
        ];
        for (tool_name, cwd, payload) in &events {
            sqlx_core::query::query(
                "INSERT INTO activity.assistant_events (session_id, event_type, tool_name, cwd, ts, payload) \
                 VALUES ($1, 'PreToolUse', $2, $3, 0, $4)",
            )
            .bind(&sid)
            .bind(tool_name)
            .bind(cwd)
            .bind(payload)
            .execute(pg.pool())
            .await
            .unwrap();
        }

        // Drain the whole un-enriched backlog (the shared test DB may hold other
        // tests' events with higher priority in id order; the worker enriches
        // oldest-first, so drain until empty to reach our freshly-inserted rows).
        let mut total = 0u64;
        loop {
            let n = pg.enrich_assistant_events(500).await.unwrap();
            total += n;
            if n == 0 {
                break;
            }
        }
        assert!(total >= 3, "enriched at least the 3 seeded events (got {total})");

        #[allow(clippy::type_complexity)]
        let rows: Vec<(
            String,
            Option<uuid::Uuid>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        )> = query_as(
            "SELECT tool_name, repository_id, plugin, method, tool_kind, call_info \
                   FROM activity.assistant_events WHERE session_id = $1 ORDER BY tool_name",
        )
        .bind(&sid)
        .fetch_all(pg.pool())
        .await
        .unwrap();
        let by = |t: &str| {
            rows.iter().find(|r| r.0 == t).unwrap_or_else(|| panic!("row for {t}")).clone()
        };

        let mcp = by("mcp__plugin_sensei_sensei__get_workspace_conventions");
        assert_eq!(mcp.2.as_deref(), Some("sensei"), "plugin parsed from mcp__plugin_<plugin>_");
        assert_eq!(
            mcp.3.as_deref(),
            Some("get_workspace_conventions"),
            "method = segment after final __"
        );
        assert_eq!(mcp.4.as_deref(), Some("mcp"), "tool_kind = mcp");
        assert_eq!(mcp.1, Some(rid), "repository_id resolved from cwd via repo_anchor_for");

        let bash = by("Bash");
        assert_eq!(bash.4.as_deref(), Some("bash"), "tool_kind = bash");
        assert_eq!(bash.5.as_deref(), Some("cargo build"), "call_info = the shell command");
        assert_eq!(bash.2, None, "no plugin for a builtin");

        let read = by("Read");
        assert_eq!(read.4.as_deref(), Some("builtin"), "tool_kind = builtin");
        assert_eq!(read.1, None, "no cwd → no repository_id (honest-empty)");

        // Idempotent: a second pass leaves already-enriched rows alone.
        //
        // Asserted over THIS session's rows, not over the sweep's return count.
        // enrich_assistant_events is table-wide — it takes up to N un-enriched
        // events from anywhere — so a sibling test inserting one between the two
        // passes makes the second return 1 and the old `== 0` assertion fail on a
        // run where nothing is actually wrong. Observed 2026-08-25.
        let before: Vec<(String, Option<chrono::DateTime<chrono::Utc>>)> = query_as(
            "SELECT tool_name, enriched_at FROM activity.assistant_events \
              WHERE session_id = $1 ORDER BY tool_name",
        )
        .bind(&sid)
        .fetch_all(pg.pool())
        .await
        .unwrap();
        assert!(
            before.iter().all(|(_, at)| at.is_some()),
            "the first pass stamped every seeded event: {before:?}"
        );

        pg.enrich_assistant_events(100).await.unwrap();

        let after: Vec<(String, Option<chrono::DateTime<chrono::Utc>>)> = query_as(
            "SELECT tool_name, enriched_at FROM activity.assistant_events \
              WHERE session_id = $1 ORDER BY tool_name",
        )
        .bind(&sid)
        .fetch_all(pg.pool())
        .await
        .unwrap();
        assert_eq!(before, after, "a re-run must not touch already-enriched rows");

        sqlx_core::query::query("DELETE FROM activity.assistant_events WHERE session_id = $1")
            .bind(&sid)
            .execute(pg.pool())
            .await
            .unwrap();
        cleanup_metrics_fixture(pg, &pid, Some(&fid), &[]).await;
    }

    // ── rating scales + weighted 0-100 health (SQL views) ───────────────────

    #[tokio::test]
    async fn metric_ratings_and_workspace_health_score_views() {
        // The metric_ratings + workspace_health_score views: each metric's latest pooled
        // value → a 0-5 rating via its rating_scale (direction-aware bands), then the
        // weighted 0-100 health. Seed coverage (higher_better, wt 3) at 0.86 → rating 4
        // and maintainability (lower_better, wt 3) at 0.001 → rating 5.
        // health = round(20 · (3·4 + 3·5) / (3+3)) = round(20 · 4.5) = 90.
        let ctx = make_ctx().await;
        let pg = ctx.pg();
        let uniq = uuid::Uuid::new_v4();
        let (pid, fid, _repo) = seed_git_workspace_folder(pg, &uniq).await;
        let rid = repository_for_folder(pg, &fid).await;
        let day = chrono::Utc::now().date_naive();

        let cov = *pg
            .active_metric_ids("coverage")
            .await
            .unwrap()
            .get("coverage")
            .expect("coverage seeded");
        let mq = *pg
            .active_metric_ids("quality")
            .await
            .unwrap()
            .get("module_quality")
            .expect("module_quality seeded");

        // ratio metrics pool Σnum/Σden in workspace_metric_daily → value = num/den.
        pg.upsert_workspace_metric_repo(&MetricRow {
            metric_id: &cov,
            repository_id: &rid,
            scope: "user",
            identity: None,
            commit_sha: None,
            computed_on: day,
            grain: "daily",
            value: 0.86,
            props: &serde_json::json!({"numerator": 86, "denominator": 100}),
            source: "measured",
        })
        .await
        .unwrap();
        pg.upsert_workspace_metric_repo(&MetricRow {
            metric_id: &mq,
            repository_id: &rid,
            scope: "user",
            identity: None,
            commit_sha: None,
            computed_on: day,
            grain: "daily",
            value: 0.001,
            props: &serde_json::json!({"numerator": 1, "denominator": 1000}),
            source: "measured",
        })
        .await
        .unwrap();

        let ratings: Vec<(String, Option<i32>)> = query_as(
            "SELECT metric, rating FROM sensei.metric_ratings WHERE workspace_id = $1 ORDER BY metric",
        ).bind(pid).fetch_all(pg.pool()).await.unwrap();
        let rating_of = |k: &str| ratings.iter().find(|r| r.0 == k).and_then(|r| r.1);
        assert_eq!(rating_of("coverage"), Some(4), "coverage 0.86 → rating 4 (below 0.90)");
        assert_eq!(
            rating_of("module_quality"),
            Some(5),
            "maintainability 0.001 → rating 5 (below every threshold, best band)"
        );

        let (health, rated): (i32, i32) = query_as(
            "SELECT health_score, rated_metrics FROM sensei.workspace_health_score WHERE workspace_id = $1",
        ).bind(pid).fetch_one(pg.pool()).await.unwrap();
        assert_eq!(rated, 2, "two rated metrics for this workspace");
        assert_eq!(health, 90, "weighted 0-100 health = round(20 · (3·4 + 3·5)/6) = 90");

        // The API read the hero card uses must carry the score AND its weekly
        // history. The card previously fell back to FTR because the composite
        // arrived as a (retired, never-computed) metric row instead of from here.
        let payload = pg.get_workspace_health(&pid).await.unwrap();
        assert_eq!(payload["health_score"], serde_json::json!(90), "score comes from the view");
        assert_eq!(payload["rated_metrics"], serde_json::json!(2));
        let trend = payload["trend"].as_array().expect("trend is an array, never absent");
        assert!(
            trend.iter().all(|p| p["period"].is_string() && p["health_score"].is_number()),
            "each trend point carries a period + a score: {trend:?}"
        );
        assert!(
            !trend.is_empty(),
            "a workspace with rated metrics has at least one weekly point: {trend:?}"
        );
        // Upper bound only — this fixture spans fewer than 12 weeks, so this cannot
        // prove the LIMIT fires. It guards the payload from becoming unbounded as a
        // workspace ages (the view keeps every period), and pins the number the hero
        // card's "last twelve" label promises.
        assert!(trend.len() <= 12, "the weekly trend is bounded: {} points", trend.len());

        cleanup_metrics_fixture(pg, &pid, Some(&fid), &[]).await;
    }
}
