"""Exercise the complete driver with synthetic Responses and a local trial recorder."""

import asyncio
from contextlib import contextmanager
from http.server import HTTPServer
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
import unittest
from unittest.mock import Mock, patch
from uuid import uuid4

from budget import Admission
from pilot import ROOT, campaign, check_grade, configuration, daemon_token, limits, review, snapshot
from agents import LOCAL, TOOLS
from fixture import Fixture, MARKER, MODEL, MODEL_INFO, PROMPT
from gateway import Coordinator, PINS
from pilot_report import joined, render_pilot
from test_receipts import EXPECTED, TRIAL, WORKLOAD, attempt, encode, summary
from run import prepare_task
from tasks import task_digest
from worker import IMAGE


RATES = dict(standard=[2000, 250, 2500, 8000], long=[4000, 500, 5000, 12000],
             threshold=272000, source='synthetic', effective_date='fixture',
             contextWindow=MODEL_INFO['contextWindow'], maxTokens=MODEL_INFO['maxTokens'])


def new_id():
    return str(uuid4())


class LocalRecording(Coordinator):
    def __init__(self):
        self.batches = {}
        self.active = None

    def create(self):
        self.workload = new_id()
        return self.workload

    def _control(self, path, payload=None):
        if payload is None:
            if not path.endswith('/' + self.active):
                raise ValueError('Wrong trial closure')
            self.active = None
            return
        self.active = key = new_id()
        self.batches[key] = (payload, [])
        self.server.turn = 0
        return dict(trial_id=key)

    @contextmanager
    def serve(self):
        issuer = self

        class Response(Fixture):
            workspace = True

            def parse_request(self):
                if not super().parse_request() or not issuer.active:
                    return False
                expected = dict(issuer.auth)
                if self.command == 'POST':
                    expected.update(PINS)
                    expected['X-Lattis-Trial'] = issuer.active
                return all(self.headers.get_all(k) == [v] for k, v in expected.items())

            def record(self, row):
                issuer.batches[issuer.active][1].append(row)

        with HTTPServer(('127.0.0.1', 0), Response) as self.server:
            super().__init__(f'http://127.0.0.1:{self.server.server_port}', Path('.'), Path('unused'),
                             token=uuid4().hex)
            thread = Thread(target=self.server.serve_forever, daemon=True)
            thread.start()
            try:
                yield self
            finally:
                self.server.shutdown()
                thread.join()

    def export(self, workload, trial_id=None):
        if workload != self.workload or (self.active and trial_id != self.active):
            raise ValueError('Wrong workload or attempt to read a different active trial')
        rows, trials = [], []
        for key in sorted(self.batches):
            if trial_id and key != trial_id:
                continue
            payload, events = self.batches[key]
            labels = dict(agent=payload['agent'], agent_version=payload['version'], config_id=payload['configuration'])
            trials.append(dict(trial_id=key, **labels, started_ms=0, finalized_ms=None if self.active else 100,
                               invalidated=False,
                               attempt_count=len(events), rejections=[]))
            for i, event in enumerate(events):
                route = dict(model=event['model'], provider='open_ai', api='responses', effort=event['effort'])
                u = event['usage']
                cached = u['input_tokens_details']['cached_tokens']
                counts = dict(uncached_input=u['input_tokens'] - cached, cache_read=cached, cache_write=0,
                              output=u['output_tokens'], reasoning=u['output_tokens_details']['reasoning_tokens'])
                event.setdefault('ids', dict(attempt_id=new_id(), request_id=new_id()))
                rows.append(dict(type='attempt', trial_id=key, **labels, **event['ids'], requested=route,
                                 upstream=route, effective=route, route_status='matched', purpose='unknown',
                                 dispatched_ms=10*i, completed_ms=10*i+1, status='succeeded', reported=None,
                                 estimate=None, tokens={k: dict(value=v, quality='exact') for k, v in counts.items()}))
        rows.append(dict(type='summary', trial_id=trial_id, attempt_count=len(rows), pending_count=0,
                         trials=trials, complete=not self.active and all(t['attempt_count'] for t in trials)))
        return b''.join(json.dumps(dict(row, schema_version=1, workload_id=workload)).encode() + b'\n' for row in rows)


class PilotTests(unittest.TestCase):
    def test_private_token_file(self):
        self.assertIsNone(daemon_token(None))
        with TemporaryDirectory() as folder:
            path = Path(folder) / 'token'
            value = uuid4().hex
            path.write_text(value + '\n')
            path.chmod(0o644)
            with self.assertRaises(ValueError):
                daemon_token(path)
            path.chmod(0o600)
            self.assertEqual(daemon_token(path), value)
            path.write_bytes(b'x' * 4098)
            with self.assertRaises(ValueError):
                daemon_token(path)

    @patch('pilot.time.sleep')
    def test_late_completion(self, sleep):
        gateway = Mock()
        final = attempt()
        pending = dict(final, status='pending', completed_ms=None, route_status=None,
                       reported=None, estimate=None, upstream=None,
                       tokens=dict.fromkeys(final['tokens'], dict(quality='missing', value=None)))
        settled = encode(final, dict(summary(), trial_id=TRIAL))
        gateway.export.side_effect = [encode(pending, dict(summary(complete=False), trial_id=TRIAL,
                                                           pending_count=1)), settled]
        with TemporaryDirectory() as folder:
            path = Path(folder) / 'trial.jsonl'
            result = snapshot(gateway, WORKLOAD, TRIAL, EXPECTED, 'mock', RATES, path)
            self.assertEqual(result['attempts'], 1)
            self.assertEqual(path.read_bytes(), settled)
            self.assertEqual(sleep.call_count, 2)

    def test_budget_and_rate_checks(self):
        for prices, cost, tokens in [(RATES, 0, 1), (RATES, 1, -1), (dict(RATES, source=''), 1, 1),
                                     (dict(RATES, long=[1, 2, None, 4]), 1, 1), (dict(RATES, long=None), 1, 1)]:
            with self.assertRaises(ValueError):
                limits(prices, cost, tokens)

    def test_frozen_rates_and_capacity(self):
        rates = json.loads((ROOT / 'astra-rates.json').read_text())
        guard = Admission(limits(rates, 49680000000, 1178000), rates, 0, 0)
        guard.configure(rates, None, None, None, None, 'open_ai')
        self.assertEqual(guard.reserve, (49680000000, 1178000))
        with self.assertRaisesRegex(ValueError, 'Model limits'):
            guard.configure(dict(rates, maxTokens=4096), None, None, None, None, 'open_ai')

    def test_grade_count_and_reward(self):
        with TemporaryDirectory() as folder:
            path = Path(folder)
            (path / 'verifier').mkdir()
            tests = [dict(status='passed'), dict(status='failed')]
            (path / 'verifier/ctrf.json').write_text(json.dumps(dict(results=dict(tests=tests))))
            self.assertEqual(check_grade(path, 2, 0), dict(passed=1, failed=1))
            for count, reward in ((3, 0), (2, 1)):
                with self.assertRaises(ValueError):
                    check_grade(path, count, reward)

    def test_missing_grader(self):
        pins = json.loads((ROOT / 'pilot.json').read_text())['tasks']
        with self.assertRaisesRegex(ValueError, 'grader image IDs'):
            review(Path('.'), dict.fromkeys(pins))

    @unittest.skipUnless(os.environ.get('CHECK_DOCKER') == '1', 'Requires pinned, isolated worker images')
    def test_recording_workspace_and_receipts(self):
        with TemporaryDirectory() as temp, LocalRecording().serve() as gateway:
            root = Path(temp)
            task = root / 'edit'
            prepare_task(task)
            (task / 'instruction.md').write_text(PROMPT + ' Save the result in result.txt.')
            script = task / 'tests/test.sh'
            script.write_text(script.read_text().replace('/tmp/answer.txt', 'result.txt'))
            pin = dict(image=IMAGE, verifier_image=IMAGE, sha256=task_digest(task))
            pins = dict(tasks={'edit': pin}, seed=63)
            config = configuration(pins, RATES, limits(RATES, 10**10, 1000000), 'probe')
            out = root / 'run'
            asyncio.run(campaign(out, root, config, gateway))
            self.assertEqual(len(gateway.batches), 4)
            self.assertIsNone(gateway.active)
            for payload, events in gateway.batches.values():
                self.assertEqual(len(events), 2)
                self.assertTrue(events[-1]['tool_result_ok'])
                self.assertEqual(events[0]['model'], MODEL)
                if payload['agent'] == 'sawyer':
                    expected = LOCAL if payload['configuration'] == 'sawyer' else TOOLS
                    self.assertCountEqual(events[0]['tools'], expected)
            totals = json.loads((out / 'report/summary.json').read_text())['arms']
            for stats in totals.values():
                self.assertEqual(stats['solved'], 1)
                self.assertEqual(stats['tokens'], 320)
                self.assertEqual(stats['estimated_usd'], '0.000655')
                self.assertNotIn('reported_usd', stats)
            for path in out.rglob('*'):
                if path.is_file():
                    self.assertNotIn(gateway.token.encode(), path.read_bytes())
            with self.assertRaisesRegex(ValueError, 'routing pins'):
                joined(out, dict(config, routing_pins={}))
            render_pilot(out, root / 'rebuilt')
            for path in (out / 'report').iterdir():
                self.assertEqual(path.read_bytes(), (root / 'rebuilt' / path.name).read_bytes())
            interrupted = root / 'interrupted'
            gateway.batches.clear()
            original = gateway.export
            gateway.export = lambda *args: original(*args) if gateway.active else b''
            with self.assertRaisesRegex(ValueError, 'Missing final newline'):
                asyncio.run(campaign(interrupted, root, config, gateway))
            self.assertIsNone(gateway.active)
            self.assertEqual(len(gateway.batches), 1)
            failure = json.loads((interrupted / 'incomplete.jsonl').read_text())
            self.assertGreater(failure['peak_bytes'], 0)
            self.assertGreater(failure['elapsed_ns'], 0)
            self.assertFalse((interrupted / 'checksums.json').exists())
            (out / 'memory.csv').write_text(MARKER)
            with self.assertRaises(ValueError):
                render_pilot(out, root / 'tampered')
