"""Grade committed content without a daemon, external inputs or provider usage."""
from collections import Counter
import contextlib
import io
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from mission_campaign import ARMS, MANUAL_REVISION, grade_checkpoint, main, preparation, report_measurements
from orchestration_campaign import HARBOR_PROTOCOL, PROTOCOL_PATH, git, make_repo
from orchestration_corpus import Case

CLI = [sys.executable, "-IB", str(Path(__file__).with_name("mission_campaign.py"))]


class MissionCampaignTests(unittest.TestCase):
    def test_prepares_all_three_arms_without_advertising_readiness(self):
        plan = preparation()
        self.assertEqual(preparation(), plan)
        self.assertEqual(plan["manualRevision"], MANUAL_REVISION)
        self.assertFalse(plan["modelRequested"])
        self.assertFalse(plan["liveReady"])
        self.assertEqual(plan["decidingContrast"], ["missions", "solo"])
        self.assertEqual({row["verdict"] for row in plan["providers"].values()}, {"NO_VERDICT"})
        corpus = json.loads(PROTOCOL_PATH.read_text())
        protocol = json.loads(HARBOR_PROTOCOL.read_text())
        counts = Counter((row["case"], row["repeat"], row["arm"]) for row in plan["assignments"])
        expected = {(Case(family, seed).id, repeat, arm): 1
                    for family in corpus["families"] for seed in corpus["seeds"]
                    for repeat in range(1, protocol["repeat"] + 1) for arm in ARMS}
        self.assertEqual(counts, expected)

    def test_grading_reads_only_the_exact_final_coordinator_commit(self):
        case = Case("late", 31)
        with tempfile.TemporaryDirectory() as temp:
            repo, base = make_repo(Path(temp) / "repo", case)
            for name, content in (case.parts() | case.discovery()).items():
                (repo / name).write_text(content)
            git(repo, "add", ".")
            git(repo, "-c", "user.name=Campaign", "-c", "user.email=campaign@example.invalid",
                "commit", "-qm", "Correct checkpoint", "--no-gpg-sign")
            commit = git(repo, "rev-parse", "HEAD").decode().strip()
            git(repo, "checkout", "--detach", base)
            (repo / "README.md").write_text("dirty project")
            before = git(repo, "status", "--porcelain")
            rows = [
                {"seq": 10, "kind": "turn.started", "task": "coordinator", "turn": 3, "payload": {}},
                {"seq": 11, "kind": "turn.finished", "task": "coordinator", "turn": 3,
                 "payload": {"checkpoint": commit}},
                {"seq": 12, "kind": "turn.finished", "task": "worker", "turn": 4,
                 "payload": {"checkpoint": commit}},
            ]
            self.assertTrue(grade_checkpoint(repo, rows, "coordinator", 3, case)["success"])
            for kind in ("turn.interrupted", "turn.failed", "turn.finished", "turn.started"):
                with self.subTest(kind=kind):
                    ambiguous = rows + [{"seq": 13, "kind": kind, "task": "coordinator", "turn": 3,
                                        "payload": {"checkpoint": commit}}]
                    self.assertFalse(grade_checkpoint(repo, ambiguous, "coordinator", 3, case)["success"])
            self.assertFalse(grade_checkpoint(repo, rows, "coordinator", 4, case)["success"])
            self.assertFalse(grade_checkpoint(repo, rows[:1], "coordinator", 3, case)["success"])
            rows.append({"seq": 13, "kind": "turn.started", "task": "coordinator", "turn": 4, "payload": {}})
            self.assertFalse(grade_checkpoint(repo, rows, "coordinator", 3, case)["success"])
            self.assertFalse(grade_checkpoint(repo, rows, "coordinator", 4, case)["success"])
            rows.append({"seq": 14, "kind": "turn.finished", "task": "coordinator", "turn": 4,
                         "payload": {"checkpoint": base}})
            wrong_tree = grade_checkpoint(repo, rows, "coordinator", 4, case)
            self.assertFalse(wrong_tree["success"])
            self.assertEqual(wrong_tree["diff"], {
                "missing": ["alpha.txt", "beta.txt", "compat.txt"],
                "unexpected": [], "different": [],
            })
            self.assertEqual(git(repo, "status", "--porcelain"), before)
            self.assertEqual(git(repo, "rev-parse", "HEAD").decode().strip(), base)

    def test_grade_cli_reads_the_durable_turn_and_ignores_a_standalone_checkpoint(self):
        case = Case("simple", 31)
        with tempfile.TemporaryDirectory() as temp:
            data = Path(temp)
            repo, base = make_repo(data / "repo", case)
            for name, content in case.parts().items():
                (repo / name).write_text(content)
            git(repo, "add", ".")
            git(repo, "-c", "user.name=Campaign", "-c", "user.email=campaign@example.invalid",
                "commit", "-qm", "Correct checkpoint", "--no-gpg-sign")
            commit = git(repo, "rev-parse", "HEAD").decode().strip()
            git(repo, "checkout", "--detach", base)
            command = CLI + [
                "--grade", str(data), "--repo", str(repo), "--coordinator", "coordinator",
                "--final-turn", "1", "--family", case.family, "--seed", str(case.seed),
            ]
            journal = data / "journal.sqlite3"
            with contextlib.closing(sqlite3.connect(journal)) as db:
                # The durable journal's events table and checkpoint field names.
                db.execute("""
                    CREATE TABLE events (seq INTEGER PRIMARY KEY AUTOINCREMENT, ts_ms INTEGER NOT NULL,
                                         task_id TEXT NOT NULL, turn INTEGER, kind TEXT NOT NULL, payload TEXT NOT NULL)
                """)
                db.executemany("INSERT INTO events VALUES (NULL, 0, 'coordinator', 1, ?, ?)", [
                    ("turn.started", "{}"),
                    ("checkpoint.created", json.dumps({"commit": commit})),
                ])
                db.commit()
                before = journal.read_bytes()
                failed = subprocess.run(command, capture_output=True, text=True)
                self.assertEqual(failed.returncode, 1, failed.stderr)
                self.assertFalse(json.loads(failed.stdout)["success"])
                self.assertEqual(journal.read_bytes(), before)
                db.execute("INSERT INTO events VALUES (NULL, 0, 'coordinator', 1, ?, ?)", (
                    "turn.finished", json.dumps({"checkpoint": commit}),
                ))
                db.commit()
                before = journal.read_bytes()
                passed = subprocess.run(command, capture_output=True, text=True)
                self.assertEqual(passed.returncode, 0, passed.stderr)
                self.assertEqual(json.loads(passed.stdout)["checkpoint"], commit)
            self.assertEqual(journal.read_bytes(), before)
            self.assertEqual(git(repo, "rev-parse", "HEAD").decode().strip(), base)

    def test_h3_uses_the_solo_contrast_and_leaves_incomplete_providers_unclassified(self):
        plan = preparation()
        measurements = [
            {"provider": "codex", **row, "valid": True, "usd": 1.0,
             "grade": {"case": row["case"], "success": row["arm"] != "solo", "checkpoint": "1" * 40}}
            for row in plan["assignments"]
        ]
        verdict = report_measurements(measurements)["providers"]
        self.assertEqual(verdict["codex"]["h3"]["conditionalOutcome"], "RE_ENABLE")
        self.assertEqual(verdict["codex"]["verdict"], "NO_VERDICT")
        self.assertEqual(verdict["codex"]["effect"]["delta"], 1.0)
        self.assertEqual(verdict["codex"]["manualComparison"]["delta"], 0.0)
        self.assertEqual(verdict["claude"]["verdict"], "NO_VERDICT")
        selected = next(row for row in measurements if row["arm"] == "missions")
        selected["usd"] = None
        verdict = report_measurements(measurements)["providers"]["codex"]
        self.assertEqual(verdict["verdict"], "NO_VERDICT")
        self.assertEqual(verdict["reason"], "cost was unmeasured")
        with self.assertRaisesRegex(ValueError, "duplicate measurement"):
            report_measurements([selected, selected])

    def test_analysis_refuses_a_receipt_from_a_different_registration(self):
        plan = preparation()
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "measurements.json"
            with patch("sys.argv", ["mission_campaign.py", "--report", str(path)]):
                path.write_text(json.dumps({"registrationDigest": "0" * 64, "measurements": []}))
                with self.assertRaisesRegex(ValueError, "exact matched registration"):
                    main()
                path.write_text(json.dumps({"registrationDigest": plan["registrationDigest"], "measurements": []}))
                with contextlib.redirect_stdout(io.StringIO()) as output:
                    self.assertEqual(main(), 0)
                providers = json.loads(output.getvalue())["providers"]
                self.assertEqual({row["verdict"] for row in providers.values()}, {"NO_VERDICT"})

    def test_registered_claims_alone_cannot_produce_a_mission_verdict(self):
        plan = preparation()
        receipts = [
            {"provider": "codex", **row, "valid": True, "usd": 1.0,
             "grade": {"case": row["case"], "success": row["arm"] != "solo", "checkpoint": "1" * 40}}
            for row in plan["assignments"]
        ]
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "measurements.json"
            path.write_text(json.dumps({
                "registrationDigest": plan["registrationDigest"], "measurements": receipts,
                "liveReady": True, "certified": True,
            }))
            output = subprocess.run(CLI + ["--report", str(path)], capture_output=True, text=True)
            self.assertEqual(output.returncode, 0, output.stderr)
        report = json.loads(output.stdout)
        self.assertEqual(report["registrationDigest"], plan["registrationDigest"])
        providers = report["providers"]
        self.assertEqual(providers["codex"]["verdict"], "NO_VERDICT")
        self.assertIn("certif", providers["codex"]["reason"])
        self.assertEqual(providers["codex"]["h3"]["conditionalOutcome"], "RE_ENABLE")
