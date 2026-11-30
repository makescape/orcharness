"""Checks every ladder case without a model, so a campaign never pays for a broken oracle.

For each `cases/<name>/`:
- the starting repository fails the hidden oracle (there is something to do);
- `reference/` laid over it passes the visible tests and the hidden oracle (the task is doable as written);
- each `mutants/<m>/` laid over it passes the visible tests but fails the hidden oracle: a plausible, incomplete
  answer is told apart from a correct one;
- `reference/` only touches files the case allows (`onlyChanged`), and the `unchanged` files exist.

Each run happens in a fresh copy and a fresh interpreter: no module cache leaks from one candidate to the next.
Run: python3 -B tools/bench/ladder/test_cases.py
"""
import json
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

CASES = Path(__file__).resolve().parent / "cases"
TIMEOUT = 120


def overlay(source: Path, target: Path) -> None:
    for path in source.rglob("*"):
        if path.is_file() and "__pycache__" not in path.parts:
            destination = target / path.relative_to(source)
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, destination)


def visible_pass(work: Path) -> bool:
    result = subprocess.run([sys.executable, "-B", "-m", "unittest", "-q"], cwd=work, capture_output=True,
                            text=True, timeout=TIMEOUT)
    return result.returncode == 0


def hidden_run(work: Path, case: Path, oracle_class: str) -> tuple[bool, str]:
    script = (
        "import sys, unittest\n"
        "sys.path.insert(0, '.')\n"
        "namespace = {'__name__': 'acceptance'}\n"
        f"exec(compile(open({str(case / 'oracle.py')!r}).read(), 'oracle.py', 'exec'), namespace)\n"
        f"suite = unittest.defaultTestLoader.loadTestsFromTestCase(namespace[{oracle_class!r}])\n"
        "sys.exit(0 if unittest.TextTestRunner(stream=sys.stdout).run(suite).wasSuccessful() else 1)\n"
    )
    result = subprocess.run([sys.executable, "-B", "-c", script], cwd=work, capture_output=True, text=True,
                            timeout=TIMEOUT)
    return result.returncode == 0, result.stdout[-3000:] + result.stderr[-1000:]


def oracle_class(spec: dict) -> str:
    for check in spec["checks"]:
        found = re.search(r"namespace\['(\w+)'\]", check.get("cell", ""))
        if found:
            return found.group(1)
    raise AssertionError("no hidden oracle check")


class LadderCases(unittest.TestCase):
    def test_every_case(self):
        names = sorted(p.name for p in CASES.iterdir() if p.is_dir())
        self.assertTrue(names, "no case")
        for name in names:
            with self.subTest(case=name):
                self.check(CASES / name)

    def check(self, case: Path) -> None:
        spec = json.loads((case / "case.json").read_text())
        cls = oracle_class(spec)
        allowed = next(c["onlyChanged"] for c in spec["checks"] if "onlyChanged" in c)
        for check in spec["checks"]:
            if "unchanged" in check:
                self.assertTrue((case / "repo" / check["unchanged"]).is_file(), check["unchanged"])
        touched = sorted(str(p.relative_to(case / "reference")) for p in (case / "reference").rglob("*") if p.is_file())
        self.assertTrue(set(touched) <= set(allowed), f"reference touches {touched}, allowed {allowed}")
        mutants = sorted(p for p in (case / "mutants").iterdir() if p.is_dir()) if (case / "mutants").is_dir() else []
        self.assertTrue(mutants, "a case needs at least one plausible wrong answer")
        candidates = [("start", None), ("reference", case / "reference")] + [(m.name, m) for m in mutants]
        for label, layer in candidates:
            with tempfile.TemporaryDirectory() as tmp:
                work = Path(tmp) / "repo"
                shutil.copytree(case / "repo", work)
                if layer is not None:
                    overlay(layer, work)
                hidden, output = hidden_run(work, case, cls)
                if label == "start":
                    self.assertFalse(hidden, f"{case.name}: the starting repository already passes the oracle")
                elif label == "reference":
                    self.assertTrue(visible_pass(work), f"{case.name}: reference fails the visible tests")
                    self.assertTrue(hidden, f"{case.name}: reference fails the hidden oracle\n{output}")
                else:
                    self.assertTrue(visible_pass(work), f"{case.name}/{label}: mutant fails the visible tests, so it is not plausible")
                    self.assertFalse(hidden, f"{case.name}/{label}: mutant passes the hidden oracle")


if __name__ == "__main__":
    unittest.main()
