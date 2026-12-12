#!/bin/sh
set -eu

# Run this on the target Linux host after extracting calque-ai-direct-c.
# It deliberately clears QUE_LIB_PATH: the launcher must select the library
# shipped in the archive, rather than relying on a developer installation.

if [ "$#" -ne 1 ]; then
  echo "usage: $0 <extracted-calque-ai-direct-c-directory>" >&2
  exit 64
fi

bundle_dir="$1"
root_dir="$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)"
launcher="$bundle_dir/calque-ai-direct-c.sh"
work_dir="$(mktemp -d "${TMPDIR:-/tmp}/que-direct-c-bundle-test.XXXXXX")"

cleanup() {
  rm -rf "$work_dir"
}
trap cleanup EXIT HUP INT TERM

if [ ! -x "$launcher" ] && [ ! -f "$launcher" ]; then
  echo "error: no direct-C launcher at $launcher" >&2
  exit 1
fi
if [ ! -f "$bundle_dir/que-lib.lisp" ]; then
  echo "error: no bundled standard library at $bundle_dir/que-lib.lisp" >&2
  exit 1
fi

run_case() {
  fixture="$1"
  expected="$2"
  name="$3"
  output_dir="$work_dir/$name"
  unset QUE_LIB_PATH
  sh "$launcher" "$fixture" "$output_dir" >/dev/null
  actual="$($output_dir/main)"
  if [ "$actual" != "$expected" ]; then
    echo "error: bundled $name smoke test returned: $actual" >&2
    exit 1
  fi
}

run_case "$root_dir/miscs/ai/direct-c/smoke/indirect-map.que" "[2 3 4]" "indirect-map"
run_case "$root_dir/miscs/ai/direct-c/smoke/closure-map.que" "[3 4 5]" "closure-map"
run_case "$root_dir/miscs/ai/direct-c/smoke/closure-match.que" "42" "closure-match"
run_case "$root_dir/miscs/ai/direct-c/smoke/closure-escaped-vector.que" "7" "closure-escaped-vector"
run_case "$root_dir/miscs/ai/direct-c/smoke/closure-cell-counter.que" "[1 2 3]" "closure-cell-counter"
run_case "$root_dir/miscs/ai/direct-c/smoke/reduce-map-scalar.que" "3003915" "reduce-map-scalar"
run_case "$root_dir/miscs/ai/direct-c/smoke/shared-record-return.que" "[13 13 99]" "shared-record-return"
run_case "$root_dir/miscs/ai/direct-c/smoke/shared-vector-return.que" "[13 13 99]" "shared-vector-return"
run_case "$root_dir/miscs/ai/direct-c/smoke/shared-enum-return.que" "[13 13 99]" "shared-enum-return"
run_case "$root_dir/miscs/ai/direct-c/smoke/nested-closure-env.que" "10" "nested-closure-env"
run_case "$root_dir/miscs/ai/direct-c/smoke/higher-order-curried-closure.que" "7" "higher-order-curried-closure"
run_case "$root_dir/miscs/ai/direct-c/smoke/string-to-integer.que" "123" "string-to-integer"
run_case "$root_dir/miscs/ai/direct-c/smoke/cdr-tail.que" "9" "cdr-tail"
run_case "$root_dir/miscs/ai/direct-c/smoke/string-set.que" "true" "string-set"
run_case "$root_dir/miscs/ai/direct-c/smoke/decimal.que" "6" "decimal"
run_case "$root_dir/miscs/ai/direct-c/smoke/structural-table-key.que" "7" "structural-table-key"
run_case "$root_dir/miscs/ai/direct-c/smoke/evaluation-order.que" "-1" "evaluation-order"
run_case "$root_dir/miscs/ai/direct-c/smoke/host-print.que" "direct-c host output: 42" "host-print"
run_case "$root_dir/miscs/ai/direct-c/smoke/host-read.que" "123" "host-read"
run_case "$root_dir/miscs/ai/direct-c/smoke/bigint.que" "1000000000000" "bigint"

echo "direct-C bundle smoke test passed"
