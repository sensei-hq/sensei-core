//! Which SDLC phase a skill or a typed command marks (spec
//! `docs/spec/daemon/ticket-phase-inference.md` P2): the one table the
//! `phase_marker` signal reads.

/// A phase a marker can open. Analyze has no marker (it is the time before the
/// first plan or execute boundary) and review opens at submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    Plan,
    Execute,
}

impl Phase {
    /// The `<phase>` half of a `phase_marker` signal's `ref`.
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Plan => "plan",
            Phase::Execute => "execute",
        }
    }
}

/// The skills and typed commands that mark one phase.
pub struct StageMarker {
    pub phase: Phase,
    /// A `Skill` that equals one of these, or ends with `:` + one (a plugin prefix).
    pub skills: &'static [&'static str],
    /// A typed command that equals one of these, ignoring ASCII case.
    pub prompts: &'static [&'static str],
}

/// The one table every phase-marker rule reads (spec P2). A command file run through
/// the Skill tool arrives as `<namespace>:<command>`, hence `opsx:ff` beside `/opsx:ff`.
pub const STAGE_MARKERS: &[StageMarker] = &[
    StageMarker {
        phase: Phase::Plan,
        skills: &[
            "openspec-propose",
            "openspec-new-change",
            "openspec-ff-change",
            "openspec-continue-change",
            "openspec-update-change",
            "opsx:propose",
            "opsx:new",
            "opsx:ff",
            "opsx:continue",
            "opsx:update",
            "openspec:proposal",
            "speckit-specify",
            "speckit.specify",
            "speckit-plan",
            "speckit.plan",
            "speckit-tasks",
            "speckit.tasks",
            "sensei:blueprint",
            "sensei:plan",
            "sensei:design",
            "sensei:planner",
        ],
        prompts: &[
            "/opsx:propose",
            "/opsx:new",
            "/opsx:ff",
            "/opsx:continue",
            "/opsx:update",
            "/openspec:proposal",
            "/openspec-propose",
            "/openspec-new-change",
            "/openspec-ff-change",
            "/openspec-continue-change",
            "/openspec-update-change",
            "/speckit.specify",
            "/speckit-specify",
            "/speckit.plan",
            "/speckit-plan",
            "/speckit.tasks",
            "/speckit-tasks",
            "/sensei:blueprint",
            "/sensei:plan",
            "/sensei:design",
            "/sensei-blueprint",
            "/sensei-plan",
            "/sensei-design",
        ],
    },
    StageMarker {
        phase: Phase::Execute,
        skills: &[
            "openspec-apply-change",
            "opsx:apply",
            "openspec:apply",
            "speckit-implement",
            "speckit.implement",
            "sensei:build",
            "sensei:builder",
        ],
        prompts: &[
            "/opsx:apply",
            "/openspec:apply",
            "/openspec-apply-change",
            "/speckit.implement",
            "/speckit-implement",
            "/sensei:build",
            "/sensei-build",
        ],
    },
];

/// The phase a `Skill` call marks, with the entry it matched: the skill equals the
/// entry, or ends with `:` + the entry. Never a prefix match, so `sensei:plan` and
/// `sensei:planner` stay apart.
pub fn skill_stage(skill: &str) -> Option<(Phase, &'static str)> {
    let matches = |entry: &str| {
        skill.strip_suffix(entry).is_some_and(|prefix| prefix.is_empty() || prefix.ends_with(':'))
    };
    find(|m| m.skills, matches)
}

/// The phase a typed command (the first word of a typed prompt) marks, with the
/// entry it matched, ignoring ASCII case.
pub fn command_stage(command: &str) -> Option<(Phase, &'static str)> {
    find(|m| m.prompts, |entry| command.eq_ignore_ascii_case(entry))
}

fn find(
    column: fn(&StageMarker) -> &'static [&'static str],
    matches: impl Fn(&str) -> bool,
) -> Option<(Phase, &'static str)> {
    STAGE_MARKERS.iter().find_map(|m| column(m).iter().find(|e| matches(e)).map(|&e| (m.phase, e)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Phase::*;

    fn entries(phase: Phase, pick: fn(&StageMarker) -> &'static [&'static str]) -> usize {
        STAGE_MARKERS.iter().filter(|m| m.phase == phase).map(|m| pick(m).len()).sum()
    }

    #[test]
    fn the_table_holds_the_specs_entries() {
        assert_eq!(entries(Plan, |m| m.skills), 21);
        assert_eq!(entries(Plan, |m| m.prompts), 23);
        assert_eq!(entries(Execute, |m| m.skills), 7);
        assert_eq!(entries(Execute, |m| m.prompts), 7);
    }

    #[test]
    fn every_entry_matches_itself_and_only_in_its_own_phase() {
        let mut seen = std::collections::HashSet::new();
        for m in STAGE_MARKERS {
            for &s in m.skills {
                assert!(!s.starts_with('/'), "{s}");
                assert!(seen.insert(s), "{s} listed twice");
                assert_eq!(skill_stage(s), Some((m.phase, s)), "{s}");
            }
            for &p in m.prompts {
                assert!(p.starts_with('/') && p == p.to_ascii_lowercase(), "{p}");
                assert!(seen.insert(p), "{p} listed twice");
                assert_eq!(command_stage(p), Some((m.phase, p)), "{p}");
            }
        }
    }

    #[test]
    fn a_skill_matches_by_full_name_or_after_a_plugin_prefix() {
        assert_eq!(skill_stage("openspec-ff-change"), Some((Plan, "openspec-ff-change")));
        assert_eq!(skill_stage("openspec:proposal"), Some((Plan, "openspec:proposal")));
        assert_eq!(
            skill_stage("some-plugin:openspec-apply-change"),
            Some((Execute, "openspec-apply-change"))
        );
        // A command run through the Skill tool arrives as `<namespace>:<command>`.
        assert_eq!(skill_stage("opsx:apply"), Some((Execute, "opsx:apply")));
        assert_eq!(skill_stage("opsx:ff"), Some((Plan, "opsx:ff")));
        assert_eq!(skill_stage("openspec-update-change"), Some((Plan, "openspec-update-change")));
        assert_eq!(skill_stage("speckit.implement"), Some((Execute, "speckit.implement")));
        assert_eq!(skill_stage("sensei:builder"), Some((Execute, "sensei:builder")));
        // Full-name matching: neither of these is a prefix of the other (C27).
        assert_eq!(skill_stage("sensei:plan"), Some((Plan, "sensei:plan")));
        assert_eq!(skill_stage("sensei:planner"), Some((Plan, "sensei:planner")));
        assert_eq!(skill_stage("sensei:plann"), None);
        assert_eq!(skill_stage("xsensei:plan"), None);
    }

    #[test]
    fn other_skills_mark_nothing() {
        for s in [
            "openspec-explore",
            "openspec-archive-change",
            "openspec-verify-change",
            "speckit-clarify",
            "opsx:explore",
            "opsx:archive",
            "bmad-agent-pm",
            "sensei:review",
            "sensei:checkpoint",
            "plan",
            "",
        ] {
            assert_eq!(skill_stage(s), None, "{s}");
        }
    }

    #[test]
    fn a_typed_command_matches_whole_and_ignoring_case() {
        assert_eq!(command_stage("/opsx:apply"), Some((Execute, "/opsx:apply")));
        assert_eq!(command_stage("/OPSX:Apply"), Some((Execute, "/opsx:apply")));
        assert_eq!(command_stage("/sensei-build"), Some((Execute, "/sensei-build")));
        assert_eq!(command_stage("/opsx:ff"), Some((Plan, "/opsx:ff")));
        assert_eq!(command_stage("/openspec-ff-change"), Some((Plan, "/openspec-ff-change")));
        assert_eq!(command_stage("/speckit.tasks"), Some((Plan, "/speckit.tasks")));
        for c in [
            "/opsx:applyx",
            "/opsx:explore",
            "/openspec-explore",
            "opsx:apply",
            "/sensei:review",
            "/",
        ] {
            assert_eq!(command_stage(c), None, "{c}");
        }
    }
}
