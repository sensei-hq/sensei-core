//! Code read's pure half: where a read's facts came from. Serving a read is
//! [`crate::code_read`].

pub mod provenance;

/// Whether the watcher keeps a checkout's index current.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchState {
    /// A code root covers it and the watch thread is healthy.
    Watching,
    /// A code root covers it, but the watch thread is not running or unhealthy.
    Stopped,
    /// No code root covers it.
    Unwatched,
}
