"""Check the eight pinned tasks by default. Execution requires approved campaign limits."""

import argparse
import asyncio
import csv
import json
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import subprocess
import time

from run import AGENTS, MODEL, ROOT, append, manifest, schedule
from accounting import client_events
from budget import Admission
from gateway import Coordinator, PINS, profile
from pilot_report import labels, render_pilot
from receipts import check, check_rates, parse, records
from report import digest
from tasks import inspect_task, run_task
from worker import TASK_FLAGS, Worker, cleanup, endpoint, task_network


def review(tasks, graders):
    pins = json.loads((ROOT / 'pilot.json').read_text())
    check(len(pins['tasks']) == 8 and set(graders) == set(pins['tasks']), 'Expected eight pinned tasks')
    check(all(isinstance(pin, str) and re.fullmatch('sha256:[a-f0-9]{64}', pin)
              for pin in graders.values()), 'Expected local grader image IDs')
    for name, pin in pins['tasks'].items():
        check(Path(name).name == name and name not in ('.', '..'), 'Invalid task name')
        spec = inspect_task(tasks / name, pin['sha256'], pin['image'], graders[name])
        check(spec.timeout_ms <= 3_540_000, 'Recording interval is too short')
        pin.update(verifier_image=graders[name], timeout_ms=spec.timeout_ms, internet=spec.internet,
                   cpus=spec.cpus, memory_mb=spec.memory_mb, workdir=spec.workdir)
    return pins


def limits(rates, cost, tokens):
    check_rates(rates)
    check(rates and all(rates.get(k) for k in ('threshold', 'standard', 'long')), 'Missing rate table')
    check(all(type(x) is int and x > 0 for x in (cost, tokens, rates['threshold'])), 'Invalid limits')
    check(all(type(x) is int and x > 0 for tier in ('standard', 'long') for x in rates[tier]),
          'A complete rate table is required')
    check(all(isinstance(rates.get(k), str) and rates[k].strip() for k in ('source', 'effective_date')),
          'Missing public pricing source or date')
    return dict(max_nanos=cost, max_tokens=tokens)


def snapshot(gateway, workload, trial_id, expected, provider, rates, path):
    for delay in (0, 1, 2, 4):
        time.sleep(delay)
        data = gateway.export(workload, trial_id)
        path.write_bytes(data)
        result = parse(data, workload, expected, provider, rates, trial_id)[trial_id]
        if result['complete']:
            check(result['route_matched'], 'Missing upstream model or effort')
            return result
        if not json.loads(data.splitlines()[-1])['pending_count']:
            break
    raise RuntimeError('Incomplete usage. Preserve this run and inspect the private receipts.')


def check_grade(directory, count, reward):
    tests = json.loads((directory / 'verifier/ctrf.json').read_text())['results']['tests']
    check(isinstance(tests, list) and len(tests) == count and count > 0, 'Incomplete grader results')
    statuses = [test['status'] for test in tests]
    check(set(statuses) <= {'passed', 'failed'} and reward == int('failed' not in statuses),
          'Inconsistent grader result')
    return dict(passed=statuses.count('passed'), failed=statuses.count('failed'))


def configuration(pins, rates, budget, mode):
    config = manifest(pins['seed'])
    for key in ('label', 'fixture_delay_ms', 'memory_mb', 'timeout_ms'):
        del config[key]
    check(config['model'] == PINS['X-Lattis-Pin-Model'] and config['effort'] == PINS['X-Lattis-Pin-Effort'],
          'Client and relay settings differ')
    config.update(pins, mode=mode, rates=rates, budget=budget, flags=TASK_FLAGS, routing_pins=PINS,
                  schedule=list(schedule(list(pins['tasks']), 1, pins['seed'])))
    return config


async def campaign(out, task_root, config, gateway):
    out = out.resolve()
    out.mkdir(mode=0o700, parents=True, exist_ok=False)
    provider = 'open_ai'
    workload = config['workload_id'] = gateway.create()
    (out / 'manifest.json').write_text(json.dumps(config, indent=2, sort_keys=True) + '\n')
    with (out / 'schedule.csv').open('x', newline='') as f:
        schedule_csv = csv.DictWriter(f, fieldnames=list(config['schedule'][0]))
        schedule_csv.writeheader()
        schedule_csv.writerows(config['schedule'])
    for name, task in config['tasks'].items():
        append(out / 'tasks.jsonl', dict(task=name, **task))
    expected, collected = {}, {}
    model_limits = None
    spent = tokens = 0
    with (out / 'memory.csv').open('x', newline='') as samples:
        writer = csv.writer(samples)
        writer.writerow(['trial', 'elapsed_ns', 'rss_bytes'])
        for planned in config['schedule']:
            # This stops new trials. An external cap must also cover in-flight requests.
            if spent >= config['budget']['max_nanos'] or tokens >= config['budget']['max_tokens']:
                raise RuntimeError('Pilot limit reached. No further trials will start.')
            task, arm, ident = (planned[key] for key in ('task', 'arm', 'trial'))
            pin = config['tasks'][task]
            log = out / 'raw' / ident
            log.mkdir(parents=True)
            client = AGENTS[arm](logs_dir=log, model_name=MODEL)
            identity = labels(arm, config['versions'])
            record = dict(planned)
            worker = None

            async def solve(spec):
                nonlocal worker, model_limits
                ttl = spec.timeout_ms // 1000 + 60
                admission = Admission(config['budget'], config['rates'], spent, tokens)
                with gateway.trial(workload, *identity, ttl, admission=admission) as (trial_id, socket_path):
                    check(trial_id not in expected, 'Reused trial ID')
                    expected[trial_id] = identity
                    record['trial_id'] = trial_id
                    append(out / 'admissions.jsonl', record)
                    current = profile(socket_path, MODEL)
                    check(model_limits is None or current == model_limits, 'Model limits changed')
                    record['model_limits'] = model_limits = current
                    admission.configure(current, gateway, workload, trial_id, identity, provider)
                    settings = client.settings(current) if arm == 'pi' else client.settings()
                    check(spec.internet == pin.get('internet', False), 'Network configuration changed')
                    with task_network(spec.internet) as network, endpoint(socket_path, network=network) as server:
                        worker = Worker(server, settings, spec.timeout_ms, spec.memory_mb)
                        result = worker.execute(client.command(spec.instruction), task=spec)
                        record.update(worker.metrics)
                        writer.writerows((ident, ns, rss) for ns, rss in worker.samples)
                        samples.flush()
                        append(out / 'measurements.jsonl', record)
                usage = snapshot(gateway, workload, trial_id, expected, provider, config['rates'], log / 'receipts.jsonl')
                check(usage['cache_write_tokens'] == 0, 'Unknown cache retention')
                record['admitted_requests'] = admission.requests
                check(not admission.stopped and admission.requests == usage['requests'],
                      'Stopped admission or missing dispatches')
                collected[trial_id] = usage
                check(record['rss_peak_bytes'] and record['peak_bytes'], 'Incomplete memory measurement')
                # Compare native totals without retaining task conversations.
                if not result.return_code:
                    _, native = client_events(arm, result.stdout)
                    record['native_tokens'] = native
                    record['native_match'] = native == (usage['input_tokens'], usage['output_tokens'],
                                                         usage['cache_read_tokens'])
                    if not record['native_match'] and not usage['retries'] and not usage['compactions']:
                        raise RuntimeError('Unexpected difference between client and gateway usage')
                else:
                    record.update(native_match=None, native_tokens=None)
                return worker.name

            try:
                reward = await run_task(task_root / task, log / 'grade', pin['sha256'], solve,
                                        image=pin['image'], verifier_image=pin['verifier_image'])
                if config['mode'] == 'pilot':
                    record['tests'] = check_grade(log / 'grade', pin['tests'], reward)
            except BaseException as exc:
                append(out / 'incomplete.jsonl', dict(record, failure=type(exc).__name__))
                raise
            finally:
                if worker is not None:
                    cleanup(worker.name)
            record['harbor_reward'] = reward
            failed = record['exit_code'] or record['timeout'] or record['oom_kills']
            record['reward'] = 0 if failed else int(reward)
            append(out / 'trials.jsonl', record)
            usage = collected[record['trial_id']]
            spent += usage['estimated_nanos']
            tokens += usage['tokens']
            print(ident, task, arm, 'recorded', flush=True)
            check(spent <= config['budget']['max_nanos'] and tokens <= config['budget']['max_tokens'],
                  'External cap exceeded. Stop and reconcile this workload.')
    data = gateway.export(workload)
    (out / 'receipts.jsonl').write_bytes(data)
    check(collected == parse(data, workload, expected, provider, config['rates']), 'Ledger changed after grading')
    final = {row['attempt_id']: row for row in records(data, workload) if row['type'] == 'attempt'}
    for planned in config['schedule']:
        trial_data = (out / 'raw' / planned['trial'] / 'receipts.jsonl').read_bytes()
        for row in records(trial_data, workload):
            if row['type'] == 'attempt':
                check(final.pop(row['attempt_id'], None) == row, 'Dispatch changed after grading')
    check(not final, 'Unexpected dispatch in final export')
    checks = {name: digest(out / name) for name in ('manifest.json', 'trials.jsonl', 'memory.csv', 'receipts.jsonl')}
    (out / 'checksums.json').write_text(json.dumps(checks, indent=2) + '\n')
    render_pilot(out, out / 'report')
    with (out / 'SHA256SUMS').open('x') as f:
        for path in sorted(out.rglob('*')):
            if path.is_file() and path.name != 'SHA256SUMS':
                print(f'{digest(path)}  {path.relative_to(out)}', file=f)


def daemon_token(path):
    if path is None:
        return None
    with Path(path).open('rb') as f:
        info = os.fstat(f.fileno())
        check(stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid() and not info.st_mode & 0o077,
              'Expected a private token file')
        value = f.read(4098)
    check(len(value) <= 4097 and value.isascii(), 'Invalid token file')
    return value.removesuffix(b'\n').decode('ascii')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--tasks', type=Path, required=True)
    parser.add_argument('--graders', type=Path, required=True)
    parser.add_argument('--execute', action='store_true', help='Start live inference. Requires prior authorization.')
    parser.add_argument('--external-caps-active', action='store_true')
    parser.add_argument('--max-nanos', type=int)
    parser.add_argument('--max-tokens', type=int)
    parser.add_argument('--rates', type=Path)
    parser.add_argument('--out', type=Path)
    args = parser.parse_args()
    pins = review(args.tasks, json.loads(args.graders.read_text()))
    if not args.execute:
        manifest(pins['seed'])
        print('Checked eight task directories, images and client pins. No trials started.')
        return
    if not all((args.external_caps_active, args.max_nanos, args.max_tokens, args.rates, args.out)):
        parser.error('An approved external cap, positive limits, rates and output directory are required')
    if args.out.resolve().is_relative_to(ROOT.parents[1]):
        parser.error('Store raw pilot results outside the checkout')
    rates = json.loads(args.rates.read_text())
    check(rates == json.loads((ROOT / 'astra-rates.json').read_text()), 'Expected the reviewed pilot rates')
    budget = limits(rates, args.max_nanos, args.max_tokens)
    budget['external_caps_active'] = args.external_caps_active
    config = configuration(pins, rates, budget, 'pilot')
    binary = Path(shutil.which('lattisd') or '')
    check(binary.is_file(), 'Expected the pinned local coordinator on PATH')
    version = subprocess.check_output([binary, '--version'], text=True, timeout=10).strip()
    check(version.startswith('lattisd 0.4.47 (3bc1455 '), 'Unexpected coordinator build')
    config.update(coordinator_version=version, coordinator_sha256=digest(binary))
    token = daemon_token(os.environ.get('BENCH_TOKEN_FILE'))
    gateway = Coordinator(os.environ['BENCH_CONTROL'], Path(os.environ['BENCH_DATA_DIR']), binary, token=token)
    gateway.check_build(version)

    def interrupt(*_):
        raise KeyboardInterrupt

    signal.signal(signal.SIGINT, interrupt)
    signal.signal(signal.SIGTERM, interrupt)
    asyncio.run(campaign(args.out, args.tasks, config, gateway))


if __name__ == '__main__':
    main()
