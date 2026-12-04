#!/usr/bin/env bash
# The dōjō's two dependencies, at the refs deps.env pins, both gitignored:
#
#   .shell/ + packages → sensei (public): packages/ is the code the dōjō shares with
#                        the desktop app; dojo/ imports it as ../packages.
#   .core/             → sensei-core (private): the schema the specs read and the
#                        deploy applies. Needs read access (a deploy key in CI).
#
# A checkout you already have serves instead of a clone: SENSEI_DIR=../sensei and
# CORE_DIR=../sensei-core link it in place, so a change there is seen at once.
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=/dev/null
. ./deps.env

SENSEI_GIT=${SENSEI_GIT:-https://github.com/sensei-hq/sensei.git}
CORE_GIT=${CORE_GIT:-git@github.com:sensei-hq/sensei-core.git}

# place DIR URL REF LOCAL — DIR is LOCAL linked when it is set, else URL at REF.
place() {
  local dir=$1 url=$2 ref=$3 local_dir=$4
  if [[ -n $local_dir ]]; then
    [[ -d $local_dir ]] || { echo "fetch-deps: $local_dir does not exist" >&2; exit 1; }
    [[ -L $dir || ! -e $dir ]] || { echo "fetch-deps: $dir is a clone; move it aside to link $local_dir" >&2; exit 1; }
    ln -sfn "$(cd "$local_dir" && pwd)" "$dir"
    echo "fetch-deps: $dir → $local_dir (linked)"
  elif [[ -d $dir/.git ]]; then
    git -C "$dir" fetch --quiet --depth 1 origin "$ref"
    git -C "$dir" checkout --quiet --detach FETCH_HEAD
    echo "fetch-deps: $dir is $url at $ref"
  else
    [[ -L $dir ]] && rm "$dir"
    git clone --quiet --depth 1 --branch "$ref" "$url" "$dir"
    echo "fetch-deps: $dir is $url at $ref"
  fi
}

place .shell "$SENSEI_GIT" "$SENSEI_REF" "${SENSEI_DIR:-}"
place .core "$CORE_GIT" "$CORE_REF" "${CORE_DIR:-}"
ln -sfn .shell/packages packages
echo "fetch-deps: packages → .shell/packages"
