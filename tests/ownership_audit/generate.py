"""Reconstruct audit examples from deterministic Python models and maintained fixtures."""

import hashlib
import json
import random
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent
BASELINE = json.loads((ROOT / "baseline.json").read_text())


def show(x):
    if isinstance(x, list):
        return "[" + " ".join(map(show, x)) + "]"
    if isinstance(x, tuple):
        return "{ " + " ".join(map(show, x)) + " }"
    return str(x)


def collect(examples):
    cases = {}
    for name, source, result in examples:
        if name in cases:
            raise ValueError(f"Duplicate case: {name}")
        cases[name] = (source.strip() + "\n", show(result))
    return cases


def verify(suite, cases):
    data = json.dumps(cases, sort_keys=True, separators=(",", ":")).encode()
    if hashlib.sha256(data).hexdigest() != BASELINE["suite_sha256"][suite]:
        raise ValueError(
            f"{suite}: names, programs or expected outputs differ from baseline"
        )


def fixtures(suite):
    folder = ROOT / suite
    expected = json.loads((folder / "expected.json").read_text())
    if set(expected) != {p.stem for p in folder.glob("*.que")}:
        raise ValueError(f"Fixture list differs from {suite}/expected.json")
    return {
        name: ((folder / (name + ".que")).read_text(), result)
        for name, result in expected.items()
    }


def cases(pilot=False):
    # The pilot placed the mutated argument first. Its negative controls use
    # the same operations as the corrected cases.
    params, args = ("q flag", "[[17]] true") if pilot else ("flag q", "true [[17]]")
    # Preserve the captured value even after the original owner changes.
    for via, init, owner in [
        ("direct", "", "q"),
        ("alias", "(let r q)", "r"),
        ("id", "(let r (id q))", "r"),
        ("branch", "(let r (if flag q [[9]]))", "r"),
    ]:
        for action, edit in [
            ("set", "(set! 0 [8] Q)"),
            ("clear", "(empty! Q)"),
            ("pop", "(pop! Q)"),
            ("helper", "(replace! Q)"),
        ]:
            for access, read in [
                ("slot", "(get 0 q)"),
                ("bind", "(get 0 q)"),
                ("call", "(take q)"),
            ]:
                # bind reads through the alias, then invalidates via the original.
                read = read.replace(" q)", f" {owner})") if access == "bind" else read
                target = "q" if access == "bind" else owner
                prefix = "(let id (lambda (x) x))\n" if via == "id" else ""
                if action == "helper":
                    prefix += "(let replace! (lambda (x) (set! 0 [8] x)))\n"
                if access == "call":
                    prefix += "(let take (lambda (x) (get 0 x)))\n"
                yield (
                    f"keep-{via}-{action}-{access}",
                    prefix
                    + f"""(let run (lambda ({params})
  {init}
  (let old {read})
  {edit.replace("Q", target)}
  (push! 5 old)
  old))
(run {args})""",
                    [17, 5],
                )
    # Which object was mutated? Compare all views against Python references.
    for alias, expr in [
        ("name", "xs"),
        ("id", "(id xs)"),
        ("yes", "(if flag xs [9])"),
        ("no", "(if flag [9] xs)"),
        ("tuple", "(fst {xs 9})"),
        ("slot", "(get 0 [xs])"),
    ]:
        for action in ["grow", "clear", "replace", "pop"]:
            xs = [2, 4]
            ys = [9] if alias == "no" else xs
            if action == "grow":
                ys.extend([6, 8])
                op = "(push! 6 ys) (push! 8 ys)"
            if action == "clear":
                ys.clear()
                op = "(empty! ys)"
            if action == "replace":
                ys[0] = 7
                op = "(set! 0 7 ys)"
            if action == "pop":
                ys.pop()
                op = "(pop! ys)"
            yield (
                f"alias-{alias}-{action}",
                ("(let id (lambda (x) x))\n" if alias == "id" else "")
                + f"""(let run (lambda (xs flag)
  (let ys {expr})
  {op}
  {{xs ys}}))
(run [2 4] true)""",
                (xs, ys),
            )
    # Independent pre-existing examples for continuity with the earlier investigation.
    for name, src, want in re.findall(
        r'\(\s*"([^"]+)",\s*"([^"]+)",\s*"([^"]+)",\s*\)',
        (ROOT.parent / "fixtures/first_class_functions.rs").read_text(),
    ):
        yield ("control-" + name, src, want)


def closures():
    for kind, setup, result, want in [
        ("scalar", "", "n", 17),
        ("vector", "(let x [n])", "x", [17]),
        ("projection", "(let x [[n]])", "(get 0 x)", [17]),
        ("fresh", "", "[n]", [17]),
        ("pair", "(let x {[n] [8]})", "(fst x)", [17]),
    ]:
        for arity, params, args in [("zero", "()", ""), ("one", "(i)", " 2")]:
            maker = f"(let make (lambda (n) {setup} (lambda {params} {result})))"
            for via, body in [
                ("stored", f"(let f (make 17)) (f{args})"),
                (
                    "local",
                    f"(let use (lambda (v) (let f (make v)) (f{args}))) (use 17)",
                ),
                ("immediate", f"((make 17){args})"),
                (
                    "forward",
                    f"(let id (lambda (x) x)) (let f (id (make 17))) (f{args})",
                ),
                ("branch", f"(let f (if true (make 17) (make 6))) (f{args})"),
                (
                    "wrapped",
                    f"(let wrap (lambda (f) (lambda () (f{args})))) (let g (wrap (make 17))) (g)",
                ),
                ("invoke", f"(let invoke (lambda (f) (f{args}))) (invoke (make 17))"),
            ]:
                yield (f"{kind}-{arity}-{via}", maker + "\n" + body, want)
    for arity, params, args in [("zero", "()", ""), ("one", "(i)", " 0")]:
        for via, forward in [
            ("alias", "f"),
            ("forward", "(id f)"),
            ("other", "(make 10)"),
        ]:
            for storage, setup, body in [
                ("shared", "(let xs [n])", "xs"),
                ("fresh", "", "[n]"),
            ]:
                yield (
                    f"share-{arity}-{via}-{storage}",
                    f"""(let make (lambda (n) {setup} (lambda {params} {body})))
(let id (lambda (x) x))
(let f (make 10))
(let g {forward})
(let xs (f{args}))
(push! 3 xs)
(g{args})""",
                    [10, 3] if via != "other" and storage == "shared" else [10],
                )


def mixed():
    # Local vs global names, closure targets, fresh vs shared storage.
    for name in ["xs", "other"]:
        for arity, args in [("()", ""), ("(i)", " 0")]:
            for action, operation, want in [
                ("read", "", [10]),
                ("push", f"(push! 3 {name})", [10, 3]),
            ]:
                for final, ret in [("local", name), ("call", f"(f{args})")]:
                    yield (
                        f"shadow-{name}-{len(args)}-{action}-{final}",
                        f"""(let make (lambda (n) (let xs [n]) (lambda {arity} xs)))
(let f (make 10))
(let {name} (f{args}))
{operation}
{ret}""",
                        want,
                    )
    # Closure capture after the owner is replaced or a sibling is updated.
    for how, rhs in [
        ("slot", "(get 0 q)"),
        ("alias", "(get 0 r)"),
        ("call", "(take q)"),
    ]:
        for effect, edit in [
            ("replace", "(set! 0 [6] q)"),
            ("clear", "(empty! q)"),
            ("pop", "(pop! q)"),
        ]:
            for capture, expr, want in [
                ("callback", "(f)", [14]),
                ("bind", "x", [14]),
                ("scalar", "(get 0 x)", 14),
            ]:
                yield (
                    f"hold-{how}-{effect}-{capture}",
                    f"""(let take (lambda (a) (get 0 a)))
(let use (lambda (q)
  (let r q)
  (let x {rhs})
  (let f (lambda () x))
  {edit}
  {expr}))
(use [[14]])""",
                    want,
                )
    for source, expr in [
        ("direct", "xs"),
        ("alias", "(id xs)"),
        ("tuple", "(fst {xs 7})"),
    ]:
        for operation, mutate in [
            ("push", "(push! 8 xs)"),
            ("replace", "(set! 0 8 xs)"),
            ("clear", "(empty! xs)"),
        ]:
            for method, read in [
                ("name", "ys"),
                ("lambda", "(f)"),
                ("call", "(invoke f)"),
            ]:
                model = [2, 5]
                if operation == "push":
                    model.append(8)
                if operation == "replace":
                    model[0] = 8
                if operation == "clear":
                    model.clear()
                yield (
                    f"capture-{source}-{operation}-{method}",
                    f"""(let invoke (lambda (g) (g)))
(let id (lambda (x) x))
(let run (lambda (xs)
  (let ys {expr})
  (let f (lambda () ys))
  {mutate}
  {read}))
(run [2 5])""",
                    model,
                )
    for size in [0, 1, 5, 19]:
        for delta in [1, 7]:
            data = list(range(size))
            selected = [n for n in data if n % 2 == 0]
            mapped = [n + delta for n in selected]
            head = f"""(let delta {delta})
(let xs {show(data)})
(let keep (lambda (n) (= (% n 2) 0)))
(let add (lambda (n) (+ n delta)))
"""
            for mode, op, want in [
                ("map", "(map add (select keep xs))", mapped),
                (
                    "nested",
                    "(map (lambda (v) [v]) (map add (select keep xs)))",
                    [[x] for x in mapped],
                ),
                ("reduce", "(reduce + 0 (map add (select keep xs)))", sum(mapped)),
                ("pipe", "(|> xs (select keep) (map add) (sum))", sum(mapped)),
                (
                    "capture",
                    "(map (lambda (x) (map (lambda (y) (+ x y)) xs)) xs)",
                    [[x + y for y in data] for x in data],
                ),
            ]:
                yield (f"pure-{size}-{delta}-{mode}", head + op, want)


def lifetimes():
    # Aliased element swaps where a projection stays live across mutation.
    for via, bind, dest in [
        ("same", "", "q"),
        ("alias", "(let r q)", "r"),
        ("id", "(let r (id q))", "r"),
        ("choice", "(let r (if flag q [[3] [4]]))", "r"),
    ]:
        for read, src in [("q", "q"), ("dest", dest)]:
            for op, action in [
                ("set", f"(set! 0 (get 1 q) {dest})"),
                ("helper", f"(replace! {dest})"),
            ]:
                for post, expr, want in [
                    ("swap", f"(set! 1 old {dest}) q", [[2], [1]]),
                    ("length", "(length old)", 1),
                ]:
                    yield (
                        f"swap-{via}-{read}-{op}-{post}",
                        f"""(let id (lambda (x) x))
(let replace! (lambda (v) (set! 0 (get 1 v) v)))
(let use (lambda (flag q)
  {bind}
  (let old (get 0 {src}))
  {action}
  {expr}))
(use true [[1] [2]])""",
                        want,
                    )
    # Projections from a local aggregate outliving that aggregate.
    for tag, container, projection in [
        ("tuple", "{[n] 0}", "(fst x)"),
        ("vector", "[[n]]", "(get 0 x)"),
        ("nested", "[[[n]]]", "(get 0 (get 0 x))"),
        ("record", "(Box [n])", "(Box/items x)"),
    ]:
        for mode, ret in [
            ("return", projection),
            ("if", f"(if (> n 0) {projection} [7])"),
            ("alias", f"(let y {projection}) y"),
            ("identity", f"(id {projection})"),
            ("branch", f"(block (let y {projection}) y)"),
        ]:
            yield (
                f"escape-{tag}-{mode}",
                ("(record Box items [Int])\n" if tag == "record" else "")
                + f"""(let id (lambda (v) v))
(let make (lambda (n) (let x {container}) {ret}))
(let a (make 41))
(push! 2 a)
a""",
                [41, 2],
            )
    for n in [1, 5, 21]:
        for wrapper, expr in [
            ("direct", "[i]"),
            ("factory", "(mk i)"),
            ("identity", "(id [i])"),
            ("pair", "(fst {[i] i})"),
        ]:
            yield (
                f"loop-{n}-{wrapper}",
                f"""(let mk (lambda (x) [x]))
(let id (lambda (x) x))
(let run (lambda (count)
  (let out [])
  (mut i 0)
  (while (< i count)
    (let value {expr})
    (push! value out)
    (alter! i (+ i 1)))
  out))
(run {n})""",
                [[i] for i in range(n)],
            )
    for n in [1, 8, 33]:
        for action in ["front", "back", "reverse"]:
            a = []
            code = ["(let q (Que/new))"]
            for i in range(n):
                left = i % 3 == 1
                if left:
                    a.insert(0, i)
                else:
                    a.append(i)
                code.append(f"(Que/{'prepend' if left else 'append'}! [{i}] q)")
                if action == "reverse" and i % 2 == 1:
                    a.reverse()
                    code.append("(Que/reverse! q)")
            if action == "front":
                a.pop(0)
                code.append("(Que/deque! q)")
            if action == "back":
                a.pop()
                code.append("(Que/pop! q)")
            yield (
                f"queue-{n}-{action}",
                "\n".join(code + ["(Que->Vector q)"]),
                [[i] for i in a],
            )


def reductions():
    for via, rhs in [("alias", "q"), ("id", "(id q)"), ("choice", "(if b q [[3]])")]:
        for op, edit in [
            ("set", "(set! 0 [] r)"),
            ("pop", "(pop! r)"),
            ("empty", "(empty! r)"),
            ("helper", "(clear! r)"),
        ]:
            yield (
                f"borrow-{via}-{op}",
                ("(let id (lambda (v) v))\n" if via == "id" else "")
                + ("(let clear! (lambda (v) (empty! v)))\n" if op == "helper" else "")
                + f"""(let run (lambda (b q)
  (let r {rhs})
  (let old (get 0 q))
  {edit}
  (length old)))
(run true [[1]])""",
                1,
            )
            yield (
                f"store-{via}-{op}",
                ("(let id (lambda (v) v))\n" if via == "id" else "")
                + ("(let clear! (lambda (v) (empty! v)))\n" if op == "helper" else "")
                + f"""(let run (lambda (b q)
  (let r {rhs})
  (let old (get 0 q))
  {edit}
  [old]))
(run true [[1]])""",
                [[1]],
            )
    for n in [1, 41]:
        for depth, access in [(1, "(get 0 x)"), (2, "(get 0 (get 0 x))")]:
            for kind, expr, val in [
                ("return", "(f 1)", [1]),
                ("len", "(length (f 1))", 1),
                ("push", "(let a (f 1)) (push! 2 a) a", [1, 2]),
            ]:
                yield (
                    f"projection-{n}-{depth}-{kind}",
                    f"""(let id (lambda (v) v))
(let f (lambda (n) (let x {"[" * (depth + 1)}n{"]" * (depth + 1)}) (id {access})))
{expr.replace("(f 1)", f"(f {n})")}""",
                    [n] + val[1:] if type(val) == list else val,
                )
    for name in ["x", "y"]:
        for params, args in [("()", ""), ("(i)", " 0")]:
            for kind, body, want in [
                ("return", name, [7]),
                ("call", f"(f{args})", [7]),
                ("update", f"(push! 3 {name}) (f{args})", [7, 3]),
            ]:
                yield (
                    f"collision-{name}-{len(args)}-{kind}",
                    f"""(let make (lambda (n) (let x [n]) (lambda {params} x)))
(let f (make 7))
(let {name} (f{args}))
{body}""",
                    want,
                )
    for n in [0, 1, 7]:
        for access, expr, want in [
            ("convert", "(Que->Vector q)", [[n]]),
            ("first", "(Que/first q)", [n]),
            ("raw", "q", [[], [[n]]]),
        ]:
            yield (
                f"queue-{n}-{access}",
                f"(let q (Que/new)) (Que/append! [{n}] q) {expr}",
                want,
            )
    yield (
        "local-callback",
        "(let invoke (lambda (g) (g))) (let run (lambda (n) (let f (lambda () n)) (invoke f))) (run 1)",
        1,
    )
    yield ("nested-map", "(map (lambda (x) (map (lambda (y) (+ x y)) [1])) [2])", [[3]])


def focused():
    for action, verb in [
        ("set", "(set! 0 [] r)"),
        ("pop", "(pop! r)"),
        ("clear", "(empty! r)"),
        ("helper", "(wipe! r)"),
    ]:
        for via, expr in [
            ("name", "q"),
            ("id", "(id q)"),
            ("choice", "(if flag q [[2]])"),
        ]:
            prefix = ("(let id (lambda (x) x))\n" if via == "id" else "") + (
                "(let wipe! (lambda (x) (empty! x)))\n" if action == "helper" else ""
            )
            args = "flag q" if via == "choice" else "q"
            call = "true [[1]]" if via == "choice" else "[[1]]"
            yield (
                f"borrow-{via}-{action}",
                prefix
                + f"""(let run (lambda ({args})
  (let r {expr})
  (let old (get 0 q))
  {verb}
  [old]))
(run {call})""",
                [[1]],
            )
    for arity, rhs, args in [
        ("zero", "(lambda () n)", ""),
        ("one", "(lambda (i) n)", " 0"),
    ]:
        yield (
            "capture-" + arity,
            f"""(let make (lambda (n) {rhs}))
(let f (make 7))
(let n 3)
(f{args})""",
            7,
        )
        yield (
            "vector-" + arity,
            f"""(let make (lambda (x) (lambda {"()" if not args else "(i)"} x)))
(let f (make [7]))
(let x [3])
(f{args})""",
            [7],
        )
    yield (
        "escape",
        "(let id (lambda (x) x))\n(let f (lambda () (let a [[1]]) (id (get 0 a))))\n(f)",
        [1],
    )
    yield ("escape-control", "(let f (lambda () (let a [[1]]) (get 0 a)))\n(f)", [1])
    yield ("queue", "(let q (Que/new))\n(Que/append! [7] q)\n(Que/first q)", [7])
    yield ("queue-left", "(let q (Que/new))\n(Que/prepend! [7] q)\n(Que/first q)", [7])
    for i in [0, 1]:
        for k, lit in [("local", "[[] []]"), ("factory", "(fresh)")]:
            for f, op in [("push", "(push! [7] side)"), ("pass", "(put! [7] side)")]:
                yield (
                    f"slot-{i}-{k}-{f}",
                    ("(let fresh (lambda () [[] []]))\n" if k == "factory" else "")
                    + ("(let put! (lambda (x v) (push! x v)))\n" if f == "pass" else "")
                    + f"""(let q {lit})
(let side (get {i} q))
{op}
(get 0 side)""",
                    [7],
                )
    yield (
        "local-function",
        "(let run (lambda (n) (let f (lambda () n)) (empty! [1]) (f))) (run 7)",
        7,
    )
    yield (
        "invoke",
        "(let invoke (lambda (g) (g)))\n(let run (lambda (n) (let f (lambda () n)) (invoke f)))\n(run 7)",
        7,
    )
    yield ("nested-map", "(map (lambda (x) (map (lambda (y) x) [1])) [2])", [[2]])
    yield ("map-control", "(map (lambda (x) [x]) [2])", [[2]])


def combinations():
    for t, value, other, expected_value in [
        ("int", "7", "3", 7),
        ("vec", "[7]", "[3]", [7]),
    ]:
        for tag, init in [("param", ""), ("local", f"(let x {value})")]:
            for arity, params, args in [("zero", "()", ""), ("one", "(i)", " 1")]:
                for dest in ["x", "y"]:
                    yield (
                        f"scope-{t}-{tag}-{arity}-{dest}",
                        f"""(let make (lambda ({"n" if init else "x"}) {init} (lambda {params} x)))
(let f (make {value}))
(let {dest} {other})
{{(f{args}) {dest}}}""",
                        (expected_value, 3 if t == "int" else [3]),
                    )
    for width in [1, 2, 3]:
        for idx in range(width):
            for typ in ["int", "vector"]:
                arg = "[7]" if typ == "vector" else "7"
                yield (
                    f"layout-{width}-{idx}-{typ}",
                    f"""(let fresh (lambda () [{" ".join(["[]"] * width)}]))
(let put! (lambda (x q) (push! x (get {idx} q))))
(let q (fresh))
(put! {arg} q)
(get 0 (get {idx} q))""",
                    [7] if typ == "vector" else 7,
                )
    for n in [0, 1, 6, 20]:
        for action, expr, want in [
            ("copy", "[i]", list(range(n))),
            ("reuse", "v", [4] * n),
        ]:
            yield (
                f"recur-{n}-{action}",
                f"""(letrec collect! (lambda (i n v out)
  (if (< i n)
    (do (push! {expr} out) (collect! (+ i 1) n v out))
    out)))
(collect! 0 {n} [4] [])""",
                [[v] for v in want],
            )
    for n in [1, 3, 12]:
        for verb, change in [
            ("grow", "(push! 4 picked)"),
            ("clear", "(empty! picked)"),
        ]:
            for via, expr in [
                ("map", "(map (lambda (x) x) xs)"),
                ("select", "(select (lambda (x) (> (length x) 0)) xs)"),
                ("alias", "xs"),
            ]:
                rows = [[i] for i in range(n)]
                model = [x[:] for x in rows]
                if verb == "grow":
                    model[0].append(4)
                else:
                    model[0].clear()
                yield (
                    f"pipeline-{n}-{verb}-{via}",
                    f"""(let xs {show(rows)})
(let ys {expr})
(let picked (get 0 ys))
{change}
xs""",
                    model,
                )
    for kind, body in [
        ("closure", "(lambda () (get 0 xs))"),
        ("scalar", "(lambda () n)"),
    ]:
        for n in [1, 5, 17]:
            yield (
                f"callback-list-{kind}-{n}",
                f"""(let make (lambda (n) (let xs [n]) {body}))
(let callbacks (map make {show(list(range(n)))}))
(map (lambda (f) (f)) callbacks)""",
                list(range(n)),
            )


def histories():
    # Seeded histories with shared and replaced rows.
    for seed in range(32):
        rng = random.Random(seed)
        rows = [[2], [5], [9]]
        code = ["(let rows [[2] [5] [9]])"]
        for step in range(7):
            i, j = rng.sample(range(3), 2)
            amount = rng.randint(1, 20)
            ref = f"(get {i} rows)"
            action = rng.randrange(5)
            if action == 0:
                code.append(f"(set! {j} {ref} rows)")
                rows[j] = rows[i]
            elif action == 1:
                code.append(f"(set! {i} [{amount}] rows)")
                rows[i] = [amount]
            elif action == 2:
                code.append(f"(empty! {ref})")
                rows[i].clear()
            elif action == 3:
                code.append(f"(push! {amount} {ref})")
                rows[i].append(amount)
            else:
                code.append(f"(let v{step} {ref})")
                code.append(f"(set! {i} [{amount}] rows)")
                code.append(f"(set! {j} v{step} rows)")
                rows[j] = rows[i]
                rows[i] = [amount]
        yield (f"history-{seed:02}", "\n".join(code + ["rows"]), rows)
    # Projection of a transformed collection, recursion and pure composition.
    for seed in range(16):
        rng = random.Random(seed)
        data = [rng.randint(1, 40) for _ in range(rng.randint(3, 12))]
        limit = rng.randint(1, 20)
        delta = rng.randint(1, 5)
        yield (
            f"filter-{seed:02}",
            f"""(let run (lambda (xs)
  (let ys (select (lambda (x) (> x {limit})) xs))
  (map (lambda (x) (+ (* x x) {delta})) ys)))
(run {show(data)})""",
            [x * x + delta for x in data if x > limit],
        )


GENERATORS = {
    "cases": cases,
    "closures": closures,
    "mixed": mixed,
    "lifetimes": lifetimes,
    "reductions": reductions,
    "focused": focused,
    "combinations": combinations,
    "histories": histories,
    "pilot": lambda: cases(pilot=True),
}


def load_suite(name):
    if name in ("minimized", "boundary"):
        examples = fixtures(name)
    else:
        examples = collect(GENERATORS[name]())
    verify(name, examples)
    return examples


if __name__ == "__main__":
    for name in BASELINE["suite_sha256"]:
        if name != "followup":
            print(name, len(load_suite(name)))
