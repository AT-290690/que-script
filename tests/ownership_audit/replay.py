"""Replay the original runtime corpus without any retained run logs."""

from generate import BASELINE, load_suite
from run import run


def renamed_case(suite, name):
    # The original helper names referred to a host function and a macro.
    # Follow-up tests run these examples under unambiguous names.
    if suite == "reductions" and name.endswith("-helper"):
        return "clear!", "wipe!"
    if suite == "minimized" and name == "factory-apply":
        return "apply", "invoke"
    return None


def baseline_cases():
    cases = {}
    for suite in BASELINE["suite_sha256"]:
        if suite in ("pilot", "followup"):
            continue
        for name, example in load_suite(suite).items():
            if not renamed_case(suite, name):
                cases[f"{suite}/{name}"] = example
    return cases


if __name__ == "__main__":
    raise SystemExit(run("replay", baseline_cases()))
