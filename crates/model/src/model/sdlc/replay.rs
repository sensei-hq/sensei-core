//! A ticket's tracker history as the sprint replay reads it. The replay
//! itself is [`crate::sdlc::sprint_replay`].

/// What a history row changed (`sensei.tracked_change_field`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeField {
    Sprint,
    Status,
    Estimate,
}

/// One history row: sprint ids comma-separated, a status id, or points as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub field: ChangeField,
    pub at: i64,
    pub from: Option<String>,
    pub to: Option<String>,
}

/// A ticket as the replay needs it: its current state, and its history.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplayTask {
    pub created_at: Option<i64>,
    /// The sprints that list it now (their external ids).
    pub current_sprints: Vec<String>,
    pub current_category: Option<String>,
    pub current_points: Option<f64>,
    pub changes: Vec<Change>,
    /// From when its history is unread: `None` when read through its last update,
    /// `i64::MIN` when never read.
    pub history_gap_from: Option<i64>,
}
