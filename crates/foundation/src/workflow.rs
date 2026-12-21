//! Workflow configuration (#41, rescoped): the resolved `workflow.*`
//! settings an ACP/user workflow is composed from.
//!
//! Sensei does not execute workflows itself — the ACP agent drives,
//! bound by instructions (the default-process guideline rules 13–18),
//! this configuration, and MCP atomic-action tools. This module owns
//! the *resolution* only: shipped defaults, per-key fallbacks, and the
//! key names every layer (DB config, ACP override maps, CLI env) reads
//! through, so the floor/defaults cannot drift between surfaces.
//!
//! Precedence (highest wins): user config > ACP workflow definition >
//! shipped defaults. Callers layer their sources into a single map per
//! key before calling [`WorkflowConfig::from_map`]; this module never
//! reads the DB or the environment itself.

use std::collections::HashMap;

/// Every configurable workflow key suffix, in config order. Stored as
/// `workflow.<suffix>` globally and `workflow.<acp>.<suffix>` per-ACP.
pub const WORKFLOW_KEYS: &[&str] = &[
    "issue_tool",
    "spec_tool",
    "flow",
    "parallel",
    "pr_approval",
    "command_approval",
    "review_depth",
    "review_adversarial",
];

/// The resolved workflow a surface (instructions renderer, MCP action
/// tools, executor follow-ups) composes from. Stringly-typed on
/// purpose: values are vocabulary owned by the action layer, and an
/// unknown value must round-trip visibly rather than be silently
/// rewritten here — the actions reject what they cannot honour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowConfig {
    /// Issue tracker tool for `issue.ensure` (`gh` default).
    pub issue_tool: String,
    /// Design-record tool (`openspec` default; `adr`, `design-doc`,
    /// `issue-only`, `none`).
    pub spec_tool: String,
    /// Branching flow (`git-flow` default: branch from develop, PR back).
    pub flow: String,
    /// Parallel-work isolation (`worktrees` default).
    pub parallel: String,
    /// PR approval mode (`solo` default; `separate` for teams).
    pub pr_approval: String,
    /// Command approval mode (`inbox-approve` default, with the
    /// unattended allowlist; `allowlist`, `prompt`). Named for the
    /// approval inbox surface, not the presenting app — host code
    /// does not name that app (separation ratchet).
    pub command_approval: String,
    /// Pre-work depth review (`required` default for non-trivial work).
    pub review_depth: String,
    /// Pre-merge adversarial review (`risk-scaled` default).
    pub review_adversarial: String,
}

impl Default for WorkflowConfig {
    fn default() -> Self {
        Self {
            issue_tool: "gh".into(),
            spec_tool: "openspec".into(),
            flow: "git-flow".into(),
            parallel: "worktrees".into(),
            pr_approval: "solo".into(),
            command_approval: "inbox-approve".into(),
            review_depth: "required".into(),
            review_adversarial: "risk-scaled".into(),
        }
    }
}

impl WorkflowConfig {
    /// Resolve from a suffix→value map (already layered by the caller:
    /// later sources overwrote earlier ones). Missing or blank values
    /// take the shipped default for that key; everything else is
    /// honoured verbatim (trimmed).
    pub fn from_map(map: &HashMap<String, String>) -> Self {
        let d = Self::default();
        let pick = |key: &str, default: &str| -> String {
            match map.get(key) {
                Some(v) if !v.trim().is_empty() => v.trim().to_string(),
                _ => default.to_string(),
            }
        };
        Self {
            issue_tool: pick("issue_tool", &d.issue_tool),
            spec_tool: pick("spec_tool", &d.spec_tool),
            flow: pick("flow", &d.flow),
            parallel: pick("parallel", &d.parallel),
            pr_approval: pick("pr_approval", &d.pr_approval),
            command_approval: pick("command_approval", &d.command_approval),
            review_depth: pick("review_depth", &d.review_depth),
            review_adversarial: pick("review_adversarial", &d.review_adversarial),
        }
    }

    /// The `workflow.<suffix>` config key for a field.
    pub fn key(suffix: &str) -> String {
        format!("workflow.{suffix}")
    }

    /// The per-ACP override key `workflow.<acp>.<suffix>`, which the
    /// resolver checks before the global key.
    pub fn acp_key(acp: &str, suffix: &str) -> String {
        format!("workflow.{acp}.{suffix}")
    }
}

/// Default unattended command prefixes (#42): the verification
/// surface agents run constantly. A DB `workflow.command_allowlist`
/// value (comma-separated) replaces this list wholesale when set;
/// the OS/sandbox approval layer still applies beneath it — the
/// allowlist removes the *prompt*, not the sandbox.
pub const DEFAULT_COMMAND_ALLOWLIST: &[&str] = &[
    "cargo build",
    "cargo check",
    "cargo test",
    "cargo clippy",
    "cargo fmt",
    "make test",
    "make check",
];

/// Parse a `workflow.command_allowlist` DB value: comma-separated
/// prefixes, trimmed, blanks dropped. Absent/blank → the defaults.
pub fn parse_command_allowlist(value: Option<String>) -> Vec<String> {
    match value {
        Some(v) => {
            let parsed: Vec<String> =
                v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
            if parsed.is_empty() {
                DEFAULT_COMMAND_ALLOWLIST.iter().map(|s| s.to_string()).collect()
            } else {
                parsed
            }
        }
        None => DEFAULT_COMMAND_ALLOWLIST.iter().map(|s| s.to_string()).collect(),
    }
}

/// Whether `argv` (program + args) matches an allowlist prefix on a
/// word boundary: `cargo build` allows `cargo build --release` but
/// not `cargo buildx`.
pub fn command_allowlisted(argv: &[String], prefixes: &[String]) -> bool {
    if argv.is_empty() {
        return false;
    }
    let cmdline = argv.join(" ");
    prefixes.iter().any(|p| cmdline == *p || cmdline.starts_with(&format!("{p} ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn defaults_are_the_shipped_workflow() {
        let c = WorkflowConfig::from_map(&HashMap::new());
        assert_eq!(c, WorkflowConfig::default());
        assert_eq!(c.issue_tool, "gh");
        assert_eq!(c.spec_tool, "openspec");
        assert_eq!(c.flow, "git-flow");
        assert_eq!(c.parallel, "worktrees");
        assert_eq!(c.pr_approval, "solo");
        assert_eq!(c.command_approval, "inbox-approve");
        assert_eq!(c.review_depth, "required");
        assert_eq!(c.review_adversarial, "risk-scaled");
    }

    #[test]
    fn overrides_win_and_blank_falls_back() {
        let c = WorkflowConfig::from_map(&map(&[
            ("spec_tool", "adr"),
            ("pr_approval", "separate"),
            ("flow", "  "),
        ]));
        assert_eq!(c.spec_tool, "adr");
        assert_eq!(c.pr_approval, "separate");
        assert_eq!(c.flow, "git-flow", "blank takes the default, never blank");
        assert_eq!(c.issue_tool, "gh", "unspecified takes the default");
    }

    #[test]
    fn command_allowlist_parses_defaults_and_overrides() {
        assert_eq!(parse_command_allowlist(None), DEFAULT_COMMAND_ALLOWLIST.to_vec());
        assert_eq!(parse_command_allowlist(Some("  ".into())), DEFAULT_COMMAND_ALLOWLIST.to_vec());
        assert_eq!(
            parse_command_allowlist(Some("cargo test, make lint ,".into())),
            vec!["cargo test".to_string(), "make lint".to_string()]
        );
    }

    #[test]
    fn command_allowlisted_matches_on_word_boundaries_only() {
        let prefixes = parse_command_allowlist(None);
        let argv = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
        assert!(command_allowlisted(&argv("cargo test --lib foo"), &prefixes));
        assert!(command_allowlisted(&argv("cargo build"), &prefixes));
        assert!(!command_allowlisted(&argv("cargo buildx"), &prefixes));
        assert!(!command_allowlisted(&argv("rm -rf /"), &prefixes));
        assert!(!command_allowlisted(&[], &prefixes));
    }

    #[test]
    fn keys_are_namespaced_global_and_per_acp() {
        assert_eq!(WorkflowConfig::key("spec_tool"), "workflow.spec_tool");
        assert_eq!(
            WorkflowConfig::acp_key("claude-code", "spec_tool"),
            "workflow.claude-code.spec_tool"
        );
        for suffix in WORKFLOW_KEYS {
            assert!(WorkflowConfig::key(suffix).starts_with("workflow."));
        }
    }
}
