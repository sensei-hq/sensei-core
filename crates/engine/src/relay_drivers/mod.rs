//! Relay drivers (sensei-core#95): the three implementations behind
//! the [`trait_def::RunDriver`] seam, plus the factory that picks one
//! from config.
//!
//! - `acp` — observe-only ACP mapping (zero-knowledge projection).
//! - `claude` — spawn-and-drive behind the hooks capability.
//! - `fallback` — coarse activity-recency observation.

pub mod acp;
pub mod claude;
pub mod drive;
pub mod fallback;
pub mod trait_def;

pub use acp::{AcpObserveDriver, RelaySegment};
pub use claude::ClaudeDriver;
pub use drive::{AuthorStance, DriveEvent, DriveRun, drive_once};
pub use fallback::{CoarseStatus, FallbackDriver};
pub use trait_def::{DriveCapability, DriveStepError, DriveStepOutcome, RunDriver};

/// The driver-relevant slice of agent config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverConfig {
    /// Which agent backend this run uses (`"claude"`, `"acp"`, other).
    pub agent: String,
    /// The agent command (program + args) for spawn-capable drivers.
    pub agent_cmd: Vec<String>,
}

/// The factory: pick the driver for this config.
///
/// - `claude` → [`ClaudeDriver`] carrying `agent_cmd`;
/// - `acp` → [`AcpObserveDriver`] (observe only);
/// - anything else → [`FallbackDriver`] wrapping the agent name as its
///   underlying tool (coarse observation is all such agents offer).
pub fn driver_for(cfg: &DriverConfig) -> Box<dyn RunDriver> {
    match cfg.agent.as_str() {
        "claude" => Box::new(ClaudeDriver::new(cfg.agent_cmd.clone())),
        "acp" => Box::new(AcpObserveDriver),
        other => Box::new(FallbackDriver::new(if other.is_empty() {
            None
        } else {
            Some(other.to_string())
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_for_returns_claude_backend() {
        let cfg = DriverConfig { agent: "claude".into(), agent_cmd: vec!["true".into()] };
        let d = driver_for(&cfg);
        assert_eq!(d.id(), "claude");
        assert_eq!(d.capability(), DriveCapability::Hooks);
    }

    #[test]
    fn driver_for_carries_cfg_agent_cmd() {
        let cfg =
            DriverConfig { agent: "claude".into(), agent_cmd: vec!["echo".into(), "hello".into()] };
        let d = driver_for(&cfg);
        assert_eq!(
            d.drive_step(),
            Ok(DriveStepOutcome::Completed { exit_code: Some(0), output: "hello\n".into() }),
            "the factory-built driver runs the configured command"
        );
    }

    #[test]
    fn driver_for_acp_and_unknown_agents() {
        let acp = driver_for(&DriverConfig { agent: "acp".into(), agent_cmd: vec![] });
        assert_eq!(acp.id(), "acp");
        let other = driver_for(&DriverConfig { agent: "aider".into(), agent_cmd: vec![] });
        assert_eq!(other.id(), "fallback:aider");
        assert_eq!(other.capability(), DriveCapability::Coarse);
    }
}
