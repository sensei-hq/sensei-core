//! The driver seam (sensei-core#95, design: `docs/design/assistants.md`).
//!
//! A relay driver knows how to OBSERVE an agent session and, for
//! drivers that can, DRIVE it. Three implementations exist behind this
//! one trait:
//!
//! - [`super::acp::AcpObserveDriver`] — ACP sessions, observe-only:
//!   `drive_step` is unsupported by construction (drive-over-ACP is
//!   deferred; the pure mapping ships now).
//! - [`super::claude::ClaudeDriver`] — a spawned agent command behind
//!   the hooks capability.
//! - [`super::fallback::FallbackDriver`] — coarse observation only:
//!   it knows the agent's last-activity time, nothing more.
//!
//! Adding a driver is a new impl behind `capability()`; callers never
//! match on driver kinds.

/// How a driver can interact with the agent it drives/observes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveCapability {
    /// The Agent Client Protocol: structured session updates over stdio.
    Acp,
    /// Hook-based driving (spawned agent command + lifecycle hooks).
    Hooks,
    /// Coarse observation only — activity recency, no session content.
    Coarse,
}

/// The result of one drive step: the agent was invoked and finished
/// (with its exit code), or the step could not be taken at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveStepOutcome {
    /// The invocation ran; `exit_code` is its process exit status
    /// (`None` when killed by a signal on unix).
    Completed { exit_code: Option<i32>, output: String },
}

/// Why a drive step did not run. Never a fabricated completion: an
/// unsupported driver and a failed spawn are different facts, and the
/// caller records them differently (stay-observing vs flag).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveStepError {
    /// This driver cannot drive — observe only.
    Unsupported { reason: &'static str },
    /// The agent command could not be spawned at all.
    SpawnError { message: String },
}

/// The seam every relay driver implements.
pub trait RunDriver: Send + Sync {
    /// Stable driver id (`"acp"`, `"claude"`, `"fallback"` /
    /// `"fallback:<tool>"`).
    fn id(&self) -> String;
    /// How this driver interacts with the agent.
    fn capability(&self) -> DriveCapability;
    /// Drive the agent one step. Observe-only drivers return
    /// [`DriveStepError::Unsupported`] — never a fake completion.
    fn drive_step(&self) -> Result<DriveStepOutcome, DriveStepError>;
}
