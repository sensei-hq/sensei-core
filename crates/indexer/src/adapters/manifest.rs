//! `ManifestAdapter` trait + ecosystem impls.
//!
//! The daemon used to switch on manifest filenames inline in ten places
//! (`libraries.rs`, `scan_logic.rs`, `detector.rs`, `external_links.rs`,
//! `summary.rs`, etc.). This module holds one adapter per ecosystem and a
//! single dispatch function.
//!
//! Dispatch is static — `manifest_adapter_for_filename(filename)` returns a
//! `&'static dyn ManifestAdapter` when the filename is recognised, and each
//! impl is a zero-sized type so there's no allocation on the hot path.

use crate::lib_indexer::DepVersion;
use sensei_model::types::PackageInfo;
use std::path::Path;

mod cargo;
mod cmake;
mod composer;
mod dbd;
mod dotnet;
mod go;
mod gradle;
mod make;
mod maven;
pub mod members;
mod npm;
mod pyproject;
mod ruby;
mod swiftpm;
pub mod workspace;
mod xml;

/// One resolved pin read out of a LOCKFILE (02 S6b).
///
/// The distinction from [`DepVersion`] is the whole point. A manifest states a
/// RANGE — `^2.8.0` — and `clean_version` strips the operator, so the stored
/// `2.8.0` is a range FLOOR indistinguishable from a pin. Only the lockfile
/// holds what is actually installed, and that is what this carries.
// Built ahead of its caller: cutover (`docs/spec/indexer/10-cutover.md`) is
// what gives this one, and the shipped indexer under `sensei_model::languages` owns
// the graph until then. Not a licence for genuinely dead code.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedVersion {
    pub name: String,
    pub version: String,
}

/// Adapter for a specific ecosystem's manifest format.
pub trait ManifestAdapter: Send + Sync {
    /// Fixed manifest filenames this adapter recognises (typically one).
    /// For ecosystems whose manifest names are extension-based (`.csproj`,
    /// `.sln`), leave this empty and populate [`Self::manifest_extensions`].
    fn manifest_filenames(&self) -> &[&'static str];

    /// Filename extensions (no dot) this adapter recognises when the
    /// ecosystem lacks fixed manifest names — used by .NET
    /// (`.csproj` / `.fsproj` / `.sln`). Default: none.
    fn manifest_extensions(&self) -> &[&'static str] {
        &[]
    }

    /// True when `filename` belongs to this adapter. Default impl accepts
    /// any name matching `manifest_filenames` or ending with a dot + any
    /// entry from `manifest_extensions`. Callers should prefer this over
    /// touching either list directly so extension-only adapters keep working.
    fn accepts(&self, filename: &str) -> bool {
        if self.manifest_filenames().contains(&filename) {
            return true;
        }
        let Some(dot) = filename.rfind('.') else { return false };
        let ext = &filename[dot + 1..];
        self.manifest_extensions().iter().any(|e| e.eq_ignore_ascii_case(ext))
    }

    /// The name the ecosystem's TOOL gives a manifest that states none — for
    /// MSBuild, `$(AssemblyName)` defaults to the project file's name.
    ///
    /// Default: none. Most ecosystems have no such rule, and naming a package
    /// after anything the tool would not is an identity no dependency edge
    /// spells (R4) — a `package.json` with no `name` still names nothing.
    fn name_by_tool_default(&self, _filename: &str) -> Option<String> {
        None
    }

    /// Lockfile names this adapter can read (02 S6b). Default: none, so no
    /// existing adapter breaks by not implementing it.
    ///
    /// Deliberately SEPARATE from [`Self::manifest_filenames`], and
    /// [`Self::accepts`] must keep answering for manifests only: a lockfile is
    /// a different grammar, and routing one into [`Self::parse_dependencies`]
    /// would parse the wrong thing and quietly return nothing.
    #[allow(dead_code)]
    fn lockfile_filenames(&self) -> &[&'static str] {
        &[]
    }

    /// True when `filename` is a lockfile this adapter reads.
    #[allow(dead_code)]
    fn accepts_lockfile(&self, filename: &str) -> bool {
        self.lockfile_filenames().contains(&filename)
    }

    /// The resolved pins in a lockfile. Default: none.
    ///
    /// Takes the FILENAME as well as the content because one ecosystem has
    /// several lockfile formats that share no grammar — npm alone has
    /// `package-lock.json`, `bun.lock`, `yarn.lock` and `pnpm-lock.yaml`, and
    /// an adapter handed only the bytes would have to sniff which it was
    /// given. (02 S6b writes this without the filename; that spec predates
    /// noticing the one-adapter-many-formats case.)
    ///
    /// Returns pins for EVERY package in the file, including transitive ones.
    /// That is not a transitive-dependency leak: the caller looks its already
    /// chosen direct deps up BY NAME and never enumerates the result — the
    /// manifest selects which packages, the lockfile supplies which version
    /// (02b S11).
    #[allow(dead_code)]
    fn parse_lockfile(&self, _filename: &str, _content: &str) -> Vec<PinnedVersion> {
        Vec::new()
    }

    /// Ecosystem slug. For a package manifest ([`Self::is_package_manifest`])
    /// it is a `sensei.library_ecosystem` value (`"npm"`, `"cargo"`, `"pypi"`,
    /// …); a command-only manifest names its tool (`"make"`, `"just"`).
    fn ecosystem(&self) -> &'static str;

    /// True when this manifest declares a PACKAGE — a library identity and its
    /// dependencies. False for a command-only manifest (a Makefile, a
    /// justfile): it only names commands, so it is never a library's ecosystem.
    fn is_package_manifest(&self) -> bool {
        true
    }

    /// Parse the raw contents of a manifest into dependency entries.
    ///
    /// Delegates the local-source protocol detection to shared helpers so
    /// npm `link:`/`workspace:`/`file:` and Cargo `path=` all set
    /// `DepVersion.local_source` the same way.
    fn parse_dependencies(&self, content: &str) -> Vec<DepVersion>;

    /// True if this manifest content declares a workspace root (npm
    /// `workspaces`, `Cargo.toml [workspace]`, `pnpm-workspace.yaml`, `go.work`).
    fn is_workspace_root(&self, content: &str) -> bool;

    /// Parse identity metadata (name, version, description) from a manifest.
    fn parse_manifest(&self, content: &str) -> ParsedManifest;

    /// Stack labels this manifest indicates (e.g. `["rust"]`, `["svelte"]`,
    /// `["typescript"]`, `["python"]`, `["go"]`). Framework detection (React,
    /// Svelte, Vue, Next) for npm happens here so the label vocabulary lives
    /// with the ecosystem that owns it. Default: the ecosystem slug.
    fn stack_labels(&self, _content: &str) -> Vec<&'static str> {
        vec![self.ecosystem()]
    }

    /// Infer a folder's semantic `folder_role` (`"library"` / `"tool"` /
    /// `"website"` / `"docs"`) from its manifest and filesystem signals.
    /// Returns `None` to leave the role unset. Default: `None` — ecosystems
    /// without a role-inference rule (Go, Python today) don't classify.
    fn infer_role(
        &self,
        _parsed: &ParsedManifest,
        _content: &str,
        _fs: &FsSignals,
    ) -> Option<&'static str> {
        None
    }

    /// Enumerate workspace-member packages of a repo root. Default: none —
    /// ecosystems that don't have a workspace concept (pyproject today) return
    /// an empty vector. Called by [`members::detect_workspace_members`].
    fn detect_workspace_members(&self, _repo_root: &Path) -> Vec<PackageInfo> {
        Vec::new()
    }

    /// The workspace ROOT's own package, when the root manifest declares one.
    /// Default: none.
    ///
    /// A workspace root is often a package in its own right and is NOT in its
    /// own member list, so [`Self::detect_workspace_members`] never returns it.
    /// Measured: `dbd`'s root is `dbd-cli`, publishable, named differently from
    /// the library — so a dependency on `dbd-cli` reached no library at all.
    ///
    /// Returns the same `PackageInfo` shape as a member, `private` included,
    /// which is what keeps the answer right for the other two roots on this
    /// machine: rokkit's root is `rokkit` with `"private": true` and kavach's
    /// is `kavach-workspace`, also private — container names, never published.
    fn root_package(&self, _repo_root: &Path) -> Option<PackageInfo> {
        None
    }

    /// Discoverable named commands the ecosystem exposes for this manifest
    /// (#83 T1 commands surface). Feeds `sensei.folder_commands` so the
    /// project window's action buttons + the future `get_commands` MCP
    /// tool + AI-assistant "how do I run tests here?" queries all read from
    /// one authoritative source.
    ///
    /// Canonical `category` verbs (see [`sensei_model::model::command_category::categorise`]):
    /// `test` / `build` / `lint` / `run` / `format` / `typecheck` / `e2e`
    /// / `bench` / `docs` / `start` / `dev`. Ecosystems that don't expose
    /// named commands (Go, Maven at manifest level) return an empty vec —
    /// their conventional commands (`go test ./...`, `mvn test`) can be
    /// synthesised elsewhere and don't belong in the manifest-derived
    /// table.
    ///
    /// Default: empty. Override per-ecosystem to opt in.
    fn parse_commands(&self, _content: &str) -> Vec<DiscoveredCommand> {
        Vec::new()
    }
}

/// One command discovered from a manifest. Persisted into
/// `sensei.folder_commands`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredCommand {
    /// Raw name as it appears in the manifest (e.g. `test:unit`, `build-fast`).
    pub raw_name: String,
    /// Full command line to invoke (`bun test:unit`, `npm run build-fast`).
    pub command_line: String,
    /// Canonical verb — one of the vocabulary in
    /// [`sensei_model::model::command_category::categorise`]. `None` for entries whose intent
    /// isn't discoverable from name alone (a caller-classifier can post-
    /// process, but the adapter shouldn't guess).
    pub category: Option<&'static str>,
}

/// Build a batch of [`DiscoveredCommand`]s from a conventional list —
/// Whether a manifest-supplied name may be embedded in a command line.
///
/// A script key is an ARBITRARY string chosen by whoever wrote the manifest,
/// and `command_line` is later whitespace-split into argv by
/// [`crate::checker`]. So a key containing a space smuggles extra ARGUMENTS
/// into the process we spawn, and a key starting with `-` smuggles a FLAG.
///
/// That is not theoretical. A `package.json` script named
/// `test --script-shell=./evil.sh` yields `npm run test --script-shell=./evil.sh`;
/// npm accepts `--script-shell` anywhere in its argv and uses that path as the
/// interpreter for every script it then runs — arbitrary code execution in the
/// daemon, from a file the indexer walked. Verified against npm 11.11.0.
///
/// Rejected rather than escaped: a name we cannot safely spell is not a command
/// anyone asked us to offer, and dropping it loses nothing but the button.
/// Quoting would need the whole pipeline to agree on a quoting dialect, and the
/// sink splits on whitespace precisely because it assumes there is none.
pub fn is_safe_command_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains(char::is_whitespace)
        && !name.contains(['"', '\'', '`', '$', ';', '&', '|', '<', '>', '(', ')', '\n', '\r'])
}

/// `(subcommand, canonical_category)` pairs — for ecosystems whose commands
/// are not manifest-derived (Cargo, Go, Maven, Gradle, .NET, SwiftPM). The
/// `cli` is prepended verbatim to each subcommand to form `command_line`
/// (`cargo test`, `go test ./...`, `mvn test`). The `raw_name` is the
/// subcommand itself so uniqueness on (folder_id, raw_name) is stable across
/// scans.
pub fn conventional_commands(cli: &str, entries: &[(&str, &str)]) -> Vec<DiscoveredCommand> {
    entries
        .iter()
        .map(|(sub, verb)| DiscoveredCommand {
            raw_name: (*sub).to_string(),
            command_line: format!("{cli} {sub}"),
            category: Some(canonical_verb(verb)),
        })
        .collect()
}

/// Interns a category string to the `&'static` form the DDL check constraint
/// expects. Panics on unknown verbs — the input is always a compile-time
/// constant inside this crate, so a typo would be caught at test time.
fn canonical_verb(verb: &str) -> &'static str {
    match verb {
        "test" => "test",
        "build" => "build",
        "lint" => "lint",
        "run" => "run",
        "format" => "format",
        "typecheck" => "typecheck",
        "e2e" => "e2e",
        "bench" => "bench",
        "docs" => "docs",
        "start" => "start",
        "dev" => "dev",
        other => panic!(
            "unknown canonical verb: {other} — extend canonical_verb / command_category vocabulary"
        ),
    }
}

/// Identity metadata for a manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedManifest {
    pub name: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
}

/// Filesystem-side signals the caller supplies to `infer_role`. Kept in one
/// struct so the trait method stays stable when new signals are added.
#[derive(Debug, Clone, Default)]
pub struct FsSignals {
    /// `src/lib.rs` exists (Rust library entry point).
    pub has_lib_rs: bool,
    /// `src/routes/` exists (SvelteKit / web-app route tree).
    pub has_src_routes: bool,
    /// Folder's own directory name — reserved for future adapters that
    /// classify by folder name (e.g. `docs/` → docs). Today the docs fallback
    /// lives at the `classify_role` layer since it isn't tied to any manifest.
    #[allow(dead_code)]
    pub dir_name: String,
}

/// Pick the adapter for a manifest filename.
///
/// Returns `None` for unknown filenames — callers fall back to the legacy
/// path until every ecosystem is migrated.
pub fn manifest_adapter_for_filename(filename: &str) -> Option<&'static dyn ManifestAdapter> {
    for a in registered_adapters() {
        if a.accepts(filename) {
            return Some(*a);
        }
    }
    None
}

/// All registered ManifestAdapter impls. Add new ecosystems here.
pub fn registered_adapters() -> &'static [&'static dyn ManifestAdapter] {
    &[
        &npm::NpmManifestAdapter,
        &cargo::CargoManifestAdapter,
        &pyproject::PyprojectManifestAdapter,
        &go::GoManifestAdapter,
        &maven::MavenManifestAdapter,
        &dotnet::DotnetManifestAdapter,
        &gradle::GradleManifestAdapter,
        &make::MakeManifestAdapter,
        &make::JustManifestAdapter,
        &ruby::RubyManifestAdapter,
        &composer::ComposerManifestAdapter,
        &swiftpm::SwiftPmManifestAdapter,
        &cmake::CMakeManifestAdapter,
        &dbd::DbdManifestAdapter,
    ]
}

/// Every distinct manifest filename any registered adapter recognises. Used by
/// filesystem walks (subproject discovery, manifest scanning) that need to
/// know "is there a known manifest in this directory?" without knowing which
/// ecosystem it belongs to.
pub fn all_manifest_filenames() -> Vec<&'static str> {
    let mut out: Vec<&'static str> =
        registered_adapters().iter().flat_map(|a| a.manifest_filenames().iter().copied()).collect();
    out.sort();
    out.dedup();
    out
}

/// Every distinct lockfile name any registered adapter can READ.
///
/// The mirror of [`all_manifest_filenames`], and derived the same way so that
/// registering an adapter is the ONE line that teaches the whole system about
/// its ecosystem. This replaced a hand-written constant that had drifted in
/// both directions: it named nine lockfiles no adapter has a parser for
/// (`pnpm-lock.yaml`, `yarn.lock`, `poetry.lock`, `go.sum`, …) and omitted one
/// that npm reads (`npm-shrinkwrap.json`).
///
/// CAPABILITY, NOT VOCABULARY — an adapter lists only formats it can parse, so
/// a name here is a promise the pins will actually arrive. `bun.lockb` is
/// absent on purpose: it is binary, and npm's adapter says listing it "would
/// claim a reader this adapter does not have".
pub fn all_lockfile_filenames() -> Vec<&'static str> {
    let mut out: Vec<&'static str> =
        registered_adapters().iter().flat_map(|a| a.lockfile_filenames().iter().copied()).collect();
    out.sort();
    out.dedup();
    out
}

/// Every distinct manifest extension any registered adapter recognises. Used
/// by filesystem walks to catch ecosystems whose manifests are extension-keyed
/// (`.csproj` / `.fsproj` / `.sln`) rather than fixed-name.
pub fn all_manifest_extensions() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = registered_adapters()
        .iter()
        .flat_map(|a| a.manifest_extensions().iter().copied())
        .collect();
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_returns_npm_for_package_json() {
        let a = manifest_adapter_for_filename("package.json").unwrap();
        assert_eq!(a.ecosystem(), "npm");
    }

    #[test]
    fn dispatch_returns_none_for_unknown_filename() {
        assert!(manifest_adapter_for_filename("BUILD.bazel").is_none());
        assert!(manifest_adapter_for_filename("").is_none());
    }

    #[test]
    fn dispatch_returns_cargo_for_cargo_toml() {
        let a = manifest_adapter_for_filename("Cargo.toml").unwrap();
        assert_eq!(a.ecosystem(), "cargo");
    }

    #[test]
    fn dispatch_returns_pyproject_for_pyproject_toml() {
        let a = manifest_adapter_for_filename("pyproject.toml").unwrap();
        assert_eq!(a.ecosystem(), "pypi");
    }

    #[test]
    fn dispatch_returns_go_for_go_mod() {
        let a = manifest_adapter_for_filename("go.mod").unwrap();
        assert_eq!(a.ecosystem(), "go");
    }

    #[test]
    fn dispatch_returns_maven_for_pom_xml() {
        let a = manifest_adapter_for_filename("pom.xml").unwrap();
        assert_eq!(a.ecosystem(), "maven");
    }

    #[test]
    fn dispatch_returns_dotnet_for_csproj_by_extension() {
        let a = manifest_adapter_for_filename("MyApp.csproj").unwrap();
        assert_eq!(a.ecosystem(), "nuget");
    }

    #[test]
    fn dispatch_returns_dotnet_for_sln_by_extension() {
        let a = manifest_adapter_for_filename("solution.sln").unwrap();
        assert_eq!(a.ecosystem(), "nuget");
    }

    #[test]
    fn dispatch_returns_gradle_for_build_gradle() {
        let a = manifest_adapter_for_filename("build.gradle").unwrap();
        assert_eq!(a.ecosystem(), "maven");
        let b = manifest_adapter_for_filename("build.gradle.kts").unwrap();
        assert_eq!(b.ecosystem(), "maven");
    }

    #[test]
    fn dispatch_returns_ruby_for_gemfile() {
        let a = manifest_adapter_for_filename("Gemfile").unwrap();
        assert_eq!(a.ecosystem(), "rubygems");
    }

    #[test]
    fn dispatch_returns_composer_for_composer_json() {
        let a = manifest_adapter_for_filename("composer.json").unwrap();
        assert_eq!(a.ecosystem(), "composer");
    }

    #[test]
    fn dispatch_returns_swiftpm_for_package_swift() {
        let a = manifest_adapter_for_filename("Package.swift").unwrap();
        assert_eq!(a.ecosystem(), "swiftpm");
    }

    #[test]
    fn all_manifest_filenames_includes_every_ecosystem() {
        let names = all_manifest_filenames();
        for expected in ["Cargo.toml", "package.json", "pyproject.toml", "go.mod", "pom.xml"] {
            assert!(names.contains(&expected), "missing {expected} in {names:?}");
        }
    }

    // ── conventional_commands helper ─────────────────────────────────

    /// THE ARGUMENT-INJECTION PAYLOAD IS REJECTED.
    ///
    /// `command_line` is whitespace-split into argv by `crate::checker`, so a
    /// script key containing a space contributes extra ARGUMENTS to the process
    /// we spawn. Verified against npm 11.11.0: a key named
    /// `test --script-shell=./evil.sh` makes npm use that path as the
    /// interpreter for every script it runs — arbitrary code execution in the
    /// daemon, planted by a file the indexer merely walked.
    #[test]
    fn a_script_name_cannot_smuggle_arguments_into_the_command_line() {
        // The live PoC payload.
        assert!(!is_safe_command_name("test --script-shell=./evil.sh"));
        // Any whitespace is enough — the sink splits on it.
        assert!(!is_safe_command_name("build --prefix /etc"));
        assert!(!is_safe_command_name("a\tb"));
        // A leading dash IS a flag, with no space needed.
        assert!(!is_safe_command_name("--script-shell=./evil.sh"));
        // Shell metacharacters, in case a sink ever gains a shell.
        for bad in ["a;b", "a|b", "a&b", "a$(b)", "a`b`", "a>b", "a\nb"] {
            assert!(!is_safe_command_name(bad), "{bad} must be rejected");
        }
        // Ordinary script names still work — the guard must not empty the UI.
        for good in ["test", "test:unit", "build-fast", "lint_all", "e2e.ci"] {
            assert!(is_safe_command_name(good), "{good} must be allowed");
        }
    }

    /// The guard is applied by EVERY adapter that interpolates a name, not just
    /// the one the PoC used.
    #[test]
    fn no_adapter_emits_a_command_line_with_an_injected_argument() {
        let payload = "test --script-shell=./evil.sh";
        let cases: Vec<(&str, String)> = vec![
            ("npm", format!(r#"{{"scripts":{{"{payload}":"x"}}}}"#)),
            ("composer", format!(r#"{{"scripts":{{"{payload}":"x"}}}}"#)),
            ("pypi", format!("[tool.poetry.scripts]\n\"{payload}\" = \"x\"\n")),
        ];
        for (eco, content) in cases {
            let adapter = registered_adapters()
                .iter()
                .find(|a| a.ecosystem() == eco)
                .unwrap_or_else(|| panic!("no adapter for {eco}"));
            for cmd in adapter.parse_commands(&content) {
                assert!(
                    !cmd.command_line.contains("--script-shell"),
                    "{eco} emitted an injected command line: {}",
                    cmd.command_line
                );
            }
        }
    }

    #[test]
    fn conventional_commands_prefixes_cli_and_categorises() {
        let cmds = conventional_commands("cargo", &[("test", "test"), ("build", "build")]);
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].raw_name, "test");
        assert_eq!(cmds[0].command_line, "cargo test");
        assert_eq!(cmds[0].category, Some("test"));
        assert_eq!(cmds[1].command_line, "cargo build");
    }

    #[test]
    #[should_panic(expected = "unknown canonical verb")]
    fn canonical_verb_panics_on_typo_so_tests_catch_it() {
        // Guard against a copy-paste typo like "tests" instead of "test" —
        // this panic surfaces during test time, never in production.
        conventional_commands("x", &[("y", "testz")]);
    }

    #[test]
    fn every_registered_adapter_produces_at_least_one_command_or_none_intentionally() {
        // Sanity: for the ecosystems that emit conventional commands we
        // expect at least a `test` entry, since "how do I test this?" is
        // the load-bearing question. npm/composer/pyproject are content-
        // driven so an empty manifest is legitimately empty.
        for adapter in registered_adapters() {
            let cmds = adapter.parse_commands("");
            let has_test = cmds.iter().any(|c| c.category == Some("test"));
            match adapter.ecosystem() {
                "cargo" | "go" | "maven" | "nuget" | "swiftpm" | "rubygems" => {
                    assert!(
                        has_test,
                        "{} adapter must emit a `test` conventional command on empty content",
                        adapter.ecosystem()
                    );
                }
                _ => { /* content-driven adapters (npm/composer/pyproject) are fine with empty */ }
            }
        }
    }

    #[test]
    fn all_manifest_extensions_includes_dotnet_variants() {
        let exts = all_manifest_extensions();
        for expected in ["csproj", "fsproj", "sln"] {
            assert!(exts.contains(&expected), "missing {expected} in {exts:?}");
        }
    }
}
