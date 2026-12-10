"""Small LRU cache of computed schedules."""

from collections import OrderedDict


class ScheduleCache:
    """Remembers the last ``maxsize`` schedules. An entry is reused only
    while neither the project nor the calendar has changed."""

    def __init__(self, maxsize=16):
        self.maxsize = maxsize
        self._entries = OrderedDict()
        self.hits = 0
        self.misses = 0

    @staticmethod
    def key(project, calendar, start):
        return (id(project), project.version, id(calendar), calendar.version, start)

    def get_or_compute(self, project, calendar, start, compute):
        key = self.key(project, calendar, start)
        if key in self._entries:
            self.hits += 1
            self._entries.move_to_end(key)
            return self._entries[key]
        self.misses += 1
        value = compute()
        self._entries[key] = value
        while len(self._entries) > self.maxsize:
            self._entries.popitem(last=False)
        return value

    def clear(self):
        self._entries.clear()

    def __len__(self):
        return len(self._entries)
