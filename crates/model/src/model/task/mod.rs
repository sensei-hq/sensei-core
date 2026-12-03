//! What the task runner and the store agree on: the schedule rules and the
//! watchdog's log prefix. Running tasks is [`crate::tasks`].

pub mod progress;
pub mod schedule;

/// How every watchdog abandonment's error begins. The health count (#188)
/// selects on it, so the writer and the reader share this one string.
pub const WATCHDOG_ABANDONED: &str = "watchdog:";
