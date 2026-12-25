"""Rebuild the pilot report from reviewed numeric files. No client or service is required."""

import argparse
import csv
from decimal import Decimal
import json
from pathlib import Path

from gateway import PINS
from receipts import check, parse, total
from report import compare, digest, read_rows, summary


def dollars(nanos):
    return None if nanos is None else str(Decimal(nanos) / 10**9)


def calculate(rows):
    stats = summary(rows)
    cost = total([r['estimated_nanos'] for r in rows])
    stats['estimated_usd'] = dollars(cost)
    stats['estimated_usd_per_solve'] = (str(Decimal(dollars(cost)) / stats['solved'])
                                        if cost is not None and stats['solved'] else None)
    stats['dispatches'] = sum(r['attempts'] for r in rows)
    stats['usage_complete_trials'] = sum(r['complete'] for r in rows)
    return stats


def labels(arm, versions):
    return ('sawyer' if arm == 'sawyer-minimal' else arm, versions[arm], arm)


def joined(source, manifest):
    check(manifest['routing_pins'] == PINS and manifest['model'] == PINS['X-Lattis-Pin-Model']
          and manifest['effort'] == PINS['X-Lattis-Pin-Effort'], 'Unexpected routing pins')
    versions = manifest['versions']
    check(set(versions) == {'sawyer', 'sawyer-minimal', 'pi', 'codex'}, 'Missing client')
    plan = manifest['schedule']
    rows = read_rows(source / 'trials.jsonl')
    check(rows and len(rows) == len(plan), 'Partial campaign')
    peaks = {}
    with (source / 'memory.csv').open(newline='') as f:
        for sample in csv.DictReader(f):
            name = sample['trial']
            rss = int(sample['rss_bytes'])
            check(int(sample['elapsed_ns']) >= 0 and rss > 0, 'Invalid memory sample')
            peaks[name] = max(peaks.get(name, 0), rss)
    check(len(peaks) == len(rows), 'Missing or extra memory series')
    expected = {}
    pairs = set()
    for record, planned in zip(rows, plan, strict=True):
        check({k: record[k] for k in planned} == planned, 'Unexpected trial')
        key = record['trial_id']
        check(key not in expected, 'Duplicate trial ID')
        check(peaks.pop(record['trial'], None) == record['rss_peak_bytes'] and record['rss_peak_bytes']
              and record['peak_bytes'] > 0 and record['elapsed_ns'] > 0, 'Invalid measurements')
        check(record['model_limits'] == rows[0]['model_limits'], 'Model limits changed')
        expected[key] = labels(record['arm'], versions)
        pairs.add((record['task'], record['arm']))
        check(record['repetition'] == 1 and record['reward'] in (0, 1), 'Invalid pilot result')
        check(record['reward'] == (0 if record['timeout'] or record['oom_kills'] or record['exit_code']
                                  else record['harbor_reward']), 'Inconsistent score')
    check(len(pairs) == len(rows) and pairs == {(task, arm) for task in manifest['tasks'] for arm in versions},
          'Missing or repeated task configuration')
    check(manifest['mode'] in ('pilot', 'probe'), 'Unexpected campaign mode')
    if manifest['mode'] == 'pilot':
        check(len(manifest['tasks']) == 8, 'Expected eight pilot tasks')
    receipts = parse((source / 'receipts.jsonl').read_bytes(), manifest['workload_id'], expected,
                     'open_ai', manifest['rates'])
    for row in rows:
        item = receipts[row['trial_id']]
        check(item['complete'] and item['route_matched'], 'Missing usage or route evidence')
        check(item['cache_write_tokens'] == 0, 'Unknown cache retention')
        if manifest['mode'] == 'pilot':
            tests = row['tests']
            check(tests['passed'] + tests['failed'] == manifest['tasks'][row['task']]['tests']
                  and row['harbor_reward'] == int(tests['failed'] == 0), 'Inconsistent grader results')
        check(item['estimated_nanos'] is not None, 'Missing price')
        check(item['requests'] == row['admitted_requests'], 'Missing dispatches')
        if not row['exit_code']:
            match = row['native_tokens'] == [item['input_tokens'], item['output_tokens'], item['cache_read_tokens']]
            check(row['native_match'] is match and (match or item['retries'] or item['compactions']),
                  'Unexpected native token counts')
        # Compare all arms with the same frozen prices.
        item.pop('reported_nanos')
        row.update(item, tool_calls=None, schema_bytes=None, tool_result_bytes=None)
    check(sum(r['estimated_nanos'] for r in rows) <= manifest['budget']['max_nanos']
          and sum(r['tokens'] for r in rows) <= manifest['budget']['max_tokens'], 'Budget exceeded')
    return rows


def render_pilot(source, output):
    hashes = json.loads((source / 'checksums.json').read_text())
    for path in ('manifest.json', 'trials.jsonl', 'receipts.jsonl', 'memory.csv'):
        check(digest(source / path) == hashes[path], f'Changed input: {path}')
    manifest = json.loads((source / 'manifest.json').read_text())
    rows = joined(source, manifest)
    arms = {name: [r for r in rows if r['arm'] == name] for name in sorted(manifest['versions'])}
    stats = {arm: calculate(group) for arm, group in arms.items()}
    diffs = {arm: compare(arms['sawyer'], group, manifest['seed'])
             for arm, group in arms.items() if arm != 'sawyer'}
    title = ('Pilot only — excluded from scored results' if manifest['mode'] == 'pilot'
             else 'Synthetic probe — not a benchmark result')
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    result = dict(label=title, arms=stats, sawyer_minus=diffs)
    (output / 'summary.json').write_text(json.dumps(result, sort_keys=True, indent=2, allow_nan=False) + '\n')
    with (output / 'results.csv').open('x', newline='') as f:
        writer = csv.DictWriter(f, fieldnames=sorted(rows[0]))
        writer.writeheader()
        writer.writerows(rows)
    lines = ['# ' + title, '', 'Estimated API-equivalent costs use the frozen rate table.', '',
             '| Agent | Solved | Trials | Tokens | Estimated USD | Median seconds | Peak group MiB |',
             '|---|---:|---:|---:|---:|---:|---:|']
    for name, values in stats.items():
        lines.append(f"| {name} | {values['solved']} | {values['attempts']} | {values['tokens']} | "
                     f"{values['estimated_usd']} | {values['seconds']['median']:.3f} | "
                     f"{values['group_mib']['maximum']:.2f} |")
    (output / 'report.md').write_text('\n'.join(lines) + '\n')


if __name__ == '__main__':
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('source', type=Path)
    cli.add_argument('output', type=Path)
    args = cli.parse_args()
    render_pilot(args.source, args.output)
