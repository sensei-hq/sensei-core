//! A run's status and a plan step's state: the host's own vocabulary for the runs it
//! records (`sensei.run_status`, `activity.runs`) and the plan graph it steps through.
//! An add-on that mirrors runs elsewhere maps from these; the host names no add-on.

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
        let expected = ["pending", "active", "done", "skipped", "failed", "blocked", "needs_review"];
        let got: Vec<&str> = StepState::ALL.iter().map(|v| v.as_db_str()).collect();
        assert_eq!(got, expected);
        for v in StepState::ALL {
            assert_eq!(StepState::from_db_str(v.as_db_str()), Some(v));
        }
    }
}
