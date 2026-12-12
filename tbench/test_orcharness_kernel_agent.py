"""Tests of the pure parts of tbench/orcharness_kernel_agent.py, without Harbor, Docker or a model.

    python3.12 -I -B tbench/test_orcharness_kernel_agent.py

Harbor itself needs Python 3.12; so does orcharness_kernel_agent.py at import (`str | None` in its
signatures). The Harbor modules it imports are replaced by stubs below: only what the
agent calls is there.
"""

import asyncio
import hashlib
import json
import re
import sqlite3
import subprocess
import sys
import tempfile
import time
import types
import unittest
from unittest import mock
from contextlib import closing
from pathlib import Path

HERE = Path(__file__).resolve().parent


def install_harbor_stubs() -> None:
    def module(name: str, **attrs) -> None:
        mod = types.ModuleType(name)
        mod.__dict__.update(attrs)
        sys.modules[name] = mod

    class AgentCapabilities:
        def __init__(self, **kwargs):
            self.__dict__.update(kwargs)

    class BaseInstalledAgent:
        def __init__(self, logs_dir=None, model_name=None, extra_env=None, **kwargs):
            self.logs_dir = Path(logs_dir) if logs_dir else None
            self.model_name = model_name
            self.skills_dir = None
            self.mcp_servers = []
            self._extra_env = extra_env or {}

        def _get_env(self, key):
            return self._extra_env.get(key)

    def with_prompt_template(function):
        return function

    for name in ("harbor", "harbor.agents", "harbor.agents.installed", "harbor.environments",
                 "harbor.models", "harbor.models.agent"):
        module(name)
    module("harbor.agents.capabilities", AgentCapabilities=AgentCapabilities)
    module("harbor.agents.installed.base", BaseInstalledAgent=BaseInstalledAgent,
           with_prompt_template=with_prompt_template)
    module("harbor.environments.base", BaseEnvironment=object)
    module("harbor.models.agent.context", AgentContext=types.SimpleNamespace)


install_harbor_stubs()
sys.path.insert(0, str(HERE))
import orcharness_kernel_agent as agent  # noqa: E402
import journal_snapshot  # noqa: E402
import worktree_result  # noqa: E402

KEY = "sk-ant-api03-FAKEFAKEFAKEFAKE0123456789"
TOKEN = "sk-ant-oat01-FAKEFAKEFAKEFAKE0123456789"


def args(engine: str, **extra) -> list:
    return agent.harness_args(
        engine, agent.CONSIGNE, model=extra.pop("model", "m"), effort=extra.pop("effort", "medium"),
        flags=["search.grep"], turn_timeout=10, cell_timeout=5, max_tool_calls=7, mcp=[], **extra,
    )


class CommandConstruction(unittest.TestCase):
    def test_codex_command_is_the_one_of_before(self):
        self.assertEqual(args("codex", effort="xhigh"), [
            str(agent.HARNESS), "run", "$dir", "--consigne-file", str(agent.CONSIGNE), "--in-place", "--yes", "--grant", "task",
            "--engine", "orcharness", "--data", str(agent.DATA), "--codex-home", str(agent.CODEX_HOME),
            "--credentials", "file", "--turn-timeout", "10", "--cell-timeout", "5",
            "--max-tool-calls", "7", "--codex-login-file", str(agent.SECRETS / "codex-login.json"),
            "--model", "m", "--effort", "xhigh", "--flag", "search.grep",
        ])

    def test_the_goal_loop_is_asked_with_its_time_limit(self):
        settings = {"model_name": "anthropic/claude-opus-5-5", "engine": "claude"}
        for value in (140, "140"):
            line = agent.OrcharnessAgent(goal_minutes=value, **settings)._args()
            self.assertEqual(line[line.index("--goal") + 1:line.index("--goal") + 3],
                             ["--goal-max-minutes", "140"])
            self.assertNotIn("--goal-check", line)
        self.assertNotIn("--goal", agent.OrcharnessAgent(**settings)._args())
        for value in (0, "0"):
            with self.subTest(value=value), self.assertRaisesRegex(ValueError, "goal_minutes must be a positive"):
                agent.OrcharnessAgent(goal_minutes=value, **settings)._args()

    def test_claude_command_names_the_key_file_never_its_value(self):
        line = args("claude", model="claude-opus-5-5")
        self.assertEqual(line[line.index("--engine") + 1], "claude@orcharness")
        self.assertEqual(line[line.index("--claude-api-key-file") + 1], str(agent.SECRETS / "claude-api-key"))
        self.assertEqual(line[line.index("--claude-model") + 1], "claude-opus-5-5")
        self.assertEqual(line[line.index("--claude-effort") + 1], "medium")
        for codex_only in ("--codex-home", "--credentials", "--model", "--effort"):
            self.assertNotIn(codex_only, line)
        command = agent.shell_command(line)
        self.assertIn('"$dir"', command)
        self.assertNotIn(KEY, command)

    def test_claude_on_a_token_names_the_token_variable_never_its_value(self):
        line = args("claude", auth="oauth")
        self.assertEqual(line[line.index("--claude-oauth-token-file") + 1], str(agent.SECRETS / "claude-oauth-token"))
        self.assertNotIn("--claude-api-key-file", line)
        self.assertNotIn(TOKEN, agent.shell_command(line))
        with self.assertRaises(RuntimeError):
            args("claude", auth="login")

    def test_unknown_engine_is_refused(self):
        with self.assertRaises(RuntimeError):
            args("gemini")

    def test_workers_use_the_same_worktree_command_as_the_control(self):
        control = args("codex", worktree=True)
        self.assertNotIn("--in-place", control)
        self.assertNotIn("--workers", control)
        treatment = args("codex", worktree=True, workers=True)
        treatment.remove("--workers")
        self.assertEqual(treatment, control)
        with self.assertRaisesRegex(ValueError, "require worktree"):
            args("codex", workers=True)

    def test_claude_is_installed_as_harbor_installs_it(self):
        pinned = agent.claude_install_command("2.1.322")
        self.assertIn("bootstrap.sh | bash -s -- 2.1.322;", pinned)
        self.assertIn("npm install -g @anthropic-ai/claude-code@2.1.322;", pinned)
        self.assertTrue(pinned.endswith("claude --version"))
        latest = agent.claude_install_command(None)
        self.assertIn("bash -s --;", latest)
        self.assertIn("@anthropic-ai/claude-code;", latest)
        self.assertEqual(agent.claude_version_of("downloading…\n2.1.322 (Claude Code)\n"), "2.1.322")
        self.assertIsNone(agent.claude_version_of(""))


class WorktreeResult(unittest.TestCase):
    def test_binary_checkpoint_transfers_only_the_coordinator_and_refuses_drift(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            repo, worker, coordinator = (root / name for name in ("repo", "worker", "coordinator"))
            repo.mkdir()
            git = worktree_result.git
            git(repo, "init", "-q")
            git(repo, "config", "user.name", "fixture")
            git(repo, "config", "user.email", "fixture@example.org")
            (repo / "obsolete").write_text("old")
            git(repo, "add", ".")
            git(repo, "commit", "-qm", "base")
            base = worktree_result.clean_head(repo)
            for worktree in (worker, coordinator):
                git(repo, "worktree", "add", "--detach", str(worktree), base)
            (worker / "worker-only").write_text("do not transfer")
            git(worker, "add", ".")
            git(worker, "commit", "-qm", "worker")
            (coordinator / "obsolete").unlink()
            binary = b"\0\xff" * 100
            (coordinator / "result.bin").write_bytes(binary)
            git(coordinator, "add", "-A")
            git(coordinator, "commit", "-qm", "coordinator")
            final = git(coordinator, "rev-parse", "HEAD").decode().strip()
            reference = "refs/orcharness/checkpoints/coordinator"
            git(repo, "update-ref", reference, final)
            journal = root / "journal.sqlite3"
            with closing(sqlite3.connect(journal)) as db, db:
                db.execute("CREATE TABLE events(seq INTEGER PRIMARY KEY, task_id TEXT, kind TEXT, payload TEXT)")
                created = {"repo": str(repo), "base": base, "checkpointRef": reference}
                db.executemany("INSERT INTO events(task_id, kind, payload) VALUES (?, ?, ?)", [
                    ("coordinator", "task.created", json.dumps(created)),
                    ("worker", "task.created", json.dumps({"worker": {"coordinator": "coordinator"}})),
                    ("worker", "turn.started", "{}"),
                    ("coordinator", "checkpoint.created", json.dumps({"commit": final})),
                    ("worker", "checkpoint.created", json.dumps({"commit": git(worker, "rev-parse", "HEAD").decode().strip()})),
                ])
            (repo / "obsolete").write_text("concurrent edit")
            with self.assertRaisesRegex(ValueError, "outside HEAD"):
                worktree_result.transfer(repo, journal, base)
            self.assertFalse((repo / "result.bin").exists())
            self.assertEqual((repo / "obsolete").read_text(), "concurrent edit")
            (repo / "obsolete").write_text("old")
            with self.assertRaisesRegex(ValueError, "coordinator did not start"):
                worktree_result.transfer(repo, journal, base)
            with closing(sqlite3.connect(journal)) as db, db:
                db.execute("INSERT INTO events(task_id, kind, payload) VALUES (?, ?, ?)",
                           ("coordinator", "turn.started", "{}"))
            git(repo, "update-ref", reference, base)
            with self.assertRaisesRegex(ValueError, "differs from its Git ref"):
                worktree_result.transfer(repo, journal, base)
            git(repo, "update-ref", reference, final)
            worktree_result.transfer(repo, journal, base)
            self.assertEqual((repo / "result.bin").read_bytes(), binary)
            self.assertFalse((repo / "obsolete").exists())
            self.assertFalse((repo / "worker-only").exists())
            self.assertEqual(git(repo, "rev-parse", "HEAD").decode().strip(), base)

    def test_usage_and_workers_are_read_from_the_journal(self):
        def request(tokens, total):
            return {"tokenUsage": {
                "last": {"inputTokens": tokens, "outputTokens": 10},
                "total": {"inputTokens": total},
            }}

        with tempfile.TemporaryDirectory() as tmp:
            logs = Path(tmp)
            journal(logs / "journal.sqlite3", [
                ("task.created", {"worker": {"coordinator": "root"}}),
                ("task.created", {"runOptions": {"workers": True}}),
                ("worker.spawned", {}),
                ("engine.codex.usage", request(100, 100)),
                ("engine.codex.usage", request(30, 30)),
                ("engine.codex.usage", request(20, 120)),
            ])
            (logs / "worktree-status.txt").write_text("applied\n")
            orcharness = agent.OrcharnessAgent(logs_dir=tmp, model_name="openai/m", worktree="on")
            orcharness._request_cost = lambda last: last["inputTokens"] / 1000
            context = types.SimpleNamespace(cost_usd=None)
            orcharness.populate_context_post_run(context)
            self.assertEqual(context.metadata["worktreeStatus"], "applied")
            self.assertTrue(context.metadata["workersEnabled"])
            self.assertEqual(context.metadata["workers"], 1)
            self.assertEqual((context.n_input_tokens, context.n_output_tokens), (150, 30))
            self.assertAlmostEqual(context.cost_usd, 0.15)


class Credentials(unittest.TestCase):
    def test_the_key_passes_through_the_run_environment_only(self):
        self.assertEqual(agent.api_key_env("ANTHROPIC_API_KEY", {"ANTHROPIC_API_KEY": KEY}.get),
                         {"ANTHROPIC_API_KEY": KEY})

    def test_missing_key_and_oauth_token_are_refused_without_their_value(self):
        with self.assertRaises(RuntimeError) as missing:
            agent.api_key_env("ANTHROPIC_API_KEY", {}.get)
        self.assertIn("ANTHROPIC_API_KEY", str(missing.exception))
        token = "sk-ant-oat01-SECRETSECRETSECRET"
        with self.assertRaises(RuntimeError) as oauth:
            agent.api_key_env("ANTHROPIC_API_KEY", {"ANTHROPIC_API_KEY": token}.get)
        self.assertNotIn(token, str(oauth.exception))
        for name in ("CLAUDE_CODE_OAUTH_TOKEN", "lower_case", ""):
            with self.assertRaises(RuntimeError):
                agent.api_key_env(name, {name: KEY}.get)

    def test_the_token_passes_through_the_run_environment_only(self):
        self.assertEqual(agent.oauth_token_env({"CLAUDE_CODE_OAUTH_TOKEN": TOKEN}.get),
                         {"CLAUDE_CODE_OAUTH_TOKEN": TOKEN})
        with self.assertRaises(RuntimeError) as missing:
            agent.oauth_token_env({}.get)
        self.assertIn("claude setup-token", str(missing.exception))
        with self.assertRaises(RuntimeError) as key:
            agent.oauth_token_env({"CLAUDE_CODE_OAUTH_TOKEN": KEY}.get)
        self.assertNotIn(KEY, str(key.exception))

    def test_one_credential_kind_by_a_fixed_rule(self):
        kind = agent.claude_auth_kind
        both = {"ANTHROPIC_API_KEY": KEY, "CLAUDE_CODE_OAUTH_TOKEN": TOKEN}
        # The explicit choice wins; Harbor's switch next; else the only credential set.
        self.assertEqual(kind("oauth", "ANTHROPIC_API_KEY", both.get), "oauth")
        self.assertEqual(kind("api-key", "ANTHROPIC_API_KEY", both.get), "api-key")
        self.assertEqual(kind(None, "ANTHROPIC_API_KEY", dict(both, CLAUDE_FORCE_OAUTH="1").get), "oauth")
        self.assertEqual(kind(None, "ANTHROPIC_API_KEY", dict(both, CLAUDE_FORCE_OAUTH="false").get), "api-key")
        self.assertEqual(kind(None, "ANTHROPIC_API_KEY", {"CLAUDE_CODE_OAUTH_TOKEN": TOKEN}.get), "oauth")
        self.assertEqual(kind(None, "ANTHROPIC_API_KEY", {"ANTHROPIC_API_KEY": KEY}.get), "api-key")
        refused = [
            (None, both),  # both set, no choice: never a silent pick
            (None, {}),
            ("api-key", dict(both, CLAUDE_FORCE_OAUTH="1")),
            ("oauth", dict(both, CLAUDE_FORCE_OAUTH="0")),
            (None, dict(both, CLAUDE_FORCE_OAUTH="maybe")),
            ("login", both),
        ]
        for requested, env in refused:
            with self.assertRaises(RuntimeError) as error:
                kind(requested, "ANTHROPIC_API_KEY", env.get)
            self.assertNotIn(KEY, str(error.exception))
            self.assertNotIn(TOKEN, str(error.exception))
        self.assertEqual(agent.claude_secrets("ANTHROPIC_API_KEY", both.get), [KEY, TOKEN])


def journal(path: Path, events: list) -> None:
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("CREATE TABLE events (seq INTEGER PRIMARY KEY, kind TEXT, payload TEXT)")
        for kind, payload in events:
            db.execute("INSERT INTO events (kind, payload) VALUES (?, ?)", (kind, json.dumps(payload)))


def usage(input_tokens, cache_read, cache_write, output, usd, priced=True):
    return ("budget.usage", {"tokens": 0, "usd": usd, "priced": priced, "models": [
        {"model": "claude-opus-5-5", "input": input_tokens, "cacheRead": cache_read,
         "cacheWrite": cache_write, "cacheWriteLong": 0, "output": output}]})


class LogsAndUsage(unittest.TestCase):
    def test_scrub_masks_the_key_everywhere_and_keeps_the_journal_readable(self):
        with tempfile.TemporaryDirectory() as tmp:
            logs = Path(tmp)
            (logs / "orcharness.txt").write_text(f"error: bad key {KEY}\n")
            (logs / "sub").mkdir()
            (logs / "sub" / "clean.txt").write_text("nothing\n")
            journal(logs / "journal.sqlite3", [("engine.message", {"text": f"key={KEY}"})])
            (logs / "sub" / "token.txt").write_text(f"CLAUDE_CODE_OAUTH_TOKEN={TOKEN}\n")
            changed = agent.scrub(logs, [KEY, TOKEN])
            self.assertEqual(sorted(changed), ["journal.sqlite3", "orcharness.txt", "sub/token.txt"])
            for path in logs.rglob("*"):
                if path.is_file():
                    self.assertNotIn(KEY.encode(), path.read_bytes())
                    self.assertNotIn(TOKEN.encode(), path.read_bytes())
            with closing(sqlite3.connect(logs / "journal.sqlite3")) as db:
                text = json.loads(db.execute("SELECT payload FROM events").fetchone()[0])["text"]
            self.assertEqual(text, "key=" + "*" * len(KEY))
            self.assertEqual(agent.scrub(logs, []), [])

    def test_claude_usage_reads_budget_usage(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "journal.sqlite3"
            journal(path, [usage(100, 900, 50, 20, 0.5), usage(10, 1000, 0, 30, 0.9)])
            with closing(sqlite3.connect(path)) as db:
                got = agent.claude_usage(db)
            self.assertEqual((got["input"], got["cached"], got["output"], got["cost"]), (2060, 1900, 50, 0.9))
            journal(Path(tmp) / "unpriced.sqlite3", [usage(1, 0, 0, 1, 0.1, priced=False)])
            with closing(sqlite3.connect(Path(tmp) / "unpriced.sqlite3")) as db:
                self.assertIsNone(agent.claude_usage(db)["cost"])


class FakeEnvironment:
    """Records the agent's commands and what it uploads; root's commands apart."""

    def __init__(self, stdout="", agent_stdout=""):
        self.calls = []
        self.root_calls = []
        self.uploads = {}
        self.modes = {}
        self.stdout = stdout
        self.agent_stdout = agent_stdout

    async def exec(self, command, user=None, env=None, cwd=None, timeout_sec=None):
        (self.root_calls if user == "root" else self.calls).append({"command": command, "env": env, "cwd": cwd})
        stdout = self.stdout if user == "root" else self.agent_stdout
        return types.SimpleNamespace(return_code=0, stdout=stdout, stderr="")

    async def upload_file(self, source_path, target_path):
        self.uploads[target_path] = Path(source_path).read_text()
        self.modes[target_path] = Path(source_path).stat().st_mode & 0o777

    def secret_uploads(self):
        return {target: text for target, text in self.uploads.items() if target.startswith(str(agent.SECRETS))}

    def assert_no_secret_in_calls(self, test, *secrets):
        """No secret in any exec's command, env or cwd: Harbor turns env into argv."""
        every_call = json.dumps(self.calls + self.root_calls)
        for secret in secrets:
            test.assertNotIn(secret, every_call)


def as_agent_and_root(orcharness):
    """exec_as_agent / exec_as_root as Harbor's, on the fake environment."""
    async def exec_as_agent(env_, command, env=None, **_):
        return await env_.exec(command=command, env=env)

    async def exec_as_root(env_, command, env=None, **_):
        return await env_.exec(command=command, env=env, user="root")

    orcharness.exec_as_agent = exec_as_agent
    orcharness.exec_as_root = exec_as_root


CODEX_ACCESS = "eyJhbGciOiJub25lIn0.eyJleHAiOjk5OTk5OTk5OTl9.FAKEFAKE"
CODEX_EXPIRED = "eyJhbGciOiJub25lIn0.eyJleHAiOjF9.FAKEFAKE"
CODEX_REFRESH = "rt-FAKE-REFRESH-0123456789"


class CodexRun(unittest.TestCase):
    def run_codex(self, tmp, auth_text, environment=None):
        auth = Path(tmp) / "auth.json"
        auth.write_text(auth_text)
        logs = Path(tmp) / "logs"
        logs.mkdir(exist_ok=True)
        orcharness = agent.OrcharnessAgent(logs_dir=logs, model_name="openai/m")
        orcharness._owner = "1000:1000"
        environment = environment or FakeEnvironment()
        as_agent_and_root(orcharness)
        with mock.patch.dict(agent.os.environ, {"CODEX_AUTH_JSON_PATH": str(auth)}):
            asyncio.run(orcharness.run("Fix it", environment, types.SimpleNamespace()))
        return orcharness, environment, logs

    def test_only_the_access_token_reaches_the_trial_in_a_private_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            orcharness, environment, logs = self.run_codex(tmp, json.dumps({"auth_mode": "chatgpt", "tokens": {
                "access_token": CODEX_ACCESS, "refresh_token": CODEX_REFRESH, "account_id": "acct-fake"}}))
            ((secret, text),) = environment.secret_uploads().items()
            self.assertEqual(json.loads(text), {"access_token": CODEX_ACCESS, "account_id": "acct-fake"})
            self.assertEqual(environment.modes[secret], 0o600)
            self.assertIn(f"chown 1000:1000 {secret} && chmod 600 {secret}", [c["command"] for c in environment.root_calls])
            self.assertNotIn("auth.json", json.dumps(environment.uploads))
            self.assertNotIn(CODEX_REFRESH, json.dumps(environment.uploads))
            environment.assert_no_secret_in_calls(self, CODEX_ACCESS, CODEX_REFRESH, "acct-fake")
            (call,) = environment.calls
            self.assertIsNone(call["env"])
            self.assertIn(f"--codex-login-file {secret}", call["command"])
            # Removed after the run, whatever orcharness did with it.
            self.assertEqual(environment.root_calls[-1]["command"], f"rm -f {secret}")
            context = types.SimpleNamespace()
            orcharness.populate_context_post_run(context)
            self.assertIs(context.metadata["credentialExpired"], False)

    def test_a_token_expired_before_the_run_ended_marks_the_trial(self):
        with tempfile.TemporaryDirectory() as tmp:
            orcharness, _, logs = self.run_codex(tmp, json.dumps({"auth_mode": "chatgpt", "tokens": {
                "access_token": CODEX_EXPIRED, "refresh_token": CODEX_REFRESH, "account_id": "acct-fake"}}))
            context = types.SimpleNamespace()
            orcharness.populate_context_post_run(context)
            self.assertIs(context.metadata["credentialExpired"], True)

    def test_a_token_without_an_integer_expiry_invalidates_the_trial(self):
        for payload in ("eyJleHAiOjEuNX0", "e30", "eyJleHAiOnRydWV9"):
            with self.subTest(payload=payload), tempfile.TemporaryDirectory() as tmp:
                orcharness, _, _ = self.run_codex(tmp, json.dumps({"auth_mode": "chatgpt", "tokens": {
                    "access_token": f"eyJhbGciOiJub25lIn0.{payload}.FAKE", "account_id": "acct-fake"}}))
                context = types.SimpleNamespace()
                orcharness.populate_context_post_run(context)
                self.assertIs(context.metadata["credentialExpired"], True)

    def test_the_secret_file_is_removed_whatever_fails(self):
        class FailingRun(FakeEnvironment):
            async def exec(self, command, user=None, env=None, cwd=None, timeout_sec=None):
                result = await super().exec(command, user, env, cwd, timeout_sec)
                if user != "root" and "orcharness.txt" in command:
                    raise RuntimeError("run failed")
                return result

        with tempfile.TemporaryDirectory() as tmp, self.assertRaises(RuntimeError):
            environment = FailingRun()
            try:
                self.run_codex(tmp, json.dumps({"auth_mode": "chatgpt", "tokens": {
                    "access_token": CODEX_ACCESS, "account_id": "acct-fake"}}), environment)
            finally:
                (secret,) = environment.secret_uploads()
                self.assertEqual(environment.root_calls[-1]["command"], f"rm -f {secret}")

    def test_an_auth_json_without_a_chatgpt_login_is_refused_without_its_content(self):
        with tempfile.TemporaryDirectory() as tmp:
            auth = Path(tmp) / "auth.json"
            for text in ('{"auth_mode": "apikey", "OPENAI_API_KEY": "sk-FAKE"}', "not json",
                         '{"auth_mode": "chatgpt", "tokens": {"access_token": "", "account_id": "a"}}'):
                auth.write_text(text)
                with self.subTest(text=text), self.assertRaisesRegex(RuntimeError, "ne contient pas de login ChatGPT") as caught:
                    agent.codex_login(auth)
                self.assertNotIn("FAKE", str(caught.exception))


class JournalSnapshots(unittest.TestCase):
    def test_periodic_snapshot_reads_committed_wal_while_a_writer_is_active(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "live.sqlite3"
            published = Path(tmp) / "journal.sqlite3"

            def wait_for_rows(expected):
                deadline = time.monotonic() + 5
                while time.monotonic() < deadline:
                    if published.exists():
                        with closing(sqlite3.connect(published)) as db:
                            count = db.execute("SELECT count(*) FROM events").fetchone()[0]
                            self.assertEqual(count % 2, 0, "published half a transaction")
                            if count == expected:
                                self.assertEqual(db.execute("PRAGMA integrity_check").fetchone(), ("ok",))
                                return
                    time.sleep(0.01)
                self.fail(f"the periodic snapshot never published {expected} committed rows")

            with closing(sqlite3.connect(source)) as writer:
                writer.execute("PRAGMA journal_mode=WAL")
                writer.execute("PRAGMA wal_autocheckpoint=0")
                with writer:
                    writer.execute("CREATE TABLE events (payload TEXT)")
                    writer.executemany("INSERT INTO events VALUES (?)", [("first",), ("second",)])
                writer.execute("INSERT INTO events VALUES ('uncommitted')")
                worker = subprocess.Popen([sys.executable, journal_snapshot.__file__,
                                           source, published, "--interval", "0.02"])
                try:
                    wait_for_rows(2)
                    writer.execute("INSERT INTO events VALUES ('paired')")
                    writer.commit()
                    writer.execute("INSERT INTO events VALUES ('still uncommitted')")
                    wait_for_rows(4)
                finally:
                    worker.terminate()
                    worker.wait(timeout=5)
                writer.rollback()
                with writer:
                    writer.executemany("INSERT INTO events VALUES (?)", [("final",), ("pair",)])
                journal_snapshot.snapshot(source, published)
            with closing(sqlite3.connect(published)) as db:
                self.assertEqual(db.execute("SELECT count(*) FROM events").fetchone(), (6,))
                self.assertEqual(db.execute("PRAGMA journal_mode").fetchone(), ("delete",))
            self.assertFalse(published.with_name("journal.sqlite3-wal").exists())

    def test_cancelling_an_in_progress_backup_keeps_the_published_snapshot(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "live.sqlite3"
            published = Path(tmp) / "journal.sqlite3"
            with closing(sqlite3.connect(source)) as writer:
                writer.execute("PRAGMA journal_mode=WAL")
                with writer:
                    writer.execute("CREATE TABLE events (payload TEXT)")
                    writer.execute("INSERT INTO events VALUES ('previous snapshot')")
                journal_snapshot.snapshot(source, published)
                with writer:
                    writer.executemany("INSERT INTO events VALUES (?)", [("x" * 4096,)] * 40)
                before = published.read_bytes()
                interrupted_copy = """
import functools, os, runpy, signal, sqlite3, sys

class InterruptibleConnection(sqlite3.Connection):
    def backup(self, target, **kwargs):
        def interrupt(status, remaining, total):
            assert remaining > 0
            print("backup entered", flush=True)
            os.kill(os.getpid(), signal.SIGTERM)
        super().backup(target, pages=1, progress=interrupt)

sqlite3.connect = functools.partial(sqlite3.connect, factory=InterruptibleConnection)
runpy.run_path(sys.argv.pop(1), run_name="__main__")
"""
                run = subprocess.run([sys.executable, "-c", interrupted_copy, journal_snapshot.__file__,
                                      source, published, "--interval", "0.01"],
                                     capture_output=True, text=True, check=True, timeout=5)
                self.assertEqual(run.stdout.strip(), "backup entered")
                self.assertEqual(published.read_bytes(), before)
                self.assertEqual(list(Path(tmp).glob(".journal-*")), [])
                with closing(sqlite3.connect(published)) as db:
                    self.assertEqual(db.execute("SELECT payload FROM events").fetchall(), [("previous snapshot",)])


class ClaudeRun(unittest.TestCase):
    def test_the_final_snapshot_starts_after_the_periodic_worker_is_joined(self):
        with tempfile.TemporaryDirectory() as tmp:
            orcharness = agent.OrcharnessAgent(logs_dir=tmp, model_name="anthropic/claude-opus-5-5", engine="claude",
                                       effort="medium", extra_env={"ANTHROPIC_API_KEY": KEY})
            environment = FakeEnvironment()
            as_agent_and_root(orcharness)
            asyncio.run(orcharness.run("Fix it", environment, types.SimpleNamespace()))
            (call,) = environment.calls
            script = call["command"]
            loop = script.index(f"{agent.JOURNAL_SNAPSHOT} --interval 60 2>> {agent.JOURNAL_SNAPSHOT_LOG} &")
            run = script.index("> /logs/agent/orcharness.txt")
            stop = script.index("\nstop_journal_snapshots\n")
            final = script.rindex(agent.FINAL_JOURNAL_SNAPSHOT)
            self.assertLess(script.index('wait "$snapshots"'), loop)
            self.assertLess(loop, run)
            self.assertLess(run, stop)
            self.assertLess(stop, final)
            subprocess.run(["sh", "-n"], input=script, text=True, check=True)

    def test_cancellation_attempts_a_final_snapshot_in_a_separate_exec(self):
        with tempfile.TemporaryDirectory() as tmp:
            orcharness = agent.OrcharnessAgent(logs_dir=tmp)
            environment = FakeEnvironment()
            orcharness.exec_as_agent = mock.AsyncMock(side_effect=[
                asyncio.CancelledError(), types.SimpleNamespace(return_code=1),
            ])
            with self.assertLogs(agent.__name__, "WARNING") as log:
                with self.assertRaises(asyncio.CancelledError):
                    asyncio.run(orcharness._exec_trial(environment, "run"))
            self.assertEqual(orcharness.exec_as_agent.await_args_list, [
                mock.call(environment, command="run", env=None),
                mock.call(environment, command=agent.FINAL_JOURNAL_SNAPSHOT, timeout_sec=150),
            ])
            self.assertIn(str(agent.JOURNAL_SNAPSHOT_LOG), log.output[0])

    def test_run_and_post_run(self):
        with tempfile.TemporaryDirectory() as tmp:
            orcharness = agent.OrcharnessAgent(logs_dir=tmp, model_name="anthropic/claude-opus-5-5", engine="claude",
                                       effort="medium", extra_env={"ANTHROPIC_API_KEY": KEY})
            environment = FakeEnvironment()
            as_agent_and_root(orcharness)
            asyncio.run(orcharness.run("Fix it", environment, types.SimpleNamespace()))
            (call,) = environment.calls
            # The key in a private file orcharness deletes, never in an env or a command.
            ((secret, text),) = environment.secret_uploads().items()
            self.assertEqual((text, environment.modes[secret]), (KEY, 0o600))
            self.assertIsNone(call["env"])
            self.assertIn(f"--claude-api-key-file {secret}", call["command"])
            environment.assert_no_secret_in_calls(self, KEY)
            self.assertIn("--engine claude@orcharness", call["command"])
            self.assertIn('ORCHARNESS_KERNEL_CLAUDE="$(command -v claude)"', call["command"])
            self.assertNotIn("auth.json", call["command"])
            # The instruction is a file the harness reads, never part of a command line.
            self.assertEqual(environment.uploads, {str(agent.CONSIGNE): "Fix it", str(agent.SKILLS): "\n", secret: KEY})
            self.assertIn(f"--consigne-file {agent.CONSIGNE}", call["command"])
            self.assertNotIn("Fix it", call["command"])
            self.assertEqual(environment.root_calls[0]["command"], f"chmod 644 {agent.CONSIGNE} {agent.SKILLS}")
            # What the run left in /logs/agent: a log echoing the key, orcharness's journal.
            (Path(tmp) / "orcharness.txt").write_text(f"{KEY}\n")
            (Path(tmp) / "exit-code.txt").write_text("0\n")
            journal(Path(tmp) / "journal.sqlite3", [usage(100, 900, 50, 20, 0.5)])
            context = types.SimpleNamespace()
            orcharness.populate_context_post_run(context)
            self.assertNotIn(KEY.encode(), (Path(tmp) / "orcharness.txt").read_bytes())
            self.assertEqual((context.n_input_tokens, context.n_cache_tokens, context.n_output_tokens),
                             (1050, 900, 20))
            self.assertEqual(context.cost_usd, 0.5)
            self.assertEqual(context.metadata["engine"], "claude@orcharness")
            self.assertEqual(context.metadata["scrubbedFiles"], 1)

    def test_run_and_post_run_on_the_operators_token(self):
        with tempfile.TemporaryDirectory() as tmp:
            # Both exported: the explicit choice decides, and both are scrubbed.
            orcharness = agent.OrcharnessAgent(logs_dir=tmp, model_name="anthropic/claude-opus-5-5", engine="claude",
                                       claude_auth="oauth",
                                       extra_env={"ANTHROPIC_API_KEY": KEY, "CLAUDE_CODE_OAUTH_TOKEN": TOKEN})
            environment = FakeEnvironment()
            as_agent_and_root(orcharness)
            asyncio.run(orcharness.run("Fix it", environment, types.SimpleNamespace()))
            (call,) = environment.calls
            # The token in a private file orcharness deletes, never in an env or a command.
            ((secret, text),) = environment.secret_uploads().items()
            self.assertEqual((text, environment.modes[secret]), (TOKEN, 0o600))
            self.assertIsNone(call["env"])
            self.assertIn(f"--claude-oauth-token-file {secret}", call["command"])
            self.assertNotIn("--claude-api-key-file", call["command"])
            environment.assert_no_secret_in_calls(self, TOKEN, KEY)
            self.assertEqual(environment.root_calls[-1]["command"], f"rm -f {secret}")
            (Path(tmp) / "orcharness.txt").write_text(f"{TOKEN} {KEY}\n")
            (Path(tmp) / "exit-code.txt").write_text("0\n")
            journal(Path(tmp) / "journal.sqlite3", [usage(100, 900, 50, 20, 0.5),
                                                     ("engine.message", {"text": TOKEN})])
            context = types.SimpleNamespace()
            orcharness.populate_context_post_run(context)
            for path in Path(tmp).rglob("*"):
                if path.is_file():
                    self.assertNotIn(TOKEN.encode(), path.read_bytes())
                    self.assertNotIn(KEY.encode(), path.read_bytes())
            self.assertEqual(context.metadata["claudeAuth"], "oauth")
            self.assertEqual(context.metadata["scrubbedFiles"], 2)
            self.assertNotIn(TOKEN, json.dumps(context.metadata))

    def test_a_refused_credential_starts_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            orcharness = agent.OrcharnessAgent(logs_dir=tmp, engine="claude", claude_auth="oauth",
                                       extra_env={"ANTHROPIC_API_KEY": KEY})
            environment = FakeEnvironment()
            with self.assertRaises(RuntimeError):
                asyncio.run(orcharness.run("Fix it", environment, types.SimpleNamespace()))
            self.assertEqual(environment.calls, [])

    def test_engine_is_checked_at_construction(self):
        with self.assertRaises(ValueError):
            agent.OrcharnessAgent(logs_dir=None, engine="gemini")
        with self.assertRaises(ValueError):
            agent.OrcharnessAgent(logs_dir=None, engine="claude", claude_auth="login")


class ReviewArm(unittest.TestCase):
    """The H3 review arm (tools/bench/decisive/README.md, G2): the pre-registered trigger reaches
    orcharness, and the journal proves whether the reviewer ran and what it cost."""

    def test_the_review_policy_is_a_file_named_on_the_command_line(self):
        self.assertNotIn("--review-config", args("codex"))
        line = args("codex", review="always")
        self.assertEqual(line[line.index("--review-config") + 1], str(agent.REVIEW_CONFIG))
        flags = ["search.grep", "runtime.context=on", "runtime.verify=on"]
        self.assertEqual(json.loads(agent.review_config("always", flags)), {"trigger": "always"})
        with self.assertRaises(ValueError):
            agent.review_config("always", ["runtime.verify=off"])
        with self.assertRaises(ValueError):
            agent.review_config("sometimes", flags)
        orcharness = agent.OrcharnessAgent(logs_dir=None, review="always", flags=",".join(flags))
        self.assertIn("--review-config", orcharness._args())
        # Refused at construction, before any container: no silent arm without review.
        with self.assertRaises(ValueError):
            agent.OrcharnessAgent(logs_dir=None, review="always")
        # claude@orcharness keeps its one credential beside the review policy, never a value on the line.
        line = args("claude", review="always", auth="oauth")
        self.assertIn("--review-config", line)
        self.assertIn("--claude-oauth-token-file", line)
        self.assertNotIn("--claude-api-key-file", line)
        self.assertFalse(any(a.startswith("sk-ant") for a in line))

    def test_claude_keeps_the_cli_transport_unless_the_flags_name_one(self):
        # claude.sdk, on by default in the harness, is off here unless the flags name it: the bridge
        # (gap G4) is installed only when asked for.
        self.assertEqual(agent.OrcharnessAgent(logs_dir=None, engine="claude").flags,
                         ["search.grep", "claude.sdk=off"])
        named = agent.OrcharnessAgent(logs_dir=None, engine="claude", flags="search.grep,claude.sdk=on")
        self.assertEqual(named.flags, ["search.grep", "claude.sdk=on"])
        self.assertEqual(agent.OrcharnessAgent(logs_dir=None).flags, ["search.grep"])

    def test_a_claude_review_arm_needs_the_sdk_transport(self):
        # The Claude review loop runs through the Agent SDK only: without claude.sdk=on the arm
        # is refused before any container starts instead of failing in every trial.
        without_sdk = "search.grep,runtime.context=on,runtime.verify=on"
        for trigger in ("always", "on_failure", "manual"):
            with self.assertRaises(ValueError) as refused:
                agent.OrcharnessAgent(logs_dir=None, engine="claude", claude_auth="oauth",
                                  review=trigger, flags=without_sdk)
            self.assertIn("claude.sdk=on", str(refused.exception))
        orcharness = agent.OrcharnessAgent(logs_dir=None, engine="claude", review="always",
                                   flags=without_sdk + ",claude.sdk=on")
        self.assertTrue(orcharness.sdk_bridge)
        self.assertIn("--review-config", orcharness._args())
        # Codex keeps its review arm.
        agent.OrcharnessAgent(logs_dir=None, review="always", flags=without_sdk)

    def test_flags_are_read_as_orcharness_kernel_reads_them(self):
        self.assertIs(agent.flag_on(["claude.sdk"], "claude.sdk"), True)
        self.assertIs(agent.flag_on(["claude.sdk=true", "claude.sdk=0"], "claude.sdk"), False)
        self.assertIsNone(agent.flag_on(["search.grep"], "claude.sdk"))
        with self.assertRaises(ValueError):
            agent.flag_on(["claude.sdk=maybe"], "claude.sdk")
        bare = agent.OrcharnessAgent(logs_dir=None, engine="claude", flags="search.grep,claude.sdk")
        self.assertTrue(bare.sdk_bridge)
        self.assertNotIn("claude.sdk=off", bare.flags)
        last_off = agent.OrcharnessAgent(logs_dir=None, engine="claude", flags="claude.sdk=on,claude.sdk=off")
        self.assertFalse(last_off.sdk_bridge)
        with self.assertRaises(ValueError):
            agent.OrcharnessAgent(logs_dir=None, engine="claude", review="always",
                              flags="runtime.verify=on,claude.sdk=on,claude.sdk=off")
        self.assertEqual(json.loads(agent.review_config("always", ["runtime.verify"])), {"trigger": "always"})

    def test_the_bridge_is_the_build_of_the_image_libc(self):
        protocol = int(re.search(r"PROTOCOL_VERSION: u64 = (\d+);", agent.SDK_RS.read_text()).group(1))
        started = f"Error: {agent.BRIDGE_USAGE}\n{agent.METADATA_READABLE}\n"
        with tempfile.TemporaryDirectory() as tmp:
            for libc in ("gnu", "musl"):
                name = f"orcharness-kernel-claude-sdk-x86_64-unknown-linux-{libc}"
                (Path(tmp) / name).write_text(f"bridge {libc}")
                (Path(tmp) / f"{name}.bridge.json").write_text(json.dumps(
                    {"format": 1, "executable": "orcharness-kernel-claude-sdk", "protocolVersion": protocol,
                     "sdkVersion": libc, "sha256": hashlib.sha256(f"bridge {libc}".encode()).hexdigest()}))
            for libc in ("gnu", "musl"):
                orcharness = agent.OrcharnessAgent(logs_dir=None, engine="claude", bin_dir=tmp,
                                           flags="search.grep,claude.sdk=on")
                environment = FakeEnvironment(stdout=f"{libc}\n", agent_stdout=started)
                as_agent_and_root(orcharness)
                asyncio.run(orcharness._install_bridge(environment))
                # The bridge and its metadata, which the harness needs to choose it.
                self.assertEqual(environment.uploads[str(agent.SDK_BRIDGE)], f"bridge {libc}")
                uploaded = json.loads(environment.uploads[str(agent.SDK_METADATA)])
                self.assertEqual((uploaded["executable"], uploaded["protocolVersion"], uploaded["sdkVersion"]),
                                 (agent.SDK_BRIDGE.name, protocol, libc))
                self.assertEqual(environment.root_calls[-1]["command"],
                                 f"chmod 755 {agent.SDK_BRIDGE} && chmod 644 {agent.SDK_METADATA}")
                self.assertEqual(orcharness._bridge_libc, libc)
                # musl first: gcompat gives Alpine a glibc loader name too.
                probe = environment.root_calls[0]["command"]
                self.assertLess(probe.index("ld-musl"), probe.index("ld-linux"))
            # A bridge the image cannot load is refused at install, not in every trial.
            orcharness = agent.OrcharnessAgent(logs_dir=None, engine="claude", bin_dir=tmp, flags="claude.sdk=on")
            as_agent_and_root(orcharness)
            broken = FakeEnvironment(stdout="musl\n", agent_stdout="Error loading shared library libstdc++.so.6\n")
            with self.assertRaises(RuntimeError) as refused:
                asyncio.run(orcharness._install_bridge(broken))
            self.assertIn("libstdc++", str(refused.exception))
            orcharness = agent.OrcharnessAgent(logs_dir=None, engine="claude", bin_dir=tmp, flags="claude.sdk=on")
            with self.assertRaises(RuntimeError):
                asyncio.run(orcharness._install_bridge(FakeEnvironment(stdout="")))
            # Metadata the agent user cannot read is refused at install too.
            orcharness = agent.OrcharnessAgent(logs_dir=None, engine="claude", bin_dir=tmp, flags="claude.sdk=on")
            as_agent_and_root(orcharness)
            unreadable = FakeEnvironment(stdout="musl\n", agent_stdout=f"Error: {agent.BRIDGE_USAGE}\n")
            with self.assertRaises(RuntimeError) as refused:
                asyncio.run(orcharness._install_bridge(unreadable))
            self.assertIn(str(agent.SDK_METADATA), str(refused.exception))
            # An older binary beside the bridge.json of a newer build (another sha256), a bridge
            # built without its bridge.json, or for another protocol, never reaches the image.
            gnu = Path(tmp) / "orcharness-kernel-claude-sdk-x86_64-unknown-linux-gnu"
            (Path(tmp) / f"{gnu.name}.bridge.json").write_text(json.dumps(
                {"executable": "orcharness-kernel-claude-sdk", "protocolVersion": protocol - 1,
                 "sha256": hashlib.sha256(b"bridge gnu").hexdigest()}))
            (Path(tmp) / "orcharness-kernel-claude-sdk-x86_64-unknown-linux-musl.bridge.json").unlink()
            for libc, reason in (("gnu", "protocol"), ("musl", "missing")):
                orcharness = agent.OrcharnessAgent(logs_dir=None, engine="claude", bin_dir=tmp, flags="claude.sdk=on")
                as_agent_and_root(orcharness)
                environment = FakeEnvironment(stdout=f"{libc}\n", agent_stdout=started)
                with self.assertRaises(RuntimeError) as refused:
                    asyncio.run(orcharness._install_bridge(environment))
                self.assertIn(reason, str(refused.exception))
                self.assertEqual(environment.uploads, {})
            (Path(tmp) / f"{gnu.name}.bridge.json").write_text(json.dumps(
                {"executable": "orcharness-kernel-claude-sdk", "protocolVersion": protocol,
                 "sha256": hashlib.sha256(b"bridge gnu").hexdigest()}))
            gnu.write_text("an older protocol 1 build")
            orcharness = agent.OrcharnessAgent(logs_dir=None, engine="claude", bin_dir=tmp, flags="claude.sdk=on")
            as_agent_and_root(orcharness)
            environment = FakeEnvironment(stdout="gnu\n", agent_stdout=started)
            with self.assertRaises(RuntimeError) as refused:
                asyncio.run(orcharness._install_bridge(environment))
            self.assertIn("another binary", str(refused.exception))
            self.assertEqual(environment.uploads, {})
            # Replaced in bin_dir while it is sent: the bytes hashed are the bytes sent.
            gnu.write_text("bridge gnu")
            orcharness = agent.OrcharnessAgent(logs_dir=None, engine="claude", bin_dir=tmp, flags="claude.sdk=on")
            as_agent_and_root(orcharness)
            swapping = FakeEnvironment(stdout="gnu\n", agent_stdout=started)
            upload = swapping.upload_file

            async def replaced_meanwhile(source_path, target_path):
                gnu.write_text("a newer build")
                await upload(source_path, target_path)
            swapping.upload_file = replaced_meanwhile
            asyncio.run(orcharness._install_bridge(swapping))
            sent = swapping.uploads[str(agent.SDK_BRIDGE)]
            self.assertEqual(sent, "bridge gnu")
            self.assertEqual(json.loads(swapping.uploads[str(agent.SDK_METADATA)])["sha256"],
                             hashlib.sha256(sent.encode()).hexdigest())

    def test_the_journal_proves_the_reviewer_ran_and_its_requests_are_paid(self):
        def codex_usage(last_input, total_input):
            return {"tokenUsage": {"last": {"inputTokens": last_input, "cachedInputTokens": 0, "outputTokens": 10},
                                   "total": {"inputTokens": total_input, "cachedInputTokens": 0, "outputTokens": 20}}}
        with tempfile.TemporaryDirectory() as tmp:
            journal(Path(tmp) / "journal.sqlite3", [
                ("verification.configured", {"trigger": "always", "maxCells": 8}),
                ("engine.codex.usage", codex_usage(100, 100)),
                ("engine.codex.usage", codex_usage(50, 150)),
                ("verification.started", {"cycle": 0}),
                ("runtime.auxiliary_started", {"role": "review", "reviewer": {"kind": "inherit"}}),
                ("runtime.auxiliary_event", {"role": "review", "kind": "codex.usage", "payload": codex_usage(30, 30)}),
                ("runtime.auxiliary_event", {"role": "review", "kind": "codex.item", "payload": {}}),
                ("verification.finished", {"cycle": 0, "reviewed": True}),
                ("runtime.auxiliary_started", {"role": "summary", "reviewer": {"kind": "inherit"}}),
                ("verification.started", {"cycle": 1}),
            ])
            orcharness = agent.OrcharnessAgent(logs_dir=tmp, model_name="openai/m", review="always",
                                       flags="runtime.verify=on")
            orcharness._request_cost = lambda last: last.get("inputTokens", 0) / 1000
            context = types.SimpleNamespace(cost_usd=None)
            orcharness.populate_context_post_run(context)
            meta = context.metadata
            self.assertEqual((meta["reviewTrigger"], meta["verifications"], meta["reviews"], meta["reviewed"]),
                             ("always", 2, 1, 1))
            self.assertEqual((meta["requests"], meta["auxiliaryRequests"]), (2, 1))
            # Main thread total (150) plus the reviewer's request (30); cost of all three requests.
            self.assertEqual((context.n_input_tokens, context.n_output_tokens), (180, 30))
            self.assertAlmostEqual(context.cost_usd, 0.18)
            for unpriced_input in (30, 50):
                with self.subTest(unpriced_input=unpriced_input):
                    orcharness._request_cost = lambda last: None if last.get("inputTokens") == unpriced_input else 0.1
                    context = types.SimpleNamespace(cost_usd=None)
                    orcharness.populate_context_post_run(context)
                    self.assertIsNone(context.cost_usd)

    def test_a_run_without_review_says_so(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "journal.sqlite3"
            journal(path, [("verification.started", {"cycle": 0})])
            with closing(sqlite3.connect(path)) as db:
                self.assertEqual(agent.review_record(db),
                                 {"reviewTrigger": None, "verifications": 1, "reviews": 0, "reviewed": 0})


if __name__ == "__main__":
    unittest.main(verbosity=2)
