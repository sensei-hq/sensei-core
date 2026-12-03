//! The service registry (relay spec E1): add-ons that run beside the daemon
//! and extend it, each described by one manifest in `~/.sensei/services/`.
//!
//! The host names no add-on. It lists what this directory holds: an absent
//! add-on is simply not listed, so its nav entry, tools and hooks are hidden.
//! A manifest that cannot be used is REJECTED with a reason the caller logs,
//! never silently skipped, and one bad file never hides the others.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What an add-on offers the host. The host asks only services declaring a
/// capability; one it does not know (an add-on newer than the host) is kept as
/// [`Capability::Unsupported`] so the service still loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// `GET /mcp/tools` lists tools the MCP server forwards (E2).
    McpTools,
    /// Asked before a tool runs (`/hook/gate`, E6).
    PreToolDecision,
    /// Contributes nudges to a run (E7).
    RunNudges,
    #[serde(other)]
    Unsupported,
}

/// The add-on's entry in the app's nav (E3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceUi {
    /// Path under `base_url` the app opens.
    pub path: String,
    pub nav_title: String,
    pub glyph: String,
}

/// One add-on, as its manifest file describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceManifest {
    /// A slug: lowercase letters, digits and `-`.
    pub name: String,
    /// Loopback http only: the host forwards calls here.
    pub base_url: String,
    /// The toggle module that entitles it (E8).
    pub module: String,
    #[serde(default)]
    pub ui: Option<ServiceUi>,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
}

impl ServiceManifest {
    pub fn has(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }
}

/// A manifest file the registry could not use, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    pub path: PathBuf,
    pub reason: String,
}

/// What the services directory holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceRegistry {
    /// By name.
    pub services: Vec<ServiceManifest>,
    pub rejected: Vec<Rejected>,
}

/// The services directory under a sensei data directory.
pub fn services_dir(sensei_dir: &Path) -> PathBuf {
    sensei_dir.join("services")
}

/// `base_url` joined with an endpoint or UI path.
pub fn join_url(base_url: &str, path: &str) -> String {
    format!("{}{path}", base_url.trim_end_matches('/'))
}

/// Read every `*.json` manifest in `dir`. A missing directory is an empty
/// registry (no add-on installed); a directory that cannot be read is an error.
pub fn load(dir: &Path) -> std::io::Result<ServiceRegistry> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ServiceRegistry::default()),
        Err(e) => return Err(e),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            paths.push(path);
        }
    }
    paths.sort();

    let mut loaded: Vec<(PathBuf, ServiceManifest)> = Vec::new();
    let mut rejected = Vec::new();
    for path in paths {
        match read_manifest(&path) {
            Ok(manifest) => loaded.push((path, manifest)),
            Err(reason) => rejected.push(Rejected { path, reason }),
        }
    }

    let mut services = Vec::new();
    for (path, manifest) in &loaded {
        let claims = loaded.iter().filter(|(_, m)| m.name == manifest.name).count();
        if claims > 1 {
            rejected.push(Rejected {
                path: path.clone(),
                reason: format!("name `{}` is claimed by {claims} manifests", manifest.name),
            });
        } else {
            services.push(manifest.clone());
        }
    }
    services.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(ServiceRegistry { services, rejected })
}

fn read_manifest(path: &Path) -> Result<ServiceManifest, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let manifest: ServiceManifest =
        serde_json::from_str(&text).map_err(|e| format!("not a service manifest: {e}"))?;
    if !is_slug(&manifest.name) {
        return Err(format!(
            "name `{}` is not a slug (lowercase letters, digits, `-`)",
            manifest.name
        ));
    }
    if !is_loopback_http(&manifest.base_url) {
        return Err(format!(
            "base_url `{}` is not loopback http with a port (http://127.0.0.1:PORT, localhost or [::1])",
            manifest.base_url
        ));
    }
    Ok(manifest)
}

fn is_slug(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// `http://` + a loopback host + `:port`, then nothing or a path. Parsed by
/// hand and strictly: no userinfo, no other host, no default port.
fn is_loopback_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else { return false };
    let authority = rest.split_once('/').map_or(rest, |(authority, _)| authority);
    let Some((host, port)) = authority.rsplit_once(':') else { return false };
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
        && !port.is_empty()
        && port.parse::<u16>().is_ok_and(|p| p != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, file: &str, body: &str) {
        std::fs::write(dir.join(file), body).unwrap();
    }

    fn manifest(name: &str, base_url: &str) -> String {
        format!(r#"{{"name":"{name}","base_url":"{base_url}","module":"{name}"}}"#)
    }

    #[test]
    fn the_services_dir_is_under_the_sensei_dir() {
        assert_eq!(services_dir(Path::new("/h/.sensei")), PathBuf::from("/h/.sensei/services"));
    }

    #[test]
    fn a_url_joins_the_base_url_and_a_path() {
        assert_eq!(
            join_url("http://127.0.0.1:7799", "/mcp/tools"),
            "http://127.0.0.1:7799/mcp/tools"
        );
        assert_eq!(
            join_url("http://127.0.0.1:7799/", "/mcp/call"),
            "http://127.0.0.1:7799/mcp/call"
        );
        assert_eq!(
            join_url("http://127.0.0.1:7799/api", "/mcp/call"),
            "http://127.0.0.1:7799/api/mcp/call"
        );
    }

    #[test]
    fn a_missing_directory_is_an_empty_registry() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = load(&tmp.path().join("services")).unwrap();
        assert_eq!(reg, ServiceRegistry::default());
    }

    #[test]
    fn a_directory_that_is_a_file_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("services");
        std::fs::write(&file, "").unwrap();
        assert!(load(&file).is_err());
    }

    #[test]
    fn a_manifest_loads_with_every_field() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            tmp.path(),
            "fake.json",
            r#"{"name":"fake","base_url":"http://127.0.0.1:7799","module":"fake-mod",
                "ui":{"path":"/ui","nav_title":"Fake","glyph":"spark"},
                "capabilities":["mcp_tools","pre_tool_decision","run_nudges"]}"#,
        );
        let reg = load(tmp.path()).unwrap();
        assert_eq!(reg.rejected, vec![]);
        assert_eq!(
            reg.services,
            vec![ServiceManifest {
                name: "fake".into(),
                base_url: "http://127.0.0.1:7799".into(),
                module: "fake-mod".into(),
                ui: Some(ServiceUi {
                    path: "/ui".into(),
                    nav_title: "Fake".into(),
                    glyph: "spark".into()
                }),
                capabilities: vec![
                    Capability::McpTools,
                    Capability::PreToolDecision,
                    Capability::RunNudges
                ],
            }]
        );
        assert!(reg.services[0].has(Capability::RunNudges));
    }

    #[test]
    fn services_are_listed_by_name_and_other_files_are_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "b.json", &manifest("zeta", "http://localhost:7801"));
        write(tmp.path(), "a.json", &manifest("alpha", "http://[::1]:7800"));
        write(tmp.path(), "notes.txt", "not a manifest");
        let reg = load(tmp.path()).unwrap();
        let names: Vec<_> = reg.services.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["alpha", "zeta"]);
        assert_eq!(reg.rejected, vec![]);
    }

    #[test]
    fn an_unknown_capability_keeps_the_service() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            tmp.path(),
            "f.json",
            r#"{"name":"f","base_url":"http://127.0.0.1:7799","module":"f","capabilities":["teleport","mcp_tools"]}"#,
        );
        let reg = load(tmp.path()).unwrap();
        assert_eq!(reg.services.len(), 1, "{:?}", reg.rejected);
        assert_eq!(reg.services[0].capabilities, [Capability::Unsupported, Capability::McpTools]);
        assert!(reg.services[0].has(Capability::McpTools));
    }

    #[test]
    fn a_bad_manifest_is_rejected_with_its_path_and_the_others_load() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "good.json", &manifest("good", "http://127.0.0.1:7799"));
        write(tmp.path(), "broken.json", "{ not json");
        write(tmp.path(), "nomodule.json", r#"{"name":"x","base_url":"http://127.0.0.1:1"}"#);
        let reg = load(tmp.path()).unwrap();
        assert_eq!(reg.services.len(), 1);
        assert_eq!(reg.services[0].name, "good");
        let mut paths: Vec<_> = reg.rejected.iter().map(|r| r.path.clone()).collect();
        paths.sort();
        assert_eq!(paths, [tmp.path().join("broken.json"), tmp.path().join("nomodule.json")]);
        assert!(reg.rejected.iter().all(|r| !r.reason.is_empty()));
    }

    #[test]
    fn only_a_loopback_http_base_url_is_accepted() {
        for bad in [
            "https://127.0.0.1:7799",
            "http://example.com:7799",
            "http://10.0.0.5:7799",
            "http://127.0.0.1.evil.com:7799",
            "http://user@127.0.0.1:7799",
            "http://127.0.0.1",
            "http://127.0.0.1:notaport",
            "127.0.0.1:7799",
        ] {
            let tmp = tempfile::tempdir().unwrap();
            write(tmp.path(), "s.json", &manifest("s", bad));
            let reg = load(tmp.path()).unwrap();
            assert!(reg.services.is_empty(), "{bad} was accepted");
            assert_eq!(reg.rejected.len(), 1, "{bad}");
            assert!(
                reg.rejected[0].reason.contains("base_url"),
                "{bad}: {}",
                reg.rejected[0].reason
            );
        }
        for good in [
            "http://127.0.0.1:7799",
            "http://localhost:7799",
            "http://[::1]:7799/",
            "http://127.0.0.1:7799/api",
        ] {
            let tmp = tempfile::tempdir().unwrap();
            write(tmp.path(), "s.json", &manifest("s", good));
            assert_eq!(load(tmp.path()).unwrap().services.len(), 1, "{good} was rejected");
        }
    }

    #[test]
    fn a_name_must_be_a_slug() {
        for bad in ["", "Relay", "re lay", "re/lay", "-relay"] {
            let tmp = tempfile::tempdir().unwrap();
            write(
                tmp.path(),
                "s.json",
                &format!(r#"{{"name":"{bad}","base_url":"http://127.0.0.1:7799","module":"m"}}"#),
            );
            let reg = load(tmp.path()).unwrap();
            assert!(reg.services.is_empty(), "{bad:?} was accepted");
            assert!(reg.rejected[0].reason.contains("name"), "{bad:?}");
        }
    }

    #[test]
    fn two_manifests_claiming_one_name_are_both_rejected() {
        // Neither can be told to be the real one, so neither is trusted.
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "a.json", &manifest("dup", "http://127.0.0.1:7799"));
        write(tmp.path(), "b.json", &manifest("dup", "http://127.0.0.1:7800"));
        write(tmp.path(), "c.json", &manifest("other", "http://127.0.0.1:7801"));
        let reg = load(tmp.path()).unwrap();
        let names: Vec<_> = reg.services.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["other"]);
        assert_eq!(reg.rejected.len(), 2);
        assert!(reg.rejected.iter().all(|r| r.reason.contains("dup")));
    }
}
