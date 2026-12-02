//! Git fixtures for tests: a throwaway repository and commits pinned to a day.
//! Built for this crate's tests and, through `test-support`, the daemon's.

/// `git init` a fresh repo at `dir` with a local commit identity and signing
/// disabled — the shared bootstrap for the git-sourced churn fixtures. Panics on
/// any git failure so a broken fixture fails loud rather than silently producing
/// no churn.
pub fn git_init_repo(dir: &std::path::Path) {
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@sensei.test"][..],
        &["config", "user.name", "Sensei Test"][..],
        &["config", "commit.gpgsign", "false"][..],
    ] {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?} failed initializing the churn fixture repo");
    }
}

/// Commit `files` (name → content) into the repo at `dir` with the author AND
/// committer date pinned to `day` (`YYYY-MM-DD`), so `git log`'s committer-day
/// (`%cd --date=short` — the field churn buckets on) lands on `day`. Writes each
/// file, `git add -A`, then commits with `GIT_*_DATE` fixed to noon on `day`. Use
/// distinct content across commits so `--numstat` reflects real per-file line churn.
pub fn git_commit_on_day(dir: &std::path::Path, day: &str, files: &[(&str, &str)]) {
    for (name, content) in files {
        std::fs::write(dir.join(name), content).unwrap();
    }
    let add =
        std::process::Command::new("git").args(["add", "-A"]).current_dir(dir).status().unwrap();
    assert!(add.success(), "git add -A failed in the churn fixture repo");
    let stamp = format!("{day}T12:00:00");
    let ok = std::process::Command::new("git")
        .args(["commit", "-q", "-m", "churn fixture"])
        .current_dir(dir)
        .env("GIT_AUTHOR_DATE", &stamp)
        .env("GIT_COMMITTER_DATE", &stamp)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git commit failed in the churn fixture repo (day {day})");
}
