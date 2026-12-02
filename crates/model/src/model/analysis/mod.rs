//! Analysis's pure half: the layering model, doc-drift mention parsing, the
//! call-neighbourhood walk, and the insight-copy types. The analyses that
//! read the store are in [`crate::analysis`].

pub mod doc_drift;
pub mod layering;
pub mod narration;
pub mod neighbourhood;
