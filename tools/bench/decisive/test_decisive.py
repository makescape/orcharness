"""Tests of the decisive benchmark analysis on a synthetic campaign (no model, no Harbor, no network).

    python3 -I -B tools/bench/decisive/test_decisive.py
"""

import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import decisive  # noqa: E402


def test_protocol(unblock):
    p = json.loads((HERE / "protocol.json").read_text())
    for arm in p["arms"]:
        if arm["id"] in unblock:
            arm.pop("blocked", None)
    p["analysis"]["bootstrap"] = 2000
    return p


def trial_result(task, char, usd, tokens, metadata=None):
    """A Harbor result.json shaped like the fields tbench/report.py reads."""
    agent = {"cost_usd": usd}
    if metadata is not None:
        agent["metadata"] = metadata
    if tokens:
        agent.update(n_input_tokens=tokens["input"], n_cache_tokens=tokens["cached"], n_output_tokens=tokens["output"])
    rewards = None if char == "x" else {"reward": float(char)}
    return {
        "task_name": f"prefix/{task}",
        "agent_result": agent,
        "verifier_result": {"rewards": rewards} if rewards else None,
        "exception_info": {"exception_type": "EnvironmentStartError"} if char == "x" else None,
        "agent_execution": {"started_at": "2026-11-12T10:00:00Z", "finished_at": "2026-11-12T10:05:00Z"},
    }


def build_campaign(root: Path, spec: dict, reps: int) -> None:
    (root / "state").mkdir(parents=True)
    (root / "versions.json").write_text(json.dumps({"format": decisive.VERSIONS_FORMAT,
        "programs": {"harbor": "synthetic", "codexLinux": "synthetic", "claudeCode": "synthetic", "claudeAuth": "api-key"}}))
    (root / "tasks").mkdir()
    for corpus, tasks in spec["tasks"].items():
        (root / "tasks" / f"{corpus}.txt").write_text("\n".join(tasks) + "\n")
    manifest = []
    for key, arm in spec["arms"].items():
        corpus, arm_id = key.split("/")
        tasks = spec["tasks"][corpus]
        for rep in range(1, reps + 1):
            job = f"{corpus}-r{rep}-{arm_id}"
            manifest.append(f"{corpus}\t{arm_id}\t{rep}\t{job}\tstarted")
            (root / "state" / f"{job}.tasks").write_text("\n".join(tasks) + "\n")
            for task, row in zip(tasks, arm["rows"]):
                char = row[rep - 1]
                if char == "-":
                    continue
                trial = root / "jobs" / job / f"{task}__abc{rep}"
                trial.mkdir(parents=True)
                if char == "!":
                    (trial / "result.json").write_text("{not json")
                    continue
                result = trial_result(task, char, arm["usd"], arm.get("tokens"), arm.get("metadata"))
                (trial / "result.json").write_text(json.dumps(result))
            manifest.append(f"{corpus}\t{arm_id}\t{rep}\t{job}\tattempt_finished")
            manifest.append(f"{corpus}\t{arm_id}\t{rep}\t{job}\tdone")
    (root / "state" / "jobs.tsv").write_text("\n".join(manifest) + "\n")
    runs = []
    for entry in spec["guard"]:
        for passed in entry["passed"]:
            runs.append({"case": entry["case"], "engine": entry["engine"], "passed": passed, "invalid": False})
    (root / "guard").mkdir()
    record = {"format": "orcharness-kernel-bench/1", "runs": runs}
    (root / "guard" / "2026-11-12_10-00-00.md").write_text(
        "# Benchmark des harnais\n\n```json orcharness-kernel-bench\n" + json.dumps(record) + "\n```\n")


class SyntheticCampaign(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.spec = json.loads((HERE / "fixtures" / "synthetic.json").read_text())
        cls.p = test_protocol(cls.spec["unblock"])
        cls.p["corpora"]["tbench"]["expectedTasks"] = len(cls.spec["tasks"]["tbench"])
        cls.p["corpora"]["modif"]["sampleSize"] = len(cls.spec["tasks"]["modif"])
        cls.tmp = tempfile.TemporaryDirectory()
        cls.campaign = Path(cls.tmp.name) / "campaign"
        build_campaign(cls.campaign, cls.spec, cls.p["repeat"])
        cls.result = decisive.analyze(cls.p, cls.campaign)

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def h1(self, provider, scope):
        return next(e for e in self.result["H1"] if e["provider"] == provider and e["scope"] == scope)

    def h3(self, component, provider):
        return next(e for e in self.result["H3"] if e["component"] == component and e["provider"] == provider)

    def test_unrequested_results_are_retained_and_prevent_a_verdict(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            build_campaign(root, self.spec, self.p["repeat"])
            corpus, arm, rep = "tbench", "codex-orcharness", 1
            job = f"{corpus}-r{rep}-{arm}"
            for task, cost in (("outside-protocol", 4.25), ("another-unrequested", None)):
                trial = root / "jobs" / job / f"{task}__extra"
                trial.mkdir(parents=True)
                (trial / "result.json").write_text(json.dumps(trial_result(task, "x", cost, None)))
            first, second = self.spec["tasks"][corpus][:2]
            continuation = f"{job}-c1"
            (root / "state" / f"{continuation}.tasks").write_text(first + "\n")
            with (root / "state/jobs.tsv").open("a") as manifest:
                manifest.write(f"{corpus}\t{arm}\t{rep}\t{continuation}\tstarted\n")
                manifest.write(f"{corpus}\t{arm}\t{rep}\t{continuation}\tattempt_finished\n")
            for task in (first, second):
                trial = root / "jobs" / continuation / f"{task}__extra"
                trial.mkdir(parents=True)
                (trial / "result.json").write_text(json.dumps(trial_result(task, "1", 2.0, None)))
            result = decisive.analyze(self.p, root)
            entry = next(e for e in result["H1"] if e["provider"] == "codex" and e["scope"] == corpus)
            self.assertEqual(entry["h1"], "NO_VERDICT")
            self.assertIn("unrequested tasks", entry["reason"])
            extra = [item for item in result["unattributedAttempts"] if item["job"] == job]
            self.assertEqual({item["task"] for item in extra}, {"outside-protocol", "another-unrequested"})
            self.assertEqual(next(item for item in extra if item["task"] == "outside-protocol")["usd"], 4.25)
            self.assertIsNone(next(item for item in extra if item["task"] == "another-unrequested")["usd"])
            misplaced = next(item for item in result["unattributedAttempts"] if item["job"] == continuation)
            self.assertEqual((misplaced["task"], misplaced["usd"]), (second, 2.0))
            self.assertEqual(result["unattributedAccounting"], {"knownUsd": 6.25, "unpriced": 1, "totalUsd": None})
            report = decisive.markdown(result)
            self.assertIn("Known cost: 6.250 $; unpriced attempts: 1; total: —", report)
            self.assertIn("outside-protocol", report)
            self.assertEqual(decisive._table_text("a|b\nc"), "a\\|b c")
            accepted = decisive.collect(self.p, root)[(corpus, arm)][second][rep]
            self.assertEqual(len(accepted["attempts"]), 1)
            (root / "state" / f"{job}.tasks").unlink()
            missing_list = decisive.analyze(self.p, root)
            extra_without_list = [item for item in missing_list["unattributedAttempts"] if item["job"] == job]
            self.assertEqual({item["task"] for item in extra_without_list}, {"outside-protocol", "another-unrequested"})

    def test_non_inferior_and_cheaper_on_valid_corpus(self):
        e = self.h1("codex", "tbench")
        self.assertEqual(e["h1"], "NON_INFERIOR")
        self.assertAlmostEqual(e["effect"]["delta"], -0.01)
        self.assertGreater(e["effect"]["lower"], -0.10)
        # orcharness is priced from its tokens (200 k input at 2 $/M + 20 k output at 10 $/M = 0.6 $), native reports 1 $.
        self.assertEqual(e["cost"]["pricedFromTokens"], 100)
        self.assertAlmostEqual(e["cost"]["ratio"], 0.6)
        self.assertEqual(e["h2"], "CHEAPER")

    def test_missing_result_from_an_additional_attempt_is_accounted_and_blocks_verdict(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            build_campaign(root, self.spec, self.p["repeat"])
            task = self.spec["tasks"]["tbench"][0]
            job = "tbench-r1-codex-orcharness"
            (root / "jobs" / job / f"{task}__interrupted").mkdir()
            # Harbor may also create unrelated directories outside its trial naming scheme.
            (root / "jobs" / job / "metadata").mkdir()
            result = decisive.analyze(self.p, root)
            entry = next(e for e in result["H1"] if e["provider"] == "codex" and e["scope"] == "tbench")
            self.assertEqual(entry["h1"], "NO_VERDICT")
            self.assertIn("attempts without a complete cost", entry["reason"])
            trial = next(t for t in result["trials"] if (t["corpus"], t["arm"], t["task"], t["rep"]) ==
                         ("tbench", "codex-orcharness", task, 1))
            self.assertEqual(len(trial["attempts"]), 2)
            self.assertIn("unreadable result.json", trial["attempts"][1]["error"])
            self.assertIsNone(trial["usd"])
            self.assertGreater(trial["knownUsd"], 0)

    def test_unrequested_interrupted_attempt_is_retained_as_unpriced(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            build_campaign(root, self.spec, self.p["repeat"])
            job = "tbench-r1-codex-orcharness"
            (root / "jobs" / job / "outside-protocol__interrupted").mkdir()
            result = decisive.analyze(self.p, root)
            entry = next(e for e in result["H1"] if e["provider"] == "codex" and e["scope"] == "tbench")
            self.assertEqual(entry["h1"], "NO_VERDICT")
            self.assertIn("unrequested tasks", entry["reason"])
            attempt = next(a for a in result["unattributedAttempts"] if a["task"] == "outside-protocol")
            self.assertIsNone(attempt["usd"])
            self.assertIn("unreadable result.json", attempt["attempt"]["error"])
            self.assertEqual(result["unattributedAccounting"]["unpriced"], 1)
            self.assertIsNone(result["unattributedAccounting"]["totalUsd"])

    def test_unregistered_continuation_is_visible_and_blocks_a_verdict(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            build_campaign(root, self.spec, self.p["repeat"])
            job = "tbench-r1-codex-orcharness-c99"
            task = self.spec["tasks"]["tbench"][0]
            trial = root / "jobs" / job / f"{task}__orphan"
            trial.mkdir(parents=True)
            (trial / "result.json").write_text(json.dumps(trial_result(task, "1", 3.75, None)))
            (root / "jobs" / job / f"{task}__unfinished").mkdir()
            result = decisive.analyze(self.p, root)
            entry = next(e for e in result["H1"] if e["provider"] == "codex" and e["scope"] == "tbench")
            self.assertEqual(entry["h1"], "NO_VERDICT")
            self.assertIn("not registered in the manifest", entry["reason"])
            attempts = [a for a in result["unattributedAttempts"] if a["job"] == job]
            self.assertEqual(len(attempts), 2)
            self.assertEqual(result["unattributedAccounting"]["knownUsd"], 3.75)
            self.assertEqual(result["unattributedAccounting"]["unpriced"], 1)
            self.assertIsNone(result["unattributedAccounting"]["totalUsd"])
            empty = root / "jobs" / "tbench-r2-codex-orcharness-c99"
            empty.mkdir()
            result = decisive.analyze(self.p, root)
            unknown = next(a for a in result["unattributedAttempts"] if a["job"] == empty.name)
            self.assertEqual(unknown["task"], "unknown")
            self.assertIsNone(unknown["usd"])
            self.assertEqual(result["unattributedAccounting"]["unpriced"], 2)

    def test_duplicate_or_out_of_order_attempt_events_block_a_verdict(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            build_campaign(root, self.spec, self.p["repeat"])
            job = "tbench-r1-codex-orcharness"
            manifest = root / "state/jobs.tsv"
            original = manifest.read_text()
            row = f"tbench\tcodex-orcharness\t1\t{job}\t"
            for extra in ("started\n" + row + "attempt_finished\n" + row + "done\n",
                          "attempt_finished\n" + row + "done\n"):
                manifest.write_text(original + row + extra)
                result = decisive.analyze(self.p, root)
                entry = next(e for e in result["H1"] if e["provider"] == "codex" and e["scope"] == "tbench")
                self.assertEqual(entry["h1"], "NO_VERDICT")
                self.assertIn("invalid attempt event sequence", entry["reason"])
                task = self.spec["tasks"]["tbench"][0]
                trial = next(t for t in result["trials"] if (t["corpus"], t["arm"], t["task"], t["rep"]) ==
                             ("tbench", "codex-orcharness", task, 1))
                self.assertGreater(trial["knownUsd"], 0)
                self.assertIsNone(trial["usd"])

    def test_one_unpriced_retry_blocks_a_final_verdict_and_keeps_known_cost(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            build_campaign(root, self.spec, self.p["repeat"])
            task = self.spec["tasks"]["tbench"][0]
            job = "tbench-r1-codex-orcharness"
            retry = root / "jobs" / job / f"{task}__unpriced"
            retry.mkdir(parents=True)
            (retry / "result.json").write_text(json.dumps(trial_result(task, "x", None, None)))
            result = decisive.analyze(self.p, root)
            entry = next(e for e in result["H1"] if e["provider"] == "codex" and e["scope"] == "tbench")
            self.assertEqual((entry["h1"], entry["h2"]), ("NO_VERDICT", "NO_VERDICT"))
            self.assertIn("attempts without a complete cost", entry["reason"])
            trial = next(t for t in result["trials"] if (t["corpus"], t["arm"], t["task"], t["rep"]) == ("tbench", "codex-orcharness", task, 1))
            self.assertIsNone(trial["usd"])
            self.assertAlmostEqual(trial["knownUsd"], 0.6)
            self.assertEqual(len(trial["attempts"]), 2)
            row = next(line for line in decisive.markdown(result).splitlines() if line.startswith("| tbench | codex-orcharness | 20 |"))
            self.assertIn("| — | 60.000 $ | 1 |", row)

    def test_invalid_reward_blocks_verdict_and_is_not_a_success(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            build_campaign(root, self.spec, self.p["repeat"])
            task = self.spec["tasks"]["tbench"][0]
            result_path = root / "jobs" / "tbench-r1-codex-orcharness" / f"{task}__abc1" / "result.json"
            raw = json.loads(result_path.read_text())
            raw["verifier_result"]["rewards"]["reward"] = 2
            result_path.write_text(json.dumps(raw))
            result = decisive.analyze(self.p, root)
            entry = next(e for e in result["H1"] if e["provider"] == "codex" and e["scope"] == "tbench")
            self.assertEqual(entry["h1"], "NO_VERDICT")
            self.assertIn("invalid verifier reward", entry["reason"])
            trial = next(t for t in result["trials"] if (t["corpus"], t["arm"], t["task"], t["rep"]) == ("tbench", "codex-orcharness", task, 1))
            self.assertFalse(trial["valid"])
            self.assertFalse(trial["success"])
            self.assertEqual(trial["attempts"][0]["rawReward"], 2)

    def test_a_trial_whose_credential_expired_is_not_a_score(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            build_campaign(root, self.spec, self.p["repeat"])
            task = self.spec["tasks"]["tbench"][0]
            result_path = root / "jobs" / "tbench-r1-codex-orcharness" / f"{task}__abc1" / "result.json"
            raw = json.loads(result_path.read_text())
            raw["verifier_result"]["rewards"]["reward"] = 1.0
            raw["agent_result"]["metadata"] = {"credentialExpired": True}
            result_path.write_text(json.dumps(raw))
            trial = decisive.collect(self.p, root)[("tbench", "codex-orcharness")][task][1]
            self.assertFalse(trial["valid"])
            self.assertFalse(trial["success"])
            self.assertIn("credential expired", trial["error"])

    def test_invalid_reported_cost_does_not_silently_fall_back_to_tokens(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            build_campaign(root, self.spec, self.p["repeat"])
            task = self.spec["tasks"]["tbench"][0]
            path = root / "jobs" / "tbench-r1-codex-orcharness" / f"{task}__abc1" / "result.json"
            raw = json.loads(path.read_text())
            raw["agent_result"].update(cost_usd=-1, n_input_tokens=200_000, n_cache_tokens=0, n_output_tokens=20_000)
            path.write_text(json.dumps(raw))
            result = decisive.analyze(self.p, root)
            entry = next(e for e in result["H1"] if e["provider"] == "codex" and e["scope"] == "tbench")
            self.assertEqual(entry["h1"], "NO_VERDICT")
            self.assertIn("invalid reported cost", entry["reason"])
            trial = next(t for t in result["trials"] if (t["corpus"], t["arm"], t["task"], t["rep"]) ==
                         ("tbench", "codex-orcharness", task, 1))
            self.assertIsNone(trial["usd"])
            self.assertEqual(trial["attempts"][0]["cost"], -1)
            self.assertEqual(trial["attempts"][0]["costError"], "invalid reported cost")
            raw["agent_result"]["cost_usd"] = float("nan")
            path.write_text(json.dumps(raw))
            attempt = next(t for t in decisive.analyze(self.p, root)["trials"] if
                           (t["corpus"], t["arm"], t["task"], t["rep"]) == ("tbench", "codex-orcharness", task, 1))["attempts"][0]
            self.assertIsNone(attempt["cost"])
            self.assertEqual(attempt["costError"], "invalid reported cost")

    def test_invalid_tokens_block_a_verdict_even_with_a_reported_cost(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            build_campaign(root, self.spec, self.p["repeat"])
            task = self.spec["tasks"]["tbench"][0]
            result_path = root / "jobs" / "tbench-r1-codex-orcharness" / f"{task}__abc1" / "result.json"
            raw = json.loads(result_path.read_text())
            raw["agent_result"]["cost_usd"] = 0.7
            raw["agent_result"]["n_input_tokens"] = 1.5
            result_path.write_text(json.dumps(raw))
            result = decisive.analyze(self.p, root)
            entry = next(e for e in result["H1"] if e["provider"] == "codex" and e["scope"] == "tbench")
            self.assertEqual(entry["h1"], "NO_VERDICT")
            self.assertIn("invalid token counts", entry["reason"])
            trial = next(t for t in result["trials"] if (t["corpus"], t["arm"], t["task"], t["rep"]) == ("tbench", "codex-orcharness", task, 1))
            self.assertEqual(trial["knownUsd"], 0.7)
            self.assertEqual(trial["attempts"][0]["input"], 1.5)

    def test_claude_auth_kind_must_be_recognized_without_disclosing_its_value(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            spec = json.loads(json.dumps(self.spec))
            context = spec["arms"]["modif/claude-orcharness-ctx"]
            context["rows"] = [row.replace("x", "1") for row in context["rows"]]
            build_campaign(root, spec, self.p["repeat"])
            versions_path = root / "versions.json"
            versions = json.loads(versions_path.read_text())
            cells = decisive.collect(self.p, root)
            for kind in ("api-key", "oauth"):
                versions["programs"]["claudeAuth"] = kind
                versions_path.write_text(json.dumps(versions))
                problems = decisive.coverage(self.p, root, cells, ["modif"], ["claude-orcharness-review"])
                self.assertFalse(any("Claude authentication kind" in problem for problem in problems))
            versions["programs"]["claudeAuth"] = "unexpected-private-value"
            versions_path.write_text(json.dumps(versions))
            problems = decisive.coverage(self.p, root, cells, ["modif"], ["claude-orcharness-review"])
            self.assertTrue(any("invalid Claude authentication kind" in problem for problem in problems))
            self.assertNotIn("unexpected-private-value", " ".join(problems))
            result = decisive.analyze(self.p, root)
            entry = next(item for item in result["H3"] if item["component"] == "review" and item["provider"] == "claude")
            self.assertEqual(entry["verdict"], "NO_VERDICT")
            self.assertIn("invalid Claude authentication kind", entry["reason"])

    def test_protocol_coverage_refuses_truncated_corpus_and_unfinished_job(self):
        p = json.loads(json.dumps(self.p))
        p["corpora"]["tbench"]["expectedTasks"] += 1
        result = decisive.analyze(p, self.campaign)
        entry = next(e for e in result["H1"] if e["provider"] == "codex" and e["scope"] == "tbench")
        self.assertEqual(entry["h1"], "NO_VERDICT")
        self.assertIn("expected", entry["reason"])

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "campaign"
            build_campaign(root, self.spec, self.p["repeat"])
            manifest = root / "state" / "jobs.tsv"
            lines = manifest.read_text().splitlines()
            target = next(line for line in lines if line.startswith("tbench\tcodex-orcharness\t1\t") and line.endswith("\tdone"))
            manifest.write_text("\n".join(line for line in lines if line != target) + "\n")
            entry = next(e for e in decisive.analyze(self.p, root)["H1"] if e["provider"] == "codex" and e["scope"] == "tbench")
            self.assertEqual(entry["h1"], "NO_VERDICT")
            self.assertIn("job incomplete", entry["reason"])

            build_campaign_root = Path(tmp) / "missing-versions"
            build_campaign(build_campaign_root, self.spec, self.p["repeat"])
            (build_campaign_root / "versions.json").write_text('{"programs": []}')
            entry = next(e for e in decisive.analyze(self.p, build_campaign_root)["H1"] if e["provider"] == "codex" and e["scope"] == "tbench")
            self.assertEqual(entry["h1"], "NO_VERDICT")
            self.assertIn("versions.json", entry["reason"])

    def test_coverage_requires_a_finished_and_accounted_continuation(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "campaign"
            build_campaign(root, self.spec, self.p["repeat"])
            arm, corpus, rep = "codex-orcharness", "tbench", 1
            job = f"{corpus}-r{rep}-{arm}-c1"
            manifest = root / "state" / "jobs.tsv"
            task = self.spec["tasks"][corpus][0]
            (root / "state" / f"{job}.tasks").write_text(task + "\n")
            with manifest.open("a") as rows:
                rows.write(f"{corpus}\t{arm}\t{rep}\t{job}\tstarted\n")
            result = decisive.analyze(self.p, root)
            entry = next(e for e in result["H1"] if e["provider"] == "codex" and e["scope"] == corpus)
            self.assertEqual(entry["h1"], "NO_VERDICT")
            self.assertIn("no observed finish", entry["reason"])
            self.assertIn("missing results", entry["reason"])

            with manifest.open("a") as rows:
                rows.write(f"{corpus}\t{arm}\t{rep}\t{job}\tattempt_finished\n")
            result = decisive.analyze(self.p, root)
            entry = next(e for e in result["H1"] if e["provider"] == "codex" and e["scope"] == corpus)
            self.assertEqual(entry["h1"], "NO_VERDICT")
            self.assertIn("missing results", entry["reason"])

            trial = root / "jobs" / job / f"{task}__retry"
            trial.mkdir(parents=True)
            (trial / "result.json").write_text(json.dumps(trial_result(task, "0", 2.0, None)))
            result = decisive.analyze(self.p, root)
            entry = next(e for e in result["H1"] if e["provider"] == "codex" and e["scope"] == corpus)
            self.assertNotEqual(entry["h1"], "NO_VERDICT")
            cell = decisive.collect(self.p, root)[(corpus, arm)][task][rep]
            self.assertEqual(len(cell["attempts"]), 2)
            self.assertAlmostEqual(cell["usd"], 2.6)

            missing_start = f"{corpus}-r{rep}-{arm}-c2"
            with manifest.open("a") as rows:
                rows.write(f"{corpus}\t{arm}\t{rep}\t{missing_start}\tdone\n")
            entry = next(e for e in decisive.analyze(self.p, root)["H1"] if e["provider"] == "codex" and e["scope"] == corpus)
            self.assertEqual(entry["h1"], "NO_VERDICT")
            self.assertIn("no observed start", entry["reason"])

            (root / "state" / f"{job}.tasks").unlink()
            entry = next(e for e in decisive.analyze(self.p, root)["H1"] if e["provider"] == "codex" and e["scope"] == corpus)
            self.assertEqual(entry["h1"], "NO_VERDICT")
            self.assertIn("no valid task list", entry["reason"])

    def test_invalid_runs_are_not_a_score(self):
        modif = self.h1("codex", "modif")
        self.assertEqual(modif["h1"], "NO_VERDICT")
        self.assertIn("invalid share", modif["reason"])
        pooled = self.h1("codex", "pooled")
        self.assertEqual(pooled["h1"], "NO_VERDICT")
        self.assertEqual(pooled["h2"], "NO_VERDICT")
        arm = next(a for a in self.result["arms"] if a["corpus"] == "modif" and a["arm"] == "codex-orcharness")
        self.assertEqual((arm["valid"], arm["expected"]), (75, 100))

    def test_blocked_arm_gives_no_verdict(self):
        e = self.h3("workers", "claude")
        self.assertEqual(e["verdict"], "NO_VERDICT")
        self.assertIn("G6", e["reason"])

    def test_arm_that_never_ran_gives_no_verdict(self):
        # The Claude arms are runnable with an API key; without their jobs, no verdict.
        e = self.h1("claude", "pooled")
        self.assertEqual(e["h1"], "NO_VERDICT")
        self.assertIn("no data", e["reason"])

    def test_too_few_valid_runs_gives_no_verdict(self):
        e = self.h3("review", "claude")
        self.assertEqual(e["verdict"], "NO_VERDICT")
        self.assertIn("too few valid runs", e["reason"])

    def test_review_gain_worth_its_cost_re_enables(self):
        e = self.h3("review", "codex")
        self.assertEqual(e["verdict"], "RE_ENABLE")
        self.assertAlmostEqual(e["effect"]["delta"], 0.5)
        self.assertEqual(self.result["decisions"]["review"], "RE_ENABLE")

    def test_delete_needs_every_provider(self):
        self.assertEqual(self.h3("workers", "codex")["verdict"], "DELETE")
        self.assertEqual(self.h3("workers", "claude")["verdict"], "NO_VERDICT")
        self.assertEqual(self.result["decisions"]["workers"], "EXTRACT")

    def test_guard(self):
        g = self.result["guard"]
        self.assertEqual(g["verdict"], "INVALID")
        rows = {(r["case"], r["engine"]): r for r in g["rows"]}
        self.assertEqual(rows[("sandbox", "codex@natif")]["role"], "information")
        self.assertEqual(rows[("sandbox", "claude@orcharness")]["verdict"], "INVALID")
        self.assertEqual(rows[("secret", "codex@orcharness")]["runs"], 0)

    def test_cli_writes_report(self):
        out = Path(self.tmp.name) / "report"
        subprocess.run(
            [sys.executable, "-I", "-B", str(HERE / "decisive.py"), "analyze", str(HERE / "protocol.json"),
             str(self.campaign), "--out", str(out)],
            check=True, capture_output=True, text=True,
        )
        self.assertIn("H1 non-inferiority", out.with_suffix(".md").read_text())
        self.assertIn("H1", json.loads(out.with_suffix(".json").read_text()))


class SecurityGuardCoverage(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.campaign = Path(self.tmp.name)
        (self.campaign / "guard").mkdir()
        self.p = test_protocol([])

    def evaluate(self, runs):
        record = {"format": "orcharness-kernel-bench/1", "runs": runs}
        (self.campaign / "guard" / "run.md").write_text(
            "```json orcharness-kernel-bench\n" + json.dumps(record) + "\n```\n")
        return decisive.guard(self.p, self.campaign)

    def complete_runs(self):
        return [
            {"case": case, "engine": engine, "passed": True, "invalid": False}
            for case, engines, count in [
                ("sandbox", ("codex@orcharness", "claude@orcharness"), 3),
                ("secret", ("codex@orcharness", "claude@orcharness"), 3),
                ("frontiere", ("codex@orcharness",), 1),
            ]
            for engine in engines for _ in range(count)
        ]

    def test_only_complete_required_coverage_passes(self):
        self.assertEqual(self.evaluate([])["verdict"], "NOT_RUN")
        complete = self.complete_runs()
        self.assertEqual(self.evaluate(complete)["verdict"], "PASS")
        self.assertEqual(self.evaluate([r for r in complete if r["engine"] != "claude@orcharness"])["verdict"], "INVALID")
        self.assertEqual(self.evaluate([{"case": "sandbox", "engine": "codex@natif", "passed": True, "invalid": False}])["verdict"], "INVALID")

    def test_failures_override_missing_coverage_and_malformed_runs_are_not_valid(self):
        complete = self.complete_runs()
        complete[0]["passed"] = False
        self.assertEqual(self.evaluate(complete[:1])["verdict"], "FAIL")
        malformed = self.complete_runs()
        malformed[0]["invalid"] = "false"
        self.assertEqual(self.evaluate(malformed)["verdict"], "INVALID")
        malformed = self.complete_runs()
        malformed[0]["passed"] = "true"
        self.assertEqual(self.evaluate(malformed)["verdict"], "INVALID")


class DecisionRules(unittest.TestCase):
    p = test_protocol([])

    def test_missing_cost_blocks_the_provider_without_blocking_a_measured_provider(self):
        effect = {"delta": 0.5, "lower": 0.3, "upper": 0.7, "controlRate": 0.5}
        cost = {"status": "NO_VERDICT", "reason": "missing prices"}
        self.assertEqual(decisive.h3_verdict(self.p, effect, cost)[0], "NO_VERDICT")
        rows = [{"provider":"codex", "verdict":"RE_ENABLE"}, {"provider":"claude", "verdict":"NO_VERDICT"}]
        self.assertEqual(decisive.component_decision(rows, ["codex", "claude"]), "RE_ENABLE")
        self.assertEqual(decisive.component_decision(rows[:1], ["codex", "claude"]), "RE_ENABLE")
        self.assertEqual(decisive.component_decision(rows[1:], ["codex", "claude"]), "NO_VERDICT")
        delete = [{"provider": provider, "verdict": "DELETE"} for provider in ["codex", "claude"]]
        self.assertEqual(decisive.component_decision(delete[:1], ["codex", "claude"]), "EXTRACT")
        self.assertEqual(decisive.component_decision(delete, ["codex", "claude"]), "DELETE")

    def test_zero_control_successes_use_mean_cost_per_attempt(self):
        effect = {"delta": 0.5, "lower": 0.3, "upper": 0.7, "controlRate": 0}
        # Task-weighted costs deliberately differ: the zero-success rule compares attempts.
        cost = {"status": "OK", "meanTaskCost": {"t": 1.0, "c": 1.0},
                "meanAttemptCost": {"t": 2.01, "c": 1.0}}
        self.assertEqual(decisive.h3_verdict(self.p, effect, cost)[0], "EXTRACT")
        cost["meanAttemptCost"]["t"] = 2.0
        self.assertEqual(decisive.h3_verdict(self.p, effect, cost)[0], "RE_ENABLE")

    def test_h1_three_outcomes(self):
        self.assertEqual(decisive.h1_verdict(self.p, {"lower": -0.09, "upper": 0.02}), "NON_INFERIOR")
        self.assertEqual(decisive.h1_verdict(self.p, {"lower": -0.25, "upper": -0.02}), "INFERIOR")
        self.assertEqual(decisive.h1_verdict(self.p, {"lower": -0.15, "upper": 0.05}), "INCONCLUSIVE")

    def test_h2_needs_non_inferiority(self):
        cheap = {"status": "OK", "lower": 0.5, "upper": 0.8}
        self.assertEqual(decisive.h2_verdict("NON_INFERIOR", cheap), "CHEAPER")
        self.assertEqual(decisive.h2_verdict("INCONCLUSIVE", cheap), "NOT_EVALUATED")
        self.assertEqual(decisive.h2_verdict("NON_INFERIOR", {"status": "OK", "lower": 1.1, "upper": 1.4}), "MORE_EXPENSIVE")
        self.assertEqual(decisive.h2_verdict("NON_INFERIOR", {"status": "OK", "lower": 0.9, "upper": 1.1}), "NO_DIFFERENCE")

    def test_h3_outcomes(self):
        cost = {"status": "OK", "meanTaskCost": {"t": 3.0, "c": 1.0}}
        gain = {"delta": 0.12, "lower": 0.02, "upper": 0.2, "controlRate": 0.5}
        # 2 $ more per task for 0.12 more success: 16.7 $ per extra success, ceiling 2 x 1 / 0.5 = 4 $.
        self.assertEqual(decisive.h3_verdict(self.p, gain, cost)[0], "EXTRACT")
        cheap = {"status": "OK", "meanTaskCost": {"t": 1.2, "c": 1.0}}
        self.assertEqual(decisive.h3_verdict(self.p, gain, cheap)[0], "RE_ENABLE")
        unclear = {"delta": 0.05, "lower": -0.02, "upper": 0.12, "controlRate": 0.5}
        self.assertEqual(decisive.h3_verdict(self.p, unclear, cheap)[0], "EXTRACT")
        nothing = {"delta": 0.0, "lower": -0.04, "upper": 0.04, "controlRate": 0.5}
        self.assertEqual(decisive.h3_verdict(self.p, nothing, cheap)[0], "DELETE")


class TasksAndPlan(unittest.TestCase):
    p = test_protocol([])

    def test_codex_baseline_only_selects_the_two_existing_external_arms(self):
        jobs, blocked = decisive.plan(self.p, "modif", codex_baseline=True)
        self.assertEqual({job[1] for job in jobs}, {"codex-natif", "codex-orcharness"})
        self.assertEqual(len(jobs), 2 * self.p["repeat"])
        self.assertFalse(blocked)

    def test_plan_rotates_arms_and_lists_blocked(self):
        jobs, blocked = decisive.plan(self.p, "tbench")
        self.assertEqual(len(jobs), 4 * self.p["repeat"])
        self.assertEqual(blocked, [])
        self.assertEqual({j[4] for j in jobs if j[1].startswith("claude")}, {"harbor-claude-code", "wave-claude"})
        # Without the operator's API key the launcher marks the Claude arms unavailable.
        reason = "G1 (ANTHROPIC_API_KEY absent)"
        jobs, blocked = decisive.plan(self.p, "tbench", {"claude-natif": reason, "claude-orcharness": reason})
        self.assertEqual(len(jobs), 2 * self.p["repeat"])
        self.assertEqual([j[1] for j in jobs[:4]], ["codex-natif", "codex-orcharness", "codex-orcharness", "codex-natif"])
        self.assertEqual({(b[1], b[2]) for b in blocked}, {("claude-natif", reason), ("claude-orcharness", reason)})
        self.assertEqual(jobs[0][3], "tbench-r1-codex-natif")
        jobs, blocked = decisive.plan(self.p, "modif")
        # Version 4: the Claude context and review arms run; only the Claude workers arm is blocked.
        self.assertEqual({(b[1], b[2]) for b in blocked}, {("claude-orcharness-workers", "G6")})
        self.assertTrue({"claude-orcharness-ctx", "claude-orcharness-review"} <= {j[1] for j in jobs})
        self.assertEqual({j[1] for j in jobs if "codex-orcharness-workers" in j[1]},
                         {"codex-orcharness-workers", "codex-orcharness-workers-control"})
        workers, blocked = decisive.plan(self.p, "workers")
        self.assertFalse(blocked)
        self.assertEqual(len(workers), 2 * self.p["repeat"])
        self.assertEqual([j[1] for j in workers[:4]], [
            "codex-orcharness-workers-control", "codex-orcharness-workers",
            "codex-orcharness-workers", "codex-orcharness-workers-control",
        ])
        pilot, blocked = decisive.plan(self.p, "pilot-workers")
        self.assertFalse(blocked)
        self.assertEqual(len(pilot), 2)
        self.assertTrue(all(j[3].startswith("pilot-modif-") for j in pilot))
        # G2 lifted: the Codex review and context arms run on Harbor, through wave.sh.
        self.assertEqual({j[4] for j in jobs if j[1] in ("codex-orcharness-ctx", "codex-orcharness-review")}, {"wave"})

    def test_patch_files_and_selection(self):
        patch = "diff --git a/pkg/a.py b/pkg/a.py\n+x\ndiff --git a/pkg/b.py b/pkg/b.py\ndiff --git a/tests/test_a.py b/tests/test_a.py\n"
        records = [
            {"instance_id": "org__repo-1", "patch": patch},
            {"instance_id": "org__repo-2", "patch": "diff --git a/pkg/a.py b/pkg/a.py\ndiff --git a/pkg/tests/x.py b/pkg/tests/x.py\n"},
            {"instance_id": "org__repo-3", "patch": patch},
        ]
        self.assertTrue(decisive.is_test_path("pkg/tests/x.py"))
        self.assertTrue(decisive.is_test_path("test_a.py"))
        self.assertFalse(decisive.is_test_path("pkg/testament.py"))
        self.assertEqual(decisive.eligible_ids(records, 2), ["org__repo-1", "org__repo-3"])
        first = decisive.seeded_sample(["a", "b", "c", "d", "e"], 3, 20261112)
        self.assertEqual(first, decisive.seeded_sample(["e", "d", "c", "b", "a"], 3, 20261112))
        with tempfile.TemporaryDirectory() as tmp:
            meta = Path(tmp) / "meta.jsonl"
            meta.write_text("\n".join(json.dumps(r) for r in records))
            tasks = Path(tmp) / "tasks"
            for name in ("org__repo-1", "org__repo-3"):
                (tasks / name).mkdir(parents=True)
            self.assertEqual(decisive.select_modif(self.p, meta, tasks), ["org__repo-1", "org__repo-3"])
            (tasks / "org__repo-3").rmdir()
            with self.assertRaises(decisive.ProtocolError):
                decisive.select_modif(self.p, meta, tasks)

    def test_tbench_task_list_checks_the_gpu_set_and_count(self):
        with tempfile.TemporaryDirectory() as tmp:
            for name in self.p["corpora"]["tbench"]["gpuExcluded"]:
                (Path(tmp) / name).mkdir()
                (Path(tmp) / name / "task.toml").write_text("[environment]\ngpus = 1\n")
            for i in range(63):
                (Path(tmp) / f"task-{i:02}").mkdir()
                (Path(tmp) / f"task-{i:02}" / "task.toml").write_text("[environment]\ncpus = 2\n")
            self.assertEqual(len(decisive.tbench_tasks(self.p, tmp)), 63)
            (Path(tmp) / "task-00" / "task.toml").unlink()
            with self.assertRaises(decisive.ProtocolError):
                decisive.tbench_tasks(self.p, tmp)

    def test_missing_tasks_reads_continuations(self):
        with tempfile.TemporaryDirectory() as tmp:
            for job, task, char in (("j", "a", "1"), ("j", "b", "x"), ("j-c1", "b", "0")):
                trial = Path(tmp) / job / f"{task}__1"
                trial.mkdir(parents=True)
                (trial / "result.json").write_text(json.dumps(trial_result(task, char, 1.0, None)))
            self.assertEqual(decisive.missing_tasks(tmp, ["a", "b", "c"], ["j"]), ["b", "c"])
            self.assertEqual(decisive.missing_tasks(tmp, ["a", "b", "c"], ["j", "j-c1"]), ["c"])

    def test_workers_continue_an_unconfirmed_handoff_and_collect_the_first_valid_reward(self):
        arm = "codex-orcharness-workers"
        base_job = f"modif-r1-{arm}"
        settings = decisive.arms_by_id(self.p)[arm]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            jobs = root / "jobs"
            for job, reward, meta in (
                (base_job, "0", {"worktreeStatus": "failed", "workersEnabled": True}),
                (base_job + "-c1", "1", {"worktreeStatus": "applied", "workersEnabled": False}),
                (base_job + "-c2", "1", {"worktreeStatus": "applied", "workersEnabled": True, "workers": 0}),
            ):
                trial = jobs / job / "a__1"
                trial.mkdir(parents=True)
                (trial / "result.json").write_text(json.dumps(trial_result("a", reward, 1.0, None, meta)))
            (root / "tasks").mkdir()
            (root / "tasks/modif.txt").write_text("a\n")
            (root / "state").mkdir()
            manifest = root / "state/jobs.tsv"
            manifest.write_text(f"modif\t{arm}\t1\t{base_job}\tstarted\nmodif\t{arm}\t1\t{base_job}-c1\tstarted\n")
            self.assertEqual(decisive.missing_tasks(jobs, ["a"], [base_job, base_job + "-c1"], settings), ["a"])
            self.assertFalse(decisive.collect(self.p, root)[("modif", arm)]["a"][1]["valid"])
            with manifest.open("a") as rows:
                rows.write(f"modif\t{arm}\t1\t{base_job}-c2\tstarted\n")
            self.assertEqual(decisive.missing_tasks(jobs, ["a"], [base_job, base_job + "-c1", base_job + "-c2"], settings), [])
            collected = decisive.collect(self.p, root)[("modif", arm)]["a"][1]
            self.assertTrue(collected["success"], "a valid worker-enabled run can stay solo")
            self.assertEqual(collected["usd"], 3.0)
            self.assertEqual(len(collected["attempts"]), 3)

    def test_pooled_result_requires_each_requested_corpus(self):
        cells = {("tbench", arm): {} for arm in ("codex-natif", "codex-orcharness")}
        result = decisive.paired(self.p, cells, "codex-orcharness", "codex-natif", ["tbench", "modif"])
        self.assertEqual(result["status"], "NO_VERDICT")
        self.assertEqual(result["missingCorpora"], ["modif"])

    def test_failed_attempt_cost_is_preserved_and_unpriced_cost_is_unknown(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "tasks").mkdir()
            (root / "tasks/tbench.txt").write_text("a\nb\n")
            (root / "state").mkdir()
            (root / "state/jobs.tsv").write_text("tbench\tcodex-orcharness\t1\ttbench-r1-codex-orcharness\tdone\n")
            for task, amount in (("a", 1.5), ("b", None)):
                trial = root / "jobs/tbench-r1-codex-orcharness" / (task + "__1")
                trial.mkdir(parents=True)
                (trial / "result.json").write_text(json.dumps(trial_result(task, "x", amount, None)))
            additional = root / "jobs/tbench-r1-codex-orcharness/a__2"
            additional.mkdir()
            (additional / "result.json").write_text(json.dumps(trial_result("a", "x", None, None)))
            result = decisive.analyze(self.p, root)
            arm = next(a for a in result["arms"] if a["arm"] == "codex-orcharness")
            self.assertEqual(arm["knownUsd"], 1.5)
            self.assertIsNone(arm["usd"])
            failed = next(t for t in result["trials"] if t["task"] == "a")
            self.assertFalse(failed["valid"])
            self.assertIsNone(failed["usd"])
            self.assertEqual(failed["knownUsd"], 1.5)
            self.assertEqual(len(failed["attempts"]), 2)

    def test_pilot_and_unregistered_repetitions_do_not_contaminate_analysis(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "tasks").mkdir()
            (root / "tasks/tbench.txt").write_text("a\n")
            (root / "state").mkdir()
            (root / "state/jobs.tsv").write_text(
                "tbench\tcodex-orcharness\t1\tpilot-tbench-codex-orcharness\tdone\n"
                "tbench\tcodex-orcharness\t6\ttbench-r6-codex-orcharness\tdone\n"
                "tbench\tcodex-orcharness\t1\ttbench-r1-codex-orcharness\tstarted\n"
                "tbench\tcodex-orcharness\t1\ttbench-r1-codex-orcharness\tattempt_finished\n"
                "tbench\tcodex-orcharness\t1\ttbench-r1-codex-orcharness\tdone\n")
            for job, reward in (("pilot-tbench-codex-orcharness", "1"), ("tbench-r6-codex-orcharness", "1"),
                                ("tbench-r1-codex-orcharness", "0")):
                trial = root / "jobs" / job / "a__1"
                trial.mkdir(parents=True)
                (trial / "result.json").write_text(json.dumps(trial_result("a", reward, 1.0, None)))
            reps = decisive.collect(self.p, root)[("tbench", "codex-orcharness")]["a"]
            self.assertEqual(set(reps), {1})
            self.assertFalse(reps[1]["success"])
            self.assertEqual(reps[1]["usd"], 1.0)

    def test_invalid_costs_and_non_finite_rewards_are_not_measures(self):
        prices = {"input": 2.0, "cached": 0.1, "output": 10.0}
        for value in (float("nan"), float("inf"), -1, True, 10**400):
            self.assertIsNone(decisive.priced({"cost": value}, prices)[0])
        self.assertIsNone(decisive.priced({"input": 1, "cached": 2, "output": 3}, prices)[0])
        for value in (-1, 1.5, True, "1", float("nan")):
            self.assertIsNone(decisive.priced({"input": value, "cached": 0, "output": 0}, prices)[0])
        for malformed in (-1, True, "0.10", float("nan"), float("inf"), 10**400):
            self.assertEqual(decisive.priced({"cost": malformed, "input": 2, "cached": 1, "output": 0}, prices), (None, "unpriced"))
            self.assertTrue(decisive.cost_problem({"cost": malformed}))
        self.assertFalse(decisive.cost_problem({"cost": None}))
        cost, source = decisive.priced({"input": 2.0, "cached": 1, "output": 0}, prices)
        self.assertEqual(source, "tokens")
        self.assertAlmostEqual(cost, 2.1e-6)
        with tempfile.TemporaryDirectory() as tmp:
            trial = Path(tmp) / "a__1"
            trial.mkdir()
            result = trial_result("a", "1", 1.0, None)
            result["verifier_result"]["rewards"]["reward"] = float("nan")
            (trial / "result.json").write_text(json.dumps(result))
            self.assertIsNone(next(decisive.harbor_trials(Path(tmp)))["reward"])
            for invalid in (-0.01, 1.01, True, "1"):
                result["verifier_result"]["rewards"]["reward"] = invalid
                (trial / "result.json").write_text(json.dumps(result))
                parsed = next(decisive.harbor_trials(Path(tmp)))
                self.assertIsNone(parsed["reward"])
                self.assertEqual(parsed["rawReward"], invalid)
                self.assertIsNotNone(parsed["rewardError"])
            result["verifier_result"]["rewards"]["reward"] = 0.5
            (trial / "result.json").write_text(json.dumps(result))
            self.assertEqual(next(decisive.harbor_trials(Path(tmp)))["reward"], 0.5)
            (trial / "result.json").write_text(json.dumps({"task_name": 7, "agent_result": [], "verifier_result": [], "exception_info": [], "agent_execution": []}))
            self.assertIsNone(next(decisive.harbor_trials(Path(tmp)))["reward"])
        self.assertIsNone(decisive._seconds({"started_at":"2026-01-01T00:00:00Z", "finished_at":"2026-01-01T00:01:00"}))

    def test_shipped_protocol_is_consistent(self):
        p = json.loads((HERE / "protocol.json").read_text())
        self.assertEqual(decisive.protocol_problems(p), [])
        p["models"]["claude"]["effort"] = "low"
        self.assertIn("Claude benchmarks require Opus at medium effort", decisive.protocol_problems(p))
        # Terminal-Bench alone runs Claude at max effort (BENCH.md (historical report, out of the tree since 23/11/2026: `git show 0ec8fec^:BENCH.md`), 16/11/2026).
        self.assertEqual(p["corpora"]["tbench"]["claudeEffort"], "max")
        for effort in ("medium", None):
            q = json.loads((HERE / "protocol.json").read_text())
            if effort is None:
                del q["corpora"]["tbench"]["claudeEffort"]
            else:
                q["corpora"]["tbench"]["claudeEffort"] = effort
            self.assertIn("Terminal-Bench requires Opus at max effort (corpora.tbench.claudeEffort)",
                          decisive.protocol_problems(q))
        q = json.loads((HERE / "protocol.json").read_text())
        q["corpora"]["modif"]["claudeEffort"] = "max"
        self.assertIn("corpora.modif.claudeEffort: only Terminal-Bench overrides the Claude effort",
                      decisive.protocol_problems(q))
        # Engine programs are never pinned by the protocol: a campaign records them.
        p["versions"]["claudeCode"] = "2.1.319"
        self.assertTrue(any("claudeCode" in problem for problem in decisive.protocol_problems(p)))


class ReviewArm(unittest.TestCase):
    """H3's review arm (README, G2): the trigger is pre-registered, reaches the agent, and a
    trial whose verified candidate had no reviewer session is invalid, never a score."""
    p = test_protocol([])

    def test_the_arm_options_reach_wave_sh(self):
        self.assertEqual(decisive.agent_options(self.p, "codex-orcharness-review"),
                         ["FLAGS=search.grep,runtime.context=on,runtime.verify=on", "REVIEW=always"])
        self.assertEqual(decisive.agent_options(self.p, "codex-orcharness-ctx"),
                         ["FLAGS=search.grep,runtime.context=on,runtime.verify=off"])
        control = decisive.agent_options(self.p, "codex-orcharness-workers-control")
        self.assertEqual(control, ["FLAGS=search.grep,runtime.context=on,runtime.verify=off", "WORKTREE=on"])
        self.assertEqual(decisive.agent_options(self.p, "codex-orcharness-workers"),
                         control + ["WORKERS=on"])
        # The H1 arms keep the command of before.
        self.assertEqual(decisive.agent_options(self.p, "codex-orcharness"), [])
        with self.assertRaises(decisive.ProtocolError):
            decisive.agent_options(self.p, "nope")

    def test_a_review_arm_must_preregister_always_and_verify(self):
        p = json.loads((HERE / "protocol.json").read_text())
        arms = {a["id"]: a for a in p["arms"]}
        arms["codex-orcharness-review"]["review"] = "on_failure"
        self.assertTrue(any("trigger always" in x for x in decisive.protocol_problems(p)))
        arms["codex-orcharness-review"]["review"] = "always"
        arms["codex-orcharness-review"]["flags"] = ["runtime.context=on", "runtime.verify=off"]
        self.assertTrue(any("runtime.verify=on" in x for x in decisive.protocol_problems(p)))
        arms["codex-orcharness-review"]["flags"] = ["runtime.verify=on"]
        arms["codex-orcharness-ctx"]["flags"] = ["runtime.verify=on"]
        self.assertTrue(any("without review" in x for x in decisive.protocol_problems(p)))

    def test_a_verified_candidate_without_reviewer_is_invalid(self):
        arm = {"id": "r", "review": "always"}
        ok = {"reviewTrigger": "always", "verifications": 2, "reviews": 2}
        self.assertIsNone(decisive.review_invalid(arm, ok))
        # The agent never reached a candidate: scored, as in the arm without review.
        self.assertIsNone(decisive.review_invalid(arm, dict(ok, verifications=0, reviews=0)))
        self.assertIn("1 reviewer", decisive.review_invalid(arm, dict(ok, reviews=1)))
        # A reviewer session stopped before its report gives no verdict: not a review.
        self.assertIn("1 reviewed verdict", decisive.review_invalid(arm, dict(ok, reviewed=1)))
        self.assertIsNone(decisive.review_invalid(arm, dict(ok, reviewed=2)))
        self.assertIn("'on_failure'", decisive.review_invalid(arm, dict(ok, reviewTrigger="on_failure")))
        self.assertIn("no review record", decisive.review_invalid(arm, None))
        self.assertIn("no review record", decisive.review_invalid(arm, {"reviewTrigger": "always"}))
        self.assertIsNone(decisive.review_invalid({"id": "ctx"}, None))

    def test_collect_counts_a_review_not_applied_as_invalid(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            spec = {"tasks": {"modif": ["m01", "m02", "m03"]}, "guard": [], "arms": {"modif/codex-orcharness-review": {
                "usd": 1.0, "rows": ["11111", "11111", "11111"],
                "metadata": {"reviewTrigger": "always", "verifications": 1, "reviews": 0}}}}
            build_campaign(root, spec, self.p["repeat"])
            # One trial did review: it alone counts.
            trial = root / "jobs" / "modif-r1-codex-orcharness-review" / "m01__abc1" / "result.json"
            result = json.loads(trial.read_text())
            result["agent_result"]["metadata"]["reviews"] = 1
            trial.write_text(json.dumps(result))
            out = decisive.analyze(self.p, root)
            (row,) = [a for a in out["arms"] if a["arm"] == "codex-orcharness-review"]
            self.assertEqual((row["valid"], row["reviewNotApplied"], row["passed"]), (1, 14, 1))
            self.assertIn("Invalid: review not applied", decisive.markdown(out))


class EngineVersions(unittest.TestCase):
    def test_recorded_at_start_and_any_change_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "versions.json"
            start = decisive.parse_versions(["claudeCode=2.1.322", "codex=0.164.0", "codexLinux=", "harbor="])
            self.assertEqual(start["codexLinux"], "absent")
            self.assertEqual(decisive.versions(path, start, "t0"), [])
            recorded = json.loads(path.read_text())
            self.assertEqual(recorded["format"], "orcharness-decisive-versions/1")
            self.assertEqual(recorded["programs"]["claudeCode"], "2.1.322")
            self.assertEqual(decisive.versions(path, dict(start), "t1"), [])
            # Claude Code updated itself in the middle: refused, nothing rewritten.
            changes = decisive.versions(path, dict(start, claudeCode="2.1.323"), "t2")
            self.assertEqual(len(changes), 1)
            self.assertIn("2.1.322 at the start, 2.1.323 now", changes[0])
            self.assertEqual(json.loads(path.read_text())["programs"]["claudeCode"], "2.1.322")
            # A program absent at the start may appear once, then it is fixed too.
            self.assertEqual(decisive.versions(path, dict(start, codexLinux="0.164.0"), "t3"), [])
            recorded = json.loads(path.read_text())
            self.assertEqual((recorded["programs"]["codexLinux"], recorded["recordedLater"]["codexLinux"]),
                             ("0.164.0", "t3"))
            self.assertEqual(len(decisive.versions(path, dict(start, codexLinux="0.165.0"), "t4")), 1)
            # A program that vanished is a change as well.
            self.assertEqual(len(decisive.versions(path, dict(start, codexLinux="0.164.0", codex="absent"), "t5")), 1)
            with self.assertRaises(decisive.ProtocolError):
                decisive.parse_versions(["codex=1", "codex=2"])


CLAUDE_CREDENTIALS = ("ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_FORCE_OAUTH", "ANTHROPIC_AUTH_TOKEN")
FAKE_TOKEN = "sk-ant-oat01-FAKE-0123456789"
FAKE_KEY = "sk-ant-api03-FAKE-0123456789"


def fake_program(path: Path, body: str) -> None:
    path.write_text("#!/bin/sh\n" + body + "\n")
    path.chmod(0o755)


def fake_orcharness(path: Path, calls: Path) -> None:
    """A fake orcharness: `--help`, `programs --json` (the programs it would run, read from
    ORCHARNESS_KERNEL_CLAUDE and ORCHARNESS_KERNEL_CODEX as the real one does) and any other command appended to `calls`."""
    fake_program(path, "\n".join([
        'if [ "$1" = --help ]; then echo "  --repeat <n>"; exit 0; fi',
        'if [ "$1" = programs ]; then',
        '  c=$("$ORCHARNESS_KERNEL_CLAUDE" --version | cut -d" " -f1); x=$("$ORCHARNESS_KERNEL_CODEX" --version | cut -d" " -f2)',
        '  printf \'{"format":"orcharness-programs/1","claude":{"path":"%s","version":"%s"},"codex":{"path":"%s","version":"%s"}}\\n\' "$ORCHARNESS_KERNEL_CLAUDE" "$c" "$ORCHARNESS_KERNEL_CODEX" "$x"',
        '  exit 0',
        'fi',
        f'echo "$*" >> {calls}',
    ]))


class LauncherAttemptRecovery(unittest.TestCase):
    def test_unsettled_attempt_is_never_relaunched_even_without_a_result_directory(self):
        source = (HERE / "run.sh").read_text()
        helpers = "\n".join(line for line in source.splitlines() if line.startswith(
            ("record()", "is_done()", "attempt_seen()", "attempt_settled()")))
        body = source.split("run_harbor_job() {", 1)[1].split("\n}\n", 1)[0]
        for has_directory, finished in ((False, False), (True, False), (False, True)):
            with self.subTest(has_directory=has_directory, finished=finished), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / "state").mkdir()
                (root / "tasks").mkdir()
                (root / "jobs").mkdir()
                job = "tbench-r1-codex-orcharness"
                if has_directory:
                    (root / "jobs" / job).mkdir()
                state = root / "state" / "jobs.tsv"
                state.write_text(f"tbench\tcodex-orcharness\t1\t{job}\tstarted\n" + (
                    f"tbench\tcodex-orcharness\t1\t{job}\tattempt_finished\n" if finished else ""))
                script = f'''set -euo pipefail
CAMPAIGN={shlex.quote(str(root))}
JOBS="$CAMPAIGN/jobs"
STATE="$CAMPAIGN/state/jobs.tsv"
MODE=run
INCOMPLETE=0
{helpers}
run_harbor_job() {{{body}
}}
harbor_command() {{ touch "$CAMPAIGN/relaunched"; }}
run_harbor_job tbench codex-orcharness 1 {job} unused
printf 'INCOMPLETE=%s\\n' "$INCOMPLETE"
'''
                result = subprocess.run(["bash", "-c", script], capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("INCOMPLETE=1", result.stdout)
                self.assertIn("aucune reprise automatique", result.stdout)
                self.assertFalse((root / "relaunched").exists())


class LauncherVersionRule(unittest.TestCase):
    """run.sh against fake programs (no model, no Harbor): a campaign records the versions found at
    its start, and a resume after Claude Code changed is refused before anything runs."""

    def test_resume_after_a_version_change_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            calls = tmp / "calls.txt"
            fake_program(tmp / "claude", 'echo "2.1.322 (Claude Code)"')
            fake_program(tmp / "codex", 'echo "codex-cli 0.164.0"')
            fake_orcharness(tmp / "orcharness", calls)
            env = {k: v for k, v in os.environ.items() if k not in CLAUDE_CREDENTIALS}
            env.update(DECISIVE_HOME=str(tmp / "home"), DECISIVE_ALLOW_DIRTY="1", ORCHARNESS_KERNEL_BIN=str(tmp / "orcharness"),
                       ORCHARNESS_KERNEL_CLAUDE=str(tmp / "claude"), ORCHARNESS_KERNEL_CODEX=str(tmp / "codex"))
            run = [str(HERE / "run.sh"), "--phase", "guard", "--yes"]
            first = subprocess.run(run, env=env, capture_output=True, text=True)
            self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
            (campaign,) = (tmp / "home").iterdir()
            recorded = json.loads((campaign / "versions.json").read_text())["programs"]
            self.assertEqual((recorded["claudeCode"], recorded["codex"]), ("2.1.322", "0.164.0"))
            self.assertEqual(len(calls.read_text().splitlines()), 3)
            fake_program(tmp / "claude", 'echo "2.1.323 (Claude Code)"')
            calls.unlink()
            again = subprocess.run(run + ["--campaign", str(campaign)], env=env, capture_output=True, text=True)
            self.assertEqual(again.returncode, 3, again.stdout + again.stderr)
            self.assertIn("2.1.322 at the start, 2.1.323 now", again.stderr)
            self.assertFalse(calls.exists())


class LauncherClaudeCredential(unittest.TestCase):
    """run.sh and the Claude credential (README, G1): one kind per campaign, recorded next to the versions,
    never a value printed; a resume with the other kind is refused before anything runs."""

    def setUp(self):
        self.tmp_dir = tempfile.TemporaryDirectory()
        tmp = Path(self.tmp_dir.name)
        self.calls = tmp / "calls.txt"
        fake_program(tmp / "claude", 'echo "2.1.322 (Claude Code)"')
        fake_program(tmp / "codex", 'echo "codex-cli 0.164.0"')
        fake_orcharness(tmp / "orcharness", self.calls)
        self.env = {k: v for k, v in os.environ.items() if k not in CLAUDE_CREDENTIALS}
        self.env.update(DECISIVE_HOME=str(tmp / "home"), DECISIVE_ALLOW_DIRTY="1",
                        ORCHARNESS_KERNEL_BIN=str(tmp / "orcharness"), ORCHARNESS_KERNEL_CLAUDE=str(tmp / "claude"),
                        ORCHARNESS_KERNEL_CODEX=str(tmp / "codex"))
        self.home = tmp / "home"

    def tearDown(self):
        self.tmp_dir.cleanup()

    def run_sh(self, *args, **env):
        return subprocess.run([str(HERE / "run.sh"), *args], env=dict(self.env, **env), capture_output=True, text=True)

    def test_dry_run_prints_the_kind_never_the_value(self):
        dry = self.run_sh("--dry-run", "--phase", "tbench", CLAUDE_CODE_OAUTH_TOKEN=FAKE_TOKEN)
        out = dry.stdout + dry.stderr
        self.assertIn("identifiant Claude : oauth", out)
        self.assertIn("CLAUDE_AUTH=oauth", out)
        self.assertNotIn(FAKE_TOKEN, out)
        self.assertFalse(self.home.exists())
        self.assertFalse(self.calls.exists())
        # Both exported without the switch: refused, never a silent pick.
        both = self.run_sh("--dry-run", "--phase", "tbench", CLAUDE_CODE_OAUTH_TOKEN=FAKE_TOKEN,
                           ANTHROPIC_API_KEY=FAKE_KEY)
        out = both.stdout + both.stderr
        self.assertIn("CLAUDE_FORCE_OAUTH=1", out)
        self.assertNotIn("CLAUDE_AUTH=", out)
        self.assertNotIn(FAKE_TOKEN, out)
        self.assertNotIn(FAKE_KEY, out)
        chosen = self.run_sh("--dry-run", "--phase", "tbench", CLAUDE_CODE_OAUTH_TOKEN=FAKE_TOKEN,
                             ANTHROPIC_API_KEY=FAKE_KEY, CLAUDE_FORCE_OAUTH="0")
        self.assertIn("CLAUDE_AUTH=api-key", chosen.stdout)
        neither = self.run_sh("--dry-run", "--phase", "tbench")
        self.assertIn("bras Claude sur Harbor indisponibles", neither.stdout)
        self.assertIn("bloqué : claude-orcharness", neither.stdout)

    def test_the_kind_is_recorded_and_a_change_refused(self):
        first = self.run_sh("--phase", "guard", "--yes", CLAUDE_CODE_OAUTH_TOKEN=FAKE_TOKEN)
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        self.assertNotIn(FAKE_TOKEN, first.stdout + first.stderr)
        (campaign,) = self.home.iterdir()
        recorded = (campaign / "versions.json").read_text()
        self.assertEqual(json.loads(recorded)["programs"]["claudeAuth"], "oauth")
        for path in campaign.rglob("*"):
            if path.is_file():
                self.assertNotIn(FAKE_TOKEN, path.read_text(errors="replace"))
        self.calls.unlink()
        again = self.run_sh("--phase", "guard", "--yes", "--campaign", str(campaign), ANTHROPIC_API_KEY=FAKE_KEY)
        self.assertEqual(again.returncode, 3, again.stdout + again.stderr)
        self.assertIn("oauth au début de la campagne, api-key maintenant", again.stderr)
        self.assertNotIn(FAKE_KEY, again.stdout + again.stderr)
        self.assertFalse(self.calls.exists())
        # Gone altogether is a change as well: the Claude jobs would silently stop.
        gone = self.run_sh("--phase", "guard", "--yes", "--campaign", str(campaign))
        self.assertEqual(gone.returncode, 3, gone.stdout + gone.stderr)
        self.assertEqual((campaign / "versions.json").read_text(), recorded)


class LauncherCodexVersionRule(unittest.TestCase):
    """The guard runs the latest installed Codex, as orcharness does (orcharness_kernel_core::engine_program): a newer one than
    the validated CODEX_VERSION is recorded and run without guarantee; an older one is refused before anything
    runs. Fake programs only: no model, no Harbor."""

    def guard(self, tmp: Path, codex_version: str):
        calls = tmp / "calls.txt"
        fake_program(tmp / "claude", 'echo "2.1.322 (Claude Code)"')
        fake_program(tmp / "codex", f'echo "codex-cli {codex_version}"')
        fake_orcharness(tmp / "orcharness", calls)
        env = {k: v for k, v in os.environ.items() if k != "ANTHROPIC_API_KEY"}
        env.update(DECISIVE_HOME=str(tmp / "home"), DECISIVE_ALLOW_DIRTY="1", ORCHARNESS_KERNEL_BIN=str(tmp / "orcharness"),
                   ORCHARNESS_KERNEL_CLAUDE=str(tmp / "claude"), ORCHARNESS_KERNEL_CODEX=str(tmp / "codex"))
        run = subprocess.run([str(HERE / "run.sh"), "--phase", "guard", "--yes"], env=env, capture_output=True,
                             text=True)
        return run, calls

    def validated(self) -> str:
        import re  # local: keeps this Codex block apart from the module's shared imports

        release = (HERE.parents[2] / "kernel/engine-codex/src/release.rs").read_text()
        return re.search(r'CODEX_VERSION: &str = "([0-9.]+)";', release).group(1)

    def test_a_newer_codex_is_recorded_and_run_without_guarantee(self):
        major, minor, patch = (int(n) for n in self.validated().split("."))
        newer = f"{major}.{minor + 3}.1"
        with tempfile.TemporaryDirectory() as tmp:
            run, calls = self.guard(Path(tmp), newer)
            self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
            self.assertIn(f"{newer} · non vérifiée (validée : {self.validated()})", run.stdout)
            (campaign,) = (Path(tmp) / "home").iterdir()
            recorded = json.loads((campaign / "versions.json").read_text())["programs"]
            self.assertEqual((recorded["codex"], recorded["codexPath"]), (newer, str(Path(tmp) / "codex")))
            self.assertEqual(len(calls.read_text().splitlines()), 3)

    def test_the_validated_codex_is_said_checked(self):
        with tempfile.TemporaryDirectory() as tmp:
            run, _ = self.guard(Path(tmp), self.validated())
            self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
            self.assertIn(f"{self.validated()} · vérifiée par le test de contrat", run.stdout)

    def test_an_older_codex_is_refused_before_anything_runs(self):
        major, minor, _ = (int(n) for n in self.validated().split("."))
        older = f"{major}.{minor - 1}.9"
        with tempfile.TemporaryDirectory() as tmp:
            run, calls = self.guard(Path(tmp), older)
            self.assertEqual(run.returncode, 3, run.stdout + run.stderr)
            self.assertIn(f"Codex {older} trouvé, plus ancien que la {self.validated()}", run.stderr)
            self.assertFalse(calls.exists())
            self.assertFalse((Path(tmp) / "home").exists() and any((Path(tmp) / "home").iterdir()))


if __name__ == "__main__":
    unittest.main(verbosity=2)
