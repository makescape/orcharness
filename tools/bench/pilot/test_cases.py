"""Checks every pilot case without a model, so a campaign never pays for a broken oracle.

The oracles, references and mutants come from the encrypted vault (`hidden.enc`). This script never sees its key:
the one process holding it (`pilot-vault.ts check`, or the runner's preflight) unseals the vault in memory, writes
it to a private folder (0700) given here as `--hidden`, runs this script with Python isolated (`-I`, a scratch HOME)
and removes the folder as soon as it returns.

For each case with a `repo/` (the others replay the repository and oracle of the case `sharedRepo` names):
- the starting repository fails the hidden oracle (there is something to do);
- `reference/` laid over it passes the visible tests and the hidden oracle (the task is doable as written);
- the files the case keeps `unchanged` exist and `reference/` leaves them alone;
- each `mutants/<m>/` laid over the reference (a plausible answer that is wrong in one way) fails the oracle, and
  every mutant the README announces (`MUTANTS`) is there.
Every `case.json` uses only the check kinds the Pi arm can evaluate (`cell`, `unchanged`), and its planned
stops and restarts fall on its turns.

Run: <key> | bun tools/bench/scripts/pilot-vault.ts check   (one source case at a time, `--hidden <dir> --case <name>`)
"""
import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

PILOT = Path(__file__).resolve().parent
CASES = PILOT / "cases"
ROOT = PILOT.parents[2]


def option(argv: list[str], name: str) -> str:
    """The value of `name` (taken out of the arguments unittest reads)."""
    if name not in argv or argv.index(name) + 1 >= len(argv):
        sys.exit(f"{name} manquant : lancer par <clé> | bun tools/bench/scripts/pilot-vault.ts check")
    at = argv.index(name)
    value = argv[at + 1]
    del argv[at:at + 2]
    return value


# The hidden files of one source case (`--case`), never the whole vault, and the cases that play it.
HIDDEN = Path(option(sys.argv, "--hidden"))
SOURCE = option(sys.argv, "--case")
# The wrong answers the README announces: a vault sealed without one of them must not pass for tested.
MUTANTS = {"tool-heavy": {"timeout", "url", "hardcoded-id"}}
PROTOCOL = json.loads((PILOT / "protocol.json").read_text())
SELECTED = [name for name in PROTOCOL["cases"] if PROTOCOL["sharedRepo"].get(name, name) == SOURCE]
TIMEOUT = 120


def overlay(source: Path, target: Path) -> None:
    for path in source.rglob("*"):
        if path.is_file() and "__pycache__" not in path.parts:
            destination = target / path.relative_to(source)
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, destination)


def oracle_passes(work: Path, case: Path) -> bool:
    result = subprocess.run([sys.executable, "-s", "-B", str(case / "oracle.py")], cwd=work, capture_output=True,
                            text=True, timeout=TIMEOUT)
    return result.returncode == 0


class PilotCasesTest(unittest.TestCase):
    def test_the_source_case_is_played(self):
        self.assertTrue(SELECTED, f"no case plays {SOURCE}")

    def test_protocol_cases_exist(self):
        for name in SELECTED:
            source = PROTOCOL["sharedRepo"].get(name, name)
            with self.subTest(case=name):
                self.assertTrue((CASES / name / "case.json").is_file())
                self.assertTrue((CASES / source / "repo").is_dir() and (HIDDEN / source / "oracle.py").is_file())
                self.assertFalse((CASES / source / "oracle.py").exists(), "an oracle in clear in the checkout")
                self.assertFalse((CASES / source / "reference").exists(), "a reference in clear in the checkout")

    def test_case_files_are_playable_by_every_arm(self):
        for name in SELECTED:
            spec = json.loads((CASES / name / "case.json").read_text())
            with self.subTest(case=name):
                for check in spec["checks"]:
                    self.assertTrue({"cell", "unchanged"} & check.keys(), check)
                for action in spec.get("runtimeActions", []):
                    self.assertTrue(1 <= action["beforeTurn"] <= len(spec["turns"]), action)

    def test_start_fails_and_reference_passes(self):
        for name in SELECTED:
            if name in PROTOCOL["sharedRepo"]:
                continue
            case = HIDDEN / name
            spec = json.loads((CASES / name / "case.json").read_text())
            kept = [c["unchanged"] for c in spec["checks"] if "unchanged" in c]
            with self.subTest(case=name), tempfile.TemporaryDirectory() as tmp:
                work = Path(tmp)
                overlay(CASES / name / "repo", work)
                self.assertFalse(oracle_passes(work, case), "the starting repository already passes")
                for file in kept:
                    self.assertTrue((work / file).is_file(), file)
                    self.assertFalse((case / "reference" / file).exists(), f"reference changes {file}")
                overlay(case / "reference", work)
                self.assertTrue(oracle_passes(work, case), "the reference fails its oracle")
            found = {m.name for m in (case / "mutants").glob("*")} if (case / "mutants").is_dir() else set()
            with self.subTest(case=name, mutants="announced"):
                self.assertEqual(found, MUTANTS.get(name, set()))
            for mutant in sorted((case / "mutants").glob("*")) if (case / "mutants").is_dir() else []:
                with self.subTest(case=name, mutant=mutant.name), tempfile.TemporaryDirectory() as tmp:
                    work = Path(tmp)
                    overlay(CASES / name / "repo", work)
                    overlay(case / "reference", work)
                    overlay(mutant, work)
                    self.assertFalse(oracle_passes(work, case), "a wrong answer passes the oracle")


if __name__ == "__main__":
    unittest.main()
