"""Rebuild offline validation reports using only the Python standard library."""

import argparse
import csv
from decimal import Decimal
import hashlib
import json
import math
from pathlib import Path
import random
from statistics import mean, median

from accounting import receipt_totals, total


LABEL = 'Offline fixture only — not an Astra or Terminal-Bench score'


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def read_rows(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


def percentile(values, q):
    return sorted(values)[math.ceil(len(values) * q) - 1]


def by_task(rows):
    grouped = {}
    for row in rows:
        grouped.setdefault(row['task'], []).append(row['reward'])
    return {task: mean(rewards) for task, rewards in grouped.items()}


def summary(rows):
    solved = sum(row['reward'] for row in rows)
    result = dict(attempts=len(rows), solved=solved, score_pct=100 * mean(by_task(rows).values()),
                  timeouts=sum(row['timeout'] for row in rows), oom=sum(bool(row['oom_kills']) for row in rows))
    for key in ('tokens', 'input_tokens', 'output_tokens', 'cache_read_tokens', 'cache_write_tokens',
                'reasoning_tokens', 'uncached_input_tokens', 'requests', 'retries', 'compactions',
                'tool_calls', 'schema_bytes', 'tool_result_bytes'):
        result[key] = total(row[key] for row in rows)
    if any('billed_usd' in row for row in rows):
        charges = [Decimal(r['billed_usd']) for r in rows if r['billed_usd'] is not None]
        amount = sum(charges) if len(charges) == len(rows) else None
        result['billed_attempts'] = len(charges)
        result['billed_usd'] = str(amount) if amount is not None else None
        result['usd_per_solve'] = str(amount / solved) if amount is not None and solved else None
    result['tokens_per_solve'] = result['tokens'] / solved if solved and result['tokens'] is not None else None
    result['seconds_per_solve'] = sum(r['elapsed_ns'] for r in rows) / 1e9 / solved if solved else None
    for key, name, divisor in [('elapsed_ns', 'seconds', 1e9), ('peak_bytes', 'group_mib', 2**20),
                               ('rss_peak_bytes', 'agent_mib', 2**20)]:
        values = [row[key] / divisor for row in rows if row[key] is not None]
        result[name] = dict(n=len(values), median=median(values), p95=percentile(values, .95),
                            maximum=max(values)) if values else None
    return result


def compare(left, right, seed):
    def paired(rows):
        return {(r['task'], r['repetition']): r for r in rows}
    a, b = paired(left), paired(right)
    if a.keys() != b.keys() or len(a) != len(left) or len(b) != len(right):
        raise ValueError('Unpaired trial blocks')
    la, lb = by_task(left), by_task(right)
    diffs = [100 * (la[t] - lb[t]) for t in sorted(la)]
    interval = None
    if len(diffs) > 1:
        rng = random.Random(seed)
        samples = [mean(rng.choices(diffs, k=len(diffs))) for _ in range(10000)]
        interval = [percentile(samples, .025), percentile(samples, .975)]
    joint = [k for k in a if a[k]['reward'] and b[k]['reward']]
    return dict(score_difference_pp=mean(diffs), interval95_pp=interval, jointly_solved=len(joint),
                median_paired_seconds=median((a[k]['elapsed_ns'] - b[k]['elapsed_ns']) / 1e9
                                             for k in joint) if joint else None,
                median_paired_mib=median((a[k]['peak_bytes'] - b[k]['peak_bytes']) / 2**20
                                         for k in joint) if joint else None)


def check_inputs(source):
    if not (source / 'SHA256SUMS').is_file():
        raise ValueError('Incomplete campaign: missing SHA256SUMS')
    entries = {}
    for line in (source / 'SHA256SUMS').read_text().splitlines():
        key, filename = line.split('  ', 1)
        if filename in entries:
            raise ValueError('Duplicate checksum entry')
        entries[filename] = key
    for filename in ('manifest.json', 'schedule.csv', 'trials.jsonl', 'requests.jsonl', 'memory.csv'):
        if digest(source / filename) != entries.get(filename):
            raise ValueError(f'Changed or missing input: {filename}')


def render(source, output):
    manifest = json.loads((source / 'manifest.json').read_text())
    if manifest['mode'] != 'offline':
        raise ValueError('This reporter only accepts offline validation artifacts')
    trials = read_rows(source / 'trials.jsonl')
    with (source / 'schedule.csv').open() as f:
        schedule = list(csv.DictReader(f))
    expected = [(r['trial'], r['task'], r['arm'], int(r['repetition'])) for r in schedule]
    actual = [(r['trial'], r['task'], r['arm'], r['repetition']) for r in trials]
    if not actual or actual != expected or len(set(r['trial'] for r in trials)) != len(trials):
        raise ValueError('Incomplete or duplicate schedule')
    receipts = {r['trial']: [] for r in trials}
    for row in read_rows(source / 'requests.jsonl'):
        receipts[row['trial']].append(row)
    arms = {}
    for row in trials:
        if row['reward'] != int(row['failure'] is None):
            raise ValueError('Inconsistent reward')
        row.update(receipt_totals(receipts[row['trial']]))
        arms.setdefault(row['arm'], []).append(row)
    if set(arms) != set(manifest['versions']):
        raise ValueError('Missing configuration')
    stats = {arm: summary(rows) for arm, rows in sorted(arms.items())}
    paired = {arm: compare(arms['sawyer'], rows, manifest['seed'])
              for arm, rows in sorted(arms.items()) if arm != 'sawyer'}
    output.mkdir(parents=True, exist_ok=False)
    (output / 'summary.json').write_text(json.dumps(dict(label=LABEL, arms=stats, sawyer_minus=paired),
                                                  indent=2, sort_keys=True, allow_nan=False) + '\n')
    with (output / 'results.csv').open('w', newline='') as f:
        writer = csv.DictWriter(f, fieldnames=sorted(trials[0]))
        writer.writeheader()
        writer.writerows(trials)
    lines = ['# ' + LABEL, '', 'Synthetic usage. No provider charges. Includes artificial response delays.', '',
             '| Configuration | Checks passed | Attempts |', '| --- | ---: | ---: |']
    for arm, row in stats.items():
        lines.append(f"| {arm} | {row['solved']} | {row['attempts']} |")
    (output / 'report.md').write_text('\n'.join(lines) + '\n')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    check_inputs(args.source)
    render(args.source, args.output)
