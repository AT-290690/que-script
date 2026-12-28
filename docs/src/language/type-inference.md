# Inference and signatures

Calque infers types for ordinary bindings and generalizes them where valid. Start
without annotations:

```que
(let id (lambda (x) x))
(let pair-with (lambda (left right) {left right}))
```

The compiler rejects inconsistent uses before code generation.

## `sig`

Use `sig` immediately before a binding when the program crosses a boundary
whose type cannot be inferred from ordinary use, or when you want to state the
binding’s contract:

```que
(sig parse/int! ([Char] -> Int))
(let parse/int! (lambda (text) (deserialize text)))
```

`deserialize` is the important practical example: serialized characters do not
contain enough static information for the compiler to know which decoder to
generate. The signature supplies the expected result type.

```que
(enum Shape Rock Paper Scissors)

(sig restored [[{ Shape Int }]])
(let restored (deserialize saved))
```

### Preconditions with `requires`

`sig` can also attach a pure precondition to a named function. The analyser
assumes that predicate while checking the function body, and asks callers to
establish it before a direct call:

```que
(sig first-safe
  ([Int] -> Int)
  (requires (not (empty? xs))))

(let first-safe
  (lambda (xs)
    (car xs))) ; proven safe by the contract

(first-safe [7]) ; accepted
; (first-safe []) ; strict warning: precondition definitely false
```

The names in the predicate are the lambda's parameter names. A contract is a
static proof aid, not a runtime assertion: it keeps ordinary Calque warnings
useful while letting a function state the invariant it expects from callers.
Use side-effect-free predicates such as comparisons, `empty?`, and `length`.
Contracts reject mutation and host-I/O operations such as `push!`, `empty!`,
`read!`, and `print!`; they describe a fact, rather than running a second
piece of program logic. Their predicates are type-checked as `Bool` in the
paired lambda's parameter scope, so a misspelled parameter or `(requires 42)`
is a regular checker error.

An `ensures` clause describes the returned value with the special name
`result`. Calque checks the function body can establish it, then carries the
fact into a direct result binding:

```que
(sig singleton
  (Int -> [Int])
  (ensures (not (empty? result))))

(let singleton (lambda (x) [x]))
(let xs (singleton 7))
(car xs) ; proven safe
```

Only a postcondition the analyser has proved is propagated to callers. As with
`requires`, this is currently static analysis—not a runtime assertion or a
license to remove runtime safety checks.

Postconditions work for scalar facts too. Here the exact result makes the
later division statically safe:

```que
(sig one
  (Int -> Int)
  (ensures (= result 1)))

(let one (lambda (ignored) 1))
(let divisor (one 0))
(/ 12 divisor) ; divisor is proven nonzero
```

Range guarantees can be proved across branches, too:

```que
(sig clamp-zero
  (Int -> Int)
  (ensures (>= result 0)))

(let clamp-zero
  (lambda (x)
    (if (< x 0) 0 x)))
```

`requires` and `ensures` work with `letrec` just as they do with `let`. The
precondition is available while checking the recursive body; recursive calls
are still checked normally, and contracts never remove a runtime safety check.

When termination has independently been established, Calque can use a
recursive function's verified postcondition as an induction hypothesis for
its strictly smaller recursive calls. This is ordinary contract composition,
not a rule for a particular library function. For example, the verifier proves
that this recursive copy preserves length:

```que
(sig mycopy
  ([T] -> [T])
  (ensures (= (length result) (length xs))))

(letrec mycopy
  (lambda (xs)
    (if (empty? xs)
        []
        (block
          (let tail (mycopy (cdr xs)))
          (cons [(car xs)] tail)))))
```

The same contract syntax can express relations across multiple arguments—for
example, a reverse with an accumulator may state that its output length is the
sum of the input and accumulator lengths. Proving those accumulator-changing
inductive steps is a planned extension; until then, Calque conservatively
reports the postcondition as unproven rather than assuming it.

Contracts also follow an immutable function alias, so `(let f singleton)`
retains the same `requires` and verified `ensures` facts at a direct `(f ...)`
call.

The verifier can also prove affine output lengths from an ordinary counted,
unconditional append loop. This is a loop-shape proof, not a special rule for
`range`, so the same contract works for user-defined sequence builders:

```que
(sig inclusive-like
  (Int -> Int -> [Int])
  (ensures
    (if (> start end)
        (= (length result) 0)
        (= (length result) (+ (- end start) 1)))))

(let inclusive-like
  (lambda (start end)
    (if (> start end)
        []
        (do
          (let out [start])
          (mut i start)
          (while (< i end)
            (do
              (++ i)
              (set! (length out) i out)))
          out))))

(let xs (inclusive-like 1 10))
(get 5 xs) ; proven safe
```

The proof requires one unconditional append and an exact unit counter update
per iteration. A conditional append, or a step other than one, deliberately
does not receive this exact-length guarantee.

The type above is the physical representation of a `Table` in the current
library: a vector of buckets, each containing `{key value}` entries. Programs
normally use `Table/new`, `Table/set!`, and `Table/get`; the representation only
needs to be written at a serialization boundary.

## Function type syntax

```que
(sig increment (Int -> Int))
(sig compare (Int -> Int -> Bool))
(sig map-int ((Int -> Int) -> [Int] -> [Int]))
```

An arrow chain associates to the right. Parenthesize a function when it is an
argument type.

## Named generic roles are rigid

Inside a `sig`, a named type variable is a role in the contract, not a
placeholder that the implementation may silently specialize. Repeated names
must remain the same type; different names must remain different roles.

```que
(sig wrap (T -> [T]))
(let wrap (lambda (x) [x])) ; valid

(sig broken (T -> [T]))
(let broken (lambda (x) [3])) ; error: T was forced to Int
```

Likewise, the order of generic roles matters:

```que
(sig pair (T -> K -> [{ T K }]))
(let pair (lambda (left right) [{right left}])) ; error
```

Use `_` for an intentionally unconstrained slot. Every `_` is a new flexible
wildcard, unlike a repeated named role:

```que
(sig keep-left (T -> _ -> T))
(let keep-left (lambda (x ignored) x))
```

## Inspect inferred types

```sh
que program.que --emit types
que explain program.que
```

The LSP also exposes inferred types in hover information. Use a `sig` to make
an intended public type visible and enforced, not merely to silence inference.
