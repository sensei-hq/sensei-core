//! Indexer guards over the code-graph model (`sensei_model::model::code_graph`)
//! and the indexer's own sources: the model crate cannot reach the indexer
//! that `guard_sources` and the grammars belong to, so they live here.

use sensei_model::model::code_graph::fqn::*;

/// The needles are assembled rather than written out, because this test
/// lives in one of the files it reads and a literal would match itself.
#[test]
fn no_option_stands_in_for_a_resolution() {
    let banned = [
        format!("Option<{}>", "Fqn"),
        format!("Option<{}>", "Resolution"),
        format!("Option<&{}>", "Fqn"),
    ];
    let mut read = 0;
    for (path, body) in crate::guard_sources() {
        read += 1;
        for needle in &banned {
            assert!(
                !body.contains(needle.as_str()),
                "{path} uses `{needle}`: a miss is Unresolved with a reason, never a None (R2)"
            );
        }
    }
    assert!(read > 0, "the guard read no files, so it would have passed vacuously");
}

/// A derived or hand-written default hands out a value nothing observed,
/// and a caller cannot tell it from one the walk read (R4).
///
/// Matched on the two SPELLINGS that do it rather than on the word, and the
/// difference is not pedantry: a plain substring search for `Default` also
/// matches `ExportDefaultDeclaration`, which is what a JavaScript reader has
/// to call `export default`. A guard that a second language cannot satisfy
/// without renaming that language's keywords is a guard that will be
/// deleted, so it is narrowed to the thing it protects:
///
/// - a DERIVED or hand-written `Default`, which hands out a whole value;
/// - `unwrap_or_default`, which turns a failed read into a zero nobody can
///   tell from a real one.
///
/// Calling `::default()` on a third-party type is neither — an arena
/// allocator is not data the walk claims to have read — and is left alone.
#[test]
fn nothing_defaults_a_value_it_did_not_read() {
    // Assembled, because this file is one of the ones being read and a
    // literal would match itself.
    // BOTH spellings. `unwrap_or_default()` and `unwrap_or("")` are the
    // same act on a `&str`, and the guard matched only the first — so
    // `javascript.rs`'s `text_of` turned an unreadable span into an empty
    // string that went on to NAME a symbol, under a guard written to
    // forbid exactly that.
    let swallowed = format!("unwrap_or_def{}", "ault");
    let empty_string = format!("unwrap_or({}{})", '"', '"');
    let derived = format!("Def{}", "ault");
    let mut read = 0;
    for (path, body) in crate::guard_sources() {
        read += 1;
        let body = crate::outside_tests(&body);
        assert!(
            !body.contains(swallowed.as_str()),
            "{path} uses `{swallowed}`: a failed read turned into a zero is one a caller \
                 cannot tell from a real one (R4)"
        );
        assert!(
            !body.contains(empty_string.as_str()),
            "{path} uses `{empty_string}`: an empty string a failed read produced is one a \
                 caller cannot tell from a name the source actually carried (R4)"
        );
        for line in body.lines() {
            let trimmed = line.trim_start();
            let hands_out_a_whole_value = (trimmed.starts_with("#[derive(")
                || trimmed.starts_with("impl "))
                && line.contains(derived.as_str());
            assert!(
                !hands_out_a_whole_value,
                "{path} derives or implements `{derived}`: a value nothing observed is \
                     fabricated data that a caller cannot tell from one the walk read (R4)\n  {line}"
            );
        }
    }
    assert!(read > 0, "the guard read no files, so it would have passed vacuously");
}

/// Two call sites building an fqn by hand is how the definition and
/// reference sides drift apart, and it is invisible in review because each
/// side looks right on its own. The separator is private to this file so the
/// compiler blocks the easy route; this closes the rest.
#[test]
fn no_fqn_is_built_by_string_formatting_outside_this_file() {
    // The separator, spelled the ways rust source can spell it. The plain
    // character is the accident; the escapes are the evasion.
    let separators = [
        SEPARATOR.to_string(),
        format!("\\u{{{:x}}}", SEPARATOR as u32),
        format!("\\u{{{:X}}}", SEPARATOR as u32),
    ];
    let mut read = 0;
    for (path, body) in crate::guard_sources() {
        if path == "fqn.rs" {
            continue;
        }
        read += 1;
        let body = crate::outside_tests(&body);
        for separator in &separators {
            assert!(
                !body.contains(separator.as_str()),
                "{path} contains the fqn separator as `{separator}`: every fqn is built by \
                     fqn::define or fqn::refer, so the two sides cannot disagree"
            );
        }
        // Unqualified, so importing it under another name does not evade
        // the guard the way `Fqn::from_encoded` alone would. The definition
        // itself is removed first: `facts.rs` DECLARES the constructor, and
        // declaring it is not calling it.
        let calls = body.replace("fn from_encoded", "");
        assert!(
            !calls.contains("from_encoded"),
            "{path} mints an Fqn directly, bypassing the grammar and its checks"
        );
    }
    assert!(read > 0, "the guard read no files, so it would have passed vacuously");
}

/// **ONLY A TRAIT-IMPL MEMBER MAY CARRY TWO CONSECUTIVE TYPE-NAMING
/// SEGMENTS BEFORE ITS NAME.**
///
/// Not a style rule — it is the invariant every reader of this shape keys
/// on, in as many words. `resolve`'s `as_a_use_site_would_mint_it` says "a
/// trait-impl member is the only form with two consecutive type-naming
/// segments before its name, because a module segment is one segment
/// however many `::` it contains and Rust lints modules into snake_case",
/// and `Ladder::module_of_the_member_of` requires the type IMMEDIATELY left
/// of the member. Both answer `None` for anything else. A form that broke
/// this would be silently flattened by the first and misfiled by the second.
///
/// **THE COLLISION THIS EXISTS FOR ACTUALLY HAPPENED**, and a corpus
/// barrier caught it rather than any property here. `Form::MemberVariant`
/// was first encoded `module·ty·member·condition`, which is unambiguous for
/// a gated METHOD (`LogWriter`, `pg`, `cfg:feature=pg`) and ambiguous for a
/// gated ENUM VARIANT: `LogWriter`, `Api`, `cfg:feature=api` puts two
/// leading-case segments in a row and is shape-identical to
/// `Ty·Tr·member`. `as_a_use_site_would_mint_it` duly stripped `Api` and
/// reported the arm as a trait-qualified declaration nothing mints.
///
/// The fix was the ENCODING, not the readers: the condition moved into the
/// QUALIFIER slot, immediately after the type, which is the slot the trait
/// occupies and is semantically the same job — saying WHICH of several
/// same-named members this is. A condition carries `:` and can never be
/// type-naming, so the pattern of the two forms differs in that one
/// position and every existing reader separates them with no new special
/// case.
/// Read POSITIONALLY off the encoded string, because the defect was an
/// ORDERING and a check against the form's fields would pass under either
/// one — a condition is never type-naming wherever it sits. What the
/// readers actually look at is the segment immediately left of the name, so
/// that is what this looks at.
///
/// Scoped to `MemberVariant` rather than applied to every form, because a
/// whole-string version also flags the item-in-a-type-named-module class
/// that `no_two_shapes_mint_one_string` already documents and ratchets:
/// `Member { module: "Ty", ty: "Ty" }` puts two leading-case segments in a
/// row through no fault of this invariant. Conflating them would make this
/// a second, louder copy of that known class and bury the one thing it is
/// for.
#[test]
fn only_a_trait_member_carries_two_type_naming_segments_before_its_name() {
    // The rust grammar's own test, because it is the reader that applies it.
    let names_a_type = crate::lang::rust::GRAMMAR.names_a_type;
    let mut checked = 0;
    for (label, form) in every_shape() {
        if !matches!(form, Form::MemberVariant { .. }) {
            continue;
        }
        let Ok(fqn) = define(&form) else { panic!("{label}: a well-formed arm must encode") };
        let segments: Vec<&str> = fqn.as_str().split(SEPARATOR).collect();
        // lang · package · [module] · ty · qualifier · name · reach
        let qualifier = segments.len().checked_sub(3).expect("an arm has seven segments");
        checked += 1;
        assert!(
            !names_a_type(segments[qualifier]),
            "{label}: {fqn} puts the TYPE-NAMING segment {:?} immediately left of its \
                 name, which is the TraitMember shape — so every decomposer keyed on two \
                 consecutive type-naming segments reads this arm as a trait-qualified member \
                 and strips it",
            segments[qualifier]
        );
    }
    // ANTI-VACUITY: this iterates a shape list, so a renamed variant or a
    // dropped entry would make it read nothing and pass for ever after.
    assert!(checked > 0, "no MemberVariant shape was checked, so this proved nothing");
}
