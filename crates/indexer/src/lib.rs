//! The sensei indexer: reads a checkout and returns its code graph as facts.
//!
//! It parses source, resolves references (asking a language's own compiler
//! where one is declared), reads manifests (`adapters`) and libraries
//! (`libraries`), and hands back data. It never touches the store: the
//! daemon's worker (`tasks::code_index`) reads its inputs from the database
//! and writes its results back (architecture step 8). It sits on
//! `sensei-model` and nothing else of the daemon's.

pub mod adapters;
pub mod libraries;

pub mod compiler_session;
pub mod cross_repo;
pub mod doc_indexer;
pub mod index;
pub mod lib_indexer;
pub mod llms_indexer;
pub mod placement;
pub mod placement_on_disk;

// ── the indexer (docs/design/indexer.md, docs/spec/indexer/README.md) ───────
// WIRED, for the languages in `lang::PRODUCTION_LANGUAGES` and no others.
// `tasks::handlers::process_file` dispatches on that one list: a language on it
// goes through `tasks::code_index::pipeline::index_and_persist`, and everything else still falls to
// the legacy indexer under `sensei_model::languages`. Rust is cut over; the rest are
// not.
//
// This note used to read "deliberately without a caller … until the rust
// cutover at stage 10". That cutover has happened, so the note outlived the
// state it described. The invariant it was protecting is still real and is now
// enforced by the dispatch rather than by absence: two producers mint different
// fqns (`languages/fqn.rs` against `indexer/fqn.rs`), so exactly one of them
// owns any given language, and flipping one is a single commit with deleting
// `languages/<that language>.rs`.
pub mod dbd_import;
pub mod impact;
pub mod incremental;
pub mod lang;
pub mod phases;
/// How good the produced graph is, measured over real source — §6's criteria
/// and R8 in `acceptance`, lost-edge reachability in `reachability`.
///
/// Test-only (and `test-support`, for the daemon's tests) because these ARE
/// test-runner tools. What they are NOT is a
/// comparison: "does this agree with the producer being replaced" is a
/// transition question, and answering it set the agenda for work whose actual
/// goal is an accurate call and reference graph. Thresholds, not comparisons
/// (§6's first line) — a graph is judged against what a reader needs from it.
#[cfg(any(test, feature = "test-support"))]
pub mod quality;
pub mod repo;
pub mod resolve;
pub mod scan_logic;
pub mod scan_repo;
pub mod search;
pub mod structure;
pub mod tell_file;

#[cfg(test)]
mod code_graph_tests;

/// Every guarded source file, as `(path relative to its root, body)`.
///
/// Several of this indexer's rules are properties of the CODE rather than of
/// any value it computes — "no fqn is built by string formatting outside
/// `fqn.rs`", "no `Option` stands in for a resolution". Those are only checkable
/// by reading the source, and more than one test file checks one, so the reader
/// lives here instead of being copied into each.
///
/// Scoped to the files listed below rather than to everything under
/// `src/indexer/`, because the LEGACY modules that share this directory are not
/// this indexer's to constrain: `doc_indexer.rs` and its neighbours parse
/// markdown, where the fqn separator is a plausible bullet character, and an
/// edit there must not be able to turn a guard red.
#[cfg(any(test, feature = "test-support"))]
pub fn guard_sources() -> Vec<(String, String)> {
    /// Files, and directories whose whole contents this indexer owns. Adding a
    /// module outside these is a deliberate act that has to be recorded here.
    ///
    /// `index.rs` is the DRIVER, and it is on this list because every guard
    /// below is a rule ABOUT it: spec stage 11 §3 S1 says the driver never
    /// names a language, and the guard that checks that iterates this list.
    /// While the driver was absent from it, that guard — and the fqn-separator,
    /// `Option`-for-a-resolution, defaulted-value, collapsed-spelling and
    /// failed-read guards — read every file except the one the requirement is
    /// about. Six greens over a module none of them opened.
    ///
    /// `quality/` stays off: both modules in it are `#[cfg(test)]` harnesses,
    /// so `outside_tests` would hand every guard an empty string.
    const OWNED: &[&str] = &[
        "facts.rs",
        "fqn.rs",
        "impact.rs",
        "index.rs",
        "persist.rs",
        "reconcile.rs",
        "resolve.rs",
        "lang",
    ];

    // The code-graph model (`facts.rs`, `fqn.rs`) lives in the `sensei-model`
    // crate, below the indexer, and the writes of what it produces (`persist.rs`,
    // `reconcile.rs`) in the worker that runs it (`tasks::code_index`). All four
    // are still this indexer's to constrain.
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let root_of = |name: &str| match name {
        "facts.rs" | "fqn.rs" => crates.join("model/src/model/code_graph"),
        "persist.rs" | "reconcile.rs" => crates.join("engine/src/tasks/code_index"),
        _ => crates.join("indexer/src"),
    };
    let mut out = Vec::new();
    for (root, entry) in OWNED.iter().flat_map(|name| {
        walkdir::WalkDir::new(root_of(name).join(name)).into_iter().map(move |e| (root_of(name), e))
    }) {
        let entry = entry.expect("the guarded source tree must be readable");
        if entry.path().extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(&root)
            .expect("walkdir yields paths under the root it was given")
            .display()
            .to_string();
        let body = std::fs::read_to_string(entry.path())
            .unwrap_or_else(|e| panic!("cannot read {relative}: {e}"));
        out.push((relative, body));
    }
    for required in [
        "facts.rs",
        "fqn.rs",
        "impact.rs",
        "index.rs",
        "persist.rs",
        "reconcile.rs",
        "resolve.rs",
        "lang/mod.rs",
        "lang/common.rs",
        "lang/rust/mod.rs",
        "lang/rust/walk.rs",
        "lang/rust/types.rs",
        "lang/javascript.rs",
        "lang/svelte.rs",
    ] {
        assert!(
            out.iter().any(|(p, _)| p == required),
            "the guard did not find {required}, so it is not reading what it claims to guard"
        );
    }
    out
}

/// Every source file of this repo's own Rust, as `(absolute path, body)`.
///
/// This is the corpus the counting, histogram and order-independence tests run
/// over. A fixture proves the walk handles what the fixture's author thought of;
/// the corpus proves it handles what is there. It lives here rather than in one
/// language module's tests because both the walk and the ladder are measured
/// against the same files, and two readers would be two corpora.
#[cfg(any(test, feature = "test-support"))]
pub fn corpus_rust_sources() -> Vec<(String, String)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("the crate sits two levels below the workspace root")
        .join("crates");
    let mut out = Vec::new();
    for entry in walkdir::WalkDir::new(&root).into_iter().filter_entry(|e| {
        e.file_name() != "target" && !e.file_name().to_string_lossy().starts_with('.')
    }) {
        let entry = entry.expect("the workspace source tree must be readable");
        if entry.path().extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let body = std::fs::read_to_string(entry.path())
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", entry.path().display()));
        out.push((entry.path().display().to_string(), body));
    }
    assert!(out.len() > 100, "the corpus is this repo's rust; {} files is not it", out.len());
    // Alphabetical, so a test that reverses it is reversing a known order rather
    // than one the filesystem chose.
    out.sort_by(|(a, _), (b, _)| a.cmp(b));
    out
}

/// Every JavaScript, TypeScript and Svelte source file of this repo's own front
/// ends, as `(path relative to the workspace root, body)`.
///
/// The sibling of [`corpus_rust_sources`], and it exists for the same reason: a
/// fixture proves the walk handles what the fixture's author thought of, and
/// the corpus proves it handles what is there. `app/` and `dojo/` are two real
/// SvelteKit applications, which is a harder corpus than anything a test would
/// write. (The website was a third until it moved to its own repository.)
///
/// `node_modules` and build output are excluded, and so is everything
/// generated: `.svelte-kit` holds code nobody wrote, so a defect found in it is
/// a defect in a generator rather than in this reader.
///
/// The front ends live in other repositories (sensei's `app/`, the dōjō's
/// `dojo/`) once the core stands alone: `SENSEI_FRONT_ENDS` names them there.
#[cfg(any(test, feature = "test-support"))]
fn corpus_web_sources() -> Vec<(String, String)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("the crate sits two levels below the workspace root");
    let named = std::env::var("SENSEI_FRONT_ENDS").ok();
    let dirs = front_end_dirs(named.as_deref(), root).unwrap_or_else(|e| panic!("{e}"));
    let mut out = Vec::new();
    for dir in &dirs {
        // Relative to the front end's parent, so each keeps its directory name
        // (`app/…`, `dojo/…`): one package per front end.
        let parent = dir.parent().unwrap_or(dir);
        let top = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_else(|| panic!("SENSEI_FRONT_ENDS: {} names no directory", dir.display()));
        out.extend(web_sources_under(parent, &[top], 0));
    }
    assert!(out.len() >= 200, "expected at least 200 files under {dirs:?}, found {}", out.len());
    out.sort_by(|(a, _), (b, _)| a.cmp(b));
    out
}

/// The front ends the web corpus reads: `named` (`SENSEI_FRONT_ENDS`, colon-
/// separated directories) when set, else this checkout's `app/` and `dojo/`.
/// Neither is an error, never an empty corpus.
#[cfg(any(test, feature = "test-support"))]
fn front_end_dirs(
    named: Option<&str>,
    root: &std::path::Path,
) -> Result<Vec<std::path::PathBuf>, String> {
    if let Some(list) = named.filter(|l| !l.trim().is_empty()) {
        return Ok(list
            .split(':')
            .filter(|d| !d.is_empty())
            .map(std::path::PathBuf::from)
            .collect());
    }
    let here: Vec<_> =
        ["app", "dojo"].iter().map(|d| root.join(d)).filter(|d| d.is_dir()).collect();
    if !here.is_empty() {
        return Ok(here);
    }
    // Post-split layout: core stands in its own checkout beside the
    // sensei and dojo checkouts, so the front ends are the siblings
    // (../sensei/app, ../dojo/dojo) the error below names.
    let sibling: Vec<_> = match root.parent() {
        Some(parent) => [parent.join("sensei").join("app"), parent.join("dojo").join("dojo")]
            .into_iter()
            .filter(|d| d.is_dir())
            .collect(),
        None => Vec::new(),
    };
    if !sibling.is_empty() {
        return Ok(sibling);
    }
    Err(format!(
        "no front ends in {} to read: set SENSEI_FRONT_ENDS to their directories \
         (e.g. ../sensei/app:../dojo/dojo)",
        root.display()
    ))
}

/// The same reader, pointed anywhere.
///
/// Split out so a check can run over a codebase NOBODY HERE WROTE. Our own
/// front ends were written alongside this indexer, so agreement with them is
/// weaker evidence than it looks — a grammar shape none of our authors happen
/// to use is a shape the reader has never been asked about. `SENSEI_CORPUS`
/// points this at somebody else's code.
#[cfg(any(test, feature = "test-support"))]
fn web_sources_under(root: &std::path::Path, tops: &[&str], least: usize) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for top in tops {
        // The SAME walker the scan and the fs-watcher use. A hand-written skip
        // list here was not merely duplication: it let 52 gitignored files —
        // an i18n compiler's generated messages — into the corpus, so every
        // number measured over it was a property of the developer's disk
        // rather than of the source tree.
        for entry in sensei_model::fsutil::build_walker(&root.join(top)).build() {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let claimed = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                matches!(e, "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "svelte")
            });
            if !claimed {
                continue;
            }
            // A file that will not read as UTF-8 is not source this walk can be
            // handed, and skipping it here is not a fallback: the caller of the
            // real pipeline never gets one either.
            let Ok(body) = std::fs::read_to_string(path) else { continue };
            let relative = path
                .strip_prefix(root)
                .expect("walkdir yields paths under the root it was given")
                .display()
                .to_string();
            out.push((relative, body));
        }
    }
    assert!(out.len() >= least, "expected at least {least} files, found {}", out.len());
    out.sort_by(|(a, _), (b, _)| a.cmp(b));
    out
}

/// The package a crate's manifest declares, which source spells with an
/// underscore where the manifest hyphenates it.
#[cfg(any(test, feature = "test-support"))]
pub fn package_of(path: &str) -> String {
    let mut dir = std::path::Path::new(path);
    while let Some(parent) = dir.parent() {
        let manifest = parent.join("Cargo.toml");
        if manifest.exists() {
            let body = std::fs::read_to_string(&manifest).expect("a manifest is readable");
            for line in body.lines() {
                if let Some(name) = line.strip_prefix("name = ") {
                    return name.trim().trim_matches('"').to_string();
                }
            }
        }
        dir = parent;
    }
    panic!("{path} sits under no manifest");
}

/// A corpus path made relative to the workspace root — the grain a real walk
/// produces and the grain `sensei.files` is keyed by.
///
/// [`corpus_rust_sources`] yields ABSOLUTE paths because [`package_of`] has to
/// find the nearest `Cargo.toml` on disk. A fixture that then hands those same
/// absolute strings to the persist path is not reproducing a scan: the walk
/// records a file relative to its folder, and a lookup resolves a leading `/`
/// against `folders.abs_path` instead.
#[cfg(any(test, feature = "test-support"))]
pub fn workspace_relative(path: &str) -> String {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("the crate sits two levels below the workspace root");
    std::path::Path::new(path)
        .strip_prefix(root)
        .map(|p| p.display().to_string())
        // Not a silent fallback: a path outside the workspace is not a corpus
        // path, and this is test-only code whose one caller reads the corpus.
        .unwrap_or_else(|_| panic!("{path} does not sit under {}", root.display()))
}

/// A file's package-relative module path, for a corpus path whose crate root
/// is not separately known.
///
/// The RULE lives in [`lang::rust::module_path`] and this only supplies the
/// missing argument: the crate root, recovered by splitting at `/src/`. That
/// split is a GUESS and is why this stays test-only — the corpus walks real
/// paths and the guess holds for them, while a production caller knows the
/// crate root for real (it found the manifest) and must pass it.
///
/// It used to reimplement the rule instead of delegating, which made two
/// spellings of a string that is a SEGMENT OF EVERY FQN a file declares.
#[cfg(any(test, feature = "test-support"))]
pub fn module_of(path: &str) -> String {
    // The crate root is found the way `package_of` finds it — by walking up for
    // the manifest — and NOT by splitting on `/src/`.
    //
    // The split looked equivalent and was not, for every file a package holds
    // OUTSIDE `src/`: `build.rs`, `tests/*.rs`, `examples/*.rs` are each their
    // own crate root, and the split returned an EMPTY module for all of them.
    // An empty module is the LIBRARY crate root's, so every declaration in
    // `tests/e2e_index.rs` minted the identity a declaration of the same name
    // in `src/lib.rs` mints — two files claiming one symbol (spec §2), which is
    // the break this string exists to prevent.
    //
    // MEASURED over this repository: 6 of 390 rust files, caught by the test
    // that pins this helper against `indexer::placement`, the production seam.
    let mut dir = std::path::Path::new(path);
    while let Some(parent) = dir.parent() {
        if parent.join("Cargo.toml").exists() {
            return lang::rust::module_path(path, &parent.to_string_lossy());
        }
        dir = parent;
    }
    String::new()
}

/// One Rust source, walked and then placed against the shared ladder — the two
/// steps the processor will run at cutover, so what a test is handed here is
/// what its subject will be handed then.
///
/// Here rather than in each test module because three of them need it, and the
/// two that had it had it character-for-character twice. A per-module copy is
/// how the walk step and the resolve step drift apart between subjects, and the
/// drift reads as a difference in the SUBJECT rather than in the fixture.
#[cfg(any(test, feature = "test-support"))]
pub fn walked_rust(
    module: &str,
    path: &str,
    text: &str,
) -> sensei_model::model::code_graph::facts::FileFacts {
    use std::collections::BTreeSet;

    use lang::{Source, rust};
    use resolve::{World, resolve};

    let facts =
        rust::read(&Source { package: "senseid", module, path, text }).expect("the fixture parses");
    let first_party: BTreeSet<String> = ["senseid".to_string()].into_iter().collect();
    resolve(
        facts,
        &rust::GRAMMAR,
        &World {
            first_party: &first_party,
            first_party_members: &BTreeSet::new(),
            declared_members: &BTreeSet::new(),
            returns: &std::collections::BTreeMap::new(),
            scanned: &BTreeSet::new(),
        },
    )
}

/// The part of a guarded source file that is NOT its test module.
///
/// A test may legitimately write an expected fqn as a string literal — that is
/// what an assertion IS — while production code may never build one. Splitting
/// here is what lets the guards below be strict about the second without
/// forbidding the first.
///
/// The split is on the ATTRIBUTE — the marker at the start of a line — and not
/// on the phrase anywhere in the file. MEASURED: `lang/rust.rs` carried
/// `#[cfg(test)]` inside a doc comment on line 304, so every guard cut the file
/// there and two thirds of the walk was never read. A vacuous guard is green,
/// which is why this is a rule and not a convenience.
#[cfg(any(test, feature = "test-support"))]
pub fn outside_tests(body: &str) -> &str {
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        if line.trim_start().starts_with("#[cfg(test)]") {
            return &body[..offset];
        }
        offset += line.len();
    }
    body
}

#[cfg(test)]
mod front_end_dirs_tests {
    use super::front_end_dirs;
    use std::path::{Path, PathBuf};

    #[test]
    fn the_front_ends_in_this_checkout_are_the_corpus() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("app")).unwrap();
        std::fs::create_dir(root.path().join("dojo")).unwrap();
        assert_eq!(
            front_end_dirs(None, root.path()).unwrap(),
            vec![root.path().join("app"), root.path().join("dojo")]
        );
    }

    #[test]
    fn sensei_front_ends_names_them_when_they_live_elsewhere() {
        let got = front_end_dirs(Some("/s/app:/d/dojo"), Path::new("/core")).unwrap();
        assert_eq!(got, vec![PathBuf::from("/s/app"), PathBuf::from("/d/dojo")]);
    }

    #[test]
    fn sibling_front_ends_of_the_split_layout_are_the_corpus() {
        // Post-split: core root is sensei-core/, the front ends live in
        // the sibling sensei/ and dojo/ checkouts under one parent.
        let base = tempfile::tempdir().unwrap();
        let core = base.path().join("sensei-core");
        std::fs::create_dir(&core).unwrap();
        let app = base.path().join("sensei").join("app");
        let dojo = base.path().join("dojo").join("dojo");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&dojo).unwrap();
        assert_eq!(front_end_dirs(None, &core).unwrap(), vec![app, dojo]);
    }

    #[test]
    fn with_neither_the_corpus_is_an_error_naming_the_variable() {
        let root = tempfile::tempdir().unwrap();
        let err = front_end_dirs(None, root.path()).unwrap_err();
        assert!(err.contains("SENSEI_FRONT_ENDS"), "{err}");
    }
}
