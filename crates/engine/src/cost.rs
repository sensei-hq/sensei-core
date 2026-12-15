//! What the assistant actually costs — from a SUBSCRIPTION, not from tokens.
//!
//! Token counts cannot price a subscription plan. Under a flat monthly fee the
//! marginal cost of a token is zero: spending more tokens does not cost more, and
//! a `tokens_per_day` figure read as money is wrong in both magnitude and
//! direction. (Measured on real transcripts, the naive input total is ~8x the
//! billable-equivalent because ~98% of it is cache reads, which bill far cheaper —
//! and it goes UP when caching gets better.)
//!
//! So cost is user-supplied: the plan's price and period, configured once
//! (`cost.subscription`), and allocated to a day. Tokens stay what they honestly
//! are — a UTILIZATION signal (how much context the work consumed), not a price.
//!
//! Metered API billing is the other half of this and is deliberately left as a
//! separate variant to add later: when per-token rates are known the same
//! `DailyCost` can be derived from usage instead of a flat rate, and the consumers
//! don't change.
//!
//! Everything here is pure — no DB, no clock — so the arithmetic is testable on
//! its own. `None` everywhere means "not configured"; nothing fabricates a price.

use serde::{Deserialize, Serialize};

/// Config key holding the JSON [`Subscription`]. One key, JSON-valued, matching
/// the `setup.preferences` precedent rather than scattering four scalar keys.
pub const SUBSCRIPTION_CONFIG_KEY: &str = "cost.subscription";

/// How often the subscription renews.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BillingPeriod {
    Monthly,
    Yearly,
}

impl BillingPeriod {
    /// Days the period covers, for allocating a flat fee to one day.
    ///
    /// 365/12 ≈ 30.4375 rather than "the days in THIS month": a per-day cost that
    /// changes because February is short would make the metric move when nothing
    /// about the work changed. A constant divisor keeps day-over-day comparable,
    /// which is the entire point of a daily series.
    pub fn days(self) -> f64 {
        match self {
            BillingPeriod::Monthly => 365.0 / 12.0,
            BillingPeriod::Yearly => 365.0,
        }
    }
}

/// A user's assistant subscription. `amount` is in whole currency units (200.0 =
/// $200), `currency` an ISO-4217 code carried through for display only — no
/// conversion is attempted, because guessing an FX rate would be fabricating a
/// number the user never gave us.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Subscription {
    pub amount: f64,
    #[serde(default = "default_currency")]
    pub currency: String,
    pub period: BillingPeriod,
    /// Free-text plan label ("Max 20x"), for display only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

fn default_currency() -> String {
    "USD".to_string()
}

impl Subscription {
    /// Parse from the config value. `None` for absent/blank/unparseable input, or
    /// for a non-positive amount — a zero or negative price is not a real reading,
    /// and admitting "not configured" beats publishing a cost of 0.00 that a
    /// caller cannot distinguish from a genuinely free plan.
    pub fn parse(raw: Option<&str>) -> Option<Self> {
        let raw = raw?.trim();
        if raw.is_empty() {
            return None;
        }
        let s: Subscription = serde_json::from_str(raw).ok()?;
        (s.amount.is_finite() && s.amount > 0.0).then_some(s)
    }

    /// The flat fee allocated to a single day.
    pub fn daily_rate(&self) -> f64 {
        self.amount / self.period.days()
    }

    /// Cost attributable to one delivered result over `window_days` — the number a
    /// subscription can honestly answer: "what did each shipped thing cost me?".
    ///
    /// A WINDOW, not a single day, and that is a correctness matter rather than a
    /// smoothing preference. Delivery is lumpy: measured on real data, only 2 of
    /// the last 14 days carried any result at all, so a per-day figure would be
    /// null ~86% of the time and wildly volatile on the days it existed. A trailing
    /// window also matches how the fee is actually incurred — you are billed for a
    /// period, not a day.
    ///
    /// `None` when the window delivered nothing: dividing by zero is infinite, and
    /// charging the whole window's fee to "nothing" would call an idle stretch
    /// infinitely expensive rather than simply idle.
    pub fn cost_per_result(&self, results: u32, window_days: u32) -> Option<f64> {
        (results > 0 && window_days > 0)
            .then(|| self.daily_rate() * f64::from(window_days) / f64::from(results))
    }

    /// The fee attributable to a stretch of `window_days`.
    pub fn window_cost(&self, window_days: u32) -> f64 {
        self.daily_rate() * f64::from(window_days)
    }
}

/// Trailing window for the cost metric, in days. Thirty ≈ the monthly billing
/// period, so the question it answers ("what did a result cost me this month?")
/// matches the bill the user actually receives.
pub const COST_WINDOW_DAYS: u32 = 30;

/// One surface's usage in a cost split, labeled with the credential
/// kind it billed (`mode` serializes as the database spelling).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CostSurface {
    pub surface: String,
    pub mode: crate::auth_mode::AuthMode,
    pub tokens: i64,
}

/// Usage split by credential kind over one window (openspec
/// assistant-auth-modes, mixed-mode cost honesty): the subscription
/// side carries the configured plan's allocated fee; the api-key side
/// carries tokens only — no money figure is ever derived for it, and
/// no per-token price is fabricated. `subscription_allocated` is
/// `None` when no plan is configured or no subscription surface
/// appears in the window.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CostSplit {
    pub window_days: u32,
    pub subscription_tokens: i64,
    pub subscription_allocated: Option<f64>,
    pub api_key_tokens: i64,
    pub surfaces: Vec<CostSurface>,
}

/// Split `(surface, mode, tokens)` usage by credential kind. Pure:
/// the caller supplies recorded usage and the configured plan.
pub fn split_cost_by_kind(
    surfaces: &[(String, crate::auth_mode::AuthMode, i64)],
    plan: Option<&Subscription>,
    window_days: u32,
) -> CostSplit {
    use crate::auth_mode::AuthMode;

    let mut subscription_tokens: i64 = 0;
    let mut api_key_tokens: i64 = 0;
    let mut labelled = Vec::with_capacity(surfaces.len());
    for (surface, mode, tokens) in surfaces {
        match mode {
            AuthMode::Subscription => subscription_tokens += tokens,
            AuthMode::ApiKey => api_key_tokens += tokens,
        }
        labelled.push(CostSurface { surface: surface.clone(), mode: *mode, tokens: *tokens });
    }
    let subscription_allocated = match plan {
        Some(plan) if labelled.iter().any(|s| s.mode == AuthMode::Subscription) => {
            Some(plan.window_cost(window_days))
        }
        _ => None,
    };
    CostSplit {
        window_days,
        subscription_tokens,
        subscription_allocated,
        api_key_tokens,
        surfaces: labelled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn max20() -> Subscription {
        Subscription {
            amount: 200.0,
            currency: "USD".into(),
            period: BillingPeriod::Monthly,
            plan: Some("Max 20x".into()),
        }
    }

    #[test]
    fn parses_a_configured_plan() {
        let s = Subscription::parse(Some(
            r#"{"amount":200,"currency":"USD","period":"monthly","plan":"Max 20x"}"#,
        ))
        .expect("valid config parses");
        assert_eq!(s, max20());
    }

    #[test]
    fn currency_defaults_and_plan_is_optional() {
        let s = Subscription::parse(Some(r#"{"amount":20,"period":"monthly"}"#)).unwrap();
        assert_eq!(s.currency, "USD");
        assert_eq!(s.plan, None);
    }

    #[test]
    fn unconfigured_is_none_rather_than_a_zero_cost() {
        // Every one of these means "the user has not told us" — publishing 0.00
        // would be indistinguishable from a genuinely free plan.
        for raw in [None, Some(""), Some("   "), Some("not json"), Some("{}")] {
            assert!(Subscription::parse(raw).is_none(), "{raw:?} must not parse");
        }
    }

    #[test]
    fn a_non_positive_or_non_finite_amount_is_not_a_reading() {
        for amt in ["0", "-5", "1e999"] {
            let raw = format!(r#"{{"amount":{amt},"period":"monthly"}}"#);
            assert!(Subscription::parse(Some(&raw)).is_none(), "amount {amt} must not parse");
        }
    }

    #[test]
    fn daily_rate_uses_a_constant_month_so_the_series_is_comparable() {
        // 200 / (365/12) — NOT 200/28 in February and 200/31 in March, which would
        // move the metric when nothing about the work changed.
        let got = max20().daily_rate();
        assert!((got - 200.0 / (365.0 / 12.0)).abs() < 1e-9, "got {got}");
        assert!((got - 6.5753).abs() < 1e-3, "≈ $6.58/day, got {got}");
    }

    #[test]
    fn a_yearly_plan_allocates_over_the_year() {
        let s = Subscription { period: BillingPeriod::Yearly, amount: 2400.0, ..max20() };
        assert!((s.daily_rate() - 2400.0 / 365.0).abs() < 1e-9);
    }

    #[test]
    fn cost_per_result_divides_the_window_fee_across_what_shipped() {
        let s = max20();
        let four = s.cost_per_result(4, COST_WINDOW_DAYS).unwrap();
        // $200/mo over a 30-day window ≈ the monthly fee, split four ways.
        assert!((four - s.window_cost(COST_WINDOW_DAYS) / 4.0).abs() < 1e-9);
        assert!((four - 49.3).abs() < 0.5, "≈ $49 per result, got {four}");
        // Twice the delivery for the same fee halves the unit cost — the direction
        // that makes this a genuine efficiency signal, unlike a token count.
        let eight = s.cost_per_result(8, COST_WINDOW_DAYS).unwrap();
        assert!(eight < four, "{eight} !< {four}");
    }

    #[test]
    fn a_window_that_delivered_nothing_has_no_cost_per_result() {
        // Not infinity, and not the whole window's fee — an idle stretch is idle,
        // not infinitely expensive.
        assert_eq!(max20().cost_per_result(0, COST_WINDOW_DAYS), None);
        // A zero-length window is not a reading either.
        assert_eq!(max20().cost_per_result(4, 0), None);
    }

    #[test]
    fn a_longer_window_costs_proportionally_more() {
        let s = max20();
        let thirty = s.window_cost(30);
        assert!((s.window_cost(60) - 2.0 * thirty).abs() < 1e-9);
        assert!((thirty - 200.0).abs() < 3.0, "≈ one month's fee, got {thirty}");
    }

    // ── Split by credential kind (openspec assistant-auth-modes) ───

    #[test]
    fn mixed_install_split_prices_only_the_subscription_side() {
        use crate::auth_mode::AuthMode;

        let surfaces = vec![
            ("claude".to_string(), AuthMode::Subscription, 1000),
            ("muse".to_string(), AuthMode::ApiKey, 500),
        ];
        let split = split_cost_by_kind(&surfaces, Some(&max20()), 30);
        assert_eq!(split.subscription_tokens, 1000);
        assert_eq!(split.api_key_tokens, 500);
        // The subscription side carries the plan's window fee; the
        // api-key side carries tokens only — no money figure exists
        // for it anywhere in the split.
        let allocated = split.subscription_allocated.expect("plan priced for subscription side");
        assert!((allocated - max20().window_cost(30)).abs() < 1e-9, "{allocated}");
        assert_eq!(split.surfaces.len(), 2);
        let claude = split.surfaces.iter().find(|s| s.surface == "claude").unwrap();
        assert_eq!(claude.mode, AuthMode::Subscription);
        assert_eq!(claude.tokens, 1000);
    }

    #[test]
    fn unconfigured_plan_allocates_nothing_and_api_key_never_prices() {
        use crate::auth_mode::AuthMode;

        let surfaces = vec![("claude".to_string(), AuthMode::Subscription, 10)];
        let split = split_cost_by_kind(&surfaces, None, 30);
        assert_eq!(split.subscription_allocated, None, "no plan, no fabricated figure");

        let api_only = vec![("muse".to_string(), AuthMode::ApiKey, 10)];
        let split = split_cost_by_kind(&api_only, Some(&max20()), 30);
        assert_eq!(split.subscription_allocated, None, "no subscription surface, no allocation");
        assert_eq!(split.api_key_tokens, 10);
        assert_eq!(split.subscription_tokens, 0);
    }

    /// Session API cost C3: the seeded list is Anthropic's published one
    /// (platform.claude.com/docs/en/about-claude/pricing, read 2026-10-23).
    #[test]
    fn the_seeded_price_list_matches_the_published_one() {
        let rows: Vec<serde_json::Value> =
            include_str!("../../../database/import/staging/model_prices.jsonl")
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| serde_json::from_str(l).expect("each line is JSON"))
                .collect();
        let row = |model: &str, speed: &str, over: i64| {
            rows.iter()
                .find(|r| r["model"] == model && r["speed"] == speed && r["prompt_over"] == over)
                .unwrap_or_else(|| panic!("no row for {model} {speed} >{over}"))
        };
        let rates = |r: &serde_json::Value| {
            ["input", "cache_write_5m", "cache_write_1h", "cache_read", "output"]
                .map(|k| r[k].as_f64().unwrap_or(f64::NAN))
        };
        assert_eq!(rates(row("claude-opus-5-5", "standard", 0)), [4.0, 5.0, 8.0, 0.20, 20.0]);
        assert_eq!(rates(row("claude-sonnet-5-5", "standard", 0)), [2.0, 2.50, 4.0, 0.10, 10.0]);
        assert_eq!(rates(row("claude-sonnet-5", "standard", 0)), [2.0, 2.50, 4.0, 0.20, 10.0]);
        assert_eq!(rates(row("claude-sonnet-4-5", "standard", 0)), [3.0, 3.75, 6.0, 0.30, 15.0]);
        assert_eq!(rates(row("claude-haiku-4-5", "standard", 0)), [1.0, 1.25, 2.0, 0.10, 5.0]);
        assert_eq!(rates(row("claude-haiku-5-5", "standard", 0)), [0.10, 0.125, 0.20, 0.01, 0.50]);
        assert_eq!(
            rates(row("claude-haiku-5-5", "standard", 100_000)),
            [0.50, 0.625, 1.0, 0.05, 2.50]
        );
        // Fast: the fast input/output, with the model's caching multipliers on top.
        assert_eq!(rates(row("claude-opus-5-5", "fast", 0)), [8.0, 10.0, 16.0, 0.40, 40.0]);
        // US-only processing: 1.1x on Claude 4.6 and later, not before.
        assert_eq!(row("claude-opus-5-5", "standard", 0)["us_multiplier"], 1.1);
        assert_eq!(row("claude-sonnet-4-6", "standard", 0)["us_multiplier"], 1.1);
        assert_eq!(row("claude-sonnet-4-5", "standard", 0)["us_multiplier"], 1.0);
        for r in &rows {
            assert!(r["source"].as_str().is_some_and(|s| s.starts_with("https://")), "{r}");
            assert_eq!(r["retrieved_on"], "2026-10-23", "{r}");
            let dated = |m: &str| {
                m.rsplit('-')
                    .next()
                    .is_some_and(|p| p.len() == 8 && p.bytes().all(|b| b.is_ascii_digit()))
            };
            assert!(r["model"].as_str().is_some_and(|m| !dated(m)), "no date suffix: {r}");
        }
    }
}
