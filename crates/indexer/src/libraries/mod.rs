//! Library intelligence (workstream D) — a library declares the skills/agents/tools
//! it provides via a `sensei.library.json` manifest committed in its OWN repo; sensei
//! ingests that manifest into `sensei.library_content` (kind `skill` / `agent`) and
//! associates the capabilities to any workspace that depends on the library.
//!
//! This is `crate::libraries` — distinct from `crate::api::handlers::libraries` (the
//! HTTP handlers) and `crate::adapters::manifest` (per-ecosystem dependency parsing).

pub mod advisory;
pub mod dependencies;
pub mod local;
pub mod manifest;
pub mod registry;

use std::path::Path;

/// A library's `sensei.library.json`, resolved: capability bodies read from disk
/// and the declared package names carried through.
///
/// A named type rather than a tuple because there are four fields and clippy is
/// right that nobody can read the tuple. It also replaced
/// `load_manifest_from_root`, which returned three of them — two readers over one
/// file is how a caller silently stops seeing a field, and the packages field is
/// exactly the sort of thing that would have been missed.
#[derive(Debug, Clone)]
pub struct ResolvedManifest {
    /// The library's own name — what its capabilities are addressed by.
    pub library: String,
    /// Semver RANGE the capabilities apply to (free text in v1).
    pub version: String,
    pub skills: Vec<manifest::ProvidedSkill>,
    pub agents: Vec<manifest::ProvidedAgent>,
    /// Packages this library publishes under other names. Empty is the common case.
    pub packages: Vec<String>,
    /// The docs folder `llms.path` names, relative to the library's root (#341).
    pub llms_path: Option<String>,
    /// The library's site, and the release its docs describe.
    pub site: Option<String>,
    pub documents: Option<String>,
    /// The ecosystem the manifest states, when it does.
    pub ecosystem: Option<String>,
    /// Its GitHub repository, as `https://github.com/owner/repo` — the spelling
    /// a dependency's repository is compared in.
    pub repository: Option<String>,
    /// The manifest's `ref` — the tag/branch its docs and bodies describe.
    pub git_ref: Option<String>,
}

/// How deep to look for `sensei.library.json` under a scanned root.
///
/// 2 covers `<root>/<repo>/sensei.library.json`, which is where a sibling-repo
/// checkout puts it. Deeper would start walking `node_modules` and vendored trees
/// for a file that belongs at a repository root.
pub const MANIFEST_SCAN_DEPTH: usize = 2;

/// Every `sensei.library.json` under `root`, to `MANIFEST_SCAN_DEPTH`.
///
/// Bounded and non-recursive-by-default on purpose: a manifest belongs at a
/// repository root, and an unbounded walk here would repeat the mistake that put
/// 1,211 vendored folders in the graph (#129).
///
/// Skips a directory it cannot read rather than failing the whole scan — one
/// unreadable sibling should not stop the others being registered.
pub fn find_manifests(root: &Path, max_depth: usize) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut frontier = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = frontier.pop() {
        if dir.join(manifest::MANIFEST_FILENAME).is_file() {
            out.push(dir.clone());
            // A manifest marks a library root; do not descend into it looking for
            // more. A nested one would belong to a vendored copy, not to this tree.
            continue;
        }
        if depth >= max_depth {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            // Skip dotted and dependency directories — a manifest under
            // node_modules describes a vendored copy, not this checkout.
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            if p.is_dir() {
                frontier.push((p, depth + 1));
            }
        }
    }
    out.sort();
    out
}

/// Read and resolve a library's `sensei.library.json` from its local source root.
///
/// Capability bodies are filled from their `path` (relative to `root`). An entry
/// whose file cannot be read — or whose path escapes the root via `..` — is left
/// body-less and dropped downstream, never given a fabricated body.
///
/// `None` when there is no manifest or it is malformed.
pub fn read_manifest(root: &Path) -> Option<ResolvedManifest> {
    let text = std::fs::read_to_string(root.join(manifest::MANIFEST_FILENAME)).ok()?;
    let m = match manifest::parse_library_manifest(&text) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(error = %e, root = %root.display(), "read_manifest: invalid manifest, skipping");
            return None;
        }
    };
    Some(resolved_from(m, &|path: &str| {
        std::fs::read_to_string(root.join(path))
            .map_err(|e| tracing::warn!(path, error = %e, "load_manifest: could not read manifest entry file, skipping it"))
            .ok()
    }))
}

/// A parsed manifest with each skill's and agent's `body` filled from its `path`
/// by `read` — a file read under the library's root, or (for a dependency read
/// from its repository) a lookup of what was fetched. A path escaping the root
/// (`..`) is never read; an entry whose body cannot be had keeps `None`.
pub fn resolved_from(
    m: manifest::LibraryManifest,
    read: &dyn Fn(&str) -> Option<String>,
) -> ResolvedManifest {
    let fill = |body: &mut Option<String>, path: Option<&str>, name: &str| {
        if body.is_some() {
            return;
        }
        let Some(p) = path else { return };
        if p.contains("..") {
            tracing::warn!(
                entry = name,
                path = p,
                "load_manifest: refusing a manifest path that escapes the library root"
            );
            return;
        }
        *body = read(p);
    };
    let mut skills = m.skills;
    for s in &mut skills {
        fill(&mut s.body, s.path.as_deref(), &s.name);
    }
    let mut agents = m.agents;
    for a in &mut agents {
        fill(&mut a.body, a.path.as_deref(), &a.name);
    }
    ResolvedManifest {
        library: m.library,
        version: m.version,
        skills,
        agents,
        packages: m.packages,
        llms_path: m.llms.and_then(|l| l.path),
        site: m.site,
        documents: m.documents,
        ecosystem: m.ecosystem,
        repository: m
            .repo
            .map(serde_json::Value::String)
            .as_ref()
            .and_then(dependencies::github_repository)
            .map(|(owner, repo)| format!("https://github.com/{owner}/{repo}")),
        git_ref: m.git_ref,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_manifest_resolves_paths_and_drops_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("skills")).unwrap();
        std::fs::write(root.join("skills/styling.md"), "# styling body").unwrap();
        std::fs::write(
            root.join(manifest::MANIFEST_FILENAME),
            r#"{"library":"rokkit","version":">=1.3",
                "skills":[
                  {"name":"semantic-styles-rokkit","focus":"styling","path":"skills/styling.md"},
                  {"name":"missing","focus":"x","path":"skills/nope.md"},
                  {"name":"escape","focus":"y","path":"../secret"}
                ]}"#,
        )
        .unwrap();

        let m = read_manifest(root).unwrap();
        let (version, skills) = (m.version, m.skills);
        assert_eq!(version, ">=1.3");
        let styling = skills.iter().find(|s| s.focus == "styling").unwrap();
        assert_eq!(styling.body.as_deref(), Some("# styling body"), "path resolved to file body");
        assert!(
            skills.iter().find(|s| s.name == "missing").unwrap().body.is_none(),
            "unreadable path → no body"
        );
        assert!(
            skills.iter().find(|s| s.name == "escape").unwrap().body.is_none(),
            "`..` path is refused"
        );
    }

    #[test]
    fn find_manifests_finds_sibling_repos_and_stops_at_a_library_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // Two sibling library repos, one plain repo, and a vendored copy that must
        // NOT be picked up.
        for r in ["rokkit", "kavach"] {
            std::fs::create_dir_all(root.join(r)).unwrap();
            std::fs::write(
                root.join(r).join(manifest::MANIFEST_FILENAME),
                format!(r#"{{"library":"{r}","version":"1"}}"#),
            )
            .unwrap();
        }
        std::fs::create_dir_all(root.join("plain/src")).unwrap();
        std::fs::create_dir_all(root.join("app/node_modules/rokkit")).unwrap();
        std::fs::write(
            root.join("app/node_modules/rokkit").join(manifest::MANIFEST_FILENAME),
            r#"{"library":"rokkit","version":"1"}"#,
        )
        .unwrap();

        let found = find_manifests(root, MANIFEST_SCAN_DEPTH);
        assert_eq!(found.len(), 2, "the two sibling library repos: {found:?}");
        assert!(found.contains(&root.join("kavach")));
        assert!(found.contains(&root.join("rokkit")));
        assert!(
            !found.iter().any(|p| p.to_string_lossy().contains("node_modules")),
            "a vendored manifest describes someone else's copy, not this checkout",
        );
    }

    #[test]
    fn find_manifests_does_not_descend_into_a_library_root() {
        // A manifest marks a library root. Descending further would pick up a
        // nested/vendored manifest and register it as a second library.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let lib = root.join("lib");
        std::fs::create_dir_all(lib.join("packages/inner")).unwrap();
        std::fs::write(lib.join(manifest::MANIFEST_FILENAME), r#"{"library":"l","version":"1"}"#)
            .unwrap();
        std::fs::write(
            lib.join("packages/inner").join(manifest::MANIFEST_FILENAME),
            r#"{"library":"inner","version":"1"}"#,
        )
        .unwrap();

        let found = find_manifests(root, 4);
        assert_eq!(found, vec![lib], "stops at the library root");
    }

    #[test]
    fn read_manifest_carries_the_declared_packages() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join(manifest::MANIFEST_FILENAME),
            r#"{"library":"rokkit","version":">=1.3","packages":["@rokkit/ui","@rokkit/actions"]}"#,
        )
        .unwrap();
        let m = read_manifest(root).unwrap();
        assert_eq!(m.library, "rokkit");
        assert_eq!(m.version, ">=1.3");
        assert_eq!(m.packages, vec!["@rokkit/ui", "@rokkit/actions"]);
    }

    #[test]
    fn no_manifest_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_manifest(dir.path()).is_none());
    }
}

/// The packages a library publishes, derived from its WORKSPACE MEMBERS (02b S2).
/// PURE.
///
/// The manifest is the first source of this list, and measured against the
/// three real `sensei.library.json` files on this machine — rokkit, kavach,
/// dbd — **not one of them declares `packages`**. So the manifest alone leaves
/// `library_packages` empty, and with it the whole
/// node → package → library → content chain.
///
/// A `workspaces` array IS a declaration; it is simply stated in a different
/// file. `rokkit/package.json` lists `./packages/*`, which resolves to the 14
/// published `@rokkit/*` names that dependency detection already records — the
/// two identities meet with nothing inferred.
///
/// PRIVATE MEMBERS ARE EXCLUDED. `@rokkit/learn` is `apps/learn` with
/// `"private": true` — a first-party app, never published, so no dependency
/// file can ever name it. The grouping key is the package name a REFERENCE can
/// see (02b §4), and a name nothing can reference is not one.
///
/// NEVER a prefix rule (S3). `@rokkit/*` → rokkit is tempting and it is a
/// guess: `@types/node` belongs to no "types" library, and gateway's crates
/// share no prefix at all. An invented grouping is a fabricated fact about a
/// dependency, and it would be believed.
pub fn group_from_workspace(members: &[sensei_model::types::PackageInfo]) -> Vec<String> {
    let mut names: Vec<String> = members
        .iter()
        .filter(|m| !m.private)
        .map(|m| m.name.trim().to_string())
        .filter(|n| !n.is_empty())
        .collect();
    // Sorted and deduped so the grouping cannot depend on the order the
    // adapters happened to yield members in (R6).
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod grouping_tests {
    use super::*;
    use sensei_model::types::PackageInfo;

    fn pkg(name: &str, private: bool) -> PackageInfo {
        PackageInfo {
            name: name.to_string(),
            path: format!("packages/{name}"),
            version: None,
            pkg_type: "npm_workspace".into(),
            private,
        }
    }

    #[test]
    fn the_published_members_become_the_librarys_packages() {
        let got = group_from_workspace(&[
            pkg("@rokkit/ui", false),
            pkg("@rokkit/core", false),
            pkg("@rokkit/actions", false),
        ]);
        assert_eq!(got, vec!["@rokkit/actions", "@rokkit/core", "@rokkit/ui"]);
    }

    #[test]
    fn a_private_member_is_not_a_package_anything_can_reference() {
        // `@rokkit/learn` is apps/learn with "private": true — a first-party
        // app, never published, so no dependency file can name it. Grouping it
        // would add a row no reference can ever reach.
        let got = group_from_workspace(&[pkg("@rokkit/ui", false), pkg("@rokkit/learn", true)]);
        assert_eq!(got, vec!["@rokkit/ui"]);
    }

    #[test]
    fn packages_sharing_no_prefix_still_group_when_a_workspace_declares_them() {
        // S3's counterpart: grouping is DECLARED, so it works for libraries
        // whose packages are not named after them. A prefix rule fails here.
        let got = group_from_workspace(&[
            pkg("dbd-core", false),
            pkg("@devuser/adapters", false),
            pkg("totally-unrelated", false),
        ]);
        assert_eq!(got.len(), 3, "no prefix agreement required");
    }

    #[test]
    fn the_order_members_arrive_in_cannot_change_the_grouping() {
        // R6/A6. Adapters are asked in registry order; that must not leak.
        let a = group_from_workspace(&[pkg("z", false), pkg("a", false), pkg("m", false)]);
        let b = group_from_workspace(&[pkg("a", false), pkg("m", false), pkg("z", false)]);
        assert_eq!(a, b);
    }

    #[test]
    fn one_package_declared_by_two_adapters_yields_one_row() {
        // A repo with both a Cargo workspace and npm workspaces is asked of
        // every adapter, and the lists can overlap.
        let got = group_from_workspace(&[pkg("dup", false), pkg("dup", false)]);
        assert_eq!(got, vec!["dup"]);
    }

    #[test]
    fn a_repo_with_no_workspace_groups_nothing_and_that_is_not_an_error() {
        // S5: an ungrouped package stays ungrouped. COMPLETE, not wrong.
        assert!(group_from_workspace(&[]).is_empty());
    }
}
