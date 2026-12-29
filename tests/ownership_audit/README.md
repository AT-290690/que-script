# Ownership audit

These tests compare the output of the checked Wasm, optimised Wasm and native
C backends with expected values. Wasmtime runs the Wasm programs. The C checks
compile and run a fresh native executable for each case.

## Reproduce the checks

The checks use Python 3, Cargo, Wasmtime and a C compiler. From the repository
root, build the library and compiler, then run the two suites.

```sh
./scripts/bake.sh
cargo build --release --bin que
python3 tests/ownership_audit/replay.py
python3 tests/ownership_audit/followup.py --repeat 2
```

The drivers use only the Python standard library. They check the library
against `baseline.json`, trying the local snapshot, the compiler directory
and `dist/que-lib.lisp` in order. Use `--que PATH` or `--lib PATH` to select
a specific build.

Each run gets a fresh directory under `tests/ownership_audit/work/`. The
scripts print its path and exit with a nonzero status on failure. Inspect
`summary.json` for failed cases and modes, `runs.jsonl` for individual outputs
and `rejections.jsonl` for negative controls. The 15-second timeout applies to
each subprocess. Use `--jobs 1` on a busy machine.

To inspect the generated inputs without running the compiler, or rerun one
case, use

```sh
python3 tests/ownership_audit/replay.py --generate-only
python3 tests/ownership_audit/followup.py --generate-only
python3 tests/ownership_audit/replay.py --filter '^minimized/alias-clear$'
```

## What is kept in Git

- `boundary/` and `minimized/` contain 41 small, readable programs and their expected outputs.
- `generate.py` reconstructs the remaining 636 original programs. It uses
  deterministic Python models and the shared Rust fixtures in
  `tests/fixtures/first_class_functions.rs`.
- `baseline.json` records the original compiler and library hashes, each
  suite's digest, the original failure groups and the expected pilot rejections.
  Each digest covers case names, source text and expected values. Changes to
  any of them fail verification before the compiler runs.
- `replay.py` and `followup.py` select the cases. Both use `run.py` to write
  inputs, invoke each backend and compare output. Local compiler snapshots,
  generated inputs, raw logs and archived runs stay out of Git.

## Baseline

The original 844 trials covered 677 programs across 11 suites.
Of the 584 main cases, 456 originally passed. The other 128 fell into seven groups.

| Group | Cases | Original behaviour |
| --- | ---: | --- |
| W1 | 32 | A mutation through an alias changed an earlier vector projection |
| W2 | 11 | A returned projection lost its value after a wrapper call |
| W3 | 8 | Calling a mapped zero-argument closure trapped |
| C1 | 27 | Captures and shadowed names produced wrong values or native crashes |
| C2 | 16 | Nested vectors and queues used inconsistent element storage |
| L1 | 23 | C compilation rejected local functions |
| L2 | 11 | C compilation rejected nested higher-order calls |

The replay runs all 584 cases once by default. The group names in its
summary describe the original outcomes. The `failures` list describes the
current run.

## Follow-up coverage

Of the 86 pilot files, 38 duplicate the main suite. Another 24 are valid
variants with a different parameter order. The remaining 24 mutate a non-final
parameter. The follow-up checks that type inference rejects those 24 with the
specific mutation diagnostic.

Six reductions used the reserved name `clear!` and one used the macro name
`apply`. The follow-up renames those helpers in temporary copies. Those checks
exercise callback and alias semantics without relying on a change in the
language's name-resolution rules.

The 71 follow-up runtime cases include the 24 valid pilot variants, seven
renamed examples and 40 additional cases. The new combinations cover both
branches of a conditional alias, independent captured rows with a shadowing
global, and mutation of one nested row in collections of different widths.
The repeat count applies to runtime cases. Negative controls run once.

The combined 655 runtime cases contain 645 distinct source texts after
trimming outer whitespace. Passing checks establish the tested outputs and
termination within the timeout. They do not establish leak freedom or prove
ownership correctness for every program.

## Verified run on 29 December 2026

On macOS arm64 with Wasmtime 41.0.3 and Apple Clang 17, the release compiler
passed all 584 baseline cases once and all 71 follow-up cases three times
(one initial pass and two repeats). This produced 797 matching outputs per
backend, 2,391 in total. All 24 negative controls were rejected as expected.

| Artifact | SHA-256 |
| --- | --- |
| Compiler | `678e22e646651968058a85dabfe8b7a874e0fcd44ef800c4be01baac38b0614f` |
| Library | `03c8218dc137bab0f2849b5e1fb1429c5ba3cf967a2452185d855a54b7add12c` |
