import unittest
from unittest.mock import Mock

from budget import Admission
from test_receipts import EXPECTED, RATES, TRIAL, WORKLOAD, attempt, encode, summary


class BudgetTests(unittest.TestCase):
    def reserve(self, cost=2600000, tokens=110, *, spent=0, used=0):
        self.gateway = Mock()
        self.active()
        guard = Admission(dict(max_nanos=cost, max_tokens=tokens), RATES, spent, used)
        guard.configure(dict(contextWindow=100, maxTokens=10), self.gateway, WORKLOAD,
                        TRIAL, EXPECTED[TRIAL], 'mock')
        return guard

    def active(self, *rows, invalidated=False):
        end = summary(len(rows), complete=False)
        end['trial_id'] = TRIAL
        end['trials'][0].update(finalized_ms=None, invalidated=invalidated)
        end['pending_count'] = sum(r['status'] == 'pending' for r in rows)
        self.gateway.export.return_value = encode(*rows, end)

    def test_recording_required_before_first_request(self):
        for invalid, rows in [(True, []), (False, [attempt()])]:
            guard = self.reserve()
            self.active(*rows, invalidated=invalid)
            self.assertFalse(guard.admit())
            self.assertEqual(guard.requests, 0)

    def test_reserve_full_dispatch_before_start(self):
        self.assertTrue(self.reserve().admit())
        for kwargs in [dict(spent=1), dict(used=1)]:
            with self.assertRaisesRegex(ValueError, 'Insufficient budget'):
                self.reserve(**kwargs)

    def test_only_release_after_pricing_every_send(self):
        for extra, tokens, expected in [(0, 0, True), (-1, 0, False), (0, -1, False)]:
            guard = self.reserve(2600000 + 8 * 518000 + extra, 110 + 8 * 25 + tokens)
            self.assertTrue(guard.admit())
            self.active(*(dict(attempt(n), status='failed') for n in range(1, 8)), attempt(8))
            self.assertEqual(guard.admit(), expected)
            self.assertEqual(guard.stopped, not expected)
            self.assertEqual(self.gateway.export.call_count, 2)
            self.gateway.export.assert_called_with(WORKLOAD, TRIAL)

    def test_unknown_reasoning_blocks_next_request(self):
        for quality, value in [('missing', None), ('approximate', 2)]:
            guard = self.reserve(10**10, 10**6)
            self.assertTrue(guard.admit())
            row = attempt()
            row['tokens']['reasoning'] = dict(quality=quality, value=value)
            self.active(row)
            self.assertFalse(guard.admit())
            self.assertTrue(guard.stopped)
            self.assertEqual(guard.requests, 1)

    def test_never_reuse_outstanding_or_lost_reservations(self):
        pending = dict(attempt(), status='pending', completed_ms=None, route_status=None,
                       reported=None, estimate=None, upstream=None)
        pending['tokens'] = {k: dict(quality='missing', value=None) for k in pending['tokens']}
        for rows, invalid in [([], False), ([pending], False), ([attempt()], True),
                              ([dict(attempt(), route_status='unknown')], False)]:
            guard = self.reserve(10**10, 10**6)
            self.assertTrue(guard.admit())
            self.active(*rows, invalidated=invalid)
            self.assertFalse(guard.admit())
            self.active(attempt())
            self.assertFalse(guard.admit())
