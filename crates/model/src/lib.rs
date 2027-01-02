//! The sensei model: the types every layer of the daemon shares, and the pure
//! modules they are built on, including the helpers the indexer reads source
//! with (`languages`, `classifiers`, `fsutil`, `ir`, `types`, `net::addr`).
//! It never touches the store or the daemon above it, and it is no network
//! client of its own; a crate boundary makes that a compile error
//! (architecture step 8).

pub mod agent_spawn;
pub mod canonical_json;
pub mod classifiers;
pub mod corrections;
pub mod correlate;
pub mod fsutil;
pub mod git;
pub mod governance;
pub mod graph_facts;
pub mod ir;
pub mod languages;
pub mod model;
pub mod model_insight;
pub mod net;
pub mod paths;
pub mod pattern_effectiveness;
pub mod playbook;
pub mod qlty;
pub mod rework_hotspots;
pub mod runs;
pub mod secret_scan;
pub mod skill_facets;
pub mod stance;
pub mod types;
pub mod util;
pub mod verdicts;
