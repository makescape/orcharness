"""Tests of the comparison bench (PRD 04), without Harbor, Docker, a model or a real key.

    cargo build && python3 -I -B -m unittest discover -s bench -t bench

The Harbor modules the adapter imports are replaced by stubs. The simulated task runs the
adapter's real install, run and post-run steps with a local stand-in for the task container
(bash in a temporary directory) and the built `target/debug/leanharness` against a local
HTTP mock of the Messages API, then collects the trial and writes the report.
"""

import asyncio
import json
import os
import shlex
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import types
import unittest
import urllib.error
import urllib.request
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path, PurePosixPath

HERE = Path(__file__).resolve().parent
REPO = HERE.parent
FAKE_KEY = "sk-ant-api03-FAKE-bench-0123456789"
TOKEN = "relay-token-FAKE-0123456789abcdef0123456789"


def install_harbor_stubs() -> None:
    def module(name: str, **attrs) -> None:
        mod = types.ModuleType(name)
        mod.__dict__.update(attrs)
        sys.modules[name] = mod

    class AgentCapabilities:
        def __init__(self, **kwargs):
            self.__dict__.update(kwargs)

    class NonZeroAgentExitCodeError(Exception):
        pass

    class BaseInstalledAgent:
        def __init__(self, logs_dir=None, model_name=None, extra_env=None, **kwargs):
            self.logs_dir = Path(logs_dir) if logs_dir else None
            self.model_name = model_name
            self.skills_dir = None
            self._extra_env = extra_env or {}

        def _get_env(self, key):
            return self._extra_env.get(key)

        async def ensure_system_dependencies(self, environment, names):
            environment.dependencies = names

        async def exec_as_agent(self, environment, command, env=None, **_):
            # As Harbor's `_exec` (base.py line 1048 in the archived tracebacks): a non-zero exit raises.
            result = await environment.exec(command=command, env=env)
            if result.return_code != 0:
                raise NonZeroAgentExitCodeError(f"Command failed (exit {result.return_code})")
            return result

        async def exec_as_root(self, environment, command, env=None, **_):
            return await environment.exec(command=command, env=env, user="root")

    def with_prompt_template(function):
        return function

    for name in ("harbor", "harbor.agents", "harbor.agents.installed", "harbor.environments",
                 "harbor.models", "harbor.models.agent"):
        module(name)
    module("harbor.agents.capabilities", AgentCapabilities=AgentCapabilities)
    module("harbor.agents.installed.base", BaseInstalledAgent=BaseInstalledAgent,
           NonZeroAgentExitCodeError=NonZeroAgentExitCodeError, with_prompt_template=with_prompt_template)
    module("harbor.environments.base", BaseEnvironment=object)
    module("harbor.models.agent.context", AgentContext=types.SimpleNamespace)


install_harbor_stubs()
sys.path.insert(0, str(HERE))
import bench_results  # noqa: E402
import key_relay  # noqa: E402
import leanharness_agent as agent  # noqa: E402


def line(harness, task, success, tokens, turns=3, journal=None):
    return {"harness": harness, "task_id": task, "success": success, "turns": turns,
            "input_tokens": tokens, "output_tokens": 0, "cache_read_tokens": 0, "cache_write_tokens": 0,
            "cost_usd": tokens / 1e6, "duration_s": 10.0, "tool_errors": 0, "journal": journal,
            "infra_error": None}


class PureParts(unittest.TestCase):
    def test_launch_command_execs_leanharness_without_the_key_or_the_task(self):
        command = agent.launch_command(model="claude-opus-5-5", max_tool_calls=7, cache=False,
                                       skills_dir="/skills", relay="10.0.0.1:8787")
        self.assertIn("&& exec /installed-agent/leanharness/leanharness run --task-file", command)
        # The tool-call limit binds, as termorcharness's: one request more is never reached.
        self.assertIn("--max-tool-calls 7 --max-turns 8", command)
        self.assertIn("--no-cache", command)
        self.assertIn("--base-url http://10.0.0.1:8787 ", command)
        # The container is the isolation (no bubblewrap under Docker); the relay speaks plain HTTP.
        self.assertIn("--sandbox none --allow-plain-http", command)
        self.assertIn('--workdir "$PWD"', command)
        # The guard names the variable; only `exec`'s arguments matter here.
        self.assertNotIn("ANTHROPIC_API_KEY", command.split("&& exec ")[1])

    def test_relay_port_alone_goes_through_the_default_gateway(self):
        with tempfile.TemporaryDirectory() as tmp:
            route = Path(tmp) / "route"
            route.write_text("Iface\tDestination\tGateway\tFlags\n"
                             "eth0\t000011AC\t00000000\t0001\n"
                             "eth0\t00000000\t010011AC\t0003\n")
            agent.ROUTE, agent.REMOTE, agent.LOGS = str(route), PurePosixPath(tmp), PurePosixPath(tmp)
            self.addCleanup(setattr, agent, "ROUTE", "/proc/net/route")
            self.addCleanup(setattr, agent, "REMOTE", PurePosixPath("/installed-agent/leanharness"))
            self.addCleanup(setattr, agent, "LOGS", PurePosixPath("/logs/agent"))
            # A stand-in binary that prints its --base-url.
            (Path(tmp) / "leanharness").write_text('#!/bin/sh\nwhile [ "$1" != --base-url ]; do shift; done; echo "$2"\n')
            (Path(tmp) / "leanharness").chmod(0o755)
            command = agent.launch_command(model="m", max_tool_calls=1, cache=True, skills_dir=None, relay="8787")
            done = asyncio.run(LocalEnvironment(Path(tmp)).exec(command, env={"ANTHROPIC_API_KEY": "token"}))
            self.assertEqual(done.return_code, 0, done.stderr)
            self.assertEqual((Path(tmp) / "leanharness.txt").read_text(), "http://172.17.0.1:8787\n")
            route.write_text("Iface\tDestination\tGateway\tFlags\n")
            done = asyncio.run(LocalEnvironment(Path(tmp)).exec(command, env={"ANTHROPIC_API_KEY": "token"}))
            self.assertEqual(done.return_code, 96)

    def test_without_a_ptrace_scope_leanharness_never_starts(self):
        with tempfile.TemporaryDirectory() as tmp:
            yama = Path(tmp) / "ptrace_scope"
            agent.YAMA, agent.REMOTE, agent.LOGS = str(yama), PurePosixPath(tmp), PurePosixPath(tmp)
            self.addCleanup(setattr, agent, "YAMA", "/proc/sys/kernel/yama/ptrace_scope")
            self.addCleanup(setattr, agent, "REMOTE", PurePosixPath("/installed-agent/leanharness"))
            self.addCleanup(setattr, agent, "LOGS", PurePosixPath("/logs/agent"))
            (Path(tmp) / "leanharness").write_text("#!/bin/sh\necho started\n")
            (Path(tmp) / "leanharness").chmod(0o755)
            command = agent.launch_command(model="m", max_tool_calls=1, cache=True, skills_dir=None, relay="h:1")
            for scope, code in ((None, 95), ("0", 95), ("1", 0), ("3", 0)):
                if scope is not None:
                    yama.write_text(scope + "\n")
                done = asyncio.run(LocalEnvironment(Path(tmp)).exec(command, env={"ANTHROPIC_API_KEY": "token"}))
                self.assertEqual(done.return_code, code, scope)
                expected = "started\n" if code == 0 else "refusing to start"
                self.assertIn(expected, (Path(tmp) / "leanharness.txt").read_text())

    def test_a_task_played_twice_is_refused(self):
        twice = [line("leanharness", "t0", False, 1), line("leanharness", "t0", True, 1)]
        term = [line("termorcharness", "t0", True, 1)]
        # Whatever their order, two verdicts for one task never reach the report.
        for lean in (twice, twice[::-1]):
            with self.assertRaisesRegex(ValueError, "several trials for leanharness/t0"):
                bench_results.report([lean, term])
        ok, message = bench_results.repro(twice, [line("leanharness", "t0", True, 1)])
        self.assertFalse(ok)
        self.assertIn("leanharness/t0", message)

    def test_the_adapter_needs_a_relay(self):
        for relay in (None, "", "host", "a b:1", "h:x"):
            with self.assertRaises(ValueError):
                agent.LeanharnessAgent(bin_dir="/bin", relay=relay)
        # Harbor decodes `--ak relay=8787` as JSON: an int.
        self.assertEqual(agent.LeanharnessAgent(bin_dir="/bin", relay=8787).relay, "8787")

    def test_jsonl_lines_split_on_newlines_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "j.jsonl"
            path.write_text(json.dumps({"text": "a b"}, ensure_ascii=False) + "\n" + '{"n": 2}\n',
                            encoding="utf-8")
            self.assertEqual(bench_results.read_jsonl(path), [{"text": "a b"}, {"n": 2}])

    def test_a_report_without_a_comparable_task_is_an_error(self):
        lean = [line("leanharness", "t0", False, 1)]
        lean[0]["infra_error"] = "NoJournal"
        term = [line("termorcharness", "t0", True, 1)]
        with self.assertRaisesRegex(ValueError, "no task judged"):
            bench_results.report([lean, term])
        with tempfile.TemporaryDirectory() as tmp:
            files = []
            for name, rows in (("a", lean), ("b", term)):
                files.append(Path(tmp) / f"{name}.jsonl")
                files[-1].write_text("".join(json.dumps(r) + "\n" for r in rows))
            done = subprocess.run([sys.executable, "-I", str(HERE / "bench_results.py"), "report", *map(str, files)],
                                  capture_output=True, text=True, timeout=30)
        self.assertEqual((done.returncode, done.stdout), (1, ""))
        self.assertIn("no task judged", done.stderr)

    def test_repro_needs_the_same_harness_and_common_judged_tasks(self):
        run = lambda harness, tasks, n: [line(harness, t, i < n, 1) for i, t in enumerate(tasks)]  # noqa: E731
        ten = [f"t{i}" for i in range(10)]
        self.assertFalse(bench_results.repro([], [])[0])
        self.assertFalse(bench_results.repro(run("leanharness", ten, 5), run("termorcharness", ten, 5))[0])
        self.assertFalse(bench_results.repro(run("leanharness", ten[:5], 5), run("leanharness", ten[5:], 5))[0])
        # A full run against a one-task ONLY run: never reproducible, even on their common task.
        ok, message = bench_results.repro(run("leanharness", ten, 1), run("leanharness", ten[:1], 1))
        self.assertFalse(ok)
        self.assertIn("périmètres différents", message)
        # Successes of trials with an infrastructure error do not count...
        first, second = run("leanharness", ten, 6), run("leanharness", ten, 5)
        first[5]["infra_error"] = "NonZeroAgentExitCodeError"
        ok, message = bench_results.repro(first, second)
        self.assertTrue(ok, message)
        self.assertIn("sur 9 tâches communes : 5 puis 5", message)
        # ...but enough unjudged tasks to exceed the tolerance leave the check incomplete.
        first[6]["infra_error"] = "NonZeroAgentExitCodeError"
        ok, message = bench_results.repro(first, second)
        self.assertFalse(ok)
        self.assertIn("incomplet : selon 2 tâche(s) non jugée(s), l'écart irait de 0 à 2", message)
        # A task unjudged on one side only moves the gap one way: known to stay within tolerance.
        first, second = run("leanharness", ten, 5), run("leanharness", ten, 4)
        first[9]["infra_error"] = "ApiError"
        second[9]["success"] = True
        ok, message = bench_results.repro(first, second)
        self.assertTrue(ok, message)

    def test_a_job_played_elsewhere_is_checked_against_the_contract(self):
        with tempfile.TemporaryDirectory() as tmp:
            job = Path(tmp)
            fake_termorch_trial(job, "task-a", reward=1.0)
            expected = {"agent.model_name": "anthropic/claude-opus-5-5", "agent.kwargs.max_tool_calls": "300",
                        "agent.kwargs.engine": "claude", "agent.kwargs.claude_auth": "api-key",
                        "agent.kwargs.turn_timeout": "9000", "agent.kwargs.claude_version": "1.0.0",
                        "agent_timeout_multiplier": "0.3125"}
            self.assertEqual(bench_results.contract_gaps(job, expected), [])
            expected["agent.kwargs.max_tool_calls"] = "2000"
            [gap] = bench_results.contract_gaps(job, expected)
            self.assertIn("agent.kwargs.max_tool_calls = 300, contrat '2000'", gap)
            expected["agent.kwargs.max_tool_calls"] = "300"
            # A setting the contract does not name (here, the effort) is a gap too.
            played = job / "task-a__abc1234/result.json"
            result = json.loads(played.read_text())
            result["config"]["agent"]["kwargs"]["effort"] = "max"
            result["task_checksum"] = "aaa"
            played.write_text(json.dumps(result))
            [gap] = bench_results.contract_gaps(job, expected)
            self.assertIn("agent.kwargs.effort = 'max', hors contrat", gap)
            # A second trial of the same task, and another task version than the other arm's.
            fake_termorch_trial(job / "again", "task-a", reward=0.0)
            shutil.move(job / "again/task-a__abc1234", job / "task-a__def5678")
            reference = job / "lean"
            (reference / "task-a__x").mkdir(parents=True)
            write_result(reference / "task-a__x", "task-a", "leanharness_agent:LeanharnessAgent", 1.0)
            gaps = bench_results.contract_gaps(job, expected, reference)
            self.assertIn("task-a : 2 essais, contrat 1", gaps)
            self.assertIn(f"task-a : task_checksum 'aaa', None dans {reference}", gaps)

    def test_a_last_line_cut_inside_a_multibyte_character_is_dropped(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "j.jsonl"
            path.write_bytes(b'{"n": 1}\n{"text": "' + "é".encode()[:1])
            self.assertEqual(bench_results.read_jsonl(path), [{"n": 1}])
            path.write_bytes(b'{"text": "' + "é".encode()[:1] + b'"}\n{"n": 2}\n')
            with self.assertRaises(UnicodeDecodeError):
                bench_results.read_jsonl(path)

    def test_an_api_failure_is_infrastructure_and_the_stop_reason_is_kept(self):
        with tempfile.TemporaryDirectory() as tmp:
            job = Path(tmp)
            errors = {"relay": "HTTP 502: relay: upstream unreachable", "key": "HTTP 401: invalid x-api-key",
                      "net": "transport error: connection refused", "long": "HTTP 400: prompt is too long"}
            for task, error in errors.items():
                trial = job / f"{task}__abc1234"
                (trial / "agent").mkdir(parents=True)
                (trial / "agent" / "leanharness.jsonl").write_text(
                    json.dumps({"turn": 1, "role": "error", "error": error}) + "\n"
                    + json.dumps({"role": "summary", "stop": "api_error"}) + "\n")
                write_result(trial, task, "leanharness_agent:LeanharnessAgent", 0.0)
            rows = {r["task_id"]: r for r in bench_results.collect("leanharness", job)}
        self.assertEqual({t: r["infra_error"] for t, r in rows.items()},
                         {"relay": "ApiError", "key": "ApiError", "net": "ApiError", "long": None})
        self.assertEqual({r["stop"] for r in rows.values()}, {"api_error"})

    def test_cost_uses_termorcharness_prices_and_never_guesses(self):
        # 1 M of each kind: 4 + 0.20 + 5 + 20.
        self.assertAlmostEqual(bench_results.cost_usd("anthropic/claude-opus-5-5", *[1_000_000] * 4), 29.2)
        self.assertIsNone(bench_results.cost_usd("claude-unknown", 1, 1, 1, 1))

    def test_lean_totals_count_turns_without_a_summary(self):
        lines = [
            {"turn": 1, "role": "assistant", "input_tokens": 10, "output_tokens": 2,
             "cache_read_tokens": 0, "cache_write_tokens": 50},
            {"turn": 1, "role": "tool", "is_error": True},
            {"turn": 2, "role": "assistant", "input_tokens": 5, "output_tokens": 1,
             "cache_read_tokens": 50, "cache_write_tokens": 0},
        ]
        totals = bench_results.lean_totals(lines)
        self.assertEqual((totals["turns"], totals["input_tokens"], totals["cache_read_tokens"],
                          totals["tool_errors"], totals["stop"]), (2, 15, 50, 1, None))

    def test_termorcharness_trial_is_read_from_its_journal(self):
        with tempfile.TemporaryDirectory() as tmp:
            job = Path(tmp)
            fake_termorch_trial(job, "task-a", reward=0.0)
            [row] = bench_results.collect("termorcharness", job)
        self.assertEqual(set(bench_results.FIELDS) - set(row), set())
        self.assertEqual((row["turns"], row["input_tokens"], row["cache_read_tokens"], row["cache_write_tokens"],
                          row["output_tokens"], row["tool_errors"], row["cost_usd"], row["success"]),
                         (2, 30, 100, 70, 9, 1, 0.5, False))

    def test_report_ranks_gaps_and_excludes_infrastructure_errors(self):
        lean = [line("leanharness", f"t{i}", True, 100 * i) for i in range(7)]
        term = [line("termorcharness", f"t{i}", i != 2, 100) for i in range(7)]
        term[6]["infra_error"] = "AgentTimeoutError"
        text = bench_results.report([lean, term])
        self.assertIn("Tâches comparées : 6", text)
        self.assertIn("Tâches exclues : 1 (t6)", text)
        gaps = text.split("## Les 5 tâches au plus gros écart")[1]
        rows = [r.split(" | ")[0].strip("| ") for r in gaps.splitlines() if r.startswith("| t")]
        # t2 first (different verdict), then the largest token gaps.
        self.assertEqual(rows, ["t2", "t5", "t4", "t3", "t0"])
        self.assertIn("| Réussite | 6/6 (100.0 %) | 5/6 (83.3 %) |", text)

    def test_a_time_limit_stays_in_the_comparison_and_a_cut_last_line_is_dropped(self):
        with tempfile.TemporaryDirectory() as tmp:
            job = Path(tmp)
            for task, exception in (("cut", "AgentTimeoutError"), ("lost", "AgentSetupTimeoutError")):
                trial = job / f"{task}__abc1234"
                (trial / "agent").mkdir(parents=True)
                (trial / "agent" / "leanharness.jsonl").write_text(
                    '{"turn": 1, "role": "assistant", "input_tokens": 7}\n{"turn": 2, "role": "assist')
                write_result(trial, task, "leanharness_agent:LeanharnessAgent", 1.0)
                result = json.loads((trial / "result.json").read_text())
                result["exception_info"] = {"exception_type": exception}
                (trial / "result.json").write_text(json.dumps(result))
            cut, lost = bench_results.collect("leanharness", job)
        self.assertEqual((cut["success"], cut["turns"], cut["input_tokens"], cut["infra_error"]), (True, 1, 7, None))
        self.assertEqual(lost["infra_error"], "AgentSetupTimeoutError")

    def test_an_unjudged_trial_or_one_without_a_journal_is_infrastructure(self):
        with tempfile.TemporaryDirectory() as tmp:
            job = Path(tmp)
            for task in ("docker", "guard"):
                (job / f"{task}__abc1234" / "agent").mkdir(parents=True)
                write_result(job / f"{task}__abc1234", task, "leanharness_agent:LeanharnessAgent", 0.0)
            (job / "docker__abc1234" / "agent" / "leanharness.jsonl").write_text("")
            result = json.loads((job / "docker__abc1234" / "result.json").read_text())
            result.update(exception_info={"exception_type": "RuntimeError"}, verifier_result=None)
            (job / "docker__abc1234" / "result.json").write_text(json.dumps(result))
            docker, guard = bench_results.collect("leanharness", job)
        self.assertEqual((docker["infra_error"], guard["infra_error"]), ("RuntimeError", "NoJournal"))

    def test_percentile_and_repro_tolerance(self):
        self.assertEqual(bench_results.percentile(list(range(1, 11)), 90), 9)
        self.assertEqual(bench_results.percentile([None], 90), None)
        run = lambda n: [line("leanharness", f"t{i}", i < n, 1) for i in range(10)]  # noqa: E731
        self.assertTrue(bench_results.repro(run(5), run(6))[0])
        self.assertFalse(bench_results.repro(run(5), run(7))[0])


def fake_termorch_trial(job: Path, task: str, reward: float) -> None:
    trial = job / f"{task}__abc1234"
    (trial / "agent").mkdir(parents=True)
    with closing(sqlite3.connect(trial / "agent" / "journal.sqlite3")) as db:
        db.execute("CREATE TABLE events (seq INTEGER PRIMARY KEY, kind TEXT, payload TEXT)")
        events = [
            ("engine.claude.request", {}), ("engine.claude.request", {}),
            ("kernel.result", {"outcome": {"status": "ok"}}), ("kernel.result", {"outcome": {"status": "error"}}),
            ("budget.usage", {"models": [{"input": 30, "cacheRead": 100, "cacheWrite": 50, "cacheWriteLong": 20,
                                          "output": 9}], "priced": True, "usd": 0.5}),
        ]
        db.executemany("INSERT INTO events (kind, payload) VALUES (?, ?)",
                       [(k, json.dumps(p)) for k, p in events])
        db.commit()
    # The trial's config as Harbor records it, under the contract of contract.env.
    config = {"agent_timeout_multiplier": 0.3125, "agent_setup_timeout_multiplier": 5.0,
              "agent": {"name": "termorcharness_agent:TermorcharnessAgent", "model_name": "anthropic/claude-opus-5-5",
                        "kwargs": {"engine": "claude", "claude_auth": "api-key", "max_tool_calls": 300,
                                   "turn_timeout": 9000, "claude_version": "1.0.0", "bin_dir": "/opt/termorch"}}}
    write_result(trial, task, "termorcharness_agent:TermorcharnessAgent", reward, config=config)


def write_result(trial: Path, task: str, agent_name: str, reward: float, agent_result=None, config=None) -> None:
    (trial / "result.json").write_text(json.dumps({
        "task_name": f"terminal-bench/{task}",
        "config": {"agent": {"name": agent_name, "model_name": "anthropic/claude-opus-5-5"}} | (config or {}),
        "agent_result": agent_result or {},
        "verifier_result": {"rewards": {"reward": reward}},
        "exception_info": None,
        "agent_execution": {"started_at": "2026-12-01T10:00:00Z", "finished_at": "2026-12-01T10:01:30Z"},
    }))


class MockApi(BaseHTTPRequestHandler):
    """Messages API stand-in: answers `responses` in order and records each request."""

    responses: list = []
    requests: list = []

    def do_POST(self):  # noqa: N802
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        MockApi.requests.append({"key": self.headers.get("x-api-key"), "body": body})
        reply = json.dumps(MockApi.responses[min(len(MockApi.requests), len(MockApi.responses)) - 1]).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(reply)))
        self.end_headers()
        self.wfile.write(reply)

    def log_message(self, *args):
        pass


class LocalEnvironment:
    """The task container, played by bash in `workdir`; uploads are plain copies."""

    def __init__(self, workdir: Path):
        self.workdir = workdir
        self.envs = []

    async def exec(self, command, env=None, user=None, **_):
        self.envs.append(env or {})
        base = {k: os.environ[k] for k in ("PATH", "HOME", "LANG") if k in os.environ}
        done = subprocess.run(["bash", "-c", command], cwd=self.workdir, env={**base, **(env or {})},
                              capture_output=True, text=True, timeout=60)
        return types.SimpleNamespace(return_code=done.returncode, stdout=done.stdout, stderr=done.stderr)

    async def upload_file(self, source, target):
        Path(target).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(source, target)


def usage(i, o, r, w):
    return {"input_tokens": i, "output_tokens": o, "cache_read_input_tokens": r, "cache_creation_input_tokens": w}


def tool_use(command):
    return {"content": [{"type": "tool_use", "id": "tu_1", "name": "bash", "input": {"command": command}}],
            "stop_reason": "tool_use", "usage": usage(100, 20, 0, 500)}


class SimulatedTask(unittest.TestCase):
    def play(self, responses, max_tool_calls):
        """One trial of the simulated task: the adapter's install, run and post-run steps, with
        leanharness against the mock API through the key relay, which alone holds the key.
        Returns (root, job, trial, workdir, context)."""
        binary = Path(os.environ.get("LEANHARNESS_BIN", REPO / "target" / "debug" / "leanharness"))
        self.assertTrue(binary.is_file(), f"{binary} absent : lancer `cargo build` d'abord")
        MockApi.requests, MockApi.responses = [], responses
        server = ThreadingHTTPServer(("127.0.0.1", 0), MockApi)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        relay = key_relay.serve("127.0.0.1:0", FAKE_KEY, TOKEN, f"http://127.0.0.1:{server.server_port}")
        threading.Thread(target=relay.serve_forever, daemon=True).start()
        self.addCleanup(relay.server_close)
        self.addCleanup(relay.shutdown)
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        workdir, job = root / "app", root / "jobs" / "sim-leanharness"
        trial = job / "hello-sim__abc1234"
        workdir.mkdir()
        (root / "bin").mkdir()
        shutil.copy(binary, root / "bin" / "leanharness")
        agent.REMOTE, agent.LOGS = PurePosixPath(root / "installed"), PurePosixPath(trial / "agent")
        self.addCleanup(setattr, agent, "REMOTE", PurePosixPath("/installed-agent/leanharness"))
        self.addCleanup(setattr, agent, "LOGS", PurePosixPath("/logs/agent"))
        lean = agent.LeanharnessAgent(
            logs_dir=trial / "agent", model_name="anthropic/claude-opus-5-5", bin_dir=str(root / "bin"),
            max_tool_calls=max_tool_calls, relay=f"127.0.0.1:{relay.server_port}",
            extra_env={"ANTHROPIC_API_KEY": FAKE_KEY, "LEANHARNESS_RELAY_TOKEN": TOKEN},
        )
        environment = LocalEnvironment(workdir)
        context = types.SimpleNamespace()
        asyncio.run(lean.install(environment))
        asyncio.run(lean.run("Create hello.txt containing hello.", environment, context))
        lean.populate_context_post_run(context)
        self.assertEqual(environment.dependencies, agent.SYSTEM_DEPENDENCIES)
        # The key never reaches the container: only the relay's token does.
        self.assertNotIn(FAKE_KEY, json.dumps(environment.envs))
        self.assertIn(TOKEN, json.dumps(environment.envs))
        return root, job, trial, workdir, context

    def test_tool_call_limit_is_a_finished_trial_not_an_exception(self):
        # Harbor raises on leanharness's exit code 3: the adapter records it and the trial goes on.
        _, job, trial, _, context = self.play([tool_use("true")], max_tool_calls=1)
        self.assertEqual((context.metadata["harnessExit"], context.metadata["stop"], context.metadata["turns"]),
                         ("non-zero", "max_tool_calls", 2))
        write_result(trial, "hello-sim", "leanharness_agent:LeanharnessAgent", 0.0, vars(context))
        [row] = bench_results.collect("leanharness", job)
        self.assertEqual((row["success"], row["turns"], row["infra_error"]), (False, 2, None))

    def test_one_task_end_to_end_against_a_mock_api(self):
        # The model's command tries every way to the key: its environment, leanharness's
        # (the parent) and the launching shell's (the grandparent, gone thanks to `exec`).
        # `rev` defeats the redaction.
        command = ('echo hello > hello.txt && echo "KEY=$ANTHROPIC_API_KEY" && rev /proc/$PPID/environ; '
                   'rev /proc/$(awk \'/^PPid/ {print $2}\' /proc/$PPID/status)/environ')
        done = {"content": [{"type": "text", "text": "Done."}], "stop_reason": "end_turn", "usage": usage(30, 5, 500, 0)}
        root, job, trial, workdir, context = self.play([tool_use(command), done], max_tool_calls=5)
        self.assertEqual(context.metadata["harnessExit"], "zero", (trial / "agent" / "leanharness.txt").read_text())
        self.assertEqual((context.n_input_tokens, context.n_cache_tokens, context.n_output_tokens),
                         (1130, 500, 25))
        # The verifier of the simulated task.
        reward = 1.0 if (workdir / "hello.txt").read_text() == "hello\n" else 0.0
        write_result(trial, "hello-sim", "leanharness_agent:LeanharnessAgent", reward, vars(context))

        # The key reached the API through the relay, and nowhere else: not the model's context, not a file.
        self.assertEqual([r["key"] for r in MockApi.requests], [FAKE_KEY, FAKE_KEY])
        sent = json.dumps([r["body"] for r in MockApi.requests])
        self.assertEqual(MockApi.requests[0]["body"]["messages"][0]["content"][0]["text"],
                         "Create hello.txt containing hello.")
        self.assertNotIn(FAKE_KEY, sent)
        self.assertNotIn(TOKEN, sent)
        self.assertNotIn(FAKE_KEY[::-1], sent)
        self.assertIn("KEY=\\n", sent)
        for path in root.rglob("*"):
            if path.is_file() and path.name != "leanharness":
                self.assertNotIn(FAKE_KEY.encode(), path.read_bytes(), path)

        [row] = bench_results.collect("leanharness", job)
        self.assertEqual(set(bench_results.FIELDS) - set(row), set())
        self.assertEqual((row["task_id"], row["success"], row["turns"], row["input_tokens"],
                          row["output_tokens"], row["cache_read_tokens"], row["cache_write_tokens"],
                          row["tool_errors"], row["duration_s"]),
                         ("hello-sim", True, 2, 130, 25, 500, 500, 0, 90.0))
        self.assertAlmostEqual(row["cost_usd"], (130 * 4 + 500 * 0.2 + 500 * 5 + 25 * 20) / 1e6)

        fake_termorch_trial(root / "jobs" / "sim-termorcharness", "hello-sim", reward=0.0)
        other = bench_results.collect("termorcharness", root / "jobs" / "sim-termorcharness")
        text = bench_results.report([[row], other])
        self.assertIn("| Réussite | 1/1 (100.0 %) | 0/1 (0.0 %) |", text)
        self.assertIn(f"`{trial / 'agent' / 'leanharness.jsonl'}`", text)


class EchoKey(BaseHTTPRequestHandler):
    """An upstream that answers 400 with the key it received, as an error body might."""

    def do_POST(self):  # noqa: N802
        self.rfile.read(int(self.headers["Content-Length"]))
        reply = json.dumps({"error": f"bad key {self.headers.get('x-api-key')}"}).encode()
        self.send_response(400)
        self.send_header("Content-Length", str(len(reply)))
        self.end_headers()
        self.wfile.write(reply)

    def log_message(self, *args):
        pass


class KeyRelay(unittest.TestCase):
    def test_only_the_token_on_the_messages_path_is_relayed_and_the_key_never_comes_back(self):
        upstream = ThreadingHTTPServer(("127.0.0.1", 0), EchoKey)
        relay = key_relay.serve("127.0.0.1:0", FAKE_KEY, TOKEN, f"http://127.0.0.1:{upstream.server_port}")
        for server in (upstream, relay):
            threading.Thread(target=server.serve_forever, daemon=True).start()
            self.addCleanup(server.server_close)
            self.addCleanup(server.shutdown)

        def post(path, key):
            request = urllib.request.Request(f"http://127.0.0.1:{relay.server_port}{path}", data=b"{}",
                                             headers={"x-api-key": key, "content-type": "application/json"})
            try:
                with urllib.request.urlopen(request, timeout=10) as resp:
                    return resp.status, resp.read().decode()
            except urllib.error.HTTPError as e:
                with e:
                    return e.code, e.read().decode()

        self.assertEqual(post("/v1/messages", "wrong")[0], 401)
        self.assertEqual(post("/v1/other", TOKEN)[0], 404)
        status, body = post("/v1/messages", TOKEN)
        # The upstream got the real key (it echoes it) and the relay masked it on the way back.
        self.assertEqual(status, 400)
        self.assertIn("bad key " + "*" * len(FAKE_KEY), body)
        self.assertNotIn(FAKE_KEY, body)

    def test_the_relay_reads_no_body_without_the_token_and_bounds_it_with_one(self):
        self.addCleanup(setattr, key_relay, "READ_TIMEOUT", key_relay.READ_TIMEOUT)
        key_relay.READ_TIMEOUT = 1
        relay = key_relay.serve("127.0.0.1:0", FAKE_KEY, TOKEN, "http://127.0.0.1:9")
        threading.Thread(target=relay.serve_forever, daemon=True).start()
        self.addCleanup(relay.server_close)
        self.addCleanup(relay.shutdown)

        def raw(data: bytes) -> bytes:
            """Everything the relay sends before it closes the connection."""
            with socket.create_connection(("127.0.0.1", relay.server_port), timeout=10) as conn:
                conn.sendall(data)
                received = b""
                while chunk := conn.recv(4096):
                    received += chunk
                return received

        def post(key, length, body=b""):
            return (f"POST /v1/messages HTTP/1.1\r\nHost: x\r\nx-api-key: {key}\r\n"
                    f"Content-Length: {length}\r\n\r\n").encode() + body

        # A huge announced body that never comes: refused at once and the connection closed,
        # without waiting for the body (recv returns only once the relay closes).
        self.assertTrue(raw(post("wrong", 10**12)).startswith(b"HTTP/1.1 401 "))
        self.assertTrue(raw(post(TOKEN, key_relay.MAX_BODY + 1)).startswith(b"HTTP/1.1 413 "))
        # With the token, an unfinished body, or headers that never end, are cut at the deadline.
        self.assertEqual(raw(post(TOKEN, 10, b"{}")), b"")
        self.assertEqual(raw(b"POST /v1/messages HTTP/1.1\r\nHost: x\r\n"), b"")

    def test_connections_past_the_limit_are_closed_at_once(self):
        self.addCleanup(setattr, key_relay, "MAX_CONNS", key_relay.MAX_CONNS)
        key_relay.MAX_CONNS = 2
        relay = key_relay.serve("127.0.0.1:0", FAKE_KEY, TOKEN, "http://127.0.0.1:9")
        threading.Thread(target=relay.serve_forever, daemon=True).start()
        self.addCleanup(relay.server_close)
        self.addCleanup(relay.shutdown)
        address = ("127.0.0.1", relay.server_port)

        def get() -> bytes:
            try:
                with socket.create_connection(address, timeout=10) as conn:
                    conn.sendall(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
                    return conn.recv(12)
            except ConnectionResetError:
                return b""

        # Two silent connections hold both slots: the next is closed without an answer (the
        # 10 s socket timeout would fail the test if it waited for the 60 s deadline instead).
        idle = [socket.create_connection(address, timeout=10) for _ in range(2)]
        self.assertEqual(get(), b"")
        for conn in idle:
            conn.close()
        freed = False
        for _ in range(100):
            if freed := get() == b"HTTP/1.1 404":
                break
            time.sleep(0.05)
        self.assertTrue(freed, "slots never released")

    def test_the_relay_refuses_to_start_without_a_long_token(self):
        env = {"PATH": os.environ["PATH"], "ANTHROPIC_API_KEY": FAKE_KEY, "LEANHARNESS_RELAY_TOKEN": "short"}
        done = subprocess.run([sys.executable, "-I", str(HERE / "key_relay.py"), "127.0.0.1:0"],
                              env=env, capture_output=True, text=True, timeout=30)
        self.assertEqual(done.returncode, 2)
        self.assertNotIn(FAKE_KEY, done.stdout + done.stderr)


class AncestorGuard(unittest.TestCase):
    def test_a_wrapper_holding_the_key_stops_the_trial_before_leanharness(self):
        with tempfile.TemporaryDirectory() as tmp:
            logs = Path(tmp) / "logs"
            agent.LOGS = PurePosixPath(logs)
            self.addCleanup(setattr, agent, "LOGS", PurePosixPath("/logs/agent"))
            launch = agent.launch_command(model="m", max_tool_calls=1, cache=True, skills_dir=None, relay="h:1")
            # A second command keeps the wrapping bash alive, holding the key, as `su` would.
            wrapped = f'bash -c {shlex.quote(launch)}; echo "rc=$?"'
            done = asyncio.run(LocalEnvironment(Path(tmp)).exec(wrapped, env={"ANTHROPIC_API_KEY": FAKE_KEY}))
            self.assertEqual((done.stdout, done.stderr), ("rc=97\n", ""))
            self.assertIn("holds the API key, refusing to start", (logs / "leanharness.txt").read_text())
            # Without the wrapper, the guard lets the launch through (to the missing binary here).
            done = asyncio.run(LocalEnvironment(Path(tmp)).exec(launch, env={"ANTHROPIC_API_KEY": FAKE_KEY}))
            self.assertEqual(done.return_code, 127)


class DryRun(unittest.TestCase):
    def test_dry_run_prints_both_commands_with_the_same_contract_and_starts_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = {"PATH": os.environ["PATH"], "HOME": tmp, "ANTHROPIC_API_KEY": FAKE_KEY,
                   "ONLY": "cad-model formal-crypto", "WORK": tmp, "TBENCH": tmp}
            done = subprocess.run(["bash", str(HERE / "compare.sh"), "--dry-run", "essai"],
                                  env=env, capture_output=True, text=True, timeout=30)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertNotIn(FAKE_KEY, done.stdout + done.stderr)
            self.assertEqual(os.listdir(tmp), [])
        commands = [c for c in done.stdout.splitlines() if c.startswith("PYTHONPATH=")]
        self.assertEqual(len(commands), 2)
        shared = [c.split(" -a ")[0].split(" harbor run ", 1)[1] for c in commands]
        self.assertEqual(shared[0], shared[1])
        self.assertIn("-i terminal-bench/cad-model -i terminal-bench/formal-crypto", shared[0])
        self.assertIn("-m anthropic/claude-opus-5-5", shared[0])
        self.assertIn("--agent-timeout-multiplier 0.3125", shared[0])
        for command in commands:
            self.assertIn("--ak max_tool_calls=300", command)
        self.assertIn("--ak relay=8787", commands[1])
        self.assertIn("clé API   : définie", done.stdout)
        self.assertIn("termorch  : bras bloqué ici", done.stdout)
        self.assertIn("tâche cad-model absente", done.stdout)


class JobContract(unittest.TestCase):
    def test_a_resumed_job_with_another_contract_or_none_is_refused(self):
        tmp = Path(self.enterContext(tempfile.TemporaryDirectory()))
        bin_dir = tmp / "bin"
        bin_dir.mkdir()
        # Harbor that plays nothing: the collect then finds no trial and the script stops there.
        for name in ("harbor", "leanharness", "termorcharness"):
            (bin_dir / name).write_text(f'#!/bin/sh\necho "$*" >> {tmp}/calls\nexit 0\n')
            (bin_dir / name).chmod(0o755)
        for task in ("cad-model", "formal-crypto"):
            (tmp / "tbench/tasks/terminal-bench" / task).mkdir(parents=True)
            (tmp / "tbench/tasks/terminal-bench" / task / "task.toml").write_text("")

        def compare(job, only):
            env = {"PATH": f"{bin_dir}:{os.environ['PATH']}", "HOME": str(tmp), "ANTHROPIC_API_KEY": FAKE_KEY,
                   "CLAUDE_VERSION": "1.0.0", "LEAN_BIN": str(bin_dir), "TERMORCH_BIN": str(bin_dir),
                   "TBENCH": str(tmp / "tbench"), "WORK": str(tmp / "work"),
                   "ONLY": only}
            done = subprocess.run(["bash", str(HERE / "compare.sh"), job], env=env,
                                  capture_output=True, text=True, timeout=120)
            self.assertNotIn(FAKE_KEY, done.stdout + done.stderr)
            return done

        first = compare("essai", "cad-model formal-crypto")
        self.assertIn("tâche(s) sans essai", first.stderr)
        contract = (tmp / "work/essai/contract.txt").read_text()
        self.assertIn("TASKS=cad-model formal-crypto\n", contract)
        self.assertIn("MAX_TOOL_CALLS=300\n", contract)
        narrower = compare("essai", "cad-model")
        self.assertNotEqual(narrower.returncode, 0)
        self.assertIn("le contrat du job essai a changé", narrower.stderr)
        self.assertIn("> TASKS=cad-model", narrower.stderr)
        (tmp / "work/jobs/orphelin-leanharness").mkdir(parents=True)
        orphan = compare("orphelin", "cad-model")
        self.assertIn("essais sans contrat enregistré", orphan.stderr)
        # The termorcharness arm is never launched (its adapter would put the key in the container):
        # with every leanharness trial in place, the script stops on that arm.
        for task in ("cad-model", "formal-crypto"):
            trial = tmp / "work/jobs/essai-leanharness" / f"{task}__abc1234"
            (trial / "agent").mkdir(parents=True)
            (trial / "agent" / "leanharness.jsonl").write_text('{"role": "summary", "stop": "end_turn"}\n')
            write_result(trial, task, "leanharness_agent:LeanharnessAgent", 1.0)
        blocked = compare("essai", "cad-model formal-crypto")
        self.assertNotEqual(blocked.returncode, 0)
        self.assertIn("termorcharness : bras bloqué", blocked.stderr)
        self.assertNotIn("termorcharness_agent", (tmp / "calls").read_text())
        # A termorcharness job played elsewhere is checked against the contract, then collected.
        termorch_job = tmp / "work/jobs/essai-termorcharness"
        fake_termorch_trial(termorch_job, "cad-model", reward=1.0)
        fake_termorch_trial(termorch_job, "formal-crypto", reward=0.0)
        played = termorch_job / "formal-crypto__abc1234/result.json"
        result = json.loads(played.read_text())
        result["config"]["agent"]["kwargs"]["max_tool_calls"] = 2000
        played.write_text(json.dumps(result))
        other = compare("essai", "cad-model formal-crypto")
        self.assertIn("ne suit pas le contrat", other.stderr)
        self.assertIn("agent.kwargs.max_tool_calls = 2000, contrat '300'", other.stderr)
        result["config"]["agent"]["kwargs"]["max_tool_calls"] = 300
        played.write_text(json.dumps(result))
        done = compare("essai", "cad-model formal-crypto")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("Tâches comparées : 2", (tmp / "work/essai/rapport.md").read_text())


if __name__ == "__main__":
    unittest.main()
