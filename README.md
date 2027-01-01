# CalQue

**A statically typed Lisp with compile-time safety checks and a WebAssembly compiler.**

[Try CalQue](https://at-290690.github.io/rust-lisp/que/#editor) ·
[Five-minute tour](docs/src/introduction.md#discover-calque-in-five-minutes) ·
[Language book](https://at-290690.github.io/rust-lisp/)

CalQue infers types and checks properties such as whether an index is in
bounds or a calculation can overflow. Function contracts let you state what
callers must provide and what a function promises to return.

CalQue is the language and toolchain name. `que` is the compact technical
spelling used for the command, `.que` source files, `que.toml`, and `quelsp`.

This pipeline squares each number and adds the results. The `sum` function
uses a loop and a mutable running total while leaving its input unchanged.

```lisp
(let sum
  (lambda (xs)
    (mut total 0)
    (loop i (< i (length xs))
      (alter! total (+ total (get i xs))))
    total))

(|> [1 2 3 4 5]
    (map square)
    sum)
; => 55
```

## Checking a function contract

Adding one to an `Int` is safe only if the input is below the largest
signed 32-bit integer. Save this example as `next.que` and run
`que next.que --strict-debug`.

```lisp
(sig next (Int -> Int)
  (requires (< x 2147483647))
  (ensures (= result (+ x 1))))
(let next (lambda (x) (+ x 1)))

(next 41)
; => 42
```

Change the last call to `(next 2147483647)`. The argument still has type
`Int`, but the compiler rejects the call before execution because it violates
`requires`. The compiler also checks that the function body satisfies
`ensures`, where `result` names the return value.

In the playground, put `; use-strict-errors!` on the first line to block
execution on unresolved findings, or `; use-strict-warnings!` to see them
while editing. A warning can also mean the compiler needs more information
to prove safety. See [correctness analysis](docs/src/language/correctness.md)
for more examples, including how `(old xs)` refers to a parameter's value
at function entry in a postcondition.

## Highlights

- Static Hindley–Milner type inference with polymorphic functions
- Lexical closures, recursion, partial application, composition, and macros
- Explicit local and vector mutation without abandoning functional APIs
- `Int` as a WebAssembly `i32` and configurable fixed-point `Dec`
- Vectors, strings, tuples, booleans, characters, functions, and unit
- Deterministic [reference counting](docs/src/language/memory.md) for managed values
- Optimizations for pipelines, scalar helpers, loops, vector access, tuple
  projections, bounds checks, and reference-count operations
- Compilation to expanded source, optimized source, WAT, split WAT, or Wasm
- Wasmtime execution through `que`, plus an optional direct-C native path
- Experimental [transpilers](miscs/transpilers/README.md) for a subset of
  CalQue targeting Clojure, JavaScript, and OCaml
- Capability-gated filesystem, standard-input, terminal, and clock IO
- Native and Wasm language servers, a formatter, Neovim and Emacs
  integrations, and a VS Code extension
- Static diagnostics for unproven bounds, arithmetic safety, empty-vector
  operations, mutation, and suspicious non-termination

## Project status

CalQue is pre-1.0 and under active development. The compiler and runtime have a
large automated test suite and are already useful for experimentation,
algorithmic programs, data processing, language research, and portable Wasm
tools. Language and library compatibility may still change between releases,
so pin a known release before using CalQue in long-lived or critical systems.

Bug reports and reduced failing programs are especially valuable while the
language approaches a stable compatibility contract.

## Documentation

The repository contains a full mdBook source under [`docs/`](docs/README.md),
covering the language, static analysis, toolchain, standard library, and
worked examples. Preview it locally with:

```bash
cargo install mdbook
mdbook serve docs
```

## Install

Prebuilt releases currently target Linux, macOS, and Windows. Release artifacts
are available from [GitHub Releases](https://github.com/AT-290690/que-script/releases).

### Linux and macOS

Install the `que` CLI and its library:

```bash
curl -fsSL https://raw.githubusercontent.com/AT-290690/que-script/refs/heads/main/scripts/install.sh | bash
```

Optional tools:

```bash
# WAT runner
curl -fsSL https://raw.githubusercontent.com/AT-290690/que-script/refs/heads/main/scripts/install-wat.sh | bash

# Language server
curl -fsSL https://raw.githubusercontent.com/AT-290690/que-script/refs/heads/main/scripts/lsp.sh | bash
```

The default Unix installation uses `/usr/local/bin` and
`/usr/local/share/que` and may request `sudo`.

### Windows

Run these commands from PowerShell:

```powershell
iex ((New-Object Net.WebClient).DownloadString('https://raw.githubusercontent.com/AT-290690/que-script/refs/heads/main/scripts/install.ps1'))
iex ((New-Object Net.WebClient).DownloadString('https://raw.githubusercontent.com/AT-290690/que-script/refs/heads/main/scripts/install-wat.ps1'))
iex ((New-Object Net.WebClient).DownloadString('https://raw.githubusercontent.com/AT-290690/que-script/refs/heads/main/scripts/lsp.ps1'))
```

Windows installs into `%LOCALAPPDATA%\Programs\Que`.

### Editor support

- [Neovim setup](miscs/neovim/README.md)
- [Emacs setup](miscs/emacs/README.md)
- [VS Code extension](miscs/extension/que-lang/README.md)

## Quick start

Create a project:

```bash
mkdir hello-que
cd hello-que
que init --demo
```

This creates a `que.toml`, `main.que`, project README, and a small runnable test
example. Run it with:

```bash
que
que test .
```

For a single file:

```bash
que program.que
que program.que --opt
```

The default (and explicit `--checked`) mode enables normal optimizations while
retaining every runtime vector-bounds, integer/decimal-overflow, and
division-by-zero guard that the compiler cannot prove redundant. `--debug`
uses the same checked compilation mode and additionally reports
static-analysis findings. `--opt` is the unchecked speed mode; use it after
the program's invariants are trusted.

Evaluate a short expression without creating a file:

```bash
que --eval '(+ 1 2)'
```

The CLI contains its own concise language guides:

```bash
que --learn
que --examples
que --style
que --pitfalls
```

## Language overview

Everything is an expression. Multiple forms in a function body are sequenced
automatically, and `block` creates a lexical scope when branch-local names are
needed.

```lisp
(let classify
  (lambda (x)
    (cond (< x 0) "negative"
          (= x 0) "zero"
          "positive")))

(let values [3 -1 0 8])
(map classify values)
; => ["positive" "negative" "zero" "positive"]
```

Mutation is explicit:

```lisp
(let increment-all!
  (lambda (xs)
    (loop i (< i (length xs))
      (set! i (+ (get i xs) 1) xs))
    xs))

(increment-all! [10 20 30])
; => [11 21 31]
```

Comments begin with `;`. Strings use double quotes and character literals use
single quotes.

```lisp
; a comment
(let greeting "hello")
(let newline '\n')
```

The main concrete types are:

```text
Int                 signed 32-bit integer
Dec                 fixed-point decimal backed by i32
Bool                true or false
Char                Unicode scalar value
()                  unit / nil
[T]                 vector of T; strings are [Char]
{A B}               tuple
A -> B              function
```

`Dec` uses a scaled signed `i32` at runtime (scale `1000` by default, selected
with `QUE_DECIMAL_SCALE` when compiling). Source literals are parsed as exact
base-10 values and quantized with round-half-even; they never pass through a
binary floating-point representation. Decimal multiplication and division use
`i64` intermediates and truncate their result toward zero at the configured
scale.

Use `sig` when an external boundary or polymorphic operation needs an explicit
type:

```lisp
(sig parse/int! ([Char] -> Int))
(let parse/int! (lambda (text) (deserialize text)))
```

### Closed enums and exhaustive matching

For a small fixed domain, declare zero-payload tags with `enum`. Variants have
their declared enum type, not `Int`, and `match` requires every variant unless
its final branch is `_`:

```lisp
(enum Letter A B C)

(sig score (Letter -> Int))
(let score (lambda letter
  (match letter
    A 1
    B 3
    C 4)))
```

Use `=~` to compare two values from the same enum. Comparing values from
different enums, or an enum and an `Int`, is a type error:

```lisp
(=~ A B) ; false
```

These first-class zero-payload enums are deliberately compact: each value
lowers to an `i32` tag. For recursive or data-carrying values, use a payload
variant:

```lisp
(enum Tree Empty (Node value Int left Tree right Tree))
(match (Node 1 Empty Empty)
  Empty 0
  (Node value left right) value) ; 1
```

Payload enums are boxed and RC-managed; recursive trees are allowed, while
ownership cycles remain rejected. They are structural `Table` keys, so an
independently constructed tree with the same tag and fields retrieves the same
entry—even when payloads contain nested vectors, tuples, records, or other
payload enums. As with `[Char]` keys, do not mutate managed keys after
insertion. They serialize in a readable recursive
format such as `Tree{ Node 1 Tree{ Empty } Tree{ Empty } }`; give
`deserialize` a concrete type with `sig` before decoding one.
The former string-dispatch macro is available explicitly as `match/string`.

Enums are also valid `Table` keys. The table keeps its normal structural
`[Char]` key support, while enum keys use their compact tag for hashing and
equality—no string conversion or allocation is involved:

```lisp
(sig points [[{ Letter Int }]])
(let points (Table/new))
(Table/set! A 1 points)
(Table/set! B 3 points)
```

### Nominal records

Use `record` for a named fixed-field product type. It is not an alias for a
tuple: a raw tuple with the same element types is rejected where the record is
expected.

```lisp
(record Point x Int y Int)
(let point (Point 3 4))
(Point/x point) ; 3

(let (Point x y) point)
(+ x y) ; 7
```

The declaration creates the constructor `Point` and accessors such as
`Point/x`. Fields can use concrete CalQue types, including strings, vectors,
tuples, other declared records, and functions; managed fields are retained and
released with the record. Constructors and accessors are ordinary first-class,
curried functions, and records can be stored in vectors.

## IO and permissions

IO is exposed through typed host imports and denied unless the matching
capability is granted:

```lisp
(let input (read! "input.txt"))
(println! input)
```

```bash
que program.que --allow read print
```

Available permission groups are:

```text
read  stdin  write  print  clock  delete  all
```

Large files and standard input can be processed incrementally with
`read/chunks!`, `read/lines!`, and `stdin/chunks!`.

See [FFI.md](FFI.md) for custom Wasm host imports and the current ABI.

## Projects and tests

A project is configured by `que.toml`:

```toml
entry = "main.que"
deps = [
  "./lib/math.que",
  "./lib/text.que",
]
```

Running `que` uses the configured entry. Native CLI and LSP processes discover
the nearest `que.toml` and load its dependencies.

Folder tests append `main.test.que` after the project entry, allowing tests to
call project definitions directly:

```bash
que test .
que test path/to/example.test.que
```

## Compiler output

Inspect every important compilation stage:

```bash
que program.que --emit source --out expanded.que
que program.que --opt --emit opt-source --out optimized.que
que program.que --opt --emit wat --out program.wat
que program.que --opt --emit wasm --out program.wasm
que program.que --emit types
```

`split-wat` emits a reusable runtime module and a user module that imports it.

### Pipeline fusion

The optimiser can combine user-defined functions into one loop. For example,
the following pipeline returns `12` without building the doubled vector.

```lisp
(let double-all (lambda (xs)
  (let out [])
  (loop i (< i (length xs))
    (push! (* 2 (get i xs)) out))
  out))

(let total (lambda (xs)
  (mut acc 0)
  (loop i (< i (length xs))
    (alter! acc (+ acc (get i xs))))
  acc))

(|> [1 2 3] double-all total)
```

The compiler recognises top-level functions that walk a scalar vector from
index zero in steps of one, appending values, filtering them or updating a
local accumulator. It also follows simple wrappers around those functions.
The compiler identifies `map`, `filter`, `reduce`, `sum` and `product` by their
definitions, so aliases and equivalent user functions can use the same loops.
It recognises integer and decimal means when a sum starting at zero is
divided by the length of the same input. It can also fuse searches that stop
at the first match or failure, like `find`, `some?` and `every?`. After a filter,
`find` returns the index in the filtered sequence, or `-1` if there is no match.

Indexed stages count elements at their position in the pipeline. For example,
`(map/i (lambda (x i) i) (filter even? [1 2 3 4]))` returns `[0 1]`.
The optimiser also recognises early exits, counting, flattening, ranges,
slices and windows. It can combine `zip` with a map that only reads the
pair's fields, or `unzip` with a filter over existing pairs. It keeps
intermediate collections when their identity matters to later mutations.

The pass looks for pipelines in function bodies and the program's final
expression. It skips unfamiliar callbacks, additional writes and changes to
the traversal order.

Compare the generated code with the other optimisations still enabled.

```bash
QUE_FUSION=off que program.que --emit opt-source
QUE_FUSION=conservative que program.que --emit opt-source
QUE_FUSION=aggressive que program.que --emit opt-source
```

The default `conservative` mode considers up to eight stages at a time
for user-defined pipelines. `aggressive` raises that limit to 32 and uses
the same safety checks.

Use `explain` for an optimization and correctness report:

```bash
que explain program.que --opt
que explain program.que --opt --json
```

The report separates correctness warnings, termination reasoning, effects and
permissions, performance observations, and generated-code details.

## Formatting and editor workflow

Format files from the CLI:

```bash
que fmt program.que
que fmt program.que --check
que fmt --stdin
```

Open the configured CalQue Neovim scratch environment with:

```bash
que nvim
que nvim --code "$(cat program.que)"
```

Open and edit a real file with the same commands and keymaps:

```bash
que nvim --file program.que
que nvim --file program.que --allow read
```

`--allow` flags are saved for `<Space>r` and `<Space>d`; they are not Neovim
flags. The `--code` form is deliberately disposable, while `--file` edits the
named file in place.

The Neovim plugin provides LSP integration, formatting, hover and signature
help, completion, and shortcuts for running, debugging, explaining, and viewing
generated output. `<Space>g` (or `:QueLib`) opens a fuzzy browser for library
type signatures; patterns such as `map*` and names ending in `!` are passed
directly to `que --lib` without shell escaping.

Emacs 29.1+ is supported through `que-mode` and its built-in Eglot client.
It provides the same `quelsp` diagnostics, inferred-type hover, completion,
signatures, definitions, formatting, and run/debug commands. See the
[Emacs setup](miscs/emacs/README.md) for installation and bindings.

## Native C output

CalQue programs compile to standard Wasm and can be run by any compatible host.
For native experiments, the installed CLI also has an experimental direct-C
backend:

```bash
que compile-c program.que --out build/native/program
./build/native/program
```

It requires a platform C compiler (`cc`, Clang, or GCC). The generated C source
is retained next to the executable as `build/native/program.c`.

The native path uses the same in-guest `serialize`/`deserialize` implementation
as the WASI path, including records and payload enums. A native program can
therefore round-trip CalQue data without a separate C serialization format, or
return one of those values directly for readable native output.

## Lightweight compiler and native-C path

`que` is the single user-facing executable. It provides execution, compilation,
emitted source/WAT/Wasm/C/types, formatting, explanations, and optional native
execution without embedding a WebAssembly runtime:

```bash
que program.que --opt
que compile program.que --out program.wasm
que wat program.que > program.wat
que --eval "(+ 1 2)"
que --lib names "*map*"
que --lib types map
que --env
que explain program.que
que fmt program.que
```

Normal `que program.que` execution uses a runtime installed by the user. CalQue
neither embeds nor installs a runtime. The optional native-C experiment is
available through `que compile-c program.que --out program`.

The external-Wasmtime backend can also be invoked explicitly with:

```bash
que run-wasi program.que --opt                         # Wasmtime (default)
que run-wasi program.que --opt --runtime wasmer
que run-wasi program.que --opt --runtime iwasm
```

It lowers CalQue IO, arguments, filesystem operations, chunked input, and concrete
serialization/deserialization to WASI. Use `--allow` to grant the corresponding
capabilities. Install one of Wasmtime, Wasmer, or WAMR separately and make its
CLI available on `PATH`. Wasmtime is the default; choose another with
`--runtime` or set `QUE_WASM_RUNTIME`. A path to a supported runtime executable
is accepted too.

## Build from source

Requirements:

- A current stable Rust toolchain
- A WASI runtime for executing CalQue programs (Wasmtime, Wasmer, or WAMR)
- Wasmtime CLI specifically for running the repository's runtime tests
- Node.js and npm for building the VS Code extension
- Optional: WABT for WAT and native-C workflows
- Optional: Zig and `cargo-zigbuild` for cross-compilation scripts

Build the local toolchain:

```bash
./scripts/build-all.sh
```

Run the test suite:

```bash
./scripts/install-test-deps.sh # once, if wasmtime is not installed
cargo test
./miscs/native-c/test.sh
```

The default Rust suite includes 80 end-to-end correctness cases and checks
vector mutation sequences through three operations. Run the longer checks
separately, one test at a time:

```bash
# Extended — 33 more puzzle programs and vector mutations through depth five
cargo test --lib extended_ -- --ignored --test-threads=1

# Stress — repeated allocation and cleanup of closures and nested vectors
cargo test --lib stress_ -- --ignored --test-threads=1
```

These filters leave the manual benchmarks out. To run the default Rust
suite sequentially too, use `cargo test -j 1 -- --test-threads=1`.

Run the cross-target differential corpus:

```bash
./scripts/test-differential.sh
```

This generates a deterministic set of CalQue programs and checks that `--debug`,
`--opt`, and the `wasm2c`/native-C path have the same observable result. It
also checks that a program which fails at runtime fails on every target. The
runner needs Wasmtime, WABT's `wasm2c`, and `clang` or `cc`, so it remains
separate from the normal Rust test suite.

The [ownership audit](tests/ownership_audit/README.md) compares Wasm and
direct C across five compiler configurations. The recorded run passed
4,775 checks, including 1,500 memory scaling checks. Each scaling program
finished with zero live managed objects and balanced reference counts.
Use `que program.que --debug-rc` to inspect allocation, retain, and release
counts for a script.

Build all configured release artifacts:

```bash
./scripts/build-everything.sh
```

The installed binaries are:

```text
que      compiler, tooling, and user-selected WASI runtime
quelsp   language server (installed separately with editor tooling)
```

## Repository layout

```text
eclisp/             parser and type system
lisp/               bundled language libraries and macros
src/                optimizer, Wasm compiler, runtime, IO host, LSP, analysis
miscs/neovim/       Neovim integration
miscs/emacs/         Emacs mode and Eglot integration
miscs/extension/    VS Code extension
miscs/native-c/     optional wasm2c host
examples/           example CalQue programs
scripts/            build, install, and release helpers
```

## License

CalQue is available under the [MIT License](LICENSE).
