//! The Relay inbox wire types (sensei-core#95): the durable
//! live-interaction rows (`dojo.relay_inbox`) and the operations a
//! client performs on them — pull with a monotonic cursor, reply,
//! ack. Payloads carry the stripped prompt + form schema, NEVER code
//! or diffs (the DDL comment is the contract); these types hold
//! `serde_json::Value` for payload/reply precisely so no code-shaped
//! field can sneak onto the wire by construction here.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::runs::{RelayInboxKind, RelayInboxStatus, RelayMessageDirection, RelaySegment};

/// One Relay inbox row, as stored and as served.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelayInboxItem {
    pub id: Uuid,
    /// Monotonic poll cursor (the `relay_inbox_seq` sequence value).
    pub seq: i64,
    pub session_id: Uuid,
    /// The outline segment this row gates/annotates; absent for a
    /// free-standing chat/nudge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_id: Option<Uuid>,
    pub membership_id: Uuid,
    pub kind: RelayInboxKind,
    pub direction: RelayMessageDirection,
    /// Awaiting the human by default — an item deserialized without a
    /// status is a NEW item, and new items are pending.
    #[serde(default)]
    pub status: RelayInboxStatus,
    /// Stripped prompt + form schema (options/fields). Never code.
    #[serde(default)]
    pub payload: serde_json::Value,
    /// The human's response, once answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<serde_json::Value>,
}

/// A poll for inbox rows after a cursor (`seq`): resume gap-free from
/// the last seq the caller saw. `cursor: None` polls from the start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayInboxPull {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<i64>,
}

/// A human reply to one inbox row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelayReply {
    pub item_id: Uuid,
    pub body: serde_json::Value,
}

/// Acknowledgement that one inbox item was consumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayInboxAck {
    pub item_id: Uuid,
}

/// Acknowledgement that a session's held state was consumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelaySessionAck {
    pub session_id: Uuid,
}

/// Publish a run's outline segments to the relay store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelaySegmentsPublish {
    pub segments: Vec<RelaySegment>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runs::StepState;

    fn item() -> RelayInboxItem {
        RelayInboxItem {
            id: Uuid::from_u128(1),
            seq: 42,
            session_id: Uuid::from_u128(2),
            segment_id: None,
            membership_id: Uuid::from_u128(3),
            kind: RelayInboxKind::Approval,
            direction: RelayMessageDirection::AgentToHuman,
            status: RelayInboxStatus::Pending,
            payload: serde_json::json!({ "prompt": "ship it?" }),
            reply: None,
        }
    }

    #[test]
    fn inbox_item_round_trips_and_defaults_pending() {
        let item = item();
        let json = serde_json::to_string(&item).unwrap();
        let back: RelayInboxItem = serde_json::from_str(&json).unwrap();
        assert_eq!(back, item);
        // Status absent on the wire ⇒ pending (a new item).
        let stripped = json.replace("\"status\":\"pending\",", "");
        let back: RelayInboxItem = serde_json::from_str(&stripped).unwrap();
        assert_eq!(back.status, RelayInboxStatus::Pending);
        // Absent optionals stay absent, not null.
        let v = serde_json::to_value(&item).unwrap();
        assert!(v.get("segment_id").is_none() && v.get("reply").is_none(), "{v}");
    }

    #[test]
    fn inbox_pull_round_trips_with_cursor() {
        let with = RelayInboxPull { cursor: Some(99) };
        let back: RelayInboxPull =
            serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
        assert_eq!(back, with);
        let without = RelayInboxPull { cursor: None };
        let v = serde_json::to_value(&without).unwrap();
        assert!(v.get("cursor").is_none(), "no cursor omits the field: {v}");
        let back: RelayInboxPull = serde_json::from_str("{}").unwrap();
        assert_eq!(back.cursor, None);
    }

    #[test]
    fn reply_round_trips() {
        let reply = RelayReply {
            item_id: Uuid::from_u128(7),
            body: serde_json::json!({ "verdict": "approve" }),
        };
        let back: RelayReply =
            serde_json::from_str(&serde_json::to_string(&reply).unwrap()).unwrap();
        assert_eq!(back, reply);
    }

    #[test]
    fn inbox_ack_round_trips() {
        let ack = RelayInboxAck { item_id: Uuid::from_u128(8) };
        let back: RelayInboxAck =
            serde_json::from_str(&serde_json::to_string(&ack).unwrap()).unwrap();
        assert_eq!(back, ack);
    }

    #[test]
    fn session_ack_round_trips() {
        let ack = RelaySessionAck { session_id: Uuid::from_u128(9) };
        let back: RelaySessionAck =
            serde_json::from_str(&serde_json::to_string(&ack).unwrap()).unwrap();
        assert_eq!(back, ack);
    }

    #[test]
    fn segments_publish_round_trips() {
        let publish = RelaySegmentsPublish {
            segments: vec![
                RelaySegment::new("scan", StepState::Done),
                RelaySegment {
                    content: "ship".into(),
                    state: StepState::Active,
                    phase: Some("release".into()),
                    gate: Some(crate::runs::GateSeverity::Blocking),
                },
            ],
        };
        let back: RelaySegmentsPublish =
            serde_json::from_str(&serde_json::to_string(&publish).unwrap()).unwrap();
        assert_eq!(back, publish);
    }
}
