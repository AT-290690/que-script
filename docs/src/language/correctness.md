# Correctness analysis

The type checker catches incompatible values. Calque’s static analyser adds
conservative warnings about runtime properties that types alone cannot prove.

Enable strict warnings in a source file:

```que
; use-strict-warnings!
```

This asks editors to show static-analysis findings, but does not prevent the
program from running. For an opt-in verification gate, use:

```que
; use-strict-errors!
```

or run any program with checked runtime guards and blocking analysis findings:

```sh
que program.que --strict-debug
```

Both strict-error forms reject compilation before execution if the analyser
has an unresolved warning. They do not turn every warning into a claim that
the program is wrong: they simply make unresolved proof obligations a chosen
build policy.

For a compact message-to-fix table, see [Warnings and proof
recipes](../reference/warnings.md).

Or inspect a full report:

```sh
que explain program.que --opt
que explain program.que --opt --json
```

The report groups warnings before termination, effects and permissions,
performance observations, and generated-code details.

## Reading `que explain`

`que explain` is the programmer-facing view of the typed program, static
proofs, and generated WAT shape. It does not run the program or benchmark it.
Use `--opt` when you want its generated-code and performance observations to
describe the optimized build you intend to run:

```sh
que explain program.que --opt
que explain program.que --opt --json --out explain.json
```

The text report has these sections:

| Section | What it tells you |
|---|---|
| **Result type** | The inferred type of the final user expression. |
| **Correctness** | Static arithmetic/bounds warnings, source locations, suggestions, and successful bounds proofs. |
| **Termination** | A proven or unknown result for analysed loops and recursive functions, including the inferred measure when available. |
| **Effects and permissions** | The combined effect (`pure`, mutation, host I/O, or unknown call) and required host imports. |
| **Performance** | A static count of allocations, dynamic applies, checked/unchecked reads, direct calls, and WAT bytes. |
| **Generated code** | Per-function allocation and call details, plus inferred source-form types and effects. |

For a safe counted access, the useful part looks conceptually like this:

```text
Correctness:
  Proven bounds:
    (get i xs) proven safe
      0 <= i <= 9

Termination:
  proven terminating: while (< i (length xs))
    i increases toward the exit bound
```

The report's performance section is deliberately **static WAT shape, not a
runtime profile**. It can identify a remaining allocation or bounds check and
point toward a useful rewrite, but timing, CPU effects, and allocator behavior
still require a real benchmark.

`--json` contains the same information in versioned, stable fields. Every
report begins with `schema_version`; consumers may rely on the documented
meaning of fields for that version. Additive fields keep the version, while an
incompatible change increments it. Version 1 contains fields such as
`result_type`, `warnings`, `bounds_proofs`, `termination`, `effect`,
`host_imports`, `metrics`, `compiled_functions`, and `optimization_targets`.
That form is intended for editor integrations, CI, and custom reporting.

## The analysis model

Type inference answers questions such as “is this value an `Int` or a
`[Char]`?” It cannot answer “can this `Int` overflow?” or “is this index below
this particular vector's length?” Calque runs a second, flow-sensitive static
analysis after type inference for those questions.

It is an **abstract interpreter**: it executes a finite mathematical summary
of the program rather than executing its concrete values. A useful simplified
view of the state at a program point is:

```text
S = (R, L, A, P)

R(x) = [lower, upper]       possible Int range for x
L(xs) = n or >= n           known exact or minimum vector length
A                         symbolic affine relations, such as i < length(xs)
P                         path facts, aliases, and recognised guard summaries
```

For example, on the true path of this condition the analyser refines the
abstract state to include both facts needed by `get`:

```que
(if (and (>= i 0) (< i (length xs)))
    (get i xs)
    fallback)
```

```text
true path:  0 <= i < length(xs)
therefore:  (get i xs) is proven safe
```

It keeps bounded alternatives when useful—for example, a value known to be
negative *or* positive rather than merely “some `Int`”—and tracks simple
affine relations such as `a + b <= 2147483647`. Arithmetic ranges are
calculated in a wider analysis domain, then checked against the signed `i32`
range used by `Int`.

### Element predicates in pipelines

A selection establishes a fact about each value it keeps. The analyser uses
that fact when checking a later callback, even if you bind the intermediate
vector to a name.

```que
(let safe-squares
  (lambda (xs)
    (|> xs
        (select (lambda (x) (*/safe? x x)))
        (map square))))

(safe-squares [1 50000 -3]) ; [1 9]
```

The selection discards `50000` because its square exceeds the `Int` range.
It does not guarantee that any values remain. Replacing or appending an
element, including through an alias, invalidates the selection predicate.
A callback that replaces values must establish its own guarantees.

### Control flow and loops

The analyser refines facts independently along each branch. Where paths meet,
it retains only facts that remain valid on every incoming path. Informally:

```text
after (if condition left right) = join(state(left), state(right))
```

Loops require a fixed point: the body is analysed repeatedly until its summary
stops gaining useful facts. Widening deliberately broadens a changing range
when necessary so this process always finishes. That is why Calque can prove
common counted loops without attempting to solve the halting problem.

```que
(loop i (< i (length xs))
  (get i xs))
```

The loop supplies an initial value, condition, and update. The analysis derives
`0 <= i < length(xs)` for the body, proves the read safe, and can record the
counter as moving toward its exit bound.

### Proof outcomes

Each checked operation has one of three outcomes:

| Result | Meaning |
|---|---|
| **proven safe** | Every abstract execution reaching the operation satisfies the required fact. |
| **definitely invalid** | Every possible execution violates it, such as a known negative index. |
| **unknown** | The analysis cannot establish either conclusion with its conservative model. |

Only a proven-safe fact is eligible for an optimization such as omitting a
runtime bounds check. `unknown` is intentionally not a claim that the program
fails; write a guard, simplify the shape, or keep the check if the invariant
lives outside the visible source.

The same model supports several analyses:

- **bounds and non-empty vectors** — `get`, `set!`, `car`, and `pop-val!`;
- **arithmetic** — `+`, `-`, `*`, `/`, and `%`, including a non-zero divisor
  and the special `minimum Int / -1` overflow case;
- **termination evidence** — counted loops and recursive calls whose argument
  is shown to move toward a base-case guard;
- **effects** — mutation, host I/O, and calls whose effect cannot yet be
  resolved.

For the boundary between the guarantees available now and planned work such as
declared loop invariants, explicit termination measures,
and an optional solver fallback, see the [Checked Calque
roadmap](../compiler/checked-calque-roadmap.md).

## Positional arguments in contracts

In `requires` and `ensures`, `arg-0` refers to the first argument, `arg-1`
to the second, and so on. Each position refers to a whole argument before
destructuring. For example, this function takes one pair. Its precondition
bounds both fields so the addition fits in an `Int`.

```que
(sig add ({Int Int} -> Int)
  (requires (and (>= (fst arg-0) 0) (<= (fst arg-0) 10)
                 (>= (snd arg-0) 0) (<= (snd arg-0) 10)))
  (ensures (= result (+ (fst arg-0) (snd arg-0)))))
(let add (lambda ({a b}) (+ a b)))
```

A contract can mix named and positional references. For example, in
`(lambda (x _ y) ...)`, `x` and `arg-0` refer to the same value, `arg-1`
refers to the ignored argument, and `arg-2` refers to `y`. Nested patterns
still occupy one position. The aliases exist only in contracts. An
out-of-range position or a name that denotes two different parameters is
an error.

The equality in the example describes the result. Strict checking also
requires evidence that the arithmetic is safe, supplied here by the bounds.

## Local function contracts

A signature belongs to its binding in the same scope. A local function may
refer to an immutable value captured from its enclosing function. Once its
body verifies, its postcondition can establish facts about a call returned
from the enclosing function, including calls in conditional branches.

A recursive call can use its own postcondition as an induction hypothesis
only when termination analysis proves a decreasing measure. Every recursive
call must also satisfy the precondition. A local definition that shadows an
outer function must establish its own guarantees.

## Entry values in postconditions

An `ensures` clause may refer to a named parameter's call-entry value using
`(old parameter)`. It is contract-only syntax: it does not produce a runtime
copy or work as an ordinary expression.

```que
(sig ident
  ([T] -> [T])
  (ensures (= (length result) (length (old xs)))))

(let ident (lambda (xs) xs))
```

Calque currently verifies `old` only for a body it can establish as
non-mutating. This makes the snapshot relation sound without pretending that a
mutated vector still names its earlier state. `old` is rejected in `requires`,
accepts exactly one named function parameter, and a mutating body receives an
explicit unsupported-snapshot diagnostic. Full old-state snapshots for
verified mutating contracts are the next extension.

Recognised helper predicates can carry proof information too. A conventional
definition such as `in-bounds?` can establish a later `get` when its true
branch is taken, and `+/safe?` can establish the corresponding guarded
addition. The analyser is conservative about aliases and mutation: once a
fact may have been invalidated, it stops relying on it.

## Bounds and empty vectors

The analyser recognizes common loop shapes:

```que
(loop i (< i (length xs))
  (get i xs))
```

Here it can establish `0 <= i < length(xs)`. If it cannot prove an access, it
reports the source expression and suggests a guard such as:

```que
(and (>= index 0) (< index (length xs)))
```

It also reports calls such as `pop!`, `pop-val!`, and `car` when the vector may
be empty. A warning is not necessarily a bug: it says a proof was unavailable.

## Arithmetic

`Int` is signed `i32`. The analyser tracks ranges where it can and warns about
possible overflow, underflow, division by zero, and unsafe squares. Use the
matching predicate in a value-producing `if`:

```que
(if (+/safe? left right)
    (+ left right)
    fallback)
```

`when` is for effect-only bodies: its false branch is `nil`, so its body must
also produce `nil`. It is appropriate when the guarded operation is a mutation:

```que
(when (+/safe? total amount)
  (alter! total (+ total amount)))
```

The analyser also keeps a small number of relational arithmetic facts when
their shape is explicit. For example, an ordered, nonnegative interval proves
that the overflow-safe midpoint remains inside that interval:

```que
(sig midpoint
  (Int -> Int -> Int)
  (requires (and (>= lo 0) (<= lo hi) (< hi 2147483647)))
  (ensures (and (>= result lo) (<= result hi))))

(let midpoint
  (lambda (lo hi)
    (+ lo (/ (- hi lo) 2))))
```

This is a deliberately narrow rule for the standard midpoint form, not a
general theorem prover for arbitrary nonlinear arithmetic.

When that midpoint is extracted into a helper, give the helper the same
verified interval postcondition. Callers can then reuse that fact for an
interval-termination proof without the analyser expanding the helper body.
The call still has to establish the helper's precondition; an enclosing
interval guard supplies facts such as `lo <= hi` at that boundary.

Default execution (also available explicitly as `--checked`) optimizes the
program while retaining runtime guards unless a static proof establishes that a
particular bounds check is safe to remove. `--debug` uses that same checked
mode and additionally prints static-analysis warnings. `--opt` assumes the
program's invariants and disables the optional runtime guards; use it for
benchmarking only after checked execution is clean.

## Termination

Counter loops and many recursive calls have an inferred measure. For example,
a counter initialized at zero, tested against a bound, and incremented toward
that bound can be reported as proven terminating. Recursive code may be
reported as `unknown` when the analyser cannot identify a decreasing measure.
That result is intentionally conservative, not a claim of non-termination.

The current automatic inference covers:

- scalar loops whose counters move toward a fixed bound, including negated and
  compound Boolean guards when every continuing path makes progress;
- loops that structurally consume a vector, such as a nonempty loop with
  `pop!`;
- scalar recursion guarded by a base case, including symbolic steps with a
  proven sign;
- two-bound interval recursion, including ordinary binary-search shapes;
- structural recursion over vectors (`cdr`) and recursive enum payloads; and
- every recursive call and loop path: one unchanged or opposing path prevents
  a proof.

When a recursive proof uses a function's own `(requires ...)` clause, the
termination report says that it is proven *assuming recursive preconditions
hold*. Contract checking separately verifies every recursive call against that
assumption. A reported precondition violation therefore prevents strict
compilation even if the decreasing-measure argument itself is valid.

For a symbolic loop step, its sign must also remain stable across the loop
back edge. A mutation that can change the step, or a value used to calculate
it, withdraws the monotonic-progress proof. Collection predicates are handled
by their inferred definition rather than by a reserved spelling, so a
predicate proven equivalent to emptiness can also establish a structural exit.

The inference follows immutable local names for ordinary pure steps and
structural descent, so these keep the same decreasing-measure proof as direct
recursive calls:

```clojure
(letrec down
  (lambda (n)
    (if (<= n 0)
        0
        (block
          (let next (- n 1))
          (down next)))))
```

The same applies to a recursive symbolic step when the function contract
establishes its sign and every recursive call preserves that precondition:

```clojure
(sig down
  (Int -> Int -> Int)
  (requires (and (>= n 0) (> step 0))))

(letrec down
  (lambda (n step)
    (if (<= n 0)
        0
        (down (- n step) step))))
```

An invariant step may also appear in the base-case bound. In `(<= n step)`,
the measure is still `n`: it is enough that `n` decreases while the positive
`step` remains stable. Calque does not require both names in that comparison
to move.

```clojure
(letrec drain
  (lambda (xs)
    (if (empty? xs)
        0
        (block
          (let rest (cdr xs))
          (drain rest)))))
```

It deliberately does not expand arbitrary helper calls or effectful
expressions to manufacture a termination claim.

Calque does not currently require user-written loop invariants or termination
annotations. When it cannot establish a decreasing measure, it reports an
unknown result rather than claiming that the program cannot terminate.

Avoid writing a “fake” base case that does not actually guard the recursive
call; the analyser follows control flow rather than just looking for a test.
