# Calque AI direct-C bundle

This Linux x86_64 bundle contains the experimental Que direct-C compiler. It
does not use Node.js, Wasm, Binaryen, or wasm2c. It does require a host C
compiler (`clang` or `cc`).

## Programming philosophy

Calque is a functional-first, statically typed Lisp.

Coding agents must follow the functional-first programming philosophy described in `CALQUE-AGENT-GUIDE.md`.

Prefer pure functions, immutable bindings, algebraic data types, exhaustive pattern matching, pipelines, function composition, and declarative collection transformations.

Imperative loops and mutation are secondary tools. Use them only when explicitly requested or when performance optimization justifies them.

Do not default to imperative programming simply because it is more familiar.

**Correctness first. Functional by default. Imperative when necessary.**

## Using this with ChatGPT or another coding AI

Upload the ZIP unchanged and ask the AI to extract it and read this file
before use. This is a Linux x86_64 performance bundle, not the portable
default. Ask the AI to validate a program with `calque-ai-runner.zip` first
when safety diagnostics or full portable-language behavior matter.

Build a completed Calque program with:

```sh
sh calque-ai-direct-c.sh program.que build/program
./build/program/main
```

The generated `build/program/main.c` is retained for inspection. Direct C uses
the host's compiler and has no capability sandbox, so it must not be used to
run untrusted programs.

It includes the matching `que-lib.lisp` standard library. The launcher loads
that library automatically, so ordinary helpers such as `map`, `filter`,
`fill`, and `sort` work immediately after extracting the archive. Set
`QUE_LIB_PATH` only when deliberately testing a different library file.

Maintainers can verify an extracted bundle on a Linux x86_64 host with:

```sh
./scripts/test-ai-direct-c-bundle.sh /path/to/calque-ai-direct-c-linux-x86_64
```

The smoke test clears `QUE_LIB_PATH` and compiles an indirect `map` call, so
it verifies both the packaged library and general function-value dispatch.

Compile a Que program to a native executable:

```sh
sh calque-ai-direct-c.sh program.que build/direct
./build/direct/main
```

The generated C source is retained as `build/direct/main.c` for inspection.

The launcher defaults to the platform `cc` compiler, which is typically GCC
on Linux and avoids Clang installations missing the LLVMgold LTO plugin. Set
`CC` explicitly when another toolchain is wanted, for example `CC=clang`.

This is an optimization experiment rather than a replacement for the portable
Wasm runner. The direct-C backend currently supports an optimized subset of
Que and compiles with `-O3 -flto -DQ_UNSAFE`; use `calque-ai-runner.zip` to
validate general language behavior and safety diagnostics first. The bundle
smoke test covers escaping closures that capture both a locally allocated
vector and a shared `&mut` vector cell.

It supports scalar/vector/record programs plus payload-enum construction and
`match`, including recursive enum algorithms. Strings use Que's ordinary
`[Char]` representation, so string keys work through the standard `Table` and
`Set` library; `cdr` and fixed-point `Dec` use the same value model as the
portable runtime. BigInt is an ordinary record-and-vector library value on
this path too. StructBigDec construction works, but arithmetic is not yet a
Direct-C conformance guarantee. Top-level Que functions are
first-class on this path: they can be passed through higher-order library
functions such as `map`, `filter`, and `fill` via a typed arity dispatcher.
This is general function-value support, not a separate C implementation of
each library helper. Capturing local lambdas use heap-backed closure
environments for the backend's existing scalar/vector/record/enum subset,
including closures passed to higher-order library functions. Printing a
recursive enum value itself is not implemented yet, but matching it to a
scalar result works.

`print!`, `read!`, `write!`, `stdin!`, `clear!`, `time!`, and `random!` are
available to a Direct-C executable. They use the native process's filesystem
and streams directly—there is no WASI-style capability sandbox on this path.
Use the WASI runner when execution must be sandboxed. Serialization, directory
operations, and streaming read callbacks remain unsupported in Direct-C.
