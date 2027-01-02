//! Enabled-drive orchestration (sensei-core#95 S3): one run, one
//! driver, the guards in order, then events. Lives with the drivers
//! because it names them; `run_drive` keeps the pure decisions.

use chrono::{DateTime, Duration, Utc};
use dojo_protocol::runs::RunStatus;

use crate::run_drive::{DriveTick, RunOutcome, drive_tick, map_outcome, short_label};

/// The author's stance toward autonomous driving, as the drive reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorStance {
    /// Driving is allowed (the author opted in / no ask gate).
    AllowDrive,
    /// Ask-always is enforced: the drive blocks instead of spawning —
    /// a human answers first, every time.
    AskAlways,
}

/// What one drive needs to know about the run it would drive.
#[derive(Debug, Clone, Copy)]
pub struct DriveRun<'a> {
    pub status: RunStatus,
    pub goal: &'a str,
    /// The workspace the run belongs to; `None` means nowhere to drive.
    pub workspace: Option<uuid::Uuid>,
    pub stance: AuthorStance,
}

/// One observable thing a drive did. The scheduler turns these into
/// run events; tests assert on them directly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveEvent {
    FeatureStarted,
    FeatureDone,
    /// The agent hit a usage limit; resume at `until`.
    Paused {
        until: DateTime<Utc>,
    },
    /// Something needs a human; the run stays where it was (running
    /// runs stay running — flagging is not termination).
    Flagged {
        reason: String,
    },
    /// The author stance blocks driving until a human answers.
    Blocked {
        reason: String,
    },
}

/// Drive one step of one run: guards first (tick, stance, workspace,
/// goal — in that order, and a guard that trips never spawns), then
/// the driver's step, mapped through [`map_outcome`].
///
/// Fail-closed ordering is the point: an ask-always stance blocks even
/// a workspace-less run's flag, because "ask first" outranks "nothing
/// to do". Each guard emits exactly its own event and returns.
pub fn drive_once(
    driver: &dyn crate::relay_drivers::RunDriver,
    run: &DriveRun<'_>,
    now: DateTime<Utc>,
    jitter: Duration,
    default_backoff: Duration,
) -> Vec<DriveEvent> {
    use crate::relay_drivers::{DriveStepError, DriveStepOutcome};
    if drive_tick(run.status) != DriveTick::Heartbeat {
        return Vec::new();
    }
    if run.stance == AuthorStance::AskAlways {
        return vec![DriveEvent::Blocked {
            reason: "ask-always author stance — a human answers before driving".to_string(),
        }];
    }
    if run.workspace.is_none() {
        return vec![DriveEvent::Flagged {
            reason: "run has no workspace — nowhere to drive".to_string(),
        }];
    }
    if short_label(run.goal).is_empty() {
        return vec![DriveEvent::Flagged { reason: "run goal is empty".to_string() }];
    }
    let mut events = vec![DriveEvent::FeatureStarted];
    match driver.drive_step() {
        Ok(DriveStepOutcome::Completed { exit_code, output }) => {
            match map_outcome(&output, exit_code, false, now, jitter, default_backoff) {
                RunOutcome::Done => events.push(DriveEvent::FeatureDone),
                RunOutcome::LimitPause { until } => events.push(DriveEvent::Paused { until }),
                RunOutcome::Stalled => {
                    events.push(DriveEvent::Flagged { reason: "agent timed out".to_string() })
                }
                RunOutcome::Flagged => {
                    events.push(DriveEvent::Flagged { reason: "agent exited non-zero".to_string() })
                }
            }
        }
        Err(DriveStepError::SpawnError { message }) => {
            events.push(DriveEvent::Flagged { reason: format!("agent spawn failed: {message}") });
        }
        Err(DriveStepError::Unsupported { reason }) => {
            events.push(DriveEvent::Flagged { reason: format!("driver cannot drive: {reason}") });
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 7, 17, 10, 0, 0).unwrap()
    }

    const FIVE_DAY: &str =
        "Paused — you've hit your limit. Limits will reset at 11:29 AM · View usage";

    fn drive_run<'a>(goal: &'a str) -> DriveRun<'a> {
        DriveRun {
            status: RunStatus::Running,
            goal,
            workspace: Some(uuid::Uuid::from_u128(1)),
            stance: AuthorStance::AllowDrive,
        }
    }

    fn stub_driver() -> crate::relay_drivers::ClaudeDriver {
        crate::relay_drivers::ClaudeDriver::new(vec!["true".into()])
    }

    #[test]
    fn enabled_drive_with_stub_emits_feature_started_then_done() {
        let events = drive_once(
            &stub_driver(),
            &drive_run("ship the thing"),
            now(),
            Duration::zero(),
            Duration::hours(1),
        );
        assert_eq!(events, vec![DriveEvent::FeatureStarted, DriveEvent::FeatureDone]);
    }

    #[test]
    fn enabled_drive_blocked_by_ask_always_author_stance() {
        let mut run = drive_run("ship the thing");
        run.stance = AuthorStance::AskAlways;
        // Bogus cmd: if anything spawned, the event would be Flagged —
        // Blocked proves the guard fired before any spawn.
        let bogus = crate::relay_drivers::ClaudeDriver::new(vec!["sensei-bogus-xyz".into()]);
        let events = drive_once(&bogus, &run, now(), Duration::zero(), Duration::hours(1));
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], DriveEvent::Blocked { .. }), "{events:?}");
    }

    #[test]
    fn enabled_drive_without_project_flags_and_does_not_spawn() {
        let mut run = drive_run("ship the thing");
        run.workspace = None;
        let bogus = crate::relay_drivers::ClaudeDriver::new(vec!["sensei-bogus-xyz".into()]);
        let events = drive_once(&bogus, &run, now(), Duration::zero(), Duration::hours(1));
        assert_eq!(events.len(), 1, "no FeatureStarted — nothing spawned: {events:?}");
        assert!(matches!(events[0], DriveEvent::Flagged { .. }), "{events:?}");
    }

    #[test]
    fn enabled_drive_with_empty_goal_flags() {
        let events = drive_once(
            &stub_driver(),
            &drive_run("  \nsecond line only"),
            now(),
            Duration::zero(),
            Duration::hours(1),
        );
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], DriveEvent::Flagged { .. }), "{events:?}");
    }

    #[test]
    fn enabled_drive_nonzero_exit_flags_and_stays_running() {
        let failing = crate::relay_drivers::ClaudeDriver::new(vec![
            "sh".into(),
            "-c".into(),
            "exit 3".into(),
        ]);
        let events = drive_once(
            &failing,
            &drive_run("ship the thing"),
            now(),
            Duration::zero(),
            Duration::hours(1),
        );
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(events[0], DriveEvent::FeatureStarted);
        assert!(
            matches!(events[1], DriveEvent::Flagged { .. }),
            "flagged, never FeatureDone/terminal: {events:?}"
        );
    }

    #[test]
    fn limit_stub_script() {
        // The limit stub: an agent whose whole output is the limit line.
        let stub =
            crate::relay_drivers::ClaudeDriver::new(vec!["echo".into(), FIVE_DAY.to_string()]);
        let events = drive_once(
            &stub,
            &drive_run("ship the thing"),
            now(),
            Duration::zero(),
            Duration::hours(1),
        );
        assert_eq!(events[0], DriveEvent::FeatureStarted);
        assert!(matches!(events[1], DriveEvent::Paused { .. }), "{events:?}");
    }
}
