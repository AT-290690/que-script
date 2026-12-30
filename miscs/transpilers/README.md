# Experimental source transpilers

These are lightweight alternate source targets, not replacements for Que's
Wasm and Direct-C backends.  They share the current parser and the baked
standard-library merge, but do not provide Wasm's checked runtime, effects,
WASI capabilities, serialization host, or native FFI.

The maintained common subset includes scalar code, vectors/tuples, functions,
mutation, records, zero-payload and payload enums (including generic and
recursive declarations), `=~`, and `match`.

From the repository root, run `./scripts/build-transpilers.sh` to build all
three targets. The native build produces `target/release/que-trs` and its
`que-lib.lisp` library. The browser build writes `dist/transpilers/` and
updates `miscs/website/app/pkg/transpilers/` when the site is present.
Run `npm --prefix miscs/website run build` to bundle the updated site.

Use `--native-only` for the Rust CLI or `--wasm-only` for the browser.
The browser build requires `rustup target add wasm32-unknown-unknown` and
`wasm-bindgen-cli` matching the `wasm-bindgen` version in `Cargo.lock`.

```sh
miscs/transpilers/js.sh ./example/main.que ./example/dist/main.js
miscs/transpilers/clj.sh ./example/main.que ./example/dist/main.clj
miscs/transpilers/ocaml.sh ./example/main.que ./example/dist/main.ml
```

`que-trs` needs the `repo-tools` feature when building it yourself:

```sh
cargo run --features repo-tools --bin que-trs -- --js --s program.que --d program.js
```

Run the cross-target ADT regression (requires Node, Clojure, and OCaml):

```sh
./scripts/test-transpilers.sh
```

The targets remain intentionally experimental.  In particular, host imports,
WASI capabilities, Tables, and serialization are not portability guarantees;
use the primary Que backends for those features.
