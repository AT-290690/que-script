# Checked Calque roadmap

Calque is designed to make ordinary scripting safer without requiring every
programmer to write formal proofs. Its analyser proves what it can, explains
what it cannot, and keeps checked runtime guards where a proof is unavailable.

This page distinguishes the guarantees available today from the next planned
steps. It is a roadmap, not a claim that Calque is a verified compiler.

## What checked Calque means today

In checked execution (`--checked`, the default) Calque generates WebAssembly
with runtime guards for operations such as vector access and checked integer
arithmetic. A guard may be removed only when the static analyser has proven
that particular source occurrence safe. `--debug` adds the analyser's
diagnostics; `--strict-debug` and `; use-strict-errors!` make unresolved static
findings stop compilation before execution.

The analyser already has:

- flow-sensitive bounds, non-emptiness, and fixed-width arithmetic facts;
- path joins, immutable aliases, and mutation invalidation;
- user-defined `requires` and independently verified `ensures` contracts;
- contract propagation through direct calls, aliases, partial application, and
  selected higher-order forwarding;
- inferred termination evidence for common counter loops and structurally
  decreasing recursion;
- `que explain --json`, which reports warnings, bounds proofs, termination,
  effects, permissions, and static generated-code metrics.

An absence of a warning is not a general theorem about all possible program
behaviour. It means the relevant operation was either statically established
or remains guarded by checked execution. `--opt` deliberately assumes the
program's unchecked invariants and is therefore not the verification mode.

## Delivery order

### 1. Define the checked guarantee and report format

Keep the guarantee narrow and testable: describe the source operations that
remain checked, the facts that may remove a guard, and the invalidations that
withdraw a fact. `que explain --json` now begins with `schema_version: 1`;
that version identifies the machine-readable checked report used by editors
and CI.

This is documentation and compatibility work first. It gives later proof
features one vocabulary rather than creating a separate proof language per
feature.

### 2. Extend contracts with old-state values

`requires` describes a caller obligation and `ensures` describes a verified
result property. Calque now accepts `(old parameter)` in a non-mutating
postcondition, meaning that parameter's call-entry value. This is a small,
sound first slice; it lets pure wrappers state relationships such as length
preservation.

The next extension is allowing verified mutating functions to relate `result`
to a real old-state snapshot—for example, a result length equal to the old
length plus one. That snapshot must be pure, have unambiguous value identity,
and respect Calque's aliasing and mutation model.

### 3. Add optional loop invariants

Calque already infers simple loop facts through a fixed point. A declared
invariant is for the cases it cannot infer. The verifier must prove all three
steps:

1. it holds before the loop;
2. one iteration preserves it; and
3. the invariant plus the guard proves the use after it.

An invariant is never a trusted assertion. An unproven one remains a
diagnostic, and checked execution keeps its ordinary runtime guards.

### 4. Add explicit termination measures

The current analyser can infer many decreasing counters and structural
recursions. A future `decreases` annotation will let a function or loop name a
measure when that inference is insufficient. Calque must prove that the
measure is bounded below and decreases on every recursive or looping path.

Termination proofs complement, rather than replace, runtime resource limits.
The Rust Wasmtime embedding already supports fuel, timeout/cancellation, and
linear-memory caps; hosts remain responsible for choosing limits appropriate
to untrusted work.

### 5. Add an optional solver fallback

The fast abstract interpreter stays the default. An optional solver may be
asked only about pure, bounded proof obligations that remain unresolved:
integer arithmetic, Boolean combinations, vector lengths, and declared
invariants. It must be able to answer **proven**, **disproven**, or
**unknown**. An unknown solver result must never become a proof.

This comes after the language-level semantics above. A solver cannot repair an
ambiguous meaning of mutation, overflow, or aliasing.

### 6. Evolve reports into independently checked evidence

The immediate output is the stable JSON explanation report, not a claim of
formal compiler verification. Once its obligation and fact model are stable,
Calque can emit a compact proof trace for selected facts and build a small,
independent checker for that trace.

Whole-compiler proof certificates and a verified backend are longer-term
research projects. They are not prerequisites for making checked scripting
useful today.

## Deliberate non-goals

Calque does not need full dependent types or a general-purpose proof assistant
to make this useful. Records, enums, opaque construction boundaries in a
future module system, contracts, refinements, invariants, and termination
measures cover the intended niche: portable, embeddable, AI-generated and
human-readable programs.

Full dependent/indexed types would be justified only if Calque needs generic
families such as `Vector T n` or `Matrix T rows columns`, where dimensions
participate in type checking. Fixed shapes such as `Vec3` and `Matrix3x3` can
already be modeled with named domain types and checked constructors.
