import os
import sys
import unittest
from datetime import date

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from plankit.cache import ScheduleCache  # noqa: E402
from plankit.calendar import WorkCalendar  # noqa: E402
from plankit.errors import PlanError  # noqa: E402
from plankit.model import Project, Task  # noqa: E402
from plankit.planner import Planner  # noqa: E402
from plankit.scheduler import schedule  # noqa: E402


def D(day):
    return date(2025, 3, day)


def project(*tasks, start="2025-03-03"):
    p = Project("demo", start)
    for t in tasks:
        p.add_task(t)
    return p


def spans(slots):
    return {k: (s.start.day, s.end.day) for k, s in slots.items()}


class SchedulerTest(unittest.TestCase):
    def test_chain_in_one_week(self):
        p = project(Task("a", "A", 2, []), Task("b", "B", 2, ["a"]))
        self.assertEqual(spans(schedule(p, WorkCalendar())), {"a": (3, 4), "b": (5, 6)})

    def test_chain_over_weekend(self):
        p = project(Task("a", "A", 3, []), Task("b", "B", 2, ["a"]), Task("c", "C", 1, ["b"]))
        self.assertEqual(spans(schedule(p, WorkCalendar())), {"a": (3, 5), "b": (6, 7), "c": (10, 10)})

    def test_parallel_tasks(self):
        p = project(Task("a", "A", 2, []), Task("b", "B", 1, []))
        self.assertEqual(spans(schedule(p, WorkCalendar())), {"a": (3, 4), "b": (3, 3)})

    def test_same_assignee_is_serialized(self):
        p = project(Task("a", "A", 2, [], "ann"), Task("b", "B", 1, [], "ann"), Task("c", "C", 1, [], "bob"))
        self.assertEqual(spans(schedule(p, WorkCalendar())), {"a": (3, 4), "b": (5, 5), "c": (3, 3)})

    def test_holiday_inside_task(self):
        p = project(Task("a", "A", 2, []))
        self.assertEqual(spans(schedule(p, WorkCalendar(["2025-03-04"]))), {"a": (3, 5)})

    def test_start_on_weekend(self):
        p = project(Task("a", "A", 1, []), start="2025-03-08")
        self.assertEqual(schedule(p, WorkCalendar())["a"].start, D(10))

    def test_no_start(self):
        with self.assertRaises(PlanError):
            schedule(Project("x"), WorkCalendar())

    def test_priority_decides_who_goes_first(self):
        p = project(Task("t2", "two", 1, [], "ann"), Task("t10", "ten", 1, [], "ann"), Task("t3", "three", 1, [], "ann", priority=1))
        self.assertEqual(spans(schedule(p, WorkCalendar())), {"t3": (3, 3), "t2": (4, 4), "t10": (5, 5)})


class CacheTest(unittest.TestCase):
    def test_hits(self):
        planner = Planner(project(Task("a", "A", 1, [])))
        planner.schedule()
        planner.schedule()
        self.assertEqual((planner.cache.hits, planner.cache.misses), (1, 1))

    def test_project_change_recomputes(self):
        planner = Planner(project(Task("a", "A", 1, [])))
        planner.schedule()
        planner.project.update_task("a", duration=2)
        self.assertEqual(planner.end_date(), D(4))

    def test_calendar_change_recomputes(self):
        planner = Planner(project(Task("a", "A", 2, [])))
        self.assertEqual(planner.end_date(), D(4))
        planner.calendar.add_holiday("2025-03-04")
        self.assertEqual(planner.end_date(), D(5))

    def test_lru_size(self):
        cache = ScheduleCache(maxsize=2)
        p = project(Task("a", "A", 1, []))
        cal = WorkCalendar()
        for day in (3, 4, 5):
            cache.get_or_compute(p, cal, D(day), lambda: day)
        self.assertEqual(len(cache), 2)


if __name__ == "__main__":
    unittest.main()
