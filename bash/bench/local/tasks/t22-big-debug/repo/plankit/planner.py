"""``Planner``: a project, its calendar and a schedule cache."""

from .billing import build_invoice
from .cache import ScheduleCache
from .calendar import WorkCalendar
from .graph import critical_path
from .scheduler import project_end, schedule


class Planner:
    def __init__(self, project, calendar=None, cache=None):
        self.project = project
        self.calendar = calendar if calendar is not None else WorkCalendar()
        self.cache = cache if cache is not None else ScheduleCache()

    def schedule(self, start=None):
        start = start or self.project.start
        return self.cache.get_or_compute(
            self.project, self.calendar, start,
            lambda: schedule(self.project, self.calendar, start))

    def end_date(self, start=None):
        return project_end(self.schedule(start))

    def critical_path(self, start=None):
        return critical_path(self.project, self.schedule(start))

    def invoice(self, **kwargs):
        return build_invoice(self.project, **kwargs)
