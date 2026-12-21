"""Hidden acceptance tests for t22-big-debug. Run with WORKDIR=<copy of the workdir>."""

import io
import os
import shutil
import sys
import tempfile
import unittest
from datetime import date
from decimal import Decimal

sys.path.insert(0, os.environ["WORKDIR"])

from plankit.billing import build_invoice, money  # noqa: E402
from plankit.cache import ScheduleCache  # noqa: E402
from plankit.calendar import WorkCalendar  # noqa: E402
from plankit.cli import main  # noqa: E402
from plankit.errors import PlanError  # noqa: E402
from plankit.graph import check, topological_order  # noqa: E402
from plankit.model import Project, Task  # noqa: E402
from plankit.planner import Planner  # noqa: E402
from plankit.scheduler import schedule  # noqa: E402
from plankit.textio import dump_plan, parse_plan  # noqa: E402


def D(month, day):
    return date(2025, month, day)


def project(*tasks, start="2025-03-03"):
    p = Project("demo", start)
    for t in tasks:
        p.add_task(t)
    return p


def spans(slots):
    return {k: (s.start.isoformat(), s.end.isoformat()) for k, s in slots.items()}


class Workdays(unittest.TestCase):
    def test_add_workdays_table(self):
        cal = WorkCalendar(["2025-03-12"])
        cases = [((3, 7), 1, (3, 10)), ((3, 7), 2, (3, 11)), ((3, 6), 3, (3, 11)), ((3, 8), 0, (3, 10)),
                 ((3, 9), 1, (3, 11)), ((3, 11), 1, (3, 13)), ((3, 3), 9, (3, 17)), ((3, 14), 0, (3, 14))]
        for (m, d), n, (em, ed) in cases:
            self.assertEqual(cal.add_workdays(D(m, d), n), D(em, ed), (m, d, n))

    def test_end_is_always_a_workday(self):
        cal = WorkCalendar(["2025-04-18", "2025-04-21"])
        day = D(4, 1)
        while day < D(5, 1):
            for n in range(6):
                self.assertTrue(cal.is_workday(cal.add_workdays(day, n)), (day, n))
            day = day.fromordinal(day.toordinal() + 1)

    def test_custom_weekend(self):
        cal = WorkCalendar(weekend=(4, 5))  # Friday and Saturday off
        self.assertEqual(cal.add_workdays(D(3, 6), 1), D(3, 9))

    def test_task_duration_matches_workdays(self):
        p = project(Task("a", "A", 5, []), start="2025-03-05")
        cal = WorkCalendar(["2025-03-10"])
        slot = schedule(p, cal)["a"]
        self.assertEqual((slot.start, slot.end), (D(3, 5), D(3, 12)))
        self.assertEqual(cal.workdays_between(slot.start, slot.end), 5)

    def test_long_chain_over_easter(self):
        p = project(Task("a", "A", 4, []), Task("b", "B", 2, ["a"]), start="2025-04-15")
        cal = WorkCalendar(["2025-04-18", "2025-04-21"])
        self.assertEqual(spans(schedule(p, cal)), {"a": ("2025-04-15", "2025-04-22"), "b": ("2025-04-23", "2025-04-24")})


class Rounding(unittest.TestCase):
    def test_money_half_up(self):
        for raw, expected in (("0.005", "0.01"), ("1.245", "1.25"), ("-1.245", "-1.25"), ("10.0049", "10.00"), ("7.125", "7.13")):
            self.assertEqual(money(Decimal(raw)), Decimal(expected), raw)

    def test_vat_half_up(self):
        p = project(Task("a", "A", 1, [], rate="0.03125"))
        inv = build_invoice(p, vat_rate=Decimal("0.1"))
        self.assertEqual((inv.subtotal, inv.vat, inv.total), (Decimal("0.25"), Decimal("0.03"), Decimal("0.28")))

    def test_lines_rounded_before_sum(self):
        p = Project("x", "2025-03-03", "7.5")
        p.add_task(Task("a", "A", 1, [], rate="28.35"))
        p.add_task(Task("b", "B", 1, [], rate="28.35"))
        inv = build_invoice(p)
        self.assertEqual([l.amount for l in inv.lines], [Decimal("212.63")] * 2)
        self.assertEqual(inv.subtotal, Decimal("425.26"))


class SharedDefaults(unittest.TestCase):
    def test_tasks_do_not_share_lists(self):
        a, b = Task("a", "A", 1), Task("b", "B", 1)
        self.assertIsNot(a.deps, b.deps)
        self.assertIsNot(a.tags, b.tags)
        self.assertEqual((a.deps, a.tags), ([], []))

    def test_add_dependency_is_local(self):
        p = project(Task("a", "A", 1), Task("b", "B", 1), Task("c", "C", 1))
        p.add_dependency("b", "a")
        self.assertEqual([p.task(t).deps for t in "abc"], [[], ["a"], []])
        check(p)
        self.assertEqual(spans(schedule(p, WorkCalendar()))["b"], ("2025-03-04", "2025-03-04"))

    def test_add_tag_is_local(self):
        p = project(Task("a", "A", 1, rate="10"), Task("b", "B", 1, rate="10"))
        p.add_tag("a", "urgent")
        self.assertEqual([t.id for t in p.tagged("urgent")], ["a"])
        self.assertEqual([l.task_id for l in build_invoice(p, tag="urgent").lines], ["a"])

    def test_given_list_is_copied(self):
        deps = []
        t = Task("a", "A", 1, deps)
        p = project(Task("z", "Z", 1), t)
        p.add_dependency("a", "z")
        self.assertEqual(deps, [])


class Staleness(unittest.TestCase):
    def test_holiday_added_then_removed(self):
        planner = Planner(project(Task("a", "A", 2, [])))
        self.assertEqual(planner.end_date(), D(3, 4))
        planner.calendar.add_holiday("2025-03-03")
        self.assertEqual(planner.end_date(), D(3, 5))
        planner.calendar.remove_holiday("2025-03-03")
        self.assertEqual(planner.end_date(), D(3, 4))

    def test_shared_cache_two_calendars(self):
        cache = ScheduleCache()
        p = project(Task("a", "A", 1, []))
        plain = Planner(p, WorkCalendar(), cache)
        off = Planner(p, WorkCalendar(["2025-03-03"]), cache)
        other = Planner(p, WorkCalendar(), cache)
        other.calendar.add_holiday("2025-03-04")
        self.assertEqual(plain.end_date(), D(3, 3))
        self.assertEqual(off.end_date(), D(3, 4))
        self.assertEqual(other.end_date(), D(3, 3))
        self.assertEqual(Planner(p, WorkCalendar(["2025-03-03", "2025-03-04"]), cache).end_date(), D(3, 5))

    def test_dependency_change_recomputes(self):
        planner = Planner(project(Task("a", "A", 1, []), Task("b", "B", 1, [])))
        planner.schedule()
        planner.project.add_dependency("b", "a")
        self.assertEqual(planner.schedule()["b"].start, D(3, 4))


class Ordering(unittest.TestCase):
    def ids(self, p):
        return [t.id for t in topological_order(p)]

    def test_insertion_order_not_alphabetical(self):
        p = project(Task("zeta", "Z", 1, []), Task("alpha", "A", 1, []), Task("Mid", "M", 1, []))
        self.assertEqual(self.ids(p), ["zeta", "alpha", "Mid"])

    def test_released_task_competes_by_insertion(self):
        p = project(Task("b", "B", 1, ["c"]), Task("a", "A", 1, []), Task("c", "C", 1, []), Task("d", "D", 1, []))
        self.assertEqual(self.ids(p), ["a", "c", "b", "d"])

    def test_priority_then_insertion(self):
        p = project(Task("t9", "", 1, [], priority=1), Task("t10", "", 1, [], priority=2),
                    Task("t11", "", 1, [], priority=1), Task("t1", "", 1, []))
        self.assertEqual(self.ids(p), ["t10", "t9", "t11", "t1"])

    def test_one_assignee_follows_insertion(self):
        p = project(*(Task("job%d" % i, "", 1, [], "ann") for i in (3, 12, 1, 20)))
        got = [k for k, s in sorted(schedule(p, WorkCalendar()).items(), key=lambda kv: kv[1].start)]
        self.assertEqual(got, ["job3", "job12", "job1", "job20"])


CRLF_PLAN = ("# exported by the desktop tool\r\nproject: Café crème\r\nstart: 2025-03-06\r\nhours_per_day: 7.5\r\n"
             "holiday: 2025-03-10\r\n\r\ntask: design | Maquette é | 2 |  | ann | 1 | 60 | ux\r\n"
             "task: build | Build | 3 | design | bob |  | 55.5 | dev,backend\r\n"
             "task: review | Revue | 1 | build | ann |  |  |\r\n")


class LineEndings(unittest.TestCase):
    def test_crlf_parse(self):
        project_, cal = parse_plan(CRLF_PLAN)
        self.assertEqual(project_.name, "Café crème")
        self.assertEqual(project_.start, D(3, 6))
        self.assertEqual(project_.hours_per_day, Decimal("7.5"))
        self.assertEqual(project_.task("build").tags, ["dev", "backend"])
        self.assertEqual(project_.task("design").tags, ["ux"])
        self.assertEqual(project_.task("review").tags, [])
        self.assertEqual(cal.holidays, [D(3, 10)])

    def test_crlf_same_as_lf(self):
        a = dump_plan(*parse_plan(CRLF_PLAN))
        b = dump_plan(*parse_plan(CRLF_PLAN.replace("\r\n", "\n")))
        self.assertEqual(a, b)
        self.assertNotIn("\r", a)

    def test_mixed_endings_and_no_final_newline(self):
        text = "project: x\r\nstart: 2025-03-03\ntask: a | A | 1 |  |  |  | 5 | t1,t2"
        p, _ = parse_plan(text)
        self.assertEqual(p.task("a").tags, ["t1", "t2"])
        self.assertEqual(p.task("a").rate, Decimal("5"))

    def test_cli_on_windows_file(self):
        d = tempfile.mkdtemp()
        try:
            path = os.path.join(d, "plan.txt")
            with open(path, "wb") as f:
                f.write(CRLF_PLAN.encode("utf-8"))
            out = io.StringIO()
            self.assertEqual(main(["schedule", path], out=out), 0, out.getvalue())
            self.assertEqual(out.getvalue().splitlines()[-1], "Café crème: 3 tasks, 2025-03-06 to 2025-03-14, 6 workdays")
            out = io.StringIO()
            self.assertEqual(main(["invoice", path, "--tag", "backend"], out=out), 0)
            self.assertIn("1248.75", out.getvalue())
        finally:
            shutil.rmtree(d)

    def test_errors_still_reported(self):
        with self.assertRaisesRegex(PlanError, "^line 2: expected 8 fields, got 2$"):
            parse_plan("project: x\r\ntask: a | b\r\n")


if __name__ == "__main__":
    unittest.main()
