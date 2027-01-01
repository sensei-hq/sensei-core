//! Daemon-side release toggles (#549): load + verify the signed manifest,
//! hold the active module states, and gate route groups on them.
//!
//! Failure posture: a missing manifest file falls back to the embedded
//! v1 defaults compiled into the binary (loudly logged) — releases ship
//! the signed manifest, but installs packaged without one still honor
//! the v1 module states; a present-but-invalid manifest fails closed to
//! the last good one (or all-off when none was ever verified).

use sensei_foundation::toggles::{ToggleManifest, module_on};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

pub struct ToggleState {
    inner: RwLock<ToggleManifest>,
    /// Everything-on override. Only test support sets this now — a
    /// missing manifest file boots the embedded v1 defaults instead
    /// (see `load`), never this.
    all_on: bool,
    /// Explicit local choices (`toggles.local_overrides`), re-layered over
    /// every later push-down — the power-user path always wins on its box.
    local: RwLock<std::collections::BTreeMap<String, String>>,
}

/// Daemon config key holding the explicit local overrides (JSON
/// `{"module": "on"|"off"}`), and the key holding the last verified
/// push-down blob (offline last-known-good). Both are daemon-owned config —
/// never session-writable product scope.
pub const LOCAL_OVERRIDES_KEY: &str = "toggles.local_overrides";
pub const PUSHED_OVERRIDES_KEY: &str = "toggles.pushed_overrides";

/// Re-exports: the key + path helpers live in bootstrap so the MCP server
/// (a separate binary) reads the same signed file as the daemon.
pub use sensei_foundation::toggles::{
    DEV_RELEASE_PUBKEY_HEX, manifest_path, release_pubkey, using_dev_key,
};

impl ToggleState {
    pub fn is_on(&self, module: &str) -> bool {
        if self.all_on {
            return true;
        }
        module_on(&self.inner.read().unwrap(), module)
    }

    /// Load and verify the manifest at `path` against `key`.
    ///
    /// - Missing file → the embedded v1 defaults (compiled in; see
    ///   `sensei_foundation::toggles::embedded_v1_manifest`), loudly logged.
    /// - Present and valid → those states; the verified bytes are also
    ///   written to the last-good sidecar for the next fallback.
    /// - Present but invalid → last-good sidecar if it verifies, else
    ///   all-off. Both loudly logged.
    pub fn load(path: &Path, key: &ed25519_dalek::VerifyingKey) -> Self {
        match std::fs::read_to_string(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::warn!(
                    path = %path.display(),
                    "toggles: no manifest file — embedded v1 defaults"
                );
                Self {
                    inner: RwLock::new(sensei_foundation::toggles::embedded_v1_manifest()),
                    all_on: false,
                    local: Default::default(),
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, path = %path.display(), "toggles: manifest unreadable");
                Self::last_good_or_off(path, key)
            }
            Ok(text) => match Self::verified(&text, key) {
                Some(manifest) => {
                    Self::write_last_good(path, &text);
                    Self { inner: RwLock::new(manifest), all_on: false, local: Default::default() }
                }
                None => {
                    tracing::warn!(path = %path.display(), "toggles: manifest invalid — failing closed");
                    Self::last_good_or_off(path, key)
                }
            },
        }
    }

    fn verified(text: &str, key: &ed25519_dalek::VerifyingKey) -> Option<ToggleManifest> {
        let signed: sensei_foundation::toggles::SignedManifest = serde_json::from_str(text).ok()?;
        sensei_foundation::toggles::verify_manifest(&signed, key).ok().cloned()
    }

    fn last_good_path(path: &Path) -> PathBuf {
        path.with_extension("last-good.json")
    }

    fn write_last_good(path: &Path, text: &str) {
        // Best-effort: a failed write only costs the next fallback.
        let _ = std::fs::write(Self::last_good_path(path), text);
    }

    fn last_good_or_off(path: &Path, key: &ed25519_dalek::VerifyingKey) -> Self {
        let sidecar = Self::last_good_path(path);
        if let Ok(text) = std::fs::read_to_string(&sidecar)
            && let Some(manifest) = Self::verified(&text, key)
        {
            tracing::warn!(path = %sidecar.display(), "toggles: using last-good manifest");
            return Self { inner: RwLock::new(manifest), all_on: false, local: Default::default() };
        }
        tracing::warn!("toggles: no verifiable manifest — all modules off");
        Self {
            inner: RwLock::new(ToggleManifest::default()),
            all_on: false,
            local: Default::default(),
        }
    }

    /// Test-only all-on state: route/handler tests opt into everything-on
    /// explicitly; a missing manifest file boots embedded v1 defaults.
    #[cfg(any(test, feature = "test-support"))]
    pub fn all_on_for_tests() -> Self {
        Self {
            inner: RwLock::new(ToggleManifest::default()),
            all_on: true,
            local: Default::default(),
        }
    }

    /// Layer verified overrides over the manifest states (early access).
    /// Only the listed modules change; everything else keeps its manifest
    /// state. Call only with output from [`verify_overrides`]. The local
    /// layer re-applies on top, so an explicit local choice survives sync.
    pub fn apply_overrides(&self, modules: &std::collections::BTreeMap<String, String>) {
        let mut inner = self.inner.write().unwrap();
        for (module, state) in modules {
            inner.modules.insert(
                module.clone(),
                sensei_foundation::toggles::ModuleState { state: state.clone() },
            );
        }
        for (module, state) in self.local.read().unwrap().iter() {
            inner.modules.insert(
                module.clone(),
                sensei_foundation::toggles::ModuleState { state: state.clone() },
            );
        }
    }

    /// Layer the explicit local overrides (`toggles.local_overrides`, JSON
    /// `{"module": "on"|"off"}`) over every other layer. Returns the honored
    /// module ids (sorted). Unknown ids, bad states, and bad JSON are
    /// ignored — loudly (warn), never silently. Known = the loaded
    /// manifest's vocabulary plus [`ALL_MODULES`].
    pub fn apply_local(&self, text: &str) -> Vec<String> {
        let v: serde_json::Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => return local_json_skip(e),
        };
        let obj = match v.as_object() {
            Some(o) => o,
            None => {
                tracing::warn!("toggles: local overrides must be a JSON object — ignored");
                return Vec::new();
            }
        };
        // Snapshot the known vocabulary first — the read guard must drop
        // before the write guard below (same-thread read+write deadlocks).
        let manifest_ids: std::collections::HashSet<String> =
            self.inner.read().unwrap().modules.keys().cloned().collect();
        let known = |id: &str| manifest_ids.contains(id) || ALL_MODULES.contains(&id);
        let mut honored = Vec::new();
        let mut ignored = Vec::new();
        let mut local = self.local.write().unwrap();
        let mut inner = self.inner.write().unwrap();
        for (id, val) in obj {
            let state = val.as_str().unwrap_or("");
            if (state == "on" || state == "off") && known(id) {
                local.insert(id.clone(), state.to_string());
                inner.modules.insert(
                    id.clone(),
                    sensei_foundation::toggles::ModuleState { state: state.to_string() },
                );
                honored.push(id.clone());
            } else {
                ignored.push(id.clone());
            }
        }
        if !ignored.is_empty() {
            tracing::warn!(
                ignored = ?ignored,
                "toggles: local overrides ignored (unknown module or bad state)"
            );
        }
        honored.sort();
        honored
    }

    /// The locally overridden module ids (sorted), for the badge.
    pub fn local_overrides(&self) -> Vec<String> {
        self.local.read().unwrap().keys().cloned().collect()
    }

    /// Boot restore: the last verified push-down blob per tenant first
    /// (expiry honored — an expired blob restores nothing; a blob filed
    /// under another tenant's key is rejected), then the explicit local
    /// overrides on top. Every skip is logged; the manifest stands alone
    /// when both are absent or rejected.
    pub fn restore_overrides(
        &self,
        pushed_map: Option<&str>,
        local: Option<&str>,
        key: &ed25519_dalek::VerifyingKey,
        now_epoch_secs: i64,
    ) {
        if let Some(map_text) = pushed_map {
            match serde_json::from_str::<std::collections::BTreeMap<String, String>>(map_text) {
                Ok(map) => {
                    for (filed_tenant, blob) in &map {
                        match verify_overrides(blob, key, now_epoch_secs) {
                            Ok((tenant, modules))
                                if tenant == *filed_tenant && !modules.is_empty() =>
                            {
                                tracing::info!(
                                    tenant = tenant,
                                    n = modules.len(),
                                    "toggles: restored pushed overrides"
                                );
                                self.apply_overrides(&modules);
                            }
                            Ok(_) => {
                                tracing::info!(
                                    tenant = filed_tenant,
                                    "toggles: stored push-down stale or misfiled — skipped",
                                );
                            }
                            Err(e) => {
                                tracing::warn!(
                                    error = %e,
                                    tenant = filed_tenant,
                                    "toggles: stored push-down rejected — skipped"
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "toggles: stored push-down map unparseable — manifest stands"
                    );
                }
            }
        }
        if let Some(text) = local {
            let honored = self.apply_local(text);
            if !honored.is_empty() {
                tracing::warn!(honored = ?honored, "toggles: local overrides active");
            }
        }
    }
}

/// Canonical overrides bytes, shared verbatim with the dojo signer
/// (`canonicalOverrides`): top-level keys sorted (expires_at, modules,
/// tenant), module keys sorted, no whitespace. Built explicitly — never
/// through `Value` serialization, which keeps wire order here
/// (preserve_order). The cross-language vector tests pin this.
pub fn canonical_overrides(
    tenant: &str,
    modules: &std::collections::BTreeMap<String, String>,
    expires_at: &str,
) -> String {
    let scalar = |s: &str| serde_json::to_string(s).unwrap_or_default();
    let modules = modules
        .iter()
        .map(|(k, val)| format!("{}:{}", scalar(k), scalar(val)))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"expires_at\":{},\"modules\":{{{}}},\"tenant\":{}}}",
        scalar(expires_at),
        modules,
        scalar(tenant)
    )
}

/// Verify a tenant overrides blob (JSON text) against the release key and
/// return `(tenant, module states)` — or an empty map when the blob is
/// expired (expiry reverts silently, by design). Any other failure
/// (unparseable, bad signature) is an error the caller must fail closed
/// on. Callers must check the returned tenant matches the requested one.
pub fn verify_overrides(
    blob_json: &str,
    key: &ed25519_dalek::VerifyingKey,
    now_epoch_secs: i64,
) -> Result<(String, std::collections::BTreeMap<String, String>), String> {
    let v: serde_json::Value =
        serde_json::from_str(blob_json).map_err(|e| format!("overrides unparseable: {e}"))?;
    let expires_at = v.get("expires_at").and_then(|e| e.as_str()).unwrap_or("");
    let expired = chrono::DateTime::parse_from_rfc3339(expires_at)
        .map(|dt| dt.timestamp() <= now_epoch_secs)
        .unwrap_or(true);
    if expired {
        return Ok((String::new(), std::collections::BTreeMap::new()));
    }
    let tenant = v.get("tenant").and_then(|t| t.as_str()).unwrap_or("").to_string();
    let mut mods: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    if let Some(map) = v.get("modules").and_then(|m| m.as_object()) {
        for (k, val) in map {
            if let Some(s) = val.as_str() {
                mods.insert(k.clone(), s.to_string());
            }
        }
    }
    let canonical = canonical_overrides(&tenant, &mods, expires_at);
    let sig_b64 = v.get("signature").and_then(|s| s.as_str()).unwrap_or("");
    verify_signature_bytes(&canonical, sig_b64, key)?;
    Ok((tenant, mods))
}

fn verify_signature_bytes(
    canonical: &str,
    sig_b64: &str,
    key: &ed25519_dalek::VerifyingKey,
) -> Result<(), String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(sig_b64.as_bytes())
        .map_err(|e| format!("overrides signature not base64: {e}"))?;
    let sig = ed25519_dalek::Signature::from_slice(&bytes)
        .map_err(|_| "overrides signature malformed".to_string())?;
    use ed25519_dalek::Verifier;
    key.verify(canonical.as_bytes(), &sig).map_err(|_| "overrides signature invalid".to_string())
}

/// Route prefix → owning module. No two prefixes overlap, so order is free;
/// workspace leaves are handled structurally in `module_for_path` instead
/// of by prefix.
///
/// Ungated by design (return `None`): auth/user/config/remove (identity +
/// lifecycle must work to do anything), /api/mcp + /api/state (plumbing
/// the gated MCP tools ride; tools gate at listing instead), /hook/*
/// (ingestion plumbing shared by capture and relay), and /health (the
/// liveness probe). Everything else must appear here — the
/// `every_api_route_has_a_module` test enforces it against routes.rs.
const MODULE_ROUTES: &[(&str, &str)] = &[
    ("/api/workspaces", "observatory-home"),
    // Dōjō workspace suggestions (#19 2.3) — same surface as workspaces.
    ("/api/workspace-proposals", "observatory-home"),
    ("/api/runs", "runs-planning"),
    ("/api/playbook", "runs-planning"),
    ("/api/planner", "runs-planning"),
    ("/api/transcripts", "setup-assistants"),
    ("/api/assistants", "setup-assistants"),
    ("/api/install", "setup-assistants"),
    ("/api/scan", "setup-assistants"),
    ("/api/index", "setup-assistants"),
    ("/api/watcher", "setup-assistants"),
    ("/api/repos", "setup-assistants"),
    ("/api/repositories", "setup-assistants"),
    ("/api/folders", "setup-assistants"),
    ("/api/health", "health-ops"),
    ("/api/tasks", "health-ops"),
    ("/api/upgrades", "health-ops"),
    ("/api/ops", "health-ops"),
    ("/api/logs", "health-ops"),
    ("/api/observatory", "observatory-home"),
    ("/api/projects", "observatory-home"),
    ("/api/query", "code-intelligence"),
    ("/api/patterns", "code-intelligence"),
    ("/api/review", "code-intelligence"),
    ("/api/embed", "code-intelligence"),
    ("/api/code-scope", "code-intelligence"),
    ("/api/graph", "diagrams-codemap"),
    ("/api/sessions", "sessions-analysis"),
    ("/api/corrections", "sessions-analysis"),
    ("/api/insights", "learnings-knowledge"),
    ("/api/knowledge", "learnings-knowledge"),
    ("/api/share-review", "learnings-knowledge"),
    ("/api/memories", "learnings-knowledge"),
    ("/api/learnings", "learnings-knowledge"),
    ("/api/consolidation", "learnings-knowledge"),
    ("/api/metrics", "metrics-impact"),
    ("/api/cost/report", "metrics-impact"),
    ("/api/impact", "metrics-impact"),
    ("/api/verdicts", "metrics-impact"),
    ("/api/reason-codes", "metrics-impact"),
    ("/api/tickets", "delivery-trackers"),
    ("/api/tracker-tasks", "delivery-trackers"),
    ("/api/libs", "libraries-docs"),
    ("/api/instruments", "instruments-marketplace"),
    ("/api/marketplace", "instruments-marketplace"),
    ("/api/gateway", "inference-gateway"),
    ("/api/models", "inference-gateway"),
    ("/api/inference", "inference-gateway"),
    ("/api/providers", "inference-gateway"),
    ("/api/checkers", "governance-scopes"),
    ("/api/stance", "governance-scopes"),
    ("/api/preferences", "governance-scopes"),
    ("/api/rules", "governance-scopes"),
    ("/api/scopes", "governance-scopes"),
    ("/api/packs", "governance-scopes"),
    ("/api/dojo", "dojo-collab"),
    ("/api/targets", "metrics-impact"),
];

/// The module owning a request path, or `None` for core plumbing that is
/// never gated. Longest-prefix match; query strings are the caller's to
/// strip (axum's `uri().path()` already excludes them).
pub fn module_for_path(path: &str) -> Option<&'static str> {
    // Workspace leaves override the bare-workspaces mapping.
    if let Some(rest) = path.strip_prefix("/api/workspaces/") {
        // /api/workspaces/{id}/<leaf>/...
        if let Some(leaf) = rest.split('/').nth(1) {
            let module = match leaf {
                "diagrams" => "diagrams-codemap",
                "metrics" | "metric-settings" => "metrics-impact",
                "trackers" | "tracker-tasks" | "tickets" => "delivery-trackers",
                "recommendations" | "teachings" | "memories" | "memory-batches" => {
                    "learnings-knowledge"
                }
                "patterns" => "code-intelligence",
                "libraries" | "library-version-conflicts" => "libraries-docs",
                "instruments" | "services" | "tools" | "mcp-tool-stats" => {
                    "instruments-marketplace"
                }
                "sessions" => "sessions-analysis",
                "impact" | "impact-verdicts" => "metrics-impact",
                _ => "observatory-home",
            };
            return Some(module);
        }
        return Some("observatory-home");
    }
    MODULE_ROUTES.iter().find(|(prefix, _)| path.starts_with(prefix)).map(|(_, m)| *m)
}

/// The guard decision for a path: `Some((404, body))` when the path's
/// module is off, `None` to pass. 404-with-code per the spec — the code
/// (not the status) tells the client it is a toggle, so upgrade paths
/// stay discoverable without confirming anything to scanners.
/// Paid modules and the plan that unlocks each (#549): the v1-held
/// modules are the pro tier (evaluation via voucher unlocks them). A
/// denial for one names the plan, so the upgrade path is discoverable.
const PAID_MODULES: &[(&str, &str)] = &[
    ("metrics-impact", "pro"),
    ("delivery-trackers", "pro"),
    ("libraries-docs", "pro"),
    ("instruments-marketplace", "pro"),
];

pub fn guard_decision(
    state: &ToggleState,
    path: &str,
) -> Option<(axum::http::StatusCode, serde_json::Value)> {
    let module = module_for_path(path)?;
    if state.is_on(module) {
        return None;
    }
    let mut body = serde_json::json!({ "code": "feature_disabled", "module": module });
    if let Some((_, plan)) = PAID_MODULES.iter().find(|(m, _)| *m == module) {
        body["upgrade"] = serde_json::Value::String(plan.to_string());
    }
    Some((axum::http::StatusCode::NOT_FOUND, body))
}

/// The host's own module ids. An add-on's module is the signed manifest's data
/// (relay spec E8), listed through it.
pub const ALL_MODULES: &[&str] = &[
    "setup-assistants",
    "health-ops",
    "observatory-home",
    "runs-planning",
    "code-intelligence",
    "diagrams-codemap",
    "sessions-analysis",
    "learnings-knowledge",
    "metrics-impact",
    "delivery-trackers",
    "libraries-docs",
    "instruments-marketplace",
    "inference-gateway",
    "governance-scopes",
    "dojo-collab",
    "workflow-commands",
];

/// Effective states for nav gating: every host module and every module the
/// loaded manifest names (an add-on's) → bool.
pub fn effective_map(state: &ToggleState) -> serde_json::Value {
    let mut ids: std::collections::BTreeSet<String> =
        ALL_MODULES.iter().map(|m| m.to_string()).collect();
    ids.extend(state.inner.read().unwrap().modules.keys().cloned());
    let mut map = serde_json::Map::new();
    for m in ids {
        let on = state.is_on(&m);
        map.insert(m, serde_json::Value::Bool(on));
    }
    serde_json::Value::Object(map)
}

/// Record a rejected local-overrides read. A named action, never a silent
/// literal: unparseable JSON honors nothing, and the skip is always said.
fn local_json_skip(e: serde_json::Error) -> Vec<String> {
    tracing::warn!(error = %e, "toggles: local overrides unparseable — ignored");
    Vec::new()
}

/// The effective payload: `{ states: {…}, local_overrides: […] }`.
pub fn effective_payload(state: &ToggleState) -> serde_json::Value {
    serde_json::json!({
        "states": effective_map(state),
        "local_overrides": state.local_overrides(),
    })
}

/// Run one request through the guard: deny off-module requests before any
/// handler runs, else pass to `next`. Called from the `from_fn` closure in
/// `create_router`, which captures the toggle handle directly — a `State`
/// extractor is not what `.layer()` accepts here.
pub async fn run_guard(
    toggles: std::sync::Arc<ToggleState>,
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if let Some((status, body)) = guard_decision(&toggles, req.uri().path()) {
        return (status, axum::Json(body)).into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_map_lists_the_host_modules_and_the_manifest_s_own() {
        // An add-on's module is the manifest's data, not the host's code (relay
        // spec E8): it is listed because the signed manifest names it.
        let state = state_with(&[("trackers", "off"), ("an-addon", "on")]);
        let v = super::effective_map(&state);
        let obj = v.as_object().unwrap();
        assert_eq!(obj.len(), ALL_MODULES.len() + 2, "{obj:?}");
        assert_eq!(obj["runs-planning"], serde_json::Value::Bool(false));
        assert_eq!(obj["an-addon"], serde_json::Value::Bool(true));
        assert_eq!(ALL_MODULES.len(), 16, "the host's own modules");
    }

    #[test]
    fn paths_map_to_modules() {
        // Runs, the playbook and the planner are the free host's.
        assert_eq!(module_for_path("/api/runs"), Some("runs-planning"));
        assert_eq!(module_for_path("/api/playbook"), Some("runs-planning"));
        assert_eq!(module_for_path("/api/planner"), Some("runs-planning"));
        assert_eq!(module_for_path("/api/graph/nodes"), Some("diagrams-codemap"));
        assert_eq!(
            module_for_path("/api/workspaces/abc/diagrams/structure"),
            Some("diagrams-codemap")
        );
        assert_eq!(module_for_path("/api/workspaces/abc/trackers"), Some("delivery-trackers"));
        assert_eq!(module_for_path("/api/workspaces"), Some("observatory-home"));
        assert_eq!(module_for_path("/api/code-scope"), Some("code-intelligence"));
        assert_eq!(module_for_path("/hook/event"), None);
        assert_eq!(module_for_path("/health"), None);
        assert_eq!(module_for_path("/api/auth/signin"), None);
        assert_eq!(module_for_path("/api/something-new"), None);
    }

    #[test]
    fn guard_denies_off_module_with_code() {
        let state = state_with(&[("diagrams-codemap", "off"), ("observatory-home", "on")]);
        let (status, body) = super::guard_decision(&state, "/api/graph/nodes").unwrap();
        assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
        assert_eq!(body["code"], "feature_disabled");
        assert_eq!(body["module"], "diagrams-codemap");
    }

    #[test]
    fn guard_denial_names_the_plan_that_unlocks_a_paid_module() {
        let state = state_with(&[("metrics-impact", "off")]);
        let (_, body) = super::guard_decision(&state, "/api/workspaces/abc/metrics").unwrap();
        assert_eq!(body["module"], "metrics-impact");
        assert_eq!(body["upgrade"], "pro");
    }

    #[test]
    fn guard_denial_carries_no_upgrade_hint_for_an_unpaid_module() {
        let state = state_with(&[("diagrams-codemap", "off")]);
        let (_, body) = super::guard_decision(&state, "/api/graph/nodes").unwrap();
        assert!(body.get("upgrade").is_none());
    }

    #[test]
    fn guard_passes_on_module_and_ungated_paths() {
        let state = state_with(&[("observatory-home", "on")]);
        for uri in ["/api/workspaces", "/hook/event", "/api/auth/signin", "/health"] {
            assert!(super::guard_decision(&state, uri).is_none(), "{uri}");
        }
    }

    /// Fixed cross-language vector, signed by the dojo signer
    /// (`signOverridesBlob`) — pins the canonical bytes both sides share.
    const VECTOR_PUBKEY_HEX: &str =
        "fd1724385aa0c75b64fb78cd602fa1d991fdebf76b13c58ed702eac835e9f618";
    const VECTOR_BLOB: &str = r#"{"tenant":"t1","modules":{"trackers":"on"},"expires_at":"2026-12-31T00:00:00Z","signature":"ozRLQkd2B9bPWA81MrEywEuA3jd/XXVtYzXajNDCQWSCcFg06dlwwm+qc7g1m0VjAo1qC7IGkxHMoyYGjbYmAg==","key_id":"test-1"}"#;

    fn vector_key() -> ed25519_dalek::VerifyingKey {
        let mut bytes = [0u8; 32];
        for (i, chunk) in VECTOR_PUBKEY_HEX.as_bytes().chunks(2).enumerate() {
            bytes[i] = u8::from_str_radix(std::str::from_utf8(chunk).unwrap(), 16).unwrap();
        }
        ed25519_dalek::VerifyingKey::from_bytes(&bytes).unwrap()
    }

    #[test]
    fn overrides_vector_verifies_and_applies() {
        let (tenant, modules) = super::verify_overrides(VECTOR_BLOB, &vector_key(), 1_700_000_000)
            .expect("vector verifies");
        assert_eq!(tenant, "t1");
        assert_eq!(modules.get("trackers").map(String::as_str), Some("on"));
    }

    #[test]
    fn expired_overrides_are_ignored() {
        let (_, modules) =
            super::verify_overrides(VECTOR_BLOB, &vector_key(), 1_900_000_000).expect("parse ok");
        assert!(modules.is_empty(), "expired blob must yield no overrides");
    }

    #[test]
    fn tampered_overrides_fail() {
        let bad = VECTOR_BLOB.replace("trackers", "relay___");
        assert!(super::verify_overrides(&bad, &vector_key(), 1_700_000_000).is_err());
    }

    #[test]
    fn unsorted_wire_order_still_verifies() {
        // Same signer; wire order deliberately unsorted (tenant first,
        // modules reversed). Verification must canonicalize, not trust it.
        let blob = r#"{"tenant":"t1","modules":{"trackers":"on","relay-runs-autonomy":"off"},"expires_at":"2026-12-31T00:00:00Z","signature":"gFzJhwl6GK22kJiUkrTwD5jhDfamVvBhqst20NVMtMNs1rDYmurp4PKM1BtoGdjecrAJc7diC2uwMKWVMMD3Ag==","key_id":"test-1"}"#;
        let (tenant, modules) =
            super::verify_overrides(blob, &vector_key(), 1_700_000_000).expect("order-free verify");
        assert_eq!(tenant, "t1");
        assert_eq!(modules.get("trackers").map(String::as_str), Some("on"));
        assert_eq!(modules.get("relay-runs-autonomy").map(String::as_str), Some("off"));
    }

    #[test]
    fn applied_overrides_merge_over_manifest() {
        let state = state_with(&[("trackers", "off")]);
        let (_, modules) = super::verify_overrides(VECTOR_BLOB, &vector_key(), 1_700_000_000)
            .expect("vector verifies");
        state.apply_overrides(&modules);
        assert!(state.is_on("trackers"));
    }

    fn state_with(modules: &[(&str, &str)]) -> ToggleState {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("toggles.json");
        let (sk, vk) = test_keypair();
        let m = ToggleManifest {
            release: "v1".to_string(),
            modules: modules
                .iter()
                .map(|(id, s)| {
                    (
                        id.to_string(),
                        sensei_foundation::toggles::ModuleState { state: s.to_string() },
                    )
                })
                .collect(),
        };
        let signed = sensei_foundation::toggles::sign_manifest(&m, &sk, "k1");
        std::fs::write(&path, serde_json::to_string(&signed).unwrap()).unwrap();
        ToggleState::load(&path, &vk)
    }

    fn write(path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn local_override_wins_and_is_reported() {
        let state = state_with(&[("trackers", "off"), ("relay-crews", "on")]);
        let honored = state.apply_local(r#"{"trackers": "on"}"#);
        assert_eq!(honored, vec!["trackers".to_string()]);
        assert!(state.is_on("trackers"));
        assert_eq!(state.local_overrides(), vec!["trackers".to_string()]);
    }

    #[test]
    fn local_override_ignores_unknown_ids_and_bad_states() {
        let state = state_with(&[("trackers", "off")]);
        let honored =
            state.apply_local(r#"{"typo-module": "on", "trackers": "sometimes", "trackers2": 1}"#);
        assert!(honored.is_empty());
        assert!(!state.is_on("trackers"));
        assert!(state.local_overrides().is_empty());
    }

    #[test]
    fn local_override_rejects_bad_json_whole() {
        let state = state_with(&[("trackers", "off")]);
        assert!(state.apply_local("not json").is_empty());
        assert!(!state.is_on("trackers"));
    }

    #[test]
    fn local_layer_survives_a_later_push_down() {
        let state = state_with(&[("trackers", "on")]);
        state.apply_local(r#"{"trackers": "off"}"#);
        // A later sync push-down (the vector says trackers=on) must not
        // clobber the explicit local choice.
        let (_, modules) = super::verify_overrides(VECTOR_BLOB, &vector_key(), 1_700_000_000)
            .expect("vector verifies");
        state.apply_overrides(&modules);
        assert!(!state.is_on("trackers"), "local off must survive push-down");
        assert_eq!(state.local_overrides(), vec!["trackers".to_string()]);
    }

    #[test]
    fn restore_applies_pushed_then_local_with_expiry_honored() {
        let (sk, vk) = test_keypair();
        let blob =
            signed_blob(&sk, "organization/acme", &[("trackers", "on")], "2999-01-01T00:00:00Z");
        let map = serde_json::json!({ "organization/acme": blob }).to_string();
        let state = state_with(&[("trackers", "off"), ("relay-crews", "off")]);
        state.restore_overrides(Some(&map), Some(r#"{"relay-crews": "on"}"#), &vk, 1_700_000_000);
        assert!(state.is_on("trackers"), "valid pushed blob restores");
        assert!(state.is_on("relay-crews"), "local applies over the restore");
        assert_eq!(state.local_overrides(), vec!["relay-crews".to_string()]);
    }

    #[test]
    fn restore_ignores_expired_pushed_and_bad_local() {
        let (sk, vk) = test_keypair();
        let blob =
            signed_blob(&sk, "organization/acme", &[("trackers", "on")], "2020-01-01T00:00:00Z");
        let map = serde_json::json!({ "organization/acme": blob }).to_string();
        let state = state_with(&[("trackers", "off")]);
        state.restore_overrides(Some(&map), Some("oops"), &vk, 1_700_000_000);
        assert!(!state.is_on("trackers"), "expired pushed blob must not restore");
        assert!(state.local_overrides().is_empty());
    }

    #[test]
    fn restore_rejects_a_blob_filed_under_the_wrong_tenant() {
        let (sk, vk) = test_keypair();
        let blob =
            signed_blob(&sk, "organization/acme", &[("trackers", "on")], "2999-01-01T00:00:00Z");
        // Filed under another tenant's key: a swap must not apply.
        let map = serde_json::json!({ "organization/other": blob }).to_string();
        let state = state_with(&[("trackers", "off")]);
        state.restore_overrides(Some(&map), None, &vk, 1_700_000_000);
        assert!(!state.is_on("trackers"));
    }

    #[test]
    fn effective_payload_carries_states_and_local_overrides() {
        let state = state_with(&[("an-addon", "off")]);
        state.apply_local(r#"{"an-addon": "on"}"#);
        let v = super::effective_payload(&state);
        assert_eq!(v["states"]["an-addon"], serde_json::Value::Bool(true));
        assert_eq!(v["local_overrides"], serde_json::json!(["an-addon"]));
    }

    /// Test blob signer (mirrors the dojo signer's canonical bytes).
    fn signed_blob(
        sk: &ed25519_dalek::SigningKey,
        tenant: &str,
        modules: &[(&str, &str)],
        expires_at: &str,
    ) -> String {
        use ed25519_dalek::Signer;
        let map: std::collections::BTreeMap<String, String> =
            modules.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let canonical = super::canonical_overrides(tenant, &map, expires_at);
        let sig = sk.sign(canonical.as_bytes());
        use base64::Engine;
        serde_json::json!({
            "tenant": tenant,
            "modules": map,
            "expires_at": expires_at,
            "signature": base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
            "key_id": "test-1",
        })
        .to_string()
    }

    #[test]
    fn missing_manifest_uses_embedded_v1_defaults() {
        // Releases ship a signed manifest beside the binary, but installs
        // that lack one (dev builds, tarballs packaged without it) must
        // still honor the v1 states compiled in — the all-on fallback made
        // the four off modules reachable in production (#132 follow-up).
        let state = ToggleState::load(&PathBuf::from("/nonexistent/toggles.json"), &test_pubkey());
        assert!(state.is_on("observatory-home"), "on modules stay on");
        assert!(state.is_on("dojo-collab"));
        assert!(!state.is_on("metrics-impact"), "off modules stay off");
        assert!(!state.is_on("delivery-trackers"));
        assert!(!state.is_on("libraries-docs"));
        assert!(!state.is_on("instruments-marketplace"));
    }

    #[test]
    fn tampered_manifest_falls_back_to_last_good() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("toggles.json");
        let (sk, vk) = test_keypair();
        let good = signed_text(&v1_manifest(), &sk, "k1");
        write(&path, &good);
        let state = ToggleState::load(&path, &vk);
        assert!(!state.is_on("trackers"));
        // Tamper in place: flip trackers on without re-signing.
        write(
            &path,
            &good.replace("\"trackers\":{\"state\":\"off\"}", "\"trackers\":{\"state\":\"on\"}"),
        );
        let state = ToggleState::load(&path, &vk);
        assert!(!state.is_on("trackers"), "tampered file must not take effect");
        assert!(state.is_on("relay-crews"));
    }

    #[test]
    fn corrupt_manifest_with_no_last_good_is_all_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("toggles.json");
        write(&path, "not json at all");
        let (_, vk) = test_keypair();
        let state = ToggleState::load(&path, &vk);
        assert!(!state.is_on("relay-crews"));
    }

    fn v1_manifest() -> sensei_foundation::toggles::ToggleManifest {
        sensei_foundation::toggles::ToggleManifest {
            release: "v1".to_string(),
            modules: [
                ("relay-crews".to_string(), mod_state("on")),
                ("trackers".to_string(), mod_state("off")),
            ]
            .into_iter()
            .collect(),
        }
    }

    fn mod_state(state: &str) -> sensei_foundation::toggles::ModuleState {
        sensei_foundation::toggles::ModuleState { state: state.to_string() }
    }

    fn signed_text(
        m: &sensei_foundation::toggles::ToggleManifest,
        sk: &ed25519_dalek::SigningKey,
        key_id: &str,
    ) -> String {
        let signed = sensei_foundation::toggles::sign_manifest(m, sk, key_id);
        serde_json::to_string(&signed).unwrap()
    }

    fn test_keypair() -> (ed25519_dalek::SigningKey, ed25519_dalek::VerifyingKey) {
        let sk = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let vk = sk.verifying_key();
        (sk, vk)
    }

    fn test_pubkey() -> ed25519_dalek::VerifyingKey {
        test_keypair().1
    }
}
