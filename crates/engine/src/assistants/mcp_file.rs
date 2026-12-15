use super::helpers::{home, remove_sensei_from_json, upsert_sensei_in_json};
use super::trait_def::{Assistant, AssistantConfigureOk};
use std::path::PathBuf;

/// Entry format written to the MCP config file.
pub enum McpEntryFormat {
    /// `{"command": mcp_cmd, "args": []}` — used by most assistants
    Standard,
    /// `{"type": "local", "command": [mcp_cmd, ""], "enabled": true}` — OpenCode
    OpenCode,
}

/// Generic Assistant that reads/writes a JSON MCP config file.
/// Covers Claude Desktop, Cursor, Windsurf, Zed, Kiro, VS Code, and OpenCode.
pub struct McpFileAssistant {
    pub id: &'static str,
    pub family_id: Option<&'static str>,
    pub mcp_key: &'static str,
    pub config_rel: &'static str,
    pub entry_format: McpEntryFormat,
    /// App bundle names to check in /Applications and ~/Applications
    pub app_names: &'static [&'static str],
    /// Binary names to check on PATH
    pub bin_names: &'static [&'static str],
    /// Additional paths relative to $HOME to check for detection
    pub home_paths: &'static [&'static str],
}

/// Whether Claude Desktop's config carries a subscription session:
/// a non-empty OAuth token cache. Presence only — the credential
/// value is never read out, logged, or returned. A launched-but-
/// signed-out install has neither key (or empty values) and reads as
/// no login, exactly like an absent file.
fn claude_desktop_subscription_present_at(config_path: &std::path::Path) -> bool {
    let Ok(text) = std::fs::read_to_string(config_path) else { return false };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else { return false };
    ["oauth:tokenCache", "oauth:tokenCacheV2"]
        .iter()
        .any(|key| value.get(*key).and_then(|v| v.as_str()).is_some_and(|s| !s.trim().is_empty()))
}

impl Assistant for McpFileAssistant {
    fn id(&self) -> &str {
        self.id
    }
    fn family(&self) -> &str {
        self.family_id.unwrap_or(self.id)
    }
    fn mcp_key(&self) -> &str {
        self.mcp_key
    }
    fn config_path(&self) -> PathBuf {
        home().join(self.config_rel)
    }

    /// Claude Desktop signs in with its own subscription session,
    /// kept in the app's config beside the MCP file — the one generic
    /// file assistant whose host app carries a detectable login.
    /// Every other file assistant keeps the no-probe default.
    fn subscription_login_present(&self) -> bool {
        match self.id {
            "claude-desktop" => claude_desktop_subscription_present_at(
                &home().join("Library/Application Support/Claude/config.json"),
            ),
            _ => false,
        }
    }

    fn detect(&self) -> bool {
        let h = home();
        for app in self.app_names {
            if std::path::Path::new("/Applications").join(app).exists()
                || h.join("Applications").join(app).exists()
            {
                return true;
            }
        }
        for bin in self.bin_names {
            if sensei_foundation::util::which_binary(bin).is_some() {
                return true;
            }
        }
        for path in self.home_paths {
            if h.join(path).exists() {
                return true;
            }
        }
        false
    }

    fn configure(&self, mcp_cmd: &str) -> Result<AssistantConfigureOk, String> {
        let entry = match self.entry_format {
            McpEntryFormat::Standard => {
                serde_json::json!({"command": mcp_cmd, "args": []})
            }
            McpEntryFormat::OpenCode => {
                serde_json::json!({"type": "local", "command": [mcp_cmd, ""], "enabled": true})
            }
        };
        upsert_sensei_in_json(&self.config_path(), self.mcp_key, entry)?;
        Ok(AssistantConfigureOk { plugin: false, warnings: vec![] })
    }

    fn remove(&self) -> bool {
        remove_sensei_from_json(&self.config_path(), self.mcp_key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Claude Desktop keeps its subscription session in its own config
    // (`oauth:tokenCache*`); the generic file assistant must see it or
    // every subscription transition for claude-desktop refuses.
    #[test]
    fn claude_desktop_subscription_probe_reads_token_cache_presence() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        assert!(!claude_desktop_subscription_present_at(&config), "absent file, no login");

        std::fs::write(&config, r#"{"locale":"en"}"#).unwrap();
        assert!(!claude_desktop_subscription_present_at(&config), "launched but never signed in");

        std::fs::write(&config, r#"{"oauth:tokenCache":""}"#).unwrap();
        assert!(!claude_desktop_subscription_present_at(&config), "empty cache is no credential");

        std::fs::write(&config, r#"{"oauth:tokenCache":"opaque"}"#).unwrap();
        assert!(claude_desktop_subscription_present_at(&config), "signed-in token cache");

        std::fs::write(&config, r#"{"oauth:tokenCacheV2":"opaque"}"#).unwrap();
        assert!(claude_desktop_subscription_present_at(&config), "v2 token cache");

        std::fs::write(&config, "not json").unwrap();
        assert!(!claude_desktop_subscription_present_at(&config), "malformed reads as no login");
    }
}
