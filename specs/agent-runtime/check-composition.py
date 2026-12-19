#!/usr/bin/env python3
"""Reviewed composition protocol with the Ready name operation; --list prints commands without running a verifier.

Each query keeps its declared 900-second ceiling. SIGNAL_WRONG_TICKET alone
may miss its random control (Reviews 379/388); its constructive witness and
targeted exhaustive negative must still pass. A miss remains visible in output.
"""
from pathlib import Path
import json
import os
import shlex
import signal
import subprocess
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
SOURCE = "session_composition.qnt"
INITIALS = (
    "initOpenClean", "initOpenHeld", "initOpenMixed", "initInterrupted",
    "initForeignPolicy", "initChosenReset", "initReadyUnknown",
    "initAdmissionCommitted", "initStreamUnpolled", "initFinishedObserved",
    "initReadyAfterSibling",
)


def commands():
    faults = json.loads((HERE / "composition-faults.json").read_text())
    rows = [
        ("version", ["quint", "--version"], "zero"),
        ("typecheck", ["quint", "typecheck", SOURCE], "zero"),
        ("fixed-tests", ["quint", "test", SOURCE, "--main=session_composition_fixed", "--max-samples=1"], "zero"),
    ]
    for fault in faults:
        name = fault["fault"].lower()
        rows.append((name + "-witness", ["quint", "test", SOURCE, "--main=session_composition_" + name, "--match=counterexampleTest", "--max-samples=1"], "zero"))
    verify = ["quint", "verify", SOURCE, "--apalache-version=0.62.4", "--verbosity=3"]
    tlc = ["--backend=tlc", "--tlc-config=" + str(ROOT / "shared/agent-runtime/specs/host/tlc.json")]
    rows.append(("fixed-exhaustive", verify + ["--main=session_composition_fixed"] + tlc + ["--init=init", "--invariant=Safe"], "exhaustive"))
    for initial in INITIALS:
        rows.append((initial + "-bounded", verify + ["--main=session_composition_fixed", "--init=" + initial, "--max-steps=8", "--invariant=Safe"], "bounded"))
    for initial in INITIALS:
        rows.append((initial + "-simulation", ["quint", "run", SOURCE, "--main=session_composition_fixed", "--init=" + initial, "--max-samples=20000", "--max-steps=40", "--seed=0x51a7", "--invariant=Safe"], "zero"))
    for fault in faults:
        name = fault["fault"].lower()
        main = "--main=session_composition_" + name
        initial = "--init=" + fault["initial"]
        invariant = "--invariant=" + fault["predicate"]
        rows.append((name + "-negative-simulation", ["quint", "run", SOURCE, main, initial, "--max-samples=20000", "--max-steps=40", "--seed=0x51a7", invariant], "negative-sim"))
        rows.append((name + "-negative-tlc", verify + [main] + tlc + [initial, invariant], "negative-tlc"))
    return rows


def run(command):
    print("COMMAND: " + shlex.join(command), flush=True)
    process = subprocess.Popen(command, cwd=HERE, stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT, text=True, start_new_session=True)
    try:
        output, _ = process.communicate(timeout=900)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGTERM)
        try:
            output, _ = process.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            output, _ = process.communicate()
        print(output, end="", flush=True)
        print("composition query exceeded 900 seconds; no pass", file=sys.stderr)
        raise SystemExit(124)
    print(output, end="", flush=True)
    return process.returncode, output


def main():
    rows = commands()
    targeted = [command for name, command, kind in rows
                if name == "signal_wrong_ticket-negative-tlc" and kind == "negative-tlc"]
    if len(targeted) != 1 or not all(flag in targeted[0] for flag in (
        "--main=session_composition_signal_wrong_ticket", "--backend=tlc",
        "--invariant=CancelBeforeMatchingSignal",
    )):
        raise SystemExit("missing or changed wrong-ticket targeted proof")
    if len(rows) != 119:
        raise SystemExit("composition command inventory differs from the reviewed 119")
    if sys.argv[1:] == ["--list"]:
        print(json.dumps(rows, indent=2))
        return
    if sys.argv[1:]:
        raise SystemExit("usage: check-composition.py [--list]")
    missed = False
    for name, command, kind in rows:
        code, output = run(command)
        if kind == "exhaustive":
            passed = code == 0 and "[ok] No violation found" in output and "Model checking completed. No error has been found." in output
        elif kind == "bounded":
            passed = code == 0 and "[ok] No violation found" in output and "The outcome is: NoError" in output
        elif kind == "negative-sim":
            passed = code != 0 and "[violation]" in output
        elif kind == "negative-tlc":
            passed = code != 0 and "[violation]" in output and "Invariant q_inv is violated" in output
        else:
            passed = code == 0
        if not passed:
            if name == "signal_wrong_ticket-negative-simulation" and code == 0 and "[ok] No violation found" in output:
                missed = True
                print("RANDOM CONTROL MISS: SIGNAL_WRONG_TICKET; witness and targeted negative TLC remain required", flush=True)
                continue
            raise SystemExit("composition check failed: " + name)
    print("composition: 119 commands completed; " + (
        "30 faults with three kinds of evidence; SIGNAL_WRONG_TICKET with two (random miss retained)"
        if missed else "all 31 faults with three kinds of evidence"), flush=True)


if __name__ == "__main__":
    main()
