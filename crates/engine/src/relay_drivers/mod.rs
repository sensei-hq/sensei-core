//! Relay P5.1 — the run-drive backend adapter layer.
//!
//! [`RunDriver`] is the run-drive/supervise seam extracted from P3's hardcoded
//! `claude -p` spawn so later chunks can add backends (P5.2 ACP, P5.3 fallback)
//! without touching the backend-agnostic pure outcome map / limit detection /
//! watchdog. P5.1 ships exactly one backend — [`ClaudeDriver`] — behind the
//! trait, with zero behavior change.

pub mod acp;
pub mod claude;
pub mod fallback;
pub mod trait_def;

pub use acp::{AcpObserveDriver, acp_update_to_segments};
pub use claude::ClaudeDriver;
pub use fallback::{CoarseStatus, FallbackDriver, coarse_status, coarse_to_run_status};
pub use trait_def::{DriveCapability, DriveStep, RunDriver};

use std::time::Duration;

/// Hard wall-clock cap for one agent drive step. Long enough for a real
/// `claude -p` step to make progress, but bounded so a wedged agent can never
/// hang a run tick — on expiry the child is killed+reaped and the run is marked
/// `Stalled` for the watchdog (P3.6) to recover.
pub const DRIVE_TIMEOUT: Duration = Duration::from_secs(600); // 10 minutes

/// Resolved drive configuration for one tick. Parsed from the environment at
/// the handler boundary ([`DriveConfig::from_env`]) and passed into the pure-ish
/// `drive_run` so the core drive logic is unit-testable WITHOUT touching the
/// process-global environment (env is shared across the whole test binary).
#[derive(Debug, Clone)]
pub struct DriveConfig {
    /// Master switch. OFF by default: when false the tick never spawns an agent
    /// and behaves exactly like P3.2 (heartbeat + housekeeping).
    pub enabled: bool,
    /// The agent program to exec. Defaults to `"claude"`; tests override it with
    /// a harmless stub (`echo`, `sh`) so no real Claude is ever spawned.
    pub agent_cmd: String,
    /// Hard wall-clock cap for the spawned step.
    pub timeout: Duration,
}

impl DriveConfig {
    /// Build the config from the two env vars, matching the feature-B gate's
    /// fail-safe convention (a feature is OFF unless explicitly enabled):
    ///
    /// - `SENSEI_RUN_DRIVE` — `"1"`/`"true"`/`"yes"`/`"on"` (case-insensitive)
    ///   enables the drive; anything else (incl. unset) keeps it OFF.
    /// - `SENSEI_RUN_AGENT_CMD` — the program to exec, default `"claude"`.
    pub fn from_env() -> Self {
        let enabled =
            std::env::var("SENSEI_RUN_DRIVE").ok().map(|v| Self::is_truthy(&v)).unwrap_or(false);
        let agent_cmd = std::env::var("SENSEI_RUN_AGENT_CMD")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "claude".to_string());
        Self { enabled, agent_cmd, timeout: DRIVE_TIMEOUT }
    }

    pub fn is_truthy(v: &str) -> bool {
        matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
    }
}

/// Select the run driver for a tick from the resolved [`DriveConfig`]. P5.1 has
/// exactly one backend, so this always returns a [`ClaudeDriver`] carrying
/// `cfg.agent_cmd` (so `SENSEI_RUN_AGENT_CMD` — and the drive-smoke stub — stay
/// honored). Returns `impl RunDriver` (static dispatch) rather than a boxed trait
/// object because there is only one backend today.
///
// FOLLOW-UP: dispatch on a driver id for ACP/fallback (P5.2/P5.3) — at that
// point this returns `Box<dyn RunDriver>` and matches on a backend selector.
pub fn driver_for(cfg: &DriveConfig) -> impl RunDriver {
    ClaudeDriver { cmd: cfg.agent_cmd.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::Duration;

    #[test]
    fn driver_for_returns_claude_backend() {
        // The factory returns the Claude backend (the only one in P5.1).
        let cfg = DriveConfig {
            enabled: true,
            agent_cmd: "claude".into(),
            timeout: Duration::from_secs(10),
        };
        let driver = driver_for(&cfg);
        assert_eq!(driver.id(), "claude");
        assert_eq!(driver.capability(), DriveCapability::Hooks);
    }

    #[tokio::test]
    async fn driver_for_carries_cfg_agent_cmd() {
        // The custom agent_cmd (as SENSEI_RUN_AGENT_CMD would set) must be
        // threaded into the spawned program so the drive-smoke stub stays
        // honored. `impl RunDriver` erases the concrete type, so we prove the
        // threading behaviorally: a stub cmd of `echo` is what actually runs.
        let cfg = DriveConfig {
            enabled: true,
            agent_cmd: "echo".into(),
            timeout: Duration::from_secs(10),
        };
        let driver = driver_for(&cfg);
        let out = driver
            .drive_step(DriveStep {
                cwd: Path::new("."),
                prompt: "carried-through-marker",
                run_id: "r-1",
                timeout: Duration::from_secs(10),
            })
            .await
            .expect("the cfg.agent_cmd stub (echo) should run");
        assert_eq!(out.exit_code, Some(0));
        assert!(
            out.stdout.contains("carried-through-marker"),
            "the factory's driver must run cfg.agent_cmd; stdout was {:?}",
            out.stdout
        );
    }
}
