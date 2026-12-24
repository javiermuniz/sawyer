"""Check a JSONL v1 export against the benchmark manifest. All costs are USD nanos."""

import json
from uuid import UUID


COUNTERS = ('uncached_input', 'cache_read', 'cache_write', 'output', 'reasoning')
LABELS = ('agent', 'agent_version', 'config_id')


def check(condition, message):
    if not condition:
        raise ValueError(message)


def fields(obj, names):
    check(isinstance(obj, dict) and obj.keys() == set(names.split()), 'Invalid receipt fields')


def number(value):
    check(type(value) is int and 0 <= value < 2**64, 'Expected an unsigned integer')
    return value


def identifier(value):
    check(isinstance(value, str), 'Missing ID')
    parsed = UUID(value)
    check(parsed.version == 4 and str(parsed) == value, 'Invalid UUID')
    return value


def unique_object(pairs):
    obj = dict(pairs)
    check(len(obj) == len(pairs), 'Duplicate JSON key')
    return obj


def records(data, workload_id):
    check(isinstance(data, bytes) and data.endswith(b'\n'), 'Missing final newline')
    for line in data[:-1].decode('utf-8').split('\n'):
        record = json.loads(line, object_pairs_hook=unique_object)
        check(isinstance(record, dict) and number(record.get('schema_version')) == 1,
              'Expected receipt version 1')
        check(record.get('workload_id') == workload_id, 'Wrong workload')
        yield record


def charge(obj):
    if obj is None:
        return None
    fields(obj, 'currency nanos price_version')
    check(obj['currency'] == 'usd', 'Expected USD')
    check(obj['price_version'] is None or isinstance(obj['price_version'], str), 'Invalid price version')
    return number(obj['nanos'])


def counter(obj, pending):
    fields(obj, 'quality value')
    quality, value = obj['quality'], obj['value']
    if quality == 'missing':
        check(value is None, 'Unexpected value for missing count')
        return None
    check(not pending and quality in ('exact', 'approximate'), 'Invalid count quality')
    number(value)
    return value if quality == 'exact' else None


def check_route(row, provider):
    target = dict(model='gpt-6.3-astra', effort='medium', provider=provider, api='responses', billing='api')
    for name in ('requested', 'effective', 'upstream'):
        route = row[name]
        if name == 'upstream' and row['status'] == 'pending':
            check(route is None, 'Unexpected upstream evidence')
            continue
        fields(route, 'model effort provider api billing')
        for key, value in route.items():
            if value is None and (name == 'upstream' or (name == 'requested' and key in ('provider', 'billing'))):
                continue
            check(value == target[key], f'Wrong {name} {key}')


def usage(row, provider):
    check_route(row, provider)
    check(row['purpose'] in ('inference', 'compaction', 'unknown'), 'Invalid dispatch purpose')
    number(row['dispatched_ms'])
    pending = row['status'] == 'pending'
    if pending:
        check(all(row[key] is None for key in ('completed_ms', 'route_status', 'reported', 'estimate')),
              'Unexpected completion data')
    else:
        check(row['status'] in ('succeeded', 'failed', 'cancelled', 'interrupted'), 'Invalid status')
        number(row['completed_ms'])
        check(row['route_status'] in ('matched', 'unknown'), 'Invalid or contradicted route')
    charge(row['estimate'])  # Check the exported estimate but use only the frozen rates.
    tokens = row['tokens']
    fields(tokens, ' '.join(COUNTERS))
    counts = tuple(counter(tokens[key], pending) for key in COUNTERS)
    output, reasoning = counts[-2:]
    check(output is None or reasoning is None or reasoning <= output, 'Reasoning exceeds output')
    return counts, charge(row['reported'])


def check_rates(rates):
    if rates is None:
        return
    check(isinstance(rates, dict), 'Invalid rates')
    if rates.get('threshold') is not None:
        number(rates['threshold'])
    for tier in ('standard', 'long'):
        prices = rates.get(tier)
        if prices is not None:
            check(isinstance(prices, list) and len(prices) == 4, 'Expected four token prices')
            for rate in prices:
                if rate is not None:
                    number(rate)


def price(counts, rates):
    if rates is None or rates.get('threshold') is None:
        return None
    tier = 'long' if sum(counts[:3]) > rates['threshold'] else 'standard'
    prices = rates.get(tier)
    if prices is None or None in prices:
        return None
    return sum(count * rate for count, rate in zip(counts[:4], prices))


def total(values):
    return sum(values) if values and None not in values else None


def summarize(trial, rows, provider, rates):
    number(trial['started_ms'])
    if trial['finalized_ms'] is not None:
        number(trial['finalized_ms'])
    check(type(trial['invalidated']) is bool, 'Invalid trial flag')
    check(trial['rejections'] == [], 'Rejected request')
    check(number(trial['attempt_count']) == len(rows), 'Wrong trial attempt count')
    settled = bool(rows) and trial['finalized_ms'] is not None and not trial['invalidated']
    counts, reported = [], []
    for row in rows:
        tokens, amount = usage(row, provider)
        counts.append(tokens)
        reported.append(amount)
    totals = [total([row[i] for row in counts]) for i in range(len(COUNTERS))]
    uncached, read, write, output, reasoning = totals
    inputs = total([uncached, read, write])
    complete = settled and None not in (inputs, output, reasoning)
    requests = len({row['request_id'] for row in rows})
    return dict(complete=complete,
                route_matched=bool(rows) and all(row['route_status'] == 'matched'
                                                 and row['upstream']['model'] is not None
                                                 and row['upstream']['effort'] is not None for row in rows),
                requests=requests, attempts=len(rows), retries=len(rows) - requests,
                compactions=sum(row['purpose'] == 'compaction' for row in rows),
                uncached_input_tokens=uncached, cache_read_tokens=read, cache_write_tokens=write,
                input_tokens=inputs, output_tokens=output, reasoning_tokens=reasoning,
                tokens=total([inputs, output]), reported_nanos=total(reported) if settled else None,
                estimated_nanos=total([price(row, rates) for row in counts]) if complete else None)


def parse(data: bytes, workload_id: str, expected: dict, provider: str, rates: dict, trial_id=None) -> dict:
    """Read one workload or one selected trial. Unknown totals are None, not zero."""
    identifier(workload_id)
    check(provider in ('mock', 'open_ai'), 'Invalid provider')
    check(isinstance(expected, dict) and expected, 'Missing trial manifest')
    check_rates(rates)
    if trial_id is not None:
        check(identifier(trial_id) in expected, 'Unexpected trial filter')
        expected = {trial_id: expected[trial_id]}
    groups = {}
    for key, labels in expected.items():
        check(isinstance(labels, tuple) and len(labels) == 3 and all(isinstance(s, str) and s for s in labels),
              'Invalid trial labels')
        groups[identifier(key)] = []

    def trial_key(row):
        key = identifier(row['trial_id'])
        check(expected.get(key) == tuple(row[k] for k in LABELS), 'Trial does not match manifest')
        return key

    summary = None
    attempts, requests = set(), {}
    previous = ''
    pending = 0
    for row in records(data, workload_id):
        check(summary is None, 'Data after summary')
        if row.get('type') == 'summary':
            fields(row, 'schema_version type workload_id trial_id attempt_count pending_count trials complete')
            summary = row
            continue
        fields(row, 'schema_version type workload_id trial_id agent agent_version config_id request_id '
               'attempt_id purpose dispatched_ms completed_ms status requested effective upstream '
               'route_status tokens reported estimate')
        check(row['type'] == 'attempt', 'Invalid record type')
        key = trial_key(row)
        check(key >= previous, 'Trials out of order')
        previous = key
        attempt = identifier(row['attempt_id'])
        check(attempt not in attempts, 'Duplicate attempt')
        attempts.add(attempt)
        request = identifier(row['request_id'])
        check(requests.setdefault(request, key) == key, 'Request shared across trials')
        pending += row['status'] == 'pending'
        groups[key].append(row)

    check(summary is not None, 'Missing summary')
    check(summary['trial_id'] == trial_id, 'Wrong trial filter')
    check(number(summary['attempt_count']) == len(attempts), 'Wrong attempt count')
    check(number(summary['pending_count']) == pending, 'Wrong pending count')
    check(isinstance(summary['trials'], list), 'Invalid trials')
    results = {}
    for trial in summary['trials']:
        fields(trial, 'trial_id agent agent_version config_id started_ms finalized_ms '
               'invalidated attempt_count rejections')
        key = trial_key(trial)
        check(key not in results, 'Duplicate trial')
        results[key] = summarize(trial, groups[key], provider, rates)
    check(list(results) == sorted(expected), 'Missing or unordered trials')
    check(summary['complete'] is all(result['complete'] for result in results.values()), 'Wrong completeness flag')
    return results
