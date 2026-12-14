//! **THE PLACEMENT FLOOR** — how many of this repository's calls and references
//! the production path places, by language, package and edge kind, and the
//! floor none of them may fall below
//! (docs/history/plan/2026-10-13-indexer-full-call-placement.md).
//!
//! Measured the way production places them, not a model of it: the files the
//! repository walk finds and its linguist marks keep, each package's project
//! compiled by its language's engine (`CompilerSessions::compile_packages`),
//! each file placed by `index_file` against that compile. A second harness that
//! re-implemented any of that would be a second measurement, and two numbers
//! that drift.
//!
//! A cell is (language, package, edge kind); `calls` are calls and macro
//! invocations, `references` reads, writes, constructions and type uses. A use
//! that is no edge (a local, a parameter, an anonymous function) is neither
//! placed nor missed — it was never an edge.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::compiler_session::{CompilerSessions, canonical};
use crate::index::{FileInput, Indexed, Mode, index_file};
use crate::lang::compiler::Compiled;
use crate::lang::{Source, TypeHomes};
use crate::repo::EntryClass;
use crate::resolve::{member_names_of, members_declared_by, returns_declared_by};
use crate::tell_file::TellFile;
use sensei_model::model::code_graph::facts::{FileFacts, RefKind, Resolution};

/// Nothing placed by a compiler engine may fall below this share.
const FLOOR: f64 = 0.90;

/// What the walk and ladder place with NO compile may not fall below this
/// share (#588). Ratcheted at measured-minus-margin: the imported-type
/// member rung landed at 49.16% over this repository (186,626 of 379,654),
/// and 47% keeps corpus-mix drift from failing the run while any real
/// regression fails loudly. Raised toward per-cell parity with the floor by
/// the later slices that close the receiver/ambiguity gap.
const PARSER_FLOOR: f64 = 0.47;

#[derive(Default)]
struct Cell {
    placed: u64,
    missed: BTreeMap<String, u64>,
}

impl Cell {
    fn missed(&self) -> u64 {
        self.missed.values().sum()
    }
    fn share(&self) -> f64 {
        let all = self.placed + self.missed();
        if all == 0 { 1.0 } else { self.placed as f64 / all as f64 }
    }
}

fn language_of(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, e)| e) {
        Some("rs") => "rust",
        Some("svelte") => "svelte",
        _ => "ts/js",
    }
}

fn edge_kind_of(kind: RefKind) -> Option<&'static str> {
    match kind {
        RefKind::Calls | RefKind::MacroInvokes => Some("calls"),
        RefKind::Reads | RefKind::Writes | RefKind::Constructs | RefKind::TypeUse => {
            Some("references")
        }
        // A mention is prose naming a symbol, not a code edge — excluded
        // from the calls/references measurement exactly as imports are.
        RefKind::Imports | RefKind::Mentions => None,
    }
}

#[tokio::test]
#[ignore = "compiles this repository with its real engines (rust-analyzer, the TypeScript \
            checker) — minutes; run nightly and before a release"]
async fn placement_never_falls_below_the_floor() {
    let repo = canonical(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."));
    let contents = crate::repo::scan(&repo, &[]).expect("the repository walks");
    let dirs = contents.entries.iter().filter_map(|e| e.rel_path.parent().map(Path::to_path_buf));
    let marks =
        sensei_model::fsutil::LinguistMarks::load(&repo, dirs).expect("the linguist marks read");

    // The files production indexes through a compiler: owned source, with an engine.
    let mut files = Vec::new();
    for entry in &contents.entries {
        let EntryClass::Source { language } = entry.class else { continue };
        let abs = repo.join(&entry.rel_path);
        let ext = abs.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
        if marks.classify(&abs).is_some()
            || sensei_model::fsutil::classify_unscannable(&abs, &ext).is_some()
        {
            continue;
        }
        let Some(engine) =
            crate::lang::adapter_for_ext(&format!(".{ext}")).and_then(|a| a.compiler())
        else {
            continue;
        };
        let Some((package_dir, _)) =
            crate::placement_on_disk::owning_manifest_on_disk(&abs, &repo, language)
        else {
            continue;
        };
        files.push((
            entry.rel_path.to_string_lossy().into_owned(),
            abs,
            language,
            engine,
            package_dir,
        ));
    }

    let sessions = CompilerSessions::new(&repo);
    let packages = files.iter().map(|(_, _, _, engine, dir)| (*engine, dir.clone())).collect();
    for (project, answer) in sessions.compile_packages(packages).await {
        if let Err(e) = answer {
            eprintln!("NOT COMPILED {}: {e}", project.display());
        }
    }

    // THE WORLD, production-faithful (#588): the worker hands every file the
    // repo-wide sets a completed pass established (`shared_world`); the floor
    // builds the same sets from a first walk over this corpus so the ladder
    // runs here as it runs in production. Without it every barrier rung —
    // member inventory, declared members, returns — declines and the parser
    // arm measures the file-local ladder only. Both arms share it; both
    // walks use unknown homes, so the set spellings match the minting they
    // are checked against on both sides.
    let mut walked: Vec<FileFacts> = Vec::new();
    let mut owned_packages: BTreeSet<String> = BTreeSet::new();
    for (rel, abs, language, _, _) in &files {
        let Some(placement) = crate::placement_on_disk::placement_on_disk(abs, &repo, *language)
        else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(abs) else { continue };
        let ext = abs.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
        let Some(adapter) = crate::lang::adapter_for_ext(&format!(".{ext}")) else { continue };
        let source = Source {
            package: &placement.package,
            module: &placement.module,
            path: rel,
            text: &text,
        };
        if let Ok(facts) = adapter.read(&source, &TypeHomes::unknown()) {
            walked.push(facts);
            owned_packages.insert(placement.package.clone());
        }
    }
    let refs: Vec<&FileFacts> = walked.iter().collect();
    let told = TellFile::of_repo(
        owned_packages,
        member_names_of(refs.iter().copied()),
        members_declared_by(refs.iter().copied()),
        returns_declared_by(refs.iter().copied()),
    );

    let mut cells: BTreeMap<(&'static str, String, &'static str), Cell> = BTreeMap::new();
    let mut pcells: BTreeMap<(&'static str, String, &'static str), Cell> = BTreeMap::new();
    for (rel, abs, language, engine, package_dir) in &files {
        let Some(placement) = crate::placement_on_disk::placement_on_disk(abs, &repo, *language)
        else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(abs) else { continue };
        let project = sessions.compiled_for(*engine, package_dir).await.ok();
        let path_in_project = project.as_ref().and_then(|p| {
            canonical(abs).strip_prefix(&p.root).ok().map(|p| p.to_string_lossy().into_owned())
        });
        let declarations = project.as_ref().map(|p| sessions.declarations(p));
        let compiled = match (&project, &path_in_project, &declarations) {
            (Some(p), Some(path), Some(d)) => {
                Some(Compiled { index: &p.index, path, declarations: d })
            }
            _ => None,
        };
        let indexed = index_file(FileInput {
            repo: &repo.to_string_lossy(),
            path: rel,
            mode: Mode::New,
            package: &placement.package,
            module: &placement.module,
            text: &text,
            world: &told.world(),
            compiled: compiled.as_ref().into(),
        });
        let Indexed::Read(facts) = indexed.indexed else { continue };
        for reference in &facts.references {
            let Some(kind) = edge_kind_of(reference.kind) else { continue };
            let cell =
                cells.entry((language_of(rel), placement.package.clone(), kind)).or_default();
            match &reference.target {
                Resolution::Resolved { .. } => cell.placed += 1,
                Resolution::Unresolved { reason, .. } => {
                    *cell.missed.entry(reason.as_label().to_string()).or_default() += 1
                }
            }
        }
        // THE PARSER ARM (#588): the same file with no compile — the walk
        // and ladder alone. In the same loop, so the two arms can never
        // drift apart in file set or world; parse costs milliseconds, so
        // the second read is not the budget (the compiles are).
        let uncompiled = index_file(FileInput {
            repo: &repo.to_string_lossy(),
            path: rel,
            mode: Mode::New,
            package: &placement.package,
            module: &placement.module,
            text: &text,
            world: &told.world(),
            compiled: crate::index::Compile::NotRun,
        });
        let Indexed::Read(pfacts) = uncompiled.indexed else { continue };
        for reference in &pfacts.references {
            let Some(kind) = edge_kind_of(reference.kind) else { continue };
            let cell =
                pcells.entry((language_of(rel), placement.package.clone(), kind)).or_default();
            match &reference.target {
                Resolution::Resolved { .. } => cell.placed += 1,
                Resolution::Unresolved { reason, .. } => {
                    *cell.missed.entry(reason.as_label().to_string()).or_default() += 1
                }
            }
        }
    }

    // The decomposition, every cell: the report the floor is read from.
    let mut by_language: BTreeMap<(&str, &str), Cell> = BTreeMap::new();
    println!(
        "{:<8} {:<30} {:<11} {:>8} {:>7} {:>8}  misses",
        "lang", "package", "kind", "placed", "missed", "share"
    );
    for ((language, package, kind), cell) in &cells {
        println!(
            "{language:<8} {package:<30} {kind:<11} {:>8} {:>7} {:>7.2}%  {:?}",
            cell.placed,
            cell.missed(),
            100.0 * cell.share(),
            cell.missed
        );
        let total = by_language.entry((language, kind)).or_default();
        total.placed += cell.placed;
        for (reason, n) in &cell.missed {
            *total.missed.entry(reason.clone()).or_default() += n;
        }
    }
    println!();
    for ((language, kind), cell) in &by_language {
        println!(
            "{language:<8} {kind:<11} {:>8} {:>7} {:>7.2}%  {:?}",
            cell.placed,
            cell.missed(),
            100.0 * cell.share(),
            cell.missed
        );
    }

    assert!(!cells.is_empty(), "the floor measured nothing — no file was placed");
    let below: Vec<_> = cells
        .iter()
        .filter(|(_, cell)| cell.share() < FLOOR)
        .map(|((language, package, kind), cell)| {
            format!("{language} {package} {kind}: {:.2}%", 100.0 * cell.share())
        })
        .collect();

    // The parser arm's report (#588): same cells, no compile. Reported
    // BEFORE either assert fires, so one red arm never hides the other.
    println!();
    println!("parser arm (no compile):");
    let mut pplaced = 0u64;
    let mut pmissed = 0u64;
    for ((language, package, kind), cell) in &pcells {
        println!(
            "{language:<8} {package:<30} {kind:<11} {:>8} {:>7} {:>7.2}%  {:?}",
            cell.placed,
            cell.missed(),
            100.0 * cell.share(),
            cell.missed
        );
        pplaced += cell.placed;
        pmissed += cell.missed();
    }
    let pshare = pplaced as f64 / (pplaced + pmissed).max(1) as f64;
    println!("parser arm TOTAL: {pplaced} placed, {pmissed} missed, {:.2}%", 100.0 * pshare);
    // Both verdicts always evaluate: one red arm must not hide the other's.
    let mut failures: Vec<String> = Vec::new();
    if !below.is_empty() {
        failures.push(format!("placement fell below {:.0}%: {below:#?}", 100.0 * FLOOR));
    }
    if pshare < PARSER_FLOOR {
        failures.push(format!(
            "parser-only placed {pshare:.2}%, below the {PARSER_FLOOR} floor — the ladder is gagged again"
        ));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
