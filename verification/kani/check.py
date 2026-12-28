#!/usr/bin/env python3
"""Verify production session policy and require three broken variants to fail.

Only temporary copies are mutated. Full verifier logs and a JSON summary are
retained in --artifacts (or a new directory under JCODE_SCRATCH_DIR).
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[2]
POLICY = Path("crates/jcode-app-core/src/session_policy.rs")
HARNESS = Path("verification/kani/session_policy.rs")
HARNESSES = (
    "replacement_preserves_mode_for_every_startup_default",
    "startup_defaults_respect_all_explicit_routes",
    "saved_local_account_must_match_before_a_turn",
    "legacy_reload_can_switch_local_to_serverless",
)
KANI_VERSION = "0.68.0"
MUTATIONS = (
    ("lost-local-flag", '"--no-serverless"', '""', HARNESSES[0],
     "replacement mode is explicit"),
    ("ignored-local-opt-out", "&& !no_serverless", "", HARNESSES[1],
     "explicit routes suppress startup defaults"),
    ("fail-open-account", "!serverless_byok && expected.is_some() && expected != observed",
     "false", HARNESSES[2], "mismatched local account must block"),
)


def expected_counterexample(output, message):
    """A compile/tool error or a different failed property is not a control."""
    if "VERIFICATION:- FAILED" not in output:
        return False
    checks = re.split(r"(?m)^Check \d+:", output)[1:]
    failures = [check for check in checks if "Status: FAILURE" in check]
    if any(any(marker in check.lower() for marker in (
            "unwinding assertion", "unsupported construct", "undefined function")) for check in failures):
        return False
    return any(message in check for check in failures)


def run_verifier(root, artifacts, name, harness=None):
    command = ["kani", str(root / HARNESS), "--target-dir", str(artifacts / name / "target"),
               "--default-unwind", "32", "--output-format", "regular" if harness else "terse"]
    if harness:
        command += ["--harness", harness, "--exact"]
    process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                               text=True, start_new_session=True)
    try:
        stdout, stderr = process.communicate(timeout=300)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGKILL)
        stdout, stderr = process.communicate()
        (artifacts / f"{name}.log").write_text(stdout + stderr + "\nVERIFIER TIMEOUT\n")
        raise
    output = stdout + stderr
    (artifacts / f"{name}.log").write_text(output)
    return process.returncode, output


def check(artifacts):
    version = subprocess.run(["kani", "--version"], capture_output=True, text=True, check=True).stdout
    if f"Kani Rust Verifier {KANI_VERSION} " not in version:
        raise RuntimeError(f"Expected Kani {KANI_VERSION}, found: {version.strip()}")
    source = (ROOT / POLICY).read_text()
    summary = {
        "kani_version": version.strip(),
        "production_sha256": hashlib.sha256(source.encode()).hexdigest(),
        "harness_sha256": hashlib.sha256((ROOT / HARNESS).read_bytes()).hexdigest(),
        "account_domain": [None, "", "otter", "other"],
        "default_unwind": 32,
        "results": [],
    }
    try:
        code, output = run_verifier(ROOT, artifacts, "production")
        if code != 0 or output.count("VERIFICATION:- SUCCESSFUL") != len(HARNESSES) or not all(
                f"Checking harness {name}..." in output for name in HARNESSES):
            raise AssertionError(f"Production proofs did not all pass:\n{output}")
        summary["results"].append({"name": "production", "verified_harnesses": len(HARNESSES)})
        print(f"PASS: {len(HARNESSES)} production-linked Kani harnesses", flush=True)
        for name, old, new, harness, message in MUTATIONS:
            if source.count(old) != 1:
                raise AssertionError(f"Mutation {name} no longer matches production exactly once")
            mutant = artifacts / name / "source"
            for relative in (POLICY, HARNESS):
                (mutant / relative).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(ROOT / relative, mutant / relative)
            (mutant / POLICY).write_text(source.replace(old, new, 1))
            code, output = run_verifier(mutant, artifacts, name, harness)
            if code == 0 or not expected_counterexample(output, message):
                raise AssertionError(f"Mutation {name} lacked the required counterexample:\n{output}")
            summary["results"].append({"name": name, "rejected": True, "property": message})
            print(f"PASS: rejected {name} at '{message}'", flush=True)
        summary["result"] = "passed"
    except BaseException as error:
        summary["result"] = "failed"
        summary["error"] = repr(error)
        raise
    finally:
        (artifacts / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", type=Path)
    options = parser.parse_args()
    if options.artifacts:
        options.artifacts.mkdir(parents=True, exist_ok=False)
        destination = options.artifacts.resolve()
    else:
        destination = Path(tempfile.mkdtemp(prefix="session-kani-", dir=os.environ.get("JCODE_SCRATCH_DIR")))
    print(f"Artifacts: {destination}", flush=True)
    check(destination)
