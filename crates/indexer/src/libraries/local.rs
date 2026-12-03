//! Local-source dependency targets: the protocol a manifest's local
//! dependency uses, and the path it names. Pure path logic, no filesystem.

/// Classify a `DepVersion` with a `local_source` into a protocol tag.
///
/// The protocol drives how the target is looked up:
/// - `path` → filesystem path relative to the declaring folder (Cargo).
/// - `link` / `file` → filesystem path relative to the declaring folder (npm).
/// - `workspace` → name lookup inside the same monorepo (intra-workspace by
///   design — no cross-workspace edge).
pub fn local_source_protocol(source: &str, raw_version: &str) -> &'static str {
    if source == "Cargo.toml" {
        return "path";
    }
    if raw_version.starts_with("link:") {
        return "link";
    }
    if raw_version.starts_with("workspace:") {
        return "workspace";
    }
    if raw_version.starts_with("file:") {
        return "file";
    }
    "path"
}

/// Resolve a manifest-relative local-source target to an absolute filesystem
/// path.
///
/// - `link:` / `path=` / `file:` payloads are filesystem paths; resolve
///   against the declaring folder's abs_path and normalize `..` / `.` segments.
/// - `workspace:` payloads name a member (not a path); return `None` so the
///   caller knows to fall back to the name-based lookup path.
///
/// The result is NOT `.canonicalize`d — canonicalization requires the target
/// to exist and follows symlinks in a way that surprises the caller when the
/// folder is symlinked. Lexical normalization is enough for looking up in
/// `sensei.folders` by `abs_path`, which itself stores the pre-canonical path.
pub fn resolve_local_target(
    from_abs_path: &str,
    protocol: &str,
    target: &str,
) -> Option<std::path::PathBuf> {
    if protocol == "workspace" {
        return None;
    }
    let base = std::path::Path::new(from_abs_path);
    let joined = base.join(target);
    Some(lexical_normalize(&joined))
}

/// Lexical `..` / `.` normalization — no filesystem access. Behaves like
/// `Path::canonicalize` for lexically absolute inputs but does not require the
/// target to exist.
fn lexical_normalize(p: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_source_protocol_maps_cargo_and_npm_prefixes() {
        assert_eq!(local_source_protocol("Cargo.toml", "1.2.3"), "path");
        assert_eq!(local_source_protocol("package.json", "link:../actions"), "link");
        assert_eq!(local_source_protocol("package.json", "workspace:*"), "workspace");
        assert_eq!(local_source_protocol("package.json", "file:./x.tgz"), "file");
    }

    #[test]
    fn resolve_local_target_joins_relative_and_normalizes() {
        let resolved =
            resolve_local_target("/Users/j/Developer/rokkit/packages/ui", "link", "../actions");
        assert_eq!(
            resolved.as_deref(),
            Some(std::path::Path::new("/Users/j/Developer/rokkit/packages/actions"))
        );
    }

    #[test]
    fn resolve_local_target_handles_double_parent() {
        let resolved = resolve_local_target("/root/proj/a/b", "path", "../../other/c");
        assert_eq!(resolved.as_deref(), Some(std::path::Path::new("/root/proj/other/c")));
    }

    #[test]
    fn resolve_local_target_workspace_returns_none() {
        // workspace: is a name-based lookup, not a path — caller must
        // fall back to member-name resolution when it wants intra-workspace
        // routing. For 1a this branch is intentionally not wired.
        assert_eq!(resolve_local_target("/x/y", "workspace", "*"), None);
    }
}
