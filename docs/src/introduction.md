# Introduction

Calque is a statically typed Lisp for writing scripts. I built it to find out
how much a compiler can tell me about a program’s safety while I’m still
writing it.

Take `(map square xs)`. I want to write those three words and have the
compiler point to that call if the numbers in `xs` might be too large to
square. I also want to be able to follow the code all the way down to the
loop that runs it.

— Anthony Tonev

## Discover Calque in five minutes

Run the first example in the [playground](https://at-290690.github.io/rust-lisp/que/#editor)
or save it as `tour.que` and run `que tour.que` after [installation](installation.md).
Each Calque example below is a complete program.

### Follow the data

What’s the sum of the squares of the even numbers from 1 to 6?

```que
(|> [1 2 3 4 5 6]
    (filter even?)
    (map square)
    (sum))
; 56
```

Read it from top to bottom. The even numbers are `[2 4 6]`. Squaring them
gives `[4 16 36]`. Adding those gives `56`. The [pipeline](language/pipelines.md)
passes each result as the last argument of the next call, so `(map square)`
receives both a function and a vector.

Where does the loop live? Look inside
[`sum`](https://github.com/AT-290690/que-script/blob/fb2dbd13cf440c42a0bbc68d0db07bbca4bd9393/lisp/fp.que#L284-L291).
It’s written in Calque and updates a local running total. Callers can use
`sum` without thinking about the index or accumulator. The implementation
can use [explicit mutation](language/mutation.md) without changing its input.

### Change one number

Replace the final `6` with `50000`. Both programs still have the inferred
result type `Int`. Now run the modified program in strict mode.

```sh
que tour.que --strict-debug
```

In the editor, put `; use-strict-errors!` on the first line instead.
The compiler flags **`(map square)`** before the program runs. The number
50,000 passes the evenness test, and its square, 2,500,000,000, exceeds
the largest signed 32-bit integer, 2,147,483,647.

Try `346` in the same position. The verifier can bound the inputs to
`square` and the warning goes away. With an unknown input, the same
warning can mean the compiler lacks enough information to prove safety.
[Correctness analysis](language/correctness.md) explains what it can infer
and how to inspect a warning.

### Give failure a type

What if large values are legitimate input? Here the caller gets a result
for every number, including the ones that cannot be squared safely.

```que
; use-strict-errors!
(enum Square (Squared value Int) Overflow)

(let try-square
  (lambda (x)
    (if (*/safe? x x)
        (Squared (* x x))
        Overflow)))

(let describe
  (lambda (result)
    (match result
      (Squared n) (Integer->String n)
      Overflow "too large")))

(map describe (map try-square [12 50000]))
; ["144" "too large"]
```

The guard `*/safe?` checks whether the multiplication fits. Inside the
true branch the verifier knows why `(* x x)` is safe. Hindley–Milner
[inference](language/type-inference.md) gives `try-square` the type
`Int -> Square`. The first `map` produces a vector of results. The second
turns each result into text.

Remove `Overflow "too large"` from `match`, leaving the closing parentheses
in place. The compiler reports `non-exhaustive match on Square: missing Overflow`. That’s the benefit of a [closed enum](language/enums.md)
here. A failed calculation can never be mistaken for a successful zero.

### Look inside the compiler

Restore the original six numbers in `tour.que`. These commands let you
inspect the program at three stages without running it.

```sh
que tour.que --emit source --out expanded.que
que explain tour.que --opt
que tour.que --opt --emit wat --out tour.wat
```

At the end of `expanded.que` you’ll find
`(sum (map square (filter even? (vector 1 2 3 4 5 6))))`.
The pipeline has become ordinary nested calls. The compiler
[infers types](https://github.com/AT-290690/que-script/blob/fb2dbd13cf440c42a0bbc68d0db07bbca4bd9393/eclisp/src/infer.rs)
and [checks safety properties](https://github.com/AT-290690/que-script/blob/fb2dbd13cf440c42a0bbc68d0db07bbca4bd9393/src/static_analysis.rs). The [optimizer](https://github.com/AT-290690/que-script/blob/fb2dbd13cf440c42a0bbc68d0db07bbca4bd9393/src/op.rs)
rewrites the typed program before the
[WebAssembly backend](compiler/webassembly.md) generates code.

Start with the result type and correctness findings in `que explain`.
Then look at the allocation counts. They give you a concrete way to ask
what the functional pipeline costs. The report describes the generated
code. Measuring runtime still takes a benchmark.

### Test the compiler itself

What should happen to a row when you clear the vector that held it?

```que
(let f (lambda (q)
  (let r q)
  (let x (get 0 q))
  (empty! r)
  [x]))
(f [[1]])
; [[1]]
```

This is a [reduced regression case](https://github.com/AT-290690/que-script/blob/fb2dbd13cf440c42a0bbc68d0db07bbca4bd9393/tests/ownership_audit/minimized/alias-clear.que)
from the ownership audit. The names `r` and `q` refer to the same outer
vector. Clearing it removes its reference to the inner row, but `x` still
needs that row. The compiler must keep it alive.

Run this example with `--debug` and you’ll also see a warning at
`(get 0 q)`. This call supplies a row, but the function itself accepts an
empty vector too. The test checks what happens to the row on this input.
The verifier asks whether the read is safe for every input the function accepts.

The original audit covered 677 programs. One class of failures involved
mutations through aliases changing values read earlier. Today the
[ownership tests](https://github.com/AT-290690/que-script/tree/fb2dbd13cf440c42a0bbc68d0db07bbca4bd9393/tests/ownership_audit)
compare results against expected values across checked Wasm, optimized
Wasm and native C. Separate checks count live objects, retains and releases.
A program can print the right answer and still leak memory.

### Read the same pipeline in Clojure

```clojure
(->> [1 2 3 4 5 6]
     (filter even?)
     (map #(* % %))
     (reduce +))
; 56
```

Both pipelines pass the collection last. Clojure’s `filter` and `map`
produce lazy sequences here. Calque’s collection functions are eager and
return vectors. That distinction matters if you only need the first result.

For a different view, paste the original Calque program into the
[transpiler](https://at-290690.github.io/rust-lisp/que/#transpilers)
and select Clojure. Compare the generated code with the hand-written
version above. The experimental
[Clojure backend](https://github.com/AT-290690/que-script/blob/fb2dbd13cf440c42a0bbc68d0db07bbca4bd9393/miscs/transpilers/clojure.rs)
emits source with helpers for Calque operations such as vector mutation.
It supports a subset of the language and does not provide the Wasm
runtime’s safety checks.

## Where to go next

[Getting started](getting-started.md) walks through your first script.
For more depth, explore the [language tour](language/tour.md) or read about
[memory management and ownership](language/memory.md).

> **Why `que`?** Calque is the language and toolchain name. The command is
> `que`, source files end in `.que`, project configuration lives in
> `que.toml`, and the language server is `quelsp`.

### What Calque provides

- Hindley–Milner type inference, polymorphic functions, and explicit `sig`
  declarations where a boundary needs a known type.
- Lexical closures, recursion, partial application, macro expansion, and
  data-last functional APIs.
- Mutable locals and mutable vectors with direct loop constructs.
- Deterministic reference-counted memory for vectors, tuples, and closures;
  source-level reference cycles are rejected.
- Fixed-size `Int` arithmetic, fixed-point `Dec`, and compact closed enums.
- Static warnings for likely out-of-bounds access, empty-vector operations,
  unsafe arithmetic, and termination facts that could not be proven.
- WebAssembly output that runs through an external WASI runtime, plus an
  optional wasm2c/native-C repository path for ahead-of-time native binaries.
- The `que` command, formatter, language servers, and editor integrations.

## Status and compatibility

Calque is pre-1.0. It has a substantial regression and differential test suite,
but the language and standard-library API may still evolve. Treat the compiler
version as part of a project’s build input; pin a release for long-lived work.

The rest of this book describes behavior implemented by the repository. For a
live list of library signatures from the compiler you are actually running,
use:

```sh
que --lib types
que --lib types 'Table/*'
que --lib source Table/get
```
