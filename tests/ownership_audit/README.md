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

## Measuring managed object lifetimes

Use the release compiler from the steps above. The CLI flag works without
Cargo features. For Wasm compilation it selects WASI so the program can
write a report to stderr. For C, pass the flag when building the executable.

```sh
target/release/que program.que --debug-rc
target/release/que compile-c program.que --debug-rc --out /tmp/que-example
/tmp/que-example
python3 tests/ownership_audit/test_debug_rc.py
python3 tests/ownership_audit/replay.py --debug-rc
python3 tests/ownership_audit/followup.py --debug-rc
python3 tests/ownership_audit/scaling.py --debug-rc
```

On normal completion the program writes one `QUE_RC ` line followed by JSON
on stderr. The driver checks stdout as usual, validates the report and stores
it under `rc` for each backend in `runs.jsonl`. An absent or inconsistent
report fails the check. Traps and forced exits may prevent reporting.

- `allocations` counts new managed objects, including reused storage slots.
  `deallocations` counts objects whose reference count reached zero.
- `retains` and `releases` count reference operations. Each new object
  starts with one owner, which does not contribute to `retains`.
- `peak_live` is the highest number of simultaneously live objects.
  `live` is the number still live at exit, including any cached globals
  or program results. A positive number alone cannot establish a leak.
- `by_type` groups allocations by runtime representation. Vectors include
  strings, views and packed vectors. Records include boxed enum values.
  Tuples count according to their backing representation. Closures count
  when allocated. Immediate function tags, raw buffers and allocator slabs
  are outside these counts.

Wasm result formatting creates managed temporaries. Use `--no-result` for
Wasm and `--silent` for C to skip output formatting. The focused test uses
these options to check exact counts for a closure, a record and two vectors.
It also checks that ordinary generated code contains no reporting hooks.

### Instrumented results on 29 December 2026

The 655 runtime cases passed in each mode after the closure fixes.
All 1,965 reports validated and
the 24 negative controls produced the expected diagnostic. The table sums
events over separate processes. The peak column shows the largest single
process peak. Checked and optimised Wasm produced identical counters for
each case. The table follows the same corpus across three builds.

| Backend | Allocations | Deallocations | Retains | Releases | Max peak | Cases with live objects at exit |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Checked Wasm before | 7,040 | 5,710 | 2,465 | 7,903 | 45 | 512 |
| Optimised Wasm before | 7,040 | 5,710 | 2,465 | 7,903 | 45 | 512 |
| Native C before | 2,660 | 595 | 3,602 | 2,900 | 43 | 609 |
| Checked Wasm after scalar fixes | 7,040 | 5,713 | 2,465 | 7,906 | 45 | 509 |
| Optimised Wasm after scalar fixes | 7,040 | 5,713 | 2,465 | 7,906 | 45 | 509 |
| Native C after scalar fixes | 2,660 | 612 | 3,602 | 2,923 | 43 | 607 |
| Checked Wasm after managed fixes | 7,040 | 5,733 | 2,471 | 7,949 | 45 | 501 |
| Optimised Wasm after managed fixes | 7,040 | 5,733 | 2,471 | 7,949 | 45 | 501 |
| Native C after managed fixes | 2,660 | 612 | 3,544 | 2,923 | 43 | 607 |

The release compiler after the scalar closure fixes had SHA-256
`4916738c53225a938b3792c45fd28cb1e328225f1fe32feff5de122a7ca79dc9`.
The 15 native cases that timed out during a concurrent build all passed
when the suites ran separately from compilation.

### Closure lifetime regression checks

The scaling suite runs 10, 100, 1,000 and 10,000 iterations. Each program
returns a scalar. The table shows peak live objects and live objects at
exit after the fixes for 10,000 iterations with normal output formatting.

| Loop workload | Wasm peak / exit | C peak / exit |
| --- | ---: | ---: |
| Temporary vector | 2 / 0 | 1 / 0 |
| Temporary record | 2 / 0 | 1 / 0 |
| Retain all rows until the loop ends | 10,001 / 0 | 10,001 / 0 |
| Call a fresh closure once | 2 / 0 | 1 / 0 |
| Call a fresh closure twice | 2 / 0 | 1 / 0 |

Before the fixes, calling each closure once left 10,000 closures live on
both backends. Calling each closure twice left 10,000 live on Wasm. The
optimizer folds the single-use binding into `((make i))`. Both backends now
release the temporary after calling it in this scalar workload. With two
uses the binding survives optimisation. Wasm now counts calls as uses when
deciding when to move or release a local. If two local names each own a
reference to the same closure, scalar return cleanup releases both owners.

`test_debug_rc.py` checks that both loops return the expected sum, peak at
no more than two live objects and finish at zero for all four sizes. It also
exercises aliases and nested calls that need temporary storage to evaluate
arguments.

### Temporary closures returning managed values

The next five workloads immediately invoke a closure and mutate the returned
vector before reading it. The mixed case alternates between returning a
captured vector and constructing a new one. The same programs ran with the
scalar fixes above and with the managed return fixes. Both Wasm modes agreed
at 10,000 iterations.

| Returned value | Wasm live before | C live before | Wasm peak / exit after | C peak / exit after |
| --- | ---: | ---: | ---: | ---: |
| Captured argument | 20,000 | 10,000 | 2 / 0 | 2 / 0 |
| Newly allocated vector | 10,000 | 10,000 | 2 / 0 | 2 / 0 |
| Vector local to the factory | 10,000 | 10,000 | 2 / 0 | 2 / 0 |
| Row from a captured vector | 20,000 | 10,000 | 3 / 0 | 3 / 0 |
| Mixed conditional | 20,000 | 10,000 | 3 / 0 | 3 / 0 |

Wasm retains a borrowed result before releasing the temporary closure.
A factory that constructs a closure retains its captures, so the caller
can release temporary arguments after the factory returns. C recognises
the owned result of the generated closure worker and avoids an extra retain.
For mixed conditionals each backend decides which reference to retain
inside the selected branch.

The focused tests require a peak of at most three objects and zero live
objects at exit for these five workloads at every size. At this stage the
scaling suite covered 40 programs and 120 backend checks. The release
compiler used for the managed return measurements had SHA-256
`933176fc2aadd68f486b56ce6ff8dee1543a35073a7ecb00bf432c2a6862497f`.

Across the original 655 cases, 14 programs finished with fewer live
objects on Wasm after the managed return fixes. No case finished with
more on any backend. C performed 58 fewer retains on that corpus. The
five new workloads also passed at 10,000 iterations without instrumentation.

The compiler can establish ownership here from a known factory and the
returned lambda. Wasm still keeps a temporary callable alive if it cannot
determine whether an indirect call returns a borrow. The measured bounds
apply only to the tested workloads.

### Indirect closure calls

Eight additional workloads pass a closure or its factory through a helper
or an immutable local alias. Each path returns either a captured vector or
a newly allocated vector. The caller mutates the result and reads its first
element on every iteration. The expanded scaling suite runs 72 programs
across three backends for 216 checks.

The table shows live objects at exit after 10,000 iterations. The preceding
managed return build supplies the baseline. Both Wasm modes agreed.

| Path | Result | Wasm before | C before | All modes after |
| --- | --- | ---: | ---: | ---: |
| Callback parameter | Captured | 20,000 | 10,000 | 0 |
| Callback parameter | Fresh | 20,000 | 10,000 | 0 |
| Identity helper | Captured | 10,000 | 10,000 | 0 |
| Identity helper | Fresh | 10,000 | 10,000 | 0 |
| Factory parameter | Captured | 20,000 | 10,000 | 0 |
| Factory parameter | Fresh | 10,000 | 20,000 | 0 |
| Adjacent alias | Captured | 0 | 10,000 | 0 |
| Adjacent alias | Fresh | 10,000 | 10,000 | 0 |

The shared optimiser exposes the immediate call when a known wrapper
forwards its parameters exactly once and in order. It can also combine
adjacent single-use local bindings with their invocation. This lets both
backends apply their existing temporary closure cleanup. The focused tests
check shadowing, repeated calls, argument order and intervening mutation.

All eight new workloads peaked at two live objects on the release build
with SHA-256 `64ef292229deb171748c0123e9e2ce12f1da3a51eb080973ece8abca17185703`.
These results do not establish bounds for arbitrary callbacks selected
at runtime or for runs with optimisation disabled.

### Runtime-selected callbacks

The selection workloads alternate between callbacks that return a captured
vector and callbacks that allocate a new vector. They read the same capture
again two iterations later. At ten iterations the expected sum is 50.
Before the fix, direct selection through a branch or a vector returned 66
in Wasm. The C backend could produce the right sum while retaining results.

The tests call each selection directly and through a local binding. Two
more workloads select a binary function or a pair of nested unary lambdas
from a vector and supply both arguments together. The latter needs a
temporary closure until the second call has acquired its result.

| Selection | Peak live objects |
| --- | ---: |
| Two temporary closures | 2 |
| Stored closure or function tag | 3 |
| Two stored closures or a stored and a temporary closure | 4 |
| Vector or record lookup | 5 |
| Binary callback | 5 |
| Curried callback | 6 |

Checked Wasm, optimised Wasm and C agreed at 10, 100, 1,000 and 10,000
iterations. All 14 selection workloads ended with zero live objects.
The full scaling run passed 384 checks across 128 programs. Running
the 10,000-iteration selection cases without counters passed 42 checks.
The release compiler SHA-256 was
`3756440cf16fd367a06ffb8c9fe5db07be16eb200b580c1b44b9f5480afc0796`.

The curried case covers a unary lambda that directly returns another unary
lambda. Longer chains and callbacks returned through arbitrary helpers
remain outside this measurement.

### Deeper curried callbacks

A vector lookup can select workers with the same function type but different
parameter lists. A three-argument call to three nested unary lambdas used to
trap in Wasm and reference an undeclared dispatcher in C. Both backends now
use the parameter lists of directly returned lambdas to split the arguments.
Each stage keeps its closure alive through the remaining calls.

The expanded scaling suite passed 456 checks across 152 programs on release
compiler SHA-256
`58a7a71b9b4a4462a653d03c89509e03dd2c5f3d2f92225c22dd4d6a97950e6f`.
All 20 selection workloads ended with zero live objects. Peak counts stayed
constant from 10 to 10,000 iterations in both Wasm modes and native C.

| New workload | Peak live objects |
| --- | ---: |
| Three arguments in one call | 5 |
| Unary then binary, returning a capture | 6 |
| Binary then unary, returning an integer | 6 |
| Three unary calls, returning a capture | 7 |
| Four unary calls, returning a capture | 8 |
| Three unary calls, allocating a vector | 8 |

A separate regression alternates a flat worker and three nested unary
lambdas at one call site. Supplying all arguments together exercises the
dispatcher. Partial applications and lambdas returned through arbitrary
helpers require separate coverage.

### Callbacks passed through helpers

The layered workloads read the returned vector once so the optimiser can
inline the caller. The earlier two-use cases kept a local binding alive
and missed leaks when that binding disappeared. The new tests cover a
delegating invocation, a forwarded factory, a callback selected from a
vector and a helper that chooses between two stored callbacks.

| Helper path | Peak for captured vector | Peak for fresh vector |
| --- | ---: | ---: |
| Delegating invocation | 2 | 2 |
| Forwarded factory | 2 | 2 |
| Vector lookup | 5 | 4 |
| Conditional choice | 4 | 3 |

All three modes agreed at each loop size. All 184 scaling programs ended
with zero live objects across 552 checks on release compiler SHA-256
`63c755bcfef11f5fe328d485dd74d9031fa7deb9239e82f7ecfbd07e8aafa07c`.
The 584 replay and 71 follow-up programs had the same exit counts as the
runtime-selection checkpoint in each mode.

The forwarding rewrite requires the same parameters exactly once and in
order. The C inline-block cleanup covers statements, numeric literals and
known scalar locals. Blocks returning potentially borrowed values still
require separate ownership analysis.

### Partial applications and escaping callbacks

The partial workloads bind a prefix of a function's arguments and invoke
the resulting callback twice. In the escape cases a helper returns the
callback before either use. The vector-result cases keep both results live
until they have been read. The vector-argument case captures a temporary
vector alongside the original callable.

Before this change, direct C applied a binary worker to one argument and
reported an arity error. Wasm could return the expected sum while retaining
the original callable, an intermediate closure or a newly allocated result
vector on every iteration.

| Partial application | Maximum live objects |
| --- | ---: |
| Named function | 2 |
| Temporary callback or returned partial | 3 |
| Returned partial of a curried callback | 4 |
| Vector selection, local alias, captured result or two supplied arguments | 6 |
| Curried selection, successive partials or a vector argument | 7 |
| Conditional selection or two fresh vector results | 8 |

The maxima cover both Wasm modes and direct C. The named function peaked
at one object in C. These tests exercise fully typed call sites with one
or two supplied arguments. They do not establish bounds for arbitrary
polymorphic partials or partials of host functions.

Release compiler SHA-256
`1b5a14708138b96652f2a121ca7739200a612fb3271e073c910b9fd3a5258a4b`
passed 708 scaling checks across 236 programs. Every run finished with
zero live objects. The 13 partial workloads also passed 39 checks without
counters at 10,000 iterations. Eight replay and 30 follow-up cases timed
out during concurrent builds and passed on single-worker retries. None of
the 655 programs showed an increase in exit counts against the preceding
helper checkpoint.

### Multiple captures and polymorphic callbacks

Four workloads capture two distinct vectors, the same vector twice, two
vectors in nested callbacks, or a vector alongside another closure. Three
more instantiate the same definition with an integer and a vector, using
a direct partial, a forwarding helper or a closure factory. The integer
starts at 65,536 to exercise values in the Wasm heap address range. The
vector is mutated through one result and read again through a second call.

The original C factory reused one closure worker for both concrete types,
leaving 9,999 objects live after 10,000 iterations of the single-read probe.
A direct partial could instead release a borrowed vector twice while
reporting zero live objects. The focused tests now check the reference
balance for these workloads as well as the final object count.

| Captures or callback | Peak live objects |
| --- | ---: |
| Same vector twice | 2 |
| Two vectors | 3 |
| Vector and callback | 4 |
| Nested callbacks | 5 |
| Polymorphic direct partial, forwarded partial or factory | 3 |

All 792 scaling checks passed across 264 programs with release compiler
SHA-256 `fa98c3c5c63d5a8301bfff0bb5c90778b0f98e6158cb9e40d9b9017b7ec49ddc`.
For the seven new workloads all three modes agreed at every size from 10
to 10,000 iterations. Each finished with zero live objects and releases
equal to allocations plus retains. The Wasm factory coverage is for a
directly returned closure capturing parameters. Factories with arbitrary
intervening computations and unresolved higher-order calls need separate
coverage.

### Ownership with typed optimisation disabled

Run `python3 tests/ownership_audit/scaling.py --unoptimized --debug-rc`
to exercise Wasm and C with `QUE_DEBUG_DISABLE_OPTS=1`. The Wasm run also
disables devirtualisation and proof-based code generation. The native C
compiler keeps its usual flags. Both backends still lower forwarding
wrappers so that ownership of immediately invoked callbacks is visible.

The 264 scalar-returning programs cover 66 workloads at four sizes. With
`--debug-rc`, scaling fails if any object remains live at exit or if releases
differ from allocations plus retains. Other suites can return managed
values or hold cached globals and do not impose this exit condition.

At 10,000 iterations, both backends peaked at eight live objects for
`partial-escape` and three for `polymorphic-forward`. The `retained` workload
keeps each row until the collection goes out of scope, peaking at 10,001
objects. All three workloads finished at zero.

### Polymorphic closure factories with local computations

Seven more workloads call the same factory with an integer starting at
65,536 and a vector. Both fit in an integer slot, so the compiler must use
the concrete type to decide which captures to retain. The caller mutates
the vector through one result and checks it through a second call.

A minimal example of the binding that exposed this problem is

```lisp
(let make (lambda (x) (let saved x) (lambda (n) saved)))
(let run (lambda (i)
  (let f (make (+ 65536 i)))
  (let g (make [i]))
  (let row (g 0))
  (+ (f 0) (get 0 row))))
(run 7)
```

In the loop test, C tried to retain the integer through the local alias.
Wasm left one object live after ten iterations. C now uses the local types
of each emitted function. Wasm specialises statically resolved factory
calls before choosing capture layouts. The tests also cover a local
computation, a conditional alias, a nested vector, two forwarding paths
and multiple captures.

Run the focused checks after a release build with

```sh
python3 tests/ownership_audit/scaling.py --debug-rc --filter polymorphic-factory
python3 tests/ownership_audit/scaling.py --debug-rc --filter polymorphic-factory --unoptimized
python3 tests/ownership_audit/test_debug_rc.py
```

The expanded suite covers 75 workloads at four sizes across five modes.
All 1,500 scaling checks passed with release compiler SHA-256
`d67af2c842ed1322c63f121d8fcaef9edd9096c260d2a4389972b30585aa6f5c`.
Twelve native checks exceeded the 15-second timeout during concurrent
builds and passed on a two-job retry with the same compiler and inputs.
The 584 replay and 71 follow-up programs also passed
across all five modes, for another 3,275 execution checks. Together these
account for 4,775 distinct checks. All 1,500 scaling runs ended with zero
live objects and releases equal to allocations plus retains.

The seven new workloads peaked at three live objects, or five for the
wrapped vector, and ended at zero. The separate debug tests exercise
`length` on a temporary and on a shared vector, then read callback results
with `car`, `length` and `get`. Another test binds a user function named
`__factory_0` and passes it to a parameter that shadows a global factory.
The callback must take precedence over the global. Both C modes originally
returned 17 for that case. All five modes now return 22.

### Selecting a closure factory at runtime

The two `dynamic-factory` workloads select a unary function that returns
a unary closure. One uses `if` and the other uses `get` on a vector literal.
Both alternate factories, pass integers and vectors through the same code,
and mutate the captured vector between calls.

Originally C treated the two function arrows as a single two-argument call
and failed at runtime. Wasm returned the correct total of 655480 after ten
iterations but left 45 objects live for the branch and 65 for the lookup.

For a local selector immediately followed by a tail call to the selected
factory, the compiler now preserves the arity of each known target.
The selector runs once. A vector lookup reads a position from a vector of
integer tags using the original index, so checked execution retains the
bounds check. Each branch invokes its target directly. Wasm specialises
the selected factories with the concrete argument types before releasing
temporary arguments. The ownership check requires every branch to return
a fresh closure.

Run just the original ten-iteration examples or the scaling checks with

```sh
python3 tests/ownership_audit/dynamic_factories.py --debug-rc
python3 tests/ownership_audit/dynamic_factories.py --debug-rc --unoptimized
python3 tests/ownership_audit/scaling.py --debug-rc --filter dynamic-factory
python3 tests/ownership_audit/scaling.py --debug-rc --filter dynamic-factory --unoptimized
```

Both selection workloads passed all 40 checks through 10,000 iterations.
Peak usage stayed at or below three live objects across all five modes.

The focused tests also use factories with distinct results, a three-way
lookup and an out-of-bounds index in checked Wasm. This coverage does
not establish ownership for arbitrary function values loaded from mutable
collections or passed through unknown callbacks.
