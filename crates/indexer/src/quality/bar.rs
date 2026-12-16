//! **THE COMMON BAR (spec 28)** — one measured table, the same rows for
//! every language: B1–B9 in `docs/spec/indexer/28-a-common-bar-for-every-language.md`.
//!
//! `placement` measures B1/B2 (with compiler engines where they exist),
//! `acceptance` measures the import population (B3), R8's facts (B9) and
//! identity collisions (B8) over the whole corpus. This module is the
//! per-language join: every row, every production language, printed
//! whether or not it occurred — a language emitting no `Implements`
//! fails B4/B9 here even when another language emits thousands.
//!
//! Thresholds are the target. A language below one carries a recorded
//! ratchet at the measured value — never a silent lower threshold.

use std::collections::{BTreeMap, BTreeSet};

use sensei_model::model::code_graph::facts::{
    DeclaredType, Language, RefKind, RelationKind, Resolution, SymbolKind,
};

use super::corpus::Read;
use crate::lang::{Source, TypeHomes};

/// The eight R8 facts (B9), counted per language — the same counters
/// acceptance's R8 test asserts over the whole corpus.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FactCounts {
    pub field_types: usize,
    pub param_types: usize,
    pub return_types: usize,
    pub inheritance: usize,
    pub construction: usize,
    pub ownership: usize,
    pub statics: usize,
    pub member_calls: usize,
}

impl FactCounts {
    /// Every fact present at all — B9's first half.
    pub fn all_present(&self) -> bool {
        self.field_types > 0
            && self.param_types > 0
            && self.return_types > 0
            && self.inheritance > 0
            && self.construction > 0
            && self.ownership > 0
            && self.statics > 0
            && self.member_calls > 0
    }

    /// Every missing fact's name — B9 fails on any of them, and the bar
    /// table names them all rather than the first.
    pub fn all_missing(&self) -> Vec<&'static str> {
        [
            ("field types", self.field_types),
            ("parameter types", self.param_types),
            ("return types", self.return_types),
            ("implements / extends", self.inheritance),
            ("construction edges", self.construction),
            ("member ownership", self.ownership),
            ("statics (Singleton)", self.statics),
            ("call edges", self.member_calls),
        ]
        .into_iter()
        .filter(|(_, n)| *n == 0)
        .map(|(name, _)| name)
        .collect()
    }

    /// The first missing fact's name, for a failure that names its row.
    pub fn first_missing(&self) -> Option<&'static str> {
        [
            ("field types", self.field_types),
            ("parameter types", self.param_types),
            ("return types", self.return_types),
            ("implements / extends", self.inheritance),
            ("construction edges", self.construction),
            ("member ownership", self.ownership),
            ("statics (Singleton)", self.statics),
            ("call edges", self.member_calls),
        ]
        .into_iter()
        .find(|(_, n)| *n == 0)
        .map(|(name, _)| name)
    }
}

/// B9's fact union, per language.
pub fn fact_union(reads: &[Read]) -> BTreeMap<String, FactCounts> {
    let mut out: BTreeMap<String, FactCounts> = BTreeMap::new();
    for read in reads {
        let counts = out.entry(read.facts.language.as_str().to_string()).or_default();
        for symbol in &read.facts.symbols {
            let stated = matches!(symbol.declared_type, DeclaredType::Stated(_));
            match symbol.kind {
                SymbolKind::Field | SymbolKind::Property if stated => counts.field_types += 1,
                SymbolKind::Function | SymbolKind::Method if stated => counts.return_types += 1,
                SymbolKind::Static => counts.statics += 1,
                _ => {}
            }
            counts.param_types += symbol
                .params
                .iter()
                .filter(|p| matches!(p.declared_type, DeclaredType::Stated(_)))
                .count();
        }
        for relation in &read.facts.relations {
            match relation.kind {
                RelationKind::Extends | RelationKind::Implements | RelationKind::TraitImpl => {
                    counts.inheritance += 1
                }
                RelationKind::Owns => counts.ownership += 1,
                _ => {}
            }
        }
        for reference in &read.facts.references {
            match reference.kind {
                RefKind::Constructs => counts.construction += 1,
                RefKind::Calls => counts.member_calls += 1,
                _ => {}
            }
        }
    }
    out
}

/// Facade and Adapter derivations over one language's reads alone
/// (B9's second half): the same joins acceptance demonstrates over the
/// whole corpus, scoped so another language's facts cannot carry this one.
pub fn facade_adapter_counts(reads: &[Read]) -> (usize, usize) {
    let mut owner_of: BTreeMap<String, String> = BTreeMap::new();
    for read in reads {
        for relation in &read.facts.relations {
            if relation.kind == RelationKind::Owns
                && let Resolution::Resolved { fqn: owner, .. } = &relation.parent
            {
                owner_of.insert(relation.child.as_str().to_string(), owner.as_str().to_string());
            }
        }
    }
    let mut facade_reach: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for read in reads {
        for reference in &read.facts.references {
            if reference.kind != RefKind::Calls {
                continue;
            }
            let Resolution::Resolved { fqn: target, .. } = &reference.target else { continue };
            let (Some(caller), Some(callee)) =
                (owner_of.get(reference.from.as_str()), owner_of.get(target.as_str()))
            else {
                continue;
            };
            if caller != callee {
                facade_reach.entry(caller.clone()).or_default().insert(callee.clone());
            }
        }
    }
    let mut implements: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for read in reads {
        for relation in &read.facts.relations {
            if matches!(
                relation.kind,
                RelationKind::Implements | RelationKind::TraitImpl | RelationKind::Extends
            ) && let Resolution::Resolved { fqn: parent, .. } = &relation.parent
            {
                implements
                    .entry(relation.child.as_str().to_string())
                    .or_default()
                    .insert(parent.as_str().to_string());
            }
        }
    }
    let mut holds_a_field: BTreeSet<String> = BTreeSet::new();
    for read in reads {
        for symbol in &read.facts.symbols {
            if symbol.kind == SymbolKind::Field
                && let Some(owner) = owner_of.get(symbol.fqn.as_str())
            {
                holds_a_field.insert(owner.clone());
            }
        }
    }
    let adapters = implements.keys().filter(|ty| holds_a_field.contains(*ty)).count();
    (facade_reach.len(), adapters)
}

/// B3's population, per language: `(hit, missed)` exactly as acceptance's
/// A1 counts them — resolved references in files with imports, against
/// unresolved references whose head an import binds.
pub fn import_resolution(reads: &[Read]) -> BTreeMap<String, (usize, usize)> {
    let mut hit: BTreeMap<String, usize> = BTreeMap::new();
    let mut missed: BTreeMap<String, usize> = BTreeMap::new();
    for read in reads {
        let language = read.facts.language.as_str();
        let separator = crate::lang::adapter_for(read.facts.language).grammar().path_separator;
        let bound: BTreeSet<&str> =
            read.facts.imports.iter().filter_map(|i| i.binds.name()).collect();
        if bound.is_empty() {
            continue;
        }
        for reference in &read.facts.references {
            if let Resolution::Unresolved { evidence, .. } = &reference.target {
                let head = evidence.name.split(separator).next().unwrap_or(&evidence.name);
                if bound.contains(head) {
                    *missed.entry(language.to_string()).or_default() += 1;
                }
            }
        }
        *hit.entry(language.to_string()).or_default() += read
            .facts
            .references
            .iter()
            .filter(|r| matches!(r.target, Resolution::Resolved { .. }))
            .count();
    }
    let mut out: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (lang, n) in hit {
        out.insert(lang, (n, 0));
    }
    for (lang, n) in missed {
        out.entry(lang).or_default().1 += n;
    }
    out
}

/// B8: colliding identities per language (A7's count, split by the
/// language each identity's fqn names).
pub fn fqn_collisions(reads: &[Read]) -> BTreeMap<String, usize> {
    let mut minted: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for read in reads {
        for symbol in &read.facts.symbols {
            minted
                .entry(symbol.fqn.as_str().to_string())
                .or_default()
                .push(format!("{}:{}", read.path, symbol.span.start_line));
        }
    }
    let mut out: BTreeMap<String, usize> = BTreeMap::new();
    for (fqn, _sites) in minted.iter().filter(|(_, sites)| sites.len() > 1) {
        if let Ok(parsed) = sensei_model::model::code_graph::fqn::parse(fqn)
            && let sensei_model::model::code_graph::fqn::Origin::Local { lang, .. } = parsed.origin
        {
            *out.entry(lang.as_str().to_string()).or_default() += 1;
        }
    }
    out
}

/// B4: `(resolved, total)` inheritance relations per language. Resolved
/// means the parent is a declaration the scan holds, or an external the
/// walk named (`ExternalBoundary`) — never a bare miss.
pub fn inheritance_share(reads: &[Read]) -> BTreeMap<String, (u64, u64)> {
    use sensei_model::model::code_graph::facts::Reason;
    let mut out: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for read in reads {
        let entry = out.entry(read.facts.language.as_str().to_string()).or_default();
        for relation in &read.facts.relations {
            if !matches!(
                relation.kind,
                RelationKind::Extends | RelationKind::Implements | RelationKind::TraitImpl
            ) {
                continue;
            }
            entry.1 += 1;
            let resolved = match &relation.parent {
                Resolution::Resolved { .. } => true,
                Resolution::Unresolved { reason, .. } => *reason == Reason::ExternalBoundary,
            };
            if resolved {
                entry.0 += 1;
            }
        }
    }
    out
}

/// B5: `(owned, members)` per language — members (fields, properties,
/// methods) carrying an `Owns` relation from their type.
pub fn ownership_share(reads: &[Read]) -> BTreeMap<String, (u64, u64)> {
    let mut owned: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for read in reads {
        for relation in &read.facts.relations {
            if relation.kind == RelationKind::Owns {
                owned
                    .entry(read.facts.language.as_str().to_string())
                    .or_default()
                    .insert(relation.child.as_str().to_string());
            }
        }
    }
    let mut out: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for read in reads {
        let lang = read.facts.language.as_str();
        let entry = out.entry(lang.to_string()).or_default();
        for symbol in &read.facts.symbols {
            if matches!(symbol.kind, SymbolKind::Field | SymbolKind::Property | SymbolKind::Method)
            {
                entry.1 += 1;
                if owned.get(lang).is_some_and(|set| set.contains(symbol.fqn.as_str())) {
                    entry.0 += 1;
                }
            }
        }
    }
    out
}

/// B6: `(stated, total)` per category — field/property types, parameter
/// types, return types — per language. A category with total 0 is
/// absent (the language states nothing there to judge). Constructors
/// are excluded from returns: no language states a return type for
/// them, so counting them would measure the language's syntax, not
/// the walk (a constructor is a callable named after its type).
pub fn declared_shares(reads: &[Read]) -> BTreeMap<String, [(u64, u64); 3]> {
    let mut out: BTreeMap<String, [(u64, u64); 3]> = BTreeMap::new();
    for read in reads {
        let entry = out.entry(read.facts.language.as_str().to_string()).or_default();
        let type_names: BTreeSet<&str> = reads
            .iter()
            .filter(|r| r.facts.language == read.facts.language)
            .flat_map(|r| r.facts.symbols.iter())
            .filter(|s| {
                matches!(
                    s.kind,
                    SymbolKind::Class
                        | SymbolKind::Struct
                        | SymbolKind::Interface
                        | SymbolKind::Trait
                )
            })
            .map(|s| s.name.as_str())
            .collect();
        for symbol in &read.facts.symbols {
            let stated = matches!(symbol.declared_type, DeclaredType::Stated(_));
            match symbol.kind {
                SymbolKind::Field | SymbolKind::Property => {
                    entry[0].1 += 1;
                    if stated {
                        entry[0].0 += 1;
                    }
                }
                SymbolKind::Function | SymbolKind::Method
                    if !type_names.contains(symbol.name.as_str()) =>
                {
                    entry[2].1 += 1;
                    if stated {
                        entry[2].0 += 1;
                    }
                }
                _ => {}
            }
            for param in &symbol.params {
                entry[1].1 += 1;
                if matches!(param.declared_type, DeclaredType::Stated(_)) {
                    entry[1].0 += 1;
                }
            }
        }
    }
    out
}

/// B1/B2's populations per language: `(placed, missed)` for calls and
/// for references, under the placement floor's mapping — calls and macro
/// invocations are calls; reads, writes, constructions and type uses are
/// references; imports and mentions are neither (an import is B3's row,
/// a mention is prose). Placed is `Resolved`, missed is any unresolved
/// reason: the floor's definition, over the ladder's verdicts.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PlacementCounts {
    pub calls: (u64, u64),
    pub references: (u64, u64),
}

pub fn placement_shares(reads: &[Read]) -> BTreeMap<String, PlacementCounts> {
    let mut out: BTreeMap<String, PlacementCounts> = BTreeMap::new();
    for read in reads {
        let entry = out.entry(read.facts.language.as_str().to_string()).or_default();
        for reference in &read.facts.references {
            let cell = match reference.kind {
                RefKind::Calls | RefKind::MacroInvokes => &mut entry.calls,
                RefKind::Reads | RefKind::Writes | RefKind::Constructs | RefKind::TypeUse => {
                    &mut entry.references
                }
                RefKind::Imports | RefKind::Mentions => continue,
            };
            match &reference.target {
                Resolution::Resolved { .. } => cell.0 += 1,
                Resolution::Unresolved { .. } => cell.1 += 1,
            }
        }
    }
    out
}

/// B7's rate: construction edges per 1k lines, per language.
pub fn constructs_per_1k(reads: &[Read]) -> BTreeMap<String, f64> {
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut lines: BTreeMap<String, u64> = BTreeMap::new();
    for read in reads {
        let lang = read.facts.language.as_str();
        *lines.entry(lang.to_string()).or_default() += read.text.lines().count() as u64;
        *counts.entry(lang.to_string()).or_default() +=
            read.facts.references.iter().filter(|r| r.kind == RefKind::Constructs).count() as u64;
    }
    lines
        .into_iter()
        .map(|(lang, n)| {
            let rate = if n == 0 { 0.0 } else { counts[&lang] as f64 * 1000.0 / n as f64 };
            (lang, rate)
        })
        .collect()
}

/// Every production language's bar row labels, in spec order.
pub fn bar_languages() -> Vec<Language> {
    crate::lang::PRODUCTION_LANGUAGES.to_vec()
}

/// Read a set of files through the corpus reader's shape — two passes
/// (type homes, then anchored) and the resolution ladder — dispatching
/// each file by extension. The nightly bar reads its vendored fixture
/// packages through here; the unit tests read inline snippets through
/// the same ladder.
pub fn read_files(package: &str, files: &[(String, String)]) -> Vec<Read> {
    use crate::resolve::{
        World, member_names_of, members_declared_by, resolve, returns_declared_by,
    };
    let read_all = |types: &TypeHomes| -> Vec<Read> {
        let mut out = Vec::new();
        for (path, text) in files {
            let Some(ext) = path.rsplit_once('.').map(|(_, e)| format!(".{e}")) else {
                continue;
            };
            let Some(adapter) = crate::lang::adapter_for_ext(&ext) else { continue };
            let module = adapter.module_path(path, package);
            let source = Source { package, module: &module, path, text };
            if let Ok(facts) = adapter.read(&source, types) {
                out.push(Read {
                    package: package.to_string(),
                    path: path.clone(),
                    text: text.clone(),
                    facts,
                });
            }
        }
        out
    };
    let first = read_all(&TypeHomes::unknown());
    let homes = TypeHomes::of(
        first.iter().flat_map(|r| r.facts.symbols.iter().map(|s| (r.package.as_str(), s))),
    );
    let anchored = read_all(&homes);
    let first_party: BTreeSet<String> = files.iter().map(|(p, _)| p.clone()).collect();
    let first_party_members = member_names_of(anchored.iter().map(|r| &r.facts));
    let declared_members = members_declared_by(anchored.iter().map(|r| &r.facts));
    let returns = returns_declared_by(anchored.iter().map(|r| &r.facts));
    let scanned = BTreeSet::new();
    let world = World {
        first_party: &first_party,
        first_party_members: &first_party_members,
        declared_members: &declared_members,
        returns: &returns,
        scanned: &scanned,
    };
    anchored
        .into_iter()
        .map(|read| {
            let grammar = crate::lang::adapter_for(read.facts.language).grammar();
            Read { facts: resolve(read.facts, grammar, &world), ..read }
        })
        .collect()
}

/// Languages whose syntax states inheritance. C composes by embedding a
/// struct, SQL relates by foreign key, Markdown names things — none of
/// them states `extends`/`implements`, so B4 and B9's inheritance fact
/// are absent rows for them, recorded as such rather than failed.
const INHERITANCE_LANGS: &[&str] =
    &["rust", "typescript", "javascript", "java", "python", "csharp", "php", "kotlin"];

/// Languages whose syntax states statics and construction. SQL and
/// Markdown state neither; every code language states both.
const CONSTRUCT_LANGS: &[&str] =
    &["rust", "typescript", "javascript", "java", "python", "csharp", "php", "kotlin", "c"];

/// Ratcheted floors: `(language, row, floor)` where row is one of
/// `b1 b2 b3 b4 b5 b6_fields b6_params b6_returns`. A language below
/// its target carries the measured value (minus a drift margin) here —
/// never a silent lower threshold (spec 28). Filled from the first
/// measured run (2026-12-15); a rise above a ratchet is progress the
/// next run banks by raising the entry. B1/B2 measure the resolution
/// ladder (the parser arm) uniformly; compiler-engine placement for
/// Rust/TS/Svelte remains the placement floor's nightly gate.
const RATCHETS: &[(&str, &str, f64)] = &[
    ("rust", "b1", 0.39),
    ("rust", "b2", 0.71),
    ("rust", "b4", 0.46),
    ("rust", "b5", 0.99),
    ("rust", "b6_params", 0.77),
    ("rust", "b6_returns", 0.49),
    ("typescript", "b1", 0.53),
    ("typescript", "b2", 0.20),
    ("typescript", "b4", 0.44),
    ("typescript", "b6_fields", 0.05),
    ("typescript", "b6_params", 0.76),
    ("typescript", "b6_returns", 0.46),
    ("java", "b1", 0.31),
    ("java", "b2", 0.46),
    ("java", "b4", 0.48),
    ("python", "b1", 0.44),
    ("python", "b2", 0.79),
    ("python", "b6_params", 0.36),
    ("csharp", "b1", 0.18),
    ("csharp", "b2", 0.27),
    ("csharp", "b4", 0.48),
    ("php", "b1", 0.0),
    ("php", "b2", 0.0),
    ("php", "b4", 0.0),
    ("php", "b6_returns", 0.81),
    ("c", "b1", 0.23),
    ("c", "b2", 0.30),
    ("kotlin", "b2", 0.74),
    ("kotlin", "b6_returns", 0.89),
];

/// Facts a language is measured to emit none of, ratcheted by name —
/// the B9 counterpart of [`RATCHETS`]. Each entry is an adapter gap
/// the walk does not yet emit (or emits in a form the ladder cannot
/// join); closing it is adapter work, tracked with the engine
/// languages' SCIP programme (#24) and the remaining walks likewise.
const B9_RATCHETED_MISSING: &[(&str, &[&str])] = &[
    ("java", &["statics (Singleton)"]),
    ("csharp", &["statics (Singleton)"]),
    ("php", &["statics (Singleton)"]),
    ("c", &["construction edges"]),
    ("python", &["construction edges", "implements / extends", "statics (Singleton)"]),
    (
        "kotlin",
        &["call edges", "construction edges", "implements / extends", "statics (Singleton)"],
    ),
];

/// Derivations a language is measured unable to make over its own
/// corpus, ratcheted by name — B9's second half. Java and C# derive
/// Adapters but no Facade (cross-type calls through generics and
/// interfaces stay unresolved); PHP, Python and Kotlin derive neither
/// (their inheritance does not join, above).
const B9_RATCHETED_DERIVATIONS: &[(&str, &[&str])] = &[
    ("java", &["facades"]),
    ("csharp", &["facades"]),
    ("php", &["facades", "adapters"]),
    ("python", &["facades", "adapters"]),
    ("kotlin", &["facades", "adapters"]),
];

fn has_compiler_engine(language: &str) -> bool {
    crate::lang::all_adapters()
        .iter()
        .any(|a| a.language().as_str() == language && a.compiler().is_some())
}

fn floor(language: &str, row: &str) -> f64 {
    if let Some((_, _, f)) = RATCHETS.iter().find(|(l, r, _)| *l == language && *r == row) {
        return *f;
    }
    match row {
        "b1" | "b2" => {
            if has_compiler_engine(language) {
                0.99
            } else {
                0.90
            }
        }
        "b3" | "b4" => 0.99,
        "b5" => 1.0,
        "b6_fields" | "b6_params" | "b6_returns" => 0.95,
        _ => 0.0,
    }
}

fn share(placed: u64, missed: u64) -> Option<f64> {
    if placed + missed == 0 { None } else { Some(placed as f64 / (placed + missed) as f64) }
}

/// One language's measured bar — every row, whether or not it occurred.
/// Serialized into `bar-report.json` by the nightly harness, which is
/// what `lang::capability_matrix` reads: the measured values, from the
/// last bar run, instead of a claim.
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

/// The whole bar: one row per language measured.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BarReport {
    pub languages: BTreeMap<String, LanguageBar>,
}

impl BarReport {
    /// Languages below the bar at their effective floors, named.
    pub fn failures(&self) -> Vec<String> {
        self.languages.iter().filter(|(_, bar)| !bar.pass).map(|(lang, _)| lang.clone()).collect()
    }
}

/// Assemble the bar table from resolved reads grouped by language.
pub fn bar_report(reads: &[Read]) -> BarReport {
    let placement = placement_shares(reads);
    let imports = import_resolution(reads);
    let inheritance = inheritance_share(reads);
    let ownership = ownership_share(reads);
    let declared = declared_shares(reads);
    let constructs = constructs_per_1k(reads);
    let collisions = fqn_collisions(reads);
    let facts = fact_union(reads);

    let mut languages: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, read) in reads.iter().enumerate() {
        languages.entry(read.facts.language.as_str().to_string()).or_default().push(i);
    }

    let mut out: BTreeMap<String, LanguageBar> = BTreeMap::new();
    for (lang, idxs) in &languages {
        let group: Vec<Read> = idxs.iter().map(|i| clone_read(&reads[*i])).collect();
        let (facades, adapters) = facade_adapter_counts(&group);
        let zero = (0u64, 0u64);
        let pc = placement.get(lang).cloned().unwrap_or_default();
        let b1 = share(pc.calls.0, pc.calls.1);
        let b2 = share(pc.references.0, pc.references.1);
        let (ihit, imiss) = imports.get(lang).copied().unwrap_or((0, 0));
        let b3 = share(ihit as u64, imiss as u64);
        let (rhit, rmiss) = inheritance.get(lang).copied().unwrap_or(zero);
        let b4 = share(rhit, rmiss);
        let b5 = ownership
            .get(lang)
            .map(|(owned, members)| share(*owned, members - owned))
            .unwrap_or(None);
        let d = declared.get(lang).copied().unwrap_or([(0, 0); 3]);
        let b6: [Option<f64>; 3] = std::array::from_fn(|i| share(d[i].0, d[i].1 - d[i].0));
        let b7 = constructs.get(lang).copied();
        let b7_applicable = CONSTRUCT_LANGS.contains(&lang.as_str());
        let counts = facts.get(lang).cloned().unwrap_or_default();
        let mut missing: Vec<String> = counts
            .all_missing()
            .into_iter()
            .filter(|fact| applicable_fact(lang, fact))
            .map(str::to_string)
            .collect();
        missing.sort();
        let ratcheted: &[&str] = B9_RATCHETED_MISSING
            .iter()
            .find(|(l, _)| *l == lang.as_str())
            .map(|(_, f)| *f)
            .unwrap_or(&[]);
        let derivations_required = INHERITANCE_LANGS.contains(&lang.as_str());
        let deriv_ratcheted: &[&str] = B9_RATCHETED_DERIVATIONS
            .iter()
            .find(|(l, _)| *l == lang.as_str())
            .map(|(_, d)| *d)
            .unwrap_or(&[]);
        let facades_ok = facades > 0 || deriv_ratcheted.contains(&"facades");
        let adapters_ok = adapters > 0 || deriv_ratcheted.contains(&"adapters");
        let b9_pass = missing.iter().all(|m| ratcheted.contains(&m.as_str()))
            && (!derivations_required || (facades_ok && adapters_ok));
        let b4_pass = if INHERITANCE_LANGS.contains(&lang.as_str()) {
            ratcheted.contains(&"implements / extends")
                || b4.is_some_and(|s| s >= floor(lang, "b4"))
        } else {
            true
        };
        let b6_pass = [("b6_fields", b6[0]), ("b6_params", b6[1]), ("b6_returns", b6[2])]
            .iter()
            .all(|(row, s)| s.is_none_or(|v| v >= floor(lang, row)));
        let bar = LanguageBar {
            files: idxs.len(),
            b1_calls_share: b1,
            b1_pass: b1.is_none_or(|s| s >= floor(lang, "b1")),
            b2_references_share: b2,
            b2_pass: b2.is_none_or(|s| s >= floor(lang, "b2")),
            b3_imports_share: b3,
            b3_pass: b3.is_none_or(|s| s >= floor(lang, "b3")),
            b4_inheritance_share: b4,
            b4_pass,
            b5_ownership_share: b5,
            b5_pass: b5.is_none_or(|s| s >= floor(lang, "b5")),
            b6_declared_shares: b6,
            b6_pass,
            b7_constructs_per_1k: b7,
            b7_pass: !b7_applicable
                || b7.is_some_and(|r| r > 0.0)
                || ratcheted.contains(&"construction edges"),
            b8_collisions: collisions.get(lang).copied().unwrap_or(0),
            b9_missing: missing,
            b9_pass,
            facades,
            adapters,
            pass: false,
        };
        let mut bar = bar;
        bar.pass = bar.b1_pass
            && bar.b2_pass
            && bar.b3_pass
            && bar.b4_pass
            && bar.b5_pass
            && bar.b6_pass
            && bar.b7_pass
            && bar.b8_collisions == 0
            && bar.b9_pass;
        out.insert(lang.clone(), bar);
    }
    BarReport { languages: out }
}

fn applicable_fact(language: &str, fact: &str) -> bool {
    match fact {
        // Only code languages state types, members and calls; SQL
        // tables and Markdown documents state none of the eight facts,
        // so for them B9 has no applicable row — recorded absent, the
        // same rule B6 applies to a category with no population.
        "field types"
        | "parameter types"
        | "return types"
        | "member ownership"
        | "call edges"
        | "construction edges"
        | "statics (Singleton)" => CONSTRUCT_LANGS.contains(&language),
        "implements / extends" => INHERITANCE_LANGS.contains(&language),
        _ => true,
    }
}

fn clone_read(read: &Read) -> Read {
    Read {
        package: read.package.clone(),
        path: read.path.clone(),
        text: read.text.clone(),
        facts: read.facts.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::{Source, TypeHomes, adapter_for_ext};

    /// Two-pass read of inline snippets, the corpus reader's shape over
    /// one package: type homes first (unknown), then anchored — and the
    /// same resolution ladder, so an `implements` parent is placed by
    /// resolution exactly as the corpus places it. Without the ladder
    /// every inheritance parent stays Unplaced and no Adapter derives.
    fn reads_for(ext: &str, files: &[(&str, &str)]) -> Vec<Read> {
        use crate::resolve::{
            World, member_names_of, members_declared_by, resolve, returns_declared_by,
        };
        let adapter = adapter_for_ext(&format!(".{ext}")).expect("adapter");
        let read_all = |types: &TypeHomes| -> Vec<Read> {
            files
                .iter()
                .map(|(path, text)| {
                    let module = adapter.module_path(path, "bar");
                    let source = Source { package: "bar", module: &module, path, text };
                    let facts = adapter.read(&source, types).expect("snippet reads");
                    Read {
                        package: "bar".to_string(),
                        path: (*path).to_string(),
                        text: (*text).to_string(),
                        facts,
                    }
                })
                .collect()
        };
        let first = read_all(&TypeHomes::unknown());
        let homes = TypeHomes::of(
            first.iter().flat_map(|r| r.facts.symbols.iter().map(|s| (r.package.as_str(), s))),
        );
        let anchored = read_all(&homes);
        let first_party: BTreeSet<String> = files.iter().map(|(p, _)| (*p).to_string()).collect();
        let first_party_members = member_names_of(anchored.iter().map(|r| &r.facts));
        let declared_members = members_declared_by(anchored.iter().map(|r| &r.facts));
        let returns = returns_declared_by(anchored.iter().map(|r| &r.facts));
        let scanned = BTreeSet::new();
        let world = World {
            first_party: &first_party,
            first_party_members: &first_party_members,
            declared_members: &declared_members,
            returns: &returns,
            scanned: &scanned,
        };
        anchored
            .into_iter()
            .map(|read| {
                let grammar = crate::lang::adapter_for(read.facts.language).grammar();
                Read { facts: resolve(read.facts, grammar, &world), ..read }
            })
            .collect()
    }

    const JAVA: &[(&str, &str)] = &[
        ("bar/Shape.java", "package bar;\npublic interface Shape { double area(); }\n"),
        (
            "bar/Circle.java",
            "package bar;\nimport bar.Shape;\nimport java.util.List;\n\
             public class Circle implements Shape {\n\
                 private static final double PI = 3.14159;\n\
                 private double radius;\n\
                 public Circle(double radius) { this.radius = radius; }\n\
                 public double area() { return 3.14159 * radius * radius; }\n\
                 public static Circle unit() { return new Circle(1.0); }\n\
                 public List<Double> radii() { return List.of(radius); }\n\
             }\n",
        ),
        (
            "bar/Disc.java",
            "package bar;\nimport bar.Circle;\npublic class Disc extends Circle {\n\
                 public Disc(double r) { super(r); }\n\
                 public double area() { return super.area() * 2.0; }\n\
             }\n",
        ),
    ];

    #[test]
    fn java_snippet_emits_the_r8_fact_union_in_its_own_language() {
        let reads = reads_for("java", JAVA);
        let union = fact_union(&reads);
        let java = union.get("java").expect("java facts counted");
        // Every fact but statics: the Java walk emits `static` members as
        // ordinary fields/methods, never SymbolKind::Static — a measured
        // adapter gap the nightly bar ratchets, not a fixture shortage.
        assert_eq!(java.first_missing(), Some("statics (Singleton)"), "{java:?}");
        assert_eq!(java.statics, 0);
        let (facades, adapters) = facade_adapter_counts(&reads);
        assert!(adapters >= 1, "Circle implements Shape and holds a field — an Adapter");
        let _ = facades;
    }

    #[test]
    fn inheritance_and_ownership_shares_count_over_the_snippet() {
        let reads = reads_for("java", JAVA);
        let (resolved, total) = inheritance_share(&reads)["java"];
        assert!(total >= 2, "implements + extends both read: {resolved}/{total}");
        let (owned, members) = ownership_share(&reads)["java"];
        assert!(members > 0 && owned == members, "every member owned: {owned}/{members}");
        let declared = declared_shares(&reads)["java"];
        assert!(declared[0].1 > 0 && declared[0].0 == declared[0].1, "fields stated: {declared:?}");
        assert!(declared[1].1 > 0, "params present: {declared:?}");
        assert!(
            declared[2].1 > 0 && declared[2].0 == declared[2].1,
            "returns stated: {declared:?}"
        );
        assert!(constructs_per_1k(&reads)["java"] > 0.0, "new Circle(1.0) constructs");
    }

    #[test]
    fn placement_shares_split_calls_from_references_by_the_floors_mapping() {
        let reads = reads_for("java", JAVA);
        let shares = placement_shares(&reads);
        let java = shares.get("java").expect("java placement counted");
        // The mapping is the floor's: calls+macro-invokes are B1, reads,
        // writes, constructions and type uses are B2, imports and mentions
        // are neither. Recounted here from the reads themselves.
        let mut calls_total = 0u64;
        let mut refs_total = 0u64;
        for read in &reads {
            for reference in &read.facts.references {
                match reference.kind {
                    RefKind::Calls | RefKind::MacroInvokes => calls_total += 1,
                    RefKind::Reads | RefKind::Writes | RefKind::Constructs | RefKind::TypeUse => {
                        refs_total += 1
                    }
                    RefKind::Imports | RefKind::Mentions => {}
                }
            }
        }
        assert_eq!(java.calls.0 + java.calls.1, calls_total, "B1 population");
        assert_eq!(java.references.0 + java.references.1, refs_total, "B2 population");
        assert!(refs_total > 0, "the snippet constructs and reads — B2 must have a population");
    }

    #[test]
    fn the_report_names_each_languages_row_and_its_missing_facts() {
        let reads = reads_for("java", JAVA);
        let report = bar_report(&reads);
        let java = &report.languages["java"];
        assert_eq!(java.files, 3);
        assert_eq!(java.b8_collisions, 0);
        assert!(java.adapters >= 1, "the snippet derives an Adapter: {java:?}");
        // The Java walk never mints SymbolKind::Static — recorded, named.
        assert_eq!(java.b9_missing, ["statics (Singleton)"]);
        assert!(java.b9_pass, "the statics gap is ratcheted by name: {java:?}");
        assert!(java.b5_ownership_share.is_some_and(|s| s == 1.0), "every member owned: {java:?}");
    }

    /// The bar run: this repository's corpus (Rust, TypeScript, Svelte)
    /// plus the vendored fixture packages under
    /// `crates/indexer/tests/fixtures/bar/<language>/` for every
    /// production language the own corpus does not hold. Prints the
    /// whole table, writes `src/quality/bar-report.json` — the measured
    /// values `lang::capability_matrix` reports — and fails on any
    /// production language below its floor, naming the row.
    #[test]
    #[ignore = "reads this repository's corpus and the vendored fixtures — run nightly"]
    fn the_common_bar_holds() {
        use std::path::Path;

        let mut reads = super::super::corpus::read_the_corpus();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bar");
        let mut lang_dirs: Vec<_> = std::fs::read_dir(&root)
            .expect("bar fixtures exist")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        lang_dirs.sort();
        for dir in &lang_dirs {
            let package =
                dir.file_name().expect("fixture dir named").to_string_lossy().into_owned();
            let mut files = Vec::new();
            collect_files(dir, &root, &mut files);
            files.sort();
            let before = reads.len();
            reads.extend(read_files(&package, &files));
            assert_eq!(
                reads.len() - before,
                files.len(),
                "every vendored {package} fixture file must read — a walk that refuses one (SQL without its dialect) must not vanish silently"
            );
        }

        let report = bar_report(&reads);
        println!("\n── the common bar (B1–B9) ──");
        println!(
            "{:<12} {:>5} {:>6} {:>6} {:>6} {:>6} {:>6} {:>14} {:>4}  missing facts",
            "lang", "files", "B1", "B2", "B3", "B4", "B5", "B7/1k", "B8"
        );
        for (lang, bar) in &report.languages {
            println!(
                "{:<12} {:>5} {} {} {} {} {} {:>14} {:>4}  {:?}",
                lang,
                bar.files,
                pct(bar.b1_calls_share),
                pct(bar.b2_references_share),
                pct(bar.b3_imports_share),
                pct(bar.b4_inheritance_share),
                pct(bar.b5_ownership_share),
                bar.b7_constructs_per_1k.map_or_else(|| "n/a".into(), |r| format!("{r:.1}")),
                bar.b8_collisions,
                bar.b9_missing,
            );
        }

        let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/quality/bar-report.json");
        std::fs::write(&out, serde_json::to_string_pretty(&report).expect("report serializes"))
            .expect("bar report writes");

        let mut failures: Vec<String> = Vec::new();
        for language in bar_languages() {
            let key = language.as_str().to_string();
            match report.languages.get(&key) {
                None => failures.push(format!("{key}: no corpus measured")),
                Some(bar) if !bar.pass => failures.push(format!(
                    "{key}: below the bar — b1={:?} b2={:?} b3={:?} b4={:?} b5={:?} \
                     b6={:?} b7={:?} b8={} b9_missing={:?} facades={} adapters={}",
                    bar.b1_calls_share,
                    bar.b2_references_share,
                    bar.b3_imports_share,
                    bar.b4_inheritance_share,
                    bar.b5_ownership_share,
                    bar.b6_declared_shares,
                    bar.b7_constructs_per_1k,
                    bar.b8_collisions,
                    bar.b9_missing,
                    bar.facades,
                    bar.adapters,
                )),
                Some(_) => {}
            }
        }
        assert!(failures.is_empty(), "the common bar does not hold:\n{}", failures.join("\n"));
    }

    fn pct(share: Option<f64>) -> String {
        share.map_or_else(|| "  n/a ".to_string(), |s| format!("{:5.1}%", 100.0 * s))
    }

    fn collect_files(
        dir: &std::path::Path,
        root: &std::path::Path,
        out: &mut Vec<(String, String)>,
    ) {
        for entry in std::fs::read_dir(dir).expect("fixture dir reads") {
            let entry = entry.expect("fixture entry reads");
            let path = entry.path();
            if path.is_dir() {
                collect_files(&path, root, out);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                let rel = path
                    .strip_prefix(root)
                    .expect("fixture under root")
                    .to_string_lossy()
                    .into_owned();
                out.push((rel, text));
            }
        }
    }

    #[test]
    fn a_language_with_no_inheritance_fails_b9_on_its_own_facts() {
        let reads = reads_for(
            "py",
            &[("plain.py", "class Plain:\n    def run(self) -> int:\n        return 1\n")],
        );
        let union = fact_union(&reads);
        // Grouped under python, and its missing inheritance is ITS OWN
        // row's problem — the print/assert shape acceptance warned about.
        let python = union.get("python").expect("python counted separately");
        assert_eq!(python.first_missing(), Some("field types"));
        assert_eq!(python.inheritance, 0);
    }
}
