"""Check campaign headroom between requests. External limits must also cover in-flight sends."""

from threading import Lock

from receipts import check, parse, price, records, usage


class Admission:
    def __init__(self, budget, rates, spent, tokens):
        self.remaining = budget['max_nanos'] - spent, budget['max_tokens'] - tokens
        self.rates = rates
        self.lock = Lock()
        self.stopped = False
        self.requests = 0
        self.reserve = None

    def configure(self, limits, gateway, workload, trial, identity, provider):
        input_limit, output_limit = limits['contextWindow'], limits['maxTokens']
        # Do not assume that a cache hit or a lower price tier will apply.
        tiers = self.rates['standard'], self.rates['long']
        if provider == 'open_ai':
            check(all(limits[k] == self.rates[k] for k in ('contextWindow', 'maxTokens')), 'Model limits changed')
        max_input_rate = max(self.rates.get('max_write_rate', 0), *(max(t[:3]) for t in tiers))
        amount = input_limit * max_input_rate + output_limit * max(t[3] for t in tiers)
        # Reserve one full dispatch. Lattis decides whether to retry, not the runner.
        self.reserve = amount, input_limit + output_limit
        self.gateway, self.workload, self.trial = gateway, workload, trial
        self.identity, self.provider = identity, provider
        self._check(0, 0)

    def _check(self, spent, tokens):
        check(spent + self.reserve[0] <= self.remaining[0] and tokens + self.reserve[1] <= self.remaining[1],
              'Insufficient budget for one full dispatch')

    def _prior(self):
        data = self.gateway.export(self.workload, self.trial)
        summary = parse(data, self.workload, {self.trial: self.identity}, self.provider, self.rates,
                        self.trial)[self.trial]
        check(summary['requests'] == self.requests, 'Missing or unexpected request')
        if self.requests:
            check(self.provider != 'open_ai' or summary['cache_write_tokens'] == 0, 'Unknown cache retention')
            check(summary['route_matched'] and summary['tokens'] is not None
                  and summary['reasoning_tokens'] is not None, 'Missing route or usage before new dispatch')
        spent = 0
        for row in records(data, self.workload):
            if row['type'] == 'summary':
                trial, = row['trials']
                check(not trial['invalidated'] and trial['finalized_ms'] is None, 'Inactive trial')
            else:
                counts, _ = usage(row, self.provider)
                spent += price(counts, self.rates)
        return spent, summary['tokens'] if self.requests else 0

    def admit(self):
        # Serialize admission. An overlapping request cannot reuse a pending reservation.
        with self.lock:
            if self.stopped:
                return False
            try:
                self._check(*self._prior())
            except Exception:
                self.stopped = True
                return False
            self.requests += 1
            return True
