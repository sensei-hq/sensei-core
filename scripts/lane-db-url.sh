#!/usr/bin/env bash
#
# The test-template database for THIS checkout: a branch-derived
# `sensei_test_<lane>` (the same lane `run.sh` derives), so parallel lanes
# stamp and clone their own template instead of fighting over one shared
# `sensei_test`. The Rust suite (`test_db`) and `make test-template` both
# default to this; an explicit TEST_DATABASE_URL still wins everywhere.
#
#   scripts/lane-db-url.sh           the template URL for this checkout
#   scripts/lane-db-url.sh --dbname  just the database name
#
# Outside git (detached HEAD, bare dir, no git): the shared `sensei_test`,
# exit 0 — today's behavior, unchanged for those flows. The name never
# fails: the fingerprint check, not the name, guards a stale template.
#
# Two checkouts on the SAME branch share one lane database by construction;
# with different DDL trees they would fight over its stamp, exactly as
# every checkout does today. One branch per checkout avoids it.
set -uo pipefail

# The lane derives from the cwd's checkout — never from an inherited GIT_DIR
# (hooks export one), which would name another checkout's branch.
unset GIT_DIR GIT_WORK_TREE

here="$(dirname "$0")"
# shellcheck disable=SC1091
. "$here/../database/tests/lib/sensei-target.sh"

case "${1:-}" in
    --dbname) want_dbname=1 ;;
    "") want_dbname=0 ;;
    *) echo "usage: lane-db-url.sh [--dbname]" >&2; exit 2 ;;
esac

# Resolve from the checkout root: cargo runs test binaries with the crate
# directory as cwd, make from the root — both land here.
top="$(git rev-parse --show-toplevel 2>/dev/null || true)"
if [ -n "$top" ]; then cd "$top" || exit 1; fi

lane="$(sensei_lane_name 2>/dev/null || true)"
if [ -z "$lane" ]; then
    echo "lane-db-url: no branch to derive a lane from; using the shared sensei_test" >&2
    lane_db="sensei_test"
else
    lane_db="sensei_test_$lane"
fi

if [ "$want_dbname" -eq 1 ]; then
    printf '%s\n' "$lane_db"
else
    printf 'postgresql://localhost:5432/%s\n' "$lane_db"
fi
