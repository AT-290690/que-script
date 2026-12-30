# Functions by example

This is the practical first stop for the bundled library: short examples of
the functions you will use in normal programs. The [complete library
index](index.md) covers every exported family, including low-level helpers.

Functions that transform a collection take that collection last, so they
compose naturally with `|>`. Operations ending in `!` mutate their final
collection argument and normally return `nil`.

```que
(|> [1 2 3 4]
    (map (lambda (x) (* x x)))
    (filter (lambda (x) (> x 4)))
    sum)
; 25
```

## Core vectors

Vectors are homogeneous and mutable. Strings are vectors of `Char`, so the
same basic read operations work on both.

```que
(let xs [10 20 30])

(length xs)             ; 3
(get 1 xs)              ; 20
(car xs)                ; 10 — first element
(cdr xs)                ; [20 30] — tail from offset 1
(cdr 2 xs)              ; [30] — tail from an explicit offset
(first xs)              ; 10
(last xs)               ; 30
(at -1 xs)              ; 30 — negative indexing helper
(cons [0] xs)           ; [0 10 20 30] — concatenate two vectors
```

### `car`, `cdr`, and tail windows

`car` reads the first element: it is the head-oriented spelling of
`(get 0 xs)`. `cdr` creates a **tail window**. `(cdr xs)` starts at offset
`1`; `(cdr n xs)` starts at offset `n`. The window has its own logical index
zero, so it is useful for head-and-tail recursion without copying every tail.

```que
(let xs [10 20 30 40])
(let tail (cdr 2 xs))

(get 0 tail)            ; 30
(length tail)           ; 2

(set! 0 99 tail)
{xs tail}
; { [10 20 30 40] [99 40] }
```

Initially, a `cdr` result shares the source vector's backing storage. The
first mutation of the tail materializes an independent vector, so changing
`tail` does not change `xs`. Conversely, retaining a small tail also retains
the original allocation until the tail is released or materialized. Use
`slice` when a fresh copied subvector is the clearer or more appropriate
representation.

`get`, `car`, `first`, `last`, and `pop-val!` require a valid, non-empty
input. For a dynamic index, use `in-bounds?`, `Vector/get*`, or structure the
loop so the analyser can prove the access.

```que
(if (in-bounds? xs index)
    (get index xs)
    fallback)

(match (Vector/get* index xs)
  None fallback
  (Some value) value)
```

Mutation is direct and explicit:

```que
(let xs [10 20])
(set! 0 99 xs)          ; [99 20]
(push! 30 xs)           ; append, xs is now [99 20 30]
(let last-value (pop-val! xs))
(pop! xs)               ; remove the last value and return nil
(empty! xs)             ; length becomes zero; allocation remains available
```

`capacity!` reserves storage for later appends without changing length. It is
effect-only. `capacity` is the non-mutating version: it copies first, reserves
the copy, and returns it. `compact!` discards unused vector capacity.

```que
(let out [])
(capacity! 1000 out)
(loop i (< i 1000) (push! i out))

(let copy-with-room (capacity 1000 out))
(compact! out)
```

Useful names in this family are `Vector/new`, `Vector/of`, `Vector/first`,
`Vector/last`, `Vector/at!`, `Vector/get-unsafe`, `Vector/set!`,
`Vector/push!`, `Vector/pop!`, `Vector/pull!`, `Vector/reverse!`,
`Vector/swap!`, `Vector/sort!`, `Vector/concat`, and `Vector/cons`. Their
namespace forms are useful when an explicit, regular API is clearer than the
short core spelling.

## Build and reshape sequences

`range` includes both endpoints. Use `range/exclusive` when the end should be
excluded; `range/dec` creates decimal values.

```que
(range 3 6)             ; [3 4 5 6]
(range/exclusive 3 6)   ; [3 4 5]
(range/dec 1 3)         ; [1.0 2.0 3.0]

(replicate 3 "go")     ; ["go" "go" "go"]
(fill 4 (lambda (i) (* i i)))
; [0 1 4 9]
(Vector/new (lambda (i) i) 5)
; [0 1 2 3 4]
(zeroes 4)              ; [0 0 0 0]
(ones 4)                ; [1 1 1 1]
```

`fill` and `Vector/new` call their callback once per output index, from `0`
through `n - 1`, and place each result at that same index.

The common shape operations return fresh vectors:

```que
(reverse [1 2 3])                       ; [3 2 1]
(flat [[1 2] [3] [4 5]])                ; [1 2 3 4 5]
(flat-map (lambda (x) [x (* x 10)]) [1 2])
; [1 10 2 20]

(zip {[1 2] ["a" "b"]})                ; [{1 "a"} {2 "b"}]
(unzip [{1 "a"} {2 "b"}])              ; {[1 2] ["a" "b"]}
(zip-with + [1 2] [10 20])               ; [11 22]
(interleave [1 2 3] [10 20 30])          ; [1 10 2 20 3 30]
(intersperse 0 [1 2 3])                  ; [1 0 2 0 3]
```

For a contiguous part of a vector, `slice` uses an exclusive end. The
`take/*` and `drop/*` names describe which side is retained or removed.

```que
(slice 1 4 [0 1 2 3 4])                 ; [1 2 3]
(take/first 3 [0 1 2 3])                ; [0 1 2]
(take/last 2 [0 1 2 3])                 ; [2 3]
(drop/first 2 [0 1 2 3])                ; [2 3]
(drop/last 2 [0 1 2 3])                 ; [0 1]
(partition 2 [1 2 3 4 5])               ; [[1 2] [3 4] [5]]
(window 3 [1 2 3 4])                    ; [[1 2 3] [2 3 4]]
(pairwise [1 2 3 4])                    ; [{1 2} {2 3} {3 4}]
```

`take/while` retains the initial matching prefix; `drop/while` removes that
prefix. `cycle`, `subset`, `permutation`, `combination`, and `combination/n`
are combinatoric builders. `transpose` turns rows into columns; `Matrix/new`
and `Matrix/for/i` are the more direct matrix tools.

`pairwise` returns the overlapping adjacent pairs of a vector as tuples. An
empty or one-element input has no pairs. Use it when the pairs themselves are
useful data; use `map/adjacent` when you want to transform every neighboring
pair immediately.

```que
(pairwise [10 13 18 20])
; [{10 13} {13 18} {18 20}]

(map/adjacent - [10 13 18 20])
; [-3 -5 -2]

(|> [10 13 18 20]
    pairwise
    (map (lambda ({left right}) (abs (- right left)))))
; [3 5 2]
```

## Map, filter, visit, and fold

`map` transforms every element. The `/i` forms pass `(value index)`. `filter`
and its alias `select` retain matching values; `exclude` removes them.

```que
(map (lambda (x) (* x 2)) [1 2 3])
; [2 4 6]

(map/i (lambda (x i) {i x}) ["a" "b"])
; [{0 "a"} {1 "b"}]

(filter even? [1 2 3 4])
; [2 4]

(exclude even? [1 2 3 4])
; [1 3]
```

`for` visits for effects and returns `nil`. `each` performs the same visit but
returns the original vector, which is useful in a pipeline. Their `/i` forms
also receive an index.

```que
(let seen [])
(for (lambda (x) (push! x seen)) [1 2 3])
; seen is [1 2 3]

(|> [1 2 3]
    (each (lambda (x) (println! x)))
    reverse)
; [3 2 1]
```

`reduce` combines a vector from left to right with an explicit initial value.
`reduce/i` also supplies the index. `scan` returns all running reductions.

```que
(reduce + 0 [10 20 30])                 ; 60
(reduce/i (lambda (total x i) (+ total (* x i))) 0 [2 3 4])
; 11
(scan + [1 2 3 4])                      ; [1 3 6 10]
```

The `/until` variants stop before the first value whose stop predicate is
true. They exist for `map`, `reduce`, and `for`, with index-aware `/i` forms.

```que
(map/until (lambda (x) (* x 2)) (lambda (x) (> x 3)) [1 2 3 4])
; [2 4 6]
```

## Search, tests, and aggregates

```que
(find (lambda (x) (> x 10)) [3 7 12 9]) ; 2, or -1 when absent
(match (find* (lambda (x) (> x 10)) [3 7 12 9])
  None -1
  (Some index) index)                    ; 2
(count odd? [1 2 3 4])                  ; 2
(some? odd? [2 4 5])                    ; true
(every? positive? [1 2 3])              ; true
(some/i? (lambda (x i) (= x i)) [0 9]) ; true

(sum [1 2 3])                           ; 6
(product [2 3 4])                       ; 24
(minimum [8 2 5])                       ; 2
(maximum [8 2 5])                       ; 8
(mean [2 4 6])                          ; 4
(median [9 1 5])                        ; 5
(avg 5 8)                               ; 6 — integer average
```

Decimal equivalents use `/dec`, `.` suffixes, or the matching decimal
operator: `sum/dec`, `product/dec`, `minimum/dec`, `maximum/dec`,
`mean/dec`, `median/dec`, `avg/dec`, `min.`, and `max.`. `count/int`,
`count/char`, `count/dec`, and `count/bool` count a particular value using the
appropriate equality operation.

## Ordering and grouping

`sort` returns a sorted copy. `Vector/sort!` sorts the supplied vector in
place. A comparator returns true when its first argument belongs before its
second.

```que
(sort (lambda (a b) (< a b)) [5 1 4 2])
; [1 2 4 5]

(let xs [5 1 4 2])
(Vector/sort! (lambda (a b) (< a b)) xs)
; xs is [1 2 4 5]
```

For a reusable named order, use `Ord T` and `sort/ord`:

```que
(sort/ord Ord/Int [5 1 4 2])
; [1 2 4 5]

(sort/ord Ord/Dec [3.2 1.1 2.4])
; [1.1 2.4 3.2]
```

`unique/int` and `unique/char` remove repeated values for their respective
element types. `group` builds a table keyed by a function result:

```que
(group (lambda (x) (% x 2)) [1 2 3 4])
; table with key 1 -> [1 3], key 0 -> [2 4]
```

## Text and characters

Strings have type `[Char]`. `split` takes the separator first and text last;
`join` takes the separator first and a vector of strings last.

```que
(split "," "red,green,blue")             ; ["red" "green" "blue"]
(split/lines "one\n\ntwo")                ; ["one" "" "two"]
(split/spaces "one  two")                 ; ["one" "" "two"]
(split/words "  one\ttwo\nthree  ")       ; ["one" "two" "three"]
(join "/" ["usr" "local" "bin"])        ; "usr/local/bin"
(trim "  Calque  ")                       ; "Calque"
(slice 1 4 "Calque")                      ; "alq"
```

`split` and `split/spaces` are raw delimiter splits: repeated, leading, and
trailing delimiters produce empty fields. `split/lines` follows that rule so
blank lines remain available as structure in an input. `split/words` is the
tokenizing variant: it splits on spaces, tabs, carriage returns, and newlines,
and drops empty fields.

Use `lower`, `upper`, `digit?`, `space?`, and the `String/*` predicates for
text logic:

```que
(lower 'Q')                               ; 'q'
(upper 'q')                               ; 'Q'
(digit? '7')                              ; true
(String/starts? "Cal" "Calque")           ; true
(String/contains? "lq" "Calque")          ; true
(String/ends? "que" "Calque")             ; true
(String/lt? "Ada" "Lin")                  ; true
```

Conversions are explicit:

```que
(String->Integer "42")                    ; 42
(Integer->String 42)                      ; "42"
(String->Dec "3.5")                       ; 3.5
(Dec->String 3.5)                         ; "3.5"
(Char->Int 'A')                           ; 65
(Int->Char 65)                            ; 'A'
```

Other useful text functions are `String/find`, `String/find/last`,
`String/matches-at?`, `String/damerau-levenshtein`, `String/quote`,
`String/dquote`, and `String/prepend-zeroes`. `match?` compares two character
vectors exactly.

### Regular expressions

`String/regex` compiles a reusable regular expression. A compiled expression
can be checked with `String/regex/valid?`, then used for either a whole-text
match or a substring search. Both matching functions take the text last.

```que
(let identifier (String/regex "^[a-zA-Z_][a-zA-Z0-9_]*$"))

(String/regex/valid? identifier)                 ; true
(String/regex/matches? identifier "calque_2")    ; true
(String/regex/matches? identifier "2calque")     ; false
(String/regex/contains? (String/regex "cat") "concatenate")
; true

; One-off convenience forms compile the pattern for this call.
(String/matches-regex? "[0-9]+" "2048")          ; true
(String/contains-regex? "\\d+" "item-42")       ; true
```

The engine is a predictable Thompson NFA, not a PCRE implementation. It
supports grouping, alternation (`|`), `*`, `+`, `?`, `.`, `^`, `$`, character
classes (including negated ASCII ranges), and `\\d`, `\\D`, `\\w`, `\\W`, `\\s`,
`\\S`, `\\n`, `\\r`, `\\t`, `\\f`, and `\\v`. Literal characters may be Unicode
code points, but character classes and shorthand classes are ASCII-oriented.
Counted repetitions (`{m,n}`), word boundaries, backreferences, look-around,
and hexadecimal escapes are deliberately unsupported. An invalid pattern makes
`String/regex/valid?` false; matching predicates return `false` for it.

## Numeric helpers

Normal `Int` arithmetic is signed `i32`; decimals use `Dec` and dotted
operators. The predicate variants let a program establish a safety condition
before using arithmetic in an optimized program.

```que
(abs -9)                                  ; 9
(square 12)                               ; 144
(gcd 18 24)                               ; 6
(lcm 6 8)                                 ; 24
(clamp 10 14)                             ; 10
(clamp-range 0 10 -4)                     ; 0
(even? 8)                                 ; true
(odd? 9)                                  ; true
(divisible? 3 12)                         ; true
(expt 3 2)                                ; 8 — exponent first
(sqrt 81)                                 ; 9
```

Use `positive?`, `negative?`, `zero?`, `one?`, `negative-one?`, `invert`,
`delta`, `min`, `max`, `floor`, `ceil`, and `Int/euclidean-mod` for the
corresponding small operations. Decimal versions include `abs.`, `sqrt.`,
`expt.`, `clamp/dec`, `delta/dec`, and `/dec?` predicates. `Integer->Bits`,
`Bits->Integer`, `Integer->Digits`, `Digits->Integer`, and their character
versions convert representations. `random/int` and `random/dec` are
deterministic seed-to-value functions.

## Tables, sets, heaps, deques, and matrices

Tables are mutable hash maps. Their public operations put the table last, so
they compose naturally with `|>`.

```que
(let scores (Table/new))
(Table/set! "Ada" 10 scores)
(Table/update-or! "Ada" (lambda () 0) (lambda (n) (+ n 1)) scores)

(Table/has? "Ada" scores)                ; true
(Table/get-unsafe "Ada" scores)          ; 11
(Table/entries scores)                    ; [{"Ada" 11}]
(Table/keys scores)                       ; ["Ada"]
(Table/values scores)                     ; [11]
```

`Table/get` returns the internal matching entry vector; prefer `Table/get*`
for a `(Option V)` result or `Table/get-unsafe` after a `Table/has?`
check. `Table/remove!`, `Table/drop!`, `Table/merge!`, `Table/resize!`, and
`Table/compact!` mutate; `Table/keep`, `Table/omit`, and `Table/merge` return
new tables. `Table/count` and `Table/frequency` build counting tables.

```que
(let tags (Set/new))
(Set/add! "fast" tags)
(Set/add! "typed" tags)
(Set/has? "fast" tags)                   ; true
(Set/remove! "fast" tags)
(Set/values tags)                         ; ["typed"]
```

Sets provide `intersection`, `union`, `difference`, and `xor`, as well as
`Set/new/capacity`, `Set/resize!`, and `Set/compact!` for allocation control.

```que
(let heap [])
(let before? (lambda (a b) (< a b)))
(Heap/push! 4 before? heap)
(Heap/push! 1 before? heap)
(Heap/peek! heap)                         ; 1
(Heap/pop! before? heap)
```

Create an empty deque with `(Que/new)` or pass a single vector to
`Vector->Que`. Guard reads when the deque might be empty.

```que
(let q (Que/new))
(Que/append! 2 q)
(Que/prepend! 1 q)
(Que/append! 3 q)
(Que/reverse! q)
(Que/at -1 q)                             ; 1
(Que/deque! q)
(Que->Vector q)                           ; [2 1]
```

```que
(let matrix (Matrix/new (lambda (y x) (+ (* y 10) x)) 3 2))
; [[0 1] [10 11] [20 21]]
(Matrix/in-bounds? 1 2 matrix)            ; true
```

## Big integers, dates, metadata, and options

`BigInt` is a nominal record containing an unsigned arbitrary-precision digit
sequence. `SignedBigInt` is a nominal record around a sign and a `BigInt`;
`StructBigDec` adds an explicit decimal precision. Construct values through
their namespaces and keep arithmetic there rather than passing raw digit
vectors:

```que
(let a (BigInt/new "999999999999999999"))
(Digits->Chars (BigInt/digits (BigInt/add a (BigInt/new "1"))))
; "1000000000000000000"
```

```que
(SignedBigInt->String
  (SignedBigInt/add (SignedBigInt/new "-25") (SignedBigInt/new "7")))
; "-18"

(StructBigDec->String
  (StructBigDec/new-digits false (BigInt [3]) (BigInt [1 4])))
; "3.14"
```

`Date/iso->Vector`, `Date/iso-z->Vector`, `Date/year`, `Date/month`,
`Date/day`, and `Date/hour` work with the library's date-vector representation.
`Meta/parse`, `Meta/table`, `Meta/get`, and `Meta/has?` support simple
metadata tokens. `true/option`, `false/option`, and `resolve/option` use the
ordinary tuple representation `{Bool value}` for success-or-default flows.

## Discover anything not shown here

The installed compiler is the exact reference for the library bundled with
that installation. Search by shell-style glob and inspect a definition when
needed:

```sh
que --lib names 'Table/*'
que --lib types 'map*'
que --lib source Table/update-or!
```

The [complete library index](index.md) explains how the remaining specialist
and implementation-level names are organized.
