# markdown-adapter

**WHEN** a `.md`/`.mdx` file is scanned, **THEN** the v2
markdown adapter emits a `Doc` file symbol, nested `Section`
symbols named by joined heading path, `Rationale` symbols for
NOTE/WHY/HACK/TODO/IMPORTANT markers, and `Mentions`
references for backtick code mentions and file references —
an unplaced mention stays unresolved (drift), never dropped.
**WHEN** the language flips to production, **THEN** markdown
files persist as `doc`/`section`/`rationale` nodes with the
same parent chains and joined names the v1 doc processor
wrote (existing parity tests unchanged), and rst/adoc/txt
keep their v1 path.
