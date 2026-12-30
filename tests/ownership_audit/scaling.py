"""Contrast transient objects with a collection that retains every row."""

from dynamic_factories import cases as dynamic_factories
from run import run


def workloads():
    for n in (10, 100, 1000, 10000):
        yield from dynamic_factories(n)
        for kind, make, observe in [
            ("vector", "[i]", "(get 0 item)"),
            ("closure", "(make i)", "(item)"),
            ("closure-twice", "(make i)", "(+ (item) (item))"),
            ("record", "(mkrow i)", "(Row/value item)"),
        ]:
            source = f"""(record Row value Int)
(let mkrow (lambda (x) (Row x)))
(let make (lambda (x) (lambda () x)))
(let run (lambda (count)
  (mut i 0)
  (mut total 0)
  (while (< i count)
    (let item {make})
    (alter! total (+ total {observe}))
    (alter! i (+ i 1)))
  total))
(run {n})"""
            expected = n * (n - 1) // 2
            if kind == "closure-twice":
                expected *= 2
            yield f"{kind}/{n:05}", (source, str(expected))

        # Mutate the returned vector after the temporary environment dies.
        # The mixed case alternates between borrowing and allocating.
        for kind, arg, body in [
            ("capture", "[i]", "(lambda () x)"),
            ("fresh", "i", "(lambda () [x])"),
            ("local", "i", "(let v [x]) (lambda () v)"),
            ("projection", "[[i]]", "(lambda () (get 0 x))"),
            ("mixed", "[i]", "(lambda () (if (= 0 (% (get 0 x) 2)) x [1]))"),
        ]:
            source = f"""(let make (lambda (x) {body}))
(let run (lambda (count)
  (mut i 0)
  (mut total 0)
  (while (< i count)
    (let row ((make {arg})))
    (push! 9 row)
    (alter! total (+ total (get 0 row)))
    (alter! i (+ i 1)))
  total))
(run {n})"""
            expected = sum(1 if kind == "mixed" and i % 2 else i for i in range(n))
            yield f"managed-{kind}/{n:05}", (source, str(expected))

        for result, arg, body in [("capture", "[i]", "x"), ("fresh", "i", "[x]")]:
            for kind, call in [
                ("invoke", f"(let row (invoke (make {arg})))"),
                ("forward", f"(let row ((forward (make {arg}))))"),
                ("factory", f"(let row (through make {arg}))"),
                ("alias", f"(let f (make {arg})) (let g f) (let row (g))"),
            ]:
                source = f"""(let make (lambda (x) (lambda () {body})))
(let invoke (lambda (f) (f)))
(let forward (lambda (f) f))
(let through (lambda (factory x) ((factory x))))
(let run (lambda (count)
  (mut i 0)
  (mut total 0)
  (while (< i count)
    {call}
    (push! 9 row)
    (alter! total (+ total (get 0 row)))
    (alter! i (+ i 1)))
  total))
(run {n})"""
                yield f"indirect-{kind}-{result}/{n:05}", (source, str(n * (n - 1) // 2))

        # Exercise wrappers with a single read of the result. A second
        # use can prevent inlining and hide the missing owner.
        for result, body, arg, left, right in [
            ("capture", "x", "[i]", "[3]", "[7]"),
            ("fresh", "[x]", "i", "3", "7"),
        ]:
            for kind, call, expected in [
                ("invoke", f"(outer (make {arg}))", n * (n - 1) // 2),
                ("factory", f"((wrap2 make {arg}))", n * (n - 1) // 2),
                ("lookup", "(outer (get (% i 2) fs))", 5 * n),
                ("choice", "((pick (= (% i 2) 0) a b))", 5 * n),
            ]:
                source = f"""(let make (lambda (x) (lambda () {body})))
(let invoke (lambda (f) (f)))
(let outer (lambda (f) (invoke f)))
(let wrap (lambda (factory x) (factory x)))
(let wrap2 (lambda (factory x) (wrap factory x)))
(let pick (lambda (flag a b) (if flag a b)))
(let run (lambda (n)
  (let a (make {left}))
  (let b (make {right}))
  (let fs [a b])
  (mut i 0)
  (mut total 0)
  (while (< i n)
    (let row {call})
    (alter! total (+ total (get 0 row)))
    (alter! i (+ i 1)))
  total))
(run {n})"""
                yield f"layered-{kind}-{result}/{n:05}", (source, str(expected))

        # Alternate borrowed and fresh results. The stored capture must
        # still be valid on the next even iteration.
        for kind, setup, select in [
            ("branch", "", "(if b a z)"),
            ("vector", "(let fs [a z])", "(get (% i 2) fs)"),
            ("record", "(let h (Holder a z))", "(if b (Holder/left h) (Holder/right h))"),
            ("temporary", "", "(if b (cap [3]) (fresh 7))"),
            ("mixed", "", "(if b a (fresh 7))"),
            ("tag", "", "(if b a other)"),
        ]:
            for mode, call in [
                ("direct", f"(let row ({select}))"),
                ("local", f"(let f {select}) (let row (f))"),
            ]:
                source = f"""(record Holder left (() -> [Int]) right (() -> [Int]))
(let cap (lambda (x) (lambda () x)))
(let fresh (lambda (y) (lambda () [y])))
(let other (lambda () [7]))
(let run (lambda (n)
  (let a (cap [3]))
  (let z (fresh 7))
  {setup}
  (mut i 0)
  (mut total 0)
  (while (< i n)
    (let b (= (% i 2) 0))
    {call}
    (alter! total (+ total (get 0 row)))
    (alter! i (+ i 1)))
  total))
(run {n})"""
                yield f"selected-{kind}-{mode}/{n:05}", (source, str(5 * n))

        # The type erases stage boundaries. Use distinct argument weights
        # to catch reordering and alternate the selected closure each time.
        weighted = "(+ (get 0 x) (* a 100) (* b 10) c)"
        for kind, callback, args, read, average in [
            ("binary", "(lambda (a b) x)", "1 2", "(get 0 row)", 5),
            ("curried", "(lambda (a) (lambda (b) x))", "1 2", "(get 0 row)", 5),
            ("flat", "(lambda (a b c) x)", "1 2 3", "(get 0 row)", 5),
            ("grouped", "(lambda (a) (lambda (b c) x))", "1 2 3", "(get 0 row)", 5),
            ("triple", "(lambda (a) (lambda (b) (lambda (c) x)))", "1 2 3", "(get 0 row)", 5),
            ("four", "(lambda (a) (lambda (b) (lambda (c) (lambda (d) x))))",
             "1 2 3 4", "(get 0 row)", 5),
            ("allocated", f"(lambda (a) (lambda (b) (lambda (c) [{weighted}])))",
             "1 2 3", "(get 0 row)", 128),
            ("scalar", f"(lambda (a b) (lambda (c) {weighted}))", "1 2 3", "row", 128),
        ]:
            source = f"""(let make (lambda (x) {callback}))
(let run (lambda (n)
  (let fs [(make [3]) (make [7])])
  (mut i 0)
  (mut total 0)
  (while (< i n)
    (let row ((get (% i 2) fs) {args}))
    (alter! total (+ total {read}))
    (alter! i (+ i 1)))
  total))
(run {n})"""
            yield f"selected-{kind}/{n:05}", (source, str(average * n))

        # Invoke the same partial twice, including after its creator exits.
        binary = "(lambda (a b) (+ (get 0 x) a b))"
        curried = "(lambda (a) (lambda (b) (+ (get 0 x) a b)))"
        ternary = "(lambda (a b c) (+ (get 0 x) a b c))"
        selected = "(get (% i 2) fs)"
        for kind, callback, bind, expected in [
            ("selected", binary, f"({selected} 1)", 17 * n),
            ("local", binary, "(f 1)", 17 * n),
            ("curried", curried, f"({selected} 1)", 17 * n),
            ("choice", binary, "((if (= 0 (% i 2)) (get 0 fs) (make [7])) 1)", 17 * n),
            ("temporary", binary, "((make [i]) 1)", n * (n + 6)),
            ("escape", binary, "(bind i)", n * (n + 6)),
            ("escape-curried", curried, "(bind i)", n * (n + 6)),
            ("named", binary, "(plus i)", n * (n + 4)),
            ("two-args", ternary, f"({selected} 1 2)", 21 * n),
            ("in-stages", ternary, "(h 2)", 21 * n),
            ("vector-arg", "(lambda (a b) (+ (get 0 x) (get 0 a) b))",
             f"({selected} [i])", n * (n + 14)),
            ("capture", "(lambda (a b) x)", f"({selected} 1)", 10 * n),
            ("fresh", "(lambda (a b) [(+ (get 0 x) a b)])", f"({selected} 1)", 17 * n),
        ]:
            helper = "(let bind (lambda (k) (let f (make [k])) (f 1)))" if kind.startswith("escape") else ""
            prefix = {
                "local": f"(let f {selected})",
                "in-stages": f"(let h ({selected} 1))",
            }.get(kind, "")
            consume = "(alter! total (+ total (g 2) (g 3)))"
            if kind in ("capture", "fresh"):
                consume = """(let row (g 2))
    (let again (g 3))
    (alter! total (+ total (get 0 row) (get 0 again)))"""
            source = f"""(let plus (lambda (a b) (+ a b)))
(let make (lambda (x) {callback}))
{helper}
(let run (lambda (n)
  (let fs [(make [3]) (make [7])])
  (mut i 0)
  (mut total 0)
  (while (< i n)
    {prefix}
    (let g {bind})
    {consume}
    (alter! i (+ i 1)))
  total))
(run {n})"""
            yield f"partial-{kind}/{n:05}", (source, str(expected))

        # Capture independent owners, the same owner twice, or a closure
        # that in turn owns a vector.
        pair = "(let make (lambda (x y) (lambda (n) (+ (get 0 x) (get 0 y) n))))"
        for kind, defs, setup, expected in [
            ("pair", pair, "(let f (make [i] [3]))", n * (n + 8)),
            ("alias", pair, "(let xs [i]) (let f (make xs xs))", n * (2 * n + 1)),
            ("nested", "(let make (lambda (x y) (lambda (a) (lambda (b) (+ (get 0 x) (get 0 y) a b)))))",
             "(let f ((make [i] [3]) 2))", n * (n + 12)),
            ("callback", """(let inc (lambda (y) (lambda (n) (+ (get 0 y) n))))
(let make (lambda (x fn) (lambda (n) (+ (get 0 x) (fn n)))))""",
             "(let f (make [i] (inc [3])))", n * (n + 8)),
        ]:
            source = f"""{defs}
(let run (lambda (count)
  (mut i 0)
  (mut total 0)
  (while (< i count)
    {setup}
    (alter! total (+ total (f 1) (f 2)))
    (alter! i (+ i 1)))
  total))
(run {n})"""
            yield f"captures-{kind}/{n:05}", (source, str(expected))

        # Use one generic definition at two concrete types. Even an integer
        # in the heap address range must never be retained as a reference.
        for kind, defs, call in [
            ("partial", "(let first (lambda (x y) x))", "first"),
            ("forward", """(let first (lambda (x y) x))
(let bind (lambda (f x) (f x)))""", "bind first"),
            ("factory", "(let make (lambda (x) (lambda (n) x)))", "make"),
            ("factory-alias", "(let make (lambda (x) (let saved x) (lambda (n) saved)))", "make"),
            ("factory-local", "(let make (lambda (x) (let step (+ 1 2)) (lambda (n) x)))", "make"),
            ("factory-wrapped", "(let make (lambda (x) (let temp [x]) (lambda (n) (get 0 temp))))", "make"),
            ("factory-branch", "(let make (lambda (x) (let y (if true x x)) (lambda (n) y)))", "make"),
            ("factory-forward", """(let store (lambda (x) (lambda (n) x)))
(let make (lambda (x) (store x)))""", "make"),
            ("factory-apply", """(let keep (lambda (x) (lambda (n) x)))
(let call (lambda (f x) (f x)))
(let make (lambda (x) (call keep x)))""", "make"),
            ("factory-computed", """(let make (lambda (x)
  (let saved x)
  (let offset (+ 1 2))
  (lambda (n) (if (< n offset) saved x))))""", "make"),
        ]:
            source = f"""{defs}
(let run (lambda (count)
  (mut i 0)
  (mut total 0)
  (while (< i count)
    (let f ({call} (+ i 65536)))
    (let g ({call} [i]))
    (let a (g 1))
    (push! 3 a)
    (let b (g 2))
    (alter! total (+ total (f 1) (get 0 a) (get 1 b)))
    (alter! i (+ i 1)))
  total))
(run {n})"""
            yield f"polymorphic-{kind}/{n:05}", (source, str(n * (n + 65538)))

        source = f"""(let run (lambda (count)
  (let rows [])
  (mut i 0)
  (while (< i count)
    (push! [i] rows)
    (alter! i (+ i 1)))
  (length rows)))
(run {n})"""
        yield f"retained/{n:05}", (source, str(n))


if __name__ == "__main__":
    raise SystemExit(run("scaling", dict(workloads())))
