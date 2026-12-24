"""Synthetic v1 receipts. Run with python3 -B -m unittest test_receipts."""

import json
import unittest
from uuid import UUID

import receipts


def uid(n):
    return str(UUID(int=n, version=4))


WORKLOAD, TRIAL = uid(1), uid(2)
LABELS = dict(agent='other', agent_version='test-1', config_id='sample')
EXPECTED = {TRIAL: tuple(LABELS.values())}
RATES = dict(threshold=272000, standard=[8000, 400, 10000, 40000], long=[16000, 800, 20000, 60000])
ZERO = dict(nanos=0, currency='usd', price_version=None)


def attempt(n=1, request=1, counts=(7, 5, 2, 11, 4), provider='mock', trial=TRIAL):
    route = dict(provider=provider, api='responses', billing='api', model='gpt-6.3-astra', effort='medium')
    keys = ['uncached_input', 'cache_read', 'cache_write', 'output', 'reasoning']
    return dict(schema_version=1, type='attempt', workload_id=WORKLOAD, trial_id=trial, **LABELS,
                request_id=uid(100 + request), attempt_id=uid(200 + n), purpose='inference',
                requested=dict(route, provider=None, billing=None), effective=route, upstream=dict(route),
                route_status='matched', dispatched_ms=10, completed_ms=20, status='succeeded',
                tokens={k: dict(quality='exact', value=v) for k, v in zip(keys, counts)},
                reported=dict(ZERO), estimate=dict(ZERO, nanos=99))


def summary(count=1, complete=True):
    trial = dict(trial_id=TRIAL, **LABELS, started_ms=1, finalized_ms=30, invalidated=False,
                 attempt_count=count, rejections=[])
    return dict(schema_version=1, type='summary', workload_id=WORKLOAD, trial_id=None,
                trials=[trial], complete=complete, attempt_count=count, pending_count=0)


def encode(*rows):
    return b''.join(json.dumps(row).encode() + b'\n' for row in rows)


def read(data, **kwargs):
    args = dict(workload_id=WORKLOAD, expected=EXPECTED, provider='mock', rates=RATES)
    return receipts.parse(data, **{**args, **kwargs})


class Receipts(unittest.TestCase):
    def test_price_each_dispatch_including_failure_and_compaction(self):
        first = attempt(counts=(270000, 1999, 1, 9, 8))
        first.update(status='failed', reported=None)
        retry = attempt(2, counts=(270000, 2000, 1, 9, 8))
        compact = attempt(3, request=2, counts=(1, 0, 0, 0, 0))
        compact.update(purpose='compaction')
        result = read(encode(first, retry, compact, summary(3)))[TRIAL]
        standard = 270000 * 8000 + 1999 * 400 + 10000 + 9 * 40000
        long = 270000 * 16000 + 2000 * 800 + 20000 + 9 * 60000
        self.assertEqual(result, dict(complete=True, route_matched=True, requests=2, attempts=3,
                                      retries=1, compactions=1, input_tokens=544002,
                                      uncached_input_tokens=540001, cache_read_tokens=3999,
                                      cache_write_tokens=2, output_tokens=18, reasoning_tokens=16,
                                      tokens=544020, reported_nanos=None, estimated_nanos=standard + long + 8000))

    def test_charges_are_independent(self):
        first = attempt()
        first.update(purpose='unknown', status='interrupted', route_status='unknown',
                     upstream=dict.fromkeys(first['upstream']))
        data = encode(first, summary())
        result = read(data)[TRIAL]
        self.assertTrue(result['complete'])
        self.assertFalse(result['route_matched'])
        self.assertEqual(result['reported_nanos'], 0)
        self.assertEqual(result['estimated_nanos'], 518000)
        self.assertIsNone(read(data, rates=dict(RATES, standard=None))[TRIAL]['estimated_nanos'])
        second = attempt(2)
        second['reported']['nanos'] = 123
        self.assertEqual(read(encode(first, second, summary(2)))[TRIAL]['reported_nanos'], 123)

    def test_rate_validation(self):
        data = encode(attempt(), summary())
        for change in (dict(threshold=-1), dict(long=[1, 2]), dict(standard=[False, 1, 1, 1])):
            with self.assertRaises(ValueError):
                read(data, rates=dict(RATES, **change))
        for change in (dict(threshold=None), dict(standard=[1, 1, 1, None])):
            result = read(data, rates=dict(RATES, **change))[TRIAL]
            self.assertIsNone(result['estimated_nanos'])
            self.assertEqual(result['reported_nanos'], 0)

    def test_large_integers(self):
        n = 2**64 - 1
        result = read(encode(attempt(counts=(n, 0, 0, 1, 1)), summary()))[TRIAL]
        self.assertEqual(result['tokens'], n + 1)
        self.assertEqual(result['estimated_nanos'], n * 16000 + 60000)

    def test_partial_usage(self):
        for quality, value in [('missing', None), ('approximate', 7)]:
            row = attempt()
            row['tokens']['cache_read'].update(quality=quality, value=value)
            result = read(encode(row, summary(complete=False)))[TRIAL]
            self.assertFalse(result['complete'])
            for key in ('tokens', 'input_tokens', 'cache_read_tokens', 'estimated_nanos'):
                self.assertIsNone(result[key])
            self.assertEqual(result['output_tokens'], 11)
            with self.assertRaises(ValueError):
                read(encode(row, summary()))

    def test_pending(self):
        row = attempt()
        row.update(status='pending', upstream=None, route_status=None, completed_ms=None,
                   reported=None, estimate=None)
        for token in row['tokens'].values():
            token.update(quality='missing', value=None)
        end = summary(complete=False)
        with self.assertRaises(ValueError):
            read(encode(row, end))
        end['pending_count'] = 1
        result = read(encode(row, end))[TRIAL]
        self.assertFalse(result['route_matched'])
        self.assertIsNone(result['reported_nanos'])
        self.assertIsNone(result['estimated_nanos'])
        row['completed_ms'] = 5
        with self.assertRaises(ValueError):
            read(encode(row, end))

    def test_incomplete_trials(self):
        empty = read(encode(summary(0, False)))[TRIAL]
        self.assertIsNone(empty['tokens'])
        self.assertIsNone(empty['estimated_nanos'])
        self.assertFalse(empty['route_matched'])
        for change in (dict(invalidated=True), dict(finalized_ms=None)):
            end = summary(complete=False)
            end['trials'][0].update(change)
            result = read(encode(attempt(), end))[TRIAL]
            self.assertFalse(result['complete'])
            self.assertIsNone(result['reported_nanos'])
            self.assertIsNone(result['estimated_nanos'])

    def test_trial_filter_and_workload(self):
        manifest = {**EXPECTED, uid(3): EXPECTED[TRIAL]}
        first = attempt(provider='open_ai')
        end = summary()
        end['trial_id'] = TRIAL
        data = encode(first, end)
        with self.assertRaises(ValueError):
            read(data, provider='open_ai')
        result = read(data, provider='open_ai', expected=manifest, trial_id=TRIAL)
        self.assertEqual(list(result), [TRIAL])
        end = summary()
        with self.assertRaises(ValueError):
            read(encode(first, end), provider='open_ai', expected=manifest)
        end['trials'].append(dict(end['trials'][0], trial_id=uid(3), finalized_ms=None))
        end.update(attempt_count=2, complete=False)
        second = attempt(2, 2, trial=uid(3), provider='open_ai')
        result = read(encode(first, second, end), expected=manifest, provider='open_ai')
        self.assertTrue(result[TRIAL]['complete'])
        self.assertFalse(result[uid(3)]['complete'])

    def test_missing_upstream_evidence(self):
        for field in ('model', 'effort'):
            row = attempt()
            row['upstream'][field] = None
            result = read(encode(row, summary()))[TRIAL]
            self.assertTrue(result['complete'])
            self.assertFalse(result['route_matched'])

    def test_invalid_routes(self):
        for name in ('requested', 'effective', 'upstream'):
            for key in ('model', 'effort', 'provider', 'api', 'billing'):
                with self.subTest(name=name, key=key), self.assertRaises(ValueError):
                    row = attempt()
                    row[name][key] = 'unexpected'
                    read(encode(row, summary()))
        with self.assertRaises(ValueError):
            read(encode(attempt(), summary()), provider='open_ai')

    def test_invalid_attempt(self):
        for key, value in [('route_status', 'contradicted'), ('agent', 'wrong'), ('agent_version', 'wrong'),
                           ('config_id', 'wrong'), ('request_id', 'bad'), ('trial_id', uid(3)),
                           ('attempt_id', uid(4).replace('-', '')), ('schema_version', True),
                           ('reported', dict(ZERO, currency='eur')), ('estimate', dict(ZERO, nanos=-1)),
                           ('purpose', 'other'), ('workload_id', uid(5)), ('completed_ms', None)]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                read(encode(dict(attempt(), **{key: value}), summary()))
        for value in (None, -1, 2**64, 1.0, True, 12):
            row = attempt()
            row['tokens']['reasoning']['value'] = value
            with self.subTest(value=value), self.assertRaises(ValueError):
                read(encode(row, summary()))

    def test_invalid_summary(self):
        for change in (dict(config_id='wrong'), dict(attempt_count=2), dict(rejections=[{}])):
            end = summary()
            end['trials'][0].update(change)
            with self.assertRaises(ValueError):
                read(encode(attempt(), end))
        for change in (dict(attempt_count=2), dict(schema_version=2), dict(pending_count=True),
                       dict(trials=[]), dict(trials=summary()['trials'] * 2), dict(complete=False)):
            with self.assertRaises(ValueError):
                read(encode(attempt(), dict(summary(), **change)))

    def test_invalid_framing(self):
        row, end = encode(attempt()), encode(summary())
        for data in (b'', row, end, row + row + encode(summary(2)), row + end + end,
                     row + end[:-1], row + end + b'\n', b'\xff\n', b'{\n', b'[]\n',
                     row.replace(b'{', b'{"type":"attempt",', 1) + end):
            with self.assertRaises(ValueError):
                read(data)


if __name__ == '__main__':
    unittest.main()
