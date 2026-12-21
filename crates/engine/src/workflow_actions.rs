//! Atomic workflow actions (#41, rescoped): one side effect each,
//! driven by ACP agents through MCP tools — sensei provides the
//! primitives and records state, it does not run an executor loop.
//!
//! Every action takes an injectable [`CommandRunner`] so the exact
//! subprocess invocations are unit-testable without touching `gh` or
//! `git` state, and every failure surfaces as an `Err` naming the
//! command that failed (never a silent ok).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use sensei_foundation::workflow::{WORKFLOW_KEYS, WorkflowConfig};
use sensei_store::pg_store::PgStore;

/// Run one subprocess, returning (success, combined stdout+stderr).
pub trait CommandRunner: Send + Sync {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        cwd: Option<&Path>,
    ) -> Result<(bool, String), String>;
}

/// The real runner: one bounded subprocess call, output captured.
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        cwd: Option<&Path>,
    ) -> Result<(bool, String), String> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        let out = cmd.output().map_err(|e| format!("spawn {program}: {e}"))?;
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        Ok((out.status.success(), text))
    }
}

/// Resolve the effective workflow config (#41): per-ACP `workflow.<acp>.*`
/// DB keys win over global `workflow.*`, which win over the shipped
/// defaults (foundation [`WorkflowConfig::from_map`]). A DB read
/// failure fails the resolution — a workflow silently falling back to
/// defaults would execute under rules nobody chose.
pub async fn resolve_workflow_config(
    pg: &PgStore,
    acp: Option<&str>,
) -> Result<WorkflowConfig, String> {
    let mut map: HashMap<String, String> = HashMap::new();
    for suffix in WORKFLOW_KEYS {
        let mut value: Option<String> = None;
        if let Some(acp) = acp {
            value = pg.get_config(&WorkflowConfig::acp_key(acp, suffix)).await?;
            if value.as_deref().is_some_and(|v| v.trim().is_empty()) {
                value = None; // blank override = no override
            }
        }
        if value.is_none() {
            value = pg.get_config(&WorkflowConfig::key(suffix)).await?;
        }
        if let Some(v) = value {
            map.insert((*suffix).to_string(), v);
        }
    }
    Ok(WorkflowConfig::from_map(&map))
}

/// `issue.ensure`: find an open issue by exact title, else create it.
/// Returns the issue URL/reference. Only `gh` is wired; other tools
/// error honestly instead of pretending.
pub fn issue_ensure(
    runner: &dyn CommandRunner,
    tool: &str,
    title: &str,
    body: &str,
    cwd: Option<&Path>,
) -> Result<String, String> {
    match tool {
        "gh" => {
            let (ok, out) = runner.run(
                "gh",
                &[
                    "issue",
                    "list",
                    "--search",
                    title,
                    "--state",
                    "open",
                    "--json",
                    "number,title,url",
                    "--limit",
                    "10",
                ],
                cwd,
            )?;
            if !ok {
                return Err(format!("gh issue list failed: {}", out.trim()));
            }
            if let Ok(items) = serde_json::from_str::<serde_json::Value>(&out)
                && let Some(arr) = items.as_array()
            {
                for item in arr {
                    if item["title"].as_str() == Some(title)
                        && let Some(url) = item["url"].as_str()
                    {
                        return Ok(url.to_string());
                    }
                }
            }
            let (ok, out) =
                runner.run("gh", &["issue", "create", "--title", title, "--body", body], cwd)?;
            if !ok {
                return Err(format!("gh issue create failed: {}", out.trim()));
            }
            Ok(out.trim().to_string())
        }
        other => Err(format!("unsupported issue tool '{other}': only gh is wired")),
    }
}

/// `branch.create`: create the flow branch from `base` unless it
/// already exists. Returns whether it created it.
pub fn branch_ensure(
    runner: &dyn CommandRunner,
    repo: &Path,
    branch: &str,
    base: &str,
) -> Result<bool, String> {
    let (exists, _) = runner.run(
        "git",
        &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
        Some(repo),
    )?;
    if exists {
        return Ok(false);
    }
    let (ok, out) = runner.run("git", &["branch", branch, base], Some(repo))?;
    if !ok {
        return Err(format!("git branch {branch} {base} failed: {}", out.trim()));
    }
    Ok(true)
}

/// `worktree.add`: add a worktree for `branch` at `wt` unless one is
/// already there. Returns whether it created it.
pub fn worktree_ensure(
    runner: &dyn CommandRunner,
    repo: &Path,
    wt: &Path,
    branch: &str,
) -> Result<bool, String> {
    if wt.join(".git").exists() {
        return Ok(false);
    }
    let (ok, out) =
        runner.run("git", &["worktree", "add", &wt.to_string_lossy(), branch], Some(repo))?;
    if !ok {
        return Err(format!("git worktree add {branch} failed: {}", out.trim()));
    }
    Ok(true)
}

/// `spec.record` path for a slug under the configured spec tool, or
/// `None` when the tool keeps no artifact (`issue-only`, `none`, or
/// anything unrecognised). Slugs must be one path segment — a slug
/// carrying separators or `..` is refused, never joined.
pub fn spec_change_path(spec_tool: &str, repo: &Path, slug: &str) -> Option<PathBuf> {
    if slug.is_empty() || slug.contains('/') || slug.contains('\\') || slug == ".." {
        return None;
    }
    match spec_tool {
        "openspec" => Some(repo.join("openspec/changes").join(slug)),
        "adr" => Some(repo.join("docs/adr").join(format!("{slug}.md"))),
        "design-doc" => Some(repo.join("docs/design").join(format!("{slug}.md"))),
        _ => None,
    }
}

/// Whether a command may run under the workflow's approval mode
/// (#42). The decision is pure; surfacing `NeedsApproval` (inbox item
/// creation, task blocking/resume) is the caller's transport concern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandDecision {
    /// Run unattended (allowlisted under every mode).
    Allowed,
    /// Surface for approval before running (inbox/prompt per mode).
    NeedsApproval { reason: String },
    /// Refuse outright (allowlist-only mode, not allowlisted).
    Denied { reason: String },
}

/// Decide one command under the resolved config + allowlist.
/// `allowlist` mode denies whatever is not listed; `inbox-approve`
/// (default) and `prompt` escalate unlisted commands to approval;
/// an unknown mode escalates too — it must never silently allow.
pub fn decide_command(
    config: &WorkflowConfig,
    allowlist: &[String],
    argv: &[String],
) -> CommandDecision {
    if sensei_foundation::workflow::command_allowlisted(argv, allowlist) {
        return CommandDecision::Allowed;
    }
    let cmdline = argv.join(" ");
    match config.command_approval.as_str() {
        "allowlist" => CommandDecision::Denied {
            reason: format!("'{cmdline}' is not on the command allowlist"),
        },
        _ => CommandDecision::NeedsApproval {
            reason: format!("'{cmdline}' is not allowlisted (mode: {})", config.command_approval),
        },
    }
}

/// The effective command allowlist from DB config
/// (`workflow.command_allowlist`, comma-separated; defaults when unset).
pub async fn resolve_command_allowlist(pg: &PgStore) -> Result<Vec<String>, String> {
    Ok(sensei_foundation::workflow::parse_command_allowlist(
        pg.get_config("workflow.command_allowlist").await?,
    ))
}

/// Run a full argv through the runner (program + borrowed args).
/// Callers guarantee `argv` is non-empty.
fn run_argv(
    runner: &dyn CommandRunner,
    argv: &[String],
    cwd: Option<&Path>,
) -> Result<(bool, String), String> {
    let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
    runner.run(&argv[0], &args, cwd)
}

/// Outcome of a gated command run (#42): it ran, it is parked pending
/// a human decision (approval id to poll/resume against), or it was
/// refused by policy. Denial-by-human also surfaces as `Denied`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandOutcome {
    Ran { success: bool, output: String },
    PendingApproval { id: i64 },
    Denied { reason: String },
}

/// Run a command through the approval decision: allowed commands run
/// now; escalated ones persist a pending approval and return its id
/// (the caller surfaces it — Relay inbox or any other transport —
/// and resumes via [`resume_command_approval`]); denied ones refuse.
pub async fn run_gated_command(
    runner: &dyn CommandRunner,
    pg: &PgStore,
    config: &WorkflowConfig,
    allowlist: &[String],
    argv: &[String],
    cwd: Option<&Path>,
) -> Result<CommandOutcome, String> {
    if argv.is_empty() {
        return Err("empty argv".to_string());
    }
    match decide_command(config, allowlist, argv) {
        CommandDecision::Allowed => {
            let (success, output) = run_argv(runner, argv, cwd)?;
            Ok(CommandOutcome::Ran { success, output })
        }
        CommandDecision::NeedsApproval { reason } => {
            let cwd_str = cwd.map(|p| p.to_string_lossy().into_owned());
            let id = pg.create_command_approval(argv, cwd_str.as_deref(), &reason).await?;
            Ok(CommandOutcome::PendingApproval { id })
        }
        CommandDecision::Denied { reason } => Ok(CommandOutcome::Denied { reason }),
    }
}

/// Resume a gated command from its recorded decision: approved runs
/// the stored argv/cwd now, denied returns `Denied`. A row that is
/// not pending (already decided, or unknown id) is an error — the
/// first recorded decision stands.
pub async fn resume_command_approval(
    runner: &dyn CommandRunner,
    pg: &PgStore,
    id: i64,
    approve: bool,
    decided_by: &str,
) -> Result<CommandOutcome, String> {
    let row = pg
        .get_command_approval(id)
        .await?
        .ok_or_else(|| format!("command approval {id} not found"))?;
    if row["status"].as_str() != Some("pending") {
        return Err(format!("command approval {id} is not pending (status: {})", row["status"]));
    }
    if !pg.decide_command_approval(id, approve, decided_by).await? {
        return Err(format!("command approval {id} was already decided"));
    }
    if !approve {
        return Ok(CommandOutcome::Denied { reason: format!("denied by {decided_by}") });
    }
    let argv: Vec<String> = row["argv"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    if argv.is_empty() {
        return Err(format!("command approval {id} has empty argv"));
    }
    let cwd = row["cwd"].as_str().map(PathBuf::from);
    let (success, output) = run_argv(runner, &argv, cwd.as_deref())?;
    Ok(CommandOutcome::Ran { success, output })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Scripted runner: exact `"program arg1 arg2"` key → (ok, output).
    /// An unscripted invocation is an error, so a test fails loudly if
    /// the code calls a command it should not (e.g. create-after-find).
    struct FakeRunner {
        scripted: HashMap<String, (bool, String)>,
    }

    impl FakeRunner {
        fn new(entries: &[(&str, bool, &str)]) -> Self {
            Self {
                scripted: entries
                    .iter()
                    .map(|(k, ok, out)| (k.to_string(), (*ok, out.to_string())))
                    .collect(),
            }
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            _cwd: Option<&Path>,
        ) -> Result<(bool, String), String> {
            let key = format!("{program} {}", args.join(" "));
            self.scripted.get(&key).cloned().ok_or_else(|| format!("unscripted command: {key}"))
        }
    }

    #[test]
    fn issue_ensure_finds_existing_by_exact_title_without_creating() {
        let list = r#"[{"number":1,"title":"other thing","url":"https://example/1"},{"number":7,"title":"Fix the thing","url":"https://example/7"}]"#;
        let r = FakeRunner::new(&[(
            "gh issue list --search Fix the thing --state open --json number,title,url --limit 10",
            true,
            list,
        )]);
        let got = issue_ensure(&r, "gh", "Fix the thing", "body", None).unwrap();
        assert_eq!(got, "https://example/7");
    }

    #[test]
    fn issue_ensure_creates_when_absent() {
        let r = FakeRunner::new(&[
            (
                "gh issue list --search Fix the thing --state open --json number,title,url --limit 10",
                true,
                "[]",
            ),
            ("gh issue create --title Fix the thing --body the body", true, "https://example/9\n"),
        ]);
        let got = issue_ensure(&r, "gh", "Fix the thing", "the body", None).unwrap();
        assert_eq!(got, "https://example/9");
    }

    #[test]
    fn issue_ensure_rejects_unwired_tools_and_gh_failures() {
        let r = FakeRunner::new(&[]);
        assert!(issue_ensure(&r, "jira", "t", "b", None).unwrap_err().contains("unsupported"));
        let failing = FakeRunner::new(&[(
            "gh issue list --search t --state open --json number,title,url --limit 10",
            false,
            "boom",
        )]);
        assert!(
            issue_ensure(&failing, "gh", "t", "b", None)
                .unwrap_err()
                .contains("gh issue list failed")
        );
    }

    #[test]
    fn branch_ensure_skips_existing_and_creates_missing() {
        let repo = Path::new("/repo");
        let exists =
            FakeRunner::new(&[("git rev-parse --verify refs/heads/feature/x", true, "abc\n")]);
        assert!(!branch_ensure(&exists, repo, "feature/x", "develop").unwrap());
        let missing = FakeRunner::new(&[
            ("git rev-parse --verify refs/heads/feature/x", false, ""),
            ("git branch feature/x develop", true, ""),
        ]);
        assert!(branch_ensure(&missing, repo, "feature/x", "develop").unwrap());
    }

    #[test]
    fn worktree_ensure_skips_existing_and_creates_missing() {
        let repo = Path::new("/repo");
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: elsewhere").unwrap();
        let no_calls = FakeRunner::new(&[]);
        assert!(!worktree_ensure(&no_calls, repo, &wt, "feature/x").unwrap());

        let missing_wt = tmp.path().join("wt2");
        let key = format!("git worktree add {} feature/x", missing_wt.display());
        let creators = FakeRunner::new(&[(&key, true, "")]);
        assert!(worktree_ensure(&creators, repo, &missing_wt, "feature/x").unwrap());
    }

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn decide_command_allowlists_unattended_in_every_mode() {
        let allow = sensei_foundation::workflow::parse_command_allowlist(None);
        for mode in ["inbox-approve", "allowlist", "prompt"] {
            let cfg = WorkflowConfig { command_approval: mode.into(), ..WorkflowConfig::default() };
            assert_eq!(
                decide_command(&cfg, &allow, &argv("cargo test --lib foo")),
                CommandDecision::Allowed,
                "mode {mode}"
            );
        }
    }

    #[test]
    fn decide_command_escalates_or_denies_unlisted_by_mode() {
        let allow = sensei_foundation::workflow::parse_command_allowlist(None);
        let inbox = WorkflowConfig {
            command_approval: "inbox-approve".into(),
            ..WorkflowConfig::default()
        };
        assert!(matches!(
            decide_command(&inbox, &allow, &argv("rm -rf build")),
            CommandDecision::NeedsApproval { .. }
        ));
        let strict =
            WorkflowConfig { command_approval: "allowlist".into(), ..WorkflowConfig::default() };
        assert!(matches!(
            decide_command(&strict, &allow, &argv("rm -rf build")),
            CommandDecision::Denied { .. }
        ));
        let unknown =
            WorkflowConfig { command_approval: "yolo".into(), ..WorkflowConfig::default() };
        assert!(matches!(
            decide_command(&unknown, &allow, &argv("rm -rf build")),
            CommandDecision::NeedsApproval { .. }
        ));
    }

    #[tokio::test]
    async fn gated_command_parks_pending_then_resume_runs_it() {
        let pg = PgStore::test_store().await;
        let cfg = WorkflowConfig::default();
        let allow = sensei_foundation::workflow::parse_command_allowlist(None);
        let runner = FakeRunner::new(&[("rm -rf build", true, "removed")]);
        let out = run_gated_command(
            &runner,
            &pg,
            &cfg,
            &allow,
            &argv("rm -rf build"),
            Some(Path::new("/repo")),
        )
        .await
        .unwrap();
        let CommandOutcome::PendingApproval { id } = out else {
            panic!("unlisted command must park pending, got {out:?}");
        };
        let resumed = resume_command_approval(&runner, &pg, id, true, "relay:test").await.unwrap();
        assert_eq!(resumed, CommandOutcome::Ran { success: true, output: "removed".to_string() });
        assert!(
            resume_command_approval(&runner, &pg, id, true, "relay:test").await.is_err(),
            "a decided approval cannot resume twice"
        );
    }

    #[test]
    fn spec_change_path_maps_tools_and_refuses_traversal() {
        let repo = Path::new("/repo");
        assert_eq!(
            spec_change_path("openspec", repo, "my-change"),
            Some(repo.join("openspec/changes/my-change"))
        );
        assert_eq!(spec_change_path("adr", repo, "0001-x"), Some(repo.join("docs/adr/0001-x.md")));
        assert_eq!(spec_change_path("issue-only", repo, "x"), None);
        assert_eq!(spec_change_path("openspec", repo, "../escape"), None);
        assert_eq!(spec_change_path("openspec", repo, "a/b"), None);
        assert_eq!(spec_change_path("openspec", repo, ""), None);
    }
}
