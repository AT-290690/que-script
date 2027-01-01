"""Run with python3 tests/ownership_audit/test_debug_rc.py after a release build."""

import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

from run import MODES, REPO, UNOPTIMIZED, execute, parse_rc
from scaling import workloads

QUE = REPO / "target/release/que"
PROGRAM = """(record Row value Int)
(let make-row (lambda (x) (Row x)))
(let make-f (lambda (n) (lambda () n)))
(let run (lambda (x)
  (let row (make-row x))
  (let f (make-f x))
  (let rows [])
  (push! [x] rows)
  (+ (Row/value row) (f) (f) (length rows))))
(run 9)
"""


def invoke(*command):
    env = {k: v for k, v in os.environ.items() if not k.startswith("QUE_")}
    return subprocess.run(
        command, env=env, check=True, capture_output=True, text=True, timeout=15
    )


class DebugRc(unittest.TestCase):
    def test_invalid_reports_fail_the_audit(self):
        stats = {
            "allocations": 1, "deallocations": 0, "live": 1, "peak_live": 1,
            "retains": 0, "releases": 0,
            "by_type": {"vector": 1, "closure": 0, "record": 0},
        }
        report = "QUE_RC " + json.dumps(stats)
        self.assertEqual(parse_rc("runtime message\n" + report), stats)
        for stderr in ("", report + "\n" + report, "QUE_RC {}", "QUE_RC broken"):
            with self.assertRaises(ValueError):
                parse_rc(stderr)
        for key, value in [
            ("allocations", 2), ("live", 0), ("peak_live", 0),
            ("retains", -1), ("releases", 1), ("live", True),
        ]:
            with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                parse_rc("QUE_RC " + json.dumps({**stats, key: value}))

    def test_managed_lifetimes(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "case.que"
            source.write_text(PROGRAM)
            binary = Path(tmp) / "case"
            for mode in ("checked", "opt", "c"):
                with self.subTest(mode=mode):
                    if mode == "c":
                        invoke(
                            QUE, "compile-c", source, "--out", binary,
                            "--silent", "--debug-rc",
                        )
                        result = invoke(binary)
                    else:
                        result = invoke(
                            QUE, source, "--" + mode, "--no-result", "--debug-rc"
                        )
                    self.assertEqual(result.stdout, "")
                    self.assertEqual(parse_rc(result.stderr), {
                        "allocations": 4,
                        "deallocations": 4,
                        "retains": 1,
                        "releases": 5,
                        "peak_live": 4,
                        "live": 0,
                        "by_type": {"vector": 2, "closure": 1, "record": 1},
                    })

    def check_closure_program(
        self, program, expected, max_live=None, *, check_balance=False, modes=MODES
    ):
        env = {k: v for k, v in os.environ.items() if not k.startswith("QUE_")}
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "case.que"
            source.write_text(program)
            for mode in modes:
                with self.subTest(mode=mode):
                    result = execute(QUE, source, mode, env, True)
                    self.assertEqual(result["status"], "ok", result)
                    self.assertEqual(result["stdout"], expected)
                    stats = parse_rc(result["stderr"])
                    if check_balance:
                        # Releasing a borrowed alias twice can leave zero
                        # live objects despite an ownership error.
                        self.assertEqual(stats["allocations"] + stats["retains"], stats["releases"])
                    if max_live is not None:
                        self.assertEqual(stats["live"], 0)
                        self.assertLessEqual(stats["peak_live"], max_live)

    def test_structural_fusion_renamed_terminals(self):
        # Each consumer has a different name and different local bindings
        # from the standard library. Check lowering as well as the result.
        code = """
        (let tally (lambda (data)
          (mut total 0)
          (loop cursor (< cursor (length data)) (alter! total (+ total (get cursor data))))
          total))
        (let avg (lambda (data) (/ (tally data) (length data))))
        (let exists (lambda (p data)
          (mut k 0)
          (let n (length data))
          (while (and (< k n) (not (p (get k data)))) (alter! k (+ k 1)))
          (> n k)))
        (let all-ok (lambda (p data)
          (mut k 0)
          (let n (length data))
          (while (and (< k n) (p (get k data))) (alter! k (+ k 1)))
          (not (> n k))))
        (let locate (lambda (p data)
          (mut k 0)
          (mut pos -1)
          (let n (length data))
          (while (and (< k n) (= pos -1))
            (if (p (get k data)) (alter! pos k) (alter! k (+ k 1))))
          pos))
        (let vals [1 2 3 4 5 6])
        {[(avg (filter even? vals)) (locate (lambda (x) (> x 3)) (filter even? vals))]
         [(exists even? (map square vals)) (all-ok even? (map square vals))]}
        """
        env = {k: v for k, v in os.environ.items() if not k.startswith("QUE_")}
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "case.que"
            source.write_text(code)
            optimized = invoke(QUE, source, "--emit", "opt-source").stdout
            self.assertEqual(optimized.count("(while "), 4, optimized)
            self.assertIn("(mut __fuse_sum", optimized)
            self.assertIn("(mut __fuse_idx_after_filter", optimized)
            self.assertEqual(optimized.count("(mut __fuse_flag"), 2, optimized)
            # The shared top-level input itself remains live in Wasm.
            # Use the same input and result shape without any pipelines.
            baseline = Path(tmp) / "baseline.que"
            baseline.write_text("""(let vals [1 2 3 4 5 6])
                {[(get 3 vals) (get 0 vals)] [true false]}""")
            for mode in ("opt", "c"):
                plain = execute(QUE, baseline, mode, env, True)
                self.assertEqual(plain["status"], "ok", plain)
                reference = parse_rc(plain["stderr"])
                for fusion in ("off", "conservative", "aggressive"):
                    result = execute(QUE, source, mode, dict(env, QUE_FUSION=fusion), True)
                    self.assertEqual(result["status"], "ok", result)
                    self.assertEqual(result["stdout"], "{ [4 1] [true false] }", result)
                    if fusion != "off":
                        stats = parse_rc(result["stderr"])
                        for key in ("live", "allocations"):
                            self.assertLessEqual(stats[key], reference[key], (mode, fusion, key))

    def test_structural_fusion_collection_owners(self):
        programs = [
            ("(some/i? (lambda (x i) (= x i)) (filter even? [1 3 5]))", "true"),
            ("(sum (map length (window 2 [1 2 3 4])))", "6"),
            ("(map (lambda (p) (+ (fst p) (snd p))) (zip {[1 2] [3 4]}))", "[4 6]"),
            ("(unzip (filter (lambda (p) (> (fst p) 0)) [{1 2} {0 3} {4 5}]))",
             "{ [1 4] [2 5] }"),
            ("""(let row [1])
                (let observe (lambda (out) (push! 2 out) (length row)))
                (observe (flat-map (lambda (x) row) [4]))""", "2"),
        ]
        env = {k: v for k, v in os.environ.items() if not k.startswith("QUE_")}
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "case.que"
            for code, expected in programs:
                source.write_text(code)
                for mode in ("opt", "c"):
                    for fusion in ("off", "conservative", "aggressive"):
                        result = execute(QUE, source, mode, dict(env, QUE_FUSION=fusion), True)
                        self.assertEqual(result["status"], "ok", result)
                        self.assertEqual(result["stdout"], expected, (mode, fusion, code))
                        stats = parse_rc(result["stderr"])
                        if fusion == "off":
                            baseline = stats
                        else:
                            self.assertLessEqual(stats["live"], baseline["live"], (mode, fusion, code))

    def test_structural_fusion_stage_limit(self):
        code = """(let twice (lambda (xs) (map (lambda (x) (* 2 x)) xs)))
        (let total (lambda (xs) (sum xs)))
        (|> [1 2 3] twice twice twice twice twice twice twice twice total)"""
        env = {k: v for k, v in os.environ.items() if not k.startswith("QUE_")}
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "case.que"
            source.write_text(code)
            for fusion, loops in (("conservative", 2), ("aggressive", 1)):
                settings = dict(env, QUE_FUSION=fusion)
                optimized = subprocess.run(
                    [QUE, source, "--emit", "opt-source"], env=settings,
                    check=True, capture_output=True, text=True, timeout=15,
                ).stdout
                self.assertEqual(optimized.count("(while "), loops, optimized)
                result = execute(QUE, source, "opt", settings, False)
                self.assertEqual(result["stdout"], "1536", result)

    def test_structural_fusion_modes(self):
        programs = [
            ("""(let double-all (lambda (xs)
                (let out [])
                (loop i (< i (length xs)) (push! (* 2 (get i xs)) out))
                out))
            (let total (lambda (xs)
                (mut acc 0)
                (loop i (< i (length xs)) (alter! acc (+ acc (get i xs))))
                acc))
            (|> [1 2 3] double-all total)""", "12", {"opt": 2, "c": 0}),
            ("""(let twice (lambda (xs) (map (lambda (x) (* 2 x)) xs)))
            (let positives (lambda (xs) (filter (lambda (x) (> x 0)) xs)))
            (let total (lambda (xs) (sum xs)))
            (|> [1 -2 3] twice positives total)""", "8", {"opt": 3, "c": 2}),
        ]
        env = {k: v for k, v in os.environ.items() if not k.startswith("QUE_")}
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "case.que"
            for code, expected, unfused_live in programs:
                source.write_text(code)
                for mode in ("opt", "c"):
                    counts = {}
                    for fusion in ("off", "conservative", "aggressive"):
                        result = execute(QUE, source, mode, dict(env, QUE_FUSION=fusion), True)
                        self.assertEqual(result["status"], "ok", result)
                        self.assertEqual(result["stdout"], expected, (mode, fusion))
                        stats = parse_rc(result["stderr"])
                        # Track the existing unfused ownership gaps as upper
                        # bounds. Fused loops must release every allocation.
                        limit = unfused_live[mode] if fusion == "off" else 0
                        self.assertLessEqual(stats["live"], limit, (mode, fusion))
                        counts[fusion] = stats["allocations"]
                    self.assertLess(counts["conservative"], counts["off"], (mode, counts))
                    self.assertEqual(counts["conservative"], counts["aggressive"])

    def test_fusion_allocates_only_the_result_and_output_formatting(self):
        # Compare with a literal result to discount Wasm's formatting buffers.
        expected = "[220 4 2 6 15]"
        program = """[(sum (map square (filter even? (range 1 10))))
          (mean (filter even? (range 1 6)))
          (find (lambda (x) (= x 6)) (filter even? (range 1 10)))
          (reduce/until + (lambda (a x) (> x 3)) 0 (range 1 6))
          (sum (map/i (lambda (x i) (+ x i)) (filter even? (range 1 6))))]"""
        env = {k: v for k, v in os.environ.items() if not k.startswith("QUE_")}
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "case.que"
            for mode in ("opt", "c"):
                with self.subTest(mode=mode):
                    stats = []
                    for code in (expected, program):
                        source.write_text(code)
                        result = execute(QUE, source, mode, env, True)
                        self.assertEqual(result["status"], "ok", result)
                        self.assertEqual(result["stdout"], expected)
                        stats.append(parse_rc(result["stderr"]))
                    for key in ("allocations", "retains", "live"):
                        self.assertLessEqual(stats[1][key], stats[0][key], key)

    def test_tail_call_releases_managed_locals_after_evaluating_arguments(self):
        # Both scopes own a vector. The swap needs the old a, and the base
        # case reads xs before releasing it. Depth exceeds a normal Wasm stack.
        self.check_closure_program(
            """(letrec walk (lambda (n a b)
              (let xs [n a b])
              (if (= n 0) (get 1 xs)
                (do (let step [1]) (walk (- n (get 0 step)) (get 2 xs) a)))))
            (walk 100001 7 9)""",
            "9", 2, check_balance=True, modes=MODES + UNOPTIMIZED,
        )

    def test_tail_call_preserves_keys_inserted_into_captured_set(self):
        # +N, 1-N repeats N after 2N steps. The final lookup uses the first
        # key after the frame that inserted it has released its own reference.
        self.check_closure_program(
            """(let seen (Set/new))
            (Set/add! "0" seen)
            (let nums [10000 -9999])
            (letrec search? (lambda (acc i)
              (let s (+ acc (get i nums)))
              (let key (Integer->String s))
              (if (not (Set/has? key seen))
                (do (Set/add! key seen) (search? s (% (+ i 1) (length nums))))
                s)))
            (search? 0 0)""",
            "10000",
        )

    def test_ownership_without_typed_optimisation(self):
        programs = dict(workloads())
        for kind, peak in [
            ("indirect-invoke-capture", 2),
            ("layered-lookup-fresh", 4),
            ("partial-escape", 8),
            ("polymorphic-forward", 3),
            ("retained", 102),
        ]:
            with self.subTest(workload=kind):
                program, expected = programs[kind + "/00100"]
                self.check_closure_program(
                    program, expected, peak, check_balance=True, modes=UNOPTIMIZED
                )

    def test_tuple_ownership_after_call_specialisation(self):
        # The scalar and vector calls select different implementations.
        # Their enclosing tuple must keep its field layout after rewriting.
        self.check_closure_program(
            """(let wrap (lambda (x) [x]))
{(wrap 7) (wrap [9])}""",
            "{ [7] [[9]] }", modes=MODES + UNOPTIMIZED,
        )

    def test_push_preserves_borrowed_rows_without_typed_optimisation(self):
        self.check_closure_program(
            """(let run (lambda (x)
  (let row [x])
  (let rows [])
  (push! row rows)
  (push! [1] rows)
  (+ (get 0 row) (get 0 (get 0 rows)) (get 0 (get 1 rows)))))
(run 9)""",
            "19", 3, check_balance=True, modes=UNOPTIMIZED,
        )

    def test_loop_closures_are_released_each_iteration(self):
        for name, (program, expected) in workloads():
            if name.startswith("closure/") or name.startswith("closure-twice/"):
                with self.subTest(workload=name):
                    # Wasm can have two live vectors while printing the sum.
                    self.check_closure_program(program, expected, max_live=2)

    def test_managed_closure_results_release_each_iteration(self):
        for name, (program, expected) in workloads():
            if name.startswith("managed-"):
                with self.subTest(workload=name):
                    self.check_closure_program(program, expected, max_live=3)

    def test_indirect_closure_results_release_each_iteration(self):
        for name, (program, expected) in workloads():
            if name.startswith("indirect-"):
                with self.subTest(workload=name):
                    self.check_closure_program(program, expected, max_live=2)

    def test_multiple_captures_and_polymorphic_callbacks(self):
        for name, (program, expected) in workloads():
            if name.startswith(("captures-", "polymorphic-")) and name.endswith("/10000"):
                with self.subTest(workload=name):
                    bound = 5 if name.startswith(("captures-", "polymorphic-factory-wrapped/")) else 3
                    self.check_closure_program(
                        program, expected, max_live=bound, check_balance=True,
                        modes=MODES + UNOPTIMIZED if name.startswith("polymorphic-factory") else MODES,
                    )

    def test_runtime_factory_selection(self):
        for name, (program, expected) in workloads():
            if name.startswith("dynamic-factory-") and name.endswith("/10000"):
                with self.subTest(workload=name):
                    self.check_closure_program(
                        program, expected, 3, check_balance=True, modes=MODES + UNOPTIMIZED,
                    )

    def test_runtime_factory_selection_preserves_order(self):
        for selector, expected in [
            ("(if (= i 0) small large)", "514"),
            ("(get i [small medium large])", "334"),
        ]:
            program = f"""(let small (lambda (x) (lambda (y) (+ x y))))
(let medium (lambda (x) (lambda (y) (+ x y 10))))
(let large (lambda (x) (lambda (y) (+ x y 100))))
(let choose (lambda (i x)
  (let maker {selector})
  (maker x)))
(let run (lambda (n)
  (mut total 0)
  (mut i 0)
  (while (< i n)
    (let f (choose i i))
    (alter! total (+ total (* (+ 1 i) (f 1))))
    (++ i))
  total))
(run 3)"""
            with self.subTest(selector=selector):
                self.check_closure_program(
                    program, expected, 2, check_balance=True, modes=MODES + UNOPTIMIZED,
                )

    def test_checked_factory_lookup_preserves_bounds_check(self):
        program = """(let first-maker (lambda (x) (lambda (y) (+ x y))))
(let second-maker (lambda (x) (lambda (y) (- x y))))
(let choose (lambda (i x)
  (let maker (get i [first-maker second-maker]))
  (maker x)))
(let run (lambda (i)
  (let f (choose i 5))
  (f 2)))
(run 2)"""
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "bounds.que"
            source.write_text(program)
            env = {k: v for k, v in os.environ.items() if not k.startswith("QUE_")}
            result = execute(QUE, source, "checked", env, True)
            self.assertEqual(result["status"], "error", result)
            self.assertIn("runtime error", result["stderr"])

    def test_factory_specialization_respects_lexical_names(self):
        # A user function may have the same name as a generated worker.
        # The callback parameter also shadows the top-level factory.
        self.check_closure_program(
            """(let __factory_0 (lambda (n) (+ 1 n)))
(let make (lambda (x) (let saved x) (lambda (n) saved)))
(let use-other (lambda (make x) (make x)))
(let run (lambda (i)
  (let f (make i))
  (let g (make [i]))
  (let row (g 0))
  (+ (use-other __factory_0 i) (f 2) (get 0 row))))
(run 7)""",
            "22", 3, check_balance=True, modes=MODES + UNOPTIMIZED,
        )

    def test_length_releases_temporary_and_preserves_borrowed_vector(self):
        for read, expected in [("(car (f 0))", "7"), ("(length (f 0))", "4"), ("(get 1 (f 0))", "3")]:
            program = f"""(let make (lambda (x)
  (let saved (if (= (length [1]) 1) x x))
  (lambda (n) saved)))
(let run (lambda (n)
  (let row [n])
  (let f (make row))
  (let size (length row))
  (push! size row)
  (+ (length row) {read})))
(run 5)"""
            with self.subTest(read=read):
                self.check_closure_program(
                    program, expected, 3, check_balance=True, modes=MODES + UNOPTIMIZED,
                )

    def test_partial_callbacks_survive_repeated_calls(self):
        for name, (program, expected) in workloads():
            if name.startswith("partial-") and name.endswith("/10000"):
                with self.subTest(workload=name):
                    self.check_closure_program(program, expected, max_live=8)

    def test_layered_helpers_release_single_use_results(self):
        for name, (program, expected) in workloads():
            if name.startswith("layered-") and name.endswith("/10000"):
                with self.subTest(workload=name):
                    self.check_closure_program(program, expected, max_live=5)

    def test_runtime_selected_closures_keep_their_captures(self):
        peaks = {
            "selected-curried": 6, "selected-grouped": 6, "selected-scalar": 6,
            "selected-triple": 7, "selected-four": 8, "selected-allocated": 8,
        }
        for name, (program, expected) in workloads():
            if name.startswith("selected-") and name.endswith("/10000"):
                with self.subTest(workload=name):
                    bound = peaks.get(name.split("/")[0], 5)
                    self.check_closure_program(program, expected, max_live=bound)

    def test_one_call_site_selects_flat_or_curried_workers(self):
        # The flat worker borrows its capture. The other creates a vector
        # after two intermediate calls. Each pair contributes 3 + 130.
        self.check_closure_program(
            """(let flat (lambda (x) (lambda (a b c) x)))
(let staged (lambda (x) (lambda (a) (lambda (b) (lambda (c) [(+ (get 0 x) (* a 100) (* b 10) c)])))))
(let run (lambda (n)
  (let fs [(flat [3]) (staged [7])])
  (mut i 0)
  (mut total 0)
  (while (< i n)
    (let row ((get (% i 2) fs) 1 2 3))
    (alter! total (+ total (get 0 row)))
    (alter! i (+ i 1)))
  total))
(run 10000)""",
            "665000",
            max_live=8,
        )

    def test_forwarding_preserves_scope_order_and_repeated_calls(self):
        for program, expected in [
            ("""(let make (lambda (x) (lambda () x)))
(let invoke (lambda (f) (f)))
(let twice (lambda (f) (+ (f) (f))))
(let run (lambda (invoke n) (invoke (make n))))
(+ (invoke (make 1)) (run twice 5))""", "11"),
            ("""(let make (lambda (x) (lambda (a b) (+ x (- a b)))))
(let invoke (lambda (f a b) (f b a)))
(invoke (make 10) 5 3)""", "8"),
            ("""(let make (lambda (x) (lambda (a b) (+ x (- a b)))))
(let invoke (lambda (f a b) (f a b)))
(invoke (make 10) 5 3)""", "12"),
            ("""(let make (lambda (x) (lambda () [x])))
(let run (lambda (n)
  (mut i n)
  (let f (make i))
  (alter! i (+ i 1))
  (let g f)
  (let row (g))
  (get 0 row)))
(run 6)""", "6"),
        ]:
            with self.subTest(program=program):
                self.check_closure_program(program, expected)

    def test_alias_and_original_survive_nested_calls(self):
        self.check_closure_program(
            """(let make (lambda (x) (lambda (y) (+ x y))))
(let run (lambda (n)
  (let f (make n))
  (let g f)
  (+ (g 1) (f ((make 2) (+ n 3))))))
(run 10)""",
            "36", max_live=2,
        )

    def test_temporary_callee_survives_argument_evaluation(self):
        self.check_closure_program(
            """(let make (lambda (x) (lambda (y) (+ x y))))
(let run (lambda (n) ((make n) ((make 2) (+ n 3)))))
(run 10)""",
            "25", max_live=2,
        )

    def test_managed_result_survives_temporary_callee(self):
        self.check_closure_program(
            """(let make (lambda (x) (lambda () x)))
(let run (lambda (n)
  (let xs ((make [n])))
  (push! 7 xs)
  xs))
(run 5)""",
            "[5 7]",
        )

    def test_default_artifacts_have_no_counters(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "case.que"
            source.write_text(PROGRAM)
            binary = Path(tmp) / "case"
            invoke(QUE, "compile-c", source, "--out", binary)
            c = binary.with_suffix(".c").read_text()
            wat = invoke(QUE, source, "--emit", "wat", "--wasi").stdout
            self.assertNotIn("q_rc_", c)
            self.assertNotIn("$__rc_", wat)
            for artifact in (c, wat):
                self.assertNotIn("QUE_RC ", artifact)
            for result in (invoke(binary), invoke(QUE, source)):
                self.assertEqual(result.stdout, "28\n")
                self.assertNotIn("QUE_RC ", result.stderr)


if __name__ == "__main__":
    unittest.main()
