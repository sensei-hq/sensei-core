//! Generic skill facet vocabulary (doc 01/02): the closed F01–F17 list
//! and L1–L3 application levels the analyzer may call and the profile
//! aggregator may read. Owned here (the model crate) so both the engine
//! analyzer (Workers) and the profile aggregation (Model) read one list
//! downward — a call outside it is dropped wherever it is parsed.

/// Generic skill facets (B2, doc 01): id + name. A call outside this list is
/// dropped at parse like any invented vocabulary value.
pub const SKILL_FACETS: [(&str, &str); 17] = [
    ("F01", "Sequencing and orchestration"),
    ("F02", "Core depth"),
    ("F03", "Breadth and system comprehension"),
    ("F04", "Complexity handling"),
    ("F05", "Judgment and independence"),
    ("F06", "Execution craft"),
    ("F07", "AI direction"),
    ("F08", "AI output evaluation"),
    ("F09", "Automation leverage"),
    ("F10", "Innovation"),
    ("F11", "Communication clarity"),
    ("F12", "Problem framing and decomposition"),
    ("F13", "Intent and assumption handling"),
    ("F14", "Debugging and root-cause reasoning"),
    ("F15", "Cost and resource calibration"),
    ("F16", "Responsible practice"),
    ("F17", "Learning agility"),
];

/// Application levels (B2, doc 01): L1 sequence-and-deliver, L2 orchestrate
/// in parallel, L3 adapt-and-assure. Absence of a stored call means the
/// facet was not evidenced in this episode (doc 02 rule 3) — there is
/// deliberately no "none" level to store.
pub const SKILL_LEVELS: [&str; 3] = ["L1", "L2", "L3"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalogue_is_exactly_the_seventeen_doc_facets() {
        assert_eq!(SKILL_FACETS.len(), 17);
        for (i, (id, _)) in SKILL_FACETS.iter().enumerate() {
            assert_eq!(*id, format!("F{:02}", i + 1), "ids are sequential F01..F17");
        }
        assert_eq!(SKILL_LEVELS, ["L1", "L2", "L3"]);
    }
}
