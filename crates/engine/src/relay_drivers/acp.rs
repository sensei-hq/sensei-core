//! The ACP observe driver (sensei-core#95).
//!
//! Zero-knowledge by construction: ONLY a plan entry's `content` and
//! its mapped `SegmentState` cross the boundary into relay segments.
//! Tool-call payloads (raw input/output, code, args), message chunks
//! and thought chunks are never read — the projection below does not
//! look at them, and the tests pin that by carrying canary strings in
//! those fields and asserting they appear nowhere in the output.
//!
//! Drive-over-ACP is deferred (P5.2b in the design): `drive_step`
//! returns Unsupported, today and by type.

pub use dojo_protocol::runs::RelaySegment;
use dojo_protocol::runs::StepState;

use super::trait_def::{DriveCapability, DriveStepError, DriveStepOutcome, RunDriver};

/// One entry of an ACP plan update, as the protocol states it.
///
/// `meta` and `detail` are carried so the boundary is honest about what
/// it refuses: the projection drops both, deliberately.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PlanEntry {
    pub content: String,
    pub status: AcpPlanStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The ACP plan-entry statuses (`agent-client-protocol` 1.x).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpPlanStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
    Failed,
}

impl AcpPlanStatus {
    /// The segment state an entry's status maps to. Covers every ACP
    /// status — an unmapped status must never silently become pending.
    pub fn to_segment_state(self) -> StepState {
        match self {
            AcpPlanStatus::Pending => StepState::Pending,
            AcpPlanStatus::InProgress => StepState::Active,
            AcpPlanStatus::Completed => StepState::Done,
            AcpPlanStatus::Cancelled => StepState::Skipped,
            AcpPlanStatus::Failed => StepState::Failed,
        }
    }
}

/// A session update from an ACP agent. Only `Plan` projects; every
/// other variant carries payloads the boundary must never workspace.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionUpdate {
    Plan {
        entries: Vec<PlanEntry>,
    },
    /// A tool call's lifecycle update. `raw_input`/`raw_output` hold
    /// whatever the agent ran (code, args, diffs) — never projected.
    ToolCallUpdate {
        title: String,
        raw_input: String,
        raw_output: String,
    },
    /// A tool-call delta variant (partial output streaming in).
    ToolCallUpdateVariant {
        raw_output: String,
    },
    /// An assistant message chunk.
    MessageChunk {
        text: String,
    },
    /// A thought/reasoning chunk.
    ThoughtChunk {
        text: String,
    },
}

/// Project one session update into relay segments.
///
/// `Plan` maps entry-by-entry (content + mapped state, nothing else);
/// every other variant projects to NOTHING — the zero-knowledge rule.
pub fn acp_update_to_segments(update: &SessionUpdate) -> Vec<RelaySegment> {
    match update {
        SessionUpdate::Plan { entries } => entries
            .iter()
            .map(|e| RelaySegment::new(e.content.clone(), e.status.to_segment_state()))
            .collect(),
        SessionUpdate::ToolCallUpdate { .. }
        | SessionUpdate::ToolCallUpdateVariant { .. }
        | SessionUpdate::MessageChunk { .. }
        | SessionUpdate::ThoughtChunk { .. } => Vec::new(),
    }
}

/// The ACP observe driver: maps updates, never drives.
pub struct AcpObserveDriver;

impl AcpObserveDriver {
    /// Run the pure mapping for one update (the observe path).
    pub fn observe_update(&self, update: &SessionUpdate) -> Vec<RelaySegment> {
        acp_update_to_segments(update)
    }
}

impl RunDriver for AcpObserveDriver {
    fn id(&self) -> String {
        "acp".to_string()
    }

    fn capability(&self) -> DriveCapability {
        DriveCapability::Acp
    }

    fn drive_step(&self) -> Result<DriveStepOutcome, DriveStepError> {
        Err(DriveStepError::Unsupported { reason: "observe only — drive-over-ACP is deferred" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(content: &str, status: AcpPlanStatus) -> PlanEntry {
        PlanEntry {
            content: content.to_string(),
            status,
            meta: Some("meta-canary".to_string()),
            detail: Some("detail-canary".to_string()),
        }
    }

    #[test]
    fn plan_update_maps_entries_to_segments_with_state() {
        let update = SessionUpdate::Plan {
            entries: vec![
                entry("scan the repo", AcpPlanStatus::Completed),
                entry("write the walk", AcpPlanStatus::InProgress),
                entry("publish", AcpPlanStatus::Pending),
            ],
        };
        let segments = acp_update_to_segments(&update);
        assert_eq!(
            segments,
            vec![
                RelaySegment::new("scan the repo", StepState::Done),
                RelaySegment::new("write the walk", StepState::Active),
                RelaySegment::new("publish", StepState::Pending),
            ]
        );
    }

    #[test]
    fn empty_plan_maps_to_empty_outline() {
        let segments = acp_update_to_segments(&SessionUpdate::Plan { entries: vec![] });
        assert!(segments.is_empty());
    }

    #[test]
    fn plan_entry_state_covers_all_statuses() {
        assert_eq!(AcpPlanStatus::Pending.to_segment_state(), StepState::Pending);
        assert_eq!(AcpPlanStatus::InProgress.to_segment_state(), StepState::Active);
        assert_eq!(AcpPlanStatus::Completed.to_segment_state(), StepState::Done);
        assert_eq!(AcpPlanStatus::Cancelled.to_segment_state(), StepState::Skipped);
        assert_eq!(AcpPlanStatus::Failed.to_segment_state(), StepState::Failed);
    }

    #[test]
    fn plan_projection_carries_only_content_no_meta_no_detail() {
        let update =
            SessionUpdate::Plan { entries: vec![entry("ship it", AcpPlanStatus::Pending)] };
        let segments = acp_update_to_segments(&update);
        assert_eq!(segments.len(), 1);
        let rendered = format!("{:?}", segments);
        assert!(!rendered.contains("meta-canary"), "meta must not cross: {rendered}");
        assert!(!rendered.contains("detail-canary"), "detail must not cross: {rendered}");
        assert!(rendered.contains("ship it"));
    }

    #[test]
    fn tool_call_update_never_projects_code_or_args() {
        let update = SessionUpdate::ToolCallUpdate {
            title: "run tests".into(),
            raw_input: "CANARY-INPUT rm -rf /".into(),
            raw_output: "CANARY-OUTPUT secret".into(),
        };
        let segments = acp_update_to_segments(&update);
        assert!(segments.is_empty(), "tool calls workspace nothing: {segments:?}");
    }

    #[test]
    fn tool_call_update_variant_never_projects() {
        let update = SessionUpdate::ToolCallUpdateVariant { raw_output: "CANARY".into() };
        assert!(acp_update_to_segments(&update).is_empty());
    }

    #[test]
    fn message_and_thought_chunks_never_project() {
        assert!(
            acp_update_to_segments(&SessionUpdate::MessageChunk { text: "hi".into() }).is_empty()
        );
        assert!(
            acp_update_to_segments(&SessionUpdate::ThoughtChunk { text: "hm".into() }).is_empty()
        );
    }

    #[test]
    fn id_is_acp_and_capability_is_acp() {
        let d = AcpObserveDriver;
        assert_eq!(d.id(), "acp");
        assert_eq!(d.capability(), DriveCapability::Acp);
    }

    #[test]
    fn observe_update_runs_the_pure_mapping() {
        let d = AcpObserveDriver;
        let update = SessionUpdate::Plan { entries: vec![entry("only", AcpPlanStatus::Pending)] };
        assert_eq!(d.observe_update(&update), acp_update_to_segments(&update));
    }

    #[test]
    fn drive_step_is_unsupported_observe_only() {
        let d = AcpObserveDriver;
        assert_eq!(
            d.drive_step(),
            Err(DriveStepError::Unsupported {
                reason: "observe only — drive-over-ACP is deferred"
            })
        );
    }
    #[test]
    fn session_update_round_trips_and_omits_none() {
        let update = SessionUpdate::Plan {
            entries: vec![PlanEntry {
                content: "ship".into(),
                status: AcpPlanStatus::InProgress,
                meta: None,
                detail: None,
            }],
        };
        let v = serde_json::to_value(&update).unwrap();
        let entry = &v["entries"][0];
        assert!(
            entry.get("meta").is_none() && entry.get("detail").is_none(),
            "None omitted: {entry}"
        );
        let back: SessionUpdate = serde_json::from_value(v).unwrap();
        assert_eq!(back, update);
    }
}
