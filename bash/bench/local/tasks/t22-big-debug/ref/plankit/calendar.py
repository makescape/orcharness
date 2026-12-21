"""Working-day calendar: weekends and holidays are not worked."""

from .dates import ONE_DAY, days_range, parse_date


class WorkCalendar:
    def __init__(self, holidays=(), weekend=(5, 6)):
        """``weekend`` holds ``date.weekday()`` numbers (Monday is 0)."""
        self.weekend = frozenset(weekend)
        if len(self.weekend) >= 7:
            raise ValueError("a calendar needs at least one working weekday")
        self._holidays = set()
        self.version = 0
        for day in holidays:
            self.add_holiday(day)

    @property
    def holidays(self):
        return sorted(self._holidays)

    def add_holiday(self, day):
        day = parse_date(day)
        if day not in self._holidays:
            self._holidays.add(day)
            self.version += 1

    def remove_holiday(self, day):
        day = parse_date(day)
        if day in self._holidays:
            self._holidays.remove(day)
            self.version += 1

    def is_workday(self, day):
        return day.weekday() not in self.weekend and day not in self._holidays

    def next_workday(self, day):
        """``day`` itself when it is a workday, else the first workday after it."""
        while not self.is_workday(day):
            day += ONE_DAY
        return day

    def add_workdays(self, day, n):
        """The workday reached after moving ``n`` workdays forward from
        ``day``. ``day`` is first moved to a workday; ``n == 0`` returns it."""
        if n < 0:
            raise ValueError("n must not be negative")
        day = self.next_workday(day)
        while n > 0:
            day += ONE_DAY
            if self.is_workday(day):
                n -= 1
        return day

    def workdays_between(self, first, last):
        """Number of workdays from ``first`` to ``last``, both included."""
        return sum(1 for day in days_range(first, last) if self.is_workday(day))

    def workdays(self, first, last):
        return [day for day in days_range(first, last) if self.is_workday(day)]
