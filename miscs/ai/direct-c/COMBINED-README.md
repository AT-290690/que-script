# Calque AI bundle for Linux x86_64

This bundle is designed to be uploaded directly to ChatGPT, Claude, or another
coding AI with a Linux terminal. It contains the compiler, its matching
standard library, and an **offline copy of the Calque Book**. Do not fetch
documentation from the web: everything needed to write ordinary Calque is in
this directory.

## Programming philosophy

Calque is a functional-first, statically typed Lisp.

Coding agents must follow the functional-first programming philosophy described in `CALQUE-AGENT-GUIDE.md`.

Prefer pure functions, immutable bindings, algebraic data types, exhaustive pattern matching, pipelines, function composition, and declarative collection transformations.

Imperative loops and mutation are secondary tools. Use them only when explicitly requested or when performance optimization justifies them.

Do not default to imperative programming simply because it is more familiar.

**Correctness first. Functional by default. Imperative when necessary.**

## Mandatory first step for coding agents

Before writing, changing, or explaining a `.que` program, read these local
files in this order:

1. `CALQUE-AGENT-GUIDE.md` — concise syntax, workflow, and common pitfalls.
2. `docs/src/language/tour.md` — idiomatic Calque in a few minutes.
3. `docs/src/reference/quick-reference.md` — forms and collection operations.
4. The relevant chapter under `docs/src/` when the task uses files, tables, enums,
   effects, contracts, or a library function not already understood.

For an Advent of Code or other file-processing task, step 4 specifically means
reading **both** `docs/src/language/collections.md` and `docs/src/compiler/ffi.md`
before writing the solution. They cover characters, strings, `read!`,
`println!`, and WASI permissions.

Do **not** claim that the book is unavailable, ask to fetch it, or guess an
API before reading these files. The exact library in this bundle can also be
queried with `calque-ai.mjs lib` below. Use the installed tools' help output
whenever a command or flag is unclear:

```sh
node calque-ai.mjs --help
bin/que --help
```

When a user asks for a solution “as code” or says “just give me the code,”
return one complete `.que` code block and nothing else. Do the reading,
checking, and example runs silently first; explain only if requested.

The bundle contains two Calque execution paths and their matching tools:

- `calque-ai.mjs` — the portable Node/WebAssembly runner for checking,
  formatting, explaining, and safely running pure Calque programs.
- `calque-ai-direct-c.sh` — the experimental native direct-C compiler for
  completed performance-sensitive programs.

## Start with the portable runner

After reading the local guide, validate a program before using the native
backend:

```sh
node calque-ai.mjs check program.que
node calque-ai.mjs run program.que --debug
node calque-ai.mjs run program.que --opt
```

Every command prints a JSON result. Do not guess library APIs: inspect the
bundled library when needed.

```sh
node calque-ai.mjs lib types 'map*'
node calque-ai.mjs lib names 'Table/*'
node calque-ai.mjs lib source map
```

The portable runner is intentionally sandboxed for pure computation: it has
no filesystem, stdin, network, or FFI access unless explicitly granted. For a
task folder containing `input.txt`, put the `.que` program beside it and run:

```sh
node calque-ai.mjs run-wasi program.que --allow read,print --sandbox ./task-files
```

Inside a program, `(read! "input.txt")` reads a text file and `(println! text)`
prints text. Both are normal Calque host operations; `read!` needs `read` and
`println!` needs `print` in `--allow`.

## Compile through direct C

On Linux x86_64 with `cc` or `clang`, compile a validated program to a native
executable:

```sh
sh calque-ai-direct-c.sh program.que build/program
./build/program/main
```

The generated C source stays at `build/program/main.c`. Direct C is an
experimental, unsandboxed optimization path and uses the host compiler. Do
not use it for untrusted code; use the portable runner first for correctness
checks and safety diagnostics.

## Offline book

`docs/src/SUMMARY.md` is the table of contents for the full bundled book source.
The source programs included by book chapters live in `examples/demo/`. The
online copy is optional: <https://at-290690.github.io/rust-lisp/>.
