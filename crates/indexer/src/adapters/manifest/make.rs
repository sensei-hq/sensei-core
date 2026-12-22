//! `MakeManifestAdapter` + `JustManifestAdapter` — target discovery.
//!
//! Makefile and justfile targets are how most polyglot repos declare
//! their commands (`make test`, `just lint`), and they were the one
//! manifest family with no adapter: `folder_commands` only ever saw
//! npm/composer/pyproject scripts and synthesized conventional verbs.
//! These adapters read target names out of the file itself — declared,
//! not invented — so `get_commands` and the workspace action buttons
//! ground on what the project actually offers. Recipe bodies are never
//! executed or quoted; only names, with `make <target>` / `just
//! <target>` as the command lines. Names that cannot be spelled safely
//! in a command line are dropped (see `is_safe_command_name`).

use super::{DiscoveredCommand, ManifestAdapter, ParsedManifest};
use crate::lib_indexer::DepVersion;
use std::collections::HashSet;

pub struct MakeManifestAdapter;

pub struct JustManifestAdapter;

fn push_unique(out: &mut Vec<String>, seen: &mut HashSet<String>, name: &str) {
    if seen.insert(name.to_string()) {
        out.push(name.to_string());
    }
}

/// Target names from Makefile content, in first-appearance order.
/// `.PHONY:` declarations count (they name targets even when the rule
/// body lives elsewhere in the file); pattern rules (`%.o`), variable
/// assignments (including `:=`), variable-named targets (`$(T)`), and
/// dotted special targets are not commands anyone runs by name.
fn make_targets(content: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in content.lines() {
        if raw.starts_with('\t') {
            continue; // recipe body
        }
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix(".PHONY:") {
            for tok in rest.split_whitespace() {
                push_unique(&mut out, &mut seen, tok);
            }
            continue;
        }
        let Some(colon) = line.find(':') else { continue };
        if line[colon..].starts_with(":=") {
            continue; // immediate assignment (`CC := clang`), not a target
        }
        let head = &line[..colon];
        if head.contains('=') || head.contains('$') || head.contains('%') {
            continue; // assignment (`FOO := x`, `export FOO = x`) or pattern/variable target
        }
        let name = head.trim();
        if name.is_empty() || name.contains(char::is_whitespace) || name.starts_with('.') {
            continue;
        }
        push_unique(&mut out, &mut seen, name);
    }
    out
}

/// Recipe names from justfile content, in first-appearance order.
/// Just recipes are unindented `name [params]: [deps]` lines; indented
/// bodies, `:=` assignments, and `_`-private recipes are not commands
/// (just itself hides `_`-recipes from `just --list`).
fn just_targets(content: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in content.lines() {
        if raw.starts_with(char::is_whitespace) {
            continue; // recipe body / indented comment
        }
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(colon) = line.find(':') else { continue };
        if line[colon..].starts_with(":=") {
            continue; // assignment, not a recipe
        }
        let Some(name) = line[..colon].split_whitespace().next() else { continue };
        if name.starts_with('_') || name.contains('=') || name.contains('$') {
            continue;
        }
        push_unique(&mut out, &mut seen, name);
    }
    out
}

fn to_commands(names: Vec<String>, cli: &str) -> Vec<DiscoveredCommand> {
    names
        .iter()
        .filter(|n| super::is_safe_command_name(n))
        .map(|n| DiscoveredCommand {
            raw_name: n.clone(),
            command_line: format!("{cli} {n}"),
            category: sensei_model::model::command_category::categorise(n),
        })
        .collect()
}

impl ManifestAdapter for MakeManifestAdapter {
    fn manifest_filenames(&self) -> &[&'static str] {
        &["Makefile", "makefile", "GNUmakefile"]
    }

    fn ecosystem(&self) -> &'static str {
        "make"
    }

    fn is_package_manifest(&self) -> bool {
        false
    }

    fn parse_dependencies(&self, _content: &str) -> Vec<DepVersion> {
        Vec::new()
    }

    fn is_workspace_root(&self, _content: &str) -> bool {
        false
    }

    fn parse_manifest(&self, _content: &str) -> ParsedManifest {
        ParsedManifest::default()
    }

    fn parse_commands(&self, content: &str) -> Vec<DiscoveredCommand> {
        to_commands(make_targets(content), "make")
    }
}

impl ManifestAdapter for JustManifestAdapter {
    fn manifest_filenames(&self) -> &[&'static str] {
        &["justfile", "Justfile", ".justfile"]
    }

    fn ecosystem(&self) -> &'static str {
        "just"
    }

    fn is_package_manifest(&self) -> bool {
        false
    }

    fn parse_dependencies(&self, _content: &str) -> Vec<DepVersion> {
        Vec::new()
    }

    fn is_workspace_root(&self, _content: &str) -> bool {
        false
    }

    fn parse_manifest(&self, _content: &str) -> ParsedManifest {
        ParsedManifest::default()
    }

    fn parse_commands(&self, content: &str) -> Vec<DiscoveredCommand> {
        to_commands(just_targets(content), "just")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Makefile or justfile names commands, never a package, so neither may
    /// stand as a library's ecosystem (it is not a `sensei.library_ecosystem`).
    #[test]
    fn command_only_manifests_are_not_package_manifests() {
        assert!(!MakeManifestAdapter.is_package_manifest());
        assert!(!JustManifestAdapter.is_package_manifest());
    }

    fn names(cmds: &[DiscoveredCommand]) -> Vec<&str> {
        cmds.iter().map(|c| c.raw_name.as_str()).collect()
    }

    #[test]
    fn ecosystem_and_filenames() {
        let m = MakeManifestAdapter;
        assert_eq!(m.ecosystem(), "make");
        assert_eq!(m.manifest_filenames(), &["Makefile", "makefile", "GNUmakefile"]);
        let j = JustManifestAdapter;
        assert_eq!(j.ecosystem(), "just");
        assert_eq!(j.manifest_filenames(), &["justfile", "Justfile", ".justfile"]);
    }

    #[test]
    fn make_parse_commands_extracts_targets_and_skips_the_rest() {
        let src = "# a makefile\n\
            .PHONY: test build\n\
            CC := clang\n\
            export PATH := /usr/bin\n\
            test: unit\n\
            \tcargo test\n\
            build:\n\
            \tcargo build\n\
            %.o: %.c\n\
            \t$(CC) -c $<\n\
            lint: fmt\n\
            \tcargo clippy\n\
            fmt:\n\
            \tcargo fmt\n\
            run-app: build\n\
            \t./app\n";
        let a = MakeManifestAdapter;
        let cmds = a.parse_commands(src);
        assert_eq!(names(&cmds), ["test", "build", "lint", "fmt", "run-app"]);
        let by = |n: &str| cmds.iter().find(|c| c.raw_name == n).unwrap();
        assert_eq!(by("test").command_line, "make test");
        assert_eq!(by("test").category, Some("test"));
        assert_eq!(by("build").category, Some("build"));
        assert_eq!(by("lint").category, Some("lint"));
    }

    #[test]
    fn make_parse_commands_empty_on_garbage() {
        let a = MakeManifestAdapter;
        assert!(a.parse_commands("").is_empty());
        assert!(a.parse_commands("FOO=bar\nno colons here\n").is_empty());
    }

    #[test]
    fn just_parse_commands_extracts_recipes_and_skips_the_rest() {
        let src = "set shell := [\"bash\", \"-cu\"]\n\
            db := \"sensei\"\n\
            test:\n\
            \tcargo test\n\
            build target=\"debug\":\n\
            \tcargo build\n\
            _helper:\n\
            \techo hidden\n\
            lint: test\n\
            \tcargo clippy\n";
        let a = JustManifestAdapter;
        let cmds = a.parse_commands(src);
        assert_eq!(names(&cmds), ["test", "build", "lint"]);
        let by = |n: &str| cmds.iter().find(|c| c.raw_name == n).unwrap();
        assert_eq!(by("build").command_line, "just build");
        assert_eq!(by("lint").category, Some("lint"));
    }

    #[test]
    fn just_parse_commands_empty_on_garbage() {
        let a = JustManifestAdapter;
        assert!(a.parse_commands("").is_empty());
        assert!(a.parse_commands("x := 1\n").is_empty());
    }
}
