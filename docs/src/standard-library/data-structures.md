# Tables, sets, heaps, and queues

## Tables

`Table/new` creates a mutable hash table. Its public operations place the
table last, including mutating operations:

```que
(let scores (Table/new))
(Table/set! "Ada" 10 scores)
(Table/set! "Lin" 20 scores)

(Table/has? "Ada" scores)
(Table/get "Ada" scores)
```

`Table/get` returns the table’s entry-vector form. `Table/get*` returns an
`(Option V)` for a checked lookup; use `Table/get-unsafe` when presence is
already established:

```que
(match (Table/get* "Ada" scores)
  None 0
  (Some score) score)

(if (Table/has? "Ada" scores)
    (Table/get-unsafe "Ada" scores)
    0)
```

`Table/update!` and `Table/update-or!` cover common count/accumulator patterns;
`Table/entries`, `Table/keys`, `Table/values`, and `Table/count` expose its
contents. Tables support their established key representations, including
strings and closed enum tags. Use `Table/new/capacity` when an approximate
entry count is known, and `Table/compact!` to rebuild after substantial
deletion.

## Sets

`Set/new`, `Set/add!`, `Set/remove!`, `Set/has?`, `Set/values`, and set algebra
are provided for the library’s set representation. As with tables, query the
specific function type for the accepted key kind:

```sh
que --lib types 'Set/*'
```

### Set algebra

`Set/intersection`, `Set/union`, `Set/difference`, and `Set/xor` each create a
new set; neither input set is changed. Let `A = {"red", "blue", "green"}`
and `B = {"green", "gold"}`:

<img class="set-algebra-diagram" src="../images/set-algebra.svg" alt="Venn diagrams for intersection, union, difference, and xor">

| Operation | Mathematical meaning | With `A` and `B` |
|---|---|---|
| `(Set/intersection A B)` | values in both sets, `A ∩ B` | `{"green"}` |
| `(Set/union A B)` | values in either set, `A ∪ B` | `{"red", "blue", "green", "gold"}` |
| `(Set/difference A B)` | values in the first but not the second, `A \ B` | `{"red", "blue"}` |
| `(Set/xor A B)` | values in exactly one input, `(A \ B) ∪ (B \ A)` | `{"red", "blue", "gold"}` |

```que
(let A (Vector->Set ["red" "blue" "green"]))
(let B (Vector->Set ["green" "gold"]))

(let common (Set/intersection A B))
(let all (Set/union A B))
(let only-A (Set/difference A B))
(let exclusive (Set/xor A B))

{ (Set/has? "green" common)    ; true
  (Set/has? "red" common)      ; false
  (Set/has? "gold" all)        ; true
  (Set/has? "blue" only-A)     ; true
  (Set/has? "green" exclusive)} ; false
```

`Set/difference` is directional: swapping its arguments changes the result.
`Set/xor` is symmetric, so `(Set/xor A B)` and `(Set/xor B A)` contain the
same members. A set's bucket layout does not promise a presentation order; if
you need a deterministic displayed vector, convert with `Set->Vector` and sort
the result.

## Heap and deque

`Heap/*` implements a mutable binary heap using a caller-supplied comparison
predicate.

`(Que/new)` creates a fresh empty deque. The compiler infers the element
type from use. When migrating, drop the default argument from both
`Que/new` and `Vector->Que`. For example, `(Vector->Que [1 2 3])` starts
with three elements. `(Que->Vector q)` returns a fresh vector in logical
order, including `[]` for an empty deque.

- `Que/append!`, `Que/push!` and `Que/enque!` add at the back.
  `Que/prepend!` adds at the front.
- `Que/deque!` and `Que/tail!` remove the front. `Que/pop!` removes the back.
  Removing from an empty deque does nothing. `Que/empty!` clears both sides.
- `Que/first` and `Que/peek` read the front. `Que/last` reads the back.
  These require a nonempty deque. Check `Que/empty?` before reading.
- For length *n*, `Que/get` accepts indices from 0 through *n* − 1.
  `Que/at` also accepts −*n* through −1, with −1 denoting the last element.
  Invalid reads, including empty reads, trap with bounds checks enabled.

The logical sequence is the reversed left vector followed by the right
vector. `(Que/reverse! q)` exchanges the two references in O(1) time and
returns unit. Length and indexed reads also take O(1) time. End operations
take amortized O(1) time with dynamic vectors. A removal from an exhausted
side lazily redistributes roughly half the elements to each side. An
explicit `Que/balance!` can cost O(n), as can either conversion.

These structures favor explicit mutation and predictable representation over
hidden GC behavior. Use the public namespace functions rather than relying on
their internal vector layout.

## Matrices

`Matrix/new`, `Matrix/in-bounds?`, `Matrix/for/i`, and related helpers cover
nested-vector matrix work. Matrix coordinates are explicit `Int` values; use
the bounds helper before dynamic access when static analysis cannot prove an
index safe.
