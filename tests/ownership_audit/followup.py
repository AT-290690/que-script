"""Run additional ownership combinations and pilot type-check controls."""

from generate import BASELINE, collect, load_suite, verify
from replay import renamed_case
from run import run


def vector(values):
    return "[" + " ".join(map(str, values)) + "]"


def examples(rejections):
    cases = load_suite("cases")
    for name, (source, expected) in load_suite("pilot").items():
        if source == cases[name][0]:
            continue
        if name in BASELINE["pilot_rejections"]:
            rejections["pilot/" + name] = source
        else:
            yield "pilot-" + name, source, expected

    for suite in ("reductions", "minimized"):
        for name, (source, expected) in load_suite(suite).items():
            rename = renamed_case(suite, name)
            if rename:
                yield "renamed-" + name, source.replace(*rename), expected

    # Follow two aliases through opposite branches and observe both the
    # selected row and the original container after the selected row changes.
    for n in (1, 7, 41, 103):
        for flag in (True, False):
            for op, edit in [("replace", "(set! 0 [3] r)"), ("clear", "(empty! r)")]:
                source = f"""(let identity-row (lambda (v) v))
(let run (lambda (b q)
  (let r (if b (identity-row q) [[9]]))
  (let saved (get 0 q))
  {edit}
  (push! 5 saved)
  {{saved q}}))
(run {str(flag).lower()} [[{n}]])"""
                row = vector([n, 5])
                remaining = (
                    ("[[3]]" if op == "replace" else "[]") if flag else vector([row])
                )
                yield f"branch-{op}-{flag}-{n}", source, f"{{ {row} {remaining} }}"

        # Each invocation closes over its own vector. A same-named global
        # remains independent when the first closure's result is updated.
        for count in (1, 2, 5):
            values = list(range(n, n + count))
            source = f"""(let make (lambda (n) (let row [n]) (lambda () row)))
(let callbacks (map make {vector(values)}))
(let row [99])
(let head-fn (get 0 callbacks))
(let first-row (head-fn))
(push! 5 first-row)
{{(map (lambda (f) (f)) callbacks) row}}"""
            rows = vector(
                vector([v, 5] if i == 0 else [v]) for i, v in enumerate(values)
            )
            yield f"callbacks-{count}-{n}", source, f"{{ {rows} [99] }}"

        # Store distinct rows in every slot, then update one returned row.
        for width in (2, 3, 5):
            values = list(range(n, n + width))
            writes = "\n".join(f"(put! {i} [{v}] q)" for i, v in enumerate(values))
            source = f"""(sig fresh (() -> [[T]]))
(let fresh (lambda () {vector(["[]"] * width)}))
(let put! (lambda (i x q) (push! x (get i q))))
(let q (fresh))
{writes}
(let last-row (get 0 (get {width - 1} q)))
(push! 5 last-row)
q"""
            rows = vector(
                vector([vector([v, 5] if i == width - 1 else [v])])
                for i, v in enumerate(values)
            )
            yield f"slots-{width}-{n}", source, rows


def followup_cases():
    rejections = {}
    cases = collect(examples(rejections))
    verify("followup", cases)
    if len(rejections) != len(BASELINE["pilot_rejections"]):
        raise ValueError("Missing pilot negative controls")
    return {"followup/" + k: v for k, v in cases.items()}, rejections


if __name__ == "__main__":
    raise SystemExit(run("followup", *followup_cases()))
