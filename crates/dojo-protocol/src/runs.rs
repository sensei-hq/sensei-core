//! A run's status and a plan step's state: the host's own vocabulary for the runs it
//! records (`sensei.run_status`, `activity.runs`) and the plan graph it steps through.
//! An add-on that mirrors runs elsewhere maps from these; the host names no add-on.

use serde::{Deserialize, Serialize};

/// A run's status (`activity.runs.status`). Matches `sensei.run_status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Advancing.
    Running,
    /// Intentional pause (rate/weekly limit) — carries a resume time.
    Paused,
    /// No progress within the expected window — auto-diagnosed.
    Stalled,
    /// Unexpected death (distinct from `Failed`).
    Crashed,
    /// Waiting on a hard-block gate.
    Blocked,
    /// Terminal success.
    Done,
    /// Terminal failure verdict.
    Failed,
}

impl RunStatus {
    /// Every variant, in DDL declaration order.
    pub const ALL: [RunStatus; 7] = [
        RunStatus::Running,
        RunStatus::Paused,
        RunStatus::Stalled,
        RunStatus::Crashed,
        RunStatus::Blocked,
        RunStatus::Done,
        RunStatus::Failed,
    ];

    /// The `sensei.run_status` enum string. MUST match `run_status.ddl`.
    pub fn as_db_str(&self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Paused => "paused",
            RunStatus::Stalled => "stalled",
            RunStatus::Crashed => "crashed",
            RunStatus::Blocked => "blocked",
            RunStatus::Done => "done",
            RunStatus::Failed => "failed",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        RunStatus::ALL.into_iter().find(|v| v.as_db_str() == s)
    }

    /// Terminal states carry no further progress.
    pub fn is_terminal(&self) -> bool {
        matches!(self, RunStatus::Done | RunStatus::Failed)
    }

    /// States that need the human (drives the "needs you" band).
    pub fn needs_attention(&self) -> bool {
        matches!(self, RunStatus::Blocked | RunStatus::Stalled | RunStatus::Crashed)
    }
}

/// A plan step's state (a phase or, nested, a step). Matches `dojo.segment_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    Pending,
    Active,
    Done,
    Skipped,
    Failed,
    Blocked,
    NeedsReview,
}

impl StepState {
    pub const ALL: [StepState; 7] = [
        StepState::Pending,
        StepState::Active,
        StepState::Done,
        StepState::Skipped,
        StepState::Failed,
        StepState::Blocked,
        StepState::NeedsReview,
    ];

    /// MUST match `segment_state.ddl`.
    pub fn as_db_str(&self) -> &'static str {
        match self {
            StepState::Pending => "pending",
            StepState::Active => "active",
            StepState::Done => "done",
            StepState::Skipped => "skipped",
            StepState::Failed => "failed",
            StepState::Blocked => "blocked",
            StepState::NeedsReview => "needs_review",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        StepState::ALL.into_iter().find(|v| v.as_db_str() == s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_status_db_strings_match_ddl() {
        let expected = ["running", "paused", "stalled", "crashed", "blocked", "done", "failed"];
        let got: Vec<&str> = RunStatus::ALL.iter().map(|v| v.as_db_str()).collect();
        assert_eq!(got, expected);
        for v in RunStatus::ALL {
            assert_eq!(RunStatus::from_db_str(v.as_db_str()), Some(v));
            assert_eq!(serde_json::to_string(&v).unwrap(), format!("\"{}\"", v.as_db_str()));
        }
        assert_eq!(RunStatus::from_db_str("nope"), None);
    }

    #[test]
    fn run_status_helpers() {
        assert!(RunStatus::Done.is_terminal());
        assert!(RunStatus::Failed.is_terminal());
        assert!(!RunStatus::Running.is_terminal());
        assert!(RunStatus::Blocked.needs_attention());
        assert!(RunStatus::Stalled.needs_attention());
        assert!(RunStatus::Crashed.needs_attention());
        assert!(!RunStatus::Running.needs_attention());
        assert!(!RunStatus::Paused.needs_attention());
    }

    #[test]
    fn segment_round_trips_phase_and_gate() {
        let seg = RelaySegment {
            content: "ship it".into(),
            state: StepState::Active,
            phase: Some("build".into()),
            gate: Some(GateSeverity::Blocking),
        };
        let json = serde_json::to_string(&seg).unwrap();
        let back: RelaySegment = serde_json::from_str(&json).unwrap();
        assert_eq!(back, seg);
    }

    #[test]
    fn segment_carries_plan_metadata_and_omits_none() {
        let seg = RelaySegment::new("publish", StepState::Pending);
        let v = serde_json::to_value(&seg).unwrap();
        assert!(v.get("phase").is_none(), "absent phase is omitted, not null: {v}");
        assert!(v.get("gate").is_none(), "absent gate is omitted, not null: {v}");
        assert_eq!(v["content"], "publish");
        let with_meta = RelaySegment {
            phase: Some("release".into()),
            gate: Some(GateSeverity::Advisory),
            ..seg
        };
        let v2 = serde_json::to_value(&with_meta).unwrap();
        assert_eq!(v2["phase"], "release");
        assert_eq!(v2["gate"], "advisory");
    }

    #[test]
    fn gate_severity_db_strings_match_ddl() {
        let expected = ["blocking", "advisory"];
        let got: Vec<&str> = GateSeverity::ALL.iter().map(|v| v.as_db_str()).collect();
        assert_eq!(got, expected);
        for v in GateSeverity::ALL {
            assert_eq!(GateSeverity::from_db_str(v.as_db_str()), Some(v));
        }
        assert_eq!(GateSeverity::from_db_str("nope"), None);
    }

    #[test]
    fn relay_inbox_kind_db_strings_match_ddl() {
        let expected = ["approval", "decision", "chat", "nudge", "stall"];
        let got: Vec<&str> = RelayInboxKind::ALL.iter().map(|v| v.as_db_str()).collect();
        assert_eq!(got, expected);
        for v in RelayInboxKind::ALL {
            assert_eq!(RelayInboxKind::from_db_str(v.as_db_str()), Some(v));
        }
        assert_eq!(RelayInboxKind::from_db_str("nope"), None);
    }

    #[test]
    fn relay_message_direction_db_strings_match_ddl() {
        let expected = ["agent_to_human", "human_to_agent"];
        let got: Vec<&str> = RelayMessageDirection::ALL.iter().map(|v| v.as_db_str()).collect();
        assert_eq!(got, expected);
        for v in RelayMessageDirection::ALL {
            assert_eq!(RelayMessageDirection::from_db_str(v.as_db_str()), Some(v));
        }
        assert_eq!(RelayMessageDirection::from_db_str("nope"), None);
    }

    #[test]
    fn relay_inbox_status_db_strings_match_ddl() {
        let expected = ["pending", "answered", "expired", "superseded"];
        let got: Vec<&str> = RelayInboxStatus::ALL.iter().map(|v| v.as_db_str()).collect();
        assert_eq!(got, expected);
        for v in RelayInboxStatus::ALL {
            assert_eq!(RelayInboxStatus::from_db_str(v.as_db_str()), Some(v));
        }
        assert_eq!(RelayInboxStatus::from_db_str("nope"), None);
    }

    #[test]
    fn step_state_db_strings_match_ddl() {
        let expected =
            ["pending", "active", "done", "skipped", "failed", "blocked", "needs_review"];
        let got: Vec<&str> = StepState::ALL.iter().map(|v| v.as_db_str()).collect();
        assert_eq!(got, expected);
        for v in StepState::ALL {
            assert_eq!(StepState::from_db_str(v.as_db_str()), Some(v));
        }
    }
}

/// How a gate interrupts a run (`dojo.gate_severity`, `gate_severity.ddl`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateSeverity {
    /// A hard block — halts the unit until answered.
    Blocking,
    /// A logged reasoned assumption, reviewed async (never halts).
    Advisory,
}

impl GateSeverity {
    pub const ALL: [GateSeverity; 2] = [GateSeverity::Blocking, GateSeverity::Advisory];

    pub fn as_db_str(&self) -> &'static str {
        match self {
            GateSeverity::Blocking => "blocking",
            GateSeverity::Advisory => "advisory",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        GateSeverity::ALL.iter().copied().find(|v| v.as_db_str() == s)
    }
}

/// What a Relay inbox row asks for (`dojo.relay_inbox_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayInboxKind {
    /// A blocking OK/deny gate.
    Approval,
    /// A 3–4-option (+ free-text) choice.
    Decision,
    /// A free-form message in the live session.
    Chat,
    /// An unsolicited human→agent steer/unstick.
    Nudge,
    /// The engine surfacing a detected stall for the human.
    Stall,
}

impl RelayInboxKind {
    pub const ALL: [RelayInboxKind; 5] = [
        RelayInboxKind::Approval,
        RelayInboxKind::Decision,
        RelayInboxKind::Chat,
        RelayInboxKind::Nudge,
        RelayInboxKind::Stall,
    ];

    pub fn as_db_str(&self) -> &'static str {
        match self {
            RelayInboxKind::Approval => "approval",
            RelayInboxKind::Decision => "decision",
            RelayInboxKind::Chat => "chat",
            RelayInboxKind::Nudge => "nudge",
            RelayInboxKind::Stall => "stall",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        RelayInboxKind::ALL.iter().copied().find(|v| v.as_db_str() == s)
    }
}

/// Which way a Relay inbox row flows (`dojo.relay_message_direction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayMessageDirection {
    /// The daemon asking (gate, decision, stall).
    AgentToHuman,
    /// The person answering or steering (reply, nudge, chat).
    HumanToAgent,
}

impl RelayMessageDirection {
    pub const ALL: [RelayMessageDirection; 2] =
        [RelayMessageDirection::AgentToHuman, RelayMessageDirection::HumanToAgent];

    pub fn as_db_str(&self) -> &'static str {
        match self {
            RelayMessageDirection::AgentToHuman => "agent_to_human",
            RelayMessageDirection::HumanToAgent => "human_to_agent",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        RelayMessageDirection::ALL.iter().copied().find(|v| v.as_db_str() == s)
    }
}

/// Lifecycle of a Relay inbox row (`dojo.relay_inbox_status`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayInboxStatus {
    /// Awaiting the human.
    #[default]
    Pending,
    /// A reply was recorded (the daemon consumes it to continue).
    Answered,
    /// Timed out unanswered (advisory items may lapse).
    Expired,
    /// Replaced by a newer row for the same point.
    Superseded,
}

impl RelayInboxStatus {
    pub const ALL: [RelayInboxStatus; 4] = [
        RelayInboxStatus::Pending,
        RelayInboxStatus::Answered,
        RelayInboxStatus::Expired,
        RelayInboxStatus::Superseded,
    ];

    pub fn as_db_str(&self) -> &'static str {
        match self {
            RelayInboxStatus::Pending => "pending",
            RelayInboxStatus::Answered => "answered",
            RelayInboxStatus::Expired => "expired",
            RelayInboxStatus::Superseded => "superseded",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        RelayInboxStatus::ALL.iter().copied().find(|v| v.as_db_str() == s)
    }
}

/// One outline segment on the wire: a plan step the relay publishes and
/// the host renders. Content + state always; phase and gate only when
/// the publishing side states them (omitted, never null, when absent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelaySegment {
    pub content: String,
    pub state: StepState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<GateSeverity>,
}

impl RelaySegment {
    /// A bare segment: content + state, no phase, no gate.
    pub fn new(content: impl Into<String>, state: StepState) -> Self {
        Self { content: content.into(), state, phase: None, gate: None }
    }
}
