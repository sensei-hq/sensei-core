# Proposal: markdown-adapter-flip

## Why

Core #17 (wave 3, #292), decided 2026-10-20: a markdown
LanguageAdapter for indexer v2 emitting `doc` nodes (with
sections) and code mentions as references on the v2 graph; an
unplaced mention is drift. Today `.md`/`.mdx` are served only by
the v1 doc processor (`processors/router.rs` doc arm →
`processors/doc.rs` → D3 section/rationale writes in
`handlers/process.rs`). Markdown never enters the v2 graph, so
doc→code mentions cannot resolve or drift-detect.

The codebase has one migration doctrine for exactly this
(`handlers/process.rs:432`): land the adapter, add the language
to `PRODUCTION_LANGUAGES` (`lang/mod.rs:491`), and the file
flips — production languages never fall through to v1. Rust and
TypeScript already flipped this way.

## What Changes

- **Model**: `Language::Markdown`; `SymbolKind::{Doc, Section,
  Rationale}` (DB `node_kind` already has `doc`/`section`/
  `rationale`); `RefKind::Mentions`. Exhaustive-match fallout
  is compiler-enumerated in core (and in sensei at pin time).
- **Adapter** `lang/markdown.rs`, reusing the existing
  `doc_indexer` extractors (no new parsing logic):
  - file symbol: `Doc` (file-module pattern, whole-file span);
  - sections: `extract_sections_pub` → nested `Section` symbols
    parented by heading depth; node NAME is the D3-joined path
    (`Design > Auth > Refresh`) for consumer parity;
  - rationales: `extract_rationale_pub` → `Rationale` symbols
    parented to the file;
  - mentions: `extract_fn_mentions` → `Mentions` references;
    file refs → `Mentions` references by path; external refs
    stay unresolved-by-name (as v1 keeps them).
- **Registry/router**: Descriptor `markdown` for `.md`/`.mdx`;
  `PRODUCTION_LANGUAGES += Markdown`; router doc arm loses
  `md`/`mdx` (rst/adoc/txt stay v1 — no adapter decided for
  them).
- **Persist**: `node_kind_label`/`symbol_kind_label`/
  `node_kind_holds` gain Doc→`doc`, Section→`section`,
  Rationale→`rationale` arms.

## Non-goals

- `doc_type` classification carriage: no consumer reads it
  (grep-verified across sensei crates + app, 2026-12-12). The
  adapter does not emit it; if a consumer appears, it files
  its own issue.
- MDX component extraction: MDX is read as markdown text, the
  same as v1 did.
- rst/adoc/txt flip (no decision exists).

## Acceptance

- Existing doc parity tests in `handlers/process.rs`
  (section counts, nesting names like `Design > Auth >
  Refresh`, rationale nodes) pass through the v2 path.
- Adapter unit tests: section nesting, mentions, rationales,
  frontmatter-bearing files.
- Indexer + engine suites green; sensei compiles on the pin
  (exhaustive-match fallout fixed there if any).
