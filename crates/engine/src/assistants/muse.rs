//! Muse adapter (#534) — mirrors `claude_code.rs`: Muse integrates via
//! `muse plugins install sensei-muse@sensei-marketplace` (skills, commands,
//! hooks, reminders, MCP bundled), not via a settings.json MCP block, so the
//! install record (`installed.json`) and the approval map
//! (`settings.json` `runtime_capabilities`) are the health sources —
//! never the MCP block alone.

use super::AssistantPart;
use super::helpers::{find_muse_binary, home, remove_sensei_from_json};
use super::trait_def::{Assistant, AssistantConfigureOk};
use crate::assistants::health::{AdapterCheck, CheckStatus};
use std::path::{Path, PathBuf};
use tracing::{info, warn};

/// The plugin id. The marketplace index name must equal the manifest id,
/// and `sensei` is taken by the Claude plugin — hence `sensei-muse`.
pub(super) const PLUGIN_ID: &str = "sensei-muse";
/// Marketplace name, matching the Claude flow.
const MARKETPLACE_NAME: &str = "sensei-marketplace";
/// Clone URL for `muse plugins marketplace add` (Muse takes a URL, not the
/// `owner/repo` shorthand — probed during slice 3).
const MARKETPLACE_URL: &str = "https://github.com/sensei-hq/marketplace";

/// Muse's config root. Honors `XDG_CONFIG_HOME` — Muse itself does
/// (`$CONFIG_DIR/muse`), so a redirected test or sandbox resolves the same
/// paths the CLI reads.
pub(super) fn muse_config_root() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
        .join("muse")
}

/// Muse's data root (`installed.json`, plugin cache, marketplace
/// snapshots). Honors `XDG_DATA_HOME` like the CLI.
pub(super) fn muse_data_root() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/share"))
        .join("muse")
}

/// Path to Muse's install record.
fn installed_manifest() -> PathBuf {
    muse_data_root().join("plugins/installed.json")
}

/// Pure helper: read `installed.json` and confirm that `sensei-muse` is
/// recorded. Returns false on any read/parse failure or when the entry is
/// absent. Reused as the post-install verification gate — don't trust
/// `muse plugins install`'s exit code alone.
fn verify_plugin_installed(manifest_path: &Path) -> bool {
    let Some(content) = std::fs::read_to_string(manifest_path).ok() else { return false };
    let Some(value) = serde_json::from_str::<serde_json::Value>(&content).ok() else {
        return false;
    };
    value.get("plugins").and_then(|p| p.get(PLUGIN_ID)).and_then(|p| p.as_object()).is_some()
}

/// Read the recorded `cache_path` for `sensei-muse` from installed.json.
/// The path is relative to the data root (`plugins/cache/...`).
pub(super) fn plugin_cache_path(manifest_path: &Path, data_root: &Path) -> Option<PathBuf> {
    let content = std::fs::read_to_string(manifest_path).ok()?;
    let v = serde_json::from_str::<serde_json::Value>(&content).ok()?;
    let rel = v.get("plugins")?.get(PLUGIN_ID)?.get("cache_path")?.as_str()?;
    Some(data_root.join(rel))
}

/// The marketplace snapshot dir exists (registered + fetched at least once).
pub(super) fn check_marketplace(marketplaces_dir: &Path) -> AdapterCheck {
    let id = "marketplace";
    let label = "marketplace registered";
    if marketplaces_dir.join(MARKETPLACE_NAME).is_dir() {
        AdapterCheck::new(id, label, CheckStatus::Ok, None)
    } else {
        AdapterCheck::new(
            id,
            label,
            CheckStatus::Fail,
            Some(format!(
                "{MARKETPLACE_NAME} has no snapshot under {}",
                marketplaces_dir.display()
            )),
        )
    }
}

/// installed.json records sensei-muse (reuses verify_plugin_installed).
pub(super) fn check_plugin(manifest_path: &Path) -> AdapterCheck {
    if verify_plugin_installed(manifest_path) {
        AdapterCheck::new("plugin", "plugin installed", CheckStatus::Ok, None)
    } else {
        AdapterCheck::new(
            "plugin",
            "plugin installed",
            CheckStatus::Fail,
            Some(format!("{PLUGIN_ID} not recorded in {}", manifest_path.display())),
        )
    }
}

/// The install record is enabled AND its capabilities are approved:
/// installed.json `enabled` plus at least one
/// `runtime_capabilities["plugin:sensei-muse:*"]` entry with
/// `enabled: true`. Approval lives in settings.json, not the record —
/// folding it here keeps the watchdog's check ids (`marketplace`,
/// `plugin`, `enabled`, `hooks`) identical to Claude's, so no watchdog
/// change is needed: a re-resolve re-runs configure(), which approves.
pub(super) fn check_enabled(manifest_path: &Path, settings_path: &Path) -> AdapterCheck {
    let id = "enabled";
    let label = "plugin enabled and approved";
    let enabled = std::fs::read_to_string(manifest_path)
        .ok()
        .and_then(|c| serde_json::from_str::<serde_json::Value>(&c).ok())
        .and_then(|v| v.get("plugins")?.get(PLUGIN_ID)?.get("enabled")?.as_bool())
        .unwrap_or(false);
    if !enabled {
        return AdapterCheck::new(
            id,
            label,
            CheckStatus::Fail,
            Some(format!("{PLUGIN_ID} not enabled in {}", manifest_path.display())),
        );
    }
    let approved = std::fs::read_to_string(settings_path)
        .ok()
        .and_then(|c| serde_json::from_str::<serde_json::Value>(&c).ok())
        .and_then(|v| v.get("runtime_capabilities")?.as_object().cloned())
        .map(|m| {
            m.iter().any(|(k, v)| {
                k.starts_with("plugin:sensei-muse:")
                    && v.get("enabled").and_then(|e| e.as_bool()) == Some(true)
            })
        })
        .unwrap_or(false);
    if approved {
        AdapterCheck::new(id, label, CheckStatus::Ok, None)
    } else {
        AdapterCheck::new(
            id,
            label,
            CheckStatus::Fail,
            Some("no approved plugin:sensei-muse:* runtime capability".into()),
        )
    }
}

/// The cached package exists and its `.muse-plugin/plugin.json` declares
/// hooks. Reads the same manifest Muse loads, or a healthy install
/// false-positive-fails.
pub(super) fn check_hooks(cache_path: Option<&Path>) -> AdapterCheck {
    let id = "hooks";
    let label = "hooks registered";
    let Some(dir) = cache_path else {
        return AdapterCheck::new(
            id,
            label,
            CheckStatus::Fail,
            Some("no plugin cache_path recorded".into()),
        );
    };
    if !dir.exists() {
        return AdapterCheck::new(
            id,
            label,
            CheckStatus::Fail,
            Some(format!("cache_path missing: {}", dir.display())),
        );
    }
    let manifest = dir.join(".muse-plugin/plugin.json");
    let Some(content) = std::fs::read_to_string(&manifest).ok() else {
        return AdapterCheck::new(
            id,
            label,
            CheckStatus::Fail,
            Some(".muse-plugin/plugin.json missing".into()),
        );
    };
    let Some(v) = serde_json::from_str::<serde_json::Value>(&content).ok() else {
        return AdapterCheck::new(
            id,
            label,
            CheckStatus::Unknown,
            Some("plugin.json unparseable".into()),
        );
    };
    let hooks = v.get("capabilities").and_then(|c| c.get("hooks")).and_then(|h| h.as_array());
    match hooks {
        Some(h) if !h.is_empty() => AdapterCheck::new(id, label, CheckStatus::Ok, None),
        _ => AdapterCheck::new(
            id,
            label,
            CheckStatus::Fail,
            Some("no hooks declared in plugin.json capabilities".into()),
        ),
    }
}

/// True if `muse plugins marketplace list` names `marketplace_name`.
/// Probes before `marketplace add` so re-running configure() is idempotent
/// without sniffing stderr.
fn marketplace_registered(muse_bin: &Path, marketplace_name: &str) -> bool {
    let Ok(out) = std::process::Command::new(muse_bin)
        .args(["plugins", "marketplace", "list", "--json"])
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    String::from_utf8_lossy(&out.stdout).contains(marketplace_name)
}

/// Format both streams of a finished subprocess in a copy-pasteable shape.
fn combined_output(out: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = stdout.trim();
    let stderr = stderr.trim();
    let code = out.status.code().map(|c| c.to_string()).unwrap_or_else(|| "?".into());
    match (stdout.is_empty(), stderr.is_empty()) {
        (true, true) => format!("exit={} (no output)", code),
        (true, false) => format!("exit={} stderr: {}", code, stderr),
        (false, true) => format!("exit={} stdout: {}", code, stdout),
        (false, false) => format!("exit={} stdout: {} | stderr: {}", code, stdout, stderr),
    }
}

fn log_subprocess(cmd: &str, out: &std::process::Output) {
    if out.status.success() {
        info!(cmd, "muse subprocess ok");
    } else {
        warn!(cmd, output = %combined_output(out), "muse subprocess failed");
    }
}

/// Whether Muse's subscription login state is recorded in `auth.json`
/// (the `providers.meta.subs_active` key `muse login` writes). Structure
/// only — key presence, never credential values; malformed or absent
/// files report no login.
fn muse_subscription_present_at(auth_json: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(auth_json) else { return false };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else { return false };
    value.get("providers").and_then(|p| p.get("meta")).and_then(|m| m.get("subs_active")).is_some()
}

/// Whether `auth.json` records any stored provider credential at all
/// (subscription or API key — either login writes the file). Structure
/// only, like [`muse_subscription_present_at`].
fn muse_stored_credential_at(auth_json: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(auth_json) else { return false };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else { return false };
    value
        .get("providers")
        .and_then(|p| p.as_object())
        .is_some_and(|providers| !providers.is_empty())
}

pub struct MuseAssistant;

impl Assistant for MuseAssistant {
    fn id(&self) -> &str {
        "muse"
    }
    fn mcp_key(&self) -> &str {
        "mcpServers"
    }
    fn config_path(&self) -> PathBuf {
        muse_config_root().join("settings.json")
    }
    fn subscription_login_present(&self) -> bool {
        muse_subscription_present_at(&muse_config_root().join("auth.json"))
    }

    /// Muse has no provider credential env vars (`muse auth set` stores
    /// into `auth.json`; `muse login` records the subscription there), so
    /// the trait default cannot see its surface — health reads the file's
    /// structure directly.
    fn auth_health(
        &self,
        mode: crate::auth_mode::AuthMode,
        _env_present: &dyn Fn(&str) -> bool,
    ) -> Vec<AdapterCheck> {
        use crate::auth_mode::AuthMode;

        let auth = muse_config_root().join("auth.json");
        match mode {
            AuthMode::Subscription => {
                let present = muse_subscription_present_at(&auth);
                vec![AdapterCheck::new(
                    "auth.subscription-login",
                    "subscription login detected",
                    if present { CheckStatus::Ok } else { CheckStatus::Fail },
                    if present {
                        None
                    } else {
                        Some(
                            "no subscription login detected for muse — run `muse login`"
                                .to_string(),
                        )
                    },
                )]
            }
            AuthMode::ApiKey => {
                let stored = muse_stored_credential_at(&auth);
                vec![AdapterCheck::new(
                    "auth.credential",
                    "stored provider credential present",
                    if stored { CheckStatus::Ok } else { CheckStatus::Fail },
                    if stored {
                        Some("stored provider credential detected (auth.json)".to_string())
                    } else {
                        Some(
                            "no stored provider credential for muse — run `muse auth set` \
                             or switch muse to subscription"
                                .to_string(),
                        )
                    },
                )]
            }
        }
    }

    /// The plugin install lands six capability areas at once. No `agents`:
    /// Muse's validator rejects that family — the 14 specialists ship as
    /// `agent-*` commands instead (see the plugin's PORT-NOTES.md).
    fn parts(&self) -> Vec<AssistantPart> {
        vec![
            AssistantPart { id: "plugins".into(), label: "plugins".into() },
            AssistantPart { id: "skills".into(), label: "skills".into() },
            AssistantPart { id: "commands".into(), label: "commands".into() },
            AssistantPart { id: "hooks".into(), label: "hooks".into() },
            AssistantPart { id: "reminders".into(), label: "reminders".into() },
            AssistantPart { id: "mcp".into(), label: "mcp server".into() },
        ]
    }

    fn detect(&self) -> bool {
        let h = home();
        muse_config_root().join("settings.json").exists()
            || muse_data_root().join("plugins/installed.json").exists()
            || h.join(".local/bin/muse").exists()
            || sensei_foundation::util::which_binary("muse").is_some()
    }

    /// Muse integrates via `muse plugins install
    /// sensei-muse@sensei-marketplace`, which records the plugin in
    /// `installed.json`. A settings.json MCP block alone (the slice-1
    /// shape) no longer counts — the plugin bundles MCP with the rest.
    fn is_configured(&self) -> bool {
        verify_plugin_installed(&installed_manifest())
    }

    fn config_health(&self) -> Vec<AdapterCheck> {
        let data_root = muse_data_root();
        let manifest = data_root.join("plugins/installed.json");
        let cache_path = plugin_cache_path(&manifest, &data_root);
        vec![
            check_marketplace(&data_root.join("plugins/marketplaces")),
            check_plugin(&manifest),
            check_enabled(&manifest, &muse_config_root().join("settings.json")),
            check_hooks(cache_path.as_deref()),
        ]
    }

    fn configure(&self, _mcp_cmd: &str) -> Result<AssistantConfigureOk, String> {
        let muse_bin =
            find_muse_binary().ok_or_else(|| "muse binary not found on PATH".to_string())?;

        let mut warnings = Vec::new();

        // 0. Sweep the slice-1 direct MCP entry: the plugin now carries
        //    MCP itself, and a stale settings.json entry would register a
        //    second, unmanaged sensei server next to it.
        let settings = muse_config_root().join("settings.json");
        if remove_sensei_from_json(&settings, "mcpServers") {
            info!("configure: removed slice-1 direct MCP entry from Muse settings.json");
        }

        // 1. Register marketplace (idempotent probe first, like Claude's).
        if !marketplace_registered(&muse_bin, MARKETPLACE_NAME) {
            let add_out = std::process::Command::new(&muse_bin)
                .args(["plugins", "marketplace", "add", MARKETPLACE_NAME, MARKETPLACE_URL])
                .output()
                .map_err(|e| format!("marketplace add: spawn failed: {}", e))?;
            log_subprocess("muse plugins marketplace add", &add_out);
            if !add_out.status.success() {
                return Err(format!("marketplace add: {}", combined_output(&add_out)));
            }
        }

        // 2. Install plugin (skills, commands, hooks, reminders, MCP).
        let install_out = std::process::Command::new(&muse_bin)
            .args(["plugins", "install", &format!("{PLUGIN_ID}@{MARKETPLACE_NAME}")])
            .output()
            .map_err(|e| format!("plugin install: spawn failed: {}", e))?;
        log_subprocess("muse plugins install sensei-muse@sensei-marketplace", &install_out);
        if !install_out.status.success() {
            return Err(format!("plugin install: {}", combined_output(&install_out)));
        }

        // 2b. Post-condition gate: confirm installed.json records the
        //     plugin — don't trust the exit code alone.
        let manifest = installed_manifest();
        if !verify_plugin_installed(&manifest) {
            return Err(format!(
                "plugin install: returned success but {} does not record {PLUGIN_ID}. \
                 Command output:\n{}",
                manifest.display(),
                combined_output(&install_out),
            ));
        }

        // 3. Approve capabilities. A fresh install leaves hooks, reminders
        //    and MCP servers awaiting review; skills and commands are
        //    active without it. The daemon acts with the user's
        //    authorization (they ran `sensei init`), so approve outright —
        //    failing loudly rather than leaving a half-active install.
        let approve_out = std::process::Command::new(&muse_bin)
            .args(["plugins", "approve", PLUGIN_ID])
            .output()
            .map_err(|e| format!("plugin approve: spawn failed: {}", e))?;
        log_subprocess("muse plugins approve sensei-muse", &approve_out);
        if !approve_out.status.success() {
            warnings.push(format!("plugin approve: {}", combined_output(&approve_out)));
        }

        Ok(AssistantConfigureOk { plugin: true, warnings })
    }

    /// Advance the install to match a freshly upgraded sensei binary:
    /// refresh the marketplace snapshot, then the plugin from its source.
    /// Mirrors configure()'s discipline — confirm installed.json still
    /// records sensei-muse before declaring success.
    fn upgrade(&self) -> Result<AssistantConfigureOk, String> {
        let muse_bin =
            find_muse_binary().ok_or_else(|| "muse binary not found on PATH".to_string())?;

        let update_out = std::process::Command::new(&muse_bin)
            .args(["plugins", "marketplace", "update", MARKETPLACE_NAME])
            .output()
            .map_err(|e| format!("marketplace update: spawn failed: {}", e))?;
        log_subprocess("muse plugins marketplace update sensei-marketplace", &update_out);
        if !update_out.status.success() {
            return Err(format!("marketplace update: {}", combined_output(&update_out)));
        }

        let refresh_out = std::process::Command::new(&muse_bin)
            .args(["plugins", "update", PLUGIN_ID])
            .output()
            .map_err(|e| format!("plugin update: spawn failed: {}", e))?;
        log_subprocess("muse plugins update sensei-muse", &refresh_out);
        if !refresh_out.status.success() {
            return Err(format!("plugin update: {}", combined_output(&refresh_out)));
        }

        let manifest = installed_manifest();
        if !verify_plugin_installed(&manifest) {
            return Err(format!(
                "plugin update: returned success but {} does not record {PLUGIN_ID}. \
                 Command output:\n{}",
                manifest.display(),
                combined_output(&refresh_out),
            ));
        }

        Ok(AssistantConfigureOk { plugin: true, warnings: Vec::new() })
    }

    fn remove(&self) -> bool {
        let muse_bin = match find_muse_binary() {
            Some(b) => b,
            None => {
                warn!("remove: muse binary not on PATH; cannot uninstall sensei-muse plugin");
                return false;
            }
        };

        let uninstall =
            std::process::Command::new(&muse_bin).args(["plugins", "remove", PLUGIN_ID]).output();
        let plugin_removed = match &uninstall {
            Ok(out) => {
                log_subprocess("muse plugins remove sensei-muse", out);
                out.status.success()
            }
            Err(e) => {
                warn!(error = %e, "remove: failed to spawn muse plugins remove");
                false
            }
        };

        match std::process::Command::new(&muse_bin)
            .args(["plugins", "marketplace", "remove", MARKETPLACE_NAME])
            .output()
        {
            Ok(out) => log_subprocess("muse plugins marketplace remove sensei-marketplace", &out),
            Err(e) => warn!(error = %e, "remove: failed to spawn muse plugins marketplace remove"),
        }

        // Strip a slice-1 direct MCP entry if one survived: the plugin's
        // bundled MCP comes back on the next install via the manifest, so
        // anything left in the settings.json block is unmanaged residue.
        let settings = muse_config_root().join("settings.json");
        if remove_sensei_from_json(&settings, "mcpServers") {
            info!("remove: cleaned sensei from Muse settings.json mcpServers");
        }

        plugin_removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistants::health::CheckStatus;

    fn write_tmp(dir: &tempfile::TempDir, name: &str, content: &str) -> PathBuf {
        let p = dir.path().join(name);
        std::fs::write(&p, content).unwrap();
        p
    }

    #[test]
    fn verify_true_when_installed_json_records_sensei_muse() {
        let tmp = tempfile::tempdir().unwrap();
        let m = write_tmp(
            &tmp,
            "installed.json",
            r#"{"version":1,"plugins":{"sensei-muse":{"id":"sensei-muse","enabled":true}}}"#,
        );
        assert!(verify_plugin_installed(&m));
    }

    #[test]
    fn verify_false_when_absent_or_unparseable() {
        let tmp = tempfile::tempdir().unwrap();
        let m = write_tmp(&tmp, "installed.json", r#"{"version":1,"plugins":{}}"#);
        assert!(!verify_plugin_installed(&m));
        assert!(!verify_plugin_installed(&tmp.path().join("missing.json")));
        let bad = write_tmp(&tmp, "bad.json", "not json");
        assert!(!verify_plugin_installed(&bad));
    }

    #[test]
    fn cache_path_joins_relative_record_onto_data_root() {
        let tmp = tempfile::tempdir().unwrap();
        let m = write_tmp(
            &tmp,
            "installed.json",
            r#"{"plugins":{"sensei-muse":{"cache_path":"plugins/cache/local/sensei-muse/abc/package"}}}"#,
        );
        assert_eq!(
            plugin_cache_path(&m, tmp.path()),
            Some(tmp.path().join("plugins/cache/local/sensei-muse/abc/package"))
        );
    }

    #[test]
    fn marketplace_check_ok_when_snapshot_dir_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let markets = tmp.path().join("marketplaces");
        std::fs::create_dir_all(markets.join(MARKETPLACE_NAME)).unwrap();
        assert_eq!(check_marketplace(&markets).status, CheckStatus::Ok);
        assert_eq!(check_marketplace(&tmp.path().join("elsewhere")).status, CheckStatus::Fail);
    }

    #[test]
    fn enabled_check_needs_record_and_approval() {
        let tmp = tempfile::tempdir().unwrap();
        let m =
            write_tmp(&tmp, "installed.json", r#"{"plugins":{"sensei-muse":{"enabled":true}}}"#);
        let s = write_tmp(
            &tmp,
            "settings.json",
            r#"{"runtime_capabilities":{"plugin:sensei-muse:hook:gate":{"enabled":true}}}"#,
        );
        assert_eq!(check_enabled(&m, &s).status, CheckStatus::Ok);

        let unapproved = write_tmp(&tmp, "bare.json", r#"{"schema_version":1}"#);
        assert_eq!(check_enabled(&m, &unapproved).status, CheckStatus::Fail);

        let disabled =
            write_tmp(&tmp, "disabled.json", r#"{"plugins":{"sensei-muse":{"enabled":false}}}"#);
        assert_eq!(check_enabled(&disabled, &s).status, CheckStatus::Fail);
    }

    #[test]
    fn hooks_check_reads_cached_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("package");
        std::fs::create_dir_all(pkg.join(".muse-plugin")).unwrap();
        std::fs::write(
            pkg.join(".muse-plugin/plugin.json"),
            r#"{"capabilities":{"hooks":[{"id":"gate","event":"PreToolUse","command":["sh"]}]}}"#,
        )
        .unwrap();
        assert_eq!(check_hooks(Some(&pkg)).status, CheckStatus::Ok);
        assert_eq!(check_hooks(None).status, CheckStatus::Fail);
        assert_eq!(check_hooks(Some(&tmp.path().join("missing"))).status, CheckStatus::Fail);
    }

    #[test]
    fn muse_parts_cover_six_areas_without_agents() {
        let parts: Vec<String> = MuseAssistant.parts().into_iter().map(|p| p.id).collect();
        assert_eq!(parts, vec!["plugins", "skills", "commands", "hooks", "reminders", "mcp"]);
    }

    #[test]
    fn muse_probes_subscription_and_stored_credentials_from_auth_json() {
        let tmp = tempfile::tempdir().unwrap();
        let auth = tmp.path().join("auth.json");
        assert!(!muse_subscription_present_at(&auth));
        assert!(!muse_stored_credential_at(&auth));

        std::fs::write(&auth, r#"{"schema_version":1,"providers":{"meta":{"subs_active":true}}}"#)
            .unwrap();
        assert!(muse_subscription_present_at(&auth), "subs_active key = subscription login");
        assert!(muse_stored_credential_at(&auth));

        std::fs::write(
            &auth,
            r#"{"schema_version":1,"providers":{"meta":{"mechanism":"api_key"}}}"#,
        )
        .unwrap();
        assert!(!muse_subscription_present_at(&auth));
        assert!(muse_stored_credential_at(&auth), "stored provider credential detected");

        std::fs::write(&auth, "not json").unwrap();
        assert!(!muse_subscription_present_at(&auth));
        assert!(!muse_stored_credential_at(&auth));
    }
}
