//! The code graph's model: the facts the indexer records (languages, reasons,
//! observations, schema facts) and the fully-qualified names they key on.
//! Indexing itself is [`crate::indexer`].

pub mod adapters;
pub mod facts;
pub mod fqn;
