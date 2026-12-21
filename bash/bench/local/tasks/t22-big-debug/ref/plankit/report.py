"""Text reports over a computed schedule."""

from .dates import format_date, week_key
from .scheduler import project_end


def schedule_table(project, slots):
    """One line per task in scheduling order: id, start, end, assignee, title."""
    rows = [("id", "start", "end", "who", "title")]
    for slot in slots.values():
        task = project.task(slot.task_id)
        rows.append((task.id, format_date(slot.start), format_date(slot.end), task.assignee or "-", task.title))
    widths = [max(len(r[i]) for r in rows) for i in range(4)]
    out = []
    for r in rows:
        out.append("  ".join([r[i].ljust(widths[i]) for i in range(4)] + [r[4]]))
    return "\n".join(out) + "\n"


def load_by_week(slots, calendar):
    """Workdays per ISO week and assignee: ``{week: {assignee: days}}``,
    weeks in chronological order, unassigned work under ``"-"``."""
    load = {}
    for slot in slots.values():
        for day in calendar.workdays(slot.start, slot.end):
            week = load.setdefault(week_key(day), {})
            who = slot.assignee or "-"
            week[who] = week.get(who, 0) + 1
    return {w: dict(sorted(load[w].items())) for w in sorted(load)}


def summary(project, slots, calendar):
    if not slots:
        return "%s: no task\n" % project.name
    first = min(s.start for s in slots.values())
    last = project_end(slots)
    return "%s: %d tasks, %s to %s, %d workdays\n" % (
        project.name, len(slots), format_date(first), format_date(last),
        calendar.workdays_between(first, last))
