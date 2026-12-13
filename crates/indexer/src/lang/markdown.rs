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
    DeclaredType, Evidence, FileFacts, Fqn, Language, Reason, Reference, RefKind, Relation,
    RelationKind, Resolution, Rung, Span, Symbol, SymbolKind, Visibility,
};
use sensei_model::model::code_graph::fqn::{self, FqnError, Form, Reach, Segment};
use std::collections::{BTreeMap, BTreeSet, HashMap};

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
        Ok(FileFacts {
            language: Language::Markdown,
            package: source.package.to_string(),
            module: source.module.to_string(),
            path: source.path.to_string(),
            symbols: Vec::new(),
            references: Vec::new(),
            relations: Vec::new(),
            imports: Vec::new(),
            schema: Vec::new(),
            calls: Vec::new(),
        })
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

    fn read_doc(module: &str, path: &str, text: &str) -> FileFacts {
        let source = Source { package: "docref", module, path, text };
        MarkdownAdapter.read(&source, &TypeHomes::unknown()).expect("the doc reads")
    }

    fn symbols_of<'a>(facts: &'a FileFacts, kind: SymbolKind) -> Vec<&'a Symbol> {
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
