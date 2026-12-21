"""``python3 -m plankit COMMAND FILE``: check, schedule, load, invoice."""

import argparse
import sys

from .billing import format_invoice
from .dates import parse_date
from .errors import PlanError
from .graph import check
from .planner import Planner
from .report import load_by_week, schedule_table, summary
from .textio import parse_plan


def _parser():
    p = argparse.ArgumentParser(prog="plankit")
    p.add_argument("command", choices=("check", "schedule", "load", "invoice"))
    p.add_argument("file")
    p.add_argument("--start")
    p.add_argument("--tag")
    return p


def main(argv=None, out=None):
    out = out if out is not None else sys.stdout
    args = _parser().parse_args(argv)
    try:
        with open(args.file, encoding="utf-8", newline="") as f:
            project, calendar = parse_plan(f.read())
        planner = Planner(project, calendar)
        start = parse_date(args.start) if args.start else None
        if args.command == "check":
            check(project)
            out.write("ok: %d tasks\n" % len(project))
        elif args.command == "schedule":
            slots = planner.schedule(start)
            out.write(schedule_table(project, slots))
            out.write(summary(project, slots, calendar))
        elif args.command == "load":
            for week, people in load_by_week(planner.schedule(start), calendar).items():
                out.write("%s  %s\n" % (week, "  ".join("%s=%d" % kv for kv in people.items())))
        else:
            out.write(format_invoice(planner.invoice(tag=args.tag)))
    except PlanError as e:
        out.write("error: %s\n" % e)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
