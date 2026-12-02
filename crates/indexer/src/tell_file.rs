//! What a per-file scan is TOLD about the repository it sits in: the first-party
//! packages, and the members, declarations and return types a completed pass
//! established. Pure data; the worker that runs the indexer builds the
//! repo-wide one from the store once per scan and shares it
//! (`tasks::code_index::pipeline::shared_world`).

/// The sets a PER-FILE scan is told, owned so a [`World`](crate::resolve::World) can borrow them.
///
/// **AN EMPTY WORLD IS SAFE BY CONSTRUCTION, AND THAT IS THE DESIGN RATHER THAN
/// A COMPROMISE.** Four of [`World`](crate::resolve::World)'s five fields are repo-wide artifacts of a
/// completed pass, and each documents the same contract: *"Empty means 'not
/// supplied', and then nothing is reclassified — the previous behaviour, and
/// never a guess."* The rung that would call a member external guards on
/// `!first_party_members.is_empty()`, so an unsupplied set reclassifies
/// nothing. A file indexed alone therefore resolves what its OWN TEXT
/// establishes (S7) and leaves the rest unresolved — never mis-filed as
/// external.
///
/// That is heal-later in one sentence: the unresolved edge carries the name,
/// and when the file that DECLARES the target is indexed, `persist`'s
/// `OnMiss::CreateStub` has already minted that fqn's node and the declaring
/// write fills it in. Nothing needs relinking because the id was never wrong.
///
/// `first_party` IS supplied: the package set is a fact the scan holds and the
/// file is told, exactly like its package and module.
pub struct TellFile {
    first_party: std::collections::BTreeSet<String>,
    members: std::collections::BTreeSet<String>,
    declared: std::collections::BTreeSet<sensei_model::model::code_graph::facts::Fqn>,
    returns: std::collections::BTreeMap<sensei_model::model::code_graph::facts::Fqn, String>,
    scanned: std::collections::BTreeSet<sensei_model::model::code_graph::facts::Fqn>,
}

impl TellFile {
    /// What the scan knows, for a file in `package` — and NOTHING ELSE first-party.
    ///
    /// Prefer [`TellFile::of_repo`]. A single-package world cannot place
    /// an edge across a package boundary, because every sibling crate is foreign
    /// to it; measured on sensei 2026-09-30, that meant ZERO placed edges whose
    /// source and target packages differ, across 16 packages. This constructor
    /// serves tests that want a one-package world, and the worker when the
    /// repo-wide world cannot be read (it logs that the file's cross-package
    /// edges will not place).
    pub fn about(package: &str) -> Self {
        Self {
            first_party: [package.to_string()].into_iter().collect(),
            members: std::collections::BTreeSet::new(),
            declared: std::collections::BTreeSet::new(),
            returns: std::collections::BTreeMap::new(),
            scanned: std::collections::BTreeSet::new(),
        }
    }

    /// The repo-wide world a completed pass established: its first-party
    /// packages and the members, declarations and return types the store holds
    /// for them. The worker reads these and hands them in
    /// (`tasks::code_index::pipeline::shared_world`).
    pub fn of_repo(
        first_party: std::collections::BTreeSet<String>,
        members: std::collections::BTreeSet<String>,
        declared: std::collections::BTreeSet<sensei_model::model::code_graph::facts::Fqn>,
        returns: std::collections::BTreeMap<sensei_model::model::code_graph::facts::Fqn, String>,
    ) -> Self {
        Self {
            first_party,
            members,
            declared,
            returns,
            // NEVER POPULATED. `scanned` is the field R6 forbids reading, and a
            // world that carried it would make placement depend on how much of
            // the scan had happened yet.
            scanned: std::collections::BTreeSet::new(),
        }
    }

    pub fn world(&self) -> crate::resolve::World<'_> {
        crate::resolve::World {
            first_party: &self.first_party,
            first_party_members: &self.members,
            declared_members: &self.declared,
            returns: &self.returns,
            scanned: &self.scanned,
        }
    }
}
