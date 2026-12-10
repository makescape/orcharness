from collections import defaultdict, deque


def _number(value):
    return isinstance(value, (int, float)) and not isinstance(value, bool)


class Limiter:
    def __init__(self, limit, window, clock):
        if not callable(clock):
            raise ValueError("clock must be callable")
        self._limit, self._window, self._clock = limit, window, clock
        self._admitted = defaultdict(deque)
        self._last = None

    def _now(self):
        now = self._clock()
        if not _number(now):
            raise ValueError("clock must return a number")
        self._last = now
        return now

    def _live(self, key, now):
        times = self._admitted[key]
        while times and times[0] <= now - self._window:
            times.popleft()
        return times

    def allow(self, key):
        now = self._now()
        times = self._live(key, now)
        if len(times) >= self._limit:
            return False
        times.append(now)
        return True

    def remaining(self, key):
        return self._limit - len(self._live(key, self._now()))

    def retry_after(self, key):
        now = self._now()
        times = self._live(key, now)
        if len(times) < self._limit:
            return 0.0
        return float(times[len(times) - self._limit] + self._window - now)
