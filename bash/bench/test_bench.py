"""Tests of the comparison bench (PRD 04, PRD 05), without Harbor, Docker, a model, Claude Code or a
real token.

    cargo build && python3 -I -B -m unittest discover -s bench -t bench

The Harbor modules and the pinned orcharness-kernel adapter are replaced by stubs. The simulated
task runs the orcharness-bash adapter's real setup, run and post-run steps with a local stand-in for
the task container (bash in a temporary directory), a stand-in `docker` that runs `docker exec`
locally, the built `target/debug/orcharness-bash` and tests/fake_claude.py as `claude`. The
orcharness-kernel arm runs a client through the real OAuth relay to a local mock of the API.
"""

import asyncio
import contextlib
import hashlib
import io
import json
import os
import shutil
import socket
import sqlite3
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import types
import unittest
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path, PurePosixPath
from unittest import mock

HERE = Path(__file__).resolve().parent
REPO = HERE.parent
REAL_TOKEN = "sk-ant-oat01-REAL-FAKE-bench-0123456789abcdef"
FAKE_TOKEN = "sk-ant-oat01-" + "f" * 40
PROXY_AUTH = "lh:" + "a" * 48
CREDENTIALS = "CREDENTIALS-FILE-MARKER-4242"


def install_stubs() -> None:
    def module(name: str, **attrs) -> None:
        mod = types.ModuleType(name)
        mod.__dict__.update(attrs)
        sys.modules[name] = mod

    class BaseAgent:
        def __init__(self, logs_dir=None, model_name=None, **kwargs):
            self.logs_dir = Path(logs_dir) if logs_dir else None
            self.model_name = model_name
            self.skills_dir = None

    class TermorcharnessAgent:
        """The pinned adapter, as far as the OAuth subclass relies on it: `_get_env` for its
        credential (checked as `oauth_token_env` does), the token in the exec's environment only."""

        def __init__(self, *args, logs_dir=None, model_name=None, engine="codex", claude_auth=None, **kwargs):
            self.logs_dir, self.model_name, self.engine, self.claude_auth = logs_dir, model_name, engine, claude_auth

        def _get_env(self, key):
            return os.environ.get(key)

        async def install(self, environment):
            environment.installed = True

        async def exec_as_root(self, environment, command, env=None, **_):
            return await environment.exec(command=command, env=env, user="root")

        async def exec_as_agent(self, environment, command, env=None, **_):
            return await environment.exec(command=command, env=env)

        async def run(self, instruction, environment, context):
            token = self._get_env("CLAUDE_CODE_OAUTH_TOKEN") or ""
            if not token.startswith("sk-ant-oat") or self._get_env("ANTHROPIC_API_KEY"):
                raise RuntimeError("orcharness-kernel agent: no single setup-token credential")
            context.result = await self.exec_as_agent(environment, command=instruction,
                                                      env={"CLAUDE_CODE_OAUTH_TOKEN": token})

    for name in ("harbor", "harbor.agents", "harbor.environments", "harbor.models", "harbor.models.agent"):
        module(name)
    class AgentCapabilities:
        def __init__(self, skills=False, mcp_servers=False):
            self.skills, self.mcp_servers = skills, mcp_servers

    BaseAgent.capabilities = AgentCapabilities()
    module("harbor.agents.base", BaseAgent=BaseAgent)
    module("harbor.agents.capabilities", AgentCapabilities=AgentCapabilities)
    module("harbor.environments.base", BaseEnvironment=object)
    module("harbor.models.agent.context", AgentContext=types.SimpleNamespace)
    module("termorcharness_agent", TermorcharnessAgent=TermorcharnessAgent)


install_stubs()
# No test may see a token of the caller's (a Claude Code session may export one).
os.environ.pop("CLAUDE_CODE_OAUTH_TOKEN", None)
sys.path.insert(0, str(HERE))
import bench_results  # noqa: E402
import orcharness_bash_agent as agent  # noqa: E402
import oauth_relay  # noqa: E402
import orcharness_oauth_agent as oauth  # noqa: E402


def line(harness, task, success, tokens, turns=3, journal=None):
    return {"harness": harness, "task_id": task, "success": success, "turns": turns,
            "input_tokens": tokens, "output_tokens": 0, "cache_read_tokens": 0, "cache_write_tokens": 0,
            "cost_usd": tokens / 1e6, "duration_s": 10.0, "tool_errors": 0, "journal": journal,
            "infra_error": None}


class PureParts(unittest.TestCase):
    def test_launch_args_run_orcharness_bash_on_the_host_with_bash_in_the_container(self):
        args = agent.launch_args(binary=Path("/opt/lh/orcharness-bash"), task_file=Path("/tmp/x/task.md"),
                                 journal=Path("/logs/t/orcharness-bash.jsonl"), model="claude-opus-5-5",
                                 max_tool_calls=7, cache=False, skills_dir="/skills", container="c" * 64,
                                 workdir="/app", user="1000:1000")
        command = " ".join(args)
        self.assertIn("run --backend claude --task-file /tmp/x/task.md", command)
        # The tool-call limit binds, as orcharness-kernel's; no request cap, no profile flag: the
        # same flags as the daemon's runner (BENCH_FLAGS of src/daemon.rs pins this list).
        self.assertIn("run --backend claude --task-file", command)
        self.assertIn("--max-tool-calls 7 --sandbox", command)
        flags = [a for a in args if a.startswith("--")]
        self.assertEqual(flags, ["--backend", "--task-file", "--journal", "--model", "--max-tool-calls",
                                 "--sandbox", "--workdir", "--no-cache", "--skills-dir"])
        self.assertIn(f"--sandbox docker:1000:1000@{'c' * 64} --workdir /app", command)
        self.assertIn("--no-cache --skills-dir /skills", command)
        self.assertNotIn("api", args)
        # Harbor refuses a task with skills to an agent that does not declare them.
        self.assertTrue(agent.OrcharnessBashAgent.capabilities.skills)

    def test_the_default_gateway_is_read_from_the_route_table(self):
        route = "Iface\tDestination\tGateway\tFlags\neth0\t000011AC\t00000000\t0001\neth0\t00000000\t010011AC\t0003\n"
        self.assertEqual(oauth.gateway(route), "172.17.0.1")
        self.assertIsNone(oauth.gateway("Iface\tDestination\tGateway\tFlags\n"))

    def test_the_oauth_agent_needs_a_relay(self):
        for relay in (None, "", "host", "a b:1", "h:x"):
            with self.assertRaises(ValueError):
                oauth.OrcharnessOauthAgent(relay=relay)
        # Harbor decodes `--ak relay=8788` as JSON: an int.
        self.assertEqual(oauth.OrcharnessOauthAgent(relay=8788).relay_port, "8788")

    def test_the_masker_hides_a_token_cut_across_chunks(self):
        masker = oauth_relay.Masker(b"SECRET")
        out = masker.feed(b"a SEC") + masker.feed(b"RET b SE") + masker.feed(b"CRET", last=True)
        self.assertEqual(out, b"a ****** b ******")
        # Chunks shorter than the secret: every cut, nothing of it gets out before it is whole.
        text = b"xx SECRET yy SECRET"
        for size in (1, 2, 3, 5):
            masker, out = oauth_relay.Masker(b"SECRET"), b""
            for i in range(0, len(text), size):
                out += masker.feed(text[i:i + size])
                self.assertNotIn(b"SECR", out)
            out += masker.feed(b"", last=True)
            self.assertEqual(out, b"xx ****** yy ******", size)

    def test_relay_tunnels_reach_public_addresses_only(self):
        for host in ("127.0.0.1", "localhost", "10.1.2.3", "192.168.1.1", "172.17.0.1", "169.254.169.254",
                     "::1", "fd00::1", "0.0.0.0", "no-such-host.invalid"):
            self.assertIsNone(oauth_relay.public_address(host, 443), host)
        family, sockaddr = oauth_relay.public_address("1.1.1.1", 443)
        self.assertEqual((family, sockaddr), (socket.AF_INET, ("1.1.1.1", 443)))

    def test_cache_writes_not_split_are_priced_at_one_hour_as_orcharness_kernel_does(self):
        cost = lambda lines: bench_results.lean_cost(lines, "anthropic/claude-opus-5-5")  # noqa: E731
        # 1 M written, 600 k of them said 5 min: 0.6 * 5 + 0.4 * 8.
        split = {"role": "assistant", "model": "claude-opus-5-5", "cache_write_tokens": 1_000_000,
                 "cache_write_5m_tokens": 600_000, "cache_write_1h_tokens": 400_000}
        self.assertAlmostEqual(cost([split]), 6.2)
        # A request of Claude Code not split: 1 M at the one-hour rate, 8 $, as orcharness-kernel counts it.
        claude = {"role": "assistant", "message_id": "msg1", "cache_write_tokens": 1_000_000}
        self.assertAlmostEqual(cost([claude]), 8.0)
        # The api backend (no message_id) asks 5 min writes only, even in an older line not split: 5 $.
        self.assertAlmostEqual(cost([{"role": "assistant", "cache_write_tokens": 1_000_000}]), 5.0)
        # Writes the result counted beyond the requests seen are not split either: 1 h.
        result = {"role": "result", "model_usage": {"claude-opus-5-5": {"cacheCreationInputTokens": 1_500_000}}}
        self.assertAlmostEqual(cost([split, result]), 6.2 + 4.0)
        # Unless the result's usage says their duration: 1 M of 5 min writes, 5 $, not 8 $.
        usage = {"cache_creation_input_tokens": 1_000_000,
                 "cache_creation": {"ephemeral_5m_input_tokens": 1_000_000, "ephemeral_1h_input_tokens": 0}}
        mono = {"role": "result", "usage": usage,
                "model_usage": {"claude-opus-5-5": {"cacheCreationInputTokens": 1_000_000}}}
        self.assertAlmostEqual(cost([mono]), 5.0)
        # Its usage alone (no modelUsage) is the trial's model's.
        self.assertAlmostEqual(cost([{"role": "result", "usage": usage}]), 5.0)
        # Beside split frames: the 500 k written beyond them are the result's extra 5 min ones.
        usage = {"cache_creation_input_tokens": 1_500_000,
                 "cache_creation": {"ephemeral_5m_input_tokens": 1_100_000, "ephemeral_1h_input_tokens": 400_000}}
        self.assertAlmostEqual(cost([split, {"role": "result", "usage": usage}]), 6.2 + 2.5)
        # A journal cut before its result: the writes not split are priced at its `cache_ttl`.
        for ttl, usd in (("5m", 5.0), ("1h", 8.0)):
            self.assertAlmostEqual(cost([{"role": "start", "cache_ttl": ttl}, claude]), usd, msg=ttl)
        # The splits the frames gave stay as they are: 6.2 $ whatever the TTL.
        self.assertAlmostEqual(cost([{"role": "start", "cache_ttl": "5m"}, split]), 6.2)

    def test_each_request_is_priced_at_the_model_that_served_it(self):
        cost = lambda lines: bench_results.lean_cost(lines, "anthropic/claude-opus-5-5")  # noqa: E731
        lines = [{"role": "assistant", "message_id": "a", "model": "claude-opus-5-5", "output_tokens": 1_000_000},
                 # Claude Code fell back to Opus 5 for the next request.
                 {"role": "assistant", "message_id": "b", "model": "claude-opus-5", "output_tokens": 1_000_000}]
        self.assertAlmostEqual(cost(lines), 20.0 + 25.0)
        # A request journaled again (after its tool call) counts once, at its last line.
        again = {"role": "assistant", "message_id": "b", "model": "claude-opus-5", "output_tokens": 2_000_000}
        self.assertAlmostEqual(cost(lines + [again]), 20.0 + 50.0)
        # A model without a price, in a request or only in the result: the cost is unknown, never guessed.
        self.assertIsNone(cost([{"role": "assistant", "model": "claude-haiku-5-5", "input_tokens": 1}]))
        haiku = {"role": "result", "model_usage": {"claude-haiku-5-5": {"inputTokens": 10}}}
        self.assertIsNone(cost(lines + [haiku]))
        self.assertEqual(cost([]), 0.0)

    def test_a_task_played_twice_is_refused(self):
        twice = [line("orcharness-bash", "t0", False, 1), line("orcharness-bash", "t0", True, 1)]
        term = [line("orcharness-kernel", "t0", True, 1)]
        # Whatever their order, two verdicts for one task never reach the report.
        for lean in (twice, twice[::-1]):
            with self.assertRaisesRegex(ValueError, "several trials for orcharness-bash/t0"):
                bench_results.report([lean, term])
        ok, message = bench_results.repro(twice, [line("orcharness-bash", "t0", True, 1)])
        self.assertFalse(ok)
        self.assertIn("orcharness-bash/t0", message)

    def test_jsonl_lines_split_on_newlines_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "j.jsonl"
            path.write_text(json.dumps({"text": "a b"}, ensure_ascii=False) + "\n" + '{"n": 2}\n',
                            encoding="utf-8")
            self.assertEqual(bench_results.read_jsonl(path), [{"text": "a b"}, {"n": 2}])

    def test_a_report_without_a_comparable_task_is_an_error(self):
        lean = [line("orcharness-bash", "t0", False, 1)]
        lean[0]["infra_error"] = "NoJournal"
        term = [line("orcharness-kernel", "t0", True, 1)]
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

    def test_runs_of_different_orcharness_bash_profiles_are_never_paired(self):
        ten = [f"t{i}" for i in range(10)]
        meter = {"prompt_fnv1a64": "a", "tools_fnv1a64": "b", "flags": {"meter": True, "max_turns": None}}
        ablation = {**meter, "flags": {"meter": False, "max_turns": None}}
        first = [dict(line("orcharness-bash", t, True, 1), profile=meter) for t in ten]
        second = [dict(line("orcharness-bash", t, True, 1), profile=ablation) for t in ten]
        ok, message = bench_results.repro(first, second)
        self.assertFalse(ok)
        self.assertIn("2 different orcharness-bash profiles", message)
        self.assertTrue(bench_results.repro(first, [dict(r) for r in first])[0])
        # One arm mixing two profiles is not a measure of one harness.
        kernel = [line("orcharness-kernel", t, True, 1) for t in ten]
        with self.assertRaises(ValueError) as refused:
            bench_results.report([first[:5] + second[5:], kernel])
        self.assertIn("arm orcharness-bash", str(refused.exception))
        self.assertIn("Tasks compared: 10", bench_results.report([first, kernel]))

    def test_repro_needs_the_same_harness_and_common_judged_tasks(self):
        run = lambda harness, tasks, n: [line(harness, t, i < n, 1) for i, t in enumerate(tasks)]  # noqa: E731
        ten = [f"t{i}" for i in range(10)]
        self.assertFalse(bench_results.repro([], [])[0])
        self.assertFalse(bench_results.repro(run("orcharness-bash", ten, 5), run("orcharness-kernel", ten, 5))[0])
        self.assertFalse(bench_results.repro(run("orcharness-bash", ten[:5], 5), run("orcharness-bash", ten[5:], 5))[0])
        # A full run against a one-task ONLY run: never reproducible, even on their common task.
        ok, message = bench_results.repro(run("orcharness-bash", ten, 1), run("orcharness-bash", ten[:1], 1))
        self.assertFalse(ok)
        self.assertIn("different scopes", message)
        # Successes of trials with an infrastructure error do not count...
        first, second = run("orcharness-bash", ten, 6), run("orcharness-bash", ten, 5)
        first[5]["infra_error"] = "NonZeroAgentExitCodeError"
        ok, message = bench_results.repro(first, second)
        self.assertTrue(ok, message)
        self.assertIn("on 9 common tasks: 5 then 5", message)
        # ...but enough unjudged tasks to exceed the tolerance leave the check incomplete.
        first[6]["infra_error"] = "NonZeroAgentExitCodeError"
        ok, message = bench_results.repro(first, second)
        self.assertFalse(ok)
        self.assertIn("incomplete: depending on 2 unjudged task(s), the gap would range from 0 to 2", message)
        # A task unjudged on one side only moves the gap one way: known to stay within tolerance.
        first, second = run("orcharness-bash", ten, 5), run("orcharness-bash", ten, 4)
        first[9]["infra_error"] = "ApiError"
        second[9]["success"] = True
        ok, message = bench_results.repro(first, second)
        self.assertTrue(ok, message)

    def test_a_job_played_elsewhere_is_checked_against_the_contract(self):
        with tempfile.TemporaryDirectory() as tmp:
            job = Path(tmp)
            fake_orcharness_trial(job, "task-a", reward=1.0)
            expected = {"agent.model_name": "anthropic/claude-opus-5-5", "agent.kwargs.max_tool_calls": "300",
                        "agent.kwargs.engine": "claude", "agent.kwargs.claude_auth": "oauth",
                        "agent.kwargs.turn_timeout": "9000", "agent.kwargs.claude_version": "2.1.319",
                        "agent.kwargs.flags": "claude.sdk=on", "agent_timeout_multiplier": "0.3125"}
            # bin_dir and relay are free.
            self.assertEqual(bench_results.contract_gaps(job, expected), [])
            expected["agent.kwargs.max_tool_calls"] = "2000"
            [gap] = bench_results.contract_gaps(job, expected)
            self.assertIn("agent.kwargs.max_tool_calls = 300, contract '2000'", gap)
            expected["agent.kwargs.max_tool_calls"] = "300"
            # A setting the contract does not name (here, the effort) is a gap too.
            played = job / "task-a__abc1234/result.json"
            result = json.loads(played.read_text())
            result["config"]["agent"]["kwargs"]["effort"] = "max"
            result["task_checksum"] = "aaa"
            played.write_text(json.dumps(result))
            [gap] = bench_results.contract_gaps(job, expected)
            self.assertIn("agent.kwargs.effort = 'max', outside the contract", gap)
            # A second trial of the same task, and another task version than the other arm's.
            fake_orcharness_trial(job / "again", "task-a", reward=0.0)
            shutil.move(job / "again/task-a__abc1234", job / "task-a__def5678")
            reference = job / "lean"
            (reference / "task-a__x").mkdir(parents=True)
            write_result(reference / "task-a__x", "task-a", "orcharness_bash_agent:OrcharnessBashAgent", 1.0)
            gaps = bench_results.contract_gaps(job, expected, reference)
            self.assertIn("task-a: 2 attempts, contract 1", gaps)
            self.assertIn(f"task-a: task_checksum 'aaa', None in {reference}", gaps)

    def test_a_last_line_cut_inside_a_multibyte_character_is_dropped(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "j.jsonl"
            path.write_bytes(b'{"n": 1}\n{"text": "' + "é".encode()[:1])
            self.assertEqual(bench_results.read_jsonl(path), [{"n": 1}])
            path.write_bytes(b'{"text": "' + "é".encode()[:1] + b'"}\n{"n": 2}\n')
            with self.assertRaises(UnicodeDecodeError):
                bench_results.read_jsonl(path)

    def test_an_api_or_claude_failure_is_infrastructure_and_the_stop_reason_is_kept(self):
        with tempfile.TemporaryDirectory() as tmp:
            job = Path(tmp)
            journals = {
                "key": ({"role": "error", "error": "HTTP 401: invalid x-api-key"}, "api_error"),
                "net": ({"role": "error", "error": "transport error: connection refused"}, "api_error"),
                "long": ({"role": "error", "error": "HTTP 400: prompt is too long"}, "api_error"),
                "login": ({"role": "result", "subtype": "success", "is_error": True}, "claude_error"),
                "tools": ({"role": "error", "error": "system/init lists [\"Bash\"]"}, "tool_check"),
                # The model's own failure (an output limit): a judged trial, on both arms.
                "output": ({"role": "result", "subtype": "success", "is_error": True,
                            "text": "API Error: Claude's response exceeded the 32000 output token maximum."},
                           "model_error"),
            }
            for task, (record, stop) in journals.items():
                trial = job / f"{task}__abc1234"
                (trial / "agent").mkdir(parents=True)
                (trial / "agent" / "orcharness-bash.jsonl").write_text(
                    json.dumps(record) + "\n" + json.dumps({"role": "summary", "stop": stop}) + "\n")
                write_result(trial, task, "orcharness_bash_agent:OrcharnessBashAgent", 0.0)
            rows = {r["task_id"]: r for r in bench_results.collect("orcharness-bash", job)}
        self.assertEqual({t: r["infra_error"] for t, r in rows.items()},
                         {"key": "ApiError", "net": "ApiError", "long": None, "login": "ClaudeError",
                          "tools": "ToolCheck", "output": None})

    def test_missing_image_tools_are_installed_like_orcharness_kernel_does(self):
        with tempfile.TemporaryDirectory() as tmp:
            bin_dir = Path(tmp)
            log = bin_dir / "apt.log"
            # git is there, rg is not, apt-get logs what it is asked to install.
            for name, text in (("git", "#!/bin/sh\n"), ("apt-get", f'#!/bin/sh\necho "$*" >> {log}\n')):
                (bin_dir / name).write_text(text)
                (bin_dir / name).chmod(0o755)
            done = subprocess.run(["/bin/bash", "-c", agent.TOOLS], env={"PATH": str(bin_dir)},
                                  capture_output=True, text=True, timeout=30)
            self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
            installed = log.read_text().splitlines()[-1]
        self.assertTrue(installed.startswith("install -y -qq"), installed)
        self.assertIn("ripgrep", installed.split())
        self.assertNotIn("git", installed.split())

    def test_cost_uses_orcharness_kernel_prices_and_never_guesses(self):
        # 1 M of each kind, the writes said 5 min: 4 + 0.20 + 5 + 20.
        line = {"role": "assistant", "input_tokens": 10**6, "cache_read_tokens": 10**6, "cache_write_tokens": 10**6,
                "cache_write_5m_tokens": 10**6, "output_tokens": 10**6}
        self.assertAlmostEqual(bench_results.lean_cost([line], "anthropic/claude-opus-5-5"), 29.2)
        self.assertIsNone(bench_results.lean_cost([line], "claude-unknown"))

    def test_lean_totals_count_turns_without_a_summary_and_trust_it_when_present(self):
        lines = [
            # A request journaled before its tool call, then again with its final usage.
            {"turn": 1, "role": "assistant", "message_id": "m1", "input_tokens": 10, "output_tokens": 1,
             "cache_read_tokens": 0, "cache_write_tokens": 50},
            {"turn": 1, "role": "assistant", "message_id": "m1", "input_tokens": 10, "output_tokens": 2,
             "cache_read_tokens": 0, "cache_write_tokens": 50},
            {"turn": 1, "role": "tool", "is_error": True},
            {"turn": 2, "role": "assistant", "input_tokens": 5, "output_tokens": 1,
             "cache_read_tokens": 50, "cache_write_tokens": 0},
        ]
        totals = bench_results.lean_totals(lines)
        self.assertEqual((totals["turns"], totals["input_tokens"], totals["output_tokens"], totals["cache_read_tokens"],
                          totals["tool_errors"], totals["stop"]), (2, 15, 3, 50, 1, None))
        # Claude Code's `result` counted more output than the frames seen: the summary has it.
        lines.append({"role": "summary", "stop": "end_turn", "turns": 2, "input_tokens": 15, "output_tokens": 9,
                      "cache_read_tokens": 50, "cache_write_tokens": 50})
        totals = bench_results.lean_totals(lines)
        self.assertEqual((totals["output_tokens"], totals["stop"]), (9, "end_turn"))

    def test_terminal_provider_failure_is_classified_identically_in_both_journals(self):
        with tempfile.TemporaryDirectory() as tmp:
            job = Path(tmp)
            fake_orcharness_trial(job, "offline", reward=0.0)
            agent = job / "offline__abc1234" / "agent"
            message = "HTTP 503: temporarily unavailable"
            with closing(sqlite3.connect(agent / "journal.sqlite3")) as db:
                db.execute("INSERT INTO events(kind,payload) VALUES (?,?)",
                           ("turn.failed", json.dumps({"error": message})))
                db.commit()
            records = [{"role": "error", "error": message}, {"role": "summary", "stop": "api_error"}]
            (agent / "orcharness-bash.jsonl").write_text("\n".join(map(json.dumps, records)))
            for arm in ("orcharness-kernel", "orcharness-kernel-verify", "orcharness-bash"):
                [row] = bench_results.collect(arm, job)
                self.assertEqual(row["infra_error"], "ApiError", arm)
                self.assertEqual(row["outcome"], "provider_failure", arm)

    def test_freehand_harbor_pairs_only_verified_inputs_and_prices_unknown_transport_as_unknown(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            task = "t01-bugfix-stats"
            baseline, witness = root / "baseline", root / "freehand"
            fake_orcharness_trial(baseline, task, reward=1.0)
            fake_orcharness_trial(witness, task, reward=1.0)
            model, effort, checksum = "anthropic/claude-opus-5-5", "medium", "a" * 64
            for job in (baseline, witness):
                result_file = next(job.glob("*__*/result.json"))
                result = json.loads(result_file.read_text())
                result["task_checksum"] = checksum
                result["config"]["agent"]["model_name"] = model
                if job == witness:
                    result["config"]["agent"]["name"] = "freehand_witness_agent:FreehandWitnessAgent"
                result_file.write_text(json.dumps(result))
            artifacts = witness / f"{task}__abc1234" / "agent" / "harness"
            (artifacts / "log").mkdir(parents=True)
            payload = b"pinned simulated runtime"
            (artifacts / "prompt.md").write_bytes(payload)
            (artifacts / "config.json").write_text(json.dumps(
                dict(provider="openai-responses", auth="none", stream=False, api_base="http://test-relay/v1",
                     reasoning_effort=effort, model="claude-opus-5-5")))
            (artifacts / "log" / "journal.jsonl").write_text(json.dumps(
                dict(kind="model_call", input_tokens=70, cached_tokens=15, cache_write_tokens=5,
                     output_tokens=10, model="claude-opus-5-5", cost_usd=50)) + "\n")
            with mock.patch.object(bench_results, "FREEHAND_PAYLOAD",
                                   {"prompt.md": hashlib.sha256(payload).hexdigest()}):
                candidate = bench_results.collect("freehand", witness)
                reference = bench_results.collect("orcharness-kernel", baseline)
                self.assertEqual(candidate[0]["input_tokens"], 50)
                self.assertEqual(candidate[0]["cache_read_tokens"], 15)
                self.assertEqual(candidate[0]["cache_write_tokens"], 5)
                self.assertEqual(candidate[0]["turns"], 1)
                self.assertIsNone(candidate[0]["cost_usd"])
                report = bench_results.witness_report(candidate, reference, model, effort)
                self.assertIn("Tasks paired with equal transport and effort: 0.", report)
                with self.assertRaisesRegex(ValueError, "FreeHand effort different"):
                    bench_results.witness_report(candidate, reference, model, "high")
                reference[0]["task_checksum"] = "b" * 64
                with self.assertRaisesRegex(ValueError, "Harbor digest"):
                    bench_results.witness_report(candidate, reference, model, effort)
                (artifacts / "prompt.md").write_text("different payload")
                with self.assertRaisesRegex(ValueError, "FreeHand control files differ"):
                    bench_results.collect("freehand", witness)

    def test_freehand_harbor_launcher_excludes_credentials_and_stages_only_software_cases(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_uv = root / "uv"
            fake_uv.write_text(
                "#!/usr/bin/env python3\nimport json, os, sys\n"
                "print(json.dumps({'args': sys.argv[1:], 'env': dict(os.environ)}))\n")
            fake_uv.chmod(0o700)
            env = dict(os.environ, PATH=f"{root}:{os.environ['PATH']}", WITNESS_MODEL="anthropic/claude-opus-5-5",
                       WITNESS_EFFORT="medium", FREEHAND_PROXY_BASE="http://test-relay/v1",
                       OPENAI_API_KEY="mock-openai", ANTHROPIC_API_KEY="mock-anthropic", SECRET_A="mock-other")
            out = root / "out"
            proc = subprocess.run(["bash", HERE / "run_witness.sh", out], env=env, text=True, capture_output=True, check=True)
            called = json.loads(proc.stdout)
            self.assertTrue({"OPENAI_API_KEY", "ANTHROPIC_API_KEY", "SECRET_A"}.isdisjoint(called["env"]))
            self.assertNotIn("--ae", called["args"])
            self.assertIn("auth=none", called["args"])
            self.assertIn("api_base=http://test-relay/v1", called["args"])
            self.assertTrue(any(bench_results.FREEHAND_REV in a for a in called["args"]))
            self.assertEqual({p.name for p in (out / "tasks").iterdir()}, bench_results.WITNESS_TASKS)
            staged = out / "tasks" / "t01-bugfix-stats"
            self.assertTrue((staged / "tests" / "hidden_test.py").is_file())
            self.assertFalse((staged / "environment" / "hidden_test.py").exists())
            env["FREEHAND_PROXY_BASE"] = "http://name:mock-proxy-secret@test-relay/v1"
            invalid = subprocess.run(["bash", HERE / "run_witness.sh", root / "invalid"],
                                     env=env, text=True, capture_output=True)
            self.assertEqual(invalid.returncode, 1)
            self.assertNotIn("mock-proxy-secret", invalid.stdout + invalid.stderr)

    def test_orcharness_kernel_trial_is_read_from_its_journal(self):
        with tempfile.TemporaryDirectory() as tmp:
            job = Path(tmp)
            fake_orcharness_trial(job, "task-a", reward=0.0)
            [row] = bench_results.collect("orcharness-kernel", job)
            # The verify arm is the same harness: same journal, its own name.
            [verify] = bench_results.collect("orcharness-kernel-verify", job)
        self.assertEqual(verify | {"harness": "orcharness-kernel"}, row)
        self.assertEqual(set(bench_results.FIELDS) - set(row), set())
        self.assertEqual((row["turns"], row["input_tokens"], row["cache_read_tokens"], row["cache_write_tokens"],
                          row["output_tokens"], row["tool_errors"], row["cost_usd"], row["success"]),
                         (2, 30, 100, 70, 9, 1, 0.5, False))

    def test_report_ranks_gaps_and_excludes_infrastructure_errors(self):
        lean = [line("orcharness-bash", f"t{i}", True, 100 * i) for i in range(7)]
        term = [line("orcharness-kernel", f"t{i}", i != 2, 100) for i in range(7)]
        term[6]["infra_error"] = "AgentTimeoutError"
        text = bench_results.report([lean, term])
        self.assertIn("Tasks compared: 6", text)
        self.assertIn("Tasks excluded: 1 (t6)", text)
        gaps = text.split("## The 5 tasks with the largest gap")[1]
        rows = [r.split(" | ")[0].strip("| ") for r in gaps.splitlines() if r.startswith("| t")]
        # t2 first (different verdict), then the largest token gaps.
        self.assertEqual(rows, ["t2", "t5", "t4", "t3", "t0"])
        self.assertIn("| Success | 6/6 (100.0 %) | 5/6 (83.3 %) |", text)

    def test_three_arms_and_the_exit_rule_on_the_tasks_both_orcharness_kernel_arms_judged(self):
        lean = [line("orcharness-bash", f"t{i}", True, 100) for i in range(20)]
        base = [line("orcharness-kernel", f"t{i}", i < 10, 100) for i in range(20)]
        verify = [line("orcharness-kernel-verify", f"t{i}", i < 11, 125) for i in range(20)]
        # A orcharness-bash exclusion leaves the main table but not the rule; a orcharness-kernel one leaves both.
        lean[19]["infra_error"] = "ClaudeError"
        base[18]["infra_error"] = "NonZeroAgentExitCodeError"
        text = bench_results.report([verify, lean, base], exit_points=5)
        self.assertIn("Tasks compared: 18", text)
        self.assertIn("| Measure | orcharness-bash | orcharness-kernel | orcharness-kernel-verify |", text)
        self.assertIn("| Success | 18/18 (100.0 %) | 10/18 (55.6 %) | 11/18 (61.1 %) |", text)
        rule = text.split("## Exit rule")[1].split("##")[0]
        self.assertIn("on the 19 tasks judged for both", rule)
        self.assertIn("| Success | 10/19 (52.6 %) | 11/19 (57.9 %) |", rule)
        self.assertIn("Gap: +5.3 points; extra cost in tokens: +25.0 %", rule)
        self.assertIn("**orcharness-kernel-verify kept** (5.3 points, threshold 5)", rule)
        self.assertIn("**orcharness-kernel-verify not kept** (5.3 points, threshold 6)",
                      bench_results.report([verify, lean, base], exit_points=6))
        # The gap table has a column per arm.
        self.assertIn("| t10 | yes / no / yes | 100 / 100 / 125 |", text)
        # Without the rule's threshold, or without both orcharness-kernel arms, no rule is printed.
        self.assertNotIn("Exit rule", bench_results.report([verify, lean, base]))
        self.assertNotIn("Exit rule", bench_results.report([lean, base], exit_points=5))
        with self.assertRaisesRegex(ValueError, "two or three arms"):
            bench_results.report([lean], exit_points=5)

    def test_a_time_limit_stays_in_the_comparison_and_a_cut_last_line_is_dropped(self):
        with tempfile.TemporaryDirectory() as tmp:
            job = Path(tmp)
            for task, exception in (("cut", "AgentTimeoutError"), ("lost", "AgentSetupTimeoutError")):
                trial = job / f"{task}__abc1234"
                (trial / "agent").mkdir(parents=True)
                (trial / "agent" / "orcharness-bash.jsonl").write_text(
                    '{"turn": 1, "role": "assistant", "input_tokens": 7}\n{"turn": 2, "role": "assist')
                write_result(trial, task, "orcharness_bash_agent:OrcharnessBashAgent", 1.0)
                result = json.loads((trial / "result.json").read_text())
                result["exception_info"] = {"exception_type": exception}
                (trial / "result.json").write_text(json.dumps(result))
            cut, lost = bench_results.collect("orcharness-bash", job)
        self.assertEqual((cut["success"], cut["turns"], cut["input_tokens"], cut["infra_error"]), (True, 1, 7, None))
        self.assertEqual(lost["infra_error"], "AgentSetupTimeoutError")

    def test_an_unjudged_trial_or_one_without_a_journal_is_infrastructure(self):
        with tempfile.TemporaryDirectory() as tmp:
            job = Path(tmp)
            for task in ("docker", "guard"):
                (job / f"{task}__abc1234" / "agent").mkdir(parents=True)
                write_result(job / f"{task}__abc1234", task, "orcharness_bash_agent:OrcharnessBashAgent", 0.0)
            (job / "docker__abc1234" / "agent" / "orcharness-bash.jsonl").write_text("")
            result = json.loads((job / "docker__abc1234" / "result.json").read_text())
            result.update(exception_info={"exception_type": "RuntimeError"}, verifier_result=None)
            (job / "docker__abc1234" / "result.json").write_text(json.dumps(result))
            docker, guard = bench_results.collect("orcharness-bash", job)
        self.assertEqual((docker["infra_error"], guard["infra_error"]), ("RuntimeError", "NoJournal"))

    def test_percentile_and_repro_tolerance(self):
        self.assertEqual(bench_results.percentile(list(range(1, 11)), 90), 9)
        self.assertEqual(bench_results.percentile([None], 90), None)
        run = lambda n: [line("orcharness-bash", f"t{i}", i < n, 1) for i in range(10)]  # noqa: E731
        self.assertTrue(bench_results.repro(run(5), run(6))[0])
        self.assertFalse(bench_results.repro(run(5), run(7))[0])


# The adapter settings of each orcharness-kernel arm, as contract.env gives them.
ARM_SETTINGS = {"orcharness-kernel": {"flags": "claude.sdk=on"},
                "orcharness-kernel-verify": {"flags": "claude.sdk=on,runtime.verify=on", "review": "always",
                                          "goal_minutes": 150}}


def fake_orcharness_trial(job: Path, task: str, reward: float, arm: str = "orcharness-kernel") -> None:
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
    name = "orcharness_oauth_agent:OrcharnessOauthAgent"
    config = {"agent_timeout_multiplier": 0.3125, "agent_setup_timeout_multiplier": 5.0,
              "agent": {"name": name, "model_name": "anthropic/claude-opus-5-5",
                        "kwargs": {"engine": "claude", "claude_auth": "oauth", "max_tool_calls": 300,
                                   "turn_timeout": 9000, "claude_version": "2.1.319", "bin_dir": "/opt/orcharness",
                                   "relay": 8788} | ARM_SETTINGS[arm]}}
    write_result(trial, task, name, reward, config=config)


def write_result(trial: Path, task: str, agent_name: str, reward: float, agent_result=None, config=None) -> None:
    (trial / "result.json").write_text(json.dumps({
        "task_name": f"terminal-bench/{task}",
        "config": {"agent": {"name": agent_name, "model_name": "anthropic/claude-opus-5-5"}} | (config or {}),
        "agent_result": agent_result or {},
        "verifier_result": {"rewards": {"reward": reward}},
        "exception_info": None,
        "agent_execution": {"started_at": "2026-12-01T10:00:00Z", "finished_at": "2026-12-01T10:01:30Z"},
    }))


class LocalEnvironment:
    """The task container, played by bash in `workdir`; uploads are plain copies."""

    # Harbor's trial session: the Compose project of the trial's containers.
    session_id = "hello-sim__abc1234"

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


# A stand-in `docker` on the host, logging its calls: `ps` lists one container, `exec` runs the
# command locally in -w with the -e variables (-u is the user's own here).
FAKE_DOCKER = """#!/bin/bash
printf '%s\\n' "$*" >> "$(dirname "$0")/docker.log"
case "$1" in
  ps) printf '%064d\\n' 7 ;;
  exec)
    shift; vars=(); dir=.
    while [ "${1#-}" != "$1" ]; do
      case "$1" in -i) shift ;; -u) shift 2 ;; -w) dir=$2; shift 2 ;; -e) vars+=("$2"); shift 2 ;; *) exit 97 ;; esac
    done
    shift
    cd "$dir" && exec env ${vars[@]+"${vars[@]}"} "$@" ;;
  *) exit 98 ;;
esac
"""


class SimulatedTask(unittest.TestCase):
    def prepare(self, steps, max_tool_calls):
        """The adapter after its setup, with orcharness-bash on the host, `docker exec` played locally
        and the fake `claude`. Returns (lean, environment, root, job, trial, workdir)."""
        binary = Path(os.environ.get("ORCHARNESS_BASH_BIN", REPO.parent / "target" / "debug" / "orcharness-bash"))
        self.assertTrue(binary.is_file(), f"{binary} missing: run `cargo build -p orcharness-bash` first")
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        workdir, job = root / "app", root / "jobs" / "sim-orcharness-bash"
        trial = job / "hello-sim__abc1234"
        for directory in (workdir, root / "bin", root / "claude", root / "home" / ".claude"):
            directory.mkdir(parents=True)
        shutil.copy(binary, root / "bin" / "orcharness-bash")
        (root / "bin" / "docker").write_text(FAKE_DOCKER)
        (root / "bin" / "docker").chmod(0o755)
        shutil.copy(REPO / "tests" / "fake_claude.py", root / "claude" / "claude")
        (root / "claude" / "script.json").write_text(json.dumps({"steps": steps}))
        (root / "home" / ".claude" / ".credentials.json").write_text(CREDENTIALS)
        token = root / "token"
        token.write_text(REAL_TOKEN)
        token.chmod(0o600)
        self.enterContext(mock.patch.dict(os.environ, {
            "PATH": f"{root / 'bin'}:{os.environ['PATH']}", "HOME": str(root / "home"),
            "ORCHARNESS_BASH_CLAUDE": str(root / "claude" / "claude"), "ORCHARNESS_BASH_TOKEN_FILE": str(token),
        }))
        os.environ.pop("CLAUDE_CODE_OAUTH_TOKEN", None)
        lean = agent.OrcharnessBashAgent(logs_dir=trial / "agent", model_name="anthropic/claude-opus-5-5",
                                      bin_dir=str(root / "bin"), max_tool_calls=max_tool_calls)
        environment = LocalEnvironment(workdir)
        asyncio.run(lean.setup(environment))
        self.assertEqual((lean.container, lean.user, lean.workdir),
                         ("0" * 63 + "7", f"{os.getuid()}:{os.getgid()}", str(workdir)))
        # The container is the trial's Compose `main` service, proved by a file read back.
        calls = (root / "bin" / "docker.log").read_text().splitlines()
        self.assertIn("label=com.docker.compose.project=hello-sim__abc1234", calls[0])
        self.assertIn("label=com.docker.compose.service=main", calls[0])
        self.assertRegex(calls[1], r"^exec -u 0 0{63}7 cat /tmp/\.orcharness-bash-[0-9a-f]{32}$")
        self.assertFalse(list(Path("/tmp").glob(".orcharness-bash-*")))
        return lean, environment, root, job, trial, workdir

    def test_the_token_never_enters_harbor_and_the_logs_are_never_followed(self):
        lean, environment, root, _, trial, _ = self.prepare([], 1)
        # Refused when Harbor builds the agent, before it starts the trial's environment.
        with mock.patch.dict(os.environ, {"CLAUDE_CODE_OAUTH_TOKEN": REAL_TOKEN}):
            with self.assertRaisesRegex(RuntimeError, "ORCHARNESS_BASH_TOKEN_FILE"):
                agent.OrcharnessBashAgent(logs_dir=trial / "agent", bin_dir=str(root / "bin"))
        # Nor through `--ae` (`extra_env`), which Harbor applies to the container's commands; an API
        # key neither. The error names the variable, never its value.
        for name in ("CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"):
            with self.assertRaisesRegex(RuntimeError, rf"{name} \(--ae\)") as refused:
                agent.OrcharnessBashAgent(logs_dir=trial / "agent", bin_dir=str(root / "bin"),
                                       extra_env={name: REAL_TOKEN})
            self.assertNotIn(REAL_TOKEN, str(refused.exception))
        # A link the task left in its logs directory (mounted in the container) is never opened.
        victim = root / "victim"
        victim.write_text("kept")
        (trial / "agent").mkdir(parents=True, exist_ok=True)
        (trial / "agent" / "orcharness-bash.txt").symlink_to(victim)
        with self.assertRaises(FileExistsError):
            asyncio.run(lean.run("t", environment, types.SimpleNamespace()))
        self.assertEqual(victim.read_text(), "kept")

    def test_a_cancelled_trial_stops_its_command_in_the_container(self):
        # A service started by a command that is over, in its own session, then a command still running.
        steps = [{"command": "setsid sleep 60 > /dev/null 2>&1 < /dev/null & echo $! > service"},
                 {"command": "echo $$ > pid; exec sleep 60"}]
        lean, environment, root, _, trial, workdir = self.prepare(steps, 5)

        async def cancel_while_running():
            run = asyncio.create_task(lean.run("t", environment, types.SimpleNamespace()))
            for _ in range(300):
                if (workdir / "pid").is_file() and (workdir / "pid").read_text().strip():
                    break
                await asyncio.sleep(0.1)
            run.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await run

        asyncio.run(cancel_while_running())
        for name in ("pid", "service"):
            pid = int((workdir / name).read_text())
            for _ in range(50):
                try:
                    if Path(f"/proc/{pid}/stat").read_text().split(")")[1].split()[0] == "Z":
                        break
                except FileNotFoundError:
                    break
                time.sleep(0.1)
            else:
                self.fail(f"{name} {pid} still runs after the cancellation")
        said = (trial / "agent" / "orcharness-bash.txt").read_text()
        # At least two (the service and the command); a host shared with other runs can show more.
        self.assertRegex(said, r"in the container: stopped (?:[2-9]|[1-9]\d+) unreadable \d+ \(exit 0\)")
        # orcharness-bash, killed, could not remove its run directory: the agent's private one went.
        tmpdir = Path(self.claude_log(root)[0]["env"]["TMPDIR"])
        self.assertTrue(tmpdir.is_absolute() and not tmpdir.exists(), tmpdir)
        # A process of the agent's own whose environment stays unreadable (here a non-dumpable one
        # of the host user's) means the stop is not proven: the line says so.
        unreadable = int(said.split(" unreadable ")[1].split()[0])
        self.assertEqual("WARNING: the inspection failed" in said, unreadable > 0, said)
        calls = (root / "bin" / "docker.log").read_text()
        self.assertIn(f"exec -i -e ORCHARNESS_BASH_EXEC=1 -u {os.getuid()}:{os.getgid()} -w {workdir} ", calls)
        # The stop runs as the agent's identity, which can read its own processes' environment.
        self.assertIn(f"exec -u {os.getuid()}:{os.getgid()} {lean.container} bash -c ", calls)

    def play(self, steps, max_tool_calls):
        """One trial of the simulated task: the adapter's setup, run and post-run steps.
        Returns (root, job, trial, workdir, context)."""
        lean, environment, root, job, trial, workdir = self.prepare(steps, max_tool_calls)
        context = types.SimpleNamespace()
        asyncio.run(lean.run("Create hello.txt containing hello.", environment, context))
        lean.populate_context_post_run(context)
        # The container never gets the token: no exec carries an environment.
        self.assertEqual(environment.envs, [{}, {}, {}])
        return root, job, trial, workdir, context

    def claude_log(self, root):
        return [json.loads(x) for x in (root / "claude" / "log.jsonl").read_text().splitlines()]

    def test_tool_call_limit_is_a_finished_trial_not_an_exception(self):
        steps = [{"command": "true"}, {"command": "true"}]
        _, job, trial, _, context = self.play(steps, max_tool_calls=1)
        self.assertEqual((context.metadata["harnessExit"], context.metadata["stop"]), ("non-zero", "max_tool_calls"))
        write_result(trial, "hello-sim", "orcharness_bash_agent:OrcharnessBashAgent", 0.0, vars(context))
        [row] = bench_results.collect("orcharness-bash", job)
        self.assertEqual((row["success"], row["infra_error"], row["stop"]), (False, None, "max_tool_calls"))

    def test_one_task_end_to_end_with_claude_on_the_host_and_bash_in_the_container(self):
        steps = [{"command": "echo hello > hello.txt && env | sort"}, {"text": "Done."}]
        root, job, trial, workdir, context = self.play(steps, max_tool_calls=5)
        self.assertEqual(context.metadata["harnessExit"], "zero", (trial / "agent" / "orcharness-bash.txt").read_text())
        # The verifier of the simulated task.
        reward = 1.0 if (workdir / "hello.txt").read_text() == "hello\n" else 0.0
        write_result(trial, "hello-sim", "orcharness_bash_agent:OrcharnessBashAgent", reward, vars(context))
        log = self.claude_log(root)
        # Claude Code got the token, the task as its first message, and orcharness-bash's flags.
        self.assertEqual(log[0]["env"]["CLAUDE_CODE_OAUTH_TOKEN"], REAL_TOKEN)
        self.assertIn("--setting-sources=", log[0]["argv"])
        self.assertTrue(any(e.get("prompt", "").startswith("<environment>\ncwd: ")
                            and e["prompt"].endswith("\n\nCreate hello.txt containing hello.") for e in log))
        # The token reached `claude` and nothing else: not the model's context, not a file of the trial.
        to_model = json.dumps([e for e in log if "received" in e])
        self.assertNotIn(REAL_TOKEN, to_model)
        for path in root.rglob("*"):
            if path.is_file() and "claude" not in path.parts[-2:] and path.name not in ("orcharness-bash", "token"):
                self.assertNotIn(REAL_TOKEN.encode(), path.read_bytes(), path)

        [row] = bench_results.collect("orcharness-bash", job)
        self.assertEqual(set(bench_results.FIELDS) - set(row), set())
        # Two requests of fake_claude.py: 3 + 3 input, 20 + 5 output, 100 + 200 read, 50 + 50 written.
        self.assertEqual((row["task_id"], row["success"], row["turns"], row["input_tokens"], row["output_tokens"],
                          row["cache_read_tokens"], row["cache_write_tokens"], row["tool_errors"], row["duration_s"]),
                         ("hello-sim", True, 2, 6, 25, 300, 100, 0, 90.0))
        self.assertEqual((context.n_input_tokens, context.n_cache_tokens, context.n_output_tokens), (406, 300, 25))
        self.assertAlmostEqual(row["cost_usd"], (6 * 4 + 300 * 0.2 + 100 * 5 + 25 * 20) / 1e6)

        fake_orcharness_trial(root / "jobs" / "sim-orcharness-kernel", "hello-sim", reward=0.0)
        other = bench_results.collect("orcharness-kernel", root / "jobs" / "sim-orcharness-kernel")
        text = bench_results.report([[row], other])
        self.assertIn("| Success | 1/1 (100.0 %) | 0/1 (0.0 %) |", text)
        self.assertIn(f"`{trial / 'agent' / 'orcharness-bash.jsonl'}`", text)


class Upstream(BaseHTTPRequestHandler):
    """api.anthropic.com stand-in: records the Authorization header and echoes it back."""

    seen: list = []
    encodings: list = []

    def do_POST(self):  # noqa: N802
        self.rfile.read(int(self.headers["Content-Length"]))
        auth = self.headers.get("Authorization")
        Upstream.seen.append(auth)
        Upstream.encodings.append(self.headers.get_all("Accept-Encoding"))
        # Every Authorization header, whatever its case, must be the relay's single one.
        if len(self.headers.get_all("Authorization") or []) != 1:
            Upstream.seen.append("duplicate Authorization")
        reply = json.dumps({"echo": auth}).encode()
        self.send_response(200)
        if self.path.endswith("?gzip"):
            self.send_header("Content-Encoding", "gzip")
        self.send_header("Content-Length", str(len(reply)))
        self.end_headers()
        self.wfile.write(reply)

    def log_message(self, *args):
        pass


# Claude Code in the container, as far as the relay is concerned: HTTPS through HTTPS_PROXY,
# trusting NODE_EXTRA_CA_CERTS, the token of CLAUDE_CODE_OAUTH_TOKEN as a bearer.
CLIENT = """
import os, ssl, sys, urllib.request
proxy = urllib.request.ProxyHandler({"https": os.environ["HTTPS_PROXY"]})
tls = urllib.request.HTTPSHandler(context=ssl.create_default_context(cafile=os.environ["NODE_EXTRA_CA_CERTS"]))
request = urllib.request.Request("https://api.anthropic.com/v1/messages", data=b"{}", method="POST",
    headers={"Authorization": "Bearer " + os.environ["CLAUDE_CODE_OAUTH_TOKEN"]})
try:
    with urllib.request.build_opener(proxy, tls).open(request, timeout=20) as resp:
        print(resp.status, resp.read().decode())
except urllib.error.HTTPError as e:
    print(e.code)
"""


class OauthRelay(unittest.TestCase):
    def start(self):
        Upstream.seen, Upstream.encodings = [], []
        upstream = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        certs = Path(self.enterContext(tempfile.TemporaryDirectory()))
        oauth_relay.make_certs(certs)
        relay = oauth_relay.serve("127.0.0.1:0", REAL_TOKEN, FAKE_TOKEN, PROXY_AUTH, certs,
                                  f"http://127.0.0.1:{upstream.server_port}")
        for server in (upstream, relay):
            threading.Thread(target=server.serve_forever, daemon=True).start()
            self.addCleanup(server.server_close)
            self.addCleanup(server.shutdown)
        return relay, certs

    def test_the_orcharness_kernel_container_gets_a_fake_token_and_the_relay_puts_the_real_one(self):
        relay, certs = self.start()
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(mock.patch.object(oauth, "REMOTE_CA", PurePosixPath(root / "remote-ca.pem")))
        self.enterContext(mock.patch.dict(os.environ, {
            "ORCHARNESS_BASH_FAKE_TOKEN": FAKE_TOKEN, "ORCHARNESS_BASH_PROXY_AUTH": PROXY_AUTH,
            "ORCHARNESS_BASH_RELAY_CA": str(certs / "ca.pem")}))
        os.environ.pop("CLAUDE_CODE_OAUTH_TOKEN", None)
        term = oauth.OrcharnessOauthAgent(relay=f"127.0.0.1:{relay.server_port}", engine="claude", claude_auth="oauth")
        environment = LocalEnvironment(root)
        context = types.SimpleNamespace()
        asyncio.run(term.install(environment))
        asyncio.run(term.run(f"python3 -I -c '{CLIENT}'", environment, context))
        self.assertEqual(context.result.return_code, 0, context.result.stderr)
        # The real token went upstream, and came back masked.
        self.assertEqual(Upstream.seen, [f"Bearer {REAL_TOKEN}"])
        self.assertTrue(context.result.stdout.startswith("200 "), context.result.stdout)
        self.assertIn("*" * len(REAL_TOKEN), context.result.stdout)
        # The container's exec got the fake token, the proxy and the CA; never the real token.
        run_env = environment.envs[-1]
        self.assertEqual(run_env["CLAUDE_CODE_OAUTH_TOKEN"], FAKE_TOKEN)
        self.assertEqual(run_env["HTTPS_PROXY"], f"http://{PROXY_AUTH}@127.0.0.1:{relay.server_port}")
        self.assertEqual(run_env["NODE_EXTRA_CA_CERTS"], str(root / "remote-ca.pem"))
        self.assertNotIn(REAL_TOKEN, json.dumps(environment.envs) + context.result.stdout)

    def test_the_agent_refuses_to_be_built_with_the_real_token_in_its_environment(self):
        # Harbor builds the agent before it starts the environment: nothing was started yet.
        with mock.patch.dict(os.environ, {"CLAUDE_CODE_OAUTH_TOKEN": REAL_TOKEN}):
            with self.assertRaisesRegex(RuntimeError, "only oauth_relay.py may hold it"):
                oauth.OrcharnessOauthAgent(relay=8788)
        # Nor in `--ae`, applied by Harbor to the container's commands; an API key neither.
        for name in ("CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"):
            with self.assertRaisesRegex(RuntimeError, rf"{name} \(--ae\)") as refused:
                oauth.OrcharnessOauthAgent(relay=8788, extra_env={name: REAL_TOKEN})
            self.assertNotIn(REAL_TOKEN, str(refused.exception))

    def raw(self, relay, data: bytes) -> bytes:
        with socket.create_connection(("127.0.0.1", relay.server_port), timeout=10) as conn:
            conn.sendall(data)
            return conn.recv(4096)

    def test_without_the_proxy_credential_nothing_is_relayed_and_other_hosts_are_tunnelled(self):
        relay, certs = self.start()
        self.assertTrue(self.raw(relay, b"CONNECT api.anthropic.com:443 HTTP/1.1\r\n\r\n").startswith(b"HTTP/1.1 407"))
        self.assertTrue(self.raw(relay, b"GET http://example.com/ HTTP/1.1\r\n\r\n").startswith(b"HTTP/1.1 405"))
        # Another host: an opaque tunnel (here to a local echo server).
        echo = socket.create_server(("127.0.0.1", 0))
        self.addCleanup(echo.close)

        def answer():
            conn, _ = echo.accept()
            with conn:
                conn.sendall(conn.recv(100).upper())
        threading.Thread(target=answer, daemon=True).start()
        auth = "Basic " + __import__("base64").b64encode(PROXY_AUTH.encode()).decode()
        connect = f"CONNECT 127.0.0.1:{echo.getsockname()[1]} HTTP/1.1\r\nProxy-Authorization: {auth}\r\n\r\n"
        # A host-local destination is refused; a public one (the echo server, said public) is tunnelled.
        self.assertTrue(self.raw(relay, connect.encode()).startswith(b"HTTP/1.1 403"))
        public = (socket.AF_INET, ("127.0.0.1", echo.getsockname()[1]))
        with mock.patch.object(oauth_relay, "public_address", return_value=public), \
                socket.create_connection(("127.0.0.1", relay.server_port), timeout=10) as conn:
            conn.sendall(connect.encode())
            self.assertTrue(conn.recv(4096).startswith(b"HTTP/1.1 200"))
            conn.sendall(b"opaque")
            self.assertEqual(conn.recv(100), b"OPAQUE")
        # Inside the API session, a request without the fake token is refused and never forwarded.
        with socket.create_connection(("127.0.0.1", relay.server_port), timeout=10) as conn:
            conn.sendall(f"CONNECT api.anthropic.com:443 HTTP/1.1\r\nProxy-Authorization: {auth}\r\n\r\n".encode())
            self.assertTrue(conn.recv(4096).startswith(b"HTTP/1.1 200"))
            context = ssl.create_default_context(cafile=certs / "ca.pem")
            with context.wrap_socket(conn, server_hostname="api.anthropic.com") as tls:
                tls.sendall(b"POST /v1/messages HTTP/1.1\r\nHost: api.anthropic.com\r\n"
                            b"Authorization: Bearer sk-ant-oat01-other\r\nContent-Length: 2\r\n\r\n{}")
                self.assertTrue(tls.recv(4096).startswith(b"HTTP/1.1 401"))
        self.assertEqual(Upstream.seen, [])

    def test_a_client_silent_during_the_tls_handshake_frees_its_connection(self):
        relay, _ = self.start()
        self.enterContext(mock.patch.object(oauth_relay, "HANDSHAKE_TIMEOUT", 1))
        auth = "Basic " + __import__("base64").b64encode(PROXY_AUTH.encode()).decode()
        with socket.create_connection(("127.0.0.1", relay.server_port), timeout=20) as conn:
            conn.sendall(f"CONNECT api.anthropic.com:443 HTTP/1.1\r\nProxy-Authorization: {auth}\r\n\r\n".encode())
            self.assertTrue(conn.recv(4096).startswith(b"HTTP/1.1 200"))
            started = time.monotonic()
            # No ClientHello: the relay closes the connection at its handshake deadline.
            self.assertEqual(conn.recv(4096), b"")
            self.assertLess(time.monotonic() - started, 10)

    def api_request(self, relay, certs, head: bytes) -> bytes:
        """One request inside the TLS session for api.anthropic.com; the whole answer."""
        auth = "Basic " + __import__("base64").b64encode(PROXY_AUTH.encode()).decode()
        with socket.create_connection(("127.0.0.1", relay.server_port), timeout=10) as conn:
            conn.sendall(f"CONNECT api.anthropic.com:443 HTTP/1.1\r\nProxy-Authorization: {auth}\r\n\r\n".encode())
            self.assertTrue(conn.recv(4096).startswith(b"HTTP/1.1 200"))
            context = ssl.create_default_context(cafile=certs / "ca.pem")
            with context.wrap_socket(conn, server_hostname="api.anthropic.com") as tls:
                tls.sendall(head + b"Content-Length: 2\r\n\r\n{}")
                answer = b""
                while chunk := tls.recv(4096):
                    answer += chunk
                return answer

    def test_the_relay_sends_one_authorization_and_reads_uncompressed_bodies_only(self):
        relay, certs = self.start()
        head = (b"POST /v1/messages HTTP/1.1\r\nHost: api.anthropic.com\r\n"
                b"authorization: Bearer " + FAKE_TOKEN.encode() + b"\r\nAccept-Encoding: gzip, br\r\n")
        answer = self.api_request(relay, certs, head)
        self.assertTrue(answer.startswith(b"HTTP/1.1 200"), answer)
        self.assertNotIn(REAL_TOKEN.encode(), answer)
        self.assertEqual((Upstream.seen, Upstream.encodings), ([f"Bearer {REAL_TOKEN}"], [["identity"]]))
        # An upstream that compresses anyway: its body is never passed on unmasked.
        answer = self.api_request(relay, certs, head.replace(b"/v1/messages", b"/v1/messages?gzip"))
        self.assertTrue(answer.startswith(b"HTTP/1.1 502"), answer)
        self.assertNotIn(REAL_TOKEN.encode(), answer)

    def test_the_real_token_goes_to_the_inference_routes_only_and_each_relay_is_logged(self):
        relay, certs = self.start()
        auth = b"Authorization: Bearer " + FAKE_TOKEN.encode() + b"\r\n"
        printed = io.StringIO()
        with contextlib.redirect_stdout(printed):
            for request in (b"GET /v1/models", b"DELETE /v1/messages", b"PUT /v1/messages",
                            b"POST /api/oauth/profile", b"POST /v1/messages/../../api/x",
                            b"POST https://api.anthropic.com/v1/messages"):
                answer = self.api_request(relay, certs, request + b" HTTP/1.1\r\nHost: api.anthropic.com\r\n" + auth)
                self.assertTrue(answer.startswith(b"HTTP/1.1 403"), (request, answer))
            self.assertEqual(Upstream.seen, [])
            answer = self.api_request(relay, certs, b"POST /v1/messages?beta=true HTTP/1.1\r\n"
                                                    b"Host: api.anthropic.com\r\n" + auth)
        self.assertTrue(answer.startswith(b"HTTP/1.1 200"), answer)
        self.assertEqual(Upstream.seen, [f"Bearer {REAL_TOKEN}"])
        # compare.sh's probe reads this line; no query, header or token is logged.
        self.assertEqual(printed.getvalue(), "relayed POST /v1/messages 200\n")

    def test_the_certificates_last_the_days_asked_for(self):
        certs = Path(self.enterContext(tempfile.TemporaryDirectory()))
        oauth_relay.make_certs(certs, 30)
        for name in ("ca.pem", "leaf.pem"):
            end = subprocess.run(["openssl", "x509", "-noout", "-enddate", "-in", str(certs / name)],
                                 capture_output=True, text=True, check=True).stdout.strip().split("=", 1)[1]
            days = (ssl.cert_time_to_seconds(end) - time.time()) / 86400
            self.assertTrue(29.9 < days <= 30, (name, days))

    def test_the_relay_refuses_to_start_without_its_secrets_and_never_prints_them(self):
        env = {"PATH": os.environ["PATH"], "CLAUDE_CODE_OAUTH_TOKEN": REAL_TOKEN,
               "ORCHARNESS_BASH_FAKE_TOKEN": "short", "ORCHARNESS_BASH_PROXY_AUTH": PROXY_AUTH}
        with tempfile.TemporaryDirectory() as tmp:
            done = subprocess.run([sys.executable, "-I", str(HERE / "oauth_relay.py"), "127.0.0.1:0", tmp],
                                  env=env, capture_output=True, text=True, timeout=30)
        self.assertEqual(done.returncode, 2)
        self.assertNotIn(REAL_TOKEN, done.stdout + done.stderr)


def stub_bin(tmp: Path) -> Path:
    """harbor, orcharness-bash, orcharness-kernel and claude stand-ins; harbor plays nothing and logs its
    arguments and whether it got the real token, never a value."""
    bin_dir = tmp / "bin"
    bin_dir.mkdir()
    harbor = (f'#!/bin/sh\n[ -n "$CLAUDE_CODE_OAUTH_TOKEN$oauth_token" ] && t=token || t=none\n'
              f'[ -n "$ORCHARNESS_BASH_FAKE_TOKEN" ] && f=fake || f=none\n'
              f'[ -s "$ORCHARNESS_BASH_TOKEN_FILE" ] && k=file || k=none\necho "$t $f $k $*" >> {tmp}/calls\n'
              f'[ -z "$ORCHARNESS_BASH_TOKEN_FILE" ] || echo "$ORCHARNESS_BASH_TOKEN_FILE" >> {tmp}/token_files\n'
              # The relay probe: a model reply relayed only when the test says the client got through.
              f'case "$*" in *-sonde-*) [ ! -e {tmp}/probe_ok ] || '
              f'echo "relayed POST /v1/messages 200" >> "$WORK/essai/relay.log" ;; esac\n')
    commit = next(line.split("=", 1)[1] for line in (HERE / "contract.env").read_text().splitlines()
                  if line.startswith("ORCHARNESS_COMMIT="))
    scripts = {"harbor": harbor, "orcharness-bash": "#!/bin/sh\nexit 0\n", "termorcharness": "#!/bin/sh\nexit 0\n",
               # orcharness-kernel's sources at the pinned commit, unmodified.
               "git": f'#!/bin/sh\ncase "$*" in *rev-parse*) echo {commit} ;; esac\n',
               "claude": '#!/bin/sh\necho "2.1.319 (Claude Code)"\n'}
    for name, text in scripts.items():
        (bin_dir / name).write_text(text)
        (bin_dir / name).chmod(0o755)
    # The Agent SDK bridges claude.sdk=on needs, with their metadata.
    for libc in ("gnu", "musl"):
        bridge = f"termorcharness-claude-sdk-x86_64-unknown-linux-{libc}"
        (bin_dir / bridge).write_text(f"bridge {libc}")
        (bin_dir / f"{bridge}.bridge.json").write_text("{}")
    return bin_dir


class DryRun(unittest.TestCase):
    def test_dry_run_prints_the_three_commands_with_the_same_contract_and_starts_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            bin_dir = stub_bin(Path(tmp))
            env = {"PATH": os.environ["PATH"], "HOME": tmp, "CLAUDE_CODE_OAUTH_TOKEN": REAL_TOKEN,
                   "ORCHARNESS_BASH_CLAUDE": str(bin_dir / "claude"),
                   "ONLY": "cad-model formal-crypto", "WORK": f"{tmp}/work", "TBENCH": tmp}
            done = subprocess.run(["bash", str(HERE / "compare.sh"), "--dry-run", "essai"],
                                  env=env, capture_output=True, text=True, timeout=30)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertNotIn(REAL_TOKEN, done.stdout + done.stderr)
            self.assertFalse(Path(f"{tmp}/work").exists())
        commands = [c for c in done.stdout.splitlines() if c.startswith("PYTHONPATH=")]
        self.assertEqual(len(commands), 3)
        shared = [c.split(" -a ")[0].split(" harbor run ", 1)[1] for c in commands]
        self.assertEqual(len(set(shared)), 1)
        self.assertIn("-i terminal-bench/cad-model -i terminal-bench/formal-crypto", shared[0])
        self.assertIn("-m anthropic/claude-opus-5-5", shared[0])
        self.assertIn("--agent-timeout-multiplier 0.3125", shared[0])
        for command in commands:
            self.assertIn("--ak max_tool_calls=300", command)
        lean, base, verify = commands
        self.assertIn("-a orcharness_bash_agent:OrcharnessBashAgent", lean)
        for command in (base, verify):
            self.assertIn("-a orcharness_oauth_agent:OrcharnessOauthAgent", command)
            self.assertIn("--ak claude_auth=oauth --ak claude_version=2.1.319", command)
            self.assertIn("--ak relay=8788", command)
        # The two orcharness-kernel arms differ by their adapter settings only.
        self.assertIn("--ak flags=claude.sdk=on --ak bin_dir=", base)
        self.assertIn("--job-name essai-orcharness-kernel", base)
        self.assertIn("--ak flags=claude.sdk=on\\,runtime.verify=on --ak review=always --ak goal_minutes=150 "
                      "--ak bin_dir=", verify)
        self.assertIn("--job-name essai-orcharness-kernel-verify", verify)
        self.assertEqual(base.split(" --ak flags=")[0], verify.split(" --ak flags=")[0])
        self.assertIn("auth      : oauth for the three arms, Claude Code 2.1.319 (host: 2.1.319); token set",
                      done.stdout)
        self.assertIn("at least 5 points of success", done.stdout)
        self.assertIn("ORCHARNESS_BIN: termorcharness-claude-sdk-x86_64-unknown-linux-musl.bridge.json", done.stdout)
        self.assertIn("task cad-model missing", done.stdout)
        self.assertIn("ORCHARNESS_TBENCH", done.stdout)
        # Sources outside a checkout of the pinned commit are not the reference.
        self.assertIn("ORCHARNESS_TBENCH: revision unknown", done.stdout)


class JobContract(unittest.TestCase):
    def test_both_arms_run_on_oauth_and_a_changed_contract_is_refused(self):
        tmp = Path(self.enterContext(tempfile.TemporaryDirectory()))
        bin_dir = stub_bin(tmp)
        (tmp / "private").mkdir()
        (tmp / "tbench").mkdir()
        (tmp / "tbench" / "termorcharness_agent.py").write_text("")
        for task in ("cad-model", "formal-crypto"):
            (tmp / "tbench/tasks/terminal-bench" / task).mkdir(parents=True)
            (tmp / "tbench/tasks/terminal-bench" / task / "task.toml").write_text("")

        def compare(job, only):
            # An exported CLAUDE_VERSION, as the previous bench asked for: the contract's value wins
            # and survives the clean-up of the CLAUDE* variables.
            env = {"PATH": f"{bin_dir}:{os.environ['PATH']}", "HOME": str(tmp), "CLAUDE_CODE_OAUTH_TOKEN": REAL_TOKEN,
                   "CLAUDE_VERSION": "0.0.1",
                   # Exported by the caller's shell: compare.sh's copy of the token must not stay exported.
                   "oauth_token": "inherited",
                   "LEAN_BIN": str(bin_dir), "ORCHARNESS_BIN": str(bin_dir), "ORCHARNESS_TBENCH": str(tmp / "tbench"),
                   "ORCHARNESS_BASH_CLAUDE": str(bin_dir / "claude"), "RELAY_PORT": "0",
                   "TBENCH": str(tmp / "tbench"), "WORK": str(tmp / "work"), "ONLY": only,
                   "TMPDIR": str(tmp / "private")}
            done = subprocess.run(["bash", str(HERE / "compare.sh"), job], env=env,
                                  capture_output=True, text=True, timeout=120)
            self.assertNotIn(REAL_TOKEN, done.stdout + done.stderr)
            return done

        first = compare("essai", "cad-model formal-crypto")
        self.assertIn("orcharness-bash: 2 task(s) without an attempt", first.stderr)
        contract = (tmp / "work/essai/contract.txt").read_text()
        self.assertIn("TASKS=cad-model formal-crypto\n", contract)
        self.assertIn("AUTH=oauth\nLEAN_BACKEND=claude\nCLAUDE_VERSION=2.1.319\n", contract)
        self.assertIn("VERIFY_REVIEW=always\nGOAL_MINUTES=150\n", contract)
        self.assertIn("SHA256 termorcharness-claude-sdk-x86_64-unknown-linux-musl=", contract)
        narrower = compare("essai", "cad-model")
        self.assertNotEqual(narrower.returncode, 0)
        self.assertIn("the contract of job essai changed", narrower.stderr)
        self.assertIn("> TASKS=cad-model", narrower.stderr)
        (tmp / "work/jobs/orphelin-orcharness-bash").mkdir(parents=True)
        orphan = compare("orphelin", "cad-model")
        self.assertIn("attempts without a recorded contract", orphan.stderr)
        # A orcharness-kernel job imported without its contract: no record of the binary that played it.
        (tmp / "work/jobs/importe-orcharness-kernel").mkdir(parents=True)
        imported = compare("importe", "cad-model")
        self.assertIn("attempts without a recorded contract", imported.stderr)
        self.assertFalse((tmp / "work/importe/contract.txt").exists())
        # With every orcharness-bash trial in place, the orcharness-kernel arm is launched through the relay.
        for task in ("cad-model", "formal-crypto"):
            trial = tmp / "work/jobs/essai-orcharness-bash" / f"{task}__abc1234"
            (trial / "agent").mkdir(parents=True)
            (trial / "agent" / "orcharness-bash.jsonl").write_text('{"role": "summary", "stop": "end_turn"}\n')
            write_result(trial, task, "orcharness_bash_agent:OrcharnessBashAgent", 1.0)
        # A probe without a model reply through the relay: the orcharness-kernel arm is not launched.
        refused = compare("essai", "cad-model formal-crypto")
        self.assertIn("OAuth relay not validated", refused.stderr)
        calls = (tmp / "calls").read_text().splitlines()
        self.assertFalse([c for c in calls if "--job-name essai-orcharness-kernel " in c + " "], calls)
        [probe] = [c for c in calls if "-sonde-" in c]
        self.assertTrue(probe.startswith("none fake none "), probe)
        self.assertIn("-i terminal-bench/cad-model -m anthropic/claude-opus-5-5 -k 1 -n 1 ", probe)
        self.assertIn(f"-o {tmp}/work/sondes ", probe)
        (tmp / "probe_ok").write_text("")
        launched = compare("essai", "cad-model formal-crypto")
        self.assertIn("orcharness-kernel: 2 task(s) without an attempt", launched.stderr)
        calls = (tmp / "calls").read_text().splitlines()
        lean_call = next(c for c in calls if "orcharness_bash_agent" in c)
        term_call = next(c for c in calls if "--job-name essai-orcharness-kernel " in c + " ")
        # Neither Harbor has the token in its environment (Docker Compose reads it): orcharness-bash's gets
        # the file its adapter reads, orcharness-kernel's the fake token only.
        self.assertTrue(lean_call.startswith("none none file "), lean_call)
        self.assertTrue(term_call.startswith("none fake none "), term_call)
        # The token file lived in a private directory outside the results, gone once the arm is over.
        token_files = (tmp / "token_files").read_text().split()
        self.assertTrue(token_files)
        for path in map(Path, token_files):
            self.assertEqual(path.parent.parent, tmp / "private", path)
            self.assertFalse(path.parent.exists(), "token file left behind")
        self.assertFalse(list((tmp / "private").iterdir()))
        self.assertIn("ORCHARNESS_SHA256=", contract)
        self.assertRegex(term_call, r"--ak relay=[1-9][0-9]* ")
        self.assertIn("--ak claude_version=2.1.319 ", term_call)
        self.assertIn("--ak flags=claude.sdk=on --ak bin_dir=", term_call)
        relay = tmp / "work/essai/relay"
        self.assertEqual(os.listdir(relay), ["ca.pem"])
        self.assertTrue((relay / "ca.pem").read_text().startswith("-----BEGIN CERTIFICATE-----"))
        self.assertNotIn(REAL_TOKEN, (tmp / "work/essai/relay.log").read_text())
        # The orcharness-kernel job is checked against the contract, then collected.
        orcharness_job = tmp / "work/jobs/essai-orcharness-kernel"
        shutil.rmtree(orcharness_job, ignore_errors=True)
        fake_orcharness_trial(orcharness_job, "cad-model", reward=1.0)
        fake_orcharness_trial(orcharness_job, "formal-crypto", reward=0.0)
        played = orcharness_job / "formal-crypto__abc1234/result.json"
        result = json.loads(played.read_text())
        result["config"]["agent"]["kwargs"]["claude_auth"] = "api-key"
        played.write_text(json.dumps(result))
        other = compare("essai", "cad-model formal-crypto")
        self.assertIn("does not follow the contract", other.stderr)
        self.assertIn("agent.kwargs.claude_auth = 'api-key', contract 'oauth'", other.stderr)
        result["config"]["agent"]["kwargs"]["claude_auth"] = "oauth"
        played.write_text(json.dumps(result))
        # The verify arm gets its own probe and its own settings, then the same checks.
        verify_missing = compare("essai", "cad-model formal-crypto")
        self.assertIn("orcharness-kernel-verify: 2 task(s) without an attempt", verify_missing.stderr)
        calls = (tmp / "calls").read_text().splitlines()
        self.assertTrue([c for c in calls if "--job-name essai-orcharness-kernel-verify-sonde-" in c], calls)
        verify_call = next(c for c in calls if "--job-name essai-orcharness-kernel-verify " in c + " ")
        self.assertTrue(verify_call.startswith("none fake none "), verify_call)
        self.assertIn("--ak review=always --ak goal_minutes=150 ", verify_call)
        verify_job = tmp / "work/jobs/essai-orcharness-kernel-verify"
        shutil.rmtree(verify_job, ignore_errors=True)
        fake_orcharness_trial(verify_job, "cad-model", reward=1.0, arm="orcharness-kernel-verify")
        # A trial of the product-defaults settings in the verify job is out of contract.
        fake_orcharness_trial(verify_job, "formal-crypto", reward=1.0, arm="orcharness-kernel")
        mixed = compare("essai", "cad-model formal-crypto")
        self.assertIn("orcharness-kernel-verify: job", mixed.stderr)
        self.assertIn("agent.kwargs.review = None, contract 'always'", mixed.stderr)
        shutil.rmtree(verify_job / "formal-crypto__abc1234")
        fake_orcharness_trial(verify_job, "formal-crypto", reward=1.0, arm="orcharness-kernel-verify")
        done = compare("essai", "cad-model formal-crypto")
        self.assertEqual(done.returncode, 0, done.stderr)
        rapport = (tmp / "work/essai/rapport.md").read_text()
        self.assertIn("Tasks compared: 2", rapport)
        self.assertIn("**orcharness-kernel-verify kept** (50.0 points, threshold 5)", rapport)


if __name__ == "__main__":
    unittest.main()
