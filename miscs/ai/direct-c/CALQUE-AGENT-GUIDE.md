# Calque agent guide

Read this before generating Calque. It is deliberately short; use the local
`docs/src/` directory for the full language reference.

## Functional-first programming philosophy

Calque is a functional-first, statically typed Lisp. When writing Calque code, prefer functional programming as the default approach.

- Prefer immutable bindings and pure functions.
- Use enums and algebraic data types to model domain concepts.
- Use exhaustive pattern matching (`match`) to express decisions and destructure values.
- Prefer pipelines, function composition, and higher-order functions over explicit control flow.
- Prefer declarative collection transformations over manual iteration.
- Use recursion where it naturally expresses the problem.
- Leverage type inference and function contracts to express and verify correctness.

Imperative programming and mutation are supported, but they should not be the default.

Use mutable bindings, destructive collection operations, and imperative loops only when explicitly requested or when optimizing a solution for performance.

When solving a problem, first express the solution functionally. Optimize afterwards if necessary, preserving correctness and the original semantics.

Do not translate imperative algorithms from other languages mechanically into Calque. Think in terms of values, transformations, composition, and types.

**Correctness first. Functional by default. Imperative when necessary.**

- Prefer destructuring directly in lambda parameters rather than accepting a tuple and destructuring it inside the function body.
- Use nested destructuring to extract structured values naturally.
- Prefer destructuring over manual tuple projections such as `fst` and `snd` when it improves readability.
- Avoid unnecessary `do` or `block` wrappers when function bodies already support multiple expressions.

For example, prefer:

```que
(let add
  (lambda ({a b})
    (+ a b)))
```

Instead of:

```que
(let add
  (lambda (pair)
    (let {a b} pair)
    (+ a b)))
```

Use Calque's expressive syntax to eliminate unnecessary intermediate bindings and boilerplate. Aim for concise, declarative, idiomatic functional code.

## The essential model

Calque is a statically typed, expression-oriented Lisp. A file is already a
sequence of top-level forms: **do not wrap a whole file in `(do ...)`**.
The final top-level expression is the program result.

```que
(let greeting "hello")
(let answer (+ 20 22))
answer
```

Use parentheses for calls, vectors for ordered collections, and braces for
tuples/record-shaped values:

```que
(+ 1 2)
[10 20 30]
{ "Ada" 37 }
(get 1 [10 20 30]) ; 20
```

## Functions, conditions, and loops

```que
(let square
  (lambda (x)
    (* x x)))

(if (> (square 5) 20)
    "large"
    "small")

(let total 0)
(loop i (< i 10)
  (alter! total (+ total i)))
total
```

Function bodies, `while`, and `loop` sequence their body forms. Use `block`
when a branch or loop body needs a local lexical scope:

```que
(if ready?
    (block (let message "ready") message)
    "waiting")
```

## Collections and data pipelines

The usual transform helpers take their data last, so pipelines read naturally:

```que
(|> [1 2 3 4 5 6]
    (select (lambda (x) (= (% x 2) 0)))
    (map (lambda (x) (* x x))))
; [4 16 36]
```

For mutation use `mut`, `alter!`, `set!`, `push!`, `pop!`, and `empty!`.
Guard indexed access or rely on facts the checker can establish:

```que
(if (in-bounds? i xs)
    (get i xs)
    0)
```

## Files and output in the portable runner

`read!` and `println!` are supported only when their WASI permissions are
granted. This is the standard pattern for an Advent of Code task:

```que
(let input (read! "input.txt"))

(let solve
  (lambda (text)
    ; return a value, usually an Int, vector, or string
    (length text)))

(println! (Integer->String (solve input)))
```

Run it from the bundle directory, with `input.txt` inside the sandbox folder:

```sh
node calque-ai.mjs check task/day1.que
node calque-ai.mjs run-wasi task/day1.que --allow read,print --sandbox ./task
```

`println!` takes text. Convert an `Int` with `Integer->String`.

Before an Advent of Code or file-processing task, read these local pages in
addition to this guide: `docs/src/language/collections.md` and
`docs/src/compiler/ffi.md`. In particular, strings are `[Char]`, character
comparison uses `=#`, and file I/O is capability-gated.

## Required workflow

1. Read the appropriate local book pages before inventing syntax or APIs.
2. Create a small `.que` file and run `check`.
3. Run `--debug` while developing:

   ```sh
   node calque-ai.mjs run program.que --debug
   ```

4. Use `run-wasi` with only the requested capabilities for file I/O.
5. Query the installed library instead of guessing:

   ```sh
   node calque-ai.mjs --help
   bin/que --help
   node calque-ai.mjs lib names 'Table/*'
   node calque-ai.mjs lib types 'map*'
   node calque-ai.mjs lib source split/lines
   ```

6. Use the direct-C compiler only after the portable runner is correct. It is
   an experimental Linux x86_64 optimization path:

   ```sh
   sh calque-ai-direct-c.sh program.que build/program
   ./build/program/main
   ```

If the user requests code only, return a single complete `.que` code block.
Do not include a prose preface, a language label outside the fence, a summary,
or an explanation unless they ask for one.

## Where to look next

- `docs/src/language/tour.md` — the best general starting point.
- `docs/src/standard-library/by-example.md` — practical functions and examples.
- `docs/src/compiler/ffi.md` — file I/O, printing, and WASI permissions.
- `docs/src/reference/pitfalls-and-style.md` — avoid common errors.
- `docs/src/reference/quick-reference.md` — compact syntax reference.
