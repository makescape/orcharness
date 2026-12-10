import io
import os
import shutil
import sys
import tempfile
import unittest
from decimal import Decimal

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from plankit.billing import build_invoice, money  # noqa: E402
from plankit.cli import main  # noqa: E402
from plankit.errors import PlanError  # noqa: E402
from plankit.planner import Planner  # noqa: E402
from plankit.report import load_by_week, schedule_table  # noqa: E402
from plankit.textio import dump_plan, parse_plan  # noqa: E402

PLAN = """\
# demo plan
project: Website
start: 2025-03-06
hours_per_day: 7.5
holiday: 2025-03-10

task: design | Design | 2 |  | ann | 1 | 60 | ux
task: build  | Build  | 3 | design | bob |  | 55.5 | dev,backend   # main work
task: review | Review | 1 | build | ann |  |  |
"""


class BillingTest(unittest.TestCase):
    def test_money_rounds_half_up(self):
        self.assertEqual(money(Decimal("2.125")), Decimal("2.13"))
        self.assertEqual(money(Decimal("2.135")), Decimal("2.14"))

    def test_invoice(self):
        project, _ = parse_plan(PLAN)
        inv = build_invoice(project)
        self.assertEqual([(l.task_id, l.hours, l.amount) for l in inv.lines],
                         [("design", Decimal("15.0"), Decimal("900.00")), ("build", Decimal("22.5"), Decimal("1248.75"))])
        self.assertEqual((inv.subtotal, inv.vat, inv.total), (Decimal("2148.75"), Decimal("429.75"), Decimal("2578.50")))

    def test_invoice_line_rounding(self):
        project, _ = parse_plan(PLAN)
        project.update_task("design", duration=1, rate="28.35")
        self.assertEqual(build_invoice(project, tag="ux").lines[0].amount, Decimal("212.63"))

    def test_invoice_tag_filter(self):
        project, _ = parse_plan(PLAN)
        self.assertEqual([l.task_id for l in build_invoice(project, tag="dev").lines], ["build"])


class TextTest(unittest.TestCase):
    def test_parse(self):
        project, cal = parse_plan(PLAN)
        self.assertEqual(project.name, "Website")
        self.assertEqual([t.id for t in project], ["design", "build", "review"])
        self.assertEqual(project.task("build").tags, ["dev", "backend"])
        self.assertEqual(project.task("build").deps, ["design"])
        self.assertEqual(project.task("design").priority, 1)
        self.assertIsNone(project.task("review").rate)
        self.assertEqual([d.isoformat() for d in cal.holidays], ["2025-03-10"])

    def test_errors_have_line_numbers(self):
        with self.assertRaisesRegex(PlanError, "^line 3: expected 8 fields, got 3$"):
            parse_plan("project: x\n\ntask: a | b | 1\n")
        with self.assertRaisesRegex(PlanError, "^line 2: unknown key 'colour'$"):
            parse_plan("project: x\ncolour: red\n")

    def test_round_trip(self):
        project, cal = parse_plan(PLAN)
        text = dump_plan(project, cal)
        again, cal2 = parse_plan(text)
        self.assertEqual(dump_plan(again, cal2), text)

    def test_schedule_and_reports(self):
        project, cal = parse_plan(PLAN)
        slots = Planner(project, cal).schedule()
        self.assertEqual(schedule_table(project, slots),
                         "id      start       end         who  title\n"
                         "design  2025-03-06  2025-03-07  ann  Design\n"
                         "build   2025-03-11  2025-03-13  bob  Build\n"
                         "review  2025-03-14  2025-03-14  ann  Review\n")
        self.assertEqual(load_by_week(slots, cal), {"2025-W10": {"ann": 2}, "2025-W11": {"ann": 1, "bob": 3}})


class CliTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.path = os.path.join(self.dir, "plan.txt")
        with open(self.path, "w", encoding="utf-8") as f:
            f.write(PLAN)

    def tearDown(self):
        shutil.rmtree(self.dir)

    def test_check(self):
        out = io.StringIO()
        self.assertEqual(main(["check", self.path], out=out), 0)
        self.assertEqual(out.getvalue(), "ok: 3 tasks\n")

    def test_schedule_summary(self):
        out = io.StringIO()
        self.assertEqual(main(["schedule", self.path], out=out), 0)
        self.assertEqual(out.getvalue().splitlines()[-1], "Website: 3 tasks, 2025-03-06 to 2025-03-14, 6 workdays")


if __name__ == "__main__":
    unittest.main()
