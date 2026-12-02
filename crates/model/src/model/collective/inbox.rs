//! The dōjō inbox's rows and items, and the order the Upgrades list shows
//! them in. Pulling and applying artifacts is [`crate::collective::inbox`].

use dojo_protocol::{ArtifactScope, Attribution, PulledArtifact};
use uuid::Uuid;

/// An artifact about to be mirrored into `sensei.dojo_inbox` as `pending`.
#[derive(Debug, Clone)]
pub struct InboxRow {
    pub membership_id: Uuid,
    pub artifact_seq: i64,
    pub signature: String,
    pub remote_id: String,
    /// `dojo.artifact_kind` string (`principle | pattern | …`).
    pub kind: String,
    pub title: String,
    pub body: String,
    pub scope: ArtifactScope,
    pub attribution: Attribution,
}
impl InboxRow {
    pub fn from_pulled(membership_id: Uuid, p: &PulledArtifact) -> Self {
        let a = &p.artifact;
        InboxRow {
            membership_id,
            artifact_seq: p.seq,
            signature: a.signature.clone(),
            remote_id: p.id.clone(),
            kind: a.kind.as_db_str().to_string(),
            title: a.title.clone(),
            body: a.body.clone(),
            scope: a.scope.clone(),
            attribution: a.attribution.clone(),
        }
    }
}

/// One inbox item as loaded for Apply and surfaced on `GET /api/upgrades`. The
/// serialized shape follows `screen/observatory-upgrades.md`
/// (`{id, type, title, body, scope, attribution, received_at, state}`).
#[derive(Debug, Clone, serde::Serialize)]
pub struct InboxItem {
    pub id: Uuid,
    pub membership_id: Uuid,
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub body: String,
    pub scope: ArtifactScope,
    pub attribution: Attribution,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied_memory_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub received_at: Option<String>,
    /// The dedup signature — internal (never serialized to the API).
    #[serde(skip)]
    pub artifact_signature: String,
}

/// Order + filter the inbox for the default Upgrades list: drop muted items
/// (unless `include_muted`), float pinned to the top, then newest-first. Pure so
/// the "mute hides / pin floats" contract is unit-tested without a database and is
/// the single ordering both the Pg list and tests use.
pub fn order_and_filter(mut items: Vec<InboxItem>, include_muted: bool) -> Vec<InboxItem> {
    if !include_muted {
        items.retain(|i| i.state != "muted");
    }
    items.sort_by(|a, b| {
        let pinned = |i: &InboxItem| u8::from(i.state == "pinned");
        // pinned first (desc), then most-recent first (desc on the RFC-3339 text).
        pinned(b).cmp(&pinned(a)).then_with(|| b.received_at.cmp(&a.received_at))
    });
    items
}

/// Unread = items still awaiting a decision (`pending`). Pinned/applied/muted have
/// been acted on. Drives the Upgrades `unread_count`.
pub fn unread_count(items: &[InboxItem]) -> usize {
    items.iter().filter(|i| i.state == "pending").count()
}
