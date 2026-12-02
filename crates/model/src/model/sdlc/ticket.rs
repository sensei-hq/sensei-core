//! The ticket types the store reads and writes. The figures themselves are
//! computed in [`crate::sdlc::ticket`].

use crate::model::sdlc::signals::Signal;

/// One linked session's signals, and whether they reflect its current events
/// and catalogue (spec S6 "Derivation must be current").
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionSignals {
    pub current: bool,
    /// Derivation failed on these very events and catalogue: it will not be
    /// retried until they change, so the figures are not merely late (A9).
    pub failed: bool,
    pub signals: Vec<Signal>,
}
