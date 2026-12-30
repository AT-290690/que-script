"""Shared driver for the deterministic ownership regression suites."""

import argparse
import hashlib
import json
import os
import platform
import re
import subprocess
import tempfile
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from generate import BASELINE, ROOT, load_suite

REPO = ROOT.parents[1]
MODES = ("checked", "opt", "c")
UNOPTIMIZED = ("wasm-no-opt", "c-no-opt")


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def invoke(command, env, phase):
    try:
        process = subprocess.run(
            command, check=False, env=env, capture_output=True, timeout=15
        )
    except subprocess.TimeoutExpired:
        return {"status": "timeout", "phase": phase}

    def clean(data):
        return re.sub(r"\x1b\[[0-9;]*m", "", data.decode(errors="replace")).strip()

    return {
        "status": "ok" if process.returncode == 0 else "error",
        "phase": phase,
        "code": process.returncode,
        "stdout": clean(process.stdout),
        "stderr": clean(process.stderr),
    }


def parse_rc(stderr):
    reports = [line[7:] for line in stderr.splitlines() if line.startswith("QUE_RC ")]
    if len(reports) != 1:
        raise ValueError("expected one QUE_RC report")
    stats = json.loads(reports[0])
    fields = {"allocations", "deallocations", "retains", "releases", "peak_live", "live"}
    if not isinstance(stats, dict) or stats.keys() != fields | {"by_type"}:
        raise ValueError("unexpected RC fields")
    kinds = stats["by_type"]
    if not isinstance(kinds, dict) or kinds.keys() != {"vector", "closure", "record"}:
        raise ValueError("unexpected object kinds")
    values = [stats[key] for key in fields] + list(kinds.values())
    if any(type(value) is not int or value < 0 for value in values):
        raise ValueError("invalid RC count")
    total = stats["allocations"]
    if (
        sum(kinds.values()) != total
        or total - stats["deallocations"] != stats["live"]
        or not stats["live"] <= stats["peak_live"] <= total
        or stats["releases"] < stats["deallocations"]
        or stats["releases"] + stats["live"] > total + stats["retains"]
    ):
        raise ValueError("inconsistent RC counters")
    return stats


def execute(compiler, path, mode, env, debug_rc):
    flags = ["--debug-rc"] if debug_rc else []
    if mode in UNOPTIMIZED:
        env = dict(env, QUE_DEBUG_DISABLE_OPTS="1")
        mode = mode.removesuffix("-no-opt")
    if mode == "wasm":
        # Explicit --checked resets the optimisation profile.
        env = dict(env, QUE_DEVIRTUALIZE="off", QUE_OPT_PROOF_CODEGEN="0")
        return invoke([compiler, path, *flags], env, "wasm")
    if mode != "c":
        return invoke([compiler, path, "--" + mode, *flags], env, "wasm")
    with tempfile.TemporaryDirectory() as tmp:
        binary = Path(tmp) / "case"
        compiled = invoke(
            [compiler, "compile-c", path, "--out", binary, *flags], env, "compile-c"
        )
        if compiled["status"] != "ok":
            return compiled
        return invoke([binary], env, "native")


def run(label=None, cases=None, negative=None):
    """Run each selected program and return a nonzero exit code on any failure."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--que", type=Path, default=REPO / "target/release/que")
    parser.add_argument("--lib", type=Path)
    parser.add_argument(
        "--debug-rc", action="store_true", help="Collect and validate managed object counters"
    )
    parser.add_argument("--unoptimized", action="store_true",
                        help="Run Wasm and C without the typed optimiser")
    parser.add_argument("--jobs", type=int, default=3)
    parser.add_argument("--repeat", type=int, default=1)
    parser.add_argument(
        "--filter", type=re.compile, default=".", help="Match suite/name"
    )
    parser.add_argument(
        "--generate-only",
        action="store_true",
        help="Write sources and expectations without running a compiler",
    )
    if cases is None:
        parser.add_argument("label", nargs="?", default="run")
        parser.add_argument(
            "--suite",
            default="cases",
            choices=sorted(set(BASELINE["suite_sha256"]) - {"followup"}),
        )
    args = parser.parse_args()
    modes = UNOPTIMIZED if args.unoptimized else MODES
    if cases is None:
        if not re.fullmatch(r"[a-zA-Z0-9_.-]+", args.label):
            parser.error("use a run label without path separators")
        label = args.label
        cases = load_suite(args.suite)
    if args.repeat < 1 or args.jobs < 1:
        parser.error("repeat and jobs must be positive")
    selected = {k: v for k, v in cases.items() if args.filter.search(k)}
    controls = {k: v for k, v in (negative or {}).items() if args.filter.search(k)}
    if not selected and not controls:
        parser.error("no matching programs")

    work = ROOT / "work"
    work.mkdir(exist_ok=True)
    folder = Path(tempfile.mkdtemp(dir=work, prefix=label + "-"))
    print(folder, flush=True)
    expected = {}
    inputs = folder / "inputs"
    for name, (source, result) in selected.items():
        path = inputs / (name + ".que")
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source)
        expected[name] = result
    for name, source in controls.items():
        path = inputs / (name + ".que")
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source)
    (folder / "expected.json").write_text(
        json.dumps(expected, indent=2, sort_keys=True) + "\n"
    )
    if args.generate_only:
        print(len(selected), "runtime cases,", len(controls), "negative controls")
        return 0

    compiler = args.que.resolve()
    if not compiler.is_file():
        parser.error(
            "build the compiler with cargo build --release --bin que or supply --que"
        )
    libraries = (
        [args.lib]
        if args.lib
        else [
            ROOT / "snapshots/stable/que-lib.lisp",
            compiler.with_name("que-lib.lisp"),
            REPO / "dist/que-lib.lisp",
        ]
    )
    lib = next(
        (
            p.resolve()
            for p in libraries
            if p.is_file() and digest(p) == BASELINE["library"]
        ),
        None,
    )
    if lib is None:
        parser.error(
            "missing or changed baseline library; run ./scripts/bake.sh or supply --lib"
        )
    env = {k: v for k, v in os.environ.items() if not k.startswith("QUE_")}
    env.update(QUE_LIB_PATH=str(lib), QUE_WASM_RUNTIME="wasmtime")
    meta = {
        "compiler": digest(compiler),
        "library": digest(lib),
        "system": platform.platform(),
        "debug_rc": args.debug_rc,
        "modes": modes,
        "wasmtime": subprocess.check_output(
            ["wasmtime", "--version"], text=True
        ).strip(),
        "cc": subprocess.check_output(
            [env.get("CC", "cc"), "--version"], text=True
        ).splitlines()[0],
    }
    (folder / "build.json").write_text(json.dumps(meta, indent=2) + "\n")

    def check(task):
        name, trial = task
        path = inputs / (name + ".que")
        record = {
            "name": name,
            "trial": trial,
            "expected": expected[name],
            "source_sha256": digest(path),
        }
        for mode in modes:
            result = execute(compiler, path, mode, env, args.debug_rc)
            if result["status"] == "ok" and args.debug_rc:
                try:
                    rc = result["rc"] = parse_rc(result["stderr"])
                    # Scaling programs return scalars with no cached owners.
                    if label == "scaling" and (
                        rc["live"] or rc["allocations"] + rc["retains"] != rc["releases"]
                    ):
                        result["status"] = "unbalanced-rc"
                except ValueError as error:
                    result.update(status="invalid-rc", reason=str(error))
            if result["status"] == "ok" and result["stdout"] != expected[name]:
                result["status"] = "wrong"
            record[mode] = result
        return record

    failures = []
    tasks = [(name, trial) for trial in range(args.repeat) for name in sorted(selected)]
    with (
        (folder / "runs.jsonl").open("w") as log,
        ThreadPoolExecutor(args.jobs) as pool,
    ):
        for record in pool.map(check, tasks):
            print(json.dumps(record), file=log, flush=True)
            for mode in modes:
                status = record[mode]["status"]
                if label == "scaling" and "rc" in record[mode]:
                    rc = record[mode]["rc"]
                    print(record["name"], mode, "allocated", rc["allocations"],
                          "peak", rc["peak_live"], "live", rc["live"])
                if status != "ok":
                    failures.append((record["name"], record["trial"], mode, status))
                    print(*failures[-1], flush=True)

    if controls:
        with (folder / "rejections.jsonl").open("w") as log:
            for name in controls:
                path = inputs / (name + ".que")
                result = invoke([compiler, path, "--emit", "types"], env, "typecheck")
                print(json.dumps(dict(name=name, **result)), file=log)
                if (
                    result.get("code") != 1
                    or "must mutate its final parameter" not in result["stderr"]
                ):
                    failures.append((name, 0, "typecheck", "unexpected diagnostic"))

    if digest(compiler) != meta["compiler"] or digest(lib) != meta["library"]:
        raise RuntimeError("Compiler or library changed during the run")
    groups = {
        name: group
        for group, names in BASELINE["original_failures"].items()
        for name in names
    }
    summary = {
        "cases": len(selected),
        "repeat": args.repeat,
        "negative_controls": len(controls),
        "failures": failures,
        "compiler": meta["compiler"],
        "library": meta["library"],
    }
    if label == "replay":
        summary["groups"] = Counter(groups.get(name, "pass") for name in selected)
    (folder / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(
        len(tasks) * len(modes),
        "backend checks,",
        len(controls),
        "negative controls,",
        len(failures),
        "failures",
    )
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(run())
