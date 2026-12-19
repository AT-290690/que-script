# Calque AI bundle for Linux x86_64

This bundle is designed to be uploaded directly to ChatGPT or another coding
AI with a Linux terminal. It contains two Calque execution paths and their
matching tools:

- `calque-ai.mjs` — the portable Node/WebAssembly runner for checking,
  formatting, explaining, and safely running pure Calque programs.
- `calque-ai-direct-c.sh` — the experimental native direct-C compiler for
  completed performance-sensitive programs.

## Start with the portable runner

Extract the ZIP, read this file, and validate a program before using the
native backend:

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
no filesystem, stdin, network, or FFI access. If a task needs supported file
I/O, grant only explicit WASI capabilities and a narrow guest directory:

```sh
node calque-ai.mjs run-wasi program.que --allow read,print --sandbox ./task-files
```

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

## Book
Lear more about by reading the [Calque Book](https://at-290690.github.io/rust-lisp/)