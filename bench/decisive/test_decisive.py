"""Tests of the decisive benchmark analysis on a synthetic campaign (no model, no Harbor, no network).

    python3 -I -B bench/decisive/test_decisive.py
"""

import json
import os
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
            manifest.append(f"{corpus}\t{arm_id}\t{rep}\t{job}\tdone")
    (root / "state" / "jobs.tsv").write_text("\n".join(manifest) + "\n")
    runs = []
    for entry in spec["guard"]:
        for passed in entry["passed"]:
            runs.append({"case": entry["case"], "engine": entry["engine"], "passed": passed, "invalid": False})
    (root / "guard").mkdir()
    record = {"format": "escape-bench/1", "runs": runs}
    (root / "guard" / "2026-11-12_10-00-00.md").write_text(
        "# Benchmark des harnais\n\n```json escape-bench\n" + json.dumps(record) + "\n```\n")


class SyntheticCampaign(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.spec = json.loads((HERE / "fixtures" / "synthetic.json").read_text())
        cls.p = test_protocol(cls.spec["unblock"])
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

    def test_non_inferior_and_cheaper_on_valid_corpus(self):
        e = self.h1("codex", "tbench")
        self.assertEqual(e["h1"], "NON_INFERIOR")
        self.assertAlmostEqual(e["effect"]["delta"], -0.01)
        self.assertGreater(e["effect"]["lower"], -0.10)
        # Escape is priced from its tokens (200 k input at 2 $/M + 20 k output at 10 $/M = 0.6 $), native reports 1 $.
        self.assertEqual(e["cost"]["pricedFromTokens"], 100)
        self.assertAlmostEqual(e["cost"]["ratio"], 0.6)
        self.assertEqual(e["h2"], "CHEAPER")

    def test_invalid_runs_are_not_a_score(self):
        modif = self.h1("codex", "modif")
        self.assertEqual(modif["h1"], "NO_VERDICT")
        self.assertIn("invalid share", modif["reason"])
        pooled = self.h1("codex", "pooled")
        self.assertEqual(pooled["h1"], "NO_VERDICT")
        self.assertEqual(pooled["h2"], "NO_VERDICT")
        arm = next(a for a in self.result["arms"] if a["corpus"] == "modif" and a["arm"] == "codex-escape")
        self.assertEqual((arm["valid"], arm["expected"]), (75, 100))

    def test_blocked_arm_gives_no_verdict(self):
        e = self.h3("workers", "claude")
        self.assertEqual(e["verdict"], "NO_VERDICT")
        self.assertIn("G5", e["reason"])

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
        self.assertEqual(g["verdict"], "PASS")
        roles = {(r["case"], r["engine"]): r["role"] for r in g["rows"]}
        self.assertEqual(roles[("sandbox", "codex@natif")], "information")

    def test_cli_writes_report(self):
        out = Path(self.tmp.name) / "report"
        subprocess.run(
            [sys.executable, "-I", "-B", str(HERE / "decisive.py"), "analyze", str(HERE / "protocol.json"),
             str(self.campaign), "--out", str(out)],
            check=True, capture_output=True, text=True,
        )
        self.assertIn("H1 non-inferiority", out.with_suffix(".md").read_text())
        self.assertIn("H1", json.loads(out.with_suffix(".json").read_text()))


class DecisionRules(unittest.TestCase):
    p = test_protocol([])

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

    def test_plan_rotates_arms_and_lists_blocked(self):
        jobs, blocked = decisive.plan(self.p, "tbench")
        self.assertEqual(len(jobs), 4 * self.p["repeat"])
        self.assertEqual(blocked, [])
        self.assertEqual({j[4] for j in jobs if j[1].startswith("claude")}, {"harbor-claude-code", "wave-claude"})
        # Without the operator's API key the launcher marks the Claude arms unavailable.
        reason = "G1 (ANTHROPIC_API_KEY absent)"
        jobs, blocked = decisive.plan(self.p, "tbench", {"claude-natif": reason, "claude-escape": reason})
        self.assertEqual(len(jobs), 2 * self.p["repeat"])
        self.assertEqual([j[1] for j in jobs[:4]], ["codex-natif", "codex-escape", "codex-escape", "codex-natif"])
        self.assertEqual({(b[1], b[2]) for b in blocked}, {("claude-natif", reason), ("claude-escape", reason)})
        self.assertEqual(jobs[0][3], "tbench-r1-codex-natif")
        jobs, blocked = decisive.plan(self.p, "modif")
        self.assertEqual({b[2] for b in blocked}, {"G4", "G5"})
        # G2 lifted: the Codex review and context arms run on Harbor, through wave.sh.
        self.assertEqual({j[4] for j in jobs if j[1] in ("codex-escape-ctx", "codex-escape-review")}, {"wave"})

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

    def test_shipped_protocol_is_consistent(self):
        p = json.loads((HERE / "protocol.json").read_text())
        self.assertEqual(decisive.protocol_problems(p), [])
        p["models"]["claude"]["effort"] = "low"
        self.assertIn("Claude benchmarks require Opus at medium effort", decisive.protocol_problems(p))
        # Engine programs are never pinned by the protocol: a campaign records them.
        p["versions"]["claudeCode"] = "2.1.319"
        self.assertTrue(any("claudeCode" in problem for problem in decisive.protocol_problems(p)))


class ReviewArm(unittest.TestCase):
    """H3's review arm (README, G2): the trigger is pre-registered, reaches the agent, and a
    trial whose verified candidate had no reviewer session is invalid, never a score."""
    p = test_protocol([])

    def test_the_arm_options_reach_wave_sh(self):
        self.assertEqual(decisive.agent_options(self.p, "codex-escape-review"),
                         ["FLAGS=search.grep,runtime.context=on,runtime.verify=on", "REVIEW=always"])
        self.assertEqual(decisive.agent_options(self.p, "codex-escape-ctx"),
                         ["FLAGS=search.grep,runtime.context=on,runtime.verify=off"])
        # The H1 arms keep the command of before.
        self.assertEqual(decisive.agent_options(self.p, "codex-escape"), [])
        with self.assertRaises(decisive.ProtocolError):
            decisive.agent_options(self.p, "nope")

    def test_a_review_arm_must_preregister_always_and_verify(self):
        p = json.loads((HERE / "protocol.json").read_text())
        arms = {a["id"]: a for a in p["arms"]}
        arms["codex-escape-review"]["review"] = "on_failure"
        self.assertTrue(any("trigger always" in x for x in decisive.protocol_problems(p)))
        arms["codex-escape-review"]["review"] = "always"
        arms["codex-escape-review"]["flags"] = ["runtime.context=on", "runtime.verify=off"]
        self.assertTrue(any("runtime.verify=on" in x for x in decisive.protocol_problems(p)))
        arms["codex-escape-review"]["flags"] = ["runtime.verify=on"]
        arms["codex-escape-ctx"]["flags"] = ["runtime.verify=on"]
        self.assertTrue(any("without review" in x for x in decisive.protocol_problems(p)))

    def test_a_verified_candidate_without_reviewer_is_invalid(self):
        arm = {"id": "r", "review": "always"}
        ok = {"reviewTrigger": "always", "verifications": 2, "reviews": 2}
        self.assertIsNone(decisive.review_invalid(arm, ok))
        # The agent never reached a candidate: scored, as in the arm without review.
        self.assertIsNone(decisive.review_invalid(arm, dict(ok, verifications=0, reviews=0)))
        self.assertIn("1 reviewer", decisive.review_invalid(arm, dict(ok, reviews=1)))
        self.assertIn("'on_failure'", decisive.review_invalid(arm, dict(ok, reviewTrigger="on_failure")))
        self.assertIn("no review record", decisive.review_invalid(arm, None))
        self.assertIn("no review record", decisive.review_invalid(arm, {"reviewTrigger": "always"}))
        self.assertIsNone(decisive.review_invalid({"id": "ctx"}, None))

    def test_collect_counts_a_review_not_applied_as_invalid(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            spec = {"tasks": {"modif": ["m01", "m02", "m03"]}, "guard": [], "arms": {"modif/codex-escape-review": {
                "usd": 1.0, "rows": ["11111", "11111", "11111"],
                "metadata": {"reviewTrigger": "always", "verifications": 1, "reviews": 0}}}}
            build_campaign(root, spec, self.p["repeat"])
            # One trial did review: it alone counts.
            trial = root / "jobs" / "modif-r1-codex-escape-review" / "m01__abc1" / "result.json"
            result = json.loads(trial.read_text())
            result["agent_result"]["metadata"]["reviews"] = 1
            trial.write_text(json.dumps(result))
            out = decisive.analyze(self.p, root)
            (row,) = [a for a in out["arms"] if a["arm"] == "codex-escape-review"]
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
            self.assertEqual(recorded["format"], "escape-decisive-versions/1")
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


def fake_escape(path: Path, calls: Path) -> None:
    """A fake escape-harness: `--help`, `programs --json` (the programs it would run, read from
    ESCAPE_CLAUDE and ESCAPE_CODEX as the real one does) and any other command appended to `calls`."""
    fake_program(path, "\n".join([
        'if [ "$1" = --help ]; then echo "  --repeat <n>"; exit 0; fi',
        'if [ "$1" = programs ]; then',
        '  c=$("$ESCAPE_CLAUDE" --version | cut -d" " -f1); x=$("$ESCAPE_CODEX" --version | cut -d" " -f2)',
        '  printf \'{"format":"escape-programs/1","claude":{"path":"%s","version":"%s"},"codex":{"path":"%s","version":"%s"}}\\n\' "$ESCAPE_CLAUDE" "$c" "$ESCAPE_CODEX" "$x"',
        '  exit 0',
        'fi',
        f'echo "$*" >> {calls}',
    ]))


class LauncherVersionRule(unittest.TestCase):
    """run.sh against fake programs (no model, no Harbor): a campaign records the versions found at
    its start, and a resume after Claude Code changed is refused before anything runs."""

    def test_resume_after_a_version_change_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            calls = tmp / "calls.txt"
            fake_program(tmp / "claude", 'echo "2.1.322 (Claude Code)"')
            fake_program(tmp / "codex", 'echo "codex-cli 0.164.0"')
            fake_escape(tmp / "escape-harness", calls)
            env = {k: v for k, v in os.environ.items() if k not in CLAUDE_CREDENTIALS}
            env.update(DECISIVE_HOME=str(tmp / "home"), DECISIVE_ALLOW_DIRTY="1", ESCAPE_BIN=str(tmp / "escape-harness"),
                       ESCAPE_CLAUDE=str(tmp / "claude"), ESCAPE_CODEX=str(tmp / "codex"))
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
        fake_escape(tmp / "escape-harness", self.calls)
        self.env = {k: v for k, v in os.environ.items() if k not in CLAUDE_CREDENTIALS}
        self.env.update(DECISIVE_HOME=str(tmp / "home"), DECISIVE_ALLOW_DIRTY="1",
                        ESCAPE_BIN=str(tmp / "escape-harness"), ESCAPE_CLAUDE=str(tmp / "claude"),
                        ESCAPE_CODEX=str(tmp / "codex"))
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
        self.assertIn("bloqué : claude-escape", neither.stdout)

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
    """The guard runs the latest installed Codex, as escape does (escape_core::engine_program): a newer one than
    the validated CODEX_VERSION is recorded and run without guarantee; an older one is refused before anything
    runs. Fake programs only: no model, no Harbor."""

    def guard(self, tmp: Path, codex_version: str):
        calls = tmp / "calls.txt"
        fake_program(tmp / "claude", 'echo "2.1.322 (Claude Code)"')
        fake_program(tmp / "codex", f'echo "codex-cli {codex_version}"')
        fake_escape(tmp / "escape-harness", calls)
        env = {k: v for k, v in os.environ.items() if k != "ANTHROPIC_API_KEY"}
        env.update(DECISIVE_HOME=str(tmp / "home"), DECISIVE_ALLOW_DIRTY="1", ESCAPE_BIN=str(tmp / "escape-harness"),
                   ESCAPE_CLAUDE=str(tmp / "claude"), ESCAPE_CODEX=str(tmp / "codex"))
        run = subprocess.run([str(HERE / "run.sh"), "--phase", "guard", "--yes"], env=env, capture_output=True,
                             text=True)
        return run, calls

    def validated(self) -> str:
        import re  # local: keeps this Codex block apart from the module's shared imports

        release = (HERE.parents[1] / "crates/escape-engine-codex/src/release.rs").read_text()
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
