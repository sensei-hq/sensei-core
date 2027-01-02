//! The Claude driver (sensei-core#95): drive by spawning the configured
//! agent command. Capability is hooks — the agent runs as a subprocess
//! whose lifecycle the host observes through its hooks/output.
//!
//! A spawn failure is a [`DriveStepError::SpawnError`], never a fake
//! completion: the caller must be able to tell "the agent ran and
//! exited 1" from "the agent never started".

use std::process::Command;

use super::trait_def::{DriveCapability, DriveStepError, DriveStepOutcome, RunDriver};

/// Drive by spawning `cmd` (program + args, from config).
pub struct ClaudeDriver {
    pub cmd: Vec<String>,
}

impl ClaudeDriver {
    pub fn new(cmd: Vec<String>) -> Self {
        Self { cmd }
    }
}

impl RunDriver for ClaudeDriver {
    fn id(&self) -> String {
        "claude".to_string()
    }

    fn capability(&self) -> DriveCapability {
        DriveCapability::Hooks
    }

    fn drive_step(&self) -> Result<DriveStepOutcome, DriveStepError> {
        let Some((program, args)) = self.cmd.split_first() else {
            return Err(DriveStepError::SpawnError { message: "empty agent command".to_string() });
        };
        match Command::new(program).args(args).output() {
            Ok(out) => Ok(DriveStepOutcome::Completed {
                exit_code: out.status.code(),
                output: String::from_utf8_lossy(&out.stdout).into_owned(),
            }),
            Err(e) => Err(DriveStepError::SpawnError { message: format!("{program}: {e}") }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_is_claude_and_capability_is_hooks() {
        let d = ClaudeDriver::new(vec!["true".into()]);
        assert_eq!(d.id(), "claude");
        assert_eq!(d.capability(), DriveCapability::Hooks);
    }

    #[test]
    fn drive_step_with_stub_cmd_captures_zero_exit() {
        let d = ClaudeDriver::new(vec!["true".into()]);
        assert_eq!(
            d.drive_step(),
            Ok(DriveStepOutcome::Completed { exit_code: Some(0), output: String::new() })
        );
    }

    #[test]
    fn drive_step_with_bogus_cmd_is_spawn_error() {
        let d = ClaudeDriver::new(vec!["sensei-nonexistent-agent-xyz".into()]);
        match d.drive_step() {
            Err(DriveStepError::SpawnError { message }) => {
                assert!(message.contains("sensei-nonexistent-agent-xyz"), "{message}");
            }
            other => panic!("expected SpawnError, got {other:?}"),
        }
    }
}
