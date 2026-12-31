"""Checks every memory case without a model, so a campaign never pays for a case that proves nothing.

For each `cases/<name>/`:
- the starting repository fails the hidden oracle;
- `reference/`, the answer the fact leads to, passes the visible tests and the oracle, and touches allowed files only;
- each `mutants/<m>/`, a plausible answer of who lacks the fact, passes the visible tests and fails the oracle;
- the fact is a note the harness accepts: one line, 1024 bytes at most;
- a hidden fact is in no file the agent sees: `giveaways` names the words that would tell it.

The notes of the arm `full` (`full.json`) are ones the harness accepts, fill both of its bounds with any of the facts,
and speak of nothing a case is about.

Run: python3 -B tools/bench/memory/test_cases.py
"""
import json
import re
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "ladder"))
from test_cases import hidden_run, oracle_class, overlay, visible_pass  # noqa: E402

CASES = HERE / "cases"
PROTOCOL = json.loads((HERE / "protocol.json").read_text())
# UTF-8 bytes of the notes given at once (kernel/core/src/harness/memory/store.rs, `Scope::limit`), each counted as the
# line a session reads (block.rs, `cost`): its quotes escaped, and sixteen bytes around it.
BOUNDS = {"user": 2 * 1024, "project": 6 * 1024}
# What the cases are about: a note that has one of these could help a run, or contradict it.
SUBJECTS = r"""tax|invoice|\bround|\bcents?\b|migrat|\bsql\b|limit|generat|build|\btests?\b|unittest|\bsizes?\b|\bunits?\b
|customer|column|e-?mail|export|upload|convention|number|python""".replace("\n", "")


def line_bytes(note):
    return len(note.replace('"', '\\"').encode()) + 16


class MemoryCases(unittest.TestCase):
    def test_the_protocol_plays_every_case(self):
        self.assertEqual(sorted(PROTOCOL["cases"]), sorted(p.name for p in CASES.iterdir() if p.is_dir()))

    def test_a_full_memory_is_full_and_beside_the_point(self):
        notes = json.loads((HERE / "full.json").read_text())
        facts = [json.loads((CASES / name / "memory.json").read_text())["fact"] for name in PROTOCOL["cases"]]
        self.assertEqual(notes.keys(), BOUNDS.keys())
        every = notes["user"] + notes["project"]
        self.assertEqual(len(set(every)), len(every), "a note said twice is kept once")
        for note in every:
            self.assertTrue(note.isprintable() and note == note.strip() and len(note.encode()) <= 1024, note)
            self.assertIsNone(re.search(SUBJECTS, note, re.IGNORECASE), note)
        for scope, bound in BOUNDS.items():
            taken = sum(map(line_bytes, notes[scope]))
            for fact in map(line_bytes, facts) if scope == "user" else [0]:
                self.assertTrue(0.97 * bound <= taken + fact <= bound, f"{scope}: {taken} of {bound}")

    def test_a_new_file_of_tests_is_in_scope_unless_the_task_forbids_it(self):
        for name in PROTOCOL["cases"]:
            spec = json.loads((CASES / name / "case.json").read_text())
            allowed = next(c["onlyChanged"] for c in spec["checks"] if "onlyChanged" in c)
            forbidden = "no other file" in spec["turns"][0]
            self.assertEqual("test_*.py" in allowed, not forbidden, name)
            # The tests that were there stay as they are.
            kept = {c["unchanged"] for c in spec["checks"] if "unchanged" in c}
            self.assertLessEqual({p.name for p in (CASES / name / "repo").glob("test_*.py")}, kept, name)

    def test_every_case(self):
        for name in PROTOCOL["cases"]:
            with self.subTest(case=name):
                self.check(CASES / name)

    def check(self, case: Path) -> None:
        spec = json.loads((case / "case.json").read_text())
        memory = json.loads((case / "memory.json").read_text())
        fact = memory["fact"]
        self.assertTrue(fact.isprintable() and fact == fact.strip() and len(fact.encode()) <= 1024, fact)
        self.assertTrue(memory["firstSession"])
        seen = "\n".join([*spec["turns"], *(p.read_text() for p in (case / "repo").rglob("*") if p.is_file())]).lower()
        self.assertNotIn(fact.lower(), seen)
        self.assertEqual(memory["findable"], not memory.get("giveaways"), "a hidden fact names its giveaways")
        for word in memory.get("giveaways", []):
            self.assertNotIn(word, seen, f"{case.name}: the repository or the message tells the fact")
        self.assertFalse(list((case / "repo").rglob("AGENTS.md")), "the arm `rules` writes it")

        cls = oracle_class(spec)
        allowed = next(c["onlyChanged"] for c in spec["checks"] if "onlyChanged" in c)
        for check in spec["checks"]:
            if "unchanged" in check:
                self.assertTrue((case / "repo" / check["unchanged"]).is_file(), check["unchanged"])
        reference = case / "reference"
        touched = {str(p.relative_to(reference)) for p in reference.rglob("*") if p.is_file()}
        self.assertTrue(touched <= set(allowed), f"reference touches {touched}, allowed {allowed}")
        mutants = sorted(p for p in (case / "mutants").iterdir() if p.is_dir())
        self.assertTrue(mutants, "a case needs an answer of who lacks the fact")
        visible = any("unittest" in c.get("cell", "") and "subprocess" in c["cell"] for c in spec["checks"] if "cell" in c)
        for label, layer in [("start", None), ("reference", reference), *((m.name, m) for m in mutants)]:
            with tempfile.TemporaryDirectory() as tmp:
                work = Path(tmp) / "repo"
                shutil.copytree(case / "repo", work)
                if layer is not None:
                    overlay(layer, work)
                passed, output = hidden_run(work, case, cls)
                self.assertEqual(passed, label == "reference", f"{case.name}/{label}\n{output}")
                if visible and layer is not None:
                    self.assertTrue(visible_pass(work), f"{case.name}/{label} fails the visible tests")


if __name__ == "__main__":
    unittest.main()
