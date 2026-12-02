//! When a delivery part is due again: what this machine last recorded of it
//! and the backoffs. Building and pushing parts is [`crate::dojo::delivery`].

use chrono::{DateTime, Duration, Utc};

/// An acknowledged mark is re-sent after this long, so a copy withdrawn or
/// replaced in the dōjō is restored by a contributor whose data did not change.
pub const MARK_TTL_HOURS: i64 = 6;

/// A refused hash is not re-sent within this long; a changed one is.
pub const REFUSAL_BACKOFF_HOURS: i64 = 1;

/// What this machine last recorded of a part (`sensei.tracker_push_marks`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarkState {
    pub hash: Option<String>,
    pub pushed_at: Option<DateTime<Utc>>,
    pub failed_hash: Option<String>,
    pub failed_at: Option<DateTime<Utc>>,
}

/// Whether a part with this hash is due: not when the dōjō refused this very hash
/// within the hour; not when it acknowledged it within six hours; otherwise yes.
pub fn is_due(mark: Option<&MarkState>, hash: &str, now: DateTime<Utc>) -> bool {
    let Some(m) = mark else {
        return true;
    };
    let within = |at: Option<DateTime<Utc>>, hours: i64| {
        at.is_some_and(|t| now - t < Duration::hours(hours))
    };
    if m.failed_hash.as_deref() == Some(hash) && within(m.failed_at, REFUSAL_BACKOFF_HOURS) {
        return false;
    }
    !(m.hash.as_deref() == Some(hash) && within(m.pushed_at, MARK_TTL_HOURS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 4, h, 0, 0).unwrap()
    }

    #[test]
    fn a_part_is_due_unless_acknowledged_lately_or_refused_lately() {
        let now = at(12);
        assert!(is_due(None, "h1", now));
        let acked =
            MarkState { hash: Some("h1".into()), pushed_at: Some(at(10)), ..Default::default() };
        assert!(!is_due(Some(&acked), "h1", now));
        assert!(is_due(Some(&acked), "h2", now));
        let old = MarkState { pushed_at: Some(at(5)), ..acked.clone() };
        assert!(is_due(Some(&old), "h1", now), "a mark older than 6 h re-sends");
        let refused = MarkState {
            failed_hash: Some("h2".into()),
            failed_at: Some(at(11) + Duration::minutes(30)),
            ..acked.clone()
        };
        assert!(!is_due(Some(&refused), "h2", now), "a hash refused within the hour waits");
        assert!(is_due(Some(&refused), "h3", now), "a changed hash goes at once");
        let refused_long_ago = MarkState { failed_at: Some(at(10)), ..refused.clone() };
        assert!(is_due(Some(&refused_long_ago), "h2", now));
        let attempted_only = MarkState::default();
        assert!(is_due(Some(&attempted_only), "h1", now));
    }
}
