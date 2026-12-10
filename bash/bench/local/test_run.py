"""Tests of run.py's two-turn cases (Stop, continue, restart) against a fake `claude -p`: no model, no Claude Code.

    python3 -I -B -m unittest discover -s bench/local -t bench/local

The fake speaks stream-json both ways. Each user message is a turn of four tool calls (a `tool_use` block, 0.2 s of
"work", its `tool_result`), checking for an interrupt between them; a turn that sees one ends with an interrupted
result. A session is kept in memory, and under $HOME when started with --session-id; --resume loads it. The answer of
a turn writes `answer.txt` in its working directory with the messages the session holds, so a test can tell whether
`continue` reached the first turn's context.
"""
import importlib.util
import json
import os
import shutil
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("run", os.path.join(HERE, "run.py"))
run = importlib.util.module_from_spec(spec)
spec.loader.exec_module(run)

FAKE = r'''#!/usr/bin/env python3
import json, os, sys, threading, time
argv = sys.argv[1:]
flag = lambda f: argv[argv.index(f) + 1] if f in argv else None
store = os.path.join(os.environ["HOME"], "sessions")
sid = flag("--session-id") or flag("--resume")
history = []
if flag("--resume"):
    history = json.load(open(os.path.join(store, sid)))
open(os.path.join(os.environ["HOME"], "argv.jsonl"), "a").write(json.dumps(argv) + "\n")
TOOLS = int(os.environ.get("FAKE_TOOLS", "4"))
stop, cost = threading.Event(), [0.0]

def out(m):
    sys.stdout.write(json.dumps(m) + "\n"); sys.stdout.flush()

def turn(text):
    history.append(text)
    out({"type": "system", "subtype": "init", "session_id": sid or "x"})
    for i in range(TOOLS):
        if stop.is_set():
            break
        tid = "tu-%d-%d" % (len(history), i)
        out({"type": "assistant", "message": {"id": "m%s" % tid, "content": [{"type": "tool_use", "id": tid, "name": "Bash", "input": {}}]}})
        time.sleep(0.2)
        out({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": tid, "is_error": stop.is_set()}]}})
    cost[0] += 0.5
    if stop.is_set():
        stop.clear()
        out({"type": "result", "subtype": "error_during_execution", "is_error": True, "num_turns": 1, "total_cost_usd": cost[0],
             "usage": {"input_tokens": 1, "output_tokens": 2}})
        return
    open("answer.txt", "w").write(json.dumps(history))
    out({"type": "result", "subtype": "success", "is_error": False, "num_turns": 2, "total_cost_usd": cost[0],
         "result": "done", "usage": {"input_tokens": 10, "output_tokens": 20}})

def play(text):
    turn(text)
    if sid and "--no-session-persistence" not in argv:
        os.makedirs(store, exist_ok=True); json.dump(history, open(os.path.join(store, sid), "w"))

if flag("--resume"):
    cost[0] = 0.5  # Claude Code's running total goes on from the earlier process (its stopped turn)
for line in sys.stdin:
    m = json.loads(line)
    if m["type"] == "control_request" and m["request"]["subtype"] == "interrupt":
        stop.set()
    elif m["type"] == "user":  # a turn runs beside the reading of stdin, as Claude Code's does
        threading.Thread(target=play, args=(m["message"]["content"][0]["text"],)).start()
'''

TASK = "Migrate the ledger package."
STOP = [{"beforeTurn": 1, "stopAfterActions": 2}]
RESTART = STOP + [{"beforeTurn": 2, "restart": True}]


class TwoTurnNative(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="lh-test-run-")
        self.fake = os.path.join(self.root, "claude")
        with open(self.fake, "w") as f:
            f.write(FAKE)
        os.chmod(self.fake, 0o755)
        self.work = os.path.join(self.root, "work")
        os.makedirs(self.work)
        self.env = dict(os.environ, HOME=self.root)

    def tearDown(self):
        shutil.rmtree(self.root)

    def play(self, actions, tools=4):
        self.env["FAKE_TOOLS"] = str(tools)
        stream = os.path.join(self.root, "stream.jsonl")
        rc, wall, timed_out, info = run.play_native(lambda flags: [self.fake, "-p"] + flags, [TASK, "continue"], actions,
                                                    self.work, self.env, 30, stream,
                                                    os.path.join(self.root, "stderr.txt"))
        self.assertFalse(timed_out)
        m, _ = run.parse_native(stream)
        with open(os.path.join(self.root, "argv.jsonl")) as f:
            argv = [json.loads(l) for l in f]
        return info, m, argv

    def answer(self):
        with open(os.path.join(self.work, "answer.txt")) as f:
            return json.load(f)

    def test_stop_at_the_second_tool_then_continue_in_the_same_process(self):
        info, m, argv = self.play(STOP)
        self.assertEqual((info["stops_planned"], info["stops_fired"], info["restarts"]), (1, 1, 0))
        self.assertLess(info["stop_lag_ms"], 1000)
        self.assertEqual(len(argv), 1)
        self.assertIn("--no-session-persistence", argv[0])
        self.assertEqual(self.answer(), [TASK, "continue"])
        # Turn 1 stopped after its second tool started, turn 2 ran its four: each counted at its start.
        self.assertEqual(m["tool_calls"], 6)
        self.assertEqual((m["input_tokens"], m["output_tokens"], m["cost_usd"]), (11, 22, 1.0))

    def test_stop_then_restart_resumes_the_same_session_with_its_context(self):
        info, m, argv = self.play(RESTART)
        self.assertEqual((info["stops_fired"], info["restarts"]), (1, 1))
        self.assertEqual(len(argv), 2)
        sid = info["session_id"]
        self.assertEqual(argv[0][argv[0].index("--session-id") + 1], sid)
        self.assertEqual(argv[1][argv[1].index("--resume") + 1], sid)
        self.assertEqual(self.answer(), [TASK, "continue"])
        # The resumed process's total goes on (0.5, then 1.0): its share is 0.5, the first turn never counted twice.
        self.assertEqual(m["cost_usd"], 1.0)

    def test_a_turn_that_ends_before_its_second_tool_never_fires_the_stop(self):
        info, m, argv = self.play(RESTART, tools=1)
        self.assertEqual((info["stops_planned"], info["stops_fired"]), (1, 0))
        # The continue is not played: the run is invalid, as in the pilot.
        self.assertEqual(len(argv), 1)
        self.assertEqual(m["turns"], 2)


class ResumedTokens(unittest.TestCase):
    def test_native_catalog_uses_the_configured_ttl_for_unsplit_cache_writes(self):
        with tempfile.TemporaryDirectory() as tmp:
            stream = Path(tmp) / "native.jsonl"
            events = [
                dict(type="system", subtype="init", model="claude-opus-5-5"),
                dict(type="result", usage={"cache_creation_input_tokens": 1_000_000}),
            ]
            stream.write_text("".join(json.dumps(e) + "\n" for e in events))
            for ttl, expected in (("5m", 5.0), ("1h", 8.0)):
                metrics, _ = run.parse_native(stream, ttl)
                self.assertEqual(metrics["catalog_cost_usd"], expected)

    def test_a_resumed_process_counts_only_the_tokens_it_adds(self):
        # Claude Code reports the session's running totals: the second process repeats the first one's tokens.
        root = tempfile.mkdtemp(prefix="lh-test-run-")
        try:
            out = os.path.join(root, "stdout.txt")
            first = {"input_tokens": 4, "output_tokens": 1900, "cache_read_tokens": 2400, "cache_write_tokens": 2000, "turns": 2, "tool_calls": 2}
            second = {"input_tokens": 14, "output_tokens": 2700, "cache_read_tokens": 20800, "cache_write_tokens": 5000, "turns": 4, "tool_calls": 3}
            with open(out, "w") as f:
                f.write(json.dumps(first) + "\n" + json.dumps(second) + "\n")
            m = run.parse_lean(out, [])
            self.assertEqual((m["input_tokens"], m["output_tokens"], m["cache_read_tokens"], m["cache_write_tokens"]), (14, 2700, 20800, 5000))
            self.assertEqual((m["turns"], m["tool_calls"]), (6, 5))  # orcharness-bash's own counts, per process
        finally:
            shutil.rmtree(root)


class DirectCampaign(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.root = Path(root.name)
        fixtures = self.root / "tasks"
        fixture = fixtures / "t01-bugfix-stats"
        fixture.mkdir(parents=True)
        (fixture / "task.md").write_text("Fix the result of the sum.")
        (fixture / "setup.sh").write_text('mkdir -p "$1"\n')
        (fixture / "verify.sh").write_text('test -f "$1/patched" && echo PASS\n')
        patcher = patch.object(run, "TASKS", str(fixtures))
        patcher.start()
        self.addCleanup(patcher.stop)
        env = patch.dict(os.environ, {"ANTHROPIC_API_KEY": "test-not-a-credential"})
        env.start()
        self.addCleanup(env.stop)

    def script(self, name, source):
        path = self.root / name
        path.write_text("#!/usr/bin/env python3\n" + source)
        path.chmod(0o700)
        return str(path)

    def options(self, lean, factorial=None):
        return SimpleNamespace(
            out=str(self.root / "out"), tasks=None, model="claude-opus-5-5", max_turns=4, timeout=5,
            offset=0, effort=None, cache_ttl="5m", arms="lean-api",
            api_base="http://127.0.0.1:11111", lean=lean, claude="/nonexistent",
            factorial=factorial, max_cost=25.0, status_log=None,
        )

    def test_api_factorial_uses_common_catalog_units_without_claude(self):
        args_log = self.root / "args.jsonl"
        lean = self.script("lean", f"""
import json, sys
from pathlib import Path
args = sys.argv[1:]
with Path({str(args_log)!r}).open('a') as log:
    log.write(json.dumps(args) + '\\n')
Path('patched').touch()
records = [
    dict(role='start', model='claude-opus-5-5', cache_ttl='5m'),
    dict(role='assistant', input_tokens=2, cache_read_tokens=20, cache_write_tokens=10, output_tokens=3),
]
Path(args[args.index('--journal') + 1]).write_text(''.join(json.dumps(r)+'\\n' for r in records))
print(json.dumps(dict(turns=1, input_tokens=2, cache_read_tokens=20, cache_write_tokens=10, output_tokens=3)))
""")
        a = self.options(lean, "meter,context,cache,prompt")
        self.assertEqual(run.do_run(a), 0)
        out = Path(a.out)
        rows = run.pricing.read_jsonl(out / "results.jsonl")
        self.assertEqual(len(rows), 16)
        self.assertTrue(all(r["pass"] and r["transport"] == "anthropic-messages" for r in rows))
        self.assertTrue(all(tuple(r[k] for k in run.TOKEN_FIELDS) == (2, 3, 20, 10) for r in rows))
        self.assertTrue(all(r["catalog_cost_usd"] == 0.000122 for r in rows))
        configs = run.pricing.read_jsonl(args_log)
        self.assertEqual(len(configs), 16)
        self.assertIn([], [[flag for flag in run.FACTORS.values() if flag in argv] for argv in configs])
        self.assertIn(list(run.FACTORS.values()), [[flag for flag in run.FACTORS.values() if flag in argv] for argv in configs])
        report = (out / "rapport.md").read_text()
        self.assertIn("| prompt | 8 | 8 / 8 | 8 |", report)
        self.assertNotIn("## claude-code-oauth", report)

    def test_a_replacement_preserves_the_invalid_attempt_and_its_cost(self):
        lean = self.script("lean", """
import json, sys
from pathlib import Path
args = sys.argv[1:]
Path("patched").touch()
records = [
    dict(role="start", model="claude-opus-5-5", cache_ttl="5m"),
    dict(role="assistant", input_tokens=100000, cache_read_tokens=0, cache_write_tokens=0, output_tokens=0),
]
Path(args[args.index("--journal") + 1]).write_text("".join(json.dumps(r)+"\\n" for r in records))
print(json.dumps(dict(turns=1, input_tokens=100000, cache_read_tokens=0, cache_write_tokens=0, output_tokens=0)))
""")
        marker = self.root / "marker"
        a = self.options(lean)
        real = run.parse_lean

        def sometimes_invalid(*args):
            row = real(*args)
            if not marker.exists():
                row["invalid"] = "mock interrupted"
                marker.touch()
            return row

        with patch.object(run, "parse_lean", side_effect=sometimes_invalid):
            self.assertEqual(run.do_run(a), 0)
            self.assertEqual(run.do_run(a), 0)
            self.assertEqual(run.do_run(a), 0)
        out = Path(a.out)
        invalid, replacement = run.pricing.read_jsonl(out / "results.jsonl")
        self.assertFalse(invalid["pass"])
        self.assertTrue(replacement["pass"])
        self.assertEqual(replacement["replaces"], invalid["attempt_dir"])
        self.assertIn("| orcharness-bash API | 2 | 1 | 1 | 1 | 0.8000 | - | 0.8000 |", (out / "rapport.md").read_text())
        self.assertTrue((out / invalid["attempt_dir"] / "journal.jsonl").is_file())
        a.effort = "high"
        with self.assertRaisesRegex(SystemExit, "Different campaign contract"):
            run.do_run(a)


class SplitCommands(unittest.TestCase):
    def count(self, script):
        return len(run.split_commands(script))

    def test_operators_and_newlines_separate_commands(self):
        self.assertEqual(run.split_commands("cd x && make || echo fail; ls | wc -l\npwd"),
                         ["cd x", "make", "echo fail", "ls", "wc -l", "pwd"])
        self.assertEqual(self.count("make 2>&1 |& tee log"), 2)

    def test_quotes_comments_and_arithmetic_stay_whole(self):
        self.assertEqual(self.count("echo 'a && b; c | d'"), 1)
        self.assertEqual(self.count('echo "x; y \\" && z" ; ls'), 2)
        self.assertEqual(self.count("# step one; two\nls  # list | files\n\n"), 1)
        self.assertEqual(self.count("echo $((1<<2)); ls"), 2)
        self.assertEqual(self.count("make \\\n  all && echo ok"), 2)
        self.assertEqual(self.count("grep x <<< 'a;b'"), 1)
        self.assertEqual(self.count("  \n ; "), 0)

    def test_heredoc_bodies_are_skipped(self):
        script = "cat > f <<'EOF'\na && b\nc; d | e\nEOF\nwc -l f && cat <<-END\n\tx; y\n\tEND\nls"
        self.assertEqual(run.split_commands(script), ["cat > f <<'EOF'", "wc -l f", "cat <<-END", "ls"])
        self.assertEqual(self.count("python3 - <<PY | tail -1\nprint(1); print(2)\nPY"), 2)
        self.assertEqual(self.count("cat <<EOF\nnever closed; x"), 1)


class Metrics(unittest.TestCase):
    def test_trace_metrics_count_bash_calls_only_and_read_the_prefix(self):
        with tempfile.TemporaryDirectory() as tmp:
            rd = Path(tmp, "runs", "t01", "lean", "attempt-x")
            rd.mkdir(parents=True)
            lines = [dict(role="start", system_bytes=1200, tools_bytes=800),
                     dict(role="tool", command="cd a && ls"), dict(role="tool", tool="bash", command="pwd"),
                     dict(role="tool", tool="view_media", path="chart.png"), dict(role="tool", error="missing command")]
            (rd / "journal.jsonl").write_text("".join(json.dumps(l) + "\n" for l in lines))
            (rd / "journal-2.jsonl").write_text(json.dumps(dict(role="start", system_bytes=1, tools_bytes=1)) + "\n"
                                                + json.dumps(dict(role="tool", command="a; b; c")) + "\n")
            m = run.trace_metrics(tmp, {"task": "t01", "arm": "lean", "attempt_dir": "runs/t01/lean/attempt-x"})
            self.assertEqual(m, {"bash_calls": 3, "bash_commands": 6, "prefix_bytes": 2000})
            native = Path(tmp, "runs", "t01", "native")  # an old layout, no attempt_dir: the native stream
            native.mkdir(parents=True)
            use = lambda i, name, cmd: dict(type="assistant", message=dict(content=[
                dict(type="tool_use", id=i, name=name, input=dict(command=cmd))]))
            events = [use("1", "Bash", "ls | wc -l"), use("1", "Bash", "ls | wc -l"), use("2", "Read", "x")]
            (native / "stream.jsonl").write_text("".join(json.dumps(e) + "\n" for e in events))
            m = run.trace_metrics(tmp, {"task": "t01", "arm": "native"})
            self.assertEqual(m, {"bash_calls": 1, "bash_commands": 2, "prefix_bytes": None})

    def test_arm_metrics(self):
        rows = [dict(input_tokens=10, output_tokens=20, cache_read_tokens=300, cache_write_tokens=100,
                     bash_calls=2, bash_commands=5, prefix_bytes=2000),
                dict(input_tokens=0, output_tokens=0, cache_read_tokens=100, cache_write_tokens=0,
                     bash_calls=2, bash_commands=1, prefix_bytes=2100)]
        m = run.arm_metrics(rows, 2)
        self.assertEqual(m, {"tokens_per_pass": 265.0, "cache_read_share": 0.8, "commands_per_call": 1.5,
                             "prefix": "2000 to 2100"})
        m = run.arm_metrics([dict(bash_calls=0, bash_commands=0, prefix_bytes=None)], 0)
        self.assertEqual(m, {"tokens_per_pass": None, "cache_read_share": None, "commands_per_call": None,
                             "prefix": "-"})


class AblationArms(unittest.TestCase):
    def test_each_ablation_arm_adds_its_flag_and_the_report_gives_the_metrics(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fixture = root / "tasks" / "t01-x"
            fixture.mkdir(parents=True)
            (fixture / "task.md").write_text("Do it.")
            (fixture / "setup.sh").write_text('mkdir -p "$1"\n')
            (fixture / "verify.sh").write_text('test -f "$1/done" && echo PASS\n')
            log = root / "args.jsonl"
            lean = root / "lean"
            lean.write_text(f"""#!/usr/bin/env python3
import json, sys
from pathlib import Path
args = sys.argv[1:]
with open({str(log)!r}, "a") as f:
    f.write(json.dumps(args) + "\\n")
Path("done").touch()
lines = [dict(role="start", model="claude-opus-5-5", system_bytes=3000, tools_bytes=1000),
         dict(role="tool", command="ls && cat x | wc -l", description="look"),
         dict(role="tool", tool="view_media", path="a.png")]
Path(args[args.index("--journal") + 1]).write_text("".join(json.dumps(l) + "\\n" for l in lines))
print(json.dumps(dict(turns=1, tool_calls=2, input_tokens=5, output_tokens=5, cache_read_tokens=60, cache_write_tokens=30)))
""")
            lean.chmod(0o700)
            claude = root / "claude"
            claude.write_text("")
            a = SimpleNamespace(out=str(root / "out"), tasks=None, model="claude-opus-5-5", max_turns=4, timeout=10,
                                offset=0, effort=None, cache_ttl=None, arms="lean-nobg,lean,lean-nomedia",
                                api_base="https://api.anthropic.com", lean=str(lean), claude=str(claude),
                                factorial=None, max_cost=25.0, status_log=None)
            with patch.object(run, "TASKS", str(root / "tasks")):
                self.assertEqual(run.do_run(a), 0)
            flags = {tuple(f for f in argv if f in ("--no-view-media", "--no-background"))
                     for argv in run.pricing.read_jsonl(log)}
            self.assertEqual(flags, {(), ("--no-view-media",), ("--no-background",)})
            report = (root / "out" / "rapport.md").read_text()
            for label in ("orcharness-bash", "orcharness-bash without view_media", "orcharness-bash without background"):
                self.assertIn(f"| {label} | 100 | 0.667 | 1 | 3.00 | 4000 |", report)


if __name__ == "__main__":
    unittest.main()


REPO = os.path.dirname(os.path.dirname(HERE))
LEAN = os.path.join(os.path.dirname(REPO), "target", "debug", "orcharness-bash")


@unittest.skipUnless(os.path.exists(LEAN), "cargo build first (target/debug/orcharness-bash)")
class TwoTurnLean(unittest.TestCase):
    """The real debug orcharness-bash, its bash in bwrap, with tests/fake_claude.py as `claude`."""

    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="lh-test-run-")
        self.fake = os.path.join(self.root, "fake")
        self.work = os.path.join(self.root, "work")
        self.rd = os.path.join(self.root, "run")
        for d in (self.fake, self.work, self.rd, os.path.join(self.root, "home")):
            os.makedirs(d)
        shutil.copy(os.path.join(REPO, "tests", "fake_claude.py"), os.path.join(self.fake, "claude"))
        self.env = dict(os.environ, HOME=os.path.join(self.root, "home"), ORCHARNESS_BASH_CLAUDE=os.path.join(self.fake, "claude"))
        for k in ("CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"):
            self.env.pop(k, None)

    def tearDown(self):
        shutil.rmtree(self.root)

    def play(self, actions, steps):
        with open(os.path.join(self.fake, "script.json"), "w") as f:
            json.dump({"steps": steps, "steps2": [{"command": "echo resumed > resumed.txt"}, {"text": "Done."}]}, f)
        cmd = lambda text, journal, extra: [LEAN, "run", "--task", text, "--workdir", self.work, "--journal", journal] + extra
        stop = os.path.join(self.root, "stop")
        rc, wall, timed_out, info, journals = run.play_lean(cmd, [TASK, "continue"], actions, self.work, self.env, 60,
                                                             self.rd, stop)
        self.assertFalse(timed_out)
        self.assertFalse(os.path.exists(stop))
        with open(os.path.join(self.fake, "log.jsonl")) as f:
            log = [json.loads(l) for l in f]
        m = run.parse_lean(os.path.join(self.rd, "stdout.txt"), journals)
        return info, m, log

    STEPS = [{"command": "echo a > a.txt"}, {"command": "sleep 20 && touch late"}, {"wait_interrupt": True},
             {"text": "not reached"}]

    def test_stop_at_the_second_tool_then_continue_in_the_same_process(self):
        info, m, log = self.play(STOP, self.STEPS)
        self.assertEqual((info["stops_fired"], info["late_stops"], info["restarts"]), (1, 0, 0))
        self.assertIsNotNone(info["stop_lag_ms"])
        self.assertFalse(os.path.exists(os.path.join(self.work, "late")))  # the running command was stopped
        self.assertTrue(os.path.exists(os.path.join(self.work, "resumed.txt")))
        self.assertEqual([l["prompt"] for l in log if "prompt" in l][1], "continue")
        self.assertEqual(len([l for l in log if "argv" in l]), 1)
        self.assertEqual((m["stop"], m["tool_calls"]), ("end_turn", 3))

    def test_stop_then_restart_resumes_the_same_session_in_a_new_process(self):
        info, m, log = self.play(RESTART, self.STEPS)
        self.assertEqual((info["stops_fired"], info["restarts"]), (1, 1))
        argv = [l["argv"] for l in log if "argv" in l]
        sid = argv[0][argv[0].index("--session-id") + 1]
        self.assertEqual(argv[1][argv[1].index("--resume") + 1], sid)
        self.assertTrue([l["prompt"] for l in log if "prompt" in l][1].endswith("continue"))
        self.assertTrue(os.path.exists(os.path.join(self.work, "resumed.txt")))
        self.assertEqual(m["tool_calls"], 3)  # summed over both processes

    def test_a_turn_that_ends_before_its_second_tool_never_fires_the_stop(self):
        info, m, log = self.play(RESTART, [{"command": "echo a > a.txt"}, {"text": "Done."}])
        self.assertEqual((info["stops_planned"], info["stops_fired"]), (1, 0))
        self.assertEqual(len([l for l in log if "argv" in l]), 1)
