#!/usr/bin/env python3
"""The reviewed random miss is never enough to pass a missing negative proof."""
import contextlib
import importlib.util
import io
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("owner", Path(__file__).with_name("check-composition.py"))
owner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(owner)


class VerdictTests(unittest.TestCase):
    def check(self, overrides):
        rows = owner.commands()
        seen = []

        def run(command):
            name, expected, kind = rows[len(seen)]
            self.assertEqual(command, expected)
            seen.append(name)
            if name in overrides:
                return overrides[name]
            if kind == "negative-sim":
                return 1, "[violation]"
            if kind == "negative-tlc":
                return 1, "[violation]\nInvariant q_inv is violated"
            if kind == "exhaustive":
                return 0, "[ok] No violation found\nModel checking completed. No error has been found."
            if kind == "bounded":
                return 0, "[ok] No violation found\nThe outcome is: NoError"
            return 0, ""

        with patch.object(owner, "run", side_effect=run), patch.object(owner.sys, "argv", ["owner"]), contextlib.redirect_stdout(io.StringIO()):
            owner.main()
        return seen

    def test_only_reviewed_miss_completes_when_targeted_negative_proof_passes(self):
        seen = self.check({"signal_wrong_ticket-negative-simulation": (0, "[ok] No violation found")})
        self.assertEqual(len(seen), 119)
        self.assertIn("signal_wrong_ticket-witness", seen)
        self.assertIn("signal_wrong_ticket-negative-tlc", seen)

    def test_miss_with_no_targeted_violation_fails(self):
        with self.assertRaisesRegex(SystemExit, "signal_wrong_ticket-negative-tlc"):
            self.check({"signal_wrong_ticket-negative-simulation": (0, "[ok] No violation found"),
                        "signal_wrong_ticket-negative-tlc": (0, "[ok] No violation found")})

    def test_another_random_miss_fails(self):
        with self.assertRaisesRegex(SystemExit, "second_owner-negative-simulation"):
            self.check({"second_owner-negative-simulation": (0, "[ok] No violation found")})

    def test_zero_exit_without_successful_solver_verdict_fails(self):
        with self.assertRaisesRegex(SystemExit, "fixed-exhaustive"):
            self.check({"fixed-exhaustive": (0, "unsupported expression")})
        with self.assertRaisesRegex(SystemExit, "initOpenClean-bounded"):
            self.check({"initOpenClean-bounded": (0, "[ok] No violation found")})

    def test_crash_is_not_a_negative_control(self):
        with self.assertRaisesRegex(SystemExit, "second_owner-negative-tlc"):
            self.check({"second_owner-negative-tlc": (1, "java error")})

    def test_missing_wrong_ticket_proof_fails_before_any_command(self):
        rows = [row for row in owner.commands() if row[0] != "signal_wrong_ticket-negative-tlc"]
        with patch.object(owner, "commands", return_value=rows):
            with self.assertRaisesRegex(SystemExit, "wrong-ticket targeted proof"):
                self.check({})

    def test_wrong_ticket_proof_must_target_the_reviewed_predicate(self):
        rows = owner.commands()
        for name, command, _ in rows:
            if name == "signal_wrong_ticket-negative-tlc":
                command[command.index("--invariant=CancelBeforeMatchingSignal")] = "--invariant=Safe"
        with patch.object(owner, "commands", return_value=rows):
            with self.assertRaisesRegex(SystemExit, "wrong-ticket targeted proof"):
                self.check({})


if __name__ == "__main__":
    unittest.main()
