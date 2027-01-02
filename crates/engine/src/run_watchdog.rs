//! The pure run-watchdog decision.
//!
//! The scheduler ([`crate::tasks::watchdog_scheduler`]) reads each running run's
//! status and last agent progress and asks this module what to do; this module
//! is the pure decision, the scheduler is the DB-writing side.
//!
//! ```text
//!  running  ──(no agent progress in the window)──▶  stalled
//! ```
//!
//! A stall is noticed and surfaced. Resuming a stalled run means driving it, and
//! the drive is an add-on's (relay): nothing here flips a stalled run back to
//! running or gives up on it.
//!
//! Everything here is **pure + unit-testable** (no clock reads, no DB, no env):
//! `now`, the last progress and `cfg` are passed in.

use chrono::{DateTime, Utc};
use dojo_protocol::runs::RunStatus;

/// Watchdog tuning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchdogConfig {
    /// How long a run's **agent progress** may go untouched before a `running`
    /// run is a stall (Dev: "no update in 5 min"). Measured against the newest
    /// *progress* event (not housekeeping).
    pub progress_stale_after: std::time::Duration,
}

impl Default for WatchdogConfig {
    /// `progress_stale_after = 5 min`: the agent-stuck signal.
    fn default() -> Self {
        Self { progress_stale_after: std::time::Duration::from_secs(300) }
    }
}

/// What the watchdog should do with one run, decided purely from its status and
/// progress age. The scheduler turns it into the status change + `run_event`
/// (see [`crate::tasks::watchdog_scheduler`]).
#[derive(Debug, Clone, PartialEq)]
pub enum WatchdogAction {
    /// Progress fresh, or the status isn't one the watchdog acts on → no-op.
    Healthy,
    /// A `running` run with no agent progress in the window → mark `stalled`.
    Stall,
}

/// Whether an age is past a window. A negative/future age (clock skew) clamps to
/// fresh. A pathological (unrepresentable) window → fresh, so a bad config never
/// falsely stalls live runs.
fn is_stale(now: DateTime<Utc>, since: DateTime<Utc>, window: std::time::Duration) -> bool {
    match chrono::Duration::from_std(window) {
        Ok(w) => (now - since) > w,
        Err(_) => false,
    }
}

/// Decide what the watchdog should do with one run — pure and deterministic.
/// `last_progress` is the newest **agent-progress** event (or `started_at` when
/// the run has made none).
///
/// - `Running` + no progress within `cfg.progress_stale_after` → [`Stall`]
///   (surface + nudge); else [`Healthy`].
/// - Every other status — `Stalled` included — → [`Healthy`]: a stalled run
///   stays stalled until the agent's progress or a person moves it.
///
/// [`Stall`]: WatchdogAction::Stall
/// [`Healthy`]: WatchdogAction::Healthy
pub fn assess_run(
    status: RunStatus,
    last_progress: DateTime<Utc>,
    now: DateTime<Utc>,
    cfg: &WatchdogConfig,
) -> WatchdogAction {
    match status {
        RunStatus::Running if is_stale(now, last_progress, cfg.progress_stale_after) => {
            WatchdogAction::Stall
        }
        _ => WatchdogAction::Healthy,
    }
}

/// Tuning for stalled-run recovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StalledConfig {
    /// How long a stalled run's heartbeat may go untouched before the
    /// stall is declared dead (not merely stuck).
    pub heartbeat_stale_after: std::time::Duration,
    /// How many recoveries a run gets before a stale heartbeat crashes
    /// it instead of recovering it again.
    pub max_recoveries: u32,
}

impl Default for StalledConfig {
    /// Heartbeat stale after 5 min (the progress window); three
    /// recoveries, then crash — a run that stalls four times is not
    /// unlucky, it is broken.
    fn default() -> Self {
        Self { heartbeat_stale_after: std::time::Duration::from_secs(300), max_recoveries: 3 }
    }
}

/// What the watchdog should do with a STALLED run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StalledAction {
    /// The heartbeat is fresh — the run is being driven; leave it.
    StayStalled,
    /// Heartbeat stale, recoveries remaining: resume the run.
    Recover,
    /// Heartbeat stale and the recovery cap is spent: crash it.
    Crash,
}

/// Decide a stalled run's fate from its heartbeat age and recovery
/// count — pure, like [`assess_run`].
///
/// - heartbeat fresh → `StayStalled` (someone is driving it);
/// - heartbeat stale and `recoveries < max_recoveries` → `Recover`;
/// - heartbeat stale at/over the cap → `Crash`.
pub fn assess_stalled(
    last_heartbeat: DateTime<Utc>,
    now: DateTime<Utc>,
    recoveries: u32,
    cfg: &StalledConfig,
) -> StalledAction {
    if !is_stale(now, last_heartbeat, cfg.heartbeat_stale_after) {
        return StalledAction::StayStalled;
    }
    if recoveries < cfg.max_recoveries { StalledAction::Recover } else { StalledAction::Crash }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};

    /// A fixed `now` for deterministic assertions — 2026-07-17 08:00:00 UTC.
    fn fixed_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 7, 17, 8, 0, 0).unwrap()
    }

    /// A timestamp `secs` seconds before `fixed_now()`.
    fn ago(secs: i64) -> DateTime<Utc> {
        fixed_now() - Duration::seconds(secs)
    }

    /// A just-now timestamp (well inside either window).
    fn fresh() -> DateTime<Utc> {
        ago(1)
    }

    fn cfg() -> WatchdogConfig {
        WatchdogConfig::default()
    }

    #[test]
    fn stalled_with_fresh_heartbeat_stays_stalled() {
        let action = assess_stalled(fresh(), fixed_now(), 0, &StalledConfig::default());
        assert_eq!(action, StalledAction::StayStalled);
    }

    #[test]
    fn stalled_and_heartbeat_stale_recovers_while_under_the_cap() {
        let stale = ago(3600);
        for recoveries in [0, 1, 2] {
            let action = assess_stalled(stale, fixed_now(), recoveries, &StalledConfig::default());
            assert_eq!(
                action,
                StalledAction::Recover,
                "recoveries={recoveries} is under the cap of 3"
            );
        }
    }

    #[test]
    fn stalled_and_heartbeat_stale_crashes_at_and_over_the_cap() {
        let stale = ago(3600);
        for recoveries in [3, 4, 100] {
            let action = assess_stalled(stale, fixed_now(), recoveries, &StalledConfig::default());
            assert_eq!(action, StalledAction::Crash, "recoveries={recoveries} is at/over the cap");
        }
    }

    #[test]
    fn default_config_is_a_5min_progress_window() {
        let c = WatchdogConfig::default();
        assert_eq!(c.progress_stale_after, std::time::Duration::from_secs(300), "5 min");
    }

    // ── running: gated on PROGRESS age (agent-stuck) ────────────────────

    #[test]
    fn running_with_fresh_progress_is_healthy() {
        // Progress fresh; heartbeat age is irrelevant for a running run.
        assert_eq!(
            assess_run(RunStatus::Running, fresh(), fixed_now(), &cfg()),
            WatchdogAction::Healthy
        );
    }

    #[test]
    fn running_with_stale_progress_stalls() {
        // 6 min > 5 min progress window → Stall, even though the heartbeat is
        // fresh (the daemon is ticking — this is the bug the old heartbeat-only
        // signal missed).
        assert_eq!(
            assess_run(RunStatus::Running, ago(6 * 60), fixed_now(), &cfg()),
            WatchdogAction::Stall
        );
    }

    #[test]
    fn running_progress_boundary_is_inclusive_fresh() {
        // Exactly 300s → fresh (check is `>`); 301s → stale.
        assert_eq!(
            assess_run(RunStatus::Running, ago(300), fixed_now(), &cfg()),
            WatchdogAction::Healthy,
            "exact-boundary progress age is still fresh"
        );
        assert_eq!(
            assess_run(RunStatus::Running, ago(301), fixed_now(), &cfg()),
            WatchdogAction::Stall,
            "one second past the progress window is stale"
        );
    }

    // ── stalled: left stalled ───────────────────────────────────────────

    #[test]
    fn a_stalled_run_stays_stalled() {
        // Resuming a stalled run means driving it, and the drive is an add-on's
        // (relay), so nothing here flips it back or gives up on it.
        assert_eq!(
            assess_run(RunStatus::Stalled, ago(86_400), fixed_now(), &cfg()),
            WatchdogAction::Healthy
        );
    }

    // ── non-acted statuses → Healthy ────────────────────────────────────

    #[test]
    fn paused_blocked_terminal_are_healthy_even_when_stale() {
        let old = ago(24 * 60 * 60); // a full day without progress
        for status in [
            RunStatus::Paused,  // intentional / limit-wait — auto-resumes
            RunStatus::Blocked, // waiting on a human — not a stall
            RunStatus::Done,
            RunStatus::Failed,
            RunStatus::Crashed,
        ] {
            assert_eq!(
                assess_run(status, old, fixed_now(), &cfg()),
                WatchdogAction::Healthy,
                "{status:?} is never escalated by the watchdog"
            );
        }
    }

    // ── clock-skew edges ────────────────────────────────────────────────

    #[test]
    fn future_timestamps_are_healthy() {
        let future = fixed_now() + Duration::hours(1);
        // Future progress (skew) → running never stalls.
        assert_eq!(
            assess_run(RunStatus::Running, future, fixed_now(), &cfg()),
            WatchdogAction::Healthy
        );
    }
}
