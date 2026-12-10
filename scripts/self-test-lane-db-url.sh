#!/usr/bin/env bash
#
# Self-test for `scripts/lane-db-url.sh`: the lane template URL the Rust
# suite and `make test-template` default to. Exit 0 = pass, 1 = fail,
# 127 = git missing (same loud-skip contract as test-db-apply).
#
# Exact expectations come from a throwaway repo on a branch with tricky
# characters, so the sanitization is pinned without restating it; the
# in-repo case asserts shape only. Every behaviour pin pairs a positive
# with a negative, so a probe that never runs cannot pass.
set -uo pipefail

# Hooks export GIT_DIR; the fixtures must see only their own temp repos.
unset GIT_DIR GIT_WORK_TREE

cd "$(dirname "$0")" || exit 1
UNDER_TEST="./lane-db-url.sh"
failed=0
workdir=""
empty=""
trap '[ -n "$workdir" ] && rm -rf "$workdir"; [ -n "$empty" ] && rm -rf "$empty"' EXIT
pass() { echo "self-test-lane-db-url: ok: $1"; }
fail() { echo "self-test-lane-db-url: FAIL: $1" >&2; failed=$((failed + 1)); }

if ! command -v git >/dev/null 2>&1; then
    echo "self-test-lane-db-url: git not found on PATH." >&2
    exit 127
fi

# in_dir <dir> <cmd...>: run a command with another working directory.
in_dir() { d="$1"; shift; (cd "$d" && "$@"); }

# expect_out <desc> <want> <cmd...>: must exit 0 printing exactly <want>.
expect_out() {
    desc="$1"; want="$2"; shift 2
    out=$("$@" 2>/dev/null); code=$?
    if [ "$code" -ne 0 ]; then
        fail "$desc (exit $code, want 0)"
        return
    fi
    if [ "$out" = "$want" ]; then pass "$desc"; else fail "$desc (got: $out; want: $want)"; fi
}

# A branch with a lane/ prefix, capitals and punctuation pins the
# sanitization exactly: strip, lowercase, non-alnum to _.
workdir="$(mktemp -d)" || { echo "self-test-lane-db-url: mktemp failed" >&2; exit 1; }
[ -d "$workdir" ] || { echo "self-test-lane-db-url: no workdir" >&2; exit 1; }
(
    cd "$workdir" || exit 1
    # Never init where we started: `cd ""` stays put with exit 0, which once
    # switched this very checkout onto the fixture branch. Inside a work
    # tree here means the cd failed — abort before git touches anything.
    if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
        echo "self-test-lane-db-url: workdir is inside a repo, refusing" >&2
        exit 1
    fi
    git init -q .
    git config user.email t@t.t
    git config user.name t
    # No hooks in the fixture repo: a global core.hooksPath must not reach it.
    git -c core.hooksPath= commit -q --allow-empty -m seed
    git checkout -q -b 'lane/WHAT-ever'
) >/dev/null 2>&1 || { echo "self-test-lane-db-url: fixture setup failed" >&2; exit 1; }
repo="$workdir"
script_abs="$PWD/$UNDER_TEST"

expect_out "lane branch URL" \
    "postgresql://localhost:5432/sensei_test_what_ever" \
    in_dir "$repo" "$script_abs"
expect_out "lane branch --dbname" \
    "sensei_test_what_ever" \
    in_dir "$repo" "$script_abs" --dbname

# Outside any repo the lane cannot be derived: the shared template, not a
# failure — detached HEADs and bare checkouts keep today's behavior. Its
# own temp dir: beside the fixture repo, never inside it.
empty="$(mktemp -d)" || { echo "self-test-lane-db-url: mktemp failed" >&2; exit 1; }
[ -d "$empty" ] || { echo "self-test-lane-db-url: no emptydir" >&2; exit 1; }
expect_out "fallback URL outside git" \
    "postgresql://localhost:5432/sensei_test" \
    in_dir "$empty" "$script_abs"
expect_out "fallback --dbname outside git" \
    "sensei_test" \
    in_dir "$empty" "$script_abs" --dbname

# In this repo: shape only (the exact lane depends on the checkout).
# On a branch the lane derives (sensei_test_<lane>); on a detached HEAD
# (CI pull-request checkouts) the documented fallback is the shared
# sensei_test, so both shapes pass — the derivation itself is pinned
# exactly by the fixture cases above.
here_branch="$(git branch --show-current 2>/dev/null || true)"
here_out="$("$script_abs" 2>/dev/null)"; here_code=$?
if [ "$here_code" -ne 0 ]; then
    fail "in-repo run (exit $here_code, want 0)"
elif [ -z "$here_branch" ]; then
    case "$here_out" in
        postgresql://localhost:5432/sensei_test) pass "in-repo run shape detached ($here_out)" ;;
        *) fail "in-repo run shape detached (got: $here_out)" ;;
    esac
else
    case "$here_out" in
        postgresql://localhost:5432/sensei_test_*) pass "in-repo run shape ($here_out)" ;;
        *) fail "in-repo run shape (got: $here_out)" ;;
    esac
fi
here_db="$("$script_abs" --dbname 2>/dev/null)"; here_db_code=$?
if [ "$here_db_code" -ne 0 ]; then
    fail "in-repo --dbname (exit $here_db_code, want 0)"
else
    case "$here_out" in
        */"$here_db") pass "in-repo --dbname matches URL ($here_db)" ;;
        *) fail "in-repo --dbname ($here_db) is not the URL's database ($here_out)" ;;
    esac
fi

if [ "$failed" -ne 0 ]; then
    echo "self-test-lane-db-url: $failed case(s) failed" >&2
    exit 1
fi
echo "self-test-lane-db-url: all cases passed"
