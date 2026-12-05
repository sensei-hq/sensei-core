#!/usr/bin/env bash
# Coverage for sensei-engine's PURE (DB-free) modules.
#
# Most of sensei-engine's suite needs a live `sensei_test` Postgres. But a large
# share of the crate is pure logic with NO DB dependency — language parsers,
# config adapters, assistant transcript parsing, ranking/classifiers/plan-graph.
# Those modules' tests run WITHOUT a database, so CI can measure them.
# (Moved here from the sensei repo, where it ran as senseid-pure-coverage.sh
# until the 2026-12-04 split took sensei-engine into this repository.)
#
# We select the pure modules' tests explicitly (so the run is green — no DB test
# is invoked), emit an lcov, then keep ONLY the pure modules' source files in the
# report. Adding a NEW pure module? Add it to PURE_MODULES below. The list is an
# allowlist: anything not listed is simply not measured here (never a DB file
# uploaded at 0%).
#
# THE COLLISION THIS SCRIPT USED TO HAVE. A libtest filter is a SUBSTRING match
# on the whole test path, not a root-module match. So `libraries::` also selected
# `tasks::handlers::libraries::…` and `planner::` also selected
# `tasks::handlers::metrics::planner::…` — 33 tests that are not pure, 7 of which
# need Postgres and failed the job outright with "pool timed out". The comment
# here used to assert that `<module>::` "selects that root module's tests only".
# It does not, and that sentence was the bug.
#
# The fix is the SKIPS list below rather than a narrower filter, because the
# obvious narrowing does not work: skipping `::<m>::` (the module name appearing
# non-initially) looks like the right anchor and silently drops 30 genuinely
# pure tests, since `config` is BOTH a pure root module AND a real submodule of
# `adapters`. Skipping the colliding NON-PURE roots is exact — verified against
# the full 3,354-test listing: 0 pure tests lost, 0 collisions missed, 772 pure
# tests selected.
#
# Usage: scripts/engine-pure-coverage.sh <output-lcov-path>
#        scripts/engine-pure-coverage.sh --test-only
# `--test-only` runs the same selection, with the same guards, as a plain
# `cargo test` and writes no lcov: a Windows CI job (#505), where GitHub's
# runners cannot start the Postgres service container. PYTHON overrides the
# interpreter (Windows runners ship `python`, not `python3`).
set -euo pipefail

PY="${PYTHON:-python3}"
TEST_ONLY=0
if [ "${1:-}" = "--test-only" ]; then TEST_ONLY=1; shift; fi
OUT="${1:-engine-pure.lcov}"
RAW="$(mktemp)"

# Pure, DB-free sensei-engine modules (verified: their tests run with no Postgres).
# Directory modules and single-file modules are treated the same for selection;
# the SF allowlist below distinguishes `mod/` from `mod.rs`.
# `adapters`, `libraries` (sensei-indexer) and `languages`, `classifiers`, `ir`
# (sensei-model) left senseid in architecture step 8; their crates measure them.
PURE_MODULES=(
  assistants installer config
  agent_spawn git_identity maturity memory_slot model_insight
  model_provision observatory_home pattern_effectiveness plan_graph planner
  playbook project_overview ranking resolution review run_limits secret_scan
  stance verdicts
)

# Non-pure roots whose nested modules share a name with a pure module, so a
# substring filter reaches them. Skipped by root, which cannot touch a pure test
# (a pure test's path STARTS with a pure module, and neither of these is one).
# The post-run guard below is what catches a third one appearing.
SKIP_ROOTS=(api tasks)

# cargo test filters: `<module>::` is a SUBSTRING match, so it selects that root
# module's tests AND anything nested anywhere that happens to share the name.
# The SKIP_ROOTS above remove the latter.
FILTERS=()
for m in "${PURE_MODULES[@]}"; do FILTERS+=("${m}::"); done
for r in "${SKIP_ROOTS[@]}"; do FILTERS+=(--skip "${r}::"); done

# GUARD (static): a pure module's own source must not open a test database. The
# post-run guard below only checks a test's ROOT module, so a Postgres test
# written inside a pure module (e.g. `assistants::tests::…`) passes it and then
# fails the run with "Connection refused". Such tests belong in
# `crates/store/src/pg_store/tests/`. An `#[ignore]`d test is exempt: the filters never
# run it.
"$PY" - "crates/engine/src" "${PURE_MODULES[@]}" <<'PY'
import os, re, sys
src, mods = sys.argv[1], sys.argv[2:]
opens_db = re.compile(r'\b(?:test_store|connect_test)\s*\(')
fn_re = re.compile(r'^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+(\w+)')
files = []
for m in mods:
    if os.path.isfile(f"{src}/{m}.rs"):
        files.append(f"{src}/{m}.rs")
    for root, _, names in os.walk(f"{src}/{m}"):
        files += [os.path.join(root, n) for n in names if n.endswith('.rs')]
bad = []
for path in sorted(files):
    lines = open(path, errors='replace').read().splitlines()
    for i, line in enumerate(lines):
        if not opens_db.search(line):
            continue
        j = i
        while j >= 0 and not fn_re.match(lines[j]):
            j -= 1
        attrs = []
        k = j - 1
        while k >= 0 and lines[k].strip().startswith(('#[', '///', '//')):
            attrs.append(lines[k]); k -= 1
        if any('#[ignore' in a for a in attrs):
            continue
        name = fn_re.match(lines[j]).group(1) if j >= 0 else '?'
        bad.append(f"{path}:{i + 1} ({name})")
if bad:
    print(f"\nengine-pure-coverage: {len(bad)} test(s) in a PURE module open a "
          f"database — move them to crates/store/src/pg_store/tests/:", file=sys.stderr)
    for b in bad:
        print(f"    {b}", file=sys.stderr)
    sys.exit(1)
PY

echo "engine-pure-coverage: running DB-free module tests (${#PURE_MODULES[@]} modules)…"
RUN_LOG="$(mktemp)"
if [ "$TEST_ONLY" = 1 ]; then
  cargo test -p sensei-engine --lib --no-fail-fast -- "${FILTERS[@]}" 2>&1 | tee "$RUN_LOG"
else
  cargo llvm-cov -p sensei-engine --lib --no-fail-fast --lcov --output-path "$RAW" \
    -- "${FILTERS[@]}" 2>&1 | tee "$RUN_LOG"
fi

# GUARD: every test that actually ran must have a pure root module. Without this
# a new DB module nested under a new root re-introduces the collision silently —
# and it only announces itself if it happens to need Postgres. Assert the
# property instead of relying on the symptom.
"$PY" - "$RUN_LOG" "${PURE_MODULES[@]}" <<'PY'
import re, sys
log, mods = sys.argv[1], set(sys.argv[2:])
ran = re.findall(r'^test ([\w:]+) \.\.\.', open(log, errors='replace').read(), re.M)
impure = sorted({t for t in ran if t.split('::')[0] not in mods})
if impure:
    print(f"\nengine-pure-coverage: {len(impure)} NON-PURE test(s) ran — the "
          f"filters reached outside the allowlist:", file=sys.stderr)
    for t in impure[:20]:
        print(f"    {t}", file=sys.stderr)
    print("Add that test's ROOT module to SKIP_ROOTS in this script.", file=sys.stderr)
    sys.exit(1)
print(f"engine-pure-coverage: {len(ran)} tests ran, all with a pure root module.",
      file=sys.stderr)
PY
rm -f "$RUN_LOG"

if [ "$TEST_ONLY" = 1 ]; then rm -f "$RAW"; exit 0; fi

# Keep only records whose SF is one of the pure modules (dir `src/<m>/` or file
# `src/<m>.rs`). Everything else — DB-touching code that wasn't exercised — is
# dropped so it can't drag the number down at 0%.
"$PY" - "$RAW" "$OUT" "${PURE_MODULES[@]}" <<'PY'
import re, sys
raw, out = sys.argv[1], sys.argv[2]
mods = sys.argv[3:]
alt = '|'.join(map(re.escape, mods))
keep_re = re.compile(rf'/engine/src/(?:{alt})(?:/|\.rs$)')
rec, keep, kept = [], False, 0
with open(raw) as f, open(out, 'w') as w:
    for line in f:
        if line.startswith('SF:'):
            keep = bool(keep_re.search('/' + line[3:].strip()))
            rec = [line] if keep else []
        elif keep:
            rec.append(line)
            if line.startswith('end_of_record'):
                w.writelines(rec); kept += 1; keep = False; rec = []
print(f"engine-pure-coverage: kept {kept} pure source files -> {out}", file=sys.stderr)
PY

rm -f "$RAW"
