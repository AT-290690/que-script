#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
usage() {
  echo "Usage: ./scripts/build-transpilers.sh [--native-only | --wasm-only]"
  echo "Build Clojure, JavaScript and OCaml for the CLI and browser, plus C and Wasm previews for the browser."
}
case "${1:-}" in
  --help|-h) usage; exit 0 ;;
  ''|--native-only|--wasm-only) ;;
  *) usage >&2; exit 2 ;;
esac
if (( $# > 1 )); then usage >&2; exit 2; fi

target_dir=${CARGO_TARGET_DIR:-target}
flags=(--release --no-default-features --features repo-tools)
if [[ ${1:-} != --wasm-only ]]; then
  cargo build "${flags[@]}" --bin que-trs --bin quebake
  "$target_dir/release/quebake" --out "$target_dir/release/que-lib.lisp"
  echo "Built $target_dir/release/que-trs"
fi

if [[ ${1:-} != --native-only ]]; then
  if ! command -v wasm-bindgen >/dev/null; then
    echo 'Missing wasm-bindgen. Install wasm-bindgen-cli matching wasm-bindgen in Cargo.lock.' >&2
    exit 1
  fi
  cargo build "${flags[@]}" --features compiler --lib --target wasm32-unknown-unknown
  wasm-bindgen "$target_dir/wasm32-unknown-unknown/release/que.wasm" \
    --target web --out-dir dist/transpilers --out-name calque_trs
  echo "Built dist/transpilers"
  if [[ -d miscs/website/app ]]; then
    dest=miscs/website/app/pkg/transpilers
    mkdir -p "$dest"
    cp dist/transpilers/calque_trs{.js,.d.ts,_bg.wasm,_bg.wasm.d.ts} "$dest/"
    echo "Updated $dest"
  fi
fi
