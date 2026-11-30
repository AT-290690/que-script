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
fixture="$root_dir/miscs/ai/direct-c/smoke/indirect-map.que"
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

unset QUE_LIB_PATH
sh "$launcher" "$fixture" "$work_dir/build" >/dev/null
actual="$($work_dir/build/main)"
if [ "$actual" != "[2 3 4]" ]; then
  echo "error: bundled standard-library smoke test returned: $actual" >&2
  exit 1
fi

echo "direct-C bundle smoke test passed"
