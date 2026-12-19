#!/bin/sh
set -eu

# Compile a Que program through the experimental direct-C backend, then leave
# a normal native executable and its generated .c source in the output folder.

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  echo "usage: $0 <program.que> [output-directory]" >&2
  exit 64
fi

input_file="$1"
output_dir="${2:-build/calque-ai-direct-c}"
script_dir="$(CDPATH= cd -- "$(dirname "$0")" && pwd)"
compiler="$script_dir/bin/que"

# Native Que deliberately keeps the standard library outside the compiler
# executable. The archive carries the exact library generated alongside this
# compiler, so an extracted bundle works without a system-wide Que install.
# An explicit QUE_LIB_PATH remains an escape hatch for library development.
if [ -z "${QUE_LIB_PATH:-}" ]; then
  bundled_library="$script_dir/que-lib.lisp"
  if [ ! -f "$bundled_library" ]; then
    echo "error: bundled standard library is missing: $bundled_library" >&2
    exit 1
  fi
  export QUE_LIB_PATH="$bundled_library"
fi

if [ ! -x "$compiler" ]; then
  chmod +x "$compiler" 2>/dev/null || true
fi
if [ ! -x "$compiler" ]; then
  echo "error: bundled Que compiler is not executable; run chmod +x bin/que" >&2
  exit 1
fi
if ! command -v clang >/dev/null 2>&1 && ! command -v cc >/dev/null 2>&1; then
  echo "error: clang or cc is required for direct-C compilation" >&2
  exit 1
fi

mkdir -p "$output_dir"
# Prefer the platform C compiler. On common Linux AI images `cc` is GCC,
# whereas an incidental Clang install may lack the LLVMgold plugin required by
# the backend's LTO build. A caller's explicit `CC` choice always wins.
: "${CC:=cc}"
export CC
exec "$compiler" compile-c "$input_file" --out "$output_dir/main"
