//! Regression test: the foundation build script must read the core checkout's
//! own git index even when the build runs inside a git hook (which exports
//! `GIT_DIR` / `GIT_INDEX_FILE` / `GIT_WORK_TREE` / … for the consumer's
//! worktree). Before the fix, `build.rs`'s `git()` inherited those variables,
//! listed no `database/` files, and panicked with "no schema files found".

use std::process::Command;

/// The workspace root: where `database/` and `.git` live.
fn core_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

/// `git`, outside whatever git environment this test runs under (a hook's).
fn clean_git() -> Command {
    let mut git = Command::new("git");
    for var in
        ["GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY"]
    {
        git.env_remove(var);
    }
    git
}

#[test]
fn build_reads_the_core_index_under_a_hook_environment() {
    // A second, empty repository stands in for the consumer's worktree.
    let tmp = tempfile::tempdir().expect("tempdir");
    let other = tmp.path().join("other");
    let status = clean_git().args(["init", "-q"]).arg(&other).status().expect("git init");
    assert!(status.success(), "git init failed");

    let other_git = other.join(".git");
    // Asked of git, as build.rs asks it: in a linked worktree `.git` is a
    // file and the index lives under the main checkout's .git/worktrees/.
    let core_index = clean_git()
        .current_dir(core_root())
        .args(["rev-parse", "--path-format=absolute", "--git-path", "index"])
        .output()
        .expect("git rev-parse");
    let core_index = String::from_utf8(core_index.stdout).expect("utf-8").trim().to_string();

    // Force a cold build of this crate and poison the git environment the way
    // a git hook does. `-vv` is load-bearing: it is the level at which cargo
    // prints build-script stdout, where `cargo:rerun-if-changed` appears.
    let out = Command::new("cargo")
        .args(["build", "-p", "sensei-foundation", "-vv"])
        .current_dir(core_root())
        .env("CARGO_TARGET_DIR", tmp.path().join("target"))
        .env("GIT_DIR", &other_git)
        .env("GIT_INDEX_FILE", other_git.join("index"))
        .env("GIT_WORK_TREE", &other)
        .env("GIT_OBJECT_DIRECTORY", other_git.join("objects"))
        .env("GIT_COMMON_DIR", &other_git)
        .output()
        .expect("run cargo build");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "build under a poisoned git env must succeed:\nstdout: {stdout}\nstderr: {stderr}"
    );
    let expected = format!("cargo:rerun-if-changed={core_index}");
    assert!(
        stdout.contains(&expected),
        "build must name the core's own index ({expected})\nstdout: {stdout}"
    );
    for line in stdout.lines().filter(|l| l.contains("cargo:rerun-if-changed=")) {
        assert!(
            !line.contains(&other.display().to_string()),
            "no rerun-if-changed line may name the poisoned repo: {line}"
        );
    }
}
