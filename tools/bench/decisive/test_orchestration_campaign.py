"""Mechanical tests. No test requests provider inference."""
import json
import contextlib
import hashlib
import io
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from orchestration_campaign import (
    PROTOCOL_PATH, ROOT, budget_gate, close_tasks, git, make_repo, report_campaign, verify_applied_checkout,
    wait_snapshot, approval_fingerprint, decision_path, write_operator_decision,
    native_review, phase_finished, materialize_submission, verify_submission, carried_expense, campaign, preflight, start_campaign,
    handle_operator_approval, OperatorApprovalError, assignment,
)
from orchestration_corpus import CONTINUE, GATE, SUBMIT, Case, compare_tree, expected_entries, schedule, tree_entries
from orchestration_host import (Rpc, ShutdownUncertain, arm_flags, check_host, daemon, events, safe_bootstrap_card,
                                select, shutdown_daemon, write_json)
from orchestration_metrics import accounting, workflow_issues


def event(seq, kind, payload, task="desk-campaign", turn=None):
    return {"seq": seq, "ts": seq * 100, "kind": kind, "payload": payload, "task": task, "turn": turn}


class CampaignTests(unittest.TestCase):
    def test_unconfirmed_shutdown_invalidates_even_a_successful_assignment(self):
        class Rpc:
            def call(self, *args, **kwargs): return {}

        @contextlib.contextmanager
        def uncertain_daemon(*args):
            yield Rpc(), Path("/unused")
            raise ShutdownUncertain("daemon shutdown not confirmed; preserve evidence")

        profile = {"instance": "fixture", "model": "fixture", "effort": "low"}
        protocol = {"budget": {"seconds": 30, "tokens": 100, "usd": 1}, "permissionMode": "auto"}
        measurements = {"knownTokens": 0, "knownUsd": 0, "costUsd": 0, "incomplete": []}
        replacements = {
            "make_repo": lambda path, case: (path, "base"), "daemon": uncertain_daemon,
            "check_host": lambda rpc: {}, "check_profile": lambda rpc, profile: {},
            "budget_gate": lambda *args: {}, "phase_finished": lambda *args: {},
            "workflow_issues": lambda *args: [], "verify_submission": lambda *args: {},
            "close_tasks": lambda rpc: True, "events": lambda data: [],
            "accounting": lambda *args: measurements.copy() | {"incomplete": []},
        }
        with tempfile.TemporaryDirectory() as temp, patch.multiple("orchestration_campaign", **replacements):
            result = assignment(Path("/unused"), protocol, profile, Path(temp) / "run", Case("simple", 31), "solo", False)
        self.assertEqual(result["outcome"], "incomplete")
        self.assertFalse(result["terminationConfirmed"])
        self.assertIsNone(result["accounting"]["costUsd"])
        self.assertIn("shutdown not confirmed", result["error"])

    def test_preflight_blocks_an_older_daemon_before_any_campaign_starts(self):
        calls = []

        class Rpc:
            def call(self, method, *args, **kwargs):
                calls.append(method)
                return "test-build"

        @contextlib.contextmanager
        def older_daemon(*args):
            yield Rpc(), Path("/unused")
            raise ShutdownUncertain("daemon shutdown not confirmed; unsupported guarded RPC")

        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / "termorcharnessd"
            binary.write_text("fixture")
            binary.chmod(0o700)
            profile = {"codex": "/fake", "codexHome": "/fake", "instance": "fixture", "model": "fixture", "effort": "low"}
            with patch.multiple("orchestration_campaign", daemon=older_daemon, load_profile=lambda _: profile,
                                check_host=lambda _: {"available": True}, check_profile=lambda *_: {},
                                version=lambda _: "fixture"), \
                 patch("orchestration_campaign.tempfile.mkdtemp", return_value=temporary):
                report = preflight(binary, None, approval_files=True)
            self.assertFalse(report["inferenceRequested"])
            self.assertFalse(report["liveReady"])
            self.assertTrue(any("unsupported guarded RPC" in reason for reason in report["blockers"]))
            self.assertEqual(calls, ["server_version"])
            args = SimpleNamespace(binary=binary, profile=None, approval_files=True)
            with patch("orchestration_campaign.preflight", return_value=report), \
                 patch("orchestration_campaign.start_campaign", side_effect=AssertionError("campaign started")), \
                 contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(campaign(args), 3)

    def test_shutdown_retries_python_preparation_but_preserves_unconfirmed_daemon(self):
        class Rpc:
            def __init__(self, answers):
                self.answers = iter(answers)
                self.methods = []
            def call(self, method, timeout):
                self.methods.append(method)
                answer = next(self.answers)
                if answer is not None:
                    raise answer

        from orchestration_host import RunError
        busy = "l’environnement Python se prépare : attends"
        rpc = Rpc([RunError(busy), None])
        with patch("orchestration_host.time.sleep"):
            shutdown_daemon(rpc, SimpleNamespace(pid=42), Path("/tmp/campaign"))
        self.assertEqual(rpc.methods, ["server_shutdown_for_update"] * 2)
        rpc = Rpc([RunError(busy)])
        with self.assertRaisesRegex(ShutdownUncertain, "pid 42.*preserve /tmp/campaign"):
            shutdown_daemon(rpc, SimpleNamespace(pid=42), Path("/tmp/campaign"), timeout=0)
        self.assertEqual(rpc.methods, ["server_shutdown_for_update"])
        rpc = Rpc([RunError("méthode inconnue")])
        with self.assertRaises(ShutdownUncertain):
            shutdown_daemon(rpc, SimpleNamespace(pid=42), Path("/tmp/campaign"))
        self.assertEqual(rpc.methods, ["server_shutdown_for_update"])

    def test_cross_inventory_records_termorcharness_without_starting_its_daemon(self):
        from orchestration_campaign import cross_inventory
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "termorcharnessd"
            binary.write_bytes(b"not an executable daemon")
            binary.chmod(0o700)
            with patch("orchestration_campaign.shutil.which", return_value=None), \
                 patch("orchestration_campaign.version", return_value=None) as read_version:
                rows = cross_inventory(binary)
            self.assertTrue(all(call.args == (None,) for call in read_version.call_args_list))
            termorcharness = next(row for row in rows if row["runtime"] == "termorcharness")
            self.assertEqual(termorcharness["path"], str(binary))
            self.assertEqual(termorcharness["sha256"], hashlib.sha256(binary.read_bytes()).hexdigest())
            self.assertIsNone(termorcharness["version"])
            self.assertFalse(termorcharness["eligible"])
            self.assertIn("unverified", termorcharness["blocker"])
            with patch("orchestration_campaign.shutil.which", return_value=None), \
                 patch("orchestration_campaign.version", return_value=None), \
                 patch("orchestration_campaign.digest", side_effect=OSError("unreadable")):
                unreadable = cross_inventory(binary)[0]
            self.assertIsNone(unreadable["sha256"])
            self.assertEqual(unreadable["blocker"], "daemon executable unreadable")

    def test_cross_inventory_checks_the_official_deepseek_cli_without_claiming_comparability(self):
        from orchestration_campaign import cross_inventory
        seen = []

        def which(command):
            seen.append(command)
            return "/fixture/dsh" if command == "dsh" else None

        with patch("orchestration_campaign.shutil.which", side_effect=which), \
             patch("orchestration_campaign.version", return_value="fixture-version"):
            rows = cross_inventory(Path("/definitely-not-a-termorcharness-binary"))
        deepseek = next(row for row in rows if row["runtime"] == "DeepSeek Harness")
        self.assertIn("dsh", seen)
        self.assertEqual(deepseek["executable"], "dsh")
        self.assertEqual(deepseek["path"], "/fixture/dsh")
        self.assertEqual(deepseek["version"], "fixture-version")
        self.assertFalse(deepseek["eligible"])
        self.assertIn("unverified", deepseek["blocker"])
        self.assertIn("identity", deepseek["blocker"])

    def test_deterministic_matched_order_and_late_input(self):
        protocol = json.loads(PROTOCOL_PATH.read_text())
        order = schedule(protocol)
        self.assertEqual(order, schedule(protocol))
        self.assertEqual(len(order), 48)
        for family in protocol["families"]:
            group = [arm for case, arm in order if case.family == family]
            for position in range(4):
                self.assertEqual(sorted(group[position::4]), sorted(protocol["arms"]))
        case = Case("late", 47)
        for arm in protocol["arms"]:
            self.assertNotIn("compat.txt", case.first_prompt(arm))
            self.assertIn("compat.txt", case.second_prompt(arm))

    def test_exact_tree_detects_wrong_bytes_mode_and_unexpected_paths(self):
        case = Case("late", 31)
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary)
            left, base = make_repo(home / "left", case)
            _, same = make_repo(home / "right", case)
            self.assertEqual(base, same)
            for name, content in (case.parts() | case.discovery()).items():
                (left / name).write_text(content)
            git(left, "add", "--", ".")
            git(left, "-c", "user.name=Study", "-c", "user.email=study@example.invalid", "commit", "-qm", "evaluator fixture")
            self.assertFalse(any(compare_tree(expected_entries(case), tree_entries(git(left, "ls-tree", "-rz", "HEAD"))).values()))
            self.assertTrue(verify_applied_checkout(left, base, "HEAD", home))
            (left / "alpha.txt").chmod(0o755)
            (left / "beta.txt").write_text("other\n")
            (left / "extra.txt").write_text("unexpected")
            git(left, "add", "--", ".")
            tree = git(left, "write-tree").decode().strip()
            diff = compare_tree(expected_entries(case), tree_entries(git(left, "ls-tree", "-rz", tree)))
            self.assertEqual(diff["different"], ["alpha.txt", "beta.txt"])
            self.assertEqual(diff["unexpected"], ["extra.txt"])
            self.assertFalse(verify_applied_checkout(left, base, "HEAD", home))

    def test_receipt_counts_failed_turn_and_worker_but_withholds_unknown_cost(self):
        rows = [
            event(1, "task.created", {"worker": None}),
            event(2, "turn.started", {}, turn=1),
            event(3, "budget.usage", {"source": "engine", "added": {"tokens": 12, "usd": 0.01}, "models": [{"model": "exact-id", "cacheRead": 4}]}, turn=1),
            event(4, "budget.pool_usage", {"delta": {"tokens": 12, "knownUsd": 0.01, "usd": 0.01}}),
            event(5, "turn.failed", {"reason": "budget"}, turn=1),
        ]
        receipt = {"knownTokens": 12, "knownUsd": 0.01, "tokensComplete": True, "usdComplete": True}
        complete = accounting(rows, "desk-campaign", "exact-id", receipt)
        self.assertEqual(complete["costUsd"], 0.01)
        self.assertEqual(complete["cacheReadTokens"], 4)
        self.assertEqual(complete["turns"][0]["state"], "turn.failed")
        rows.append(event(6, "plan.attempt_intent", {"node": "needs-work"}))
        rows.append(event(7, "task.created", {"worker": {"coordinator": "desk-campaign"}}, task="desk-campaign-w1"))
        missing = accounting(rows, "desk-campaign", "exact-id", receipt)
        self.assertIsNone(missing["costUsd"])
        self.assertEqual(missing["knownUsd"], 0.01)
        self.assertEqual(len(missing["registeredTasks"]), 2)
        self.assertEqual(len(missing["launchIntents"]), 1)

    def test_auxiliary_and_correction_costs_remain_attributed_to_each_attempt(self):
        rows = [event(1, "task.created", {}), event(2, "turn.started", {}, turn=1)]
        def charge(seq, tokens):
            rows.append(event(seq, "budget.usage", {
                "source": "engine", "added": {"tokens": tokens, "usd": tokens / 1000},
                "models": [{"model": "exact-id"}],
            }, turn=1))
            rows.append(event(seq + 1, "budget.pool_usage", {"delta": {
                "tokens": tokens, "usd": tokens / 1000, "knownUsd": tokens / 1000,
            }}))
        charge(3, 10)
        rows.append(event(5, "runtime.auxiliary_started", {"role": "review"}, turn=1))
        charge(6, 20)
        rows.append(event(8, "runtime.auxiliary_finished", {"role": "review", "ok": True}, turn=1))
        rows.append(event(9, "runtime.continued", {}, turn=1))
        charge(10, 30)
        rows.append(event(12, "turn.finished", {}, turn=1))
        pool = {"knownTokens": 60, "knownUsd": 0.06, "tokensComplete": True, "usdComplete": True}
        observed = accounting(rows, "desk-campaign", "exact-id", pool)
        self.assertAlmostEqual(observed["costUsd"], 0.06)
        self.assertEqual([(item["kind"], item["tokens"]) for item in observed["inferenceAttempts"]],
                         [("main", 10), ("review", 20), ("main", 30)])

    def test_a_request_an_api_error_ended_is_an_attempt_of_its_own(self):
        rows = [event(1, "task.created", {}), event(2, "turn.started", {}, turn=1)]
        for seq, tokens in ((3, 100), (6, 250)):
            rows.append(event(seq, "budget.usage", {
                "source": "engine", "added": {"tokens": tokens, "usd": tokens / 1000},
                "models": [{"model": "exact-id"}],
            }, turn=1))
            rows.append(event(seq + 1, "budget.pool_usage", {"delta": {
                "tokens": tokens, "usd": tokens / 1000, "knownUsd": tokens / 1000,
            }}))
            if seq == 3:
                rows.append(event(5, "runtime.turn_continued", {"attempt": 1, "max": 2}, turn=1))
        rows.append(event(8, "turn.finished", {}, turn=1))
        pool = {"knownTokens": 350, "knownUsd": 0.35, "tokensComplete": True, "usdComplete": True}
        observed = accounting(rows, "desk-campaign", "exact-id", pool)
        self.assertEqual([(a["kind"], a["tokens"], a["outcome"]) for a in observed["inferenceAttempts"]],
                         [("main", 100, "api_error"), ("main", 250, "turn.finished")])
        self.assertAlmostEqual(observed["costUsd"], 0.35)

    def test_shared_pool_and_task_costs_must_agree_even_when_tokens_match(self):
        rows = [
            event(1, "task.created", {}), event(2, "turn.started", {}, turn=1),
            event(3, "budget.usage", {"source": "engine", "added": {"tokens": 12, "usd": 0.02},
                                      "models": [{"model": "exact-id"}]}, turn=1),
            event(4, "budget.pool_usage", {"delta": {"tokens": 12, "knownUsd": 0.01, "usd": 0.01}}),
            event(5, "turn.finished", {}, turn=1),
        ]
        receipt = {"knownTokens": 12, "knownUsd": 0.01, "tokensComplete": True, "usdComplete": True}
        observed = accounting(rows, "desk-campaign", "exact-id", receipt)
        self.assertEqual(observed["knownUsd"], 0.01)
        self.assertIsNone(observed["costUsd"])
        self.assertIn("task usage and shared pool cost disagree or are incomplete", observed["incomplete"])

    def test_balanced_duplicate_and_unattributed_usage_withholds_cost(self):
        def charge(seq, source):
            return event(seq, "budget.usage", {
                "source": source, "added": {"tokens": 10, "usd": 0.01},
                "models": [{"model": "exact-id"}],
            }, turn=1)

        rows = [
            event(1, "task.created", {}), event(2, "turn.started", {}, turn=1),
            charge(3, "engine"),
            event(4, "runtime.auxiliary_started", {"role": "review"}, turn=1),
            event(5, "runtime.auxiliary_started", {"role": "review"}, turn=1),
            charge(6, "engine"),
            event(7, "runtime.auxiliary_finished", {"role": "review", "ok": True}, turn=1),
            charge(8, "unknown"),
            event(9, "turn.finished", {}, turn=1),
            event(10, "budget.pool_usage", {"delta": {"tokens": 30, "knownUsd": 0.03, "usd": 0.03}}),
        ]
        pool = {"knownTokens": 30, "knownUsd": 0.03, "tokensComplete": True, "usdComplete": True}
        observed = accounting(rows, "desk-campaign", "exact-id", pool)
        self.assertEqual(sum(item["tokens"] for item in observed["inferenceAttempts"]), 30)
        self.assertIsNone(observed["costUsd"])
        self.assertTrue(any("seq 6 attributed to 2" in reason for reason in observed["incomplete"]))
        self.assertTrue(any("seq 8 attributed to 0" in reason for reason in observed["incomplete"]))

    def test_automatic_arm_requires_native_join_delivery_and_no_fake_solo(self):
        owner = "desk-campaign"
        case = Case("simple", 31)
        rows = [
            event(1, "plan.declared", {"automatic": {}, "nodes": [
                {"id": "produce"}, {"id": "join", "combine": True, "after": ["produce"]},
            ]}),
            event(2, "worker.spawned", {"node": "join", "toolId": "wait",
                                       "combine": {"merged": [{"node": "produce", "to": "input-commit"}]}}),
            event(3, "plan.node", {"node": "produce", "accepted": {"commit": "input-commit"}}),
            event(4, "plan.node", {"node": "join", "accepted": {"commit": "abc"}}),
        ]
        self.assertTrue(workflow_issues(rows, owner, "solo", case, lambda *_: True))
        self.assertIn("native scheduler", workflow_issues(rows, owner, "fixed", case, lambda *_: True)[0])
        rows[1]["payload"]["toolId"] = "plan.auto-advance"
        self.assertEqual(workflow_issues(rows, owner, "fixed", case, lambda *_: True), [])
        self.assertTrue(workflow_issues(rows, owner, "fixed", case, lambda *_: False))
        self.assertTrue(workflow_issues(rows, owner, "revision", case, lambda *_: True))

    def test_no_paired_result_when_an_arm_is_missing_or_unknown(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            protocol = {"arms": ["solo", "delegation", "fixed", "revision"]}
            write_json(directory / "campaign.json", {"protocol": protocol, "jobs": [
                {"case": "simple-31", "arm": arm, "folder": arm} for arm in protocol["arms"]
            ]})
            for arm in protocol["arms"][:-1]:
                (directory / arm).mkdir()
                write_json(directory / arm / "result.json", {
                    "case": "simple-31", "arm": arm, "base": "sealed-test-base",
                    "outcome": "pass", "elapsedSeconds": 1, "interventions": [], "accounting": {"costUsd": 1},
                })
            report = report_campaign(directory)
            self.assertEqual(report["status"], "incomplete")
            self.assertFalse(report["pairedMeanDifferences"])
            self.assertEqual(report["missing"], [{"case": "simple-31", "arm": "revision", "reason": "not run"}])

    def test_known_prior_expense_is_carried_and_an_unknown_receipt_refused(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "prior.json"
            prior = {
                "terminationConfirmed": True,
                "nativePool": {"tokens": 120000, "knownTokens": 128000, "tokensComplete": True,
                               "usdComplete": True, "knownUsd": 0.08},
                "accounting": {"knownTokens": 128000, "costUsd": 0.08},
            }
            write_json(path, prior)
            self.assertEqual(carried_expense([path])[0]["costUsd"], 0.08)
            other = path.with_name("other.json")
            write_json(other, prior)
            with self.assertRaisesRegex(Exception, "supplied twice"):
                carried_expense([path, other])
            prior["finalPool"] = prior.pop("nativePool") | {"knownUsd": 0.12}
            prior["accounting"]["costUsd"] = 0.12
            write_json(other, prior)
            self.assertEqual([row["costUsd"] for row in carried_expense([path, other])], [0.08, 0.12])
            prior["accounting"]["costUsd"] = None
            write_json(other, prior)
            with self.assertRaisesRegex(Exception, "incomplete spend"):
                carried_expense([path, other])

    def test_preregistration_admits_no_assignment_and_refuses_changed_input(self):
        protocol = PROTOCOL_PATH.with_name("termorcharness-orchestration-240k.json")
        self.assertEqual(schedule(json.loads(protocol.read_text())),
                         schedule(json.loads(PROTOCOL_PATH.read_text())))
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            binary = directory / "termorcharnessd"
            binary.write_bytes(b"frozen daemon")
            config = {"codex": str(binary)}
            args = SimpleNamespace(binary=binary, profile=None, approval_files=True, protocol=protocol,
                                   prior_receipt=[], preregister=directory / "manifest.json",
                                   frozen_manifest=None)
            with patch("orchestration_campaign.preflight", return_value={"liveReady": True, "evidenceDir": "/tmp/a"}) as ready, \
                    patch("orchestration_campaign.load_profile", return_value=config), \
                    patch("orchestration_campaign.version", return_value="test"), \
                    patch("orchestration_campaign.start_campaign", return_value=0) as start, \
                    patch("builtins.print"):
                self.assertEqual(campaign(args), 0)
                start.assert_not_called()
                manifest = json.loads(args.preregister.read_bytes())
                self.assertEqual(manifest["protocol"]["budget"], {"tokens": 240000, "usd": 3.0, "seconds": 420})
                self.assertEqual(manifest["availableAtStartUsd"], 144)
                args.frozen_manifest, args.preregister = args.preregister, None
                ready.return_value["evidenceDir"] = "/tmp/b"
                self.assertEqual(campaign(args), 0)
                start.assert_called_once()
                start.reset_mock()
                binary.write_bytes(b"different daemon")
                with self.assertRaisesRegex(Exception, "differ from the preregistered manifest"):
                    campaign(args)
                start.assert_not_called()

    def test_operator_file_binds_exact_card_and_cannot_be_replaced(self):
        with tempfile.TemporaryDirectory() as temporary:
            request = Path(temporary) / "one.request.json"
            card = {"id": "card-42", "input": {"proposalId": "evidence"}}
            keep = {"card": card, "fingerprint": approval_fingerprint(card),
                    "deadlineUnix": time.time() + 30}
            write_json(request, keep)
            receipt = write_operator_decision(request, "deny")
            self.assertEqual(json.loads(decision_path(request).read_text()), receipt)
            with self.assertRaises(FileExistsError):
                write_operator_decision(request, "allow")
            keep["card"]["input"]["proposalId"] = "other"
            write_json(request, keep)
            with self.assertRaisesRegex(Exception, "was changed"):
                write_operator_decision(request, "allow")

    def test_expired_operator_card_is_retained_with_wait_and_stops_new_assignments(self):
        with tempfile.TemporaryDirectory(dir="/tmp") as temporary:
            directory = Path(temporary)
            card = {"id": "card-42", "taskId": "desk-campaign", "name": "plan_tasks",
                    "input": {"proposalId": "sealed-scope"}}
            rpc = SimpleNamespace(deadline=time.monotonic())
            interventions = []
            with patch("orchestration_campaign.answer") as answer, patch("builtins.print"):
                with self.assertRaisesRegex(OperatorApprovalError, "did not answer"):
                    handle_operator_approval(card, rpc, directory, True, interventions)
                answer.assert_not_called()
            request_path, = (directory / "approvals").glob("*.request.json")
            self.assertEqual(json.loads(request_path.read_bytes())["card"], card)
            self.assertFalse(decision_path(request_path).exists())
            self.assertEqual(interventions[0]["state"], "unresolved")
            open_seconds = interventions[0]["waitSeconds"]
            self.assertGreaterEqual(open_seconds, 0)
            with self.assertRaisesRegex(Exception, "deadline"):
                write_operator_decision(request_path, "deny")

            protocol = json.loads(PROTOCOL_PATH.read_text())
            order = schedule(protocol)[:2]
            jobs = [{"case": case.id, "arm": arm, "folder": f"{index:03}-{arm}"}
                    for index, (case, arm) in enumerate(order, 1)]
            args = SimpleNamespace(run=directory / "s", binary=None, approval_files=True)
            manifest = {"protocol": protocol, "configuration": {"codex": "dummy"}, "binaryHashes": {},
                        "codexVersion": "test", "jobs": jobs, "priorAttempts": [], "stopOnTokenLimit": False}

            def assign(_binary, _protocol, _profile, path, case, arm, _approval_files):
                path.mkdir()
                result = {"case": case.id, "arm": arm, "base": "fixture", "outcome": "incomplete",
                          "operatorApprovalBlocked": True, "error": "the operator did not answer",
                          "operatorWaitSeconds": open_seconds, "interventions": interventions,
                          "accounting": {"costUsd": 0.08}}
                write_json(path / "result.json", result)
                return result

            with patch("orchestration_campaign.assignment", side_effect=assign) as run, \
                    patch("orchestration_campaign.version", return_value="test"), patch("builtins.print"):
                self.assertEqual(start_campaign(args, order, manifest), 2)
                run.assert_called_once()
            summary = json.loads((args.run / "analysis.json").read_bytes())
            self.assertIn("discretionary operator approval", summary["campaignStop"])
            self.assertEqual(summary["knownSpendUsd"], 0.08)
            self.assertTrue(summary["spendComplete"])
            self.assertEqual(summary["missing"][0]["operatorWaitSeconds"], open_seconds)
            self.assertEqual(summary["missing"][1]["reason"], "not run")

    def test_bootstrap_does_not_approve_unexpected_trust_scope(self):
        card = {"taskId": "desk-campaign", "kind": "trust", "name": "project", "input": {
            "project": "/repo", "declarations": [{"kind": "skill", "name": "campaign-budget", "source": GATE}]
        }}
        self.assertTrue(safe_bootstrap_card(card, Path("/repo"), "desk-campaign"))
        card["input"]["declarations"].append({"kind": "mcp", "name": "other"})
        self.assertFalse(safe_bootstrap_card(card, Path("/repo"), "desk-campaign"))


@unittest.skipUnless(os.environ.get("TERMORCHARNESS_CAMPAIGN_NATIVE_TEST"), "requires opt-in native termorcharnessd smoke test")
class NativeGateTest(unittest.TestCase):
    def standalone_fake(self, root, scenario=""):
        release = ROOT / "crates/termorcharness-engine-codex/src/release.rs"
        version = next(line.split('"')[1] for line in release.read_text().splitlines()
                       if line.startswith("pub const CODEX_VERSION:"))
        source = (ROOT / "crates/termorcharness-engine-codex/tests/fake_app_server.py").read_text()
        prelude = (
            f"#!{sys.executable}\nimport os, sys\n"
            f"os.environ.update(FAKE_VERSION={version!r}, FAKE_LOG=os.devnull, FAKE_SIGNED_IN='1')\n"
            "if '--version' in sys.argv:\n"
            "    print('codex-cli ' + os.environ['FAKE_VERSION'])\n"
            "    sys.exit(0)\n"
        )
        if scenario:
            source = source.replace('if __name__ == "__main__":', scenario + '\nif __name__ == "__main__":')
        program = root / "codex"
        # Seatbelt exposes the admitted executable, so embed the existing fixture
        # there instead of requiring read access to the source directory.
        program.write_text(prelude + source)
        program.chmod(0o700)
        return {"codex": str(program), "codexHome": str(root / "codex-home")}

    def test_native_budget_trust_gate_precedes_any_engine_turn(self):
        binary = Path(os.environ["TERMORCHARNESS_CAMPAIGN_NATIVE_TEST"]).resolve()
        with tempfile.TemporaryDirectory(prefix="esc-smoke-", dir="/tmp") as temporary:
            root = Path(temporary)
            profile = self.standalone_fake(root)
            repo, _ = make_repo(root / "repo", Case("simple", 31))
            run = root / "run"
            run.mkdir()
            owner = "desk-campaign"
            with daemon(binary, run, arm_flags("solo"), profile, time.monotonic() + 30) as (rpc, data):
                check_host(rpc)
                rpc.call("harness_start", {"taskId": owner, "repo": str(repo), "engine": "codex",
                         "placement": "worktree", "workers": False, "permissionMode": "auto",
                         "consigne": "Scripted smoke test.", "attachments": []})
                recording = []
                receipt = budget_gate(rpc, data, repo, owner, {"tokens": 100000, "usd": 2}, recording)
                self.assertEqual(receipt["tokens"], 100000)
                def turn_observed(snapshot):
                    rows = events(data)
                    started = select(rows, "turn.started", owner)
                    if started:
                        return started
                    terminal = next((task for task in snapshot["tasks"]
                                     if task["state"] in ("closed", "failed", "idle")), None)
                    if terminal is not None:
                        self.fail(f"scripted engine ended before a turn was recorded: {terminal}")
                    return None
                started = wait_snapshot(rpc, turn_observed)
                self.assertTrue(close_tasks(rpc))
                budget = select(events(data), "budget.pool_set", owner)[0]["seq"]
                self.assertTrue(all(row["seq"] > budget for row in started))

    @unittest.skipUnless(sys.platform.startswith("linux"), "fixture uses the Linux system Python")
    def test_a_real_long_python_preparation_keeps_the_daemon_and_data_after_timeout(self):
        binary = Path(os.environ["TERMORCHARNESS_CAMPAIGN_NATIVE_TEST"]).resolve()
        with tempfile.TemporaryDirectory(prefix="esc-pyhold-", dir="/tmp") as temporary:
            root = Path(temporary)
            tools = root / "bin"
            tools.mkdir()
            entered, release = root / "entered", root / "release"
            python = tools / "python3.14"
            python.write_text(
                "#!/bin/sh\n"
                f"if [ \"$2\" = '-m' ] && [ \"$3\" = 'venv' ]; then /usr/bin/touch '{entered}'; "
                f"while [ ! -f '{release}' ]; do /usr/bin/sleep 0.1; done; exit 1; fi\n"
                "exec /usr/bin/python3 \"$@\"\n"
            )
            python.chmod(0o700)
            run = root / "run"
            run.mkdir()
            with patch.dict(os.environ, {"PATH": f"{tools}:{os.environ['PATH']}"}, clear=False):
                with daemon(binary, run, arm_flags("solo"), None, time.monotonic() + 45) as (rpc, data):
                    try:
                        deadline = time.monotonic() + 15
                        while not entered.exists() and time.monotonic() < deadline:
                            time.sleep(0.05)
                        self.assertTrue(entered.exists(), "Python preparation never reached the held venv")
                        # A timed-out RPC may still receive its late reply: never reuse that connection.
                        with (run / "timeout-probe.jsonl").open("w") as traffic:
                            probe = Rpc(data / "termorcharnessd.sock", traffic, time.monotonic() + 3)
                            try:
                                with self.assertRaisesRegex(ShutdownUncertain, "preserve"):
                                    shutdown_daemon(probe, SimpleNamespace(pid=0), run, timeout=0.2)
                            finally:
                                probe.close()
                        self.assertTrue(data.exists())
                        rpc.deadline = time.monotonic() + 3
                        self.assertTrue(rpc.call("server_version"))
                    finally:
                        release.touch()

    def test_native_verified_checkpoint_is_actually_applied_and_graded(self):
        for arm in ("solo", "fixed"):
            with self.subTest(arm=arm):
                self.check_native_delivery(arm)

    def test_native_revision_returns_before_approval_and_delivers_both_corpora(self):
        for family in ("independent", "late"):
            with self.subTest(family=family):
                self.check_native_delivery("revision", family)

    def check_native_delivery(self, arm, family="simple"):
        binary = Path(os.environ["TERMORCHARNESS_CAMPAIGN_NATIVE_TEST"]).resolve()
        case = Case(family, 31)
        codes = {f"campaign-write-{name}": f"termorcharness.write_file({name!r}, {content!r})"
                 for name, content in (case.parts() | case.discovery()).items()}
        nodes = [{"id": Path(name).stem, "title": f"Produce {name}", "prompt": f"campaign-write-{name}"}
                 for name in case.parts()]
        nodes.append({"id": "check", "title": "Check combined tree", "prompt": "campaign-check-fixture",
                      "after": [node["id"] for node in nodes], "combine": True})
        scenario = f"""
def run_turn(thread, turn, prompt):
    global tools_sent
    if raw_events and not tools_sent:
        tools_sent = True
        send({{"method":"rawResponseItem/completed","params":{{"threadId":thread,"turnId":turn,"item":tool_list()}}}})
    if prompt.startswith("Review the completed work independently"):
        text = '{{"status":"ready","summary":"Scripted mechanical reviewer."}}'
    elif 'campaign-declare-fixture' in prompt:
        ask("test-plan", "item/tool/call", {{"threadId":thread,"turnId":turn,"callId":"plan",
             "tool":"plan_tasks","arguments":{{"tasks":{nodes!r}}}}})
        text = {CONTINUE!r}
    elif prompt.startswith("campaign-revision-fixture:"):
        ask("test-revision", "item/tool/call", {{"threadId":thread,"turnId":turn,"callId":"revision",
             "tool":"plan_tasks","arguments":json.loads(prompt.split(":", 1)[1])}})
        text = {CONTINUE!r}
    elif 'campaign-check-fixture' in prompt or 'campaign-submit-fixture' in prompt:
        text = {SUBMIT!r}
    else:
        codes = {codes!r}
        code = next((code for name, code in codes.items() if name in prompt), codes["campaign-write-alpha.txt"])
        ask("test-tool", "item/tool/call", {{"threadId":thread,"turnId":turn,"callId":"tool",
             "tool":"run_code","arguments":{{"code": code}}}})
        text = {SUBMIT!r}
    send({{"method":"item/completed","params":{{"threadId":thread,"turnId":turn,
          "item":{{"type":"agentMessage","id":"m","text":text}}}}}})
    send({{"method":"thread/tokenUsage/updated","params":{{"threadId":thread,"turnId":turn,
          "tokenUsage":{{"last":{{"inputTokens":10,"outputTokens":2}}}}}}}})
    send({{"method":"turn/completed","params":{{"threadId":thread,
          "turn":{{"id":turn,"status":"completed","items":[]}}}}}})
"""
        with tempfile.TemporaryDirectory(prefix="esc-smoke-", dir="/tmp") as temporary:
            root = Path(temporary)
            profile = self.standalone_fake(root, scenario)
            repo, base = make_repo(root / "repo", case)
            run = root / "run"
            run.mkdir()
            owner = "desk-campaign"
            with daemon(binary, run, arm_flags(arm), profile, time.monotonic() + 90) as (rpc, data):
                start = {
                    "taskId": owner, "repo": str(repo), "engine": "codex", "placement": "worktree",
                    "workers": arm != "solo", "permissionMode": "auto",
                    "consigne": "campaign-declare-fixture" if arm != "solo" else "Scripted mechanical verification.",
                    "model": "gpt-6.1-sol",
                    "attachments": [], "runtime": {"context": False, "verify": True},
                }
                if arm == "solo":
                    start.update(review=native_review(case), requestReview=True)
                rpc.call("harness_start", start)
                recording = []
                budget_gate(rpc, data, repo, owner, {"tokens": 100000, "usd": 2}, recording)
                final_turn = 1
                if arm != "solo":
                    phase_finished(rpc, data, owner, arm, 1, CONTINUE, recording, run, True)
                    with self.assertRaises(FileNotFoundError):
                        (repo / "alpha.txt").read_bytes()
                    if arm == "revision":
                        proof = next(row["payload"]["accepted"] for row in select(events(data), "plan.node", owner)
                                     if row["payload"]["node"] == "check" and row["payload"].get("accepted"))
                        node = {"id": "discovery", "title": "Check the discovery",
                                "prompt": "campaign-write-compat.txt" if case.discovery() else "campaign-check-fixture",
                                "after": ["check"], "combine": True}
                        revision = {"revision": {"plan": "p1", "evidence": {"node": "check", "checkpoint": proof["commit"],
                                    "intentSeq": proof["intentSeq"]}, "task": node, "reason": "Stage 2 requirement",
                                    "scope": "Create compat.txt" if case.discovery() else "Read-only check",
                                    "expectedEvidence": "Verified stage 2 fixture tree"}}
                        rpc.call("harness_send", {"taskId": owner, "consigne": "campaign-revision-fixture:" +
                                                  json.dumps(revision), "attachments": []})

                        def card_after_turn(snapshot):
                            if any(t["taskId"] == owner and t["state"] == "idle" for t in snapshot["tasks"]):
                                return next((card for card in snapshot["cards"] if card["name"] == "plan_tasks"), None)
                            return None

                        card = wait_snapshot(rpc, card_after_turn)
                        self.assertTrue(card["id"].startswith("plan-revision:"))
                        self.assertFalse(select(events(data), "plan.revised", owner))
                        approval = {"cardId": card["id"], "decision": "allow", "scope": "once"}
                        rpc.call("harness_answer", approval)
                        rpc.call("harness_answer", approval)
                        phase_finished(rpc, data, owner, arm, 2, CONTINUE, recording, run, True)
                        self.assertEqual(len(select(events(data), "plan.revised", owner)), 1)
                        self.assertEqual(len([e for e in select(events(data), "permission.decided", owner)
                                              if e["payload"].get("cardId") == card["id"]]), 1)
                    assembly = materialize_submission(rpc, data, repo, owner, case, run)
                    self.assertEqual(assembly["proposal"]["candidate"], assembly["materialized"]["commit"])
                    rpc.call("harness_send", {"taskId": owner, "consigne": "campaign-submit-fixture",
                                              "attachments": [], "review": native_review(case), "requestReview": True})
                    final_turn = 3 if arm == "revision" else 2
                finished = phase_finished(rpc, data, owner, arm, final_turn, SUBMIT, recording, run, True)
                submitted = verify_submission(rpc, data, repo, owner, case, finished, run, base)
                self.assertEqual(submitted["applied"]["commit"], submitted["commit"])
                for name, content in (case.parts() | case.discovery()).items():
                    self.assertEqual((repo / name).read_text(), content)
                self.assertTrue(close_tasks(rpc))


if __name__ == "__main__":
    unittest.main()
