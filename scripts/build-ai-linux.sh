#!/bin/sh
set -eu

# Package the normal Node/Wasm AI runner and the experimental direct-C
# compiler together for Linux x86_64 coding-agent environments.

target="${1:-x86_64-unknown-linux-gnu}"
root_dir="$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)"
ai_dir="$root_dir/miscs/ai"
out_dir="$root_dir/dist"
compiler="$root_dir/target/$target/release/que"
library="$root_dir/target/$target/release/que-lib.lisp"
stage_dir="$(mktemp -d "${TMPDIR:-/tmp}/calque-ai-linux.XXXXXX")"
bundle_name="calque-ai-linux-x86_64"
bundle_dir="$stage_dir/$bundle_name"

cleanup() {
  rm -rf "$stage_dir"
}
trap cleanup EXIT HUP INT TERM

if [ "$target" != "x86_64-unknown-linux-gnu" ]; then
  echo "error: the combined AI bundle currently supports only x86_64-unknown-linux-gnu" >&2
  exit 1
fi
if [ ! -x "$compiler" ] || [ ! -f "$library" ]; then
  echo "error: Linux compiler artifacts are missing; run ./scripts/build-all-linux.sh $target first" >&2
  exit 1
fi

# This builds the Wasm asset and ensures the pinned Binaryen dependency exists.
"$root_dir/scripts/build-ai-runner.sh" >/dev/null

mkdir -p "$bundle_dir/assets" "$bundle_dir/vendor/binaryen" "$bundle_dir/bin" \
  "$bundle_dir/docs/src" "$bundle_dir/examples/demo" "$out_dir"
cp "$ai_dir/runner/calque-ai.mjs" "$bundle_dir/calque-ai.mjs"
cp "$root_dir/dist/que_bg.wasm" "$bundle_dir/assets/que_bg.wasm"
cp "$ai_dir/node_modules/binaryen/index.js" "$bundle_dir/vendor/binaryen/index.js"
cp "$compiler" "$bundle_dir/bin/que"
cp "$library" "$bundle_dir/que-lib.lisp"
cp "$ai_dir/direct-c/calque-ai-direct-c.sh" "$bundle_dir/"
cp "$ai_dir/direct-c/COMBINED-README.md" "$bundle_dir/README.md"
cp "$ai_dir/direct-c/CALQUE-AGENT-GUIDE.md" "$bundle_dir/"
# Keep the complete book source and its included demo programs local. Preserve
# the repository layout: mdBook includes in docs/src/examples resolve through
# ../../../examples/demo, and agents get one canonical copy of each demo.
cp -R "$root_dir/docs/src/." "$bundle_dir/docs/src/"
cp -R "$root_dir/examples/demo/." "$bundle_dir/examples/demo/"
# Finder metadata must never become part of a release archive.
find "$bundle_dir" -name .DS_Store -type f -delete
chmod 755 "$bundle_dir/calque-ai.mjs" "$bundle_dir/calque-ai-direct-c.sh" "$bundle_dir/bin/que"

rm -f "$out_dir/$bundle_name.zip"
(cd "$stage_dir" && zip -q -r "$out_dir/$bundle_name.zip" "$bundle_name")
echo "$out_dir/$bundle_name.zip"
