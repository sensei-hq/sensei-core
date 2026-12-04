//! A run's status and a plan step's state: the host's own vocabulary for the runs it
//! records (`sensei.run_status`, `activity.runs`) and the plan graph it steps through.
//! An add-on that mirrors runs elsewhere maps from these; the host names no add-on.

use serde::{Deserialize, Serialize};

/// A run's status (`activity.runs.status`). Matches `sensei.run_status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Advancing.
    Running,
    /// Intentional pause (rate/weekly limit) — carries a resume time.
    Paused,
    /// No progress within the expected window — auto-diagnosed.
    Stalled,
    /// Unexpected death (distinct from `Failed`).
    Crashed,
    /// Waiting on a hard-block gate.
    Blocked,
    /// Terminal success.
    Done,
    /// Terminal failure verdict.
    Failed,
}

impl RunStatus {
    /// Every variant, in DDL declaration order.
    pub const ALL: [RunStatus; 7] = [
        RunStatus::Running,
        RunStatus::Paused,
        RunStatus::Stalled,
        RunStatus::Crashed,
        RunStatus::Blocked,
        RunStatus::Done,
        RunStatus::Failed,
    ];

    /// The `sensei.run_status` enum string. MUST match `run_status.ddl`.
    pub fn as_db_str(&self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Paused => "paused",
            RunStatus::Stalled => "stalled",
            RunStatus::Crashed => "crashed",
            RunStatus::Blocked => "blocked",
            RunStatus::Done => "done",
            RunStatus::Failed => "failed",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        RunStatus::ALL.into_iter().find(|v| v.as_db_str() == s)
    }

    /// Terminal states carry no further progress.
    pub fn is_terminal(&self) -> bool {
        matches!(self, RunStatus::Done | RunStatus::Failed)
    }

    /// States that need the human (drives the "needs you" band).
    pub fn needs_attention(&self) -> bool {
        matches!(self, RunStatus::Blocked | RunStatus::Stalled | RunStatus::Crashed)
    }
}

/// A plan step's state (a phase or, nested, a step). Matches `dojo.segment_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    Pending,
    Active,
    Done,
    Skipped,
    Failed,
    Blocked,
    NeedsReview,
}

impl StepState {
    pub const ALL: [StepState; 7] = [
        StepState::Pending,
        StepState::Active,
        StepState::Done,
        StepState::Skipped,
        StepState::Failed,
        StepState::Blocked,
        StepState::NeedsReview,
    ];

    /// MUST match `segment_state.ddl`.
    pub fn as_db_str(&self) -> &'static str {
        match self {
            StepState::Pending => "pending",
            StepState::Active => "active",
            StepState::Done => "done",
            StepState::Skipped => "skipped",
            StepState::Failed => "failed",
            StepState::Blocked => "blocked",
            StepState::NeedsReview => "needs_review",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        StepState::ALL.into_iter().find(|v| v.as_db_str() == s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_status_db_strings_match_ddl() {
        let expected = ["running", "paused", "stalled", "crashed", "blocked", "done", "failed"];
        let got: Vec<&str> = RunStatus::ALL.iter().map(|v| v.as_db_str()).collect();
        assert_eq!(got, expected);
        for v in RunStatus::ALL {
            assert_eq!(RunStatus::from_db_str(v.as_db_str()), Some(v));
            assert_eq!(serde_json::to_string(&v).unwrap(), format!("\"{}\"", v.as_db_str()));
        }
        assert_eq!(RunStatus::from_db_str("nope"), None);
    }

    #[test]
    fn run_status_helpers() {
        assert!(RunStatus::Done.is_terminal());
        assert!(RunStatus::Failed.is_terminal());
        assert!(!RunStatus::Running.is_terminal());
        assert!(RunStatus::Blocked.needs_attention());
        assert!(RunStatus::Stalled.needs_attention());
        assert!(RunStatus::Crashed.needs_attention());
        assert!(!RunStatus::Running.needs_attention());
        assert!(!RunStatus::Paused.needs_attention());
    }

    #[test]
    fn step_state_db_strings_match_ddl() {
        let expected =
            ["pending", "active", "done", "skipped", "failed", "blocked", "needs_review"];
        let got: Vec<&str> = StepState::ALL.iter().map(|v| v.as_db_str()).collect();
        assert_eq!(got, expected);
        for v in StepState::ALL {
            assert_eq!(StepState::from_db_str(v.as_db_str()), Some(v));
        }
    }
}
