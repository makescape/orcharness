"""Schedule computation.

Tasks are placed one by one in dependency order (see ``graph.topological_order``).
A task starts on the first workday that is on or after the project start, after
the end of each of its dependencies, and after the end of the previous task of
the same assignee (one person works on one task at a time). It lasts
``duration`` workdays, its first and last day included.
"""

from dataclasses import dataclass
from datetime import date

from .dates import ONE_DAY
from .errors import PlanError
from .graph import topological_order


@dataclass(frozen=True)
class Slot:
    task_id: str
    start: date
    end: date
    assignee: str = None


def schedule(project, calendar, start=None):
    """Return ``{task_id: Slot}`` in scheduling order."""
    start = start or project.start
    if start is None:
        raise PlanError("the project has no start date")
    first = calendar.next_workday(start)
    slots = {}
    busy_until = {}
    for task in topological_order(project):
        earliest = first
        for dep in task.deps:
            earliest = max(earliest, slots[dep].end + ONE_DAY)
        if task.assignee is not None and task.assignee in busy_until:
            earliest = max(earliest, busy_until[task.assignee] + ONE_DAY)
        begin = calendar.next_workday(earliest)
        end = calendar.add_workdays(begin, task.duration - 1)
        slots[task.id] = Slot(task.id, begin, end, task.assignee)
        if task.assignee is not None:
            busy_until[task.assignee] = end
    return slots


def project_end(slots):
    return max((s.end for s in slots.values()), default=None)


def assignee_tasks(slots, assignee):
    """Slots of one assignee, by start date."""
    mine = [s for s in slots.values() if s.assignee == assignee]
    return sorted(mine, key=lambda s: s.start)
