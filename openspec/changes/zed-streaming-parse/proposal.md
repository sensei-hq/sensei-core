# Proposal: zed-streaming-parse

## Why

Core #19 (wave 5, #281): Zed threads over the size cap are
decompressed whole then rejected — the thread is skipped
entirely, so its turns never ingest. Evidence
(`crates/transcript/src/zed.rs`):

- `MAX_THREAD_BYTES = 16MiB` (:32); `load_content` decompresses
  the whole BLOB to a `String` then returns `None` above the cap
  (:117-132).
- The four pure parsers (`extract_tokens` :169, `extract_model`
  :216, `parse_zed_thread` :284, `parse_zed_session` :352) each
  take `&str` and re-parse the full JSON — four whole parses of
  one string per thread even when it is accepted.

Real threads exceed 16MiB (the issue reports >64MB). Rejecting
them is silent data loss for exactly the longest sessions.

## What Changes

- The Zed adapter overrides `parse_file` (the trait's streaming
  seam, `lib.rs:445`) to parse straight from the zstd stream:
  BLOB → `StreamingDecoder` → capped `take` →
  `serde_json::from_reader` into one `Value` → the pure parsers
  over `&Value`. No whole-thread `String`, no size reject.
- The reject cap is replaced by a decompression-bomb guard,
  `STREAM_CAP_BYTES` (256MiB of decompressed JSON): over the
  guard, or malformed, the unit is skipped with a warn — as
  today, but at bomb scale, not thread scale.
- `load_content` (raw-backup path) streams the same way into a
  `String` under the same guard; its trait contract ("None ⇒
  gone or oversized") is unchanged, only the threshold moves.
- Pure functions take `&serde_json::Value` instead of `&str`;
  the trait `parse(&str)` delegates through one `from_str`.
  No external callers exist (verified by grep), so the signature
  change is crate-internal.

## Non-goals

- No trait change: `load_content`/`parse` keep their signatures;
  other adapters untouched.
- No per-message `StreamDeserializer` surgery: one `Value` tree
  per thread is the same memory shape the parsers already build
  (four times over, today). True element-streaming is a later
  optimisation if memory ever bites.
- No change to turn/session semantics: same outputs for threads
  under the old cap (existing fixtures pin this).

## Acceptance

- A thread whose decompressed JSON exceeds 16MiB parses through
  `parse_file` into turns (was: skipped).
- A stream over the bomb guard yields `None`, never a panic or
  an unbounded allocation; malformed zstd/JSON likewise `None`.
- All pre-existing zed parser tests pass against the `&Value`
  signatures; `MAX_THREAD_BYTES` no longer exists.
