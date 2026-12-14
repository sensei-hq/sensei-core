# zed-transcript-streaming

**WHEN** a Zed thread's decompressed JSON exceeds 16MiB,
**THEN** `parse_file` returns its parsed turns, model and
tokens — the thread is ingested, not skipped.
**WHEN** a thread BLOB decompresses past the bomb guard
(256MiB) or is malformed zstd/JSON, **THEN** the adapter
returns `None` (logged), never panicking and never allocating
without bound.
**WHEN** `load_content` is asked for a thread the old cap
rejected, **THEN** it returns the JSON text (backup path) up
to the same guard.
Threads under the old cap parse identically to before.
