//! The fallback (coarse) driver (sensei-core#95): it knows only the
//! agent's last-activity timestamp — no session content — and answers
//! the honest coarse question: running, idle, or done?
//!
//! Honesty rules, each pinned:
//! - recency within the idle window (boundary INCLUSIVE) → Running;
//! - past the window, or no activity ever → Idle;
//! - a terminal agent state → Done regardless of recency;
//! - a future timestamp (clock skew) → Running, never a panic, never
//!   a negative-duration crash;
//! - Idle needs attention; Running and Done do not.

use chrono::{DateTime, Utc};
use dojo_protocol::runs::RunStatus;

use super::trait_def::{DriveCapability, DriveStepError, DriveStepOutcome, RunDriver};

/// The coarse status a fallback observation produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoarseStatus {
    Running,
    Idle,
    Done,
}

impl CoarseStatus {
    /// An idle relayed agent is waiting on nobody — it needs a human
    /// look, unlike a running or finished one.
    pub fn needs_attention(&self) -> bool {
        matches!(self, CoarseStatus::Idle)
    }
}

/// The pure coarse mapping: last activity + terminality + window + now
/// → honest status. `idle_after` is the window; the boundary is
/// inclusive (activity exactly `idle_after` old is still Running).
pub fn coarse_observe(
    last_activity: Option<DateTime<Utc>>,
    terminal: bool,
    idle_after: std::time::Duration,
    now: DateTime<Utc>,
) -> CoarseStatus {
    if terminal {
        return CoarseStatus::Done;
    }
    let Some(last) = last_activity else {
        return CoarseStatus::Idle;
    };
    let age = now.signed_duration_since(last);
    if age < chrono::Duration::zero() {
        // Clock skew: a future timestamp is activity "just now".
        return CoarseStatus::Running;
    }
    match chrono::Duration::from_std(idle_after) {
        Ok(window) if age <= window => CoarseStatus::Running,
        Ok(_) => CoarseStatus::Idle,
        // An unrepresentable window is a config defect; fail toward
        // Running (visible) rather than Idle (silent).
        Err(_) => CoarseStatus::Running,
    }
}

/// Map a run's status to its coarse terminality: Done/Failed are
/// terminal; everything else is still answerable by recency.
fn is_terminal(status: RunStatus) -> bool {
    status.is_terminal()
}

/// The fallback driver: coarse observation only, wrapping an optional
/// underlying tool name its id carries.
pub struct FallbackDriver {
    pub tool: Option<String>,
    /// Idle window for the coarse mapping.
    pub idle_after: std::time::Duration,
}

impl FallbackDriver {
    pub fn new(tool: Option<String>) -> Self {
        Self { tool, idle_after: std::time::Duration::from_secs(300) }
    }

    /// Observe one run coarsely: status terminality + last activity.
    pub fn observe_coarse(
        &self,
        status: RunStatus,
        last_activity: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> CoarseStatus {
        coarse_observe(last_activity, is_terminal(status), self.idle_after, now)
    }
}

impl RunDriver for FallbackDriver {
    fn id(&self) -> String {
        match &self.tool {
            Some(tool) => format!("fallback:{tool}"),
            None => "fallback".to_string(),
        }
    }

    fn capability(&self) -> DriveCapability {
        DriveCapability::Coarse
    }

    fn drive_step(&self) -> Result<DriveStepOutcome, DriveStepError> {
        Err(DriveStepError::Unsupported { reason: "observe coarse only — no drive surface" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 7, 17, 12, 0, 0).unwrap()
    }

    fn driver() -> FallbackDriver {
        FallbackDriver::new(None)
    }

    fn ago(secs: i64) -> DateTime<Utc> {
        now() - chrono::Duration::seconds(secs)
    }

    #[test]
    fn recent_activity_is_running() {
        assert_eq!(
            driver().observe_coarse(RunStatus::Running, Some(ago(10)), now()),
            CoarseStatus::Running
        );
    }

    #[test]
    fn stale_activity_is_idle() {
        assert_eq!(
            driver().observe_coarse(RunStatus::Running, Some(ago(3600)), now()),
            CoarseStatus::Idle
        );
    }

    #[test]
    fn no_activity_is_idle() {
        assert_eq!(driver().observe_coarse(RunStatus::Running, None, now()), CoarseStatus::Idle);
    }

    #[test]
    fn terminal_is_done_regardless_of_recency() {
        assert_eq!(
            driver().observe_coarse(RunStatus::Done, Some(ago(1)), now()),
            CoarseStatus::Done
        );
        assert_eq!(
            driver().observe_coarse(RunStatus::Failed, Some(ago(1)), now()),
            CoarseStatus::Done
        );
        assert_eq!(driver().observe_coarse(RunStatus::Done, None, now()), CoarseStatus::Done);
    }

    #[test]
    fn exact_boundary_is_running() {
        let boundary = now() - chrono::Duration::from_std(driver().idle_after).unwrap();
        assert_eq!(
            driver().observe_coarse(RunStatus::Running, Some(boundary), now()),
            CoarseStatus::Running,
            "the boundary is inclusive"
        );
    }

    #[test]
    fn just_past_boundary_is_idle() {
        let past = now()
            - chrono::Duration::from_std(driver().idle_after).unwrap()
            - chrono::Duration::seconds(1);
        assert_eq!(
            driver().observe_coarse(RunStatus::Running, Some(past), now()),
            CoarseStatus::Idle
        );
    }

    #[test]
    fn future_timestamp_is_running_not_panic() {
        let future = now() + chrono::Duration::days(30);
        assert_eq!(
            driver().observe_coarse(RunStatus::Running, Some(future), now()),
            CoarseStatus::Running
        );
    }

    #[test]
    fn now_exactly_is_running() {
        assert_eq!(
            driver().observe_coarse(RunStatus::Running, Some(now()), now()),
            CoarseStatus::Running
        );
    }

    #[test]
    fn huge_gap_is_idle() {
        assert_eq!(
            driver().observe_coarse(RunStatus::Running, Some(ago(31_536_000)), now()),
            CoarseStatus::Idle
        );
    }

    #[test]
    fn zero_idle_after_only_now_is_running() {
        let d = FallbackDriver { tool: None, idle_after: std::time::Duration::ZERO };
        assert_eq!(d.observe_coarse(RunStatus::Running, Some(now()), now()), CoarseStatus::Running);
    }

    #[test]
    fn coarse_maps_to_honest_relay_status() {
        // Every input class yields its honest answer — no input maps to
        // a status it did not earn.
        assert_eq!(
            coarse_observe(Some(now()), false, std::time::Duration::from_secs(60), now()),
            CoarseStatus::Running
        );
        assert_eq!(
            coarse_observe(Some(ago(120)), false, std::time::Duration::from_secs(60), now()),
            CoarseStatus::Idle
        );
        assert_eq!(
            coarse_observe(None, false, std::time::Duration::from_secs(60), now()),
            CoarseStatus::Idle
        );
        assert_eq!(
            coarse_observe(Some(now()), true, std::time::Duration::from_secs(60), now()),
            CoarseStatus::Done
        );
    }

    #[test]
    fn idle_relay_status_needs_attention() {
        assert!(CoarseStatus::Idle.needs_attention());
        assert!(!CoarseStatus::Running.needs_attention());
        assert!(!CoarseStatus::Done.needs_attention());
    }

    #[test]
    fn id_carries_underlying_tool() {
        let d = FallbackDriver::new(Some("aider".to_string()));
        assert_eq!(d.id(), "fallback:aider");
        assert!(d.id().contains("aider"));
    }

    #[test]
    fn bare_fallback_id_when_no_tool() {
        assert_eq!(FallbackDriver::new(None).id(), "fallback");
    }

    #[test]
    fn drive_step_is_unsupported_observe_coarse() {
        assert!(matches!(
            FallbackDriver::new(None).drive_step(),
            Err(DriveStepError::Unsupported { .. })
        ));
    }

    #[test]
    fn coarse_observe_runs_the_pure_core() {
        let d = driver();
        let at = Some(ago(10));
        assert_eq!(
            d.observe_coarse(RunStatus::Running, at, now()),
            coarse_observe(at, false, d.idle_after, now()),
            "the driver is the pure mapping + terminality, nothing else"
        );
    }
}
