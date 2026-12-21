import os
import sys
import unittest
from datetime import date

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from plankit.errors import PlanError  # noqa: E402
from plankit.graph import check, critical_path, topological_order  # noqa: E402
from plankit.model import Project, Task  # noqa: E402
from plankit.scheduler import Slot  # noqa: E402


def project(*tasks):
    p = Project("demo", "2025-03-03")
    for t in tasks:
        p.add_task(t)
    return p


def ids(tasks):
    return [t.id for t in tasks]


class ModelTest(unittest.TestCase):
    def test_invalid_id(self):
        for bad in ("", "1a", "a b"):
            with self.assertRaises(PlanError):
                Task(bad, "x", 1)

    def test_invalid_duration(self):
        with self.assertRaises(PlanError):
            Task("a", "x", 0)

    def test_duplicate(self):
        p = project(Task("a", "A", 1))
        with self.assertRaises(PlanError):
            p.add_task(Task("a", "again", 2))

    def test_update_bumps_version(self):
        p = project(Task("a", "A", 1))
        v = p.version
        p.update_task("a", duration=3, rate="50")
        self.assertEqual((p.task("a").duration, str(p.task("a").rate), p.version), (3, "50", v + 1))
        with self.assertRaises(PlanError):
            p.update_task("a", id="b")

    def test_remove_task_drops_dependencies(self):
        p = project(Task("a", "A", 1, []), Task("b", "B", 1, ["a"]))
        p.remove_task("a")
        self.assertEqual(p.task("b").deps, [])
        self.assertEqual(p.index_of("b"), 0)


class GraphTest(unittest.TestCase):
    def test_unknown_dependency(self):
        with self.assertRaisesRegex(PlanError, "depends on unknown task z"):
            check(project(Task("a", "A", 1, ["z"])))

    def test_cycle(self):
        p = project(Task("a", "A", 1, ["c"]), Task("b", "B", 1, ["a"]), Task("c", "C", 1, ["b"]))
        with self.assertRaisesRegex(PlanError, r"^dependency cycle: a -> c -> b -> a$"):
            check(p)

    def test_dependencies_first(self):
        p = project(Task("b", "B", 1, ["a"]), Task("a", "A", 1, []), Task("c", "C", 1, ["b"]))
        self.assertEqual(ids(topological_order(p)), ["a", "b", "c"])

    def test_priority_first(self):
        p = project(Task("a", "A", 1, [], priority=0), Task("b", "B", 1, [], priority=5))
        self.assertEqual(ids(topological_order(p)), ["b", "a"])

    def test_ties_keep_insertion_order(self):
        p = project(Task("t2", "two", 1, []), Task("t10", "ten", 1, []), Task("t1", "one", 1, []))
        self.assertEqual(ids(topological_order(p)), ["t2", "t10", "t1"])

    def test_critical_path(self):
        p = project(Task("a", "A", 1, []), Task("b", "B", 3, []), Task("c", "C", 1, ["a", "b"]))
        d = date(2025, 3, 3)
        slots = {"a": Slot("a", d, d), "b": Slot("b", d, date(2025, 3, 5)),
                 "c": Slot("c", date(2025, 3, 6), date(2025, 3, 6))}
        self.assertEqual(critical_path(p, slots), ["b", "c"])


if __name__ == "__main__":
    unittest.main()
