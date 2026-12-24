"""Run synthetic offline checks only. There is no remote provider mode."""

import argparse
import asyncio
import csv
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import random
import shutil
import subprocess
import uuid

os.environ['HARBOR_TELEMETRY'] = '0'
os.environ['LITELLM_LOCAL_MODEL_COST_MAP'] = 'True'

from harbor.models.trial.config import TrialConfig
from harbor.trial.trial import Trial

from accounting import receipt_totals
from agents import AGENTS, CODEX, PI, Pi, Sawyer
from fixture import DELAY_MS, MARKER, MODEL, PROMPT
from report import LABEL, digest, render
from worker import FLAGS, IMAGE, MEMORY_MB, ROOT, TIMEOUT_MS, docker


CLIENT_CUTOFF = '2026-12-24T20:21:00Z'
PINS = {
    '.local/sawyer': 'e68390950cc44e0401d5dfea266482f18e2d147a623c88662178e2d609a2e32a',
    'node_modules/node-linux-x64/bin/node': 'f3432a45b03b2da0d270095fdd8813dc34cbea73f5fc8b18c7a384b7cf9b333a',
    PI.removeprefix('/opt/'): 'e79626f2dd6f94aa45d30f3fa63cd84319a6eefcd150b353cfaf274366926774',
    CODEX.removeprefix('/opt/'): '046cfe6da4cb02263537141873d63f8a7b457062aabc4a47d99a08c37ccec51b',
}


def schedule(tasks, repetitions, seed):
    rng = random.Random(seed)
    order = list(AGENTS)
    rng.shuffle(order)
    index = 0
    for repetition in range(1, repetitions + 1):
        for task in rng.sample(tasks, len(tasks)):
            for arm in order:
                index += 1
                yield dict(trial=f'trial-{index:05d}', task=task, repetition=repetition, arm=arm)
            order = order[1:] + order[:1]


def manifest(seed):
    from importlib.metadata import version
    if (version('harbor') != '0.30.0' or platform.system() != 'Linux'
            or platform.machine() != 'x86_64' or platform.python_version() != '3.13.14'):
        raise ValueError('Expected Python 3.13.14 and Harbor 0.30.0 on Linux x86_64')
    if docker('info', '--format', '{{.CgroupVersion}}').stdout.strip() != '2':
        raise ValueError('Requires a local Linux Docker engine with cgroup v2')
    for path, sha in PINS.items():
        if digest(ROOT / path) != sha:
            raise ValueError(f'Wrong client binary: {path}')
    pi = ROOT / 'node_modules/@earendil-works/pi-coding-agent/package.json'
    if json.loads(pi.read_text())['version'] != Pi.client_version:
        raise ValueError('Wrong Pi version')
    files = sorted([*ROOT.glob('*.py'), ROOT / 'measure.c', ROOT / 'requirements.txt',
                    ROOT / 'package-lock.json', ROOT / 'package.json', ROOT / 'README.md', ROOT / 'PLAN.md',
                    ROOT / 'pilot.json', ROOT / 'Grader.Dockerfile', ROOT / 'grader-requirements.txt', ROOT / 'TASKS.md'])
    cpu = next(line.split(':', 1)[1].strip() for line in Path('/proc/cpuinfo').read_text().splitlines()
               if line.startswith('model name'))
    git = subprocess.run(['git', 'rev-parse', 'HEAD'], cwd=ROOT, text=True, capture_output=True)
    return dict(mode='offline', label=LABEL, model=MODEL, effort='medium', seed=seed,
                created=datetime.now(timezone.utc).isoformat(), client_cutoff=CLIENT_CUTOFF,
                versions={k: c.client_version for k, c in AGENTS.items()},
                harbor=version('harbor'), python=platform.python_version(), kernel=platform.release(), cpu=cpu,
                host_memory=Path('/proc/meminfo').read_text().splitlines()[0], architecture=platform.machine(),
                docker=docker('version', '--format', '{{.Server.Version}}').stdout.strip(), image=IMAGE,
                flags=FLAGS, memory_mb=MEMORY_MB, timeout_ms=TIMEOUT_MS, rss_sample_ms=50, fixture_delay_ms=DELAY_MS,
                binary_sha256={**PINS, '.local/measure': digest(ROOT / '.local/measure')}, file_sha256={str(p.relative_to(ROOT)): digest(p) for p in files},
                source_base=git.stdout.strip() if git.returncode == 0 else None)


def grade(agent, metrics, records, context):
    if context.metadata.get('arm', agent.name()) != agent.name():
        return 'agent_mismatch'
    if metrics['oom_kills']:
        return 'oom'
    if metrics['timeout']:
        return 'timeout'
    if metrics['exit_code']:
        return 'agent_error'
    if any(r['model'] != MODEL or r['effort'] != 'medium' for r in records):
        return 'model_mismatch'
    if len(records) != 2 or not records[-1]['tool_result_ok']:
        return 'tool_failure'
    if isinstance(agent, Sawyer) and any(sorted(r['tools']) != sorted(agent.tools) for r in records):
        return 'tool_mismatch'
    if context.metadata['answer'] != MARKER:
        return 'wrong_answer'
    counted = receipt_totals(records)
    native = context.n_input_tokens, context.n_output_tokens, context.n_cache_tokens
    expected = counted['input_tokens'], counted['output_tokens'], counted['cache_read_tokens']
    if None in expected or native != expected:
        return 'usage_mismatch'
    if metrics['peak_bytes'] <= 0 or not metrics['rss_peak_bytes']:
        return 'measurement_missing'
    return None


def append(path, row):
    with path.open('a') as f:
        print(json.dumps(row, sort_keys=True, allow_nan=False), file=f)


def prepare_task(folder):
    (folder / 'tests').mkdir(parents=True)
    (folder / 'environment').mkdir()
    (folder / 'instruction.md').write_text(PROMPT + '\n')
    (folder / 'task.toml').write_text(f'''schema_version = "1.4"
[environment]
network_mode = "no-network"
docker_image = "{IMAGE}"
[agent]
timeout_sec = 120
[verifier]
timeout_sec = 30
''')
    (folder / 'tests/test.sh').write_text(f'''#!/bin/sh
set -eu
reward=0
if [ "$(cat /tmp/answer.txt)" = "{MARKER}" ]; then reward=1; fi
echo "$reward" > /logs/verifier/reward.txt
''')


async def run_trial(out, trial):
    agent_type = AGENTS[trial['arm']]
    config = TrialConfig(trial_name=f"sawyer-{uuid.uuid4().hex[:12]}-{trial['trial']}",
                         trials_dir=out / 'raw', task=dict(path=out / trial['task']),
                         agent=dict(import_path=agent_type.import_path(), model_name=MODEL),
                         environment=dict(type='docker'))
    job = await Trial.create(config)
    result = await job.run()
    if result.exception_info or not result.agent_result or not result.verifier_result:
        raise RuntimeError(f'Incomplete Harbor trial: {config.trial_name}. Inspect the private logs.')
    context = result.agent_result
    info = context.metadata
    reward = result.verifier_result.rewards['reward']
    failure = grade(job.agent, info['metrics'], info['records'], context)
    if reward != 1 and failure is None:
        failure = 'grader_rejected'
    return context, failure, reward, config.trial_name


async def campaign(out, repetitions, seed):
    config = manifest(seed)
    out = out.resolve()
    out.mkdir(mode=0o700, parents=True, exist_ok=False)
    (out / 'source').mkdir()
    for filename in config['file_sha256']:
        shutil.copyfile(ROOT / filename, out / 'source' / filename)
    (out / 'manifest.json').write_text(json.dumps(config, indent=2, sort_keys=True) + '\n')
    prepare_task(out / 'arithmetic')
    append(out / 'tasks.jsonl', dict(task='arithmetic', prompt=PROMPT, expected=MARKER))
    plan = list(schedule(['arithmetic'], repetitions, seed))
    with (out / 'schedule.csv').open('w', newline='') as f:
        writer = csv.DictWriter(f, fieldnames=list(plan[0]))
        writer.writeheader()
        writer.writerows(plan)
    (out / 'requests.jsonl').touch()
    failures = 0
    with (out / 'memory.csv').open('w', newline='') as f:
        writer = csv.writer(f)
        writer.writerow(['trial', 'elapsed_ns', 'rss_bytes'])
        for trial in plan:
            ident = trial['trial']
            context, failure, reward, name = await run_trial(out, trial)
            info = context.metadata
            for record in info['records']:
                append(out / 'requests.jsonl', dict(trial=ident, **record))
            writer.writerows((ident, ns, value) for ns, value in info['samples'])
            f.flush()
            failures += failure is not None
            append(out / 'trials.jsonl', dict(**trial, **info['metrics'], harbor_trial=name, harbor_reward=reward,
                                              reward=int(failure is None), failure=failure,
                                              native_input_tokens=context.n_input_tokens,
                                              native_output_tokens=context.n_output_tokens,
                                              native_cache_read=context.n_cache_tokens))
            print(ident, trial['arm'], failure or 'passed', flush=True)
    render(out, out / 'report')
    with (out / 'SHA256SUMS').open('x') as f:
        for path in sorted(out.rglob('*')):
            if path.is_file() and path.name != 'SHA256SUMS':
                print(f'{digest(path)}  {path.relative_to(out)}', file=f)
    if failures:
        raise SystemExit(f'{failures} offline checks failed. See {out}.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--repeat', type=int, default=1)
    parser.add_argument('--seed', type=int, default=63)
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error('--repeat must be positive')
    print(LABEL)
    asyncio.run(campaign(args.out, args.repeat, args.seed))
