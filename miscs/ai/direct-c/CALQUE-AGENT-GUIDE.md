# Calque agent guide

Read this before generating Calque. It is deliberately short; use the local
`docs/` directory for the full language reference.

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
addition to this guide: `docs/language/collections.md` and
`docs/compiler/ffi.md`. In particular, strings are `[Char]`, character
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

- `docs/language/tour.md` — the best general starting point.
- `docs/standard-library/by-example.md` — practical functions and examples.
- `docs/compiler/ffi.md` — file I/O, printing, and WASI permissions.
- `docs/reference/pitfalls-and-style.md` — avoid common errors.
- `docs/reference/quick-reference.md` — compact syntax reference.
