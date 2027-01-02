//! Target evaluation wiring (TG4, #114): readers measure, the pure
//! `target_eval` verdict decides, the store persists, `targets_sync`
//! pushes. Evaluation orchestration (subjects: change / ticket /
//! sprint) lands with the sensei-side wiring; readers are here.

pub mod projection;
pub mod readers;
