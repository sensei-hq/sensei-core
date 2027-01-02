//! One module per language, each owning exactly one thing: how to read that
//! language's grammar (R7).
//!
//! Everything a language module is NOT allowed to own lives above it: the fqn
//! grammar in `fqn.rs`, the fact vocabulary in `facts.rs`, the resolution ladder
//! and the reason codes in `resolve.rs`. A rule that would have to be written
//! twice for two languages does not belong here.
//!
//! # Why a trait, and not a `match` on [`Language`]
//!
//! Because the `match` was already there and was already wrong. `persist.rs`
//! carried `Language::Rust => lang::rust::file_fqn(..)`, which is one arm per
//! language per QUESTION — and there are five questions a caller asks a
//! language, so a second language meant five more arms in five more files, each
//! of them a place to forget one. The registry below is the single list, and
//! [`adapter_for`] is total over [`Language`], so a language cannot be added
//! without answering every question it has to answer.
//!
//! This is the pattern `sensei_model::languages` established for the legacy indexer
//! and it is kept deliberately: one trait, one registry, capabilities declared
//! rather than inferred, and a probe test that fails the build when a
//! declaration and the implementation disagree.
//!
//! # Two dispatch keys, and they are different questions
//!
//! - **By EXTENSION** — "who reads this file?" Three adapters read the
//!   TypeScript language and they claim different extensions, because a `.js`
//!   file has no annotations to read and a `.svelte` file has markup wrapped
//!   around its script.
//! - **By [`Language`]** — "how is a symbol of this language NAMED?" Identity is
//!   a property of the language, not of the file's extension: `.js` and `.ts`
//!   must mint the same identity for the same symbol or an import across them
//!   never merges. So [`adapter_for`] answers with a CANONICAL adapter, and
//!   `every_adapter_of_one_language_agrees_on_identity` is what keeps the other
//!   adapters of that language from drifting from it.
//
// These modules have no caller on purpose — see the note in `indexer/mod.rs`.
#![allow(dead_code)]

pub mod c;
pub mod common;
pub mod compiler;
pub mod csharp;
pub mod go;
pub mod java;
pub mod javascript;
pub mod kotlin;
pub mod markdown;
pub mod php;
pub mod python;
pub mod rust;
pub mod sql;
pub mod svelte;
pub mod ts_compiler;
pub mod vue;

use std::collections::{BTreeMap, BTreeSet};

use crate::resolve::Grammar;
use sensei_model::model::code_graph::facts::{FileFacts, Fqn, Language, Symbol, SymbolKind};
use sensei_model::model::code_graph::fqn::FqnError;

/// One file, plus the two things the file cannot know about itself: which
/// package owns it and where it sits in that package's module tree. Both are
/// supplied by the processor from the manifest and the path, because a source
/// file states neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Source<'a> {
    pub package: &'a str,
    /// Package-relative module path, joined with the language's module
    /// separator, empty at the package root.
    pub module: &'a str,
    /// Where the file is, as the graph records it.
    ///
    /// Needed because the module path does not identify a file at the PACKAGE
    /// ROOT, where it is empty and one package may have several. Carried on the
    /// facts rather than supplied again at write time so the identity a
    /// file-scope use site is filed under and the identity the writer hangs
    /// imports off cannot be derived from two different strings.
    pub path: &'a str,
    pub text: &'a str,
}

/// Why a file produced no facts at all.
///
/// Only whole-file failures live here. A single declaration or use site the
/// walk cannot read is never an error — it is a fact carrying what was seen
/// (R2, R4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// The parser could not be prepared — a build problem, not a property of
    /// the source.
    GrammarUnavailable(String),
    /// The parser returned no tree. Distinct from a tree full of ERROR nodes,
    /// which is a normal thing to walk.
    NotParsed,
    /// The parser returned no tree AND SAID WHY.
    ///
    /// Separate from [`ReadError::NotParsed`] because the two carry different
    /// amounts of truth: tree-sitter gives a bare `None`, while dbd's
    /// `parse_sql` returns the complaint Postgres itself made about the SQL.
    /// `process_file` writes the reason to `index_errors`, where an operator
    /// reads it — so folding this into the payload-free variant would throw
    /// away the only thing that makes a failed file actionable.
    NotParsedBecause(String),
    /// The file's own identity could not be minted, so nothing inside it could
    /// be named either.
    NoFileIdentity(FqnError),
}

/// Where a type lives, as far as this scan can tell.
///
/// What tells "we declare it, here" from "two of ours share the name" from
/// "nothing of ours declares it" — three answers an `Option<&str>` collapsed
/// into one `None` that three callers then papered over with the use site's own
/// module.
///
/// [`Home::NotOurs`] deliberately says nothing about WHICH outside — library or
/// language built-in. That needs the grammar's prelude and the file's imports,
/// neither of which this table has, and both of which the ladder does (R7).
///
/// **A HOME CARRIES HOW IT WAS LEARNED, AND THAT IS S7'S WHOLE MECHANISM.**
/// [`Home::Stated`] and [`Home::Tabled`] hold the same string and make
/// different claims: one is a fact this file's own text establishes, the other
/// is an answer a repo-wide table supplied. A walk that could not tell them
/// apart would have to grade every identity it mints the same way, and the
/// choice is exactly whether an identity may become an edge on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Home<'a> {
    /// THIS FILE says so — it declares the type, or it imports it by a
    /// package-rooted path. The identity minted from it is
    /// [`Observation::Named`](sensei_model::model::code_graph::facts::Observation::Named) and may become
    /// an edge with nothing else agreeing, because the file proves it.
    Stated { module: &'a str },
    /// A repo-wide table says so, and this file says nothing. The identity
    /// minted from it is
    /// [`Observation::Candidate`](sensei_model::model::code_graph::facts::Observation::Candidate) and
    /// still needs a declaration to agree.
    ///
    /// SHORT-LIVED. It is the barrier's answer, and it has no producer left in
    /// a language whose walk has lost its table.
    Tabled { module: &'a str },
    /// Two or more first-party declarations answer to this name, so there is no
    /// one home. NOT a miss — a different answer, and one the caller must not
    /// resolve by picking.
    Ambiguous,
    /// THE FILE PLACED THE TYPE OUTSIDE. A verdict, and an IMPORT is the only
    /// thing that may reach it (R5, spec §2): the file wrote
    /// `use serde::Serialize`, so that is where our world ends and
    /// [`Reason::ExternalBoundary`](sensei_model::model::code_graph::facts::Reason) is the honest
    /// answer.
    ///
    /// A repo-wide table with no row for a name does NOT reach it. Absence is
    /// not a finding — see [`Home::Unstated`].
    NotOurs,
    /// THIS FILE SAYS NOTHING about where the type lives.
    ///
    /// Not a verdict, an OPEN QUESTION — and that distinction is exactly the
    /// one [`Reason::casts_doubt`](sensei_model::model::code_graph::facts::Reason::casts_doubt)
    /// turns on. Folded into [`Home::NotOurs`], every type the scan had not
    /// placed was filed as `ExternalBoundary`, which `casts_doubt` EXCLUDES: the
    /// doubt column then FALLS as the walk learns less, which is backwards. It
    /// matters now because the table is on its way out, and the table is the
    /// only producer `NotOurs` ever had.
    Unstated,
}

impl<'a> Home<'a> {
    /// The module, whichever way it was learned. For the callers that need the
    /// string and genuinely do not care about the grade — placing the MEMBERS
    /// of an `impl` block, which this file declares whatever it knows about the
    /// type's home.
    pub fn module(&self) -> Option<&'a str> {
        match self {
            Self::Stated { module } | Self::Tabled { module } => Some(module),
            Self::Ambiguous | Self::NotOurs | Self::Unstated => None,
        }
    }
}

/// Where each type NAME is declared, for the packages being scanned.
///
/// **The one fact a walk cannot read out of the file it was handed, and needs.**
/// A member's identity carries the module, then the type, then the member,
/// and that MODULE is the
/// module the TYPE lives in — `PgStore::upsert_symbol` is reached through
/// `db::pg_store::PgStore` however many files carry an `impl PgStore`. Rust puts
/// those impl blocks anywhere; this repo has 24 of them for `PgStore` alone.
///
/// Without it the walk fills `<module>` with the module the impl block sits in,
/// and so does the reference side, so a call resolves only when the caller
/// happens to share a module with the impl. MEASURED: 634 of 5,186 members sat
/// under a module their type does not live in, and 2,538 unresolved member
/// references named a type whose home was elsewhere.
///
/// The walk RESOLVES nothing here — it is TOLD. Building the table is a
/// barrier's job (every file walked before any is anchored), which is what
/// keeps the answer independent of scan order (R6).
///
/// An AMBIGUOUS name — two modules of one package declaring it — is absent, not
/// guessed at. 354 members are in that case, and picking one of two homes would
/// mint a wrong identity, which R4 ranks below no identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeHomes {
    homes: BTreeMap<(String, String), String>,
    /// Names TWO first-party declarations answer to. Kept rather than dropped:
    /// "I know two places" is a different answer from "I know none", and a
    /// caller that cannot tell them apart resolves the first by picking.
    ambiguous: BTreeSet<(String, String)>,
}

impl TypeHomes {
    /// No table at all: every type is treated as living where its impl block
    /// does. What a caller that has not run the barrier gets, and what the
    /// walk did before this existed.
    pub fn unknown() -> Self {
        Self { homes: BTreeMap::new(), ambiguous: BTreeSet::new() }
    }

    /// Build from every declaration the scan has seen, as
    /// `(package, symbol)` pairs.
    ///
    /// A name declared in two modules of one package is DROPPED rather than
    /// resolved to the first: two homes is not one home, and the walk must be
    /// able to tell "I know where this lives" from "I know two places".
    pub fn of<'a>(declarations: impl IntoIterator<Item = (&'a str, &'a Symbol)>) -> Self {
        let mut seen: BTreeMap<(String, String), Option<String>> = BTreeMap::new();
        for (package, symbol) in declarations {
            if !names_a_type(symbol.kind) {
                continue;
            }
            let Some(module) = module_of_item(symbol.fqn.as_str(), &symbol.name) else {
                continue;
            };
            let key = (package.to_string(), symbol.name.clone());
            match seen.get(&key) {
                // A second, DIFFERENT home makes the name ambiguous for good.
                Some(Some(first)) if *first != module => {
                    seen.insert(key, None);
                }
                Some(_) => {}
                None => {
                    seen.insert(key, Some(module));
                }
            }
        }
        let ambiguous = seen.iter().filter(|(_, v)| v.is_none()).map(|(k, _)| k.clone()).collect();
        Self { homes: seen.into_iter().filter_map(|(k, v)| Some((k, v?))).collect(), ambiguous }
    }

    /// Where a type is declared — a TOTAL answer.
    ///
    /// This returned `Option<&str>` and three callers wrote
    /// `.unwrap_or(the_use_site_module)` on the `None`. That fallback filed
    /// `Vec`, `String`, `Path`, `HashMap` and `Option` under a first-party
    /// module, minting a first-party member identity for `PathBuf::join` under
    /// the using file's own module — for a type this scan does not declare.
    /// MEASURED: 6,109 misses carried one,
    /// 5,671 of them reported as `NoImportInScope` — 47% of that whole bucket,
    /// every one of them the indexer knowing exactly what the type was and
    /// filing it as ours anyway.
    ///
    /// The `Option` also meant TWO things at once. `home_of`'s own doc said
    /// "does not know **or knows two**", so one `unwrap_or` swallowed genuine
    /// ambiguity as well, silently picking a module where the honest answer is
    /// [`Reason::AmbiguousCandidates`](sensei_model::model::code_graph::facts::Reason).
    ///
    /// Total by construction, the same rule
    /// [`Resolution`](sensei_model::model::code_graph::facts::Resolution) follows: there is no
    /// variant meaning "nothing", so a caller has to say what it does about
    /// each case rather than substituting a third.
    pub fn lookup(&self, package: &str, ty: &str) -> Home<'_> {
        match self.homes.get(&(package.to_string(), ty.to_string())) {
            Some(module) => Home::Tabled { module: module.as_str() },
            None if self.ambiguous.contains(&(package.to_string(), ty.to_string())) => {
                Home::Ambiguous
            }
            None => Home::NotOurs,
        }
    }

    /// How many names have ONE known home. For a report; a table that silently
    /// came out empty would make every anchoring decision a no-op.
    pub fn len(&self) -> usize {
        self.homes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.homes.is_empty()
    }
}

/// Whether a [`SymbolKind`] names something a member can hang off.
fn names_a_type(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Struct
            | SymbolKind::Enum
            | SymbolKind::Trait
            | SymbolKind::Class
            | SymbolKind::Interface
    )
}

/// The module segment of an ITEM identity, whose parts in order are the
/// language, the package, an optional module, the name, and the reach.
///
/// Only the item form is decomposed, and only with the name in hand. The MEMBER
/// forms differ by one segment while an empty module is dropped, so a
/// six-segment string is a member-with-module or a trait-member-without-one and
/// the string cannot say which — see [`sensei_model::model::code_graph::fqn::parse`]. Guessing
/// there read a trait as a type and would have collapsed every implementation
/// of a trait onto one identity.
fn module_of_item(fqn: &str, name: &str) -> Option<String> {
    let mut segments: Vec<&str> =
        fqn.split(sensei_model::model::code_graph::fqn::SEPARATOR).collect();
    // reach
    segments.pop()?;
    if segments.pop()? != name {
        return None;
    }
    // lang, package
    if segments.len() < 2 {
        return None;
    }
    Some(segments[2..].join(&sensei_model::model::code_graph::fqn::SEPARATOR.to_string()))
}

/// How one language is read (R7). Everything else about it — how a miss is
/// classified, how an identity is encoded, how a path is climbed — is shared.
pub trait LanguageAdapter: Send + Sync {
    /// Which language this adapter's symbols are FILED under. Several adapters
    /// may answer the same — see the module docs.
    fn language(&self) -> Language;

    /// A stable name for this adapter, for a report a person reads. Distinct
    /// from [`LanguageAdapter::language`] precisely because three adapters
    /// share one language and a matrix that could not tell them apart would be
    /// useless.
    fn name(&self) -> &'static str {
        self.descriptor().name
    }

    /// The file extensions this adapter claims, WITH the leading dot.
    ///
    /// Read from [`LanguageAdapter::descriptor`], the single source of truth
    /// that [`adapter_for_ext`] dispatches on.
    fn extensions(&self) -> &'static [&'static str] {
        self.descriptor().extensions
    }

    /// This adapter's entry in `model::code_graph::adapters::DESCRIPTORS`: its
    /// name and the extensions it claims. No default, deliberately: a new
    /// adapter cannot be added without declaring what it handles.
    fn descriptor(&self) -> &'static sensei_model::model::code_graph::adapters::Descriptor;

    /// What the shared resolution ladder needs to know about this language, and
    /// nothing more.
    fn grammar(&self) -> &'static Grammar;

    /// Parse one file once (R1) and return everything that parse saw (spec §3).
    ///
    /// PURE, and it must stay pure: it takes source TEXT rather than a path to
    /// open, so its whole suite runs on string literals and no database is in
    /// scope.
    fn read(&self, source: &Source<'_>, types: &TypeHomes) -> Result<FileFacts, ReadError>;

    /// The identity of the file itself, which is the identity of the module it
    /// declares.
    fn file_fqn(&self, package: &str, module: &str, path: &str) -> Result<Fqn, FqnError>;

    /// A file's package-relative MODULE PATH, from its path alone.
    ///
    /// `package_root` is the directory the package's manifest sits in. The rule
    /// is the language's — Rust drops a trailing `mod`/`lib`/`main`, JavaScript
    /// drops a trailing `index` — and it is a SEGMENT OF EVERY FQN the file
    /// declares, so two implementations of it would mint two identities for one
    /// declaration.
    fn module_path(&self, file: &str, package_root: &str) -> String;

    /// Reduce the source text of a type to the one segment that names it.
    ///
    /// Per-language because the decorations are: Rust strips `&`, `dyn` and a
    /// turbofish; TypeScript strips `| null`, `[]` and a generic argument list.
    /// The DEFINITION side and the REFERENCE side of one language must both
    /// call this one, or they mint different strings for one type and never
    /// merge (spec §2).
    fn type_segment(&self, raw: &str) -> Result<String, FqnError>;

    /// Does renaming `from` to `to` re-mint the identities the file declares?
    /// (09 S5.)
    ///
    /// Given a body here because the ANSWER is shared even though the rule is
    /// not: the
    /// module path is a segment of every identity a file declares in every
    /// language here, so a rename that moves it re-mints them and one that does
    /// not is a `files` row update and nothing more.
    fn rename_remints_identity(&self, from: &str, to: &str, package_root: &str) -> bool {
        self.module_path(from, package_root) != self.module_path(to, package_root)
    }

    /// The language this one DELEGATES parsing to, if any.
    ///
    /// Frameworks compose over a host rather than inheriting from it: Svelte
    /// extracts its `<script>` block and hands it to the TypeScript reader.
    /// Declaring it makes the relationship queryable, and explains why a
    /// `.svelte` file's symbols are filed under the TypeScript language rather
    /// than a Svelte one.
    /// **THE SCOPE PASS.** Place the imports the per-file ladder refused,
    /// now that every declaration in the scope is known.
    ///
    /// Called once per file AFTER the whole repository is read, with `declared`
    /// holding every identity this scan minted. That completeness is what makes
    /// it sound where a rung is not: `World::scanned` is deliberately never
    /// read because it GROWS as the pass runs and a rung consulting it would
    /// answer differently depending on file order (R6). This set does not grow
    /// — it is the finished product of the pass before.
    ///
    /// Default: none. A language whose specifiers are unambiguous has nothing to
    /// settle, and saying so by not overriding is better than an empty override
    /// in every adapter. Rust overrides it because `use a::b::C` is genuinely
    /// two readings and only the scope can say which.
    ///
    /// It may only PLACE what the walk already saw. Minting a use site here
    /// would make this a second producer, which is the thing the tree spent
    /// 8,411 lines removing.
    fn settle_imports(
        &self,
        _facts: &FileFacts,
        _declared: &std::collections::BTreeSet<Fqn>,
    ) -> Vec<sensei_model::model::code_graph::facts::Reference> {
        Vec::new()
    }

    fn host(&self) -> Option<&'static str> {
        None
    }

    /// The compiler this language's calls are placed through, if it has one
    /// (docs/history/plan/2026-10-13-indexer-full-call-placement.md). Declared here and
    /// run by the task layer — the adapter describes it and never runs it.
    fn compiler(&self) -> Option<&'static dyn compiler::CompilerEngine> {
        None
    }
}

/// EVERY adapter — the one registry.
///
/// [`adapter_for_ext`] dispatches off this list plus each adapter's
/// [`LanguageAdapter::extensions`], so adding a language means adding one entry
/// here and nothing else.
pub fn all_adapters() -> &'static [&'static dyn LanguageAdapter] {
    &[
        &rust::RustAdapter,
        &java::JavaAdapter,
        &c::CAdapter,
        &csharp::CSharpAdapter,
        &kotlin::KotlinAdapter,
        &php::PhpAdapter,
        &sql::SqlAdapter,
        &python::PythonAdapter,
        &javascript::TypeScriptAdapter,
        &javascript::JavaScriptAdapter,
        &svelte::SvelteAdapter,
        &vue::VueAdapter,
        &markdown::MarkdownAdapter,
        &go::GoAdapter,
    ]
}

/// Who reads a file with this extension (WITH the leading dot).
///
/// `None` means no adapter claims it, which is a fact the caller acts on — it
/// is never a licence to pick the nearest one.
pub fn adapter_for_ext(ext: &str) -> Option<&'static dyn LanguageAdapter> {
    all_adapters().iter().copied().find(|a| a.extensions().contains(&ext))
}

/// The languages THIS indexer owns in production — the cutover frontier.
///
/// THE ONE PLACE. Having an adapter and being the producer for a language are
/// different facts: every adapter in [`all_adapters`] can read its language,
/// but until v1's parser for that language is deleted, v1 is still writing the
/// graph and both would be producing. So the frontier is a separate list, and
/// it lives HERE rather than as a `== Language::Rust` in whichever handler
/// happens to dispatch — a second copy of it is a language that flips in one
/// code path and not another, which puts two producers with different fqn
/// schemes on one set of tables.
///
/// ADDING A LANGUAGE HERE IS THE CUTOVER FOR IT, and it is a single commit with
/// deleting `languages/<that language>.rs`. There is deliberately no fallback:
/// `languages/fqn.rs` and `indexer/fqn.rs` mint different identities, so a
/// graph holding both could never join them. A file this indexer cannot PLACE
/// is not indexed — a visible gap, never a hand-off.
pub const PRODUCTION_LANGUAGES: &[Language] = &[
    Language::Rust,
    Language::TypeScript,
    Language::Java,
    Language::Python,
    Language::CSharp,
    // PHP is ADDITIVE, and it is the first language here that is. There is no
    // `languages/php.rs` to delete because v1 never read PHP at all — 2,251
    // files in the watched roots that nothing has ever placed. So this entry is
    // not a cutover from one producer to another; it is the only producer
    // there has ever been.
    Language::Php,
    // C is a CUTOVER, and `languages/c_lang.rs` went with it. Its parser was
    // line-based, so this is a rewrite rather than a port — and the extension
    // set NARROWED: v1 claimed `.cpp`, `.hpp` and `.cc`, which are C++ and
    // which nothing here parses. See `no_adapter_claims_a_cpp_extension`.
    Language::C,
    // SQL is a CUTOVER and it meets the identity bar outright: its ratchet is
    // `colliding.is_empty()`, not a budget. The legacy reader was regex- and
    // line-based, so this is a rewrite; the dialect is established before
    // anything is read, which is why SQL is the one language whose adapter
    // needs a manifest label before a file makes sense.
    Language::Sql,
    // KOTLIN ENTERS WITH A KNOWN, MEASURED RESIDUE: 39 colliding identities of
    // 3,038 declarations over a 245-file corpus (1.3%), held by the ratchet in
    // `kotlin::tests`. It is the only entry here that did not reach zero first,
    // and the reason it enters anyway is that the alternative is worse, not
    // that the residue is acceptable:
    //
    //   * the legacy reader it replaces mints identities with the FOUR-segment
    //     encoder, which no lookup in this build can match — a defect that
    //     applies to every Kotlin symbol, not 1.3% of them;
    //   * neither colliding shape is a walk defect that this entry makes worse.
    //     Android product flavours (`app/src/<flavour>/Color.kt`, one compiled
    //     per build) are a PLACEMENT question — a Gradle source set is a fact
    //     about the build, and the walk is handed one file. The anonymous
    //     object expression (`val M = object : Migration(5, 6) { … }`) wants
    //     naming by the property it is assigned to, the shape TypeScript
    //     already has.
    //
    // Both are tracked, and the ratchet fails on a rise outside them.
    Language::Kotlin,
    // MARKDOWN IS A CUTOVER, and `processors/router.rs`'s doc arm narrowed
    // with it (md/mdx left the arm; rst/adoc/txt stay on the v1 doc
    // processor). The adapter reuses `doc_indexer`'s extractors, so the
    // sections and rationale markers it declares are the ones the v1 writes
    // filed — the parity tests in `handlers/process.rs` are the gate.
    Language::Markdown,
    // GO IS ADDITIVE, like PHP: v1 never read Go (`.go` fell through to
    // "unknown file type" in the router), so there is no producer to
    // cut over from — this entry is the only producer there has ever
    // been. Identity is the import path relative to the module root (the
    // directory), NEVER the declared package name, which two directories
    // may share. Measured bar row and ratchets live in `quality::bar`.
    Language::Go,
];

/// What one language can do here — sourced from the adapters that read
/// files for `extensions`/`host`, and from the last measured common
/// bar (spec 28) for the four capability fields.
///
/// Moved from the retired registry, which by the end reported `parses: false`
/// for every language it listed: it had become a name-and-extension table for
/// parsers that had already left. It then reported `true` for everything —
/// a claim, never a measurement, under which a language emitting no
/// inheritance at all still claimed inheritance. Now each field reads
/// `src/quality/bar-report.json`, rewritten by the nightly bar harness
/// and freshness-checked in CI; a language the bar has not measured —
/// or a report that does not parse — reports `false` throughout rather
/// than claiming what nobody measured.
///
/// The JSON keys are unchanged because this is served over MCP and a renamed
/// field is a broken client.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CapabilityReport {
    pub language: String,
    /// The bar measured files in this language on its last run.
    pub parses: bool,
    pub extensions: Vec<String>,
    /// The language this one delegates to (`svelte` -> `typescript`).
    pub host: Option<String>,
    /// B8: the bar measured no two declarations minting one identity.
    pub fqn: bool,
    /// B1/B2 pass at their recorded floors, with a measured placement
    /// population above zero — placement is measured and guarded, at
    /// the value the bar recorded.
    pub scope: bool,
    /// B4 passes with a measured resolved share above zero.
    pub inheritance: bool,
}

/// One language's measured common bar (spec 28) — every row, whether
/// or not it occurred. The schema lives here, not in the test-only
/// harness that produces it (`quality::bar`), because
/// `capability_matrix` reads it in production builds, where the
/// `quality` module is configured out.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LanguageBar {
    pub files: usize,
    pub b1_calls_share: Option<f64>,
    pub b1_pass: bool,
    pub b2_references_share: Option<f64>,
    pub b2_pass: bool,
    pub b3_imports_share: Option<f64>,
    pub b3_pass: bool,
    pub b4_inheritance_share: Option<f64>,
    pub b4_pass: bool,
    pub b5_ownership_share: Option<f64>,
    pub b5_pass: bool,
    pub b6_declared_shares: [Option<f64>; 3],
    pub b6_pass: bool,
    pub b7_constructs_per_1k: Option<f64>,
    pub b7_pass: bool,
    pub b8_collisions: usize,
    pub b9_missing: Vec<String>,
    pub b9_pass: bool,
    pub facades: usize,
    pub adapters: usize,
    pub pass: bool,
}

/// The whole bar: one row per language measured, serialized into
/// `src/quality/bar-report.json` by the nightly harness.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BarReport {
    pub languages: std::collections::BTreeMap<String, LanguageBar>,
}

impl BarReport {
    /// Languages below the bar at their effective floors, named.
    pub fn failures(&self) -> Vec<String> {
        self.languages.iter().filter(|(_, bar)| !bar.pass).map(|(lang, _)| lang.clone()).collect()
    }
}

/// The last measured common bar, embedded at compile time. The nightly
/// harness (`quality::bar::the_common_bar_holds`) rewrites the file;
/// the placement-floor workflow fails when the checked-in copy is stale.
const BAR_REPORT_JSON: &str = include_str!("../quality/bar-report.json");

fn measured_bar() -> Option<&'static std::collections::BTreeMap<String, LanguageBar>> {
    static REPORT: std::sync::OnceLock<Option<BarReport>> = std::sync::OnceLock::new();
    REPORT
        .get_or_init(|| serde_json::from_str(BAR_REPORT_JSON).ok())
        .as_ref()
        .map(|report| &report.languages)
}

/// The capability matrix for every registered language.
pub fn capability_matrix() -> Vec<CapabilityReport> {
    let measured = measured_bar();
    let mut seen: Vec<CapabilityReport> = Vec::new();
    for adapter in all_adapters() {
        let language = adapter.language().as_str().to_string();
        if seen.iter().any(|r| r.language == language) {
            continue;
        }
        let row = measured.and_then(|bars| bars.get(&language));
        let (parses, fqn, scope, inheritance) = match row {
            Some(bar) if bar.files > 0 => (
                true,
                bar.b8_collisions == 0,
                bar.b1_pass
                    && bar.b2_pass
                    && bar.b1_calls_share.unwrap_or(0.0) + bar.b2_references_share.unwrap_or(0.0)
                        > 0.0,
                bar.b4_pass && bar.b4_inheritance_share.is_some_and(|s| s > 0.0),
            ),
            _ => (false, false, false, false),
        };
        seen.push(CapabilityReport {
            language,
            parses,
            extensions: adapter.extensions().iter().map(|e| (*e).to_string()).collect(),
            host: adapter.host().map(str::to_string),
            fqn,
            scope,
            inheritance,
        });
    }
    seen
}

/// Whether this indexer is the production producer for `language`.
pub fn indexes_in_production(language: Language) -> bool {
    PRODUCTION_LANGUAGES.contains(&language)
}

/// The adapter for this extension, but only when this indexer OWNS the
/// language. `None` covers both "nothing claims it" and "v1 still owns it",
/// which is what a dispatching caller needs to know and all it needs to know.
pub fn production_adapter_for_ext(ext: &str) -> Option<&'static dyn LanguageAdapter> {
    adapter_for_ext(ext).filter(|a| indexes_in_production(a.language()))
}

/// The canonical adapter for a language — the one whose IDENTITY rules
/// (`file_fqn`, `module_path`, `type_segment`, `grammar`) are that language's.
///
/// TOTAL over [`Language`], and that totality is the point: a language variant
/// that no adapter answers for would be a symbol nothing can name, and the
/// `match` this replaced let exactly that compile as a `todo!()`.
pub fn adapter_for(language: Language) -> &'static dyn LanguageAdapter {
    // The FIRST adapter registered for the language. Registration order is
    // therefore meaningful and is asserted in the tests: for TypeScript it puts
    // the annotation-reading adapter ahead of the two that have none, which is
    // the one whose rules the others are checked against.
    all_adapters()
        .iter()
        .copied()
        .find(|a| a.language() == language)
        .expect("every language has an adapter, which the registry tests prove")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **C++ IS NOT C, and no adapter claims it.**
    ///
    /// `sensei_model::languages`' registry used to answer `c` for `.cpp`, `.hpp` and `.cc`, and v1's
    /// C adapter read them with a line-based scanner. `indexer::lang::c`
    /// is a `tree-sitter-c` walk, and that grammar parses C: handed a class or
    /// a template it recovers into `ERROR` nodes, and facts read out of a
    /// recovered parse are invented ones.
    ///
    /// THE ABSENCE HAS TO BE TOTAL, not just a v2 absence. A `DetectionOnly`
    /// entry claiming `.cpp` would PANIC rather than skip:
    /// `production_adapter_for_ext` answers `None`, the file falls through to
    /// v1's path, and `DetectionOnly::parse` is `unreachable!()`. With no entry
    /// at all, `code::process` returns `None` at its `adapter_for_ext(..)?` and
    /// the router files the file under "unknown file type" — a file node and no
    /// symbols, which is where `.go` and `.rb` already sit.
    ///
    /// 9 files in the watched roots, against 165 `.c`/`.h`.
    ///
    /// MUTATION: add `.cpp` to either registry's C entry. Adding it to v2 makes
    /// tree-sitter-c invent structure from a recovered parse; adding it to v1's
    /// `DetectionOnly` panics the indexer on every C++ file.
    #[test]
    fn no_adapter_claims_a_cpp_extension() {
        for ext in [".cpp", ".hpp", ".cc", ".cxx", ".hh"] {
            assert!(
                adapter_for_ext(ext).is_none(),
                "{ext} is C++, and tree-sitter-c does not parse it"
            );
        }
    }

    /// **EVERY ADAPTER IS ITS DESCRIPTOR, IN REGISTRY ORDER.** The name and
    /// extensions a reader below the indexer asks about live in
    /// `model::code_graph::adapters::DESCRIPTORS`; the adapters read their own
    /// entry, so the two lists cannot say different things.
    ///
    /// MUTATION: add an adapter without a descriptor, or reorder either list.
    #[test]
    fn every_adapter_is_the_descriptor_at_its_place() {
        use sensei_model::model::code_graph::adapters::DESCRIPTORS;
        let adapters = all_adapters();
        assert_eq!(adapters.len(), DESCRIPTORS.len(), "one descriptor per adapter");
        for (a, d) in adapters.iter().zip(DESCRIPTORS) {
            assert!(std::ptr::eq(a.descriptor(), *d), "{} reads another descriptor", a.name());
        }
    }

    /// **THE RUST WALK TAKES NO CROSS-FILE TABLE** (stage 11, S5).
    ///
    /// The sibling of [`no_adapter_reads_the_filesystem`] below, and it exists
    /// for the same reason: the rule is a property of the SOURCE rather than of
    /// any value the walk computes. A type's module is read from THIS FILE —
    /// its own declarations, then its imports (`rust::walk::Walk::home_of`) —
    /// and the one thing that undoes that is somebody handing the walk a
    /// repo-wide table again. Spec §9: "Do not let `read` keep a cross-file
    /// parameter 'for now'. It is the one door the barrier can come back
    /// through."
    ///
    /// **SCOPED TO ONE FILE, AND THAT SCOPE IS THE STATE OF THE MIGRATION.**
    /// [`LanguageAdapter::read`] still TAKES the table and the other four
    /// adapters still read theirs — TypeScript has no other source for a type's
    /// home, and taking it away now would drop its share below the floor
    /// `quality::acceptance::report` records. Rust is the first adapter through (§11), so
    /// its walk is the first file this may be asserted of. Widen the path as
    /// each next adapter lands; the trait parameter goes when the LAST one does.
    ///
    /// The needle is ASSEMBLED so the guard cannot match its own source — the
    /// idiom `the_collapsed_spelling_machinery_has_no_caller` already uses for
    /// the same reason.
    #[test]
    fn the_rust_walk_takes_no_cross_file_table() {
        const WALK: &str = "lang/rust/walk.rs";
        let needle = format!("Type{}", "Homes");

        let mut read = 0;
        let mut found: Vec<String> = Vec::new();
        for (path, body) in crate::guard_sources() {
            if path != WALK {
                continue;
            }
            read += 1;
            for (n, line) in crate::outside_tests(&body).lines().enumerate() {
                // Comments stripped the way the filesystem guard strips them:
                // prose ABOUT the table the walk no longer takes is not a reach
                // for one, and a `///` line is a comment by this rule too.
                let code = line.split_once("//").map_or(line, |(before, _)| before);
                if code.contains(needle.as_str()) {
                    found.push(format!("{WALK}:{} {}", n + 1, line.trim()));
                }
            }
        }
        // ANTI-VACUITY, and not theoretical: this guard names ONE file, so a
        // rename or a move makes it read nothing and pass for ever after.
        assert_eq!(
            read, 1,
            "the guard read {read} copies of {WALK}, so an empty result means nothing"
        );
        assert!(
            found.is_empty(),
            "the rust walk still reaches for the repo-wide type table (S5). A type's module \
             comes from THIS FILE — its declarations, then its imports — and a walk that can \
             be handed one is a walk the barrier grows back through:\n  {}",
            found.join("\n  ")
        );
    }

    /// **This indexer is the producer for every language the build reads.**
    ///
    /// The frontier was a subset while languages were being cut over one at a
    /// time, and each entry earned its place by a corpus measurement. With
    /// Kotlin and SQL in, the subset is the whole set — which is what makes the
    /// legacy producer deletable, and what makes `production_adapter_for_ext`
    /// and `adapter_for_ext` answer identically.
    ///
    /// Asserted against `Language::all()` rather than a count, so a NEW language
    /// variant fails here the moment it is added rather than quietly falling
    /// through to a producer that no longer exists.
    ///
    /// Breaking mutation: remove any entry from `PRODUCTION_LANGUAGES`.
    #[test]
    fn this_indexer_produces_every_language_the_build_reads() {
        let missing: Vec<_> =
            Language::all().iter().filter(|l| !indexes_in_production(**l)).collect();

        assert!(
            missing.is_empty(),
            "these languages have an adapter but no production entry, so their files \
             route to a producer that is on its way out: {missing:?}"
        );
    }

    /// The totality [`adapter_for`] relies on, proven rather than asserted by
    /// its `expect`. A `Language` variant with no adapter is a symbol the graph
    /// could store and never name.
    #[test]
    fn every_language_has_a_canonical_adapter_and_it_claims_that_language() {
        for language in Language::all() {
            let adapter = adapter_for(*language);
            assert_eq!(
                adapter.language(),
                *language,
                "adapter_for({language:?}) answered with {}, which reads {:?}",
                adapter.name(),
                adapter.language()
            );
        }
    }

    /// One extension, one reader. Two adapters claiming `.ts` would make which
    /// one runs depend on registration order, and the two do not have to agree.
    #[test]
    fn no_two_adapters_claim_one_extension() {
        let mut claimed: Vec<(&str, &str)> = Vec::new();
        for adapter in all_adapters() {
            for ext in adapter.extensions() {
                if let Some((_, other)) = claimed.iter().find(|(e, _)| e == ext) {
                    panic!("{ext} is claimed by both {other} and {}", adapter.name());
                }
                claimed.push((ext, adapter.name()));
            }
        }
        assert!(!claimed.is_empty(), "the registry claims no extensions at all");
    }

    /// Every extension a leading dot, because [`adapter_for_ext`] compares
    /// against what the caller split off a filename and a mismatch there is a
    /// silent "no adapter" rather than an error.
    #[test]
    fn every_declared_extension_carries_its_dot_and_dispatches_back() {
        for adapter in all_adapters() {
            for ext in adapter.extensions() {
                assert!(ext.starts_with('.'), "{} declares {ext} without its dot", adapter.name());
                let found = adapter_for_ext(ext).expect("a declared extension dispatches");
                assert_eq!(found.name(), adapter.name(), "{ext} dispatched to the wrong adapter");
            }
        }
        assert!(adapter_for_ext(".cobol").is_none(), "an unclaimed extension has no adapter");
        assert!(adapter_for_ext("ts").is_none(), "dispatch is on the dotted form");
    }

    /// Identity is a property of the LANGUAGE, so the adapters sharing one must
    /// answer the identity questions identically. This is what makes it safe for
    /// [`adapter_for`] to answer with any one of them.
    ///
    /// The mutation that must break it: give `JavaScriptAdapter` its own
    /// `module_path` that keeps a trailing `index`. A `.js` file importing a
    /// `.ts` file would then never merge with it.
    #[test]
    fn every_adapter_of_one_language_agrees_on_identity() {
        let cases = [
            ("pkg", "a/b", "src/a/b.ts"),
            ("pkg", "", "src/index.ts"),
            ("pkg", "lib/store", "src/lib/store/index.ts"),
        ];
        let mut compared = 0;
        for adapter in all_adapters() {
            let canonical = adapter_for(adapter.language());
            if canonical.name() == adapter.name() {
                continue;
            }
            compared += 1;
            for (package, module, path) in cases {
                assert_eq!(
                    adapter.file_fqn(package, module, path).map(|f| f.to_string()),
                    canonical.file_fqn(package, module, path).map(|f| f.to_string()),
                    "{} and {} mint different file identities for {path}",
                    adapter.name(),
                    canonical.name()
                );
                assert_eq!(
                    adapter.module_path(path, "."),
                    canonical.module_path(path, "."),
                    "{} and {} disagree on the module path of {path}",
                    adapter.name(),
                    canonical.name()
                );
                assert_eq!(
                    adapter.type_segment("Widget"),
                    canonical.type_segment("Widget"),
                    "{} and {} reduce one type two ways",
                    adapter.name(),
                    canonical.name()
                );
            }
            assert_eq!(
                adapter.grammar().language,
                canonical.grammar().language,
                "{} and {} carry grammars for different languages",
                adapter.name(),
                canonical.name()
            );
        }
        assert!(compared > 0, "no language has a second adapter, so this passed vacuously");
    }

    /// A registered adapter that cannot read its own language is worse than an
    /// absent one: dispatch finds it, `read` returns nothing useful, and the
    /// file looks like it has no declarations. Probed by CALLING `read`, because
    /// a declaration can drift from the implementation and a probe cannot.
    #[test]
    fn every_registered_adapter_reads_a_file_of_its_own_language() {
        for adapter in all_adapters() {
            let text = fixture_for(adapter.name());
            let path = format!("src/fixture{}", adapter.extensions()[0]);
            let facts = adapter
                .read(
                    &Source { package: "pkg", module: "fixture", path: &path, text },
                    &TypeHomes::unknown(),
                )
                .unwrap_or_else(|e| {
                    panic!("{} could not read its own fixture: {e:?}", adapter.name())
                });
            assert_eq!(facts.language, adapter.language());
            assert!(
                !facts.symbols.is_empty(),
                "{} read its own fixture and found no declarations",
                adapter.name()
            );
            assert!(
                !facts.references.is_empty(),
                "{} read its own fixture and found no use sites",
                adapter.name()
            );
        }
    }

    /// A file of each language that declares something and uses something.
    /// Deliberately per-adapter rather than one string: the whole reason three
    /// adapters exist is that the three grammars are not the same text.
    fn fixture_for(name: &str) -> &'static str {
        match name {
            "rust" => {
                "pub struct Widget { pub width: u32 }\n\
                 impl Widget { pub fn wide(&self) -> u32 { self.width } }\n\
                 pub fn free(w: &Widget) -> u32 { w.wide() }\n"
            }
            "typescript" => {
                "export class Widget { width = 0; wide(): number { return this.width; } }\n\
                 export function free(): number { const w = new Widget(); return w.wide(); }\n"
            }
            "javascript" => {
                "export class Widget { wide() { return 1; } }\n\
                 export function free() { const w = new Widget(); return w.wide(); }\n"
            }
            "java" => {
                "package p;\n\
                 public class Widget {\n\
                   private int width;\n\
                   public int wide() { return this.width; }\n\
                 }\n"
            }
            // Written as one string with explicit newlines rather than with `\`
            // continuations, because Python's indentation IS its syntax and a
            // continuation eats the leading whitespace of the next line.
            "python" => {
                "class Widget:\n    def wide(self):\n        return 1\n\n\
                 def free():\n    w = Widget()\n    return w.wide()\n"
            }
            "svelte" => {
                "<script>\n\
                 class Widget { wide() { return 1; } }\n\
                 const w = new Widget();\n\
                 </script>\n\
                 <p>{w.wide()}</p>\n"
            }
            "kotlin" => {
                "package p\n\
                 class Widget { fun wide(): Int { return 1 } }\n\
                 class Free { fun go(): Int { val w = Widget(); return w.wide() } }\n"
            }
            // SQL states its DIALECT before anything else can be read, so the
            // fixture states one — the reader refuses a file that does not.
            "sql" => {
                "SET ANSI_NULLS ON\n\
                 GO\n\
                 CREATE TABLE [dbo].[Widget] ([Width] int)\n\
                 GO\n\
                 CREATE PROCEDURE [dbo].[Wide] AS SELECT [Width] FROM [dbo].[Widget]\n"
            }
            // C states no namespace at all, so the fixture states none — and
            // the two functions differ in LINKAGE, which is the only thing
            // that decides where a C declaration lives.
            "c" => {
                "struct widget { int width; };\n\
                 int wide(struct widget *w) { return w->width; }\n\
                 static int twice(struct widget *w) { return wide(w) * 2; }\n"
            }
            // PHP states its namespace, so the fixture does — a file with none
            // is legal but tests the global-namespace path rather than the
            // ordinary one.
            "php" => {
                "<?php\n\
                 namespace P;\n\
                 class Widget { public function wide(): int { return 1; } }\n\
                 class Free { public function go(): int { $w = new Widget(); return $w->wide(); } }\n"
            }
            "csharp" => {
                "namespace P;\n\
                 public class Widget { public int Wide() { return 1; } }\n\
                 public class Free { public int Go() { var w = new Widget(); return w.Wide(); } }\n"
            }
            // Markdown declares structure, not types — a heading and a
            // backticked name are the whole fixture.
            // Go states its package; a receiver method is the member shape
            // the whole suite reads for `wide`.
            "go" => {
                "package p\n\n\
                 type Widget struct{}\n\n\
                 func (w *Widget) Wide() int { return 1 }\n\n\
                 func Go() int { w := &Widget{}; return w.Wide() }\n"
            }
            "markdown" => "# Widget\n\nThe `wide` path. See [plans](docs/plans.md).\n",
            // The same component, in Vue's dialect: a MUSTACHE rather than a
            // single brace, which is the whole of what differs between the two.
            "vue" => {
                "<script>\n\
                 class Widget { wide() { return 1; } }\n\
                 const w = new Widget();\n\
                 </script>\n\
                 <template><p>{{ w.wide() }}</p></template>\n"
            }
            other => panic!("no fixture for the adapter named {other}"),
        }
    }

    /// A framework DELEGATES to a host, and says so.
    ///
    /// Svelte and Vue hand their `<script>` to the JavaScript/TypeScript walk,
    /// which is why a `.svelte` or `.vue` file's symbols are filed under
    /// `Language::TypeScript` rather than a language of their own. Declaring the
    /// host makes that queryable instead of being a thing one has to know.
    ///
    /// This guarantee used to live in `sensei_model::languages` (as
    /// `framework_adapters_declare_their_host_language`). It moved here with the
    /// adapters themselves when TypeScript cut over — the v1 entries are
    /// detection-only now and host nothing.
    ///
    /// MUTATION: drop `host()` from either adapter — the file's symbols still
    /// carry TypeScript fqns while the registry claims the language stands
    /// alone, which is the contradiction this pins.
    #[test]
    fn a_framework_declares_the_host_it_delegates_to() {
        for adapter in all_adapters() {
            let host = adapter.host();
            match adapter.name() {
                "svelte" | "vue" => {
                    assert_eq!(
                        host,
                        Some("typescript"),
                        "{} delegates its script to TypeScript and must declare it",
                        adapter.name()
                    );
                    assert_eq!(
                        adapter.language(),
                        Language::TypeScript,
                        "{} files its symbols under its host's language",
                        adapter.name()
                    );
                }
                other => {
                    assert_eq!(host, None, "{other} parses its own language and hosts nothing")
                }
            }
        }
    }

    /// **NO ADAPTER TOUCHES THE FILESYSTEM.**
    ///
    /// The task hierarchy is scan root → scan repo → find files →
    /// `indexer(repo, file)`, so a language adapter indexes ONE file and is
    /// TOLD where it sits: [`Source`] carries `package`, `module` and TEXT
    /// rather than a path to open. Everything positional was decided by the
    /// scan, which established the repository boundary before any file was
    /// read, and `indexer::placement` turns that into a package name from the
    /// manifest list the scan already gathered.
    ///
    /// THIS IS NOT A STYLE RULE. The shipped `languages::python` adapter
    /// ignored the `rel_path` it was handed and climbed `dir.parent()` until it
    /// ran out of filesystem, looking for a `pyproject.toml`. A stray marker in
    /// any ancestor became the import root — and from below that marker the
    /// first path segment is the CHECKOUT'S OWN FOLDER NAME, so every file came
    /// out as package `repo`. The package is the first segment a dotted import
    /// is compared against, so that is the file's whole resolution rather than a
    /// label. It was latent on the machine it was written on, which is exactly
    /// why a reviewer would not see it.
    ///
    /// Two further reasons beyond correctness: an adapter that reads the disk
    /// cannot be tested on string literals, and per-file IO under a parallel
    /// repo walk is work repeated once per file for an answer the scan has
    /// already computed once.
    ///
    /// If a language needs something that is not in the file's text, it is the
    /// SCAN's job to supply it — extend [`Source`] or `placement`, do not look
    /// it up from here.
    #[test]
    fn no_adapter_reads_the_filesystem() {
        // Each is a way to ask the disk a question. `parent` is absent on
        // purpose: adapters legitimately parse the module path OUT of a path
        // string, which is pure text work — what makes a climb a climb is
        // pairing it with one of these.
        const ASKS_THE_DISK: &[&str] =
            &["is_file(", "is_dir(", "exists(", "read_to_string(", "read_dir(", "metadata("];

        let mut read = 0;
        let mut found: Vec<String> = Vec::new();
        for (path, body) in crate::guard_sources() {
            if !path.starts_with("lang") {
                continue;
            }
            read += 1;
            for (n, line) in crate::outside_tests(&body).lines().enumerate() {
                let code = line.split_once("//").map_or(line, |(before, _)| before);
                if let Some(call) = ASKS_THE_DISK.iter().find(|c| code.contains(**c)) {
                    found.push(format!("{path}:{} `{call}`", n + 1));
                }
            }
        }
        assert!(read > 4, "the guard read {read} adapter sources, so it proves little");
        assert!(
            found.is_empty(),
            "an adapter indexes ONE file from the text it was handed and never asks the \
             filesystem anything — the scan already decided where the file sits:\n  {}",
            found.join("\n  ")
        );
    }

    /// The trait exists so a caller asks the registry rather than writing its
    /// own arm. This is the guard that says so, and it reads the sources because
    /// The matrix reports the last measured bar (spec 28), never a
    /// claim: Rust measures every row, PHP measures 0% placement
    /// through the ladder, and Markdown has no scope or inheritance
    /// to report — each is what the bar run recorded.
    #[test]
    fn the_capability_matrix_reports_the_measured_bar() {
        let matrix = capability_matrix();
        let row = |lang: &str| {
            matrix.iter().find(|r| r.language == lang).unwrap_or_else(|| panic!("{lang} row"))
        };
        let rust = row("rust");
        assert!(rust.parses && rust.fqn && rust.scope && rust.inheritance, "{rust:?}");
        let php = row("php");
        assert!(php.parses && php.fqn, "{php:?}");
        assert!(!php.scope, "PHP placement measures 0 — scope must not claim it: {php:?}");
        assert!(!php.inheritance, "PHP inheritance measures 0 resolved: {php:?}");
        let markdown = row("markdown");
        assert!(markdown.parses && markdown.fqn, "{markdown:?}");
        assert!(!markdown.scope && !markdown.inheritance, "{markdown:?}");
        for language in PRODUCTION_LANGUAGES {
            assert!(
                matrix.iter().any(|r| r.language == language.as_str()),
                "{} missing from the matrix",
                language.as_str()
            );
        }
    }

    /// the defect it prevents is a `match` somebody adds later.
    #[test]
    fn nothing_outside_this_module_dispatches_on_a_language_by_hand() {
        let needle = format!("{}::Rust =>", "Language");
        let mut read = 0;
        for (path, body) in crate::guard_sources() {
            if path.starts_with("lang") {
                continue;
            }
            read += 1;
            let body = crate::outside_tests(&body);
            assert!(
                !body.contains(needle.as_str()),
                "{path} dispatches on a language by hand; ask `lang::adapter_for` instead, \
                 which is total over `Language` and cannot silently miss one"
            );
        }
        assert!(read > 0, "the guard read no files, so it would have passed vacuously");
    }
}
