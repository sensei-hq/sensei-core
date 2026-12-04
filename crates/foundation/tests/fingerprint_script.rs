//! `scripts/test-template-fingerprint.sh` (#142) hashes the core's own DDL tree,
//! wherever it is run from.
//!
//! The store's test harness runs it with the test's working directory. Once the
//! monorepo splits, a sensei (shell) crate's DB test runs from the sensei checkout,
//! which has no `database/`: a script that hashed the working directory's repository
//! printed the hash of nothing, never matched the template, and failed every shell
//! DB test. Unix only: the script is a shell script.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;

fn script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/test-template-fingerprint.sh")
}

fn fingerprint_from(cwd: &std::path::Path) -> String {
    let out = Command::new(script())
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .expect("run the fingerprint script");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn the_fingerprint_is_the_scripts_own_tree_from_any_working_directory() {
    let core = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let at_home = fingerprint_from(&core);

    // Another git repository, as a sensei checkout is to the core.
    let other = tempfile::tempdir().unwrap();
    // Without the hook's GIT_* variables, which would point it at the real repository.
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(other.path())
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .status()
        .unwrap();
    assert!(init.success());

    assert_eq!(fingerprint_from(other.path()), at_home);
}
