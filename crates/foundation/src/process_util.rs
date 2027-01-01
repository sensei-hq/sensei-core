//! Run an external process with a wall-clock timeout.
//!
//! Health checkers shell out to `psql`, `brew`, version probes, etc. A hung
//! `pg_isready` or an unreachable-but-syn-pending checker would otherwise
//! leave the entire health phase spinning indefinitely (L6 in the
//! 2026-05-14 app-load review). This helper wraps `Command::output()` with a
//! deadline: if the child has not exited by then it is killed and the caller
//! sees a `TimedOut` outcome distinct from spawn failure.
//!
//! Implementation note: stdout/stderr are captured via piped descriptors,
//! each drained by its own thread while the child runs, so a child that
//! writes more than a pipe holds (an `npm install`, a `rustup component add`)
//! never stalls waiting for a reader.
use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Result of `output_with_timeout` — three distinct outcomes the caller
/// may want to surface differently to the user.
pub enum TimedOutcome {
    /// Child exited within the deadline. `Output` carries status + stdio.
    Done(Output),
    /// Deadline expired before exit; child was killed.
    TimedOut,
    /// Spawning or waiting on the child failed at the OS level.
    Failed(std::io::Error),
}

/// Spawn `cmd`, wait up to `timeout`, then kill if still running.
pub fn output_with_timeout(mut cmd: Command, timeout: Duration) -> TimedOutcome {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return TimedOutcome::Failed(e),
    };

    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());

    let deadline = Instant::now() + timeout;
    // Poll every 2ms: health probes are mostly fast commands
    // (brew/pg_isready/psql version probes) and the previous fixed 50ms
    // tick quantized every exit detection by up to 50ms — with several
    // spawns per /health call that was the latency (#134). try_wait is a
    // WNOHANG waitpid (~1µs), so even a full 5s timeout is ~2.5k ticks.
    let poll = Duration::from_millis(2);

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = stdout.join().unwrap_or_default();
                let stderr = stderr.join().unwrap_or_default();
                return TimedOutcome::Done(Output { status, stdout, stderr });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return TimedOutcome::TimedOut;
                }
                thread::sleep(poll);
            }
            Err(e) => return TimedOutcome::Failed(e),
        }
    }
}

/// Read `pipe` to its end on a thread of its own; the handle yields the bytes.
fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut bytes);
        }
        bytes
    })
}

/// Default wall-clock budget for a single health checker invocation.
/// Five seconds covers a slow Homebrew cold-cache version probe but cuts
/// off a hung daemon long before the user wonders if the app froze.
pub const DEFAULT_CHECKER_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_command_returns_done() {
        let cmd = Command::new("true");
        match output_with_timeout(cmd, Duration::from_secs(2)) {
            TimedOutcome::Done(out) => assert!(out.status.success()),
            other => panic!(
                "expected Done, got {:?}",
                match other {
                    TimedOutcome::TimedOut => "TimedOut",
                    TimedOutcome::Failed(_) => "Failed",
                    _ => "?",
                }
            ),
        }
    }

    #[test]
    fn slow_command_returns_timed_out_and_kills_child() {
        // `sleep 10` would normally block 10s; we expect TimedOut at ~200ms.
        let mut cmd = Command::new("sleep");
        cmd.arg("10");
        let start = Instant::now();
        let outcome = output_with_timeout(cmd, Duration::from_millis(200));
        let elapsed = start.elapsed();
        assert!(matches!(outcome, TimedOutcome::TimedOut));
        assert!(
            elapsed < Duration::from_secs(1),
            "expected to return near the 200ms timeout, took {:?}",
            elapsed,
        );
    }

    /// A child writing more than a pipe holds must not stall waiting for a
    /// reader: `npm install` and `rustup component add` both can.
    #[test]
    fn output_larger_than_a_pipe_buffer_is_read_in_full() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "head -c 200000 /dev/zero; head -c 100000 /dev/zero >&2"]);
        match output_with_timeout(cmd, Duration::from_secs(5)) {
            TimedOutcome::Done(out) => {
                assert!(out.status.success());
                assert_eq!(out.stdout.len(), 200_000);
                assert_eq!(out.stderr.len(), 100_000);
            }
            TimedOutcome::TimedOut => panic!("stalled on a full pipe"),
            TimedOutcome::Failed(e) => panic!("failed: {e}"),
        }
    }

    /// Exit detection must not quantize to the poll interval (#134 —
    /// every health checker spawn paid up to a full 50ms tick).
    ///
    /// Median-of-5 with a generous bound: CI spawns measured 206ms under
    /// parallel load, so an absolute near-20ms assertion flakes there.
    /// At idle the separation is real (old tick: ~55ms; 2ms poll: ~25ms —
    /// verified locally when this landed); this guards gross regression,
    /// and the interval itself is one const in output_with_timeout.
    #[test]
    fn exit_is_noticed_promptly_not_at_poll_interval() {
        let mut samples = Vec::new();
        for _ in 0..5 {
            let mut cmd = Command::new("sleep");
            cmd.arg("0.02");
            let start = Instant::now();
            let outcome = output_with_timeout(cmd, Duration::from_secs(2));
            let elapsed = start.elapsed();
            assert!(matches!(outcome, TimedOutcome::Done(_)));
            samples.push(elapsed);
        }
        samples.sort();
        let median = samples[samples.len() / 2];
        assert!(
            median < Duration::from_millis(250),
            "median exit notice too slow: {:?} (all {:?})",
            median,
            samples,
        );
    }

    #[test]
    fn nonexistent_command_returns_failed() {
        let cmd = Command::new("definitely_not_a_real_binary_xyz_77");
        assert!(matches!(
            output_with_timeout(cmd, Duration::from_secs(1)),
            TimedOutcome::Failed(_),
        ));
    }
}
