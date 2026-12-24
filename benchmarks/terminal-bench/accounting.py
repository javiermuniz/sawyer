"""Use request receipts for totals. Native agent events are an independent check."""

from decimal import Decimal
import json


def count(value):
    if type(value) is not int or value < 0:
        raise ValueError('Invalid token count')
    return value


def total(values):
    items = list(values)
    return sum(items) if items and None not in items else None


def receipt_totals(rows):
    distinct = {}
    for row in rows:
        key = row['request_id']
        if not key or distinct.setdefault(key, row) != row:
            raise ValueError('Missing or conflicting request ID')
    inputs, outputs, reads, writes, reasoning, costs = [], [], [], [], [], []
    for row in distinct.values():
        # Each billable retry and each summary has its own request ID.
        charge = row.get('billed_usd')
        amount = Decimal(str(charge)) if charge is not None else None
        if amount is not None and (not amount.is_finite() or amount < 0):
            raise ValueError('Invalid charge')
        costs.append(amount)
        usage = row.get('usage')
        if usage is None:
            for series in (inputs, outputs, reads, writes, reasoning):
                series.append(None)
            continue
        tokens_in, tokens_out = count(usage['input_tokens']), count(usage['output_tokens'])
        details = usage.get('input_tokens_details') or {}
        read = details.get('cached_tokens')
        written = details.get('cache_write_tokens')
        thought = (usage.get('output_tokens_details') or {}).get('reasoning_tokens')
        if sum(count(n) for n in (read, written) if n is not None) > tokens_in:
            raise ValueError('Cache tokens exceed input')
        if thought is not None and count(thought) > tokens_out:
            raise ValueError('Reasoning tokens exceed output')
        if usage.get('total_tokens', tokens_in + tokens_out) != tokens_in + tokens_out:
            raise ValueError('Inconsistent token total')
        inputs.append(tokens_in)
        outputs.append(tokens_out)
        reads.append(read)
        writes.append(written)
        reasoning.append(thought)
    cached = total(reads)
    billed = total(costs)
    return dict(requests=len(distinct), input_tokens=total(inputs), output_tokens=total(outputs),
                tokens=total(inputs + outputs), cache_read_tokens=cached, cache_write_tokens=total(writes),
                uncached_input_tokens=total(inputs) - cached if cached is not None else None,
                reasoning_tokens=total(reasoning), billed_usd=str(billed) if billed is not None else None,
                tool_calls=sum(row['kind'] == 'tool' for row in distinct.values()),
                schema_bytes=total(row.get('schema_bytes') for row in distinct.values()),
                tool_result_bytes=total(row.get('tool_result_bytes') for row in distinct.values()),
                retries=sum(row['kind'] == 'retry' for row in distinct.values()),
                compactions=sum(row['kind'] == 'compaction' for row in distinct.values()))


def client_events(arm, stdout):
    answer, complete, usage = None, False, []
    for line in stdout.splitlines():
        if not line.strip():
            continue
        event = json.loads(line)
        kind = event['type']
        if arm == 'codex':
            if kind == 'item.completed' and event['item']['type'] == 'agent_message':
                answer = event['item']['text']
            if kind == 'turn.completed':
                complete = True
                u = event.get('usage') or {}
                usage.append((u.get('input_tokens'), u.get('output_tokens'), u.get('cached_input_tokens')))
        elif kind == 'agent_end':
            complete = True
        elif kind == 'message_end' and event['message']['role'] == 'assistant':
            msg = event['message']
            answer = ''.join(part['text'] for part in msg['content'] if part['type'] == 'text')
            u = msg.get('usage') or {}
            inputs = total(u.get(k) for k in ('input', 'cacheRead', 'cacheWrite'))
            usage.append((inputs, u.get('output'), u.get('cacheRead')))
    totals = tuple(total(row[i] for row in usage) for i in range(3))
    return answer.strip() if answer is not None and complete else None, totals
