#!/bin/sh
set -eu

# Package the experimental direct-C backend for temporary Linux AI execution
# environments. Unlike the Wasm runner, this archive contains the native Que
# compiler itself and asks the host to provide clang or cc.

target="${1:-x86_64-unknown-linux-gnu}"
root_dir="$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)"
out_dir="$root_dir/dist"
compiler="$root_dir/target/$target/release/que"
library="$root_dir/target/$target/release/que-lib.lisp"
stage_dir="$(mktemp -d "${TMPDIR:-/tmp}/calque-ai-direct-c.XXXXXX")"
bundle_name="calque-ai-direct-c-linux-x86_64"
bundle_dir="$stage_dir/$bundle_name"

cleanup() {
  rm -rf "$stage_dir"
}
trap cleanup EXIT HUP INT TERM

if [ "$target" != "x86_64-unknown-linux-gnu" ]; then
  echo "error: the direct-C AI bundle currently supports only x86_64-unknown-linux-gnu" >&2
  exit 1
fi
if [ ! -x "$compiler" ]; then
  echo "error: Linux compiler not found at $compiler" >&2
  echo "build it first with: ./scripts/build-all-linux.sh $target" >&2
  exit 1
fi
if [ ! -f "$library" ]; then
  echo "error: Linux standard library not found at $library" >&2
  echo "build it first with: ./scripts/build-all-linux.sh $target" >&2
  exit 1
fi

mkdir -p "$bundle_dir/bin" "$out_dir"
cp "$compiler" "$bundle_dir/bin/que"
cp "$library" "$bundle_dir/que-lib.lisp"
cp "$root_dir/miscs/ai/direct-c/calque-ai-direct-c.sh" "$bundle_dir/"
cp "$root_dir/miscs/ai/direct-c/README.md" "$bundle_dir/"
cp "$root_dir/miscs/ai/direct-c/CALQUE-AGENT-GUIDE.md" "$bundle_dir/"
mkdir -p "$bundle_dir/docs/src" "$bundle_dir/examples/demo"
cp -R "$root_dir/docs/src/." "$bundle_dir/docs/src/"
cp -R "$root_dir/examples/demo/." "$bundle_dir/examples/demo/"
find "$bundle_dir" -name .DS_Store -type f -delete
chmod 755 "$bundle_dir/bin/que" "$bundle_dir/calque-ai-direct-c.sh"

rm -f "$out_dir/$bundle_name.zip"
(cd "$stage_dir" && zip -q -r "$out_dir/$bundle_name.zip" "$bundle_name")
echo "$out_dir/$bundle_name.zip"
