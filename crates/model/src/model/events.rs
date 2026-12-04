//! StateEvent types for SSE — matches the app's StateEvent<T> interface.
#![allow(dead_code)]
//!
//! Single event shape for all SSE streams. Entity field routes to the right
//! state context on the client side.

use serde::Serialize;

/// A coded error on a terminal frame. `code` is the stable kebab-case
/// identity alerting maps on; `message` is the human reason.
#[derive(Debug, Clone, Serialize)]
pub struct FrameError {
    pub code: String,
    pub message: String,
}

/// Generic state event matching the app's StateEvent<T> interface.
///
/// `key` is REQUIRED: the stable id a client keys rows and dedupes
/// reconnects by (ids everywhere, folder paths for folders — row uuids die
/// on re-index). `done`/`error` mark terminal frames explicitly and omit
/// from the wire when unset.
#[derive(Debug, Clone, Serialize)]
pub struct StateEvent {
    pub action: Action,
    pub entity: String,
    pub key: String,
    pub data: serde_json::Value,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<FrameError>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Add,
    Update,
    Remove,
    Set,
}

// ── Workspace entity ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct ScanWorkspace {
    pub id: String,
    pub name: String,
    pub status: WorkspaceStatus,
    pub folders: Vec<ScanWorkspaceFolder>,
    #[serde(rename = "autoDetected")]
    pub auto_detected: bool,
    pub confidence: Confidence,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceStatus {
    Scanning,
    Indexing,
    Active,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

// ── Folder entity (separate from workspace) ───────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct ScanFolder {
    pub id: String,
    #[serde(rename = "workspaceId")]
    pub workspace_id: String,
    pub name: String,
    pub path: String,
    pub kind: FolderKind,
    pub stack: Vec<String>,
    #[serde(rename = "filesTotal")]
    pub files_total: u32,
    #[serde(rename = "filesCompleted")]
    pub files_completed: u32,
    pub status: FolderStatus,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderKind {
    Git,
    /// A manifest-bearing build unit inside a repo. Mirrors
    /// `sensei.folder_kind`'s `module`; was `WorkspaceMember` until membership
    /// moved to `folders.workspace_root_id`, where it belongs — whether a
    /// workspace declares a module is a relationship, not what the folder is.
    Module,
    Subtree,
    /// Non-git, no git siblings. Written only by v1 scan paths and retiring
    /// with them. `Sibling` was alongside it until `sensei.folder_kind` lost
    /// the value — nothing produced it, so nothing could deserialise into it.
    Standalone,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderStatus {
    Discovered,
    Queued,
    Indexing,
    Indexed,
    Failed,
    Deferred,
}

/// Kept for backward compat with workspace events that include inline folders.
#[derive(Debug, Clone, Serialize)]
pub struct ScanWorkspaceFolder {
    pub id: String,
    pub name: String,
    pub path: String,
    pub stack: Vec<String>,
    #[serde(rename = "filesTotal")]
    pub files_total: u32,
    #[serde(rename = "filesCompleted")]
    pub files_completed: u32,
    pub status: FolderStatus,
}

// ── Assistant entity ────────────────────────────────────────────────────────

/// Status of a single assistant part during a configure or remove run.
/// Mirrors the `PART_STATUS` vocabulary the wizard's AssistantCard reads.
/// `Idle` is the resting/empty state — the daemon never emits it (the UI
/// derives "idle" from a missing or pre-configure state) but it's part of
/// the enum so the type round-trips cleanly through serde with the app.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantPartStatus {
    Idle,
    Configuring,
    Done,
    Error,
}

/// Per-part status transition for one family in flight. The daemon emits
/// one event per (family × part × transition); the app's AssistantState
/// reducer keys on `family + part` to update its chip.
#[derive(Debug, Clone, Serialize)]
pub struct AssistantPartEvent {
    pub family: String,
    pub part: String,
    pub status: AssistantPartStatus,
    /// Per-part error message when `status == Error`. `None` otherwise.
    /// The aggregated family-level error (shown under the chips) is
    /// derived on the client by joining whichever parts hold messages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ── Activity entity ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct ActivityEvent {
    pub id: String,
    pub level: ActivityLevel,
    pub message: String,
    pub elapsed: f64,
    pub timestamp: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityLevel {
    Discover,
    Queue,
    Process,
    Info,
    Success,
    Error,
}

// ── Constructors ────────────────────────────────────────────────────────────

impl StateEvent {
    /// The one constructor: every emitter names its key. `done`/`error`
    /// default unset; terminal emitters mark them via [`Self::done`] /
    /// [`Self::failed`].
    pub fn new(action: Action, entity: &str, key: String, data: serde_json::Value) -> Self {
        Self { action, entity: entity.into(), key, data, done: false, error: None }
    }

    /// Mark this frame terminal (success): the unit it names will emit no
    /// more frames.
    pub fn done(mut self) -> Self {
        self.done = true;
        self
    }

    /// Mark this frame terminal (failure) with a coded reason.
    pub fn failed(mut self, code: &str, message: &str) -> Self {
        self.done = true;
        self.error = Some(FrameError { code: code.into(), message: message.into() });
        self
    }

    pub fn workspace_add(workspace: ScanWorkspace) -> Self {
        let key = workspace.id.clone();
        Self::new(Action::Add, "workspace", key, serde_json::to_value(&workspace).unwrap())
    }

    pub fn workspace_update(workspace: ScanWorkspace) -> Self {
        let key = workspace.id.clone();
        Self::new(Action::Update, "workspace", key, serde_json::to_value(&workspace).unwrap())
    }

    pub fn workspace_remove(id: &str) -> Self {
        Self::new(Action::Remove, "workspace", id.to_string(), serde_json::json!({ "id": id }))
    }

    pub fn folder_add(folder: ScanFolder) -> Self {
        let key = folder.path.clone();
        Self::new(Action::Add, "folder", key, serde_json::to_value(&folder).unwrap())
    }

    pub fn folder_update(folder: ScanFolder) -> Self {
        let key = folder.path.clone();
        Self::new(Action::Update, "folder", key, serde_json::to_value(&folder).unwrap())
    }

    pub fn activity(event: ActivityEvent) -> Self {
        let key = event.id.clone();
        Self::new(Action::Add, "activity", key, serde_json::to_value(&event).unwrap())
    }

    pub fn assistant_part(event: AssistantPartEvent) -> Self {
        let key = format!("{}:{}", event.family, event.part);
        Self::new(Action::Update, "assistant", key, serde_json::to_value(&event).unwrap())
    }
}

impl ActivityEvent {
    pub fn new(level: ActivityLevel, message: &str, elapsed: f64) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        Self {
            id: format!(
                "a{}_{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis(),
                seq
            ),
            level,
            message: message.to_string(),
            elapsed,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every emitter names its frame key: the stable id a client keys rows
    /// and dedupes reconnects by. Paths for folders (uuids die on re-index),
    /// ids everywhere else.
    #[test]
    fn every_helper_names_its_key() {
        let ws = ScanWorkspace {
            id: "w1".into(),
            name: "Lumen".into(),
            status: WorkspaceStatus::Active,
            folders: vec![],
            auto_detected: true,
            confidence: Confidence::High,
        };
        assert_eq!(StateEvent::workspace_add(ws.clone()).key, "w1");
        assert_eq!(StateEvent::workspace_remove("w9").key, "w9");
        let folder = ScanFolder {
            id: "f1".into(),
            workspace_id: "w1".into(),
            name: "app".into(),
            path: "/code/app".into(),
            kind: FolderKind::Git,
            stack: vec![],
            files_total: 0,
            files_completed: 0,
            status: FolderStatus::Indexed,
        };
        assert_eq!(StateEvent::folder_update(folder).key, "/code/app");
        let act = ActivityEvent::new(ActivityLevel::Discover, "found", 0.1);
        let act_id = act.id.clone();
        assert_eq!(StateEvent::activity(act).key, act_id);
    }

    /// Terminal frames say so explicitly; ordinary frames omit the markers.
    #[test]
    fn terminal_markers_serialize_only_when_set() {
        let live = || StateEvent::new(Action::Add, "job", "message".into(), serde_json::json!({}));
        let json = serde_json::to_value(live()).unwrap();
        assert!(json.get("done").is_none() && json.get("error").is_none());
        let done = live().done();

        assert_eq!(serde_json::to_value(&done).unwrap()["done"], true);
        let failed = live().failed("watchdog-timeout", "budget exceeded");
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["done"], true);
        assert_eq!(json["error"]["code"], "watchdog-timeout");
    }

    #[test]
    fn activity_event_serializes() {
        let evt = ActivityEvent::new(ActivityLevel::Discover, "~/code · found root", 0.12);
        let json = serde_json::to_value(&evt).unwrap();
        assert_eq!(json["level"], "discover");
        assert_eq!(json["message"], "~/code · found root");
        assert!(json["elapsed"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn state_event_activity_format() {
        let evt = StateEvent::activity(ActivityEvent::new(
            ActivityLevel::Queue,
            "app · 842 files queued",
            0.38,
        ));
        let json = serde_json::to_value(&evt).unwrap();
        assert_eq!(json["action"], "add");
        assert_eq!(json["entity"], "activity");
        assert_eq!(json["data"]["level"], "queue");
    }

    #[test]
    fn state_event_workspace_add() {
        let proj = ScanWorkspace {
            id: "p1".into(),
            name: "Lumen".into(),
            status: WorkspaceStatus::Scanning,
            folders: vec![ScanWorkspaceFolder {
                id: "f1".into(),
                name: "app".into(),
                path: "/code/app".into(),
                stack: vec!["typescript".into()],
                files_total: 842,
                files_completed: 0,
                status: FolderStatus::Discovered,
            }],
            auto_detected: true,
            confidence: Confidence::High,
        };
        let evt = StateEvent::workspace_add(proj);
        let json = serde_json::to_value(&evt).unwrap();
        assert_eq!(json["action"], "add");
        assert_eq!(json["entity"], "workspace");
        assert_eq!(json["data"]["name"], "Lumen");
        assert_eq!(json["data"]["folders"][0]["filesTotal"], 842);
        assert_eq!(json["data"]["autoDetected"], true);
    }

    #[test]
    fn state_event_workspace_remove() {
        let evt = StateEvent::workspace_remove("p1");
        let json = serde_json::to_value(&evt).unwrap();
        assert_eq!(json["action"], "remove");
        assert_eq!(json["entity"], "workspace");
        assert_eq!(json["data"]["id"], "p1");
    }

    #[test]
    fn folder_status_serializes_snake_case() {
        let json = serde_json::to_value(FolderStatus::Indexed).unwrap();
        assert_eq!(json, "indexed");
    }

    #[test]
    fn workspace_status_serializes_snake_case() {
        let json = serde_json::to_value(WorkspaceStatus::Active).unwrap();
        assert_eq!(json, "active");
    }

    fn ids() -> (uuid::Uuid, uuid::Uuid) {
        (
            uuid::Uuid::parse_str("01a1c5e8-2117-7351-9818-700adc3c08f5").unwrap(),
            uuid::Uuid::parse_str("01a1c5e6-06a5-7d12-9f38-267a671a28f9").unwrap(),
        )
    }

    #[tokio::test]
    async fn broadcast_channel_delivers_events() {
        let (tx, mut rx) = tokio::sync::broadcast::channel::<StateEvent>(64);

        tx.send(StateEvent::activity(ActivityEvent::new(
            ActivityLevel::Discover,
            "~/code · found root",
            0.12,
        )))
        .unwrap();
        tx.send(StateEvent::activity(ActivityEvent::new(
            ActivityLevel::Discover,
            "~/code/app · found git repo",
            0.18,
        )))
        .unwrap();
        tx.send(StateEvent::workspace_add(ScanWorkspace {
            id: "p1".into(),
            name: "test".into(),
            status: WorkspaceStatus::Scanning,
            folders: vec![ScanWorkspaceFolder {
                id: "f1".into(),
                name: "app".into(),
                path: "/code/app".into(),
                stack: vec!["rust".into()],
                files_total: 5,
                files_completed: 0,
                status: FolderStatus::Discovered,
            }],
            auto_detected: true,
            confidence: Confidence::High,
        }))
        .unwrap();
        tx.send(StateEvent::activity(ActivityEvent::new(
            ActivityLevel::Success,
            "scan complete",
            0.50,
        )))
        .unwrap();

        // Drain and validate
        let mut events = vec![];
        while let Ok(evt) = rx.try_recv() {
            events.push(evt);
        }

        assert_eq!(events.len(), 4);

        // Activity events
        let activities: Vec<_> = events.iter().filter(|e| e.entity == "activity").collect();
        assert_eq!(activities.len(), 3);
        assert_eq!(activities[0].data["level"], "discover");
        assert_eq!(activities[2].data["level"], "success");

        // Workspace events
        let workspaces: Vec<_> = events.iter().filter(|e| e.entity == "workspace").collect();
        assert_eq!(workspaces.len(), 1);
        assert_eq!(workspaces[0].data["name"], "test");
        assert_eq!(workspaces[0].data["folders"][0]["stack"][0], "rust");
    }

    #[tokio::test]
    async fn events_write_to_jsonl() {
        let events = vec![
            StateEvent::activity(ActivityEvent::new(ActivityLevel::Discover, "found root", 0.1)),
            StateEvent::activity(ActivityEvent::new(ActivityLevel::Queue, "app · 5 files", 0.2)),
            StateEvent::workspace_add(ScanWorkspace {
                id: "p1".into(),
                name: "proj".into(),
                status: WorkspaceStatus::Active,
                folders: vec![],
                auto_detected: true,
                confidence: Confidence::High,
            }),
            StateEvent::activity(ActivityEvent::new(ActivityLevel::Success, "done", 0.5)),
        ];

        let tmp = tempfile::NamedTempFile::new().unwrap();
        let mut content = String::new();
        for evt in &events {
            content.push_str(&serde_json::to_string(evt).unwrap());
            content.push('\n');
        }
        std::fs::write(tmp.path(), &content).unwrap();

        // Read back and validate
        let lines: Vec<&str> = content.trim().lines().collect();
        assert_eq!(lines.len(), 4);

        for line in &lines {
            let parsed: serde_json::Value = serde_json::from_str(line).unwrap();
            assert!(parsed["action"].is_string());
            assert!(parsed["entity"].is_string());
            assert!(parsed["data"].is_object());
        }
    }
}
