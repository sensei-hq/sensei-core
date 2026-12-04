//! The sensei store: the one data layer. Every query the daemon and its workers
//! run is here (`check-sql-in-layer` holds that); nothing here names the daemon
//! above it (architecture step 9b). The app talks to the daemon, never to this.

pub mod pg_store;

/// #204: every test under `dirs` that opens the lane template with
/// `let Ok(..) = PgStore::connect_test().await else { return }` — passing, having
/// run nothing, when the connect fails. As `path:line`, relative to each dir's parent.
/// The store's tests and the daemon's (in sensei) each check their own tree with it.
#[cfg(any(test, feature = "test-support"))]
pub fn tests_skipping_a_failed_connect(dirs: &[&std::path::Path]) -> Vec<String> {
    fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                rust_files(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    // Spelled at runtime so this function's own text never matches itself.
    let opener = format!("{}::connect_test().await else", "PgStore");
    let mut skips = Vec::new();
    for dir in dirs {
        let mut files = Vec::new();
        rust_files(dir, &mut files);
        let base = dir.parent().unwrap_or(dir);
        for f in &files {
            let text =
                std::fs::read_to_string(f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
            for (i, line) in text.lines().enumerate() {
                if line.trim_start().starts_with("let Ok(") && line.contains(&opener) {
                    skips.push(format!(
                        "{}:{}",
                        f.strip_prefix(base).unwrap_or(f).display(),
                        i + 1
                    ));
                }
            }
        }
    }
    skips
}
