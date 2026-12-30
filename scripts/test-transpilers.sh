#!/usr/bin/env bash
set -euo pipefail

root_dir=$(cd "$(dirname "$0")/.." && pwd)
work_dir=$(mktemp -d "${TMPDIR:-/tmp}/que-transpilers.XXXXXX")
trap 'rm -rf "$work_dir"' EXIT

for command in node clojure ocamlc; do
  if ! command -v "$command" >/dev/null 2>&1; then
    echo "test-transpilers: required command not found: $command" >&2
    exit 1
  fi
done

compile() {
  local target=$1
  local fixture=$2
  local output=$3
  cargo run --quiet --features repo-tools --bin que-trs -- \
    "--$target" --s "$fixture" --d "$output"
}

run_fixture() {
  local fixture=$1
  local expected=$2
  local expected_js=${3:-$expected}
  local stem
  stem=$(basename "$fixture" .que)

  compile js "$fixture" "$work_dir/$stem.js"
  test "$(node "$work_dir/$stem.js")" = "$expected_js"

  compile clj "$fixture" "$work_dir/$stem.clj"
  test "$(clojure -M -e "(load-file \"$work_dir/$stem.clj\")")" = "$expected"

  compile ml "$fixture" "$work_dir/$stem.ml"
  ocamlc -o "$work_dir/$stem-ml" "$work_dir/$stem.ml"
  test "$("$work_dir/$stem-ml")" = "$expected"
}

run_fixture "$root_dir/miscs/transpilers/testdata/adt.que" 7
run_fixture "$root_dir/miscs/transpilers/testdata/recursive_enum.que" 7

run_fixture "$root_dir/miscs/transpilers/testdata/empty.que" 7

run_fixture "$root_dir/miscs/transpilers/testdata/run_length.que" \
  '[[1 3] [2 2] [3 1] [1 2]]' '[ [ 1, 3 ], [ 2, 2 ], [ 3, 1 ], [ 1, 2 ] ]'

echo "transpiler regressions passed"
