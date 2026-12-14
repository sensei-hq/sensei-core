# Tasks: zed-streaming-parse

Baselines (2026-12-12): zed + transcript tests green today;
threads >16MiB skipped by `load_content`. Zero-errors: red
pins first, then green; gates before release.

## 1. Red

- [ ] 1.1 zed.rs tests: oversized (>16MiB) JSON parses via the
  new stream entry; over-cap stream → `None`; garbage → `None`.
  Run `cargo test -p sensei-transcript zed` → red.

## 2. Green

- [ ] 2.1 Replace `MAX_THREAD_BYTES` + `decompress_zstd` with
  `STREAM_CAP_BYTES` + `thread_value_from_stream(read, cap)`;
  `load_content` streams under the guard (cap+1 check).
- [ ] 2.2 Override `parse_file`: decoder → value →
  `parse_zed_value`. Pure fns take `&Value`; trait `parse(&str)`
  delegates. Update existing tests to `&Value` fixtures.
  Run 1.1 + full transcript suite green.

## 3. Gates, release

- [ ] 3.1 `make test-fast` + `cargo test -p sensei-transcript`
  + indexer untouched; clippy/fmt clean.
- [ ] 3.2 `make release-core v=patch` after sensei green;
  close core #19 (sensei #42 rides the sensei patch).
