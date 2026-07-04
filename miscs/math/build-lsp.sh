#!/bin/bash
set -euo pipefail

MATH_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TARGET_DIR="${MATH_DIR}/target"
WASM_BINDGEN_VERSION="0.2.126"

cd "${MATH_DIR}"

if ! command -v wasm-bindgen >/dev/null 2>&1 || ! wasm-bindgen --version 2>&1 | grep -q "${WASM_BINDGEN_VERSION}"; then
  echo "Installing wasm-bindgen-cli ${WASM_BINDGEN_VERSION}..."
  cargo install -f wasm-bindgen-cli --version "${WASM_BINDGEN_VERSION}"
fi

cargo build --release --target wasm32-unknown-unknown --lib --target-dir "${TARGET_DIR}"

mkdir -p dist
wasm-bindgen \
  "${TARGET_DIR}/wasm32-unknown-unknown/release/owlgebra_lsp.wasm" \
  --out-dir ./dist \
  --target web \
  --out-name owlgebra-lsp

echo "Built Owlgebra math WASM LSP in miscs/math/dist"
