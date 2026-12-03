//! Shared classifier that maps a script name → canonical category verb.
//! Keeps the same vocabulary across ecosystems so the project window's
//! action buttons and the get_commands MCP tool speak one language.

/// Return the canonical verb for a script name, or `None` when nothing
/// obvious matches. Uses lowercase substring matching, category-agnostic
/// on the ecosystem (an npm `test:e2e` and a cargo `xtask-e2e` alias
/// both categorise as `e2e`).
///
/// Longer / more-specific matches win first — `e2e` beats `test`,
/// `typecheck` beats `check`, so the frontend variant selector always
/// picks the tighter category.
pub fn categorise(name: &str) -> Option<&'static str> {
    let n = name.to_ascii_lowercase();
    // Order matters: more-specific patterns first.
    if n.contains("e2e") || n.contains("end-to-end") {
        return Some("e2e");
    }
    if n.contains("typecheck")
        || n.contains("type-check")
        || n == "tsc"
        || n == "check"
        || n.starts_with("check:")
    {
        return Some("typecheck");
    }
    if n.contains("bench") {
        return Some("bench");
    }
    if n.contains("format") || n.contains("prettier") || n.contains("rustfmt") {
        return Some("format");
    }
    if n.contains("lint") || n.contains("clippy") || n.contains("eslint") || n.contains("ruff") {
        return Some("lint");
    }
    if n.contains("docs") || n == "doc" || n.contains("docgen") {
        return Some("docs");
    }
    if n.contains("test") {
        return Some("test");
    }
    if n.contains("build") || n == "compile" {
        return Some("build");
    }
    if n == "dev" || n.contains("watch") || n.starts_with("dev:") {
        return Some("dev");
    }
    if n == "start" || n.starts_with("start:") {
        return Some("start");
    }
    if n == "run" || n.starts_with("run:") {
        return Some("run");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e2e_wins_over_test() {
        // A script named `test:e2e` categorises as e2e, not test —
        // longer/more-specific match first.
        assert_eq!(categorise("test:e2e"), Some("e2e"));
        assert_eq!(categorise("end-to-end"), Some("e2e"));
    }

    #[test]
    fn check_is_typecheck_only_when_exact() {
        // SvelteKit's `check` script is svelte-check + tsc (app/package.json),
        // so `check` and `check:*` are typechecks. A name that merely contains
        // it (`healthcheck`, `check-links`) is not.
        assert_eq!(categorise("check"), Some("typecheck"));
        assert_eq!(categorise("check:all"), Some("typecheck"));
        assert_eq!(categorise("healthcheck"), None);
        assert_eq!(categorise("check-links"), None);
    }

    #[test]
    fn typecheck_wins_over_lint() {
        assert_eq!(categorise("typecheck"), Some("typecheck"));
        assert_eq!(categorise("type-check"), Some("typecheck"));
        assert_eq!(categorise("tsc"), Some("typecheck"));
    }

    #[test]
    fn lint_variants() {
        assert_eq!(categorise("lint"), Some("lint"));
        assert_eq!(categorise("clippy"), Some("lint"));
        assert_eq!(categorise("eslint:fix"), Some("lint"));
        assert_eq!(categorise("ruff"), Some("lint"));
    }

    #[test]
    fn build_variants() {
        assert_eq!(categorise("build"), Some("build"));
        assert_eq!(categorise("build:release"), Some("build"));
        assert_eq!(categorise("compile"), Some("build"));
    }

    #[test]
    fn dev_start_run() {
        assert_eq!(categorise("dev"), Some("dev"));
        assert_eq!(categorise("dev:app"), Some("dev"));
        assert_eq!(categorise("start"), Some("start"));
        assert_eq!(categorise("watch"), Some("dev"));
        assert_eq!(categorise("run"), Some("run"));
    }

    #[test]
    fn unknown_returns_none() {
        assert_eq!(categorise("myScript"), None);
        assert_eq!(categorise("release"), None);
    }
}
