//! The one place an FQN string is built (spec §2, R7).
//!
//! An FQN is a LOOKUP KEY, minted independently by a reference and by a
//! definition. If the two sides mint different strings for one symbol they
//! never merge and the graph holds two half-symbols instead of one, so the
//! grammar lives here and only here. [`define`] and [`refer`] are the two
//! doors; they are separate so that a special case can only ever be added to
//! one of them, and `the_definition_side_and_the_reference_side_mint_byte_identical_fqns`
//! is what notices when someone does.
//!
//! Grammar (`·` = U+00B7 MIDDLE DOT, which no identifier in a supported grammar
//! can contain, so a segment boundary is never ambiguous):
//!
//! | form | encoding |
//! |---|---|
//! | [`Form::Item`] | `<lang>·<package>·<module>·<name>·<reach>` |
//! | [`Form::Member`] | `<lang>·<package>·<module>·<Type>·<member>·<reach>` |
//! | [`Form::MemberVariant`] | `<lang>·<package>·<module>·<Type>·<cfg>·<member>·<reach>` |
//! | [`Form::TraitMember`] | `<lang>·<package>·<module>·<Type>·<Trait>·<member>·<reach>` |
//! | [`Form::Lib`] | `lib·<package>·<member>` |
//!
//! The last two are the same LENGTH and are told apart by the QUALIFIER's
//! spelling, never by counting: a `<cfg>` segment is `cfg:feature=pg`, which
//! carries `:` and is never type-naming, while `<Trait>` is leading-case.
//! [`parse`] deliberately recovers no form, so every reader of this shape keys
//! on that one position — see
//! `only_a_trait_member_carries_two_type_naming_segments_before_its_name`,
//! which exists because putting `<cfg>` LAST made an arm of a leading-case
//! member such as `LogWriter::Pg` indistinguishable from a trait member.
//!
//! The trailing [`Reach`] is what keeps two declarations Rust allows to share a
//! name from merging onto one node — see [`Reach`] for why the spec §2 sketch,
//! which has no such segment, is not enough. It goes last so that a prefix
//! query still gathers every member of a type regardless of reach.
//!
//! `module` is ONE segment that may itself contain `::` (`api::handlers::codebase`)
//! and may be empty at the package root. **An empty module OCCUPIES ITS SLOT**,
//! so a crate-root item is `rust·p··main·item` and the module is the third
//! segment of every local form whether or not there is one. An empty `Lib`
//! member is still dropped, which is how a bare crate reference is spelled —
//! [`join`] tells the two apart by POSITION, because a library member is last
//! and a module never is.
//!
//! Dropping the module is what #231 was, and it was not a cosmetic choice. A
//! dropped segment does not produce a broken string, it produces a valid one
//! naming a DIFFERENT symbol: `Config::load` at a crate root and a free `load`
//! in a module called `Config` were one string and merged onto one node, and
//! every view that decomposes an fqn positionally read a crate-root symbol's
//! NAME as its module. Every other segment is required, and a builder handed an
//! empty one returns [`FqnError::EmptySegment`] for the same reason.
//!
//! Externals are named, never opened (R5): a library member is
//! `lib·<package>·<member>` and no dependency source is parsed to produce it.
//
// This module has no caller on purpose — see the note in `mod.rs`.
#![allow(dead_code)]

use super::facts::{Fqn, Language};

/// FQN segment separator — U+00B7 MIDDLE DOT.
///
/// READABLE by other modules and joinable by none: a language module needs it
/// to refuse a type name that carries it, which is a check, while assembling an
/// fqn out of parts stays impossible because [`Fqn::from_encoded`] is the only
/// door and it is `pub(super)`.
pub const SEPARATOR: char = '·';

/// The same character, for this module's own use.
const SEP: char = SEPARATOR;

/// Where the module sits, counting from zero: after the language and the
/// package.
///
/// Named rather than spelled `2` at the one place that reads it, because it is
/// the number every structure view in `database/ddl` hard-codes as
/// `split_part(fqn, '·', 3)` — one-based there, zero-based here. [`join`] keeps
/// the slot occupied so that number is right whether or not the symbol has a
/// module (#231).
const MODULE_AT: usize = 2;

/// The leading segment of an external symbol, standing where a language would
/// be. An external has no language of ours because we never open it (R5).
const LIB: &str = "lib";

/// Which segment of the grammar a build or parse complaint is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Segment {
    Package,
    Module,
    Type,
    Trait,
    /// An item's name, a type's member, a library's member.
    Member,
    /// The `cfg` condition a [`Form::MemberVariant`] arm is gated by.
    ///
    /// Its own segment so an empty one is a named error: an arm minted with no
    /// condition would encode to exactly the member it is an arm OF, and the
    /// two would merge — which is the collision splitting them exists to
    /// prevent.
    Condition,
}

/// HOW a use site gets to a name — the last segment of every local form
/// (spec §2.1, D7).
///
/// A key needs a trailing discriminator because Rust permits two declarations
/// to share one name in one scope: a `healthy` field beside a `healthy()`
/// getter, `pub mod config;` beside `pub fn config()`. Both are in this repo
/// today. The fqn is the merge key (spec §2), so without this segment those two
/// mint one string, one overwrites the other, and every reference to either
/// lands on the wrong one about half the time — a wrong edge, which is worse
/// than a missing one (R4).
///
/// The discriminator is the REACH and not the Rust NAMESPACE, and the
/// difference is forced rather than stylistic. `Foo::Bar` is spelled
/// identically whether `Bar` is an enum variant, an associated const, an
/// associated type or a type inside a module, so at a path leaf the namespace
/// is not observable. Worse for any repair on the reference side: one
/// declaration can occupy BOTH namespaces — the Rust Reference files an enum
/// variant and a unit struct under the type namespace and their constructors
/// under the value namespace — so there is no single true namespace for the
/// DECLARATION side to mint either.
///
/// Each value below is decided by something the declaration side and the use
/// site can both observe, so a use site mints exactly ONE candidate and there
/// is no ambiguity for a resolver to adjudicate. What the collapse gives up —
/// a type and a function sharing a name in one scope — is not argued away, it
/// is CHECKED: see A7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reach {
    /// Anything reached by a path segment, a bare name, or a dotted call:
    /// types, traits, type aliases, associated types, functions, methods,
    /// consts, statics, enum variants.
    Item,
    /// Reached by `x.name` or `x.0` — a dot with NO call — or by a
    /// struct-literal or struct-pattern field position. Its own reach because a
    /// field is reachable no other way: `Type::field` is not a path Rust
    /// admits, so `field` and [`Reach::Item`] never overlap and a field beside
    /// a same-named method stays two symbols.
    Field,
    /// Reached by `name!`. `macro_rules!` and proc macros.
    Macro,
    /// Reached by nothing: a module appears in an identity as the `module`
    /// segment, never as a target.
    ///
    /// Its own reach for a measured reason, not an aesthetic one. Collapse the
    /// type and value namespaces while leaving modules in the collapsed bucket
    /// and `crate::installer::install(..)` — a call to a function re-exported
    /// from a module of the same name — lands on the MODULE: a wrong edge where
    /// today there is a dangling one. 7 such references in this repo, 6 distinct
    /// identities. It costs nothing, because no reference ever mints `mod`.
    Mod,
}

impl Reach {
    /// The label this reach occupies the trailing segment with. Paired with
    /// [`Reach::from_label`] here so the two directions cannot drift.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Item => "item",
            Self::Field => "field",
            Self::Macro => "macro",
            Self::Mod => "mod",
        }
    }

    /// The inverse of [`Reach::as_str`]. `None` means the label names no reach
    /// a builder here could have written — the caller turns that into a typed
    /// error rather than picking one.
    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "item" => Some(Self::Item),
            "field" => Some(Self::Field),
            "macro" => Some(Self::Macro),
            "mod" => Some(Self::Mod),
            _ => None,
        }
    }
}

/// Why an fqn could not be built or read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FqnError {
    /// A required segment was empty.
    ///
    /// Dropping it would not produce a broken string, it would produce a
    /// PERFECTLY VALID string naming a different symbol: `package: ""` with
    /// `module: "m"` and `package: "m"` with `module: ""` both collapse to
    /// `rust·m·n`. An identity that cannot be built is an error (R4).
    EmptySegment { segment: Segment },
    /// A segment carried the separator, which would make the encoding split
    /// back into more parts than it was built from.
    SeparatorInSegment { segment: Segment, value: String },
    /// [`parse`] was handed something no builder here could have produced —
    /// too few segments, or an empty one.
    NotAnFqn { encoded: String },
    /// [`parse`] read a leading segment naming no language this build can read.
    /// An error rather than a guess: a symbol filed under the wrong language is
    /// a wrong-merge waiting to happen.
    UnknownLanguage { found: String },
    /// [`parse`] read a trailing segment naming no reach a builder here could
    /// have written. Guessing one would merge two declarations that the reach
    /// exists to keep apart.
    UnknownReach { found: String },
    /// [`type_segment`] was handed source text that names no type — a tuple, a
    /// slice, a unit. There is no segment to mint and inventing one would be
    /// fabrication (R4).
    NotATypeName { value: String },
}

/// The forms of the grammar. One variant per form, and [`encode`] has one arm
/// per variant, so each form's encoding is written down exactly once (R7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Form<'a> {
    /// A free item: function, type, trait, const, static, module.
    Item { lang: Language, package: &'a str, module: &'a str, name: &'a str, reach: Reach },
    /// A member of a type: field, inherent method, associated fn, enum variant.
    /// [`Reach`] is what keeps a field and a same-named method apart.
    Member {
        lang: Language,
        package: &'a str,
        module: &'a str,
        ty: &'a str,
        member: &'a str,
        reach: Reach,
    },
    /// One `cfg`-gated ARM of a member.
    ///
    /// `#[cfg(feature = "pg")] pub fn pg` on `LogWriter` is a BODY of
    /// `LogWriter::pg`, present only under that feature. The member itself is
    /// what a caller can spell, so it stays a [`Form::Member`]; this names the
    /// arm, and the arm is what the body's own edges hang off. A condition
    /// recorded as a property would have nothing to hang them on.
    ///
    /// **THE FREE-ITEM ARM NEEDS NO FORM AND THIS ONE DOES**, which is the
    /// whole reason it exists. An arm of a free `fn f` fits
    /// `Member { ty: "f", member: <condition> }` — the item form leaves a slot
    /// spare. A member has all three of its slots full, so its arm needs a
    /// fourth segment, and the earlier note claiming "the grammar has no shape
    /// for it" mistook a form that had to be ADDED for one that could not exist.
    ///
    /// **Same tail length as [`Form::TraitMember`]** — `module`, `Ty`,
    /// `Trait`, `member` against `module`, `Ty`, `condition`, `member` — and
    /// [`parse`] deliberately recovers no form, so nothing may depend on
    /// telling them apart by segment COUNT. They are told apart by the
    /// QUALIFIER's spelling: a condition is `cfg:feature=pg`, which carries
    /// `:` and is never type-naming, while a trait segment is leading-case.
    ///
    /// That is why the condition sits in the qualifier slot rather than last.
    /// Encoded `module`, `Ty`, `member`, `condition`, a gated ENUM VARIANT gave
    /// `Ty`, `Api`, `cfg:..` — two leading-case segments in a row, which IS the
    /// trait-member shape, and `resolve`'s `as_a_use_site_would_mint_it`
    /// stripped the variant and reported the arm as a trait-qualified
    /// declaration nothing mints. A gated METHOD (`pg`, lowercase) did not show
    /// it, which is why the corpus found this and a fixture did not.
    /// Pinned by
    /// `only_a_trait_member_carries_two_type_naming_segments_before_its_name`.
    MemberVariant {
        lang: Language,
        package: &'a str,
        module: &'a str,
        ty: &'a str,
        member: &'a str,
        /// The condition the SOURCE wrote, normalised — `cfg:feature=pg`. Not a
        /// boolean and not a build: two arms of one member differ by exactly
        /// this, so it is the segment that keeps them apart.
        condition: &'a str,
        reach: Reach,
    },
    /// A member supplied by a trait impl. The trait qualifier is what keeps
    /// `Display::fmt` and `Debug::fmt` on one type from becoming one symbol.
    TraitMember {
        lang: Language,
        package: &'a str,
        module: &'a str,
        ty: &'a str,
        tr: &'a str,
        member: &'a str,
        reach: Reach,
    },
    /// An external symbol (R5). `member` may be empty, which names the crate
    /// itself.
    ///
    /// No reach, and the asymmetry is deliberate: the reach exists to keep two
    /// of OUR declarations from merging, and we index no declarations for a
    /// library — an external is named by use and never opened (R5, D3). A
    /// library member is also reached through a whole path (`sync::Mutex::new`),
    /// which has no single answer anyway.
    Lib { package: &'a str, member: &'a str },
}

/// Mint the fqn of a DECLARATION.
///
/// Identical to [`refer`] by construction and by test. Two named doors, because
/// the sides are written by different code at different times and the merge
/// contract is that they agree; one door would leave nothing for the byte-
/// identity test to compare and no place where a divergence would show up.
pub fn define(form: &Form<'_>) -> Result<Fqn, FqnError> {
    encode(form)
}

/// Mint the fqn a USE SITE is looking for. See [`define`].
pub fn refer(form: &Form<'_>) -> Result<Fqn, FqnError> {
    encode(form)
}

/// An fqn read back out of the code graph, where [`define`] or [`refer`] wrote
/// it. Not a third way to mint one: the string was encoded when it was stored,
/// and re-deriving it here would be a second minting site that could drift.
pub fn from_stored(encoded: String) -> Fqn {
    Fqn::from_encoded(encoded)
}

/// The single encoder. Both doors lead here; nothing else does.
fn encode(form: &Form<'_>) -> Result<Fqn, FqnError> {
    let segments: Vec<&str> = match form {
        Form::Item { lang, package, module, name, reach } => {
            check(Segment::Package, package, Required::Yes)?;
            check(Segment::Module, module, Required::No)?;
            check(Segment::Member, name, Required::Yes)?;
            vec![lang.as_str(), package, module, name, reach.as_str()]
        }
        Form::Member { lang, package, module, ty, member, reach } => {
            check(Segment::Package, package, Required::Yes)?;
            check(Segment::Module, module, Required::No)?;
            check(Segment::Type, ty, Required::Yes)?;
            check(Segment::Member, member, Required::Yes)?;
            vec![lang.as_str(), package, module, ty, member, reach.as_str()]
        }
        Form::MemberVariant { lang, package, module, ty, member, condition, reach } => {
            check(Segment::Package, package, Required::Yes)?;
            check(Segment::Module, module, Required::No)?;
            check(Segment::Type, ty, Required::Yes)?;
            check(Segment::Condition, condition, Required::Yes)?;
            check(Segment::Member, member, Required::Yes)?;
            // THE CONDITION SITS IN THE QUALIFIER SLOT, immediately after the
            // type and immediately before the member — the same slot the trait
            // occupies in `Form::TraitMember`, doing the same job: saying WHICH
            // of several same-named members this is.
            //
            // Not cosmetic, and not the first ordering tried. With the condition
            // LAST, a gated enum variant encoded `Ty·Api·cfg:feature=api` — two
            // leading-case segments in a row, which is the TraitMember shape,
            // and every decomposer keyed on that pattern flattened the arm. A
            // condition carries `:` and can never be type-naming, so in this
            // slot the two forms differ in exactly the position readers test.
            // Pinned by `only_a_trait_member_carries_two_type_naming_segments_before_its_name`.
            vec![lang.as_str(), package, module, ty, condition, member, reach.as_str()]
        }
        Form::TraitMember { lang, package, module, ty, tr, member, reach } => {
            check(Segment::Package, package, Required::Yes)?;
            check(Segment::Module, module, Required::No)?;
            check(Segment::Type, ty, Required::Yes)?;
            check(Segment::Trait, tr, Required::Yes)?;
            check(Segment::Member, member, Required::Yes)?;
            vec![lang.as_str(), package, module, ty, tr, member, reach.as_str()]
        }
        Form::Lib { package, member } => {
            check(Segment::Package, package, Required::Yes)?;
            check(Segment::Member, member, Required::No)?;
            vec![LIB, package, member]
        }
    };
    Ok(Fqn::from_encoded(join(&segments)))
}

/// Whether the grammar allows a segment to be empty. Only `module` and a
/// library `member` are optional; see the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Required {
    Yes,
    No,
}

/// The two ways a segment can be unusable, checked in one place so every form
/// rejects them identically.
fn check(segment: Segment, value: &str, required: Required) -> Result<(), FqnError> {
    if value.is_empty() {
        return match required {
            Required::Yes => Err(FqnError::EmptySegment { segment }),
            Required::No => Ok(()),
        };
    }
    if value.contains(SEP) {
        return Err(FqnError::SeparatorInSegment { segment, value: value.to_string() });
    }
    Ok(())
}

/// Join with [`SEP`], dropping a TRAILING empty segment and keeping an interior
/// one.
///
/// POSITION, not form, is what tells the two optional segments apart, and that
/// is the whole rule. A library member is LAST, so a bare crate reference stays
/// `lib` + separator + package with nothing after it. A module is INTERIOR and
/// never last, so it occupies its slot even when the symbol sits at the package
/// root.
///
/// Dropping the module blindly is what #231 was. It did not produce a broken
/// string — it produced a perfectly valid one naming a different symbol, which
/// is the hazard [`FqnError::EmptySegment`] already states for every required
/// segment. The name slid into the module's position, so a C macro at a package
/// root read as a module, and every view that decomposes an fqn positionally —
/// `module_of`, `module_edges`, `structure_graph`, `structure_edges`,
/// `abstractions.component` — attributed its edges to a module no file belongs
/// to. Measured 2026-10-05: 13.7% of project `sensei`'s module dependencies and
/// 78% of the largest client project's named an endpoint absent from their own
/// node universe.
fn join(segments: &[&str]) -> String {
    // Trailing empties first, so the loop below has one rule rather than a
    // lookahead. `split_last` and not `trim_end_matches`, because only the LAST
    // segment is ever optional-and-trailing: a grammar that grew two of them
    // would be a different decision, made here rather than absorbed silently.
    let segments = match segments.split_last() {
        Some((&"", front)) => front,
        _ => segments,
    };
    segments.join(&SEP.to_string())
}

/// Whether an fqn names something of ours or something we only ever name (R5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Origin {
    /// Local symbols carry the reach they are named through; see [`Reach`].
    Local { lang: Language, reach: Reach },
    /// An external has no reach — see [`Form::Lib`].
    Lib,
}

/// What [`parse`] could prove about an fqn.
///
/// There is no `form` here, and that is deliberate. Dropping the empty module
/// segment makes the encoding non-injective — a package-root method and a
/// module-level item encode alike — so the form is not recoverable from the
/// string. Reporting a guessed one would be fabrication (R4); reporting the
/// segments is what the string actually carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed<'a> {
    pub origin: Origin,
    pub package: &'a str,
    /// Everything between the package and the trailing reach, in order. Empty
    /// for a bare crate.
    pub tail: Vec<&'a str>,
}

/// Read a built fqn back into the parts it can prove.
///
/// Takes a `&str` rather than an [`Fqn`] because the strings that need reading
/// back come out of storage, where nothing has yet vouched for them. It hands
/// back borrowed segments and never an [`Fqn`], so it is not a second way to
/// mint an identity.
pub fn parse(encoded: &str) -> Result<Parsed<'_>, FqnError> {
    let segments: Vec<&str> = encoded.split(SEP).collect();
    let malformed = || FqnError::NotAnFqn { encoded: encoded.to_string() };
    // ONE position may be empty: the module, at index 2, which [`join`] now
    // occupies rather than drops (#231). Everywhere else an empty segment is
    // still something no builder here could have produced — the reader learned
    // one position, it did not become permissive.
    if segments.iter().enumerate().any(|(at, s)| s.is_empty() && at != MODULE_AT) {
        return Err(malformed());
    }

    let (head, rest) = segments.split_first().ok_or_else(malformed)?;
    let (package, tail) = rest.split_first().ok_or_else(malformed)?;

    if *head == LIB {
        return Ok(Parsed { origin: Origin::Lib, package, tail: tail.to_vec() });
    }
    let lang = Language::from_label(head)
        .ok_or_else(|| FqnError::UnknownLanguage { found: (*head).to_string() })?;
    // `<lang>·<package>·<reach>` alone names no symbol — every local form has
    // at least a name between the package and the reach.
    let (reach_label, tail) = tail.split_last().ok_or_else(malformed)?;
    if tail.is_empty() {
        return Err(malformed());
    }
    let reach = Reach::from_label(reach_label)
        .ok_or_else(|| FqnError::UnknownReach { found: (*reach_label).to_string() })?;
    Ok(Parsed { origin: Origin::Local { lang, reach }, package, tail: tail.to_vec() })
}

/// Normalise one STATED type into what `World::returns` holds.
///
/// Extracted so a caller reading declarations back out of the DATABASE produces
/// the identical string to one reading them off a fresh parse. Two copies of
/// this rule would disagree the first time either changed, and the symptom
/// would be a rung that silently stops matching rather than an error.
///
/// `&` is stripped, because a reference to a type is that type for the purpose
/// of asking what its members are — keeping it means `&PgStore` never matches
/// `PgStore`.
///
/// `Self` IS the enclosing type, and the member's identity says which: the
/// segment before the member name.
pub fn stated_return_type(fqn: &str, name: &str, stated: &str) -> Option<String> {
    let stated = stated.trim_start_matches('&').trim();
    if stated.is_empty() {
        return None;
    }
    if stated != "Self" {
        return Some(stated.to_string());
    }
    let parsed = parse(fqn).ok()?;
    let at = parsed.tail.iter().position(|s| *s == name)?;
    let owner = parsed.tail.get(at.checked_sub(1)?)?;
    Some((*owner).to_string())
}

/// Every shape a walk can mint, in every language, as `(label, form)`.
///
/// Built once so a new `Form` variant or a new `Language` shows up at once in
/// every property this module's tests check, and in the indexer's guards. The empty
/// module is included DELIBERATELY: Java has one for every declaration, and
/// it is the segment most likely to be rendered two ways.
#[cfg(any(test, feature = "test-support"))]
pub fn every_shape() -> Vec<(String, Form<'static>)> {
    let mut out = Vec::new();
    for lang in Language::all() {
        // `Ty` is in this list ON PURPOSE. With distinct names per
        // position — module `m`, type `Ty` — no two shapes can collide and
        // the collision property passes vacuously. A module named like a
        // type is the case that probes it, and Rust has plenty: `impl` in a
        // module called `Patient` is ordinary.
        for module in ["", "m", "m::deep", "Ty"] {
            let tag = |what: &str| format!("{:?}/{what}/module={module:?}", lang);
            out.push((
                tag("Item"),
                Form::Item {
                    lang: *lang,
                    package: "p",
                    module: Box::leak(module.to_string().into_boxed_str()),
                    name: "thing",
                    reach: Reach::Item,
                },
            ));
            out.push((
                tag("Member"),
                Form::Member {
                    lang: *lang,
                    package: "p",
                    module: Box::leak(module.to_string().into_boxed_str()),
                    ty: "Ty",
                    member: "thing",
                    reach: Reach::Item,
                },
            ));
            // The CONDITION is spelled the way the walk normalises one,
            // `:` and `=` included, because those characters are exactly
            // what makes an arm unable to collide with a real member — and
            // a placeholder like "cond" would prove the encoder handles a
            // segment nothing ever passes it.
            //
            // **BOTH A LOWERCASE AND A LEADING-CASE MEMBER, and the second
            // is the one that matters.** A gated METHOD is `pg`; a gated
            // ENUM VARIANT is `Api`. With only the lowercase spelling here,
            // `no_two_shapes_mint_one_string` and every reader keyed on
            // "two consecutive type-naming segments" passed vacuously — and
            // the corpus caught what this property should have: an arm of
            // `LogWriter::Api` read as a trait-qualified member. A member's
            // case is not something the grammar may assume.
            for member in ["thing", "Variant"] {
                out.push((
                    tag(&format!("MemberVariant/member={member}")),
                    Form::MemberVariant {
                        lang: *lang,
                        package: "p",
                        module: Box::leak(module.to_string().into_boxed_str()),
                        ty: "Ty",
                        member,
                        condition: "cfg:feature=pg",
                        reach: Reach::Item,
                    },
                ));
            }
            out.push((
                tag("TraitMember"),
                Form::TraitMember {
                    lang: *lang,
                    package: "p",
                    module: Box::leak(module.to_string().into_boxed_str()),
                    ty: "Ty",
                    tr: "Tr",
                    member: "thing",
                    reach: Reach::Item,
                },
            ));
        }
    }
    out.push(("Lib".to_string(), Form::Lib { package: "serde", member: "Value" }));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::code_graph::facts::Language;

    /// The merge contract, as a table.
    ///
    /// A definition and a reference to the same symbol are minted by different
    /// code at different times; if the two strings differ by one byte they never
    /// merge onto one node and the graph carries two half-symbols instead of
    /// one. Every form of the grammar appears here, and each row is checked from
    /// both sides.
    fn table() -> Vec<(&'static str, Form<'static>, &'static str)> {
        vec![
            (
                "free fn in a nested module",
                Form::Item {
                    lang: Language::Rust,
                    package: "senseid",
                    module: "api::handlers::codebase",
                    name: "language_for_ext",
                    reach: Reach::Item,
                },
                "rust·senseid·api::handlers::codebase·language_for_ext·item",
            ),
            (
                "free fn at the crate root",
                Form::Item {
                    lang: Language::Rust,
                    package: "sensei-cli",
                    module: "",
                    name: "main",
                    reach: Reach::Item,
                },
                "rust·sensei-cli··main·item",
            ),
            (
                "a module declaration, the one thing no reference ever reaches",
                Form::Item {
                    lang: Language::Rust,
                    package: "senseid",
                    module: "api",
                    name: "handlers",
                    reach: Reach::Mod,
                },
                "rust·senseid·api·handlers·mod",
            ),
            (
                "inherent method",
                Form::Member {
                    lang: Language::Rust,
                    package: "senseid",
                    module: "widget",
                    ty: "Widget",
                    member: "new",
                    reach: Reach::Item,
                },
                "rust·senseid·widget·Widget·new·item",
            ),
            (
                "method on a crate-root type",
                Form::Member {
                    lang: Language::Rust,
                    package: "senseid",
                    module: "",
                    ty: "Config",
                    member: "load",
                    reach: Reach::Item,
                },
                "rust·senseid··Config·load·item",
            ),
            (
                "a field, which shares its type, module and package with a method",
                Form::Member {
                    lang: Language::Rust,
                    package: "senseid",
                    module: "widget",
                    ty: "Widget",
                    member: "width",
                    reach: Reach::Field,
                },
                "rust·senseid·widget·Widget·width·field",
            ),
            (
                "a field whose name a method on the same type also carries",
                Form::Member {
                    lang: Language::Rust,
                    package: "senseid",
                    module: "widget",
                    ty: "Widget",
                    member: "new",
                    reach: Reach::Field,
                },
                "rust·senseid·widget·Widget·new·field",
            ),
            (
                "enum variant",
                Form::Member {
                    lang: Language::Rust,
                    package: "senseid",
                    module: "indexer::facts",
                    ty: "Reason",
                    member: "UnhandledForm",
                    reach: Reach::Item,
                },
                "rust·senseid·indexer::facts·Reason·UnhandledForm·item",
            ),
            (
                "trait-impl method",
                Form::TraitMember {
                    lang: Language::Rust,
                    package: "senseid",
                    module: "widget",
                    ty: "Widget",
                    tr: "Display",
                    member: "fmt",
                    reach: Reach::Item,
                },
                "rust·senseid·widget·Widget·Display·fmt·item",
            ),
            (
                "trait-impl method on a crate-root type",
                Form::TraitMember {
                    lang: Language::Rust,
                    package: "senseid",
                    module: "",
                    ty: "Config",
                    tr: "Debug",
                    member: "fmt",
                    reach: Reach::Item,
                },
                "rust·senseid··Config·Debug·fmt·item",
            ),
            (
                "a macro definition, which only a `name!` can reach",
                Form::Item {
                    lang: Language::Rust,
                    package: "senseid",
                    module: "macros",
                    name: "bail",
                    reach: Reach::Macro,
                },
                "rust·senseid·macros·bail·macro",
            ),
            (
                "external member",
                Form::Lib { package: "serde_json", member: "from_str" },
                "lib·serde_json·from_str",
            ),
            (
                "bare external crate, no member",
                Form::Lib { package: "tokio", member: "" },
                "lib·tokio",
            ),
            (
                "external member reached through a path",
                Form::Lib { package: "tokio", member: "sync::Mutex::new" },
                "lib·tokio·sync::Mutex::new",
            ),
        ]
    }

    /// The single load-bearing test of the whole rewrite. If it fails, nothing
    /// built on top of it can work: definitions and references never merge.
    #[test]
    fn the_definition_side_and_the_reference_side_mint_byte_identical_fqns() {
        for (what, form, expected) in table() {
            let defined = define(&form).unwrap_or_else(|e| panic!("{what}: define failed: {e:?}"));
            let referred = refer(&form).unwrap_or_else(|e| panic!("{what}: refer failed: {e:?}"));

            assert_eq!(
                defined.as_str().as_bytes(),
                referred.as_str().as_bytes(),
                "{what}: the definition side and the reference side disagree, so the two \
                 will never merge onto one node"
            );
            assert_eq!(defined.as_str(), expected, "{what}: definition side");
            assert_eq!(referred.as_str(), expected, "{what}: reference side");
        }
    }

    /// A crate-root module and a bare external crate are the two places the
    /// grammar allows an empty segment, and they are handled DIFFERENTLY — by
    /// position, not by form. Both sides must agree on each: one side emitting a
    /// doubled separator where the other does not is the same failure as one
    /// side spelling a name differently.
    ///
    /// The module KEEPS its slot (#231), so a crate-root symbol does carry a
    /// doubled separator and that is the point — it is what makes the module the
    /// third segment of every local form. The library member is TRAILING, so it
    /// goes, and `lib` + separator + package stays the bare-crate spelling.
    ///
    /// Mutation that must break this test: make `join` drop every empty segment,
    /// or none.
    #[test]
    fn an_empty_optional_segment_is_handled_identically_on_both_sides() {
        let empty_module = Form::Member {
            lang: Language::Rust,
            package: "senseid",
            module: "",
            ty: "Config",
            member: "load",
            reach: Reach::Item,
        };
        let bare_crate = Form::Lib { package: "tokio", member: "" };

        for (what, form, expected) in [
            ("crate-root module", empty_module, "rust·senseid··Config·load·item"),
            ("bare crate", bare_crate, "lib·tokio"),
        ] {
            let defined = define(&form).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            let referred = refer(&form).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            assert_eq!(defined.as_str(), referred.as_str(), "{what}: the two doors disagree");
            assert_eq!(defined.as_str(), expected, "{what}");
        }
    }

    /// `Display::fmt` and `Debug::fmt` are two different functions on one type.
    /// Without the trait qualifier they would be one node and every call to
    /// either would point at the wrong one half the time.
    #[test]
    fn a_trait_qualifier_keeps_two_impls_of_one_member_distinct() {
        let display = define(&Form::TraitMember {
            lang: Language::Rust,
            package: "senseid",
            module: "widget",
            ty: "Widget",
            tr: "Display",
            member: "fmt",
            reach: Reach::Item,
        })
        .expect("well-formed");
        let debug = define(&Form::TraitMember {
            lang: Language::Rust,
            package: "senseid",
            module: "widget",
            ty: "Widget",
            tr: "Debug",
            member: "fmt",
            reach: Reach::Item,
        })
        .expect("well-formed");
        assert_ne!(display, debug, "two traits, one member name, one type: still two symbols");
    }

    /// **THE MODULE IS ALWAYS THE THIRD SEGMENT, whether or not there is one.**
    ///
    /// Every structure view decomposes an fqn POSITIONALLY — `module_of`,
    /// `module_edges`, `structure_graph`, `structure_edges` and
    /// `abstractions.component` all read the third segment as the module. That
    /// was correct only while the module was non-empty: a dropped module slid
    /// the NAME into position 3, so `c·senseid·ACCEPT_INPUT·item` — a C macro at
    /// a package root — read as a module called `ACCEPT_INPUT`, and the edges of
    /// that symbol were attributed to a module no file is modal for. The edge
    /// then named an endpoint absent from its own node universe.
    ///
    /// Measured 2026-10-05: 32 of 234 module dependencies on project `sensei`
    /// (13.7%), 95 of 122 on the largest client project (78%), and 31 of the
    /// shipped Structure diagram''s 213 edges at `level=module` (#231).
    ///
    /// This is the hazard `an_empty_required_segment_is_an_error_not_a_collapsed_fqn`
    /// already states — a dropped segment is not a broken string, it is a valid
    /// string naming a DIFFERENT symbol — surviving at the one position where it
    /// was tolerated. The fix is the same one the rest of the grammar uses:
    /// occupy the slot.
    ///
    /// A LIBRARY MEMBER IS STILL DROPPED, and the two cases are told apart by
    /// POSITION rather than by form: `join` drops a TRAILING empty and keeps an
    /// interior one. A library member is last, so `lib·tokio` is unchanged; a
    /// module never is.
    ///
    /// Mutation that must break this test: drop interior empty segments in
    /// `join`, or widen the drop back to every empty segment.
    #[test]
    fn the_module_is_the_third_segment_whether_or_not_there_is_one() {
        let at_the_root = |form: Form<'static>| -> String {
            define(&form).expect("well-formed").as_str().to_string()
        };
        let third = |encoded: &str| encoded.split(SEP).nth(2).map(str::to_string);

        let cases: Vec<(&str, Form<'static>, &str)> = vec![
            (
                "an item at the package root",
                Form::Item {
                    lang: Language::C,
                    package: "senseid",
                    module: "",
                    name: "ACCEPT_INPUT",
                    reach: Reach::Item,
                },
                "c·senseid··ACCEPT_INPUT·item",
            ),
            (
                "a member of a type at the package root",
                Form::Member {
                    lang: Language::C,
                    package: "senseid",
                    module: "",
                    ty: "TSCharacterRange",
                    member: "end",
                    reach: Reach::Field,
                },
                "c·senseid··TSCharacterRange·end·field",
            ),
            (
                "a module declared at the package root",
                Form::Item {
                    lang: Language::Rust,
                    package: "p",
                    module: "",
                    name: "other",
                    reach: Reach::Mod,
                },
                "rust·p··other·mod",
            ),
            (
                "a trait member at the package root",
                Form::TraitMember {
                    lang: Language::Rust,
                    package: "p",
                    module: "",
                    ty: "Pg",
                    tr: "Store",
                    member: "put",
                    reach: Reach::Item,
                },
                "rust·p··Pg·Store·put·item",
            ),
        ];

        for (what, form, expected) in cases {
            let encoded = at_the_root(form);
            assert_eq!(encoded, expected, "{what}");
            assert_eq!(
                third(&encoded),
                Some(String::new()),
                "{what}: the third segment is the module, and here there is none"
            );
        }

        // The SAME position holds when there IS a module, which is what makes
        // the rule positional rather than two rules.
        let nested = at_the_root(Form::Item {
            lang: Language::Rust,
            package: "senseid",
            module: "api::handlers::codebase",
            name: "language_for_ext",
            reach: Reach::Item,
        });
        assert_eq!(third(&nested).as_deref(), Some("api::handlers::codebase"));

        // A LIBRARY MEMBER IS TRAILING, so it still goes. Without this the
        // bare-crate reference `lib·tokio` would gain a trailing separator and
        // every external node would be a new identity.
        assert_eq!(
            at_the_root(Form::Lib { package: "tokio", member: "" }),
            "lib·tokio",
            "a trailing empty is still dropped"
        );
    }

    /// A package-root identity READS BACK, which is the other half of occupying
    /// the slot: `parse` refused every fqn carrying an empty segment, so making
    /// the encoder emit one without teaching the reader would turn every
    /// root-level symbol into `NotAnFqn`.
    ///
    /// Mutation that must break this test: restore the blanket
    /// `segments.iter().any(str::is_empty)` rejection in `parse`.
    #[test]
    fn a_package_root_identity_parses_back() {
        let encoded = define(&Form::Item {
            lang: Language::C,
            package: "senseid",
            module: "",
            name: "ACCEPT_INPUT",
            reach: Reach::Item,
        })
        .expect("well-formed");
        let parsed = parse(encoded.as_str()).expect("a root identity is an fqn");
        assert_eq!(parsed.package, "senseid");
        assert_eq!(parsed.origin, Origin::Local { lang: Language::C, reach: Reach::Item });
        assert_eq!(parsed.tail, vec!["", "ACCEPT_INPUT"], "the empty module stays in the tail");

        // An empty segment ANYWHERE ELSE is still not an fqn — the reader did
        // not become permissive, it learned one position.
        assert!(parse("rust··m·n·item").is_err(), "an empty package is still not an fqn");
        assert!(parse("rust·p·m··item").is_err(), "an empty name is still not an fqn");
    }

    /// Dropping an empty segment is what keeps a crate-root symbol from carrying
    /// a doubled separator — but dropped blindly it also merges two different
    /// symbols. `package: ""` with `module: "m"` and `package: "m"` with
    /// `module: ""` would both encode to `rust·m·n`. An identity that cannot be
    /// built is an error, never a shorter string that means something else (R4).
    #[test]
    fn an_empty_required_segment_is_an_error_not_a_collapsed_fqn() {
        let cases = vec![
            (
                "no package",
                Form::Item {
                    lang: Language::Rust,
                    package: "",
                    module: "m",
                    name: "n",
                    reach: Reach::Item,
                },
                Segment::Package,
            ),
            (
                "no name",
                Form::Item {
                    lang: Language::Rust,
                    package: "p",
                    module: "m",
                    name: "",
                    reach: Reach::Item,
                },
                Segment::Member,
            ),
            (
                "no type",
                Form::Member {
                    lang: Language::Rust,
                    package: "p",
                    module: "m",
                    ty: "",
                    member: "x",
                    reach: Reach::Item,
                },
                Segment::Type,
            ),
            (
                "no member",
                Form::Member {
                    lang: Language::Rust,
                    package: "p",
                    module: "m",
                    ty: "T",
                    member: "",
                    reach: Reach::Item,
                },
                Segment::Member,
            ),
            (
                "no trait",
                Form::TraitMember {
                    lang: Language::Rust,
                    package: "p",
                    module: "m",
                    ty: "T",
                    tr: "",
                    member: "x",
                    reach: Reach::Item,
                },
                Segment::Trait,
            ),
            ("no lib package", Form::Lib { package: "", member: "x" }, Segment::Package),
        ];

        for (what, form, segment) in cases {
            assert_eq!(define(&form), Err(FqnError::EmptySegment { segment }), "{what}: define");
            assert_eq!(refer(&form), Err(FqnError::EmptySegment { segment }), "{what}: refer");
        }
    }

    /// A segment carrying the separator would encode to a string that parses
    /// back into a different number of parts than it was built from, so the
    /// encoding would stop being reversible.
    #[test]
    fn a_separator_inside_a_segment_is_an_error_not_an_ambiguous_fqn() {
        let form = Form::Item {
            lang: Language::Rust,
            package: "senseid",
            module: "a·b",
            name: "n",
            reach: Reach::Item,
        };
        let expected = Err(FqnError::SeparatorInSegment {
            segment: Segment::Module,
            value: "a·b".to_string(),
        });
        assert_eq!(define(&form), expected);
        assert_eq!(refer(&form), expected);
    }

    /// Re-encoding what `parse` returned must reproduce the input byte for byte,
    /// for every form in the table.
    #[test]
    fn a_built_fqn_parses_back_into_the_parts_it_was_built_from() {
        for (what, form, expected) in table() {
            let built = define(&form).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            let parsed = parse(built.as_str()).unwrap_or_else(|e| panic!("{what}: {e:?}"));

            let (head, reach) = match parsed.origin {
                Origin::Local { lang, reach } => (lang.as_str(), reach.as_str()),
                Origin::Lib => (LIB, ""),
            };
            let mut segments = vec![head, parsed.package];
            segments.extend(parsed.tail.iter().copied());
            segments.push(reach);
            assert_eq!(join(&segments), expected, "{what}: round trip");
        }
    }

    #[test]
    fn parse_reports_the_parts_a_string_actually_carries() {
        let local = parse("rust·senseid·widget·Widget·new·item").expect("well-formed");
        assert_eq!(local.origin, Origin::Local { lang: Language::Rust, reach: Reach::Item });
        assert_eq!(local.package, "senseid");
        assert_eq!(local.tail, vec!["widget", "Widget", "new"]);

        let lib = parse("lib·tokio·sync::Mutex::new").expect("well-formed");
        assert_eq!(lib.origin, Origin::Lib);
        assert_eq!(lib.package, "tokio");
        assert_eq!(lib.tail, vec!["sync::Mutex::new"]);

        let bare = parse("lib·tokio").expect("a bare crate reference is a whole fqn");
        assert_eq!(bare.origin, Origin::Lib);
        assert_eq!(bare.package, "tokio");
        assert!(bare.tail.is_empty(), "a bare crate has no member, and that is not a failure");
    }

    /// **TWO FORMS THAT USED TO ENCODE ALIKE NOW DO NOT, and `parse` still
    /// recovers no form.**
    ///
    /// Two different things: a crate-root method `Config::load` and a free item
    /// `load` in a module called `Config` were ONE string while an empty module
    /// was dropped, so the two merged onto one node — a wrong merge the grammar
    /// could not see. Occupying the module slot (#231) separates them, and this
    /// test now states that separation rather than recording the collision.
    ///
    /// What has NOT changed is the second half: `parse` reports the segments it
    /// can prove and never a form it would have to guess (R4). A `Member` and an
    /// `Item` of one more segment are still the same length, so no later pass
    /// may be written against a form the string does not carry.
    ///
    /// Mutation that must break this test: drop interior empty segments in
    /// `join`, which puts the collision back.
    #[test]
    fn two_forms_can_encode_alike_so_parse_never_guesses_the_form() {
        let crate_root_method = define(&Form::Member {
            lang: Language::Rust,
            package: "p",
            module: "",
            ty: "Config",
            member: "load",
            reach: Reach::Item,
        })
        .expect("well-formed");
        let item_in_a_module = define(&Form::Item {
            lang: Language::Rust,
            package: "p",
            module: "Config",
            name: "load",
            reach: Reach::Item,
        })
        .expect("well-formed");

        assert_ne!(
            crate_root_method.as_str(),
            item_in_a_module.as_str(),
            "`Config::load` at the root and `load` in a module `Config` are two symbols"
        );
        assert_eq!(crate_root_method.as_str(), "rust·p··Config·load·item");
        assert_eq!(item_in_a_module.as_str(), "rust·p·Config·load·item");
        assert_eq!(
            parse(crate_root_method.as_str()).expect("well-formed").tail,
            vec!["", "Config", "load"],
            "the empty module is a segment of the tail, not an absence"
        );
    }

    #[test]
    fn parse_rejects_a_string_no_builder_here_could_have_produced() {
        for encoded in ["", "rust", "rust·senseid", "rust·senseid·item", "rust··x·item", "lib"]
        {
            assert_eq!(
                parse(encoded),
                Err(FqnError::NotAnFqn { encoded: encoded.to_string() }),
                "`{encoded}` is not a whole fqn"
            );
        }
        // `python` STOOD HERE and had to move: this build reads it now, so the
        // fixture was asserting the opposite of what it claims. The replacement
        // is a language no adapter is planned for, which is what the case needs
        // — a label the registry genuinely cannot answer for.
        assert_eq!(
            parse("cobol·p·x·item"),
            Err(FqnError::UnknownLanguage { found: "cobol".to_string() }),
            "a language this build cannot read is an error, not a silent Rust"
        );
        assert_eq!(
            parse("rust·p·m·x"),
            Err(FqnError::UnknownReach { found: "x".to_string() }),
            "a trailing segment no builder could have written is an error, not a guessed reach"
        );
        assert_eq!(
            parse("rust·p·m·x·ty"),
            Err(FqnError::UnknownReach { found: "ty".to_string() }),
            "`ty` and `val` were the NAMESPACE this segment used to carry; a string still \
             spelling one is a stale identity, not a reach this build can read"
        );
    }

    /// Rust lets a field and a method share a name on one type, and lets a
    /// module and a function share a name in one scope. The fqn is the merge key
    /// (spec §2), so a grammar that cannot tell them apart merges two different
    /// declarations onto one node and every reference to either points at the
    /// wrong one about half the time — a wrong edge, which is worse than a
    /// missing one (R4).
    ///
    /// Both are real collisions in this repo: `WatcherHealth` has a `healthy`
    /// field and a `healthy()` getter, and `sensei-bootstrap` has
    /// `pub mod config;` and `pub fn config()` at its crate root. What keeps
    /// each pair apart has changed, and the two rows now prove different things:
    /// the field is separated by the DOT it is reached through, and the module
    /// by the fact that nothing reaches a module at all. Neither is separated by
    /// a namespace any more, because a path leaf does not state one (§2.1).
    #[test]
    fn two_declarations_that_rust_allows_to_share_a_name_mint_distinct_fqns() {
        let field = define(&Form::Member {
            lang: Language::Rust,
            package: "senseid",
            module: "watcher::root_watcher",
            ty: "WatcherHealth",
            member: "healthy",
            reach: Reach::Field,
        })
        .expect("well-formed");
        let getter = define(&Form::Member {
            lang: Language::Rust,
            package: "senseid",
            module: "watcher::root_watcher",
            ty: "WatcherHealth",
            member: "healthy",
            reach: Reach::Item,
        })
        .expect("well-formed");
        assert_ne!(field, getter, "a field and a same-named method are two symbols, not one");

        let module = define(&Form::Item {
            lang: Language::Rust,
            package: "sensei-bootstrap",
            module: "",
            name: "config",
            reach: Reach::Mod,
        })
        .expect("well-formed");
        let function = define(&Form::Item {
            lang: Language::Rust,
            package: "sensei-bootstrap",
            module: "",
            name: "config",
            reach: Reach::Item,
        })
        .expect("well-formed");
        assert_ne!(module, function, "a module and a same-named fn are two symbols, not one");
    }

    // ── the merge contract, as a property ────────────────────────────────────

    /// Every shape encodes to the segments it was built from, in order.
    ///
    /// THIS TEST USED TO ASSERT THE MERGE CONTRACT AND COULD NOT FAIL. `define`
    /// and `refer` are both `encode(form)`, so it compared a value with itself;
    /// swapping the type and member segments inside `encode` left it green while
    /// four other tests went red. It was written while hunting exactly that
    /// class of defect, which is the whole reason it is worth saying plainly
    /// here rather than quietly deleting it.
    ///
    /// The contract itself is tested at
    /// `the_definition_side_and_the_reference_side_mint_byte_identical_fqns`,
    /// which asserts against LITERAL expected strings and therefore can fail.
    /// What that one does not have is breadth — it is a hand-written table. This
    /// one covers every `Form` against every `Language`, so it is kept, pointed
    /// at a property the encoder can actually break: segment order and count.
    #[test]
    fn every_shape_encodes_to_the_segments_it_was_built_from() {
        for (label, form) in every_shape() {
            let Ok(minted) = define(&form) else { continue };
            let got: Vec<&str> = minted.as_str().split(SEP).collect();
            // What the grammar says the segments ARE, in order, with the empty
            // module dropped the way `encode` drops it.
            let want: Vec<&str> = match &form {
                Form::Item { lang, package, module, name, reach } => {
                    [lang.as_str(), package, module, name, reach.as_str()].into_iter().collect()
                }
                Form::Member { lang, package, module, ty, member, reach } => {
                    [lang.as_str(), package, module, ty, member, reach.as_str()]
                        .into_iter()
                        .collect()
                }
                Form::MemberVariant { lang, package, module, ty, member, condition, reach } => {
                    [lang.as_str(), package, module, ty, condition, member, reach.as_str()]
                        .into_iter()
                        .collect()
                }
                Form::TraitMember { lang, package, module, ty, tr, member, reach } => {
                    [lang.as_str(), package, module, ty, tr, member, reach.as_str()]
                        .into_iter()
                        .collect()
                }
                Form::Lib { package, member } => [LIB, package, member].into_iter().collect(),
            };
            // The SAME rule `join` applies, restated rather than imported, so a
            // change there has to be stated twice before this test agrees with
            // it: a TRAILING empty goes, an interior one stays (#231).
            let want: Vec<&str> = match want.split_last() {
                Some((&"", front)) => front.to_vec(),
                _ => want,
            };
            assert_eq!(got, want, "{label}: {minted} is not the segments it was built from");
        }
    }

    /// What is minted can be read back: the language, the package and the reach
    /// survive the round trip.
    ///
    /// NOT the whole form. `parse` returns `tail` as an undifferentiated list,
    /// so `module=m, name=n` and `ty=m, member=n` read back identically — see
    /// the next test, which measures that rather than wishing it away.
    #[test]
    fn what_is_minted_parses_back_to_the_language_package_and_reach() {
        for (label, form) in every_shape() {
            let Ok(fqn) = define(&form) else { continue };
            let parsed = parse(fqn.as_str())
                .unwrap_or_else(|e| panic!("{label}: {fqn} does not parse: {e:?}"));
            let want_package = match form {
                Form::Lib { package, .. } => package,
                Form::Item { package, .. }
                | Form::Member { package, .. }
                | Form::MemberVariant { package, .. }
                | Form::TraitMember { package, .. } => package,
            };
            assert_eq!(parsed.package, want_package, "{label}: the package did not survive");
            assert!(!parsed.tail.is_empty(), "{label}: {fqn} carries no name");
            match (&form, parsed.origin) {
                (Form::Lib { .. }, Origin::Lib) => {}
                (_, Origin::Local { lang, reach }) => {
                    let want = match form {
                        Form::Item { lang, .. }
                        | Form::Member { lang, .. }
                        | Form::MemberVariant { lang, .. }
                        | Form::TraitMember { lang, .. } => lang,
                        Form::Lib { .. } => unreachable!("Lib matched above"),
                    };
                    assert_eq!(lang, want, "{label}: the language did not survive");
                    assert_eq!(reach, Reach::Item, "{label}: the reach did not survive");
                }
                (f, o) => panic!("{label}: {f:?} came back as {o:?}"),
            }
        }
    }

    /// Two DIFFERENT symbols must not mint one string.
    ///
    /// This is A7 at the grammar level rather than over a corpus: A7 finds
    /// collisions that happened, this finds shapes that CAN collide. Where the
    /// grammar admits one, the pair is listed — a documented collision class is
    /// a thing a reader can weigh, and an undocumented one is a wrong edge
    /// nobody can see.
    #[test]
    fn no_two_shapes_mint_one_string() {
        let mut by_string: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        for (label, form) in every_shape() {
            if let Ok(fqn) = define(&form) {
                by_string.entry(fqn.as_str().to_string()).or_default().push(label);
            }
        }
        let collisions: Vec<(&String, &Vec<String>)> =
            by_string.iter().filter(|(_, who)| who.len() > 1).collect();

        // ZERO, and it was one per language until #231.
        //
        // The class that is now closed: an ITEM in a module named like a type
        // was spelled the same as a MEMBER of that type at the package root,
        // because the module segment and the type segment sat in the same
        // position and nothing marked which was which.
        //
        //     Item   { module: "Ty", name: "thing" }  ->  <lang>·p·Ty·thing·item
        //     Member { module: "",   ty: "Ty", member: "thing" }  ->  the same
        //
        // The note here used to read "recorded rather than fixed: closing it
        // means a marker segment in every fqn this repository has ever written".
        // That is what #231 did, and it cost one segment rather than a new one:
        // the module stopped being dropped, so the empty slot IS the marker. The
        // pair is now `<lang>·p·Ty·thing·item` against `<lang>·p··Ty·thing·item`.
        //
        // Java is the measure of how live this was. Its module is empty for
        // EVERY declaration, so every Java member carried the shape; only Java
        // having no free items outside a class kept the two from meeting.
        //
        // The ratchet stays, now at zero: a new collision class fails loudly
        // instead of joining an unexamined list.
        let known: usize = 0;
        assert_eq!(
            collisions.len(),
            known,
            "the grammar admits {} colliding strings, not the {known} it must \
             (the item-in-a-type-named-module vs member pair was closed by #231):\n{}",
            collisions.len(),
            collisions
                .iter()
                .map(|(s, who)| format!("  {s}\n    {}", who.join("\n    ")))
                .collect::<Vec<_>>()
                .join("\n")
        );
        for (minted, who) in &collisions {
            assert!(
                who.iter().any(|w| w.contains("Item")) && who.iter().any(|w| w.contains("Member")),
                "{minted} is a collision between {who:?}, which is NOT the known \
                 item-versus-member class"
            );
        }
    }
}
