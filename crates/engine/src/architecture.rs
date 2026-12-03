//! The daemon's DECLARED layering, and the guard that keeps the code to it.
//!
//! Calls are meant to run one way: model and pure logic at the bottom, then data
//! access, domain services, workers, the API, and the entry point. A module may
//! depend on its own layer and the ones below it, never above. The model, the
//! indexer, the transcript parsers, the relay core and the store (data access)
//! are crates of their own now, so a crate boundary holds those lines.
//!
//! Measured 2026-12-01 (`docs/analysis/2026-12-01-architecture-zones-and-layers.md`):
//! 190 of 1,415 production cross-module references point upward, and 30 of 69
//! modules form one dependency cycle. The guard below counts the upward
//! references and holds that number as a ceiling that only goes down, so the
//! tangle cannot grow while the moves that undo it land.
//!
//! The map is data, not a comment, so the Layers diagram can read the same one.
//! Until that diagram reads it, only the guard tests do.
#![cfg_attr(not(test), allow(dead_code))]

/// A layer, bottom first. Order is the rule: a dependency may point at the same
/// layer or a lower one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    /// Data shapes, pure logic and shared utilities: no store, no I/O beyond
    /// what a utility itself is for. The store sits between this and the
    /// domain, as its own crate (`sensei-store`), so no module here is in it.
    Model,
    /// Domain services built on the store.
    Domain,
    /// Background work: the task queue and the watcher.
    Workers,
}

/// Every top-level module of `senseid`, with its layer.
pub const LAYERS: &[(&str, Layer)] = &[
    // Model, pure logic and shared utilities.
    ("architecture", Layer::Model),
    ("code_tree", Layer::Model),
    ("cost", Layer::Model),
    ("engine_boot", Layer::Model),
    ("gateway_keys", Layer::Model),
    ("gateway_routers", Layer::Model),
    ("git_identity", Layer::Model),
    ("http", Layer::Model),
    ("insights", Layer::Model),
    ("instruments", Layer::Model),
    ("materialize", Layer::Model),
    ("maturity", Layer::Model),
    ("memory_slot", Layer::Model),
    ("model_provision", Layer::Model),
    ("net", Layer::Model),
    ("notifications", Layer::Model),
    ("observatory_home", Layer::Model),
    ("plan_graph", Layer::Model),
    ("planner", Layer::Model),
    ("ranking", Layer::Model),
    ("resolution", Layer::Model),
    ("review", Layer::Model),
    ("run_limits", Layer::Model),
    ("run_watchdog", Layer::Model),
    ("shutdown", Layer::Model),
    ("workspace_overview", Layer::Model),
    // The store.
    // Domain services.
    ("analysis", Layer::Domain),
    ("assistants", Layer::Domain),
    ("checker", Layer::Domain),
    ("code_read", Layer::Domain),
    ("collective", Layer::Domain),
    ("dojo", Layer::Domain),
    ("dojo_client", Layer::Domain),
    ("federation", Layer::Domain),
    ("gateway_setup", Layer::Domain),
    ("installer", Layer::Domain),
    ("relay_drivers", Layer::Domain),
    ("sdlc", Layer::Domain),
    ("toggles", Layer::Domain),
    ("tool_discovery", Layer::Domain),
    ("tracker", Layer::Domain),
    ("transcript", Layer::Domain),
    // Background work.
    ("tasks", Layer::Workers),
    ("watcher", Layer::Workers),
];

/// The layer `module` is declared in, if it is in the map.
pub fn layer_of(module: &str) -> Option<Layer> {
    LAYERS.iter().find(|(m, _)| *m == module).map(|(_, l)| *l)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    /// The top-level modules of `src/`, and every production `crate::<module>`
    /// reference between two of them, by (from, to). Test code is left out: a
    /// test may reach across layers to set up what it checks.
    fn production_references() -> (BTreeSet<String>, BTreeMap<(String, String), usize>) {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut modules = BTreeSet::new();
        for entry in std::fs::read_dir(&src).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            // The crate root is no module of its own.
            if name != "lib.rs" && name != "main.rs" {
                modules.insert(name.trim_end_matches(".rs").to_string());
            }
        }
        let test_only = test_only_files(&src);
        let reference = regex::Regex::new(r"\bcrate::([a-z_][a-z0-9_]*)").unwrap();
        let mut refs = BTreeMap::new();
        let mut stack = vec![src.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n != "tests") {
                        stack.push(path);
                    }
                    continue;
                }
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if !name.ends_with(".rs")
                    || name == "tests.rs"
                    || name.ends_with("_tests.rs")
                    || test_only.contains(&path)
                {
                    continue;
                }
                let rel = path.strip_prefix(&src).unwrap();
                let from = rel
                    .components()
                    .next()
                    .unwrap()
                    .as_os_str()
                    .to_string_lossy()
                    .trim_end_matches(".rs")
                    .to_string();
                let text = production_text(&std::fs::read_to_string(&path).unwrap());
                for cap in reference.captures_iter(&text) {
                    let to = cap[1].to_string();
                    if to != from && modules.contains(&to) {
                        *refs.entry((from.clone(), to)).or_insert(0) += 1;
                    }
                }
            }
        }
        (modules, refs)
    }

    /// A file's production half: everything before its first inline
    /// `#[cfg(test)] mod name {` block, with `//` comments removed.
    fn production_text(text: &str) -> String {
        let test_mod = regex::Regex::new(
            r"(?m)^#\[cfg\(test\)\]\s*\n\s*(pub(\(crate\))?\s+)?mod [a-z_][a-z0-9_]*\s*\{",
        )
        .unwrap();
        let mut text = text.to_string();
        if let Some(m) = test_mod.find(&text) {
            text.truncate(m.start());
        }
        regex::Regex::new(r"//[^\n]*").unwrap().replace_all(&text, "").into_owned()
    }

    /// The files under `src` that only a test build compiles: a module declared
    /// `#[cfg(test)] mod name;`, and everything beneath it.
    fn test_only_files(src: &std::path::Path) -> BTreeSet<std::path::PathBuf> {
        let declared = regex::Regex::new(
            r#"(?m)^#\[cfg\((?:test|any\(test, feature = "test-support"\))\)\]\s*\n\s*(pub(\(crate\))?\s+)?mod ([a-z_][a-z0-9_]*)\s*;"#,
        )
        .unwrap();
        let mut files = Vec::new();
        let mut stack = vec![src.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files.push(path);
                }
            }
        }
        let mut only = BTreeSet::new();
        for file in &files {
            let text = std::fs::read_to_string(file).unwrap();
            // A `mod.rs`, `main.rs` or `lib.rs` declares its children beside it;
            // `x.rs` declares them in `x/`.
            let stem = file.file_stem().unwrap().to_string_lossy();
            let parent = file.parent().unwrap();
            let dir = match stem.as_ref() {
                "mod" | "main" | "lib" => parent.to_path_buf(),
                _ => parent.join(stem.as_ref()),
            };
            for cap in declared.captures_iter(&text) {
                let name = &cap[3];
                let sub = dir.join(name);
                only.extend(
                    files
                        .iter()
                        .filter(|f| **f == dir.join(format!("{name}.rs")) || f.starts_with(&sub))
                        .cloned(),
                );
            }
        }
        only
    }

    /// A `#[cfg(test)] mod name;` declaration names a FILE; it is not the start
    /// of the declaring file's test code, and the production code after it
    /// counts.
    ///
    /// Breaking mutation: truncate at any `#[cfg(test)] mod`, body or not —
    /// `db/pg_store/mod.rs` then goes unmeasured past line 624.
    #[test]
    fn a_test_module_declaration_does_not_end_the_production_code() {
        let text = "use crate::a;\n#[cfg(test)]\nmod helpers;\nuse crate::b;\n#[cfg(test)]\nmod tests {\n    use crate::c;\n}\n";
        let kept = production_text(text);
        assert!(kept.contains("crate::b"), "code after a declaration is production: {kept:?}");
        assert!(!kept.contains("crate::c"), "an inline test module is not: {kept:?}");
    }

    /// A module only a test build compiles is test code wherever it lives —
    /// `tasks::test_support` builds an `AppState`, which is the API's, and that
    /// is no production dependency of the workers.
    ///
    /// Breaking mutation: return an empty set.
    #[test]
    fn a_module_declared_for_tests_only_is_test_code() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let only = test_only_files(&src);
        assert!(only.contains(&src.join("tasks/test_support.rs")), "{only:?}");
        assert!(only.contains(&src.join("tracker/model_tests.rs")), "{only:?}");
        assert!(!only.contains(&src.join("tasks/ticker.rs")), "{only:?}");
    }

    /// The groups of modules that reference each other in a cycle, by the
    /// production references: the strongly connected components with more than
    /// one module, each sorted, largest first.
    fn module_cycles(refs: &BTreeMap<(String, String), usize>) -> Vec<Vec<String>> {
        let mut next: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (from, to) in refs.keys() {
            next.entry(from).or_default().push(to);
            next.entry(to).or_default();
        }
        // Tarjan's algorithm, iterative so a deep module graph cannot overflow.
        let mut index: BTreeMap<&str, usize> = BTreeMap::new();
        let mut low: BTreeMap<&str, usize> = BTreeMap::new();
        let mut stack: Vec<&str> = Vec::new();
        let mut on_stack: BTreeSet<&str> = BTreeSet::new();
        let mut cycles = Vec::new();
        for &root in next.keys() {
            if index.contains_key(root) {
                continue;
            }
            let mut work: Vec<(&str, usize)> = vec![(root, 0)];
            while let Some(&mut (v, ref mut i)) = work.last_mut() {
                if *i == 0 && !index.contains_key(v) {
                    let n = index.len();
                    index.insert(v, n);
                    low.insert(v, n);
                    stack.push(v);
                    on_stack.insert(v);
                }
                if let Some(&w) = next[v].get(*i) {
                    *i += 1;
                    if !index.contains_key(w) {
                        work.push((w, 0));
                    } else if on_stack.contains(w) {
                        let l = low[v].min(index[w]);
                        low.insert(v, l);
                    }
                    continue;
                }
                work.pop();
                if let Some(&(parent, _)) = work.last() {
                    let l = low[parent].min(low[v]);
                    low.insert(parent, l);
                }
                if low[v] == index[v] {
                    let mut group = Vec::new();
                    while let Some(w) = stack.pop() {
                        on_stack.remove(w);
                        group.push(w.to_string());
                        if w == v {
                            break;
                        }
                    }
                    if group.len() > 1 {
                        group.sort();
                        cycles.push(group);
                    }
                }
            }
        }
        cycles.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
        cycles
    }

    /// The cycle finder finds a cycle, and only a cycle.
    ///
    /// Breaking mutation: report every component, single modules included.
    #[test]
    fn module_cycles_are_the_groups_that_reach_each_other() {
        let refs: BTreeMap<(String, String), usize> =
            [("a", "b"), ("b", "c"), ("c", "a"), ("c", "d"), ("e", "f"), ("f", "e")]
                .into_iter()
                .map(|(f, t)| ((f.to_string(), t.to_string()), 1))
                .collect();
        assert_eq!(module_cycles(&refs), vec![vec!["a", "b", "c"], vec!["e", "f"]]);
    }

    /// A RATCHET ON MODULE CYCLES: groups of modules that reference each other
    /// round a loop. Upward references are gone, so every remaining cycle is
    /// between modules of one layer; each is a pair that cannot be split into
    /// crates, and the tangle the layering work broke up was one of them.
    /// Measured 5 on 2026-12-01; it may only go down.
    ///
    /// Lowered 5 -> 4 on 2026-12-01: the script-name classifier moved from
    /// `classifiers::command_category` to `model::command_category`, breaking
    /// `classifiers` <-> `model`.
    ///
    /// Lowered 4 -> 3 on 2026-12-01: a tracker kind's capabilities and a
    /// sprint's session window moved to `model::tracker`, so `sdlc` no longer
    /// asks `tracker`, which builds on `sdlc`.
    ///
    /// Lowered 3 -> 2 on 2026-12-01: the bounded HTTP client moved from
    /// `federation` to `http`, and contribution anonymisation from `collective`
    /// to `model::collective`, breaking `collective`/`dojo`/`dojo_client`/
    /// `federation`.
    ///
    /// Lowered 2 -> 1 on 2026-12-02: `indexer`, `adapters` and `libraries` are
    /// the `sensei-indexer` crate, where their two-way pair is one crate's
    /// business. Left: `tasks`/`watcher`, both workers.
    ///
    /// Breaking mutation: reference `model` from `util`, which `model` uses.
    #[test]
    fn module_cycles_only_go_down() {
        const CEILING: usize = 1;
        let (_, refs) = production_references();
        let cycles = module_cycles(&refs);
        println!(
            "  module cycles: {} (ceiling {CEILING}, headroom {}); {cycles:?}",
            cycles.len(),
            CEILING as i64 - cycles.len() as i64
        );
        assert!(cycles.len() <= CEILING, "{} module cycles: {cycles:?}", cycles.len());
    }

    /// Step 8: the bottom layer's core — the model and the four modules it is
    /// built on — is the `sensei-model` crate, so nothing in it can reach up
    /// into the daemon: a crate boundary is a compile error where this file's
    /// other guards are a test.
    ///
    /// The pure helpers the indexer is built on (`languages`, `classifiers`,
    /// `fsutil`, `ir`, `types`, and `net`'s address rule) are here too, so the
    /// indexer can be a crate that sits on the model and nothing else of the
    /// daemon's.
    ///
    /// Breaking mutation: move `model` back under `senseid/src`.
    #[test]
    fn the_model_is_its_own_crate() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let crate_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../model/src");
        for module in [
            "model",
            "util",
            "paths",
            "runs",
            "canonical_json",
            "languages",
            "classifiers",
            "fsutil",
            "ir",
            "types",
            "net/addr",
            // Step 9: what the store reads below it, so it can be a crate.
            "agent_spawn",
            "corrections",
            "correlate",
            "git",
            "governance",
            "graph_facts",
            "model_insight",
            "pattern_effectiveness",
            "playbook",
            "qlty",
            "rework_hotspots",
            "secret_scan",
            "stance",
            "verdicts",
        ] {
            assert!(
                !src.join(module).exists() && !src.join(format!("{module}.rs")).exists(),
                "`{module}` is still a senseid module"
            );
            assert!(
                crate_src.join(module).exists() || crate_src.join(format!("{module}.rs")).exists(),
                "`{module}` is not in sensei-model"
            );
        }
    }

    /// Step 8: the indexer is its own crate, `sensei-indexer`, with the
    /// manifest adapters and the library readers it is built with. It sits on
    /// `sensei-model` and names nothing of the daemon: the worker that runs it
    /// (`tasks::code_index`) reads its inputs from the store and writes its
    /// results back. Before the cut this was a test over `crate::` references;
    /// the crate boundary makes it a compile error.
    ///
    /// Breaking mutation: move `indexer` back under `senseid/src`.
    #[test]
    fn the_indexer_is_its_own_crate() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let crate_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../indexer/src");
        for module in ["indexer", "adapters", "libraries"] {
            assert!(
                !src.join(module).exists() && !src.join(format!("{module}.rs")).exists(),
                "`{module}` is still a senseid module"
            );
        }
        for module in ["lang", "resolve.rs", "index.rs", "adapters", "libraries"] {
            assert!(crate_src.join(module).exists(), "`{module}` is not in sensei-indexer");
        }
    }

    /// Step 8: the assistant transcript parsers are their own crate,
    /// `sensei-transcript`, out of the model they sat in. They read an
    /// assistant's files and return turns; nothing in the model uses them, and
    /// the ingest that writes their output to the store stays the daemon's
    /// (`transcript`). The fixtures they are tested on live with them.
    ///
    /// Breaking mutation: move `transcript` back under `model/src/model`.
    #[test]
    fn the_transcript_parsers_are_their_own_crate() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        assert!(
            !crates.join("model/src/model/transcript").exists(),
            "the transcript parsers are still in sensei-model"
        );
        for path in
            ["transcript/src/lib.rs", "transcript/src/claude.rs", "transcript/tests/fixtures"]
        {
            assert!(crates.join(path).exists(), "`{path}` is not in sensei-transcript");
        }
    }

    /// Step 9: the relay's pure core is its own crate, `sensei-relay`, below the
    /// store that persists its runs and lanes.
    ///
    /// Breaking mutation: move `relay` back under `senseid/src`.
    #[test]
    fn the_relay_core_is_its_own_crate() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        assert!(
            !crates.join("senseid/src/relay").exists()
                && !crates.join("senseid/src/relay.rs").exists(),
            "`relay` is still a senseid module"
        );
        assert!(crates.join("relay/src/lib.rs").exists(), "`relay` is not in sensei-relay");
    }

    /// Relay spec S4: the relay add-on's store is its own crate,
    /// `sensei-relay-store`, standing on the host's store; the host's store names no
    /// relay. At the cut the crate leaves with the add-on, and the host keeps
    /// building because nothing in it ever named the crate.
    ///
    /// Breaking mutation: move `relay_janitor.rs` back into `sensei-store`.
    #[test]
    fn the_relay_store_is_its_own_crate() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        assert!(crates.join("relay-store/src/lib.rs").exists(), "`sensei-relay-store` is missing");
        for gone in ["store/src/pg_store/relay", "store/src/pg_store/relay_janitor.rs"] {
            assert!(!crates.join(gone).exists(), "`{gone}` is still in the host's store");
        }
        let manifest = std::fs::read_to_string(crates.join("store/Cargo.toml")).unwrap();
        assert!(
            !manifest.lines().any(|l| l.trim_start().starts_with("sensei-relay")),
            "the host's store depends on a relay crate"
        );
    }

    /// Relay leaves the shell (user, 2026-12-03): sensei-core, sensei and the
    /// dōjō work with relay gone; relay is built in its own repository after.
    /// No crate here is a relay crate, and none depends on one.
    ///
    /// Breaking mutation: add `sensei-relay = { path = "../relay" }` to any
    /// crate's manifest, or put `crates/relay` back in the workspace.
    #[test]
    fn no_crate_here_is_or_names_relay() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        for gone in ["relay", "relay-store", "relay-engine"] {
            assert!(!crates.join(gone).exists(), "`crates/{gone}` is still in the workspace");
        }
        let workspace = std::fs::read_to_string(crates.join("../Cargo.toml")).unwrap();
        assert!(!workspace.contains("crates/relay"), "the workspace lists a relay crate");
        let mut naming = Vec::new();
        for entry in std::fs::read_dir(&crates).unwrap() {
            let manifest = entry.unwrap().path().join("Cargo.toml");
            let Ok(text) = std::fs::read_to_string(&manifest) else { continue };
            if text.lines().any(|l| l.trim_start().starts_with("sensei-relay")) {
                naming.push(manifest.display().to_string());
            }
        }
        assert!(naming.is_empty(), "crates depending on a relay crate: {naming:?}");
    }

    /// Relay add-on S4b: the crew lane's workers (the event stream, the health
    /// sentinel, the janitor, the lease sweep) are `sensei-relay-engine`, which
    /// stands on the engine; the engine names neither them nor the relay store.
    ///
    /// Breaking mutation: move `tasks/relay_lease_sweep.rs` back into the engine.
    #[test]
    fn the_relay_crew_workers_are_their_own_crate() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        assert!(
            crates.join("relay-engine/src/lib.rs").exists(),
            "`sensei-relay-engine` is missing"
        );
        for gone in [
            "engine/src/relay_events.rs",
            "engine/src/tasks/relay_health.rs",
            "engine/src/tasks/relay_janitor.rs",
            "engine/src/tasks/relay_lease_sweep.rs",
        ] {
            assert!(!crates.join(gone).exists(), "`{gone}` is still in the engine");
        }
        let manifest = std::fs::read_to_string(crates.join("engine/Cargo.toml")).unwrap();
        assert!(
            !manifest.lines().any(|l| l.trim_start().starts_with("sensei-relay-store")),
            "the engine depends on the relay store"
        );
    }

    /// Step 9b: the store is its own crate, `sensei-store`. It names nothing of
    /// the daemon above it, tests included, and a crate boundary makes that a
    /// compile error. The store tests that drive the daemon live in
    /// `store_tests`.
    ///
    /// Breaking mutation: move `db` back under `senseid/src`.
    #[test]
    fn the_store_is_its_own_crate() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        assert!(
            !crates.join("senseid/src/db").exists() && !crates.join("senseid/src/db.rs").exists(),
            "`db` is still a senseid module"
        );
        for path in
            ["store/src/lib.rs", "store/src/pg_store/mod.rs", "store/src/pg_store/test_support.rs"]
        {
            assert!(crates.join(path).exists(), "`{path}` is not in sensei-store");
        }
    }

    /// Step 9c prep: the gateway's setup (init, config loading, the embedded
    /// engines, model provisioning) is no part of the HTTP API. The workers use
    /// it too, so it lives below them, in `gateway_setup`; the API keeps only
    /// its handlers.
    ///
    /// Breaking mutation: move `gateway_init.rs` back under `api/`.
    #[test]
    fn the_gateway_setup_is_below_the_api() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for gone in [
            "api/gateway_init.rs",
            "api/gateway_config_loader.rs",
            "api/gateway_embedded.rs",
            "api/model_provisioning.rs",
        ] {
            assert!(!src.join(gone).exists(), "`{gone}` is still in the API");
        }
        for here in ["init.rs", "config_loader.rs", "embedded.rs", "provisioning.rs"] {
            assert!(
                src.join("gateway_setup").join(here).exists(),
                "`gateway_setup/{here}` is missing"
            );
        }
    }

    /// Repo split: the core (`sensei-core`) builds without the public repo
    /// (`sensei`). The public crates depend on the core, so a core crate that
    /// names one — at any dependency kind — makes each repo need the other.
    /// What the core needs from below the installer (config, paths, the
    /// schema and its deploy, the toggle manifest, the compiler engines) is
    /// `sensei-foundation`, a core crate the installer stands on.
    ///
    /// Breaking mutation: give `sensei-store` a `sensei-bootstrap` dependency.
    #[test]
    fn the_core_names_nothing_public() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        const CORE: [&str; 11] = [
            "model",
            "indexer",
            "transcript",
            "transcript-formats",
            "relay",
            "store",
            "engine",
            "foundation",
            "logger",
            "dojo-protocol",
            "../database",
        ];
        const PUBLIC: [&str; 4] = ["sensei-bootstrap", "senseid", "sensei-cli", "sensei-mcp"];
        let mut found = BTreeSet::new();
        for core in CORE.iter().filter(|c| !c.starts_with("..")) {
            let manifest = crates.join(core).join("Cargo.toml");
            let text = std::fs::read_to_string(&manifest)
                .unwrap_or_else(|e| panic!("`crates/{core}/Cargo.toml`: {e}"));
            for line in text.lines().map(str::trim) {
                let name = line.split(['=', ' ', '.']).next().unwrap_or_default();
                if PUBLIC.contains(&name) {
                    found.insert(format!("{core} -> {name}"));
                }
            }
        }
        assert!(found.is_empty(), "core crates that depend on a public one: {found:?}");
        for module in [
            "config",
            "credentials",
            "database",
            "engines",
            "host",
            "pg_container",
            "process_util",
            "schema",
            "schema_select",
            "toggles",
            "util",
        ] {
            assert!(
                crates.join(format!("foundation/src/{module}.rs")).exists(),
                "`{module}` is not in sensei-foundation"
            );
            assert!(
                !crates.join(format!("bootstrap/src/{module}.rs")).exists(),
                "`{module}` is still in sensei-bootstrap"
            );
        }
    }

    /// Step 9c prep: nothing below the HTTP API names it, tests included. The
    /// engine crate's tests compile with it, so a test that needs an `AppState`
    /// or an API handler is the daemon's and lives beside the API.
    ///
    /// Breaking mutation: build an `AppState` in `tasks::test_support`.
    #[test]
    fn nothing_below_the_api_names_it_tests_included() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let reference = regex::Regex::new(r"\bcrate::api\b").unwrap();
        let comment = regex::Regex::new(r"//[^\n]*").unwrap();
        let above = ["api", "main.rs", "store_tests", "architecture.rs"];
        let mut found = BTreeSet::new();
        let mut stack = vec![src.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let rel = path.strip_prefix(&src).unwrap().to_string_lossy().into_owned();
                if above.iter().any(|a| rel == *a || rel.starts_with(&format!("{a}/"))) {
                    continue;
                }
                if path.is_dir() {
                    stack.push(path);
                } else if rel.ends_with(".rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    if reference.is_match(&comment.replace_all(&text, "")) {
                        found.insert(rel);
                    }
                }
            }
        }
        assert!(found.is_empty(), "these name the API from below it: {found:?}");
    }

    /// Every module is placed, so a new one is put in a layer on purpose. A
    /// module only a test build compiles (`#[cfg(test)] mod store_tests;`) is
    /// test code, and test code is in no layer.
    ///
    /// Breaking mutation: let an unmapped module through.
    #[test]
    fn every_module_has_a_declared_layer() {
        let (modules, _) = production_references();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let test_only = test_only_files(&src);
        let modules: BTreeSet<String> = modules
            .into_iter()
            .filter(|m| {
                !test_only.contains(&src.join(m).join("mod.rs"))
                    && !test_only.contains(&src.join(format!("{m}.rs")))
            })
            .collect();
        let missing: Vec<&String> = modules.iter().filter(|m| layer_of(m).is_none()).collect();
        assert!(missing.is_empty(), "place these modules in `architecture::LAYERS`: {missing:?}");
        let stale: Vec<&str> =
            LAYERS.iter().map(|(m, _)| *m).filter(|m| !modules.contains(*m)).collect();
        assert!(stale.is_empty(), "the map names modules that no longer exist: {stale:?}");
    }

    /// NO UPWARD DEPENDENCIES: no production reference from a module to one in
    /// a higher layer. It began as a ratchet — measured 190 on 2026-12-01 and
    /// lowered with each move, as recorded below — and reached zero the same
    /// day, so it is now a rule: a call goes down the layers or it does not
    /// compile past this test.
    ///
    /// Lowered 190 -> 156 on 2026-12-01: the pure helpers of `api::util`
    /// (`json_uuid`, `require_secure_url`, `require_member_of`,
    /// `parse_enum_field`) moved to `util`, clearing 34 references into the API.
    ///
    /// Lowered 156 -> 142 on 2026-12-01: pure file, git, scan and library
    /// helpers left `tasks` for `fsutil`, `git`, `indexer::scan_logic`,
    /// `libraries` and `adapters`, clearing 14 references into the workers.
    ///
    /// Lowered 142 -> 139 on 2026-12-01: ten modules declared Domain use nothing
    /// at or above the store (`qlty`, `agent_spawn`, `planner`, `review`, …), so
    /// they are placed in Model, where the store may use them.
    ///
    /// Lowered 139 -> 130 on 2026-12-01: `sdlc`'s pure half (classify,
    /// framework, signals, settings, and the ticket and replay types the store
    /// names) moved to `model::sdlc`.
    ///
    /// Lowered 130 -> 119 on 2026-12-01: `tracker`'s pure half (the board,
    /// task, link and adapter-contract types, and the pure helper files) moved
    /// to `model::tracker`.
    ///
    /// Lowered 119 -> 106 on 2026-12-01: the assistant catalogue (names, tool
    /// installs, word usage) moved from `assistants` to `model::catalogue`.
    ///
    /// Lowered 106 -> 93 on 2026-12-01: `transcript`'s pure half (turn,
    /// message and session types, the per-assistant parsers, their source
    /// paths) and the prompt-intent types moved to `model::transcript`.
    ///
    /// Lowered 93 -> 88 on 2026-12-01: the code graph's model (`facts`, `fqn`)
    /// moved from `indexer` to `model::code_graph`.
    ///
    /// Lowered 88 -> 83 on 2026-12-01: `analysis`'s pure half (`layering`,
    /// `doc_drift`, `neighbourhood`, and the insight-copy types of
    /// `narration_cache`) moved to `model::analysis`.
    ///
    /// Lowered 83 -> 79 on 2026-12-01: the dōjō inbox's row and item types and
    /// its pure ordering moved from `collective::inbox` to
    /// `model::collective::inbox`.
    ///
    /// Lowered 79 -> 75 on 2026-12-01: the dōjō's attribution scrubber and run
    /// gate (both store-free) and delivery's push-mark state moved to
    /// `model::dojo`.
    ///
    /// Lowered 75 -> 72 on 2026-12-01: `libraries`' docs-route choice, semver
    /// parsing and the registry URL type moved to `model::libraries`.
    ///
    /// Lowered 72 -> 66 on 2026-12-01: the task schedule rules and the
    /// watchdog's log prefix moved from `tasks` to `model::task`, and the
    /// tool-signal derivation from `api::handlers` to `model::tool_signals`.
    ///
    /// Lowered 66 -> 65 on 2026-12-01: the session usage types moved from
    /// `tracker::usage` to `model::tracker::usage`.
    ///
    /// Lowered 65 -> 64 on 2026-12-01: the store's delivery token counts due
    /// tickets and no longer asks the tracker registry whether they will be
    /// read; `dojo::delivery::pending_tickets` applies that rule.
    ///
    /// Lowered 64 -> 59 on 2026-12-01: code-read provenance moved to
    /// `model::code_read`, the git-history walk from `indexer` to `git::history`,
    /// MCP source naming to `model::mcp`, and the command-preference match to
    /// `classifiers`.
    ///
    /// Lowered 59 -> 56 on 2026-12-01: the store's two indexer helpers moved
    /// down: Rust's receiver-type grammar to `languages::rust_receiver`, and the
    /// stated-return-type rule to `model::code_graph::fqn`.
    ///
    /// Lowered 56 -> 53 on 2026-12-01: each language adapter's name and
    /// extensions are a `model::code_graph::adapters::Descriptor`, so
    /// `languages` and `classifiers` read the descriptors, not the indexer.
    ///
    /// Lowered 53 -> 52 on 2026-12-01: workspace-member detection, a fold over
    /// the manifest adapters, moved from `config::detector` to
    /// `adapters::manifest`.
    ///
    /// Lowered 52 -> 44 on 2026-12-01: the state-event types moved from
    /// `api::events` to `model::events`, so workers, relay and assistants name
    /// the events without naming the API.
    ///
    /// Lowered 44 -> 40 on 2026-12-01: the memory-generalisation contract
    /// (prompts, request, reply parsing) moved from `api::handlers::knowledge`
    /// to `model::collective::generalise`.
    ///
    /// Lowered 40 -> 36 on 2026-12-01: MCP config discovery and the MCP probe
    /// moved from `tasks` into `tool_discovery`, the domain that uses them.
    ///
    /// Lowered 36 -> 26 on 2026-12-01: the transcript task handlers (backfill
    /// dispatch, per-unit ingest, the wave barrier, watch sync) moved from
    /// `transcript` into `tasks::handlers::transcript`; `TranscriptGranularity`
    /// moved to `model::transcript`.
    ///
    /// Lowered 26 -> 23 on 2026-12-01: the tracker-discovery task entry points
    /// (the ingest hook and the `TrackerDiscover` handler) moved from
    /// `tracker::discover` into `tasks::handlers::tracker_discover`.
    ///
    /// Lowered 23 -> 20 on 2026-12-01: the index report (what the queue and the
    /// watcher still owe a code read) moved from `code_read::report` to
    /// `tasks::index_report`; `WatchState` moved to `model::code_read`.
    ///
    /// Lowered 20 -> 18 on 2026-12-01: the federation pull loop moved from
    /// `federation` to `tasks::federation_pull`, and `DriveConfig` from the
    /// advance-run handler down into `relay_drivers`, which consumes it.
    ///
    /// Lowered 18 -> 17 on 2026-12-01: the progress event types (`TaskEvent`,
    /// `StageEvents`, `Stage`, `RepoProgress`) moved to `model::task::progress`;
    /// `tasks::progress` keeps the wave-history writes.
    ///
    /// Lowered 17 -> 16 on 2026-12-01: the repo metadata readers (README
    /// frontmatter, icons, summary) moved from `tasks::processors::metadata` to
    /// `adapters::metadata`, and `resolve_workspace` from the repo-scan handler
    /// to `indexer::workspace`, where the pipeline calls it.
    ///
    /// Lowered 16 -> 11 on 2026-12-01: the ticket routes moved from
    /// `targets::http` to `api::handlers::tickets` (the `targets` module held
    /// nothing else and is gone), and the toggles `effective` route to
    /// `api::handlers::toggles`.
    ///
    /// Lowered 11 -> 9 on 2026-12-01: a persona's live session (refresh,
    /// rotation, clear-on-rejection, `AuthError`) moved from the auth handlers
    /// to `dojo_client::live_session`, where the dōjō client and the sync
    /// cycle take their bearer from.
    ///
    /// Lowered 9 -> 3 on 2026-12-01 by a measurement fix, not a move: a module
    /// declared `#[cfg(test)] mod name;` is test code (`tasks::test_support`
    /// held six references to the API it builds an `AppState` from), and such a
    /// declaration no longer truncates the declaring file — which had left
    /// `db/pg_store/mod.rs` and `indexer/mod.rs` unmeasured past it. Those added
    /// none.
    ///
    /// Lowered 3 -> 2 on 2026-12-01: dropping a root from the live watcher
    /// moved from the workspace handlers to `watcher::root_watcher`, so the
    /// scan handler no longer calls into the API to do it.
    ///
    /// Lowered 2 -> 1 on 2026-12-01: the relay stream's row reads moved out of
    /// `relay` (Model) into the new domain module `relay_events`.
    ///
    /// Lowered 1 -> 0 on 2026-12-01: `TaskContext` carries the capabilities a
    /// handler uses (the store, the gateway, the event channel, the tracker
    /// runtime) instead of the API's `AppState`. Nothing references upward,
    /// and the ceiling became the rule above.
    ///
    /// Breaking mutation: add a `crate::api::…` reference to a task handler.
    #[test]
    fn upward_references_only_go_down() {
        let (_, refs) = production_references();
        let mut upward = 0;
        let mut by_pair: BTreeMap<(Layer, Layer), usize> = BTreeMap::new();
        for ((from, to), n) in &refs {
            let (Some(lf), Some(lt)) = (layer_of(from), layer_of(to)) else { continue };
            if lt > lf {
                upward += n;
                *by_pair.entry((lf, lt)).or_insert(0) += n;
            }
        }
        println!("  upward references: {upward}; {by_pair:?}");
        assert_eq!(upward, 0, "a reference goes up a layer: {by_pair:?}");
    }
}
