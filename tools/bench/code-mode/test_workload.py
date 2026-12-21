import json
from pathlib import Path
import tempfile
import unittest

from workload import check, expected, fixture, snapshot


class WorkloadTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        fixture(self.root)
        self.oracle = expected(self.root)

    def test_fixture_has_known_good_and_bad_local_links(self):
        self.assertEqual(len(snapshot(self.root)), 18)
        self.assertEqual(self.oracle["checked"], 54)
        self.assertEqual(self.oracle["broken"], [
            ["docs/agents/access/page-01.md", "missing-00.md"],
            ["docs/agents/access/page-04.md", "missing-01.md"],
            ["docs/agents/runtime/page-01.md", "missing-02.md"],
            ["docs/agents/runtime/page-04.md", "missing-03.md"],
            ["docs/agents/tools/page-01.md", "missing-04.md"],
            ["docs/agents/tools/page-04.md", "missing-05.md"],
        ])

    def test_oracle_accepts_permuted_pairs(self):
        output = dict(self.oracle, broken=list(reversed(self.oracle["broken"])))
        self.assertEqual(check("RESULT " + json.dumps(output), self.oracle), output)

    def test_oracle_rejects_wrong_duplicate_and_missing_results(self):
        answer = "RESULT " + json.dumps(self.oracle)
        for output in ("", f"{answer}\n{answer}", "RESULT {", "RESULT {}",
                       "RESULT " + json.dumps(dict(self.oracle, checked=53)),
                       "RESULT " + json.dumps(dict(self.oracle, broken=self.oracle["broken"] * 2))):
            with self.subTest(output=output), self.assertRaises(ValueError):
                check(output, self.oracle)

    def test_file_snapshot_catches_content_changes_and_new_files(self):
        original = snapshot(self.root)
        (self.root / "unexpected.md").write_text("new", encoding="utf-8")
        self.assertNotEqual(snapshot(self.root), original)
        (self.root / "unexpected.md").unlink()
        target = self.root / next(iter(original))
        target.write_text("modified", encoding="utf-8")
        self.assertNotEqual(snapshot(self.root), original)


if __name__ == "__main__":
    unittest.main()
