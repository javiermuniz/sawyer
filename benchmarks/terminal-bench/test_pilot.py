"""Exercise the complete driver with a synthetic grant issuer and no provider account."""

import asyncio
from contextlib import contextmanager
from http.server import HTTPServer
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
import unittest
from uuid import uuid4

from budget import Admission
from pilot import ROOT, campaign, check_grade, configuration, limits, review
from agents import LOCAL, TOOLS
from fixture import Fixture, MARKER, MODEL, PROMPT
from gateway import Coordinator
from pilot_report import render_pilot
from run import prepare_task
from tasks import task_digest
from worker import IMAGE


RATES = dict(standard=[2000, 250, 2500, 8000], long=[4000, 500, 5000, 12000],
             threshold=272000, source='synthetic', effective_date='fixture')


def new_id():
    return str(uuid4())


class LocalGrant(Coordinator):
    def __init__(self):
        self.port = 1
        self.batches = {}
        self.markers = []
        self.active = None

    def create(self, account_id):
        self.workload = new_id()
        return self.workload

    def _control(self, path, payload=None):
        if payload is None:
            if not path.endswith('/' + self.active):
                raise ValueError('Wrong revocation')
            self.active = None
            return
        self.active = key = new_id()
        self.batches[key] = (payload, [])
        self.markers.append(uuid4().hex)
        self.server.turn = 0
        url = f'http://127.0.0.1:{self.server.server_port}/t/{self.markers[-1]}'
        return dict(trial_id=key, base_url=url)

    @contextmanager
    def serve(self):
        issuer = self

        class Response(Fixture):
            workspace = True

            def parse_request(self):
                if not super().parse_request() or not issuer.active:
                    return False
                route = '/t/' + issuer.markers[-1]
                if not self.path.startswith(route + '/'):
                    return False
                self.path = self.path[len(route):]
                return True

            def record(self, row):
                issuer.batches[issuer.active][1].append(row)

        with HTTPServer(('127.0.0.1', 0), Response) as self.server:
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
                route = dict(model=event['model'], provider='mock', billing='api', api='responses', effort=event['effort'])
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
    def test_budget_and_rate_checks(self):
        for prices, cost, tokens in [(RATES, 0, 1), (RATES, 1, -1), (dict(RATES, source=''), 1, 1),
                                     (dict(RATES, long=[1, 2, None, 4]), 1, 1), (dict(RATES, long=None), 1, 1)]:
            with self.assertRaises(ValueError):
                limits(prices, cost, tokens)

    def test_frozen_rates_and_capacity(self):
        rates = json.loads((ROOT / 'astra-rates.json').read_text())
        guard = Admission(limits(rates, 298080000000, 7068000), rates, 0, 0)
        guard.configure(rates, None, None, None, None, 'open_ai')
        self.assertEqual(guard.reserve, (298080000000, 7068000))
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
    def test_platform_grants_workspace_and_receipts(self):
        with TemporaryDirectory() as temp, LocalGrant().serve() as gateway:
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
            asyncio.run(campaign(out, root, config, gateway, 'fixture'))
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
                self.assertIsNone(stats['reported_usd'])
            for path in out.rglob('*'):
                if path.is_file():
                    self.assertFalse(any(marker.encode() in path.read_bytes() for marker in gateway.markers))
            render_pilot(out, root / 'rebuilt')
            for path in (out / 'report').iterdir():
                self.assertEqual(path.read_bytes(), (root / 'rebuilt' / path.name).read_bytes())
            interrupted = root / 'interrupted'
            gateway.batches.clear()
            original = gateway.export
            gateway.export = lambda *args: original(*args) if gateway.active else b''
            with self.assertRaisesRegex(ValueError, 'Missing final newline'):
                asyncio.run(campaign(interrupted, root, config, gateway, 'fixture'))
            self.assertIsNone(gateway.active)
            self.assertEqual(len(gateway.batches), 1)
            failure = json.loads((interrupted / 'incomplete.jsonl').read_text())
            self.assertGreater(failure['peak_bytes'], 0)
            self.assertGreater(failure['elapsed_ns'], 0)
            self.assertFalse((interrupted / 'checksums.json').exists())
            (out / 'memory.csv').write_text(MARKER)
            with self.assertRaises(ValueError):
                render_pilot(out, root / 'tampered')
