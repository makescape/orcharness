import os
import sys
import unittest
from datetime import date

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from plankit.calendar import WorkCalendar  # noqa: E402
from plankit.dates import parse_date, week_key  # noqa: E402
from plankit.errors import PlanError  # noqa: E402

MON, TUE, WED, THU, FRI, SAT, SUN = (date(2025, 3, d) for d in range(3, 10))


class DatesTest(unittest.TestCase):
    def test_parse(self):
        self.assertEqual(parse_date("2025-03-07"), FRI)

    def test_parse_invalid(self):
        for bad in ("2025-3-7", "2025-02-30", "", "07/03/2025"):
            with self.assertRaises(PlanError):
                parse_date(bad)

    def test_week_key(self):
        self.assertEqual(week_key(SUN), "2025-W10")
        self.assertEqual(week_key(date(2024, 12, 30)), "2025-W01")


class CalendarTest(unittest.TestCase):
    def test_workdays(self):
        cal = WorkCalendar(["2025-03-05"])
        self.assertEqual([cal.is_workday(d) for d in (MON, WED, SAT)], [True, False, False])

    def test_next_workday(self):
        cal = WorkCalendar()
        self.assertEqual(cal.next_workday(SAT), date(2025, 3, 10))
        self.assertEqual(cal.next_workday(TUE), TUE)

    def test_add_workdays_same_week(self):
        cal = WorkCalendar()
        self.assertEqual(cal.add_workdays(MON, 0), MON)
        self.assertEqual(cal.add_workdays(MON, 3), THU)

    def test_add_workdays_over_weekend(self):
        cal = WorkCalendar()
        self.assertEqual(cal.add_workdays(FRI, 1), date(2025, 3, 10))
        self.assertEqual(cal.add_workdays(THU, 2), date(2025, 3, 10))

    def test_add_workdays_over_holiday(self):
        cal = WorkCalendar(["2025-03-05"])
        self.assertEqual(cal.add_workdays(TUE, 1), THU)

    def test_workdays_between(self):
        cal = WorkCalendar(["2025-03-10"])
        self.assertEqual(cal.workdays_between(MON, date(2025, 3, 11)), 6)
        self.assertEqual(cal.workdays_between(FRI, MON), 0)

    def test_version(self):
        cal = WorkCalendar()
        cal.add_holiday("2025-03-05")
        cal.add_holiday("2025-03-05")
        cal.remove_holiday("2025-03-05")
        self.assertEqual(cal.version, 2)


if __name__ == "__main__":
    unittest.main()
