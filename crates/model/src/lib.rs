//! The sensei model: the types every layer of the daemon shares, and the pure
//! modules they are built on, including the helpers the indexer reads source
//! with (`languages`, `classifiers`, `fsutil`, `ir`, `types`, `net::addr`).
//! It never touches the store or the daemon above it, and it is no network
//! client of its own; a crate boundary makes that a compile error
//! (architecture step 8).

pub mod canonical_json;
pub mod classifiers;
pub mod fsutil;
pub mod ir;
pub mod languages;
pub mod model;
pub mod net;
pub mod paths;
pub mod runs;
pub mod types;
pub mod util;
