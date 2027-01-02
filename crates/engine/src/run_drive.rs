//! The pure drive-loop decisions (sensei-core#95): whether a tick acts
//! on a run, whether driving is enabled, the short label a run carries,
//! and how an agent run's ending maps to an outcome.
//!
//! Everything here is pure — no clock reads (callers pass `now`), no env
//! reads (callers pass the config value), no process spawning. The
//! scheduler side (reading runs, spawning drivers, writing events)
//! lives with the drivers (`run_drivers`);
//! this module is the decision core they all share.

use chrono::{DateTime, Duration, Utc};
use dojo_protocol::runs::RunStatus;

/// What one drive-loop tick does with a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveTick {
    /// The run is advancing: heartbeat it and log progress.
    Heartbeat,
    /// Nothing to do: paused, stalled (the watchdog owns it), blocked,
    /// crashed, or terminal runs are never driven forward by a tick.
    Noop,
}

/// Decide one tick from the run's status alone.
///
/// Only `Running` heartbeats. A `Stalled` run is a no-op HERE — recovery
/// is the watchdog's decision (`run_watchdog::assess_stalled`), never
/// the tick's, so the two never race over the same run.
pub fn drive_tick(status: RunStatus) -> DriveTick {
    match status {
        RunStatus::Running => DriveTick::Heartbeat,
        _ => DriveTick::Noop,
    }
}

/// Whether driving is enabled, from the raw config value.
///
/// Truthy spellings are the ones operators actually write — `1`, `true`,
/// `yes`, `on`, case-insensitive, whitespace-trimmed. Everything else
/// (including unset) is off: driving spawns agents, so the default must
/// fail closed.
pub fn drive_enabled(raw: Option<&str>) -> bool {
    match raw {
        Some(v) => matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        None => false,
    }
}

/// The longest short label a run carries.
pub const SHORT_LABEL_MAX: usize = 80;

/// A run's short label: the goal's first line, trimmed, bounded to
/// [`SHORT_LABEL_MAX`] chars (truncated on a char boundary).
pub fn short_label(goal: &str) -> String {
    let first = goal.lines().next().unwrap_or("").trim();
    if first.chars().count() <= SHORT_LABEL_MAX {
        first.to_string()
    } else {
        first.chars().take(SHORT_LABEL_MAX).collect()
    }
}

/// How an agent run's ending maps back onto the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    /// Clean exit, no limit: the run is done.
    Done,
    /// A usage limit was hit: pause until the resolved reset (+ jitter),
    /// or the default backoff when no reset parses.
    LimitPause { until: DateTime<Utc> },
    /// The agent timed out: the run stalled (the watchdog owns recovery).
    Stalled,
    /// Non-zero exit with no limit message: flag it for a human; the
    /// run is NOT terminal — the drive stays running so it can retry.
    Flagged,
}

/// Map one finished agent invocation to its outcome.
///
/// Precedence, strongest first:
/// 1. **Limit** — a detected limit message wins over EVERYTHING,
///    including a non-zero exit (the agent exits non-zero BECAUSE it
///    was limited; treating that as failure would lose the run).
/// 2. **Timeout** — a timed-out invocation stalled the run.
/// 3. **Clean exit** (`0`) — done.
/// 4. Anything else — flagged, never silently terminal.
pub fn map_outcome(
    output: &str,
    exit_code: Option<i32>,
    timed_out: bool,
    now: DateTime<Utc>,
    jitter: Duration,
    default_backoff: Duration,
) -> RunOutcome {
    if let Some(hit) = crate::run_limits::detect_limit(output, now) {
        let until = crate::run_limits::resolve_paused_until(&hit, now, jitter, default_backoff);
        return RunOutcome::LimitPause { until };
    }
    if timed_out {
        return RunOutcome::Stalled;
    }
    match exit_code {
        Some(0) => RunOutcome::Done,
        _ => RunOutcome::Flagged,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 7, 17, 10, 0, 0).unwrap()
    }

    #[test]
    fn running_run_heartbeats_and_logs() {
        assert_eq!(drive_tick(RunStatus::Running), DriveTick::Heartbeat);
    }

    #[test]
    fn paused_run_is_noop() {
        assert_eq!(drive_tick(RunStatus::Paused), DriveTick::Noop);
    }

    #[test]
    fn terminal_run_is_noop() {
        assert_eq!(drive_tick(RunStatus::Done), DriveTick::Noop);
        assert_eq!(drive_tick(RunStatus::Failed), DriveTick::Noop);
        assert_eq!(drive_tick(RunStatus::Crashed), DriveTick::Noop);
        assert_eq!(drive_tick(RunStatus::Blocked), DriveTick::Noop);
    }

    #[test]
    fn stalled_run_is_noop_watchdog_owns_it() {
        assert_eq!(
            drive_tick(RunStatus::Stalled),
            DriveTick::Noop,
            "recovery is the watchdog's call, never the tick's"
        );
    }

    #[test]
    fn drive_config_is_truthy_for_common_true_values() {
        for v in ["1", "true", "yes", "on", "TRUE", " Yes ", "ON"] {
            assert!(drive_enabled(Some(v)), "{v:?} must be truthy");
        }
        for v in ["0", "false", "no", "off", "", "2", "enabled"] {
            assert!(!drive_enabled(Some(v)), "{v:?} must be falsy (fail closed)");
        }
        assert!(!drive_enabled(None), "unset is off");
    }

    #[test]
    fn short_label_is_first_line_bounded() {
        assert_eq!(short_label("ship the thing\nwith details"), "ship the thing");
        assert_eq!(short_label("  padded goal  \nsecond line"), "padded goal");
        assert_eq!(short_label(""), "");
        let long = "x".repeat(200);
        let label = short_label(&long);
        assert_eq!(label.chars().count(), SHORT_LABEL_MAX);
    }

    const FIVE_DAY: &str =
        "Paused — you've hit your limit. Limits will reset at 11:29 AM · View usage";

    #[test]
    fn outcome_the_exact_five_day_run_string_is_a_limit_pause() {
        let out =
            map_outcome(FIVE_DAY, Some(0), false, now(), Duration::zero(), Duration::hours(1));
        assert!(matches!(out, RunOutcome::LimitPause { .. }), "{out:?}");
    }

    #[test]
    fn outcome_limit_supersedes_a_nonzero_exit() {
        let out =
            map_outcome(FIVE_DAY, Some(1), false, now(), Duration::zero(), Duration::hours(1));
        assert!(
            matches!(out, RunOutcome::LimitPause { .. }),
            "the limit wins over the non-zero exit it caused: {out:?}"
        );
    }

    #[test]
    fn outcome_limit_without_parseable_time_uses_default_backoff() {
        let out = map_outcome(
            "You've hit your limit — please retry later",
            Some(1),
            false,
            now(),
            Duration::zero(),
            Duration::hours(2),
        );
        assert_eq!(out, RunOutcome::LimitPause { until: now() + Duration::hours(2) });
    }

    #[test]
    fn outcome_clean_exit_no_limit_is_done() {
        let out =
            map_outcome("all green", Some(0), false, now(), Duration::zero(), Duration::hours(1));
        assert_eq!(out, RunOutcome::Done);
    }

    #[test]
    fn outcome_timeout_is_stalled() {
        let out =
            map_outcome("partial work", None, true, now(), Duration::zero(), Duration::hours(1));
        assert_eq!(out, RunOutcome::Stalled);
    }

    #[test]
    fn outcome_nonzero_exit_no_limit_is_flagged() {
        let out = map_outcome("boom", Some(3), false, now(), Duration::zero(), Duration::hours(1));
        assert_eq!(out, RunOutcome::Flagged);
        let out = map_outcome("boom", None, false, now(), Duration::zero(), Duration::hours(1));
        assert_eq!(out, RunOutcome::Flagged, "a missing exit code is flagged, never done");
    }
}
