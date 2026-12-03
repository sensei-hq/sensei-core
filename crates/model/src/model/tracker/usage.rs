//! What a set of AI sessions cost, as the store returns it. Computing it per
//! ticket and per sprint is [`crate::tracker::usage`].

/// Sessions with at least one link of each source to the counted tasks.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BySource {
    pub branch: i64,
    pub prompt: i64,
    /// Sessions that fetched a ticket (get_ticket, D63): the start of work on it.
    pub fetch: i64,
}

/// The usage of a distinct set of sessions. A sum over no known values is
/// `None` (never `0`), and every sum carries the count of values it summed.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Usage {
    pub sessions: i64,
    pub by_source: BySource,
    pub shared: i64,
    pub active_secs: Option<f64>,
    pub active_n: i64,
    pub tokens_fresh: Option<i64>,
    pub tokens_fresh_n: i64,
    pub cache_read: Option<i64>,
    pub cache_read_n: i64,
    pub cache_write: Option<i64>,
    pub cache_write_n: i64,
    pub tokens_out: Option<i64>,
    pub tokens_out_n: i64,
    pub tokens_reasoning: Option<i64>,
    pub tokens_reasoning_n: i64,
    pub metered_cost: Option<f64>,
    pub metered_cost_n: i64,
    /// Active time's split (R12): Claude working, and you.
    pub claude_secs: Option<f64>,
    pub claude_n: i64,
    pub user_secs: Option<f64>,
    pub user_n: i64,
    /// Each ended session's clock time, idle inside it included.
    pub wall_secs: Option<f64>,
    pub wall_n: i64,
    /// The first session's start and the last ended one's end: the cycle time's span.
    pub first_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The sessions' API cost at list prices (session-api-cost C5), over the
    /// `api_cost_n` sessions that had messages; `api_cost_partial` of them had
    /// work that could not be priced, so the sum is a lower bound.
    pub api_cost: Option<f64>,
    pub api_cost_n: i64,
    pub api_cost_partial: i64,
}
