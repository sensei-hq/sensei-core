//! Reading a markdown document: sections, rationale markers, and the names
//! prose drops in backticks (`docs/spec/indexer/` — the flip that retires the
//! v1 doc processor for `.md`/`.mdx`, #17).
//!
//! A document declares no types. What it declares is STRUCTURE a reader
//! navigates to: the file itself, its headings nested by depth, and the
//! design-rationale markers (NOTE/WHY/HACK/TODO/IMPORTANT) inside it. Those
//! are [`SymbolKind::Doc`], [`SymbolKind::Section`] and
//! [`SymbolKind::Rationale`] symbols — the same kinds the v1 doc writes filed
//! them under, so the graph a reader queries does not change shape.
//!
//! What prose NAMES is a use site of a different species. A backticked
//! `only_once` executes nothing, so it is a [`RefKind::Mentions`] reference —
//! never a call or a read, which would inflate measured call coverage with
//! documentation. The walk cannot place a mention: prose carries no import
//! and no module path, so placement is the writer's, by the same two lookups
//! the v1 doc writes used (the sole definition of a bare name, the module
//! node of a named file). A mention that resolves to nothing stays a named
//! unresolved edge; a file reference that names no indexed file is dropped —
//! a broken link is a fact about the doc, not evidence the file exists.
//!
//! Extraction reuses `doc_indexer`'s public extractors for sections and
//! rationale markers, so the heading and marker rules have one owner. The
//! backtick scan is re-derived here because a reference needs a SPAN and the
//! extractor returns names only; its predicate is the extractor's, copied so
//! the two cannot silently disagree about what a mention is.

use super::{LanguageAdapter, ReadError, Source, TypeHomes};
use crate::resolve::Grammar;
use sensei_model::model::code_graph::facts::{
    DeclaredType, Evidence, FileFacts, Fqn, Language, Reason, RefKind, Reference, Relation,
    RelationKind, Resolution, Rung, Span, Symbol, SymbolKind, Visibility,
};
use sensei_model::model::code_graph::fqn::{self, Form, FqnError, Reach, Segment};
use std::collections::{BTreeSet, HashMap};

/// Markdown, as the registry sees it.
pub struct MarkdownAdapter;

impl LanguageAdapter for MarkdownAdapter {
    fn language(&self) -> Language {
        Language::Markdown
    }

    fn descriptor(&self) -> &'static sensei_model::model::code_graph::adapters::Descriptor {
        &sensei_model::model::code_graph::adapters::MARKDOWN
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn read(&self, source: &Source<'_>, _types: &TypeHomes) -> Result<FileFacts, ReadError> {
        read(source)
    }

    fn file_fqn(&self, package: &str, module: &str, path: &str) -> Result<Fqn, FqnError> {
        file_fqn(package, module, path)
    }

    fn module_path(&self, file: &str, package_root: &str) -> String {
        module_path(file, package_root)
    }

    fn type_segment(&self, raw: &str) -> Result<String, FqnError> {
        type_segment(raw)
    }
}

/// Prose has no qualified names, no imports and no prelude — a bare mention
/// is one segment, and a file reference is a path relative to the doc's own
/// directory (or the repo root), which is what `relative_to_directory` says.
/// Every other field answers with the vacuous value the language states:
/// nothing roots a path here, and no segment names a type.
static GRAMMAR: Grammar = Grammar {
    language: Language::Markdown,
    path_separator: "/",
    module_separator: "/",
    roots: &[],
    relative_depth_prefix: None,
    names_the_binding: None,
    wildcard: None,
    paths_name_packages: false,
    module_segment: segment_stem,
    relative_to_directory: true,
    names_a_type: |_| false,
    prelude: &[],
    plumbing: &[],
};

/// The identity of the file itself, which is the identity of the module it
/// declares — the JS shape: the module path's last segment is the name, the
/// rest is the module, minted at [`Reach::Mod`].
pub fn file_fqn(package: &str, module: &str, _path: &str) -> Result<Fqn, FqnError> {
    let (parent, name) = match module.rsplit_once('/') {
        Some((parent, name)) => (parent, name),
        None => ("", module),
    };
    if name.is_empty() {
        return Err(FqnError::EmptySegment { segment: Segment::Member });
    }
    fqn::define(&Form::Item {
        lang: Language::Markdown,
        package,
        module: parent,
        name,
        reach: Reach::Mod,
    })
}

/// A file's package-relative MODULE PATH, from its path alone: the path
/// relative to the package root with the extension dropped from the last
/// segment and nothing else. A document's identity IS its repo-relative
/// location, which is what a file reference in prose names when the writer
/// resolves it.
pub fn module_path(file: &str, package_root: &str) -> String {
    let segments_of = |path: &str| -> Vec<String> {
        std::path::Path::new(path)
            .components()
            .filter_map(|c| c.as_os_str().to_str())
            .filter(|s| !s.is_empty() && *s != ".")
            .map(str::to_string)
            .collect()
    };
    let root = segments_of(package_root);
    let mut segments = segments_of(file);
    if segments.starts_with(&root) {
        segments.drain(..root.len());
    }
    if let Some(last) = segments.last_mut() {
        *last = segment_stem(last).to_string();
    }
    segments.join("/")
}

/// The module segment a FILE NAME reduces to: its name with the extension
/// dropped. An empty stem (a dotfile like `.md`) is left alone — reducing it
/// to nothing would mint an empty segment.
fn segment_stem(segment: &str) -> &str {
    match segment.rsplit_once('.') {
        Some((stem, _ext)) if !stem.is_empty() => stem,
        _ => segment,
    }
}

/// Parse one document once (R1) and return everything that parse saw.
///
/// The stack below is the v1 doc writes' nesting rule, restated: a heading
/// closes every open heading at its level or deeper, its parent is the
/// heading still open, and the Nth identical sibling path (N > 1) carries a
/// ` #N` suffix that flows to its children — deterministic per document, so
/// a re-index mints the same identities and reconciles instead of
/// duplicating. The FQN slug carries the same disambiguation (`-2`), because
/// two sections with one identity would be one node with whichever content
/// wrote last.
pub fn read(source: &Source<'_>) -> Result<FileFacts, ReadError> {
    let doc_fqn =
        file_fqn(source.package, source.module, source.path).map_err(ReadError::NoFileIdentity)?;
    let mut symbols: Vec<Symbol> = vec![Symbol {
        fqn: doc_fqn.clone(),
        kind: SymbolKind::Doc,
        name: module_name_of(source.module).to_string(),
        span: super::common::whole_file(source.text),
        // A document is not part of any importable surface; mechanical
        // parity with the v1 doc writes, which filed it `is_exported = false`.
        visibility: Visibility::Private,
        docstring: None,
        declared_type: DeclaredType::Unstated,
        params: Vec::new(),
    }];
    let mut relations: Vec<Relation> = Vec::new();

    // (level, name segment, slug segment, fqn) for the open ancestor chain.
    let mut stack: Vec<(u8, String, String, Fqn)> = Vec::new();
    let mut seen_paths: HashMap<String, u32> = HashMap::new();
    for sec in crate::doc_indexer::extract_sections_pub(source.text) {
        while stack.last().is_some_and(|(lvl, _, _, _)| *lvl >= sec.level) {
            stack.pop();
        }
        let parent_fqn =
            stack.last().map(|(_, _, _, f)| f.clone()).unwrap_or_else(|| doc_fqn.clone());
        let base_path = stack
            .iter()
            .map(|(_, seg, _, _)| seg.as_str())
            .chain(std::iter::once(sec.heading.as_str()))
            .collect::<Vec<_>>()
            .join(" > ");
        let occ = {
            let c = seen_paths.entry(base_path.clone()).or_insert(0);
            *c += 1;
            *c
        };
        let (name, segment) = if occ == 1 {
            (base_path, sec.heading.clone())
        } else {
            (format!("{base_path} #{occ}"), format!("{} #{occ}", sec.heading))
        };
        let own_slug = slug(&segment);
        // The heading's own slug is the NAME segment; its ancestors' slugs
        // extend the module, so the identity reads like the nesting does.
        let (module, name_seg) = if stack.is_empty() {
            (source.module.to_string(), own_slug.clone())
        } else {
            let ancestors: Vec<&str> = stack.iter().map(|(_, _, slug, _)| slug.as_str()).collect();
            (format!("{}/{}", source.module, ancestors.join("/")), own_slug.clone())
        };
        let fqn = fqn::define(&Form::Item {
            lang: Language::Markdown,
            package: source.package,
            module: &module,
            name: &name_seg,
            reach: Reach::Item,
        })
        .map_err(ReadError::NoFileIdentity)?;
        // The start column carries the heading LEVEL: a heading line has no
        // meaningful column, and the writer stamps `props.level` from it
        // (the v1 writes' `level` prop the tree reads). The content preview
        // rides the docstring, which the writer stamps as `props.preview`.
        let span = Span {
            start_line: sec.line_start,
            start_col: u32::from(sec.level),
            end_line: sec.line_end,
            end_col: 1,
        };
        symbols.push(Symbol {
            fqn: fqn.clone(),
            kind: SymbolKind::Section,
            name,
            span,
            visibility: Visibility::Private,
            docstring: sec.content_preview,
            declared_type: DeclaredType::Unstated,
            params: Vec::new(),
        });
        relations.push(Relation {
            kind: RelationKind::Contains,
            child: fqn.clone(),
            parent: Resolution::Resolved { fqn: parent_fqn, via: Rung::DeclaredHere },
            at: span,
        });
        stack.push((sec.level, segment, own_slug, fqn));
    }

    for rationale in crate::doc_indexer::extract_rationale_pub(source.text) {
        let span =
            Span { start_line: rationale.line, start_col: 1, end_line: rationale.line, end_col: 1 };
        let fqn = fqn::define(&Form::Item {
            lang: Language::Markdown,
            package: source.package,
            module: source.module,
            name: &format!("rationale-{}-{}", rationale.line, slug(&rationale.text)),
            reach: Reach::Item,
        })
        .map_err(ReadError::NoFileIdentity)?;
        symbols.push(Symbol {
            fqn: fqn.clone(),
            kind: SymbolKind::Rationale,
            name: rationale.text,
            span,
            visibility: Visibility::Private,
            // The marker rides the docstring; the writer stamps it as
            // `props.marker`.
            docstring: Some(rationale.marker),
            declared_type: DeclaredType::Unstated,
            params: Vec::new(),
        });
        relations.push(Relation {
            kind: RelationKind::Contains,
            child: fqn,
            parent: Resolution::Resolved { fqn: doc_fqn.clone(), via: Rung::DeclaredHere },
            at: span,
        });
    }

    let references = mentions(source, &doc_fqn);

    Ok(FileFacts {
        language: Language::Markdown,
        package: source.package.to_string(),
        module: source.module.to_string(),
        path: source.path.to_string(),
        symbols,
        references,
        relations,
        imports: Vec::new(),
        schema: Vec::new(),
        calls: Vec::new(),
    })
}

/// The last segment of a module path — the name a file's own symbol carries,
/// as every other adapter's file symbol does.
fn module_name_of(module: &str) -> &str {
    match module.rsplit_once('/') {
        Some((_, name)) => name,
        None => module,
    }
}

/// A heading segment reduced to an FQN-safe slug: lowercase alphanumerics
/// and `-`/`_`, runs of anything else collapsed to one `-`, capped so a
/// pathological heading cannot mint an unbounded identity. An all-punctuation
/// heading slugs to `section` — distinct headings at distinct paths still
/// mint distinct identities through their ancestors and occurrence suffixes.
fn slug(text: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true; // trims leading punctuation too
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch.to_ascii_lowercase());
            last_dash = ch == '-';
            if out.len() >= 48 {
                break;
            }
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() { "section".to_string() } else { out }
}

/// Every mention the prose makes: backticked names, backticked paths and
/// markdown link targets. One reference per distinct name (the v1 writes
/// emitted one edge per mentioned name, however often repeated).
fn mentions(source: &Source<'_>, doc_fqn: &Fqn) -> Vec<Reference> {
    let mut out: Vec<Reference> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut push = |name: &str, at: Span, reach: Reach, out: &mut Vec<Reference>| {
        if seen.insert(name.to_string()) {
            out.push(Reference {
                from: doc_fqn.clone(),
                kind: RefKind::Mentions,
                at,
                target: Resolution::Unresolved {
                    // Prose carries no import, so the ladder has nothing to
                    // climb: the walk states the miss and the writer settles
                    // it (sole definition / module node) at persist time.
                    reason: Reason::NoImportInScope,
                    evidence: Evidence {
                        name: name.to_string(),
                        node_kind: "mention".to_string(),
                        reach,
                        saw: Vec::new(),
                    },
                },
            });
        }
    };

    let line_starts = line_start_offsets(source.text);
    let span_at = |offset: usize, len: usize| -> Span {
        let line = line_starts.partition_point(|&s| s <= offset);
        let start = line_starts[line - 1];
        let col = source.text[start..offset].chars().count() as u32 + 1;
        let end_col =
            col + source.text[offset..(offset + len).min(source.text.len())].chars().count() as u32;
        Span { start_line: line as u32, start_col: col, end_line: line as u32, end_col }
    };

    // Backtick segments: the odd ones are code spans — the extractor's rule,
    // kept so the two readers cannot disagree about what prose names.
    let mut offset = 0usize;
    for (i, segment) in source.text.split('`').enumerate() {
        let seg_offset = offset;
        offset += segment.len() + 1;
        if i % 2 == 0 {
            continue;
        }
        let trimmed = segment.trim();
        let lead = segment.len() - segment.trim_start().len();
        let at = span_at(seg_offset + lead, trimmed.len());
        if is_mention_name(trimmed) {
            push(trimmed, at, Reach::Item, &mut out);
        } else if is_path_candidate(trimmed) {
            for name in target_candidates(trimmed, source.path) {
                push(&name, at, Reach::Mod, &mut out);
            }
        }
    }

    // Markdown link targets: `[text](target)`.
    for (line_no, line) in source.text.lines().enumerate() {
        let mut rest = line;
        let mut base = 0usize;
        while let Some(start) = rest.find("](") {
            let after = &rest[start + 2..];
            let Some(end) = after.find(')') else { break };
            let raw = &after[..end];
            let at = Span {
                start_line: (line_no + 1) as u32,
                start_col: (base + start + 3) as u32,
                end_line: (line_no + 1) as u32,
                end_col: (base + start + 3 + raw.len()) as u32,
            };
            for name in target_candidates(raw, source.path) {
                push(&name, at, Reach::Mod, &mut out);
            }
            base += start + 2 + end;
            rest = &after[end..];
        }
    }

    out
}

/// The extractor's mention predicate, verbatim: a leading digit is rejected
/// because no identifier in any indexed language starts with one, which is
/// what kept 4,342 live edges targeting things like `429` out of the graph.
fn is_mention_name(trimmed: &str) -> bool {
    !trimmed.contains('/')
        && !trimmed.contains(' ')
        && !trimmed.contains('.')
        && trimmed.len() > 1
        && trimmed.len() < 50
        && !trimmed.starts_with(|c: char| c.is_ascii_digit())
        && trimmed.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// A backticked path candidate — the doc-links rule: a slash, no spaces,
/// bounded length.
fn is_path_candidate(trimmed: &str) -> bool {
    trimmed.contains('/') && !trimmed.contains(' ') && trimmed.len() < 200
}

/// The repo-relative names a raw link target can mean, in the order the v1
/// resolution tried them: an explicit `./`/`../` target is relative to the
/// doc's directory only; a bare target is tried at the repo root and then
/// beside the doc. External URLs stay named as written. Absolute targets and
/// root escapes mean nothing and drop. Lexical only — existence is the
/// writer's lookup.
fn target_candidates(raw: &str, doc_path: &str) -> Vec<String> {
    let target = match raw.split('#').next() {
        Some(target) => target.trim(),
        None => return Vec::new(),
    };
    if target.is_empty() || target.contains(' ') || target.len() >= 200 {
        return Vec::new();
    }
    if target.starts_with("http://")
        || target.starts_with("https://")
        || target.starts_with("mailto:")
        || target.starts_with("ftp://")
    {
        return vec![target.to_string()];
    }
    if target.starts_with('/') {
        return Vec::new();
    }
    let doc_dir: Vec<&str> = match doc_path.rsplit_once('/') {
        Some((dir, _)) => dir.split('/').filter(|s| !s.is_empty()).collect(),
        None => Vec::new(),
    };
    let resolve = |base: &[&str], target: &str| -> Option<String> {
        let mut segments: Vec<&str> = base.to_vec();
        for seg in target.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    segments.pop()?;
                }
                other => segments.push(other),
            }
        }
        if segments.is_empty() { None } else { Some(segments.join("/")) }
    };
    if target.starts_with("./") || target.starts_with("../") || target == "." || target == ".." {
        return resolve(&doc_dir, target).into_iter().collect();
    }
    let mut out = Vec::new();
    if let Some(root) = resolve(&[], target) {
        out.push(root);
    }
    if let Some(sibling) = resolve(&doc_dir, target)
        && !out.contains(&sibling)
    {
        out.push(sibling);
    }
    out
}

fn line_start_offsets(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            starts.push(i + 1);
        }
    }
    starts
}

/// Prose names no types; the segment is the trimmed text, and an empty one
/// names nothing.
fn type_segment(raw: &str) -> Result<String, FqnError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FqnError::EmptySegment { segment: Segment::Member });
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sensei_model::model::code_graph::facts::Visibility;
    use std::collections::BTreeMap;

    fn read_doc(module: &str, path: &str, text: &str) -> FileFacts {
        let source = Source { package: "docref", module, path, text };
        MarkdownAdapter.read(&source, &TypeHomes::unknown()).expect("the doc reads")
    }

    fn symbols_of(facts: &FileFacts, kind: SymbolKind) -> Vec<&Symbol> {
        facts.symbols.iter().filter(|s| s.kind == kind).collect()
    }

    #[test]
    fn the_file_declares_itself_as_a_doc() {
        let facts = read_doc("docs/design", "docs/design.md", "# Design\n\nIntro.\n");
        assert_eq!(facts.language, Language::Markdown);
        let docs = symbols_of(&facts, SymbolKind::Doc);
        assert_eq!(docs.len(), 1, "one doc symbol per file");
        assert_eq!(docs[0].name, "design");
        assert_eq!(docs[0].span.start_line, 1);
        assert_eq!(docs[0].visibility, Visibility::Private);
    }

    #[test]
    fn headings_become_nested_sections_with_joined_names() {
        let text = "# Design\n\nIntro.\n\n## Auth\n\nAuth overview.\n\n### Refresh\n\nToken refresh.\n\n## Storage\n\nStorage overview.\n";
        let facts = read_doc("docs/design", "docs/design.md", text);
        let sections = symbols_of(&facts, SymbolKind::Section);
        let names: Vec<&str> = sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Design", "Design > Auth", "Design > Auth > Refresh", "Design > Storage"]
        );

        let doc = symbols_of(&facts, SymbolKind::Doc)[0].fqn.clone();
        let by_name: BTreeMap<&str, &Fqn> =
            sections.iter().map(|s| (s.name.as_str(), &s.fqn)).collect();
        let parent_of = |child: &Fqn| -> Fqn {
            let rel = facts
                .relations
                .iter()
                .find(|r| r.kind == RelationKind::Contains && &r.child == child)
                .expect("every section has a container");
            match &rel.parent {
                Resolution::Resolved { fqn, .. } => fqn.clone(),
                other => panic!("a section's parent is resolved: {other:?}"),
            }
        };
        assert_eq!(parent_of(by_name["Design"]), doc, "the H1 nests under the doc");
        assert_eq!(parent_of(by_name["Design > Auth"]), *by_name["Design"]);
        assert_eq!(parent_of(by_name["Design > Auth > Refresh"]), *by_name["Design > Auth"]);
        // Identity is the heading path, not the line: the fqn carries no line.
        assert_eq!(facts.symbols[0].span.start_line, 1);
    }

    #[test]
    fn duplicate_sibling_headings_get_distinct_identities() {
        let text = "# FAQ\n\n## Setup\n\nFirst setup.\n\n### Step\n\nA.\n\n## Setup\n\nSecond setup.\n\n### Step\n\nB.\n";
        let facts = read_doc("docs/faq", "docs/faq.md", text);
        let sections = symbols_of(&facts, SymbolKind::Section);
        let names: Vec<&str> = sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "FAQ",
                "FAQ > Setup",
                "FAQ > Setup > Step",
                "FAQ > Setup #2",
                "FAQ > Setup #2 > Step",
            ]
        );
        let fqns: BTreeSet<&str> = sections.iter().map(|s| s.fqn.as_str()).collect();
        assert_eq!(fqns.len(), 5, "every section identity is distinct");
    }

    #[test]
    fn rationale_markers_become_rationale_symbols_on_the_doc() {
        let text = "# Plan\n\nSome design text.\n\n<!-- TODO: wire the retry path -->\n\nMore text noting nothing.\n";
        let facts = read_doc("docs/plan", "docs/plan.md", text);
        let rationales = symbols_of(&facts, SymbolKind::Rationale);
        assert_eq!(rationales.len(), 1, "one rationale (lowercase prose must not match)");
        assert!(rationales[0].name.starts_with("TODO"), "text keeps the marker");
        assert_eq!(rationales[0].docstring.as_deref(), Some("TODO"));
        assert_eq!(rationales[0].span.start_line, 5);
        let doc = symbols_of(&facts, SymbolKind::Doc)[0].fqn.clone();
        let rel = facts
            .relations
            .iter()
            .find(|r| r.child == rationales[0].fqn)
            .expect("the rationale is contained");
        assert!(matches!(&rel.parent, Resolution::Resolved { fqn, .. } if *fqn == doc));
    }

    #[test]
    fn backtick_names_become_mentions_from_the_doc() {
        let text = "# Doc\n\nSee `only_once` for `twice`, and `only_once` again.\n";
        let facts = read_doc("README", "README.md", text);
        let doc = symbols_of(&facts, SymbolKind::Doc)[0].fqn.clone();
        let mentions: Vec<&Reference> =
            facts.references.iter().filter(|r| r.kind == RefKind::Mentions).collect();
        let names: BTreeSet<&str> = mentions
            .iter()
            .map(|r| match &r.target {
                Resolution::Unresolved { evidence, .. } => evidence.name.as_str(),
                other => panic!("a mention the walk emits is unresolved: {other:?}"),
            })
            .collect();
        assert_eq!(names, BTreeSet::from(["only_once", "twice"]));
        assert!(mentions.iter().all(|r| r.from == doc), "mentions hang off the doc");
        assert!(mentions.iter().all(|r| r.at.start_line == 3), "the span is the backtick site");
    }

    #[test]
    fn file_references_and_links_become_mentions() {
        let text = "# Doc\n\nSee `src/lib.rs` and [the lib](src/lib.rs) and [the site](https://example.com/x).\n";
        let facts = read_doc("README", "README.md", text);
        let names: BTreeSet<String> = facts
            .references
            .iter()
            .filter(|r| r.kind == RefKind::Mentions)
            .map(|r| match &r.target {
                Resolution::Unresolved { evidence, .. } => evidence.name.clone(),
                other => panic!("a mention the walk emits is unresolved: {other:?}"),
            })
            .collect();
        assert!(names.contains("src/lib.rs"), "the backticked path: {names:?}");
        assert!(names.contains("https://example.com/x"), "the external stays named: {names:?}");
    }

    #[test]
    fn frontmatter_does_not_become_a_heading() {
        let text = "---\ntitle: Plan\nstatus: draft\n---\n\n# Plan\n\nBody.\n";
        let facts = read_doc("docs/plan", "docs/plan.md", text);
        let sections = symbols_of(&facts, SymbolKind::Section);
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].name, "Plan");
    }

    #[test]
    fn module_path_drops_only_the_extension() {
        let adapter = MarkdownAdapter;
        assert_eq!(adapter.module_path("docs/design.md", "."), "docs/design");
        assert_eq!(adapter.module_path("README.mdx", "."), "README");
        assert_eq!(adapter.module_path("/repo/docs/design.md", "/repo"), "docs/design");
    }

    #[test]
    fn file_fqn_is_the_doc_identity() {
        let fqn = file_fqn("docref", "docs/design", "docs/design.md").expect("the fqn mints");
        assert!(fqn.as_str().ends_with("·mod"), "reach Mod: {}", fqn.as_str());
        assert!(fqn.as_str().contains("markdown·docref·docs·design"), "{}", fqn.as_str());
        assert_eq!(
            file_fqn("docref", "", "README.md"),
            Err(FqnError::EmptySegment { segment: Segment::Member })
        );
    }
}
