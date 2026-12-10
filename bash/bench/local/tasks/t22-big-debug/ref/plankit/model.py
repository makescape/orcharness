"""Tasks and projects."""

import re
from decimal import Decimal

from .dates import parse_date
from .errors import PlanError

_ID = re.compile(r"^[A-Za-z][A-Za-z0-9_-]*$")
EDITABLE = ("title", "duration", "assignee", "priority", "rate")


def _check_duration(duration):
    if isinstance(duration, bool) or not isinstance(duration, int) or duration < 1:
        raise PlanError("duration must be a positive number of workdays, got %r" % (duration,))


class Task:
    """A unit of work lasting ``duration`` workdays.

    ``deps`` lists the ids of the tasks that must end before this one starts.
    ``rate`` is the hourly rate billed for the task (``None``: not billed).
    Each task keeps its own copies of the ``deps`` and ``tags`` lists.
    """

    def __init__(self, id, title, duration, deps=None, assignee=None, priority=0, rate=None, tags=None):
        if not isinstance(id, str) or not _ID.match(id):
            raise PlanError("invalid task id: %r" % (id,))
        _check_duration(duration)
        self.id = id
        self.title = title
        self.duration = duration
        self.deps = list(deps) if deps is not None else []
        self.assignee = assignee or None
        self.priority = int(priority)
        self.rate = Decimal(str(rate)) if rate is not None else None
        self.tags = list(tags) if tags is not None else []

    def __repr__(self):
        return "Task(%r, %r, %d)" % (self.id, self.title, self.duration)


class Project:
    def __init__(self, name, start=None, hours_per_day=8):
        self.name = name
        self.start = parse_date(start) if start is not None else None
        self.hours_per_day = Decimal(str(hours_per_day))
        self.tasks = {}
        self.version = 0

    def _touch(self):
        self.version += 1

    def __iter__(self):
        """Tasks in insertion order."""
        return iter(list(self.tasks.values()))

    def __len__(self):
        return len(self.tasks)

    def task(self, task_id):
        try:
            return self.tasks[task_id]
        except KeyError:
            raise PlanError("unknown task: %s" % task_id) from None

    def index_of(self, task_id):
        """Position of the task in insertion order."""
        for i, tid in enumerate(self.tasks):
            if tid == task_id:
                return i
        raise PlanError("unknown task: %s" % task_id)

    def add_task(self, task):
        if task.id in self.tasks:
            raise PlanError("duplicate task id: %s" % task.id)
        self.tasks[task.id] = task
        self._touch()
        return task

    def update_task(self, task_id, **changes):
        task = self.task(task_id)
        for key, value in changes.items():
            if key not in EDITABLE:
                raise PlanError("cannot edit field %r" % key)
            if key == "duration":
                _check_duration(value)
            if key == "rate" and value is not None:
                value = Decimal(str(value))
            setattr(task, key, value)
        self._touch()
        return task

    def remove_task(self, task_id):
        self.task(task_id)
        del self.tasks[task_id]
        for other in self.tasks.values():
            if task_id in other.deps:
                other.deps.remove(task_id)
        self._touch()

    def add_dependency(self, task_id, dep_id):
        task = self.task(task_id)
        self.task(dep_id)
        if dep_id == task_id:
            raise PlanError("task %s cannot depend on itself" % task_id)
        if dep_id not in task.deps:
            task.deps.append(dep_id)
            self._touch()

    def add_tag(self, task_id, tag):
        task = self.task(task_id)
        if tag not in task.tags:
            task.tags.append(tag)
            self._touch()

    def tagged(self, tag):
        return [t for t in self if tag in t.tags]
