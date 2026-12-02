//! The sensei model: the types every layer of the daemon shares, and the four
//! pure modules they are built on. It never touches the store, the network
//! as a client of its own, or the daemon above it — a crate boundary makes
//! that a compile error (architecture step 8).

pub mod canonical_json;
pub mod model;
pub mod paths;
pub mod runs;
pub mod util;
