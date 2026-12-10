"""Plan text format (UTF-8, LF or CRLF line endings).

    # comment (also after a value)
    project: Website redesign
    start: 2025-03-03
    hours_per_day: 7.5
    holiday: 2025-04-21
    task: id | title | duration | deps | assignee | priority | rate | tags

``deps`` and ``tags`` are comma-separated lists; every field after
``duration`` may be empty. A title may not contain ``|`` or ``#``.
"""

from .calendar import WorkCalendar
from .dates import format_date, parse_date
from .errors import PlanError
from .model import Project, Task

TASK_FIELDS = 8


def _split_list(text):
    return [part.strip(" \t") for part in text.split(",") if part.strip(" \t")]


def _parse_task(value, lineno):
    fields = [f.strip(" \t") for f in value.split("|")]
    if len(fields) != TASK_FIELDS:
        raise PlanError("line %d: expected %d fields, got %d" % (lineno, TASK_FIELDS, len(fields)))
    tid, title, duration, deps, assignee, priority, rate, tags = fields
    try:
        duration = int(duration)
        priority = int(priority) if priority else 0
    except ValueError:
        raise PlanError("line %d: invalid number" % lineno) from None
    try:
        return Task(tid, title, duration, _split_list(deps), assignee or None, priority,
                    rate or None, _split_list(tags))
    except PlanError as e:
        raise PlanError("line %d: %s" % (lineno, e)) from None


def parse_plan(text):
    """Parse a plan; return ``(project, calendar)``."""
    meta = {"project": None, "start": None, "hours_per_day": "8"}
    holidays = []
    tasks = []
    for lineno, raw in enumerate(text.split("\n"), 1):
        line = raw.split("#", 1)[0].strip(" \t")
        if not line:
            continue
        key, sep, value = line.partition(":")
        key, value = key.strip(" \t"), value.strip(" \t")
        if not sep:
            raise PlanError("line %d: expected 'key: value'" % lineno)
        if key == "task":
            tasks.append(_parse_task(value, lineno))
        elif key == "holiday":
            holidays.append(parse_date(value))
        elif key in meta:
            meta[key] = value
        else:
            raise PlanError("line %d: unknown key %r" % (lineno, key))
    if not meta["project"]:
        raise PlanError("missing 'project:' line")
    project = Project(meta["project"], meta["start"], meta["hours_per_day"])
    for task in tasks:
        project.add_task(task)
    return project, WorkCalendar(holidays)


def dump_plan(project, calendar=None):
    """Inverse of ``parse_plan`` (LF line endings)."""
    out = ["project: %s" % project.name]
    if project.start is not None:
        out.append("start: %s" % format_date(project.start))
    out.append("hours_per_day: %s" % project.hours_per_day)
    for day in (calendar.holidays if calendar is not None else []):
        out.append("holiday: %s" % format_date(day))
    for t in project:
        out.append("task: " + " | ".join([
            t.id, t.title, str(t.duration), ",".join(t.deps), t.assignee or "",
            str(t.priority) if t.priority else "", str(t.rate) if t.rate is not None else "",
            ",".join(t.tags),
        ]))
    return "\n".join(out) + "\n"
