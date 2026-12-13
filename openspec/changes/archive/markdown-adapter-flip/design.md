# Design: markdown-adapter-flip

## Dispatch (verified)

`handlers/process.rs:460` checks
`production_adapter_for_ext(".{ext}")` before the v1 router;
production languages never fall through. `.md` today reaches
`processors/router.rs` doc arm (`md|mdx|rst|adoc|txt`) →
`doc.rs` → D3 writes in `process.rs:948+` (sections as nested
`section` nodes named by joined heading path, rationales as
`rationale` nodes parented to the file node).

## Adapter (`lang/markdown.rs`)

Mirror `svelte.rs` structure: `Descriptor` + `Grammar` +
`read()` over file text. No tree-sitter grammar exists for
markdown in the registry today; other text adapters
(common helpers) show the shape — Descriptor/grammar fields
minimal (no prelude/plumbing; relative paths are repo-relative
file refs, not module resolution).

Facts emitted (all reuse `doc_indexer` pub extractors):

| Extractor | Facts |
|---|---|
| file itself | `Doc` symbol (file-module FQN via common pattern, whole-file span, name = module name) |
| `extract_sections_pub` | `Section` symbols, parented by heading depth; name = D3 joined path (`Design > Auth`) |
| `extract_rationale_pub` | `Rationale` symbols parented to the file symbol |
| `extract_fn_mentions` | `Mentions` references from file symbol (evidence: backtick span) |
| `extract_file_refs` | `Mentions` references targeting file path (resolved by placement as doc targets) |
| external URLs | unresolved `Mentions` references kept by name (v1 `external_refs` parity: kept, not dropped) |

Section FQN: nested forms (`Form::Member` chain per depth
level) with the joined-path NAME on the symbol (D3 parity is
about node `name`, which comes from `Symbol.name`). If the FQN
builder rejects joined names as segments, name stays joined
and FQN segments are slugs — decide at implementation against
builder validation; node name parity is the pin.

Frontmatter: `parse_frontmatter_pub` is available; title/doc
classification have no known consumer (see proposal) — the
adapter ignores frontmatter beyond what extractors already
skip. If parity tests demand title anywhere, revisit.

## Model + persist additions

- `Language::Markdown` (+ `all()` list, `from_label`/`as_str`
  matches — compiler-enumerated).
- `SymbolKind::{Doc, Section, Rationale}` + label matches.
- `RefKind::Mentions` + label matches (persist edge-kind map).
- `persist.rs`: `node_kind_label` (+holds inverse) arms:
  Doc→`doc`, Section→`section`, Rationale→`rationale`;
  `symbol_kind_label` arms likewise. DB enum already carries
  all three words (D3 writes them today as strings).

## Flip

1. Registry: `Descriptor("markdown", [".md", ".mdx"])` in
   `all_adapters()`; `PRODUCTION_LANGUAGES += Markdown`.
2. Router: doc arm becomes `rst|adoc|txt` (md/mdx unreachable:
   production check first). `doc.rs` processor stays for the
   remaining arms.
3. Sensei pin: exhaustive-match fallout on the three new
   SymbolKind variants + Language + RefKind enumerated by the
   sensei compiler; fix at pin time (expected small).

## Parity pins (existing tests are the contract)

`handlers/process.rs` doc tests assert through `process_file`:
section node counts, nested joined names
(`Design > Auth > Refresh`), rationale nodes, parent chains
(file→section). They pass today via v1; after the flip they
must pass via v2 UNCHANGED. That is the acceptance gate — no
new parity harness needed.

Adapter-internal tests (new): section nesting order/names,
mention references with spans, rationale parenting,
frontmatter file doesn't break extraction.

## Risks

- FQN segment validation on joined section names (mitigation
  above).
- `classify_unscannable` bounds (#178) apply before dispatch;
  markdown unaffected (already scannable via v1).
- Sensei exhaustive fallout size unknown until pin compile —
  budgeted in the sensei green step.
