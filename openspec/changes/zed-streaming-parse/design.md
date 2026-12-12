# Design: zed-streaming-parse

## Seams (verified against code 2026-12-12)

- Trait `TranscriptAdapter::parse_file` (`lib.rs:445`): default =
  `load_content` + `parse(&str)`; doc explicitly invites
  streaming overrides (#280 precedent). Zed overrides it; the
  trait does not change.
- Engine also calls `load_content` directly for the raw backup
  (`crates/engine/src/transcript/mod.rs:226-234`, best-effort,
  "units too large to hold whole simply get no backup"). So
  `load_content` must also stop rejecting real threads — it
  streams under the same guard into `String`.
- `decompress_zstd(&[u8]) -> Option<String>` (:150) has exactly
  one caller (`load_content` :123) — replaced, not kept.
- Free parsers have no callers outside `zed.rs` (grep-verified
  across `sensei-core/crates`); signature change is internal.
  Bodies already start with `from_str::<Value>(content)` — the
  `&Value` refactor deletes those lines, nothing else moves.

## Shape

```rust
/// Decompression-bomb guard on one thread's JSON stream. NOT a
/// thread-size policy: real threads exceed the old 16MiB reject
/// by multiples; this bound only stops a corrupt/hostile BLOB
/// from expanding without limit.
const STREAM_CAP_BYTES: u64 = 256 * 1024 * 1024;

/// Parse one thread's JSON Value from a decompressed stream,
/// reading at most `cap` bytes. `None` on malformed JSON or a
/// stream past the cap (truncated read fails the parse).
fn thread_value_from_stream<R: Read>(r: R, cap: u64) -> Option<serde_json::Value> {
    serde_json::from_reader(r.take(cap)).ok()
}
```

Call sites:

- `parse_file` override: BLOB →
  `StreamingDecoder::new(blob)` → `thread_value_from_stream(_, STREAM_CAP_BYTES)` →
  `Some(parse_zed_value(&v))`. Decoder-init failure logs warn,
  returns `None` (mirrors today's `decompress_zstd` logging).
- `load_content`: BLOB → decoder `.take(STREAM_CAP_BYTES)` →
  `read_to_string` → `Some(String)`; failure/over-cap → `None`
  with warn. (Over-cap surfaces as a read that fills the take
  and then JSON-less content — to keep the warn honest, check
  byte count: read up to cap+1 via `take(cap + 1)`, `None` if
  the extra byte exists. Same trick in the value path is
  automatic: truncated JSON fails `from_reader`.)
- Trait `parse(&str)`: `serde_json::from_str(&v)` →
  `parse_zed_value(&v)`; on error, the empty `ParsedTranscript`
  today's graceful paths produce (turns/session/model/tokens
  all empty/None — each parser's current failure mode).

`parse_zed_value(v: &Value) -> ParsedTranscript` composes the
four existing parsers (now `&Value`-taking) exactly as
`parse(&str)` does today (:139-145).

## Tests

Existing `mod tests` (:590) uses `&str` fixtures V2/V3 calling
the free fns. Refactor: a `fn val(s: &str) -> Value` helper in
tests; call sites pass `&val(V3)` etc. Behaviour pinned
unchanged.

New pins (red first):

1. `an_oversized_thread_parses_from_the_stream`: build a JSON
   thread string >16MiB (padding in a user message `Text`),
   feed `thread_value_from_stream(Cursor, STREAM_CAP)` →
   `Some`, and `parse_zed_value` yields the expected turns.
   Pre-fix this test cannot pass: the fn does not exist and
   `load_content` rejects >16MiB.
2. `a_stream_past_the_cap_is_none_not_a_panic`:
   `thread_value_from_stream(cursor_over_cap_plus, small_cap)`
   → `None`. (Cap is a parameter precisely so the test does
   not allocate 256MiB.)
3. Malformed stream → `None` (short garbage input).

A DB-level `parse_file` test (tempfile threads.db + zstd
BLOB) is desirable but needs an encoder in dev-deps
(`ruzstd` encoding feature) — only add if it compiles cleanly;
the reader-level pins plus the thin override carry the seam.
State honestly in the PR if skipped.

## Risks

- `from_reader` on `take(cap)`: serde_json reads incrementally;
  a >cap stream truncates mid-value → parse error → `None`.
  Verified by pin 2's shape (small cap in test).
- Memory: one `Value` tree replaces String + Value×4 parses.
  Strictly less than today for accepted threads.
