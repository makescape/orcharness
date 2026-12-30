"""Checks every memory case without a model, so a campaign never pays for a case that proves nothing.

For each `cases/<name>/`:
- the starting repository fails the hidden oracle;
- `reference/`, the answer the fact leads to, passes the visible tests and the oracle, and touches allowed files only;
- each `mutants/<m>/`, a plausible answer of who lacks the fact, passes the visible tests and fails the oracle;
- the fact is a note the harness accepts: one line, 1024 bytes at most;
- a hidden fact is in no file the agent sees: `giveaways` names the words that would tell it.

Run: python3 -B tools/bench/memory/test_cases.py
"""
import json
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


class MemoryCases(unittest.TestCase):
    def test_the_protocol_plays_every_case(self):
        self.assertEqual(sorted(PROTOCOL["cases"]), sorted(p.name for p in CASES.iterdir() if p.is_dir()))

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
