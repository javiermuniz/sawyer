import asyncio
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest

from harbor.models.agent.context import AgentContext

from accounting import client_events, receipt_totals
from agents import AGENTS, CODEX, PI, Sawyer
from fixture import MARKER, MODEL, tool_names
from report import check_inputs, compare, digest, render, summary
from run import PINS, grade, schedule
from worker import ROOT, Worker, parse_measurement


def receipt(i=1, kind='answer', charge='0.025'):
    return dict(request_id=f'r{i}', kind=kind, model=MODEL, effort='medium', billed_usd=charge,
                tools=list(Sawyer.tools), tool_result_ok=True, schema_bytes=1000, tool_result_bytes=12,
                usage=dict(input_tokens=100, output_tokens=10, total_tokens=110,
                           input_tokens_details=dict(cached_tokens=30, cache_write_tokens=5),
                           output_tokens_details=dict(reasoning_tokens=4)))


def trial(task='a', rep=1, reward=1, charge='0.025'):
    return dict(task=task, repetition=rep, reward=reward, timeout=False, oom_kills=0,
                elapsed_ns=2_000_000_000, peak_bytes=10 * 2**20, rss_peak_bytes=8 * 2**20,
                exit_code=0, **receipt_totals([receipt(charge=charge)]))


class Accounting(unittest.TestCase):
    def test_compaction_retry_and_repeated_receipt(self):
        rows = [receipt(), receipt(), receipt(2, 'compaction'), receipt(3, 'retry')]
        usage = receipt_totals(rows)
        self.assertEqual(usage, dict(requests=3, compactions=1, retries=1, billed_usd='0.075',
                                     schema_bytes=3000, tool_result_bytes=36, tool_calls=0,
                                     input_tokens=300, output_tokens=30, tokens=330, cache_read_tokens=90,
                                     uncached_input_tokens=210, cache_write_tokens=15, reasoning_tokens=12))

    def test_missing_provider_usage_and_cost_are_not_zero(self):
        records = [receipt(), dict(receipt(2, 'retry', None), usage=None)]
        usage = receipt_totals(records)
        for key in ('tokens', 'input_tokens', 'output_tokens', 'billed_usd', 'reasoning_tokens'):
            self.assertIsNone(usage[key])
        self.assertEqual(usage['requests'], 2)
        self.assertIsNone(summary([trial(), trial(rep=2, charge=None)])['usd_per_solve'])
        self.assertIsNone(summary([trial(reward=0)])['usd_per_solve'])

    def test_conflicting_or_impossible_receipts_stop_reporting(self):
        with self.assertRaises(ValueError):
            receipt_totals([receipt(), receipt(charge='0.50')])
        for invalid in [dict(input_tokens=-1), dict(total_tokens=120),
                        dict(input_tokens_details=dict(cached_tokens=101)),
                        dict(output_tokens_details=dict(reasoning_tokens=20))]:
            record = receipt()
            record['usage'].update(invalid)
            with self.assertRaises(ValueError):
                receipt_totals([record])
        for price in ('-1', 'NaN'):
            with self.assertRaises(ValueError):
                receipt_totals([receipt(charge=price)])

    def test_native_events_only_count_completed_assistant_messages(self):
        msg = dict(role='assistant', content=[dict(type='text', text=MARKER)],
                   usage=dict(input=65, cacheRead=30, cacheWrite=5, output=10))
        events = [dict(type='message_update', message=msg), dict(type='message_end', message=msg),
                  dict(type='agent_end', messages=[msg])]
        for name in ('sawyer', 'pi'):
            self.assertEqual(client_events(name, '\n'.join(map(json.dumps, events))), (MARKER, (100, 10, 30)))
            self.assertIsNone(client_events(name, json.dumps(events[1]))[0])

    def test_codex_incremental_tools(self):
        tools = [{'type': 'namespace', 'name': 'functions', 'tools': [{'type': 'custom', 'name': 'exec'}]}]
        self.assertEqual(list(tool_names(tools)), ['functions.exec'])


class ClientPins(unittest.TestCase):
    def test_release_labels_match_packages(self):
        packages = json.loads((ROOT / 'package.json').read_text())['dependencies']
        lock = json.loads((ROOT / 'package-lock.json').read_text())['packages']
        self.assertEqual(packages, lock['']['dependencies'])
        for name, package, path in [('pi', '@earendil-works/pi-coding-agent', PI), ('codex', '@openai/codex', CODEX)]:
            version = AGENTS[name].client_version
            self.assertRegex(version, r'^\d+\.\d+\.\d+$')
            self.assertEqual(version, packages[package])
            self.assertEqual(version, lock['node_modules/' + package]['version'])
            self.assertIn(path.removeprefix('/opt/'), PINS)
        self.assertEqual(AGENTS['sawyer'].client_version, AGENTS['sawyer-minimal'].client_version)

    @unittest.skipUnless(os.environ.get('CHECK_DOCKER') == '1', 'Requires pinned clients')
    def test_platform_installed_versions(self):
        for arm, command in [('sawyer', ['/opt/sawyer']), ('codex', [CODEX]),
                             ('pi', ['/opt/node_modules/node-linux-x64/bin/node', PI])]:
            with self.subTest(arm=arm):
                result = Worker(None, {}).execute([*command, '--version'])
                self.assertEqual(result.return_code, 0)
                self.assertEqual(result.stdout.split()[-1], AGENTS[arm].client_version)


class Scoring(unittest.TestCase):
    def test_spend_and_elapsed_time_include_failures(self):
        failed = dict(trial(rep=2, reward=0, charge='0.15'), timeout=True, peak_bytes=30 * 2**20)
        result = summary([trial(), failed])
        self.assertEqual(result['score_pct'], 50)
        self.assertEqual(result['usd_per_solve'], '0.175')
        self.assertEqual(result['tokens_per_solve'], 220)
        self.assertEqual(result['timeouts'], 1)
        self.assertEqual(result['seconds_per_solve'], 4)
        self.assertEqual(result['group_mib']['median'], 20)
        self.assertEqual(result['group_mib']['p95'], 30)

    def test_equal_task_weight_and_paired_blocks(self):
        a = [trial(), trial(rep=2), trial('b', reward=0)]
        self.assertEqual(summary(a)['score_pct'], 50)
        result = compare(a, a, 63)
        self.assertEqual(result['jointly_solved'], 2)
        self.assertEqual(result['interval95_pp'], [0, 0])
        with self.assertRaises(ValueError):
            compare(a, a[:-1], 63)

    def test_balanced_order_and_fixed_seed(self):
        plan = list(schedule(['a', 'b'], 2, 63))
        self.assertEqual(plan, list(schedule(['a', 'b'], 2, 63)))
        for pos in range(4):
            self.assertEqual({t['arm'] for t in plan[pos::4]}, set(AGENTS))
        self.assertEqual(len(set(t['trial'] for t in plan)), 16)

    def test_grader_rejects_wrong_answers_and_configuration_drift(self):
        agent = Sawyer(logs_dir=Path('.'), model_name=MODEL)
        receipts = [receipt(), receipt(2)]
        context = AgentContext(metadata={'answer': MARKER}, n_input_tokens=200,
                               n_output_tokens=20, n_cache_tokens=60)
        self.assertIsNone(grade(agent, trial(), receipts, context))
        for change, expected in [(dict(oom_kills=1), 'oom'), (dict(timeout=True), 'timeout'),
                                 (dict(exit_code=1), 'agent_error'), (dict(rss_peak_bytes=None), 'measurement_missing')]:
            self.assertEqual(grade(agent, dict(trial(), **change), receipts, context), expected)
        for change, expected in [(dict(model='other'), 'model_mismatch'), (dict(effort='high'), 'model_mismatch'),
                                 (dict(tools=[]), 'tool_mismatch'), (dict(tool_result_ok=False), 'tool_failure')]:
            changed = [receipts[0], dict(receipts[1], **change)]
            self.assertEqual(grade(agent, trial(), changed, context), expected)
        context.n_input_tokens = 199
        self.assertEqual(grade(agent, trial(), receipts, context), 'usage_mismatch')
        context.metadata['answer'] = 'incorrect'
        self.assertEqual(grade(agent, trial(), receipts, context), 'wrong_answer')

    def test_reports_reject_tampering_and_missing_attempts(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'manifest.json').write_text('{"mode":"offline"}')
            (root / 'schedule.csv').write_text('trial,task,arm,repetition\n1,x,pi,1\n')
            for file in ('memory.csv', 'requests.jsonl', 'trials.jsonl'):
                (root / file).touch()
            sums = ''.join(f'{digest(p)}  {p.name}\n' for p in root.iterdir())
            (root / 'SHA256SUMS').write_text(sums)
            check_inputs(root)
            with self.assertRaisesRegex(ValueError, 'Incomplete'):
                render(root, root / 'output')
            (root / 'requests.jsonl').write_text('{}\n')
            with self.assertRaisesRegex(ValueError, 'Changed'):
                check_inputs(root)

    def test_agent_rejects_unknown_workers(self):
        agent = Sawyer(logs_dir=Path('.'), model_name=MODEL)
        with self.assertRaises(ValueError):
            asyncio.run(agent.setup(object()))

    def test_missing_or_duplicate_monitor_result(self):
        with self.assertRaises(RuntimeError):
            parse_measurement('')
        with self.assertRaises(ValueError):
            parse_measurement('BENCH_END 1 2 3 0 0 0\n' * 2)


@unittest.skipUnless(os.environ.get('CHECK_DOCKER') == '1', 'Set CHECK_DOCKER=1 for isolated measurements')
class Isolation(unittest.TestCase):
    def measure(self, script, timeout=3000, memory=256):
        worker = Worker(None, {}, timeout, memory)
        worker.execute(['/opt/node_modules/node-linux-x64/bin/node', '-e', script])
        containers = subprocess.check_output(['docker', 'ps', '-aq', '--filter', 'name=' + worker.name])
        self.assertFalse(containers)
        return worker.metrics

    def test_resident_allocation(self):
        metrics = self.measure('global.buf=Buffer.alloc(48*1024**2,71);setTimeout(()=>{},300)')
        self.assertEqual(metrics['exit_code'], 0)
        self.assertGreaterEqual(metrics['peak_bytes'], 48 * 2**20)
        self.assertGreaterEqual(metrics['rss_peak_bytes'], 48 * 2**20)
        self.assertGreaterEqual(metrics['elapsed_ns'], 300_000_000)

    def test_timeout_with_detached_child_holding_output_open(self):
        metrics = self.measure('''require('child_process').spawn(process.execPath,
            ['-e','global.buf=Buffer.alloc(96*1024**2,65);setInterval(()=>{},10000)'],
            {detached:true,stdio:'inherit'});setInterval(()=>{},10000)''', timeout=1000)
        self.assertTrue(metrics['timeout'])
        self.assertGreaterEqual(metrics['peak_bytes'], 96 * 2**20)
        self.assertGreaterEqual(metrics['elapsed_ns'], 1_000_000_000)
        self.assertLess(metrics['elapsed_ns'], 3_000_000_000)

    def test_oom_for_one_disposable_client(self):
        metrics = self.measure('global.buf=Buffer.alloc(256*1024**2,42);setTimeout(()=>{},1000)', memory=96)
        self.assertGreater(metrics['oom_kills'], 0)
        self.assertFalse(metrics['timeout'])
        self.assertNotEqual(metrics['exit_code'], 0)
