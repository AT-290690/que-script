"""Runtime choice of closure factories. Run with --debug-rc, then --debug-rc --unoptimized."""

from run import run


def cases(n=10):
    for name, selector in [
        ("branch", "(if (= index 0) direct via-copy)"),
        ("lookup", "(get index [direct via-copy])"),
    ]:
        # Both factories take one argument and return a unary function.
        # Each result must keep its capture alive across both calls.
        source = f"""(let direct (lambda (x) (lambda (n) x)))
(let via-copy (lambda (x) (let copy x) (lambda (n) copy)))
(let choose (lambda (index x)
  (let maker {selector})
  (maker x)))
(let run (lambda (count)
  (mut i 0)
  (mut total 0)
  (while (< i count)
    (let f (choose (% i 2) (+ i 65536)))
    (let g (choose (% i 2) [i]))
    (let row (g 1))
    (push! 3 row)
    (alter! total (+ total (f 1) (get 0 row) (get 1 (g 2))))
    (++ i))
  total))
(run {n})"""
        expected = sum(65536 + 2 * i + 3 for i in range(n))
        yield f"dynamic-factory-{name}/{n:05}", (source, str(expected))


if __name__ == "__main__":
    # Apply the scaling suite's exit and balance checks to scalar results.
    raise SystemExit(run("scaling", dict(cases())))
