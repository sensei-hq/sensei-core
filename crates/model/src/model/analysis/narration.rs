//! What an insight's mentor-voice copy is keyed and shaped by: the insight
//! kinds, the copy and its fallback, and the hash a cached copy is found
//! by. Generating and caching the copy is [`crate::analysis::narration_cache`].

/// Which insight card this copy is for. `as_str` is the stable snake_case key
/// used in both the `facts_hash` and the `sensei.narration_cache.kind` column;
/// `task_line` is the per-kind `<task>` instruction for the prompt.
// Variants are wired to producers incrementally. The tool-health six + Today
// (HeroKoanMature + InsightRecurringPattern) + Learnings-triage memory kinds +
// SessionRetrospective (per-session narrative, off the analyzer enrichment tick)
// are LIVE — routed by real producers. The remaining kinds (pattern-promoted,
// drift, early-koan, insight-adopted/drift, ftr-lift/regression) still have no
// producer, so `#[allow(dead_code)]` sits on those individual variants until wired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsightKind {
    // Health signals
    ToolWarn,
    ToolOpportunity,
    ToolDormant,
    ToolWorkhorse,
    ToolsDormantSummary,
    ToolsWorkhorseSummary,
    // Learnings triage
    MemoryProposedAdopt,
    MemoryProposedReview,
    #[allow(dead_code)]
    PatternPromoted,
    #[allow(dead_code)]
    DriftDetected,
    // Today koan
    #[allow(dead_code)]
    HeroKoanEarly,
    HeroKoanMature,
    InsightRecurringPattern,
    #[allow(dead_code)]
    InsightAdopted,
    #[allow(dead_code)]
    InsightDrift,
    // Impact
    #[allow(dead_code)]
    FtrLift,
    #[allow(dead_code)]
    FtrRegression,
    // Sessions
    SessionRetrospective,
    // Metric drill-down — one "why this session moved this metric" line per
    // (session, metric), grounded in the session row + the metric's meaning.
    SessionMetricObservation,
    // Code graph
    CommunityDescription,
    // Workspace metrics narrative (the metrics screen)
    MetricNarrativeHeadline,
    MetricSignalInsight,
    // Per-datapoint metric explainer — one "why this day's value is what it is"
    // line per (workspace, metric, day) at DAILY grain. Generated at COMPUTE time
    // alongside the value and keyed on facts that INCLUDE the value, so an
    // unchanged value re-hits the cache (no model call) and a changed value
    // misses and regenerates.
    MetricDayExplainer,
}
impl InsightKind {
    /// Stable snake_case key — part of the `facts_hash` and the DB `kind`
    /// column. Never change an existing mapping (it would orphan cached rows).
    pub fn as_str(&self) -> &'static str {
        match self {
            InsightKind::ToolWarn => "tool_warn",
            InsightKind::ToolOpportunity => "tool_opportunity",
            InsightKind::ToolDormant => "tool_dormant",
            InsightKind::ToolWorkhorse => "tool_workhorse",
            InsightKind::ToolsDormantSummary => "tools_dormant_summary",
            InsightKind::ToolsWorkhorseSummary => "tools_workhorse_summary",
            InsightKind::MemoryProposedAdopt => "memory_proposed_adopt",
            InsightKind::MemoryProposedReview => "memory_proposed_review",
            InsightKind::PatternPromoted => "pattern_promoted",
            InsightKind::DriftDetected => "drift_detected",
            InsightKind::HeroKoanEarly => "hero_koan_early",
            InsightKind::HeroKoanMature => "hero_koan_mature",
            InsightKind::InsightRecurringPattern => "insight_recurring_pattern",
            InsightKind::InsightAdopted => "insight_adopted",
            InsightKind::InsightDrift => "insight_drift",
            InsightKind::FtrLift => "ftr_lift",
            InsightKind::FtrRegression => "ftr_regression",
            InsightKind::SessionRetrospective => "session_retrospective",
            InsightKind::SessionMetricObservation => "session_metric_observation",
            InsightKind::CommunityDescription => "community_description",
            InsightKind::MetricNarrativeHeadline => "metric_narrative_headline",
            InsightKind::MetricSignalInsight => "metric_signal_insight",
            InsightKind::MetricDayExplainer => "metric_day_explainer",
        }
    }

    /// The `<task>` instruction sentence for this kind. Opens with the same
    /// `Kind: <key>.` marker the spec shows so the model anchors on the card
    /// type, then states what to write and to include the specific facts.
    pub fn task_line(&self) -> &'static str {
        match self {
            InsightKind::ToolWarn => {
                "Kind: tool_warn. Warn the developer that one tool is failing often. Name the tool and its error rate. Suggest a fix or a replacement."
            }
            InsightKind::ToolOpportunity => {
                "Kind: tool_opportunity. Point out a tool the developer rarely uses but that fits their current work. Name it and say when to reach for it."
            }
            InsightKind::ToolDormant => {
                "Kind: tool_dormant. Tell the developer one specific tool has gone dormant. Include the tool name. Suggest what to do."
            }
            InsightKind::ToolWorkhorse => {
                "Kind: tool_workhorse. Note one tool the developer leans on the most. Name it and the call count. Keep it a quiet observation, not praise."
            }
            InsightKind::ToolsDormantSummary => {
                "Kind: tools_dormant_summary. Summarise how many tools have gone dormant. Give the count and suggest a prune or a review."
            }
            InsightKind::ToolsWorkhorseSummary => {
                "Kind: tools_workhorse_summary. Summarise which few tools carry most of the work. Give the count and what it implies."
            }
            InsightKind::MemoryProposedAdopt => {
                "Kind: memory_proposed_adopt. Describe a proposed memory worth adopting. Say what it captures and why to keep it."
            }
            InsightKind::MemoryProposedReview => {
                "Kind: memory_proposed_review. Describe a proposed memory that needs a human look before adoption. Say what is uncertain."
            }
            InsightKind::PatternPromoted => {
                "Kind: pattern_promoted. Note a recurring pattern that has been promoted to a convention. Name it and what it standardises."
            }
            InsightKind::DriftDetected => {
                "Kind: drift_detected. Point out where the code and its documentation have drifted apart. Name the symbol or doc and what no longer matches."
            }
            InsightKind::HeroKoanEarly => {
                "Kind: hero_koan_early. Write a short reflective line for a developer early in working with sensei. Ground it in one thing you observed."
            }
            InsightKind::HeroKoanMature => {
                "Kind: hero_koan_mature. Write a short reflective line grounded in a trend you observed. Write a complete sentence, not a phrase or a label."
            }
            InsightKind::InsightRecurringPattern => {
                "Kind: insight_recurring_pattern. Name the recurring pattern in the work — what repeats and what it points to. Be concrete about the repeated thing."
            }
            InsightKind::InsightAdopted => {
                "Kind: insight_adopted. Note that a suggested change has been adopted. Say what changed and the effect so far."
            }
            InsightKind::InsightDrift => {
                "Kind: insight_drift. Note that a past habit or convention has started to slip. Say what changed and what to watch."
            }
            InsightKind::FtrLift => {
                "Kind: ftr_lift. Report that first-try resolution improved. Give the before and after and what likely helped."
            }
            InsightKind::FtrRegression => {
                "Kind: ftr_regression. Report that first-try resolution dropped. Give the before and after and where to look."
            }
            InsightKind::SessionRetrospective => {
                "Kind: session_retrospective. Summarise what this coding session accomplished. The title is a short headline of the main work; the detail states the outcome and any corrections. Ground both in the facts. Write plainly, sentence case."
            }
            InsightKind::SessionMetricObservation => {
                "Kind: session_metric_observation. These are software-engineering signals about a code repository — its files, sessions, and tools — never business or customer metrics (e.g. \"churn\" here means code churn, not customers leaving). Read the given `meaning` field for what this metric measures. In one plain line, say what THIS coding session contributed to THIS metric, grounded strictly in the given facts (outcome, first-try, corrections, turns, task, summary) — never invent a number. The title is a 2-4 word label; the detail is the one-line observation."
            }
            InsightKind::CommunityDescription => {
                "Kind: community_description. In one plain sentence, say what this cluster of code is responsible for, grounded in the given hub symbols and their kinds. Name the shared responsibility; do not list every symbol. The title is a short 2-4 word name for the cluster; the detail is the sentence."
            }
            InsightKind::MetricNarrativeHeadline => {
                "Kind: metric_narrative_headline. These are software-engineering signals about a code repository — its files, sessions, and tools — never business, sales, or customer metrics (e.g. \"churn\" here means code churn, not customers leaving). Summarise how the workspace's signals moved this period, reading the facts as a whole. The title is one plain sentence naming how many signals moved and the overall direction; the detail is one sentence naming the most important shifts and what they suggest. Ground both strictly in the given facts — never invent a number."
            }
            InsightKind::MetricSignalInsight => {
                "Kind: metric_signal_insight. This is a software-engineering signal about a code repository — its files, sessions, and tools — never a business or customer metric (e.g. \"churn\" here means code churn, not customers leaving). Read the given `meaning` field for what it actually measures. In one or two plain sentences, say how this metric is trending for the workspace. When a `trend` fact is given, report its `assessment` (improving, worsening, or steady) as the overall trend over `trend.window` — this is the direction the chart shows; you may add the `recent` step as the latest move, but only if you mark it as recent, and never present that one step as the overall trend. When no `trend` is given, describe only the `recent` step and say it is recent. Use only the given numbers — never invent one, and never call the metric improving when the given `assessment` is worsening. The title is a 2-4 word label; the detail is the observation."
            }
            InsightKind::MetricDayExplainer => {
                "Kind: metric_day_explainer. This is a software-engineering signal about a code repository — its files, sessions, and tools — never a business or customer metric (e.g. \"churn\" here means code churn, not customers leaving). Read the given `meaning` field for what this metric measures. In one plain line, explain why THIS day's value is what it is, grounded strictly in the given numbers (value, prev_value, delta, and the day's session counts) and the `day` context — never invent a number, and never state a direction the given `delta` does not support. The title is a 2-4 word label; the detail is that one line."
            }
        }
    }
}

/// The deterministic copy a call site must supply — used on cold start,
/// timeout, model failure, or when the model's output fails validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackCopy {
    pub title: String,
    pub detail: String,
}

/// The visible `title` + `detail` for one insight card — the return type of
/// [`crate::analysis::narration_cache::copy_or_warm`] and the `Some` payload of [`crate::analysis::narration_cache::generate_and_cache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsightCopy {
    pub title: String,
    pub detail: String,
}
impl From<FallbackCopy> for InsightCopy {
    fn from(f: FallbackCopy) -> Self {
        InsightCopy { title: f.title, detail: f.detail }
    }
}

/// `sha256(kind.as_str() + canonical_json(facts))`, hex-encoded. Deterministic
/// and order-independent: two `facts` values differing only in key insertion
/// order hash identically (canonical JSON sorts object keys).
pub fn facts_hash(kind: InsightKind, facts: &serde_json::Value) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(kind.as_str().as_bytes());
    hasher.update(crate::canonical_json::canonical_json(facts).as_bytes());
    hex::encode(hasher.finalize())
}
