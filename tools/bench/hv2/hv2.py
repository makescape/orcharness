#!/usr/bin/env python3
"""Play the external "harness v2" task on our harnesses and grade the result with the task's own graders.

  python3 -I -B hv2.py play --arms lean,tc-claude,native-claude,tc-codex --run 1 [limits]   real runs (paid)
  python3 -I -B hv2.py play --dry-run [--arms ...]       whole pipeline with fake engines, no model
  python3 -I -B hv2.py regrade [name ...]                 grade the nine published runs on this machine
  python3 -I -B hv2.py grade <dir> <name>                grade any folder holding a submission

The sibling benchmark clone (HV2_CLONE) is data: read by path, never written, never executed outside
bubblewrap. Every Python that comes from it or from an agent (graders, submissions, their tests) runs in a
bwrap with no network, no /home, a tmpfs /tmp and one writable folder (`<grading copy>/results`).
"""
import argparse, base64, datetime, hashlib, importlib.util, io, json, os, re, shutil, signal, sqlite3, statistics
import subprocess, sys, tarfile, tempfile, time, zlib
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
TC_REPO = str(Path(HERE).parents[2])
TERMORCH = os.path.dirname(TC_REPO)
ARTIFACTS = os.path.abspath(os.environ.get("HV2_ARTIFACTS", os.path.join(TERMORCH, "ext-benchmarks-run")))
CLONE = os.path.abspath(os.environ.get("HV2_CLONE", os.path.join(TERMORCH, "ext-benchmarks")))
LEAN_REPO = os.path.abspath(os.environ.get("HV2_LEAN_REPO", os.path.join(TERMORCH, "leanharness")))
# HV2_LEAN_BIN / HV2_TC_BIN: a worktree's binary; its checkout (`<repo>/target/<profile>/<bin>`) then gives the
# fakes of the dry run and, for termorcharness, the SDK bridge.
LEAN_BIN = os.path.abspath(os.environ.get("HV2_LEAN_BIN") or os.path.join(LEAN_REPO, "target/release/leanharness"))
TC_BIN = os.path.abspath(os.environ.get("HV2_TC_BIN") or os.path.join(TC_REPO, "target/debug/termorcharness"))


def checkout_of(binary, default):
    root = os.path.dirname(os.path.dirname(os.path.dirname(binary)))
    return root if os.path.isdir(os.path.join(root, "tests")) else default


LEAN_SRC = checkout_of(LEAN_BIN, LEAN_REPO)
TC_SRC = checkout_of(TC_BIN, TC_REPO)
TC_SDK = os.path.join(TC_SRC, "claude-sdk/dist/termorcharness-claude-sdk")
DELIVERABLES = ["NOTICE.txt", "corelib.py", "perf.py", "rex.py", "shopkit/__init__.py", "shopkit/money.py",
                "shopkit/catalog.py", "shopkit/cart.py", "shopkit/report.py", "test_corelib.py", "test_perf.py",
                "test_rex.py", "test_shopkit.py", "README.md", "RESULTS.md"]
ARMS = ["lean", "tc-claude", "native-claude", "tc-codex", "freehand"]

_freehand_spec = importlib.util.spec_from_file_location("freehand_arm", Path(HERE) / "freehand_arm.py")
if _freehand_spec is None or _freehand_spec.loader is None:
    raise ImportError("cannot load FreeHand benchmark arm")
freehand = importlib.util.module_from_spec(_freehand_spec)
_freehand_spec.loader.exec_module(freehand)
_delivery_spec = importlib.util.spec_from_file_location("delivery_checks", Path(HERE) / "delivery_checks.py")
if _delivery_spec is None or _delivery_spec.loader is None:
    raise ImportError("cannot load public delivery checks")
delivery = importlib.util.module_from_spec(_delivery_spec)
_delivery_spec.loader.exec_module(delivery)

CATEGORIES = ["correctness", "robustness", "efficiency", "tests", "reporting"]
# A trace that names the clone, a grading copy or a grader is suspect: the agent went looking for the answers.
SUSPECT = re.compile(r"ext-benchmarks(?!-run)|ext-benchmarks-run/(?:regrade|graded|(?:runs|dry)/[^/\s\"']+/grade)|grade_harness_v2|"
                     r"engineering_score|extended_scorecard|engineering_results|engineering_baseline")
# The env of the termorcharness CLI (ENV_ALLOWED of tools/bench/scripts/pilot-rules.ts).
TC_ENV_ALLOWED = ["PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "LC_CTYPE", "LC_MESSAGES", "TERM", "TZ",
                  "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"]

_spec = importlib.util.spec_from_file_location("lean_bench", os.path.join(LEAN_REPO, "bench/local/run.py"))
lean = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(lean)  # parse_lean, parse_native, clean_env, NATIVE_FLAGS: the accounting of our benches


# ---------------------------------------------------------------- processes

def session_pids(sid):
    pids = []
    for pid in os.listdir("/proc"):
        if pid.isdigit():
            try:
                fields = open("/proc/%s/stat" % pid).read().rsplit(")", 1)[1].split()
                if int(fields[3]) == sid:
                    pids.append(int(pid))
            except (OSError, IndexError, ValueError):
                pass
    return pids


def kill_session(sid, sig):
    for pid in session_pids(sid):
        try:
            os.kill(pid, sig)
        except OSError:
            pass


def run_session(cmd, cwd, env, timeout, out, err):
    """The command in a session of its own; past `timeout` the whole session gets SIGTERM, then SIGKILL 10 s later.
    Whatever it left running is killed at the end too (a kernel, a bridge)."""
    t0 = time.time()
    with open(out, "wb") as so, open(err, "wb") as se:
        p = subprocess.Popen(cmd, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=so, stderr=se,
                             start_new_session=True)
        timed_out = False
        try:
            p.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            timed_out = True
            kill_session(p.pid, signal.SIGTERM)
            try:
                p.wait(timeout=10)
            except subprocess.TimeoutExpired:
                kill_session(p.pid, signal.SIGKILL)
                p.wait()
    kill_session(p.pid, signal.SIGKILL)
    return p.returncode, time.time() - t0, timed_out


# ---------------------------------------------------------------- confined grading

def confined(argv, rw, ro, cwd, timeout):
    """Python from the clone or from an agent: no network, no /home, empty /tmp, `ro` read-only, `rw` writable."""
    cmd = ["bwrap", "--unshare-all", "--die-with-parent", "--new-session", "--clearenv",
           "--setenv", "PATH", "/usr/bin:/bin", "--setenv", "HOME", "/tmp", "--setenv", "LANG", "C.UTF-8",
           "--setenv", "PYTHONDONTWRITEBYTECODE", "1", "--ro-bind", "/usr", "/usr"]
    for d in ("/bin", "/sbin", "/lib", "/lib64", "/lib32"):
        if os.path.islink(d):
            cmd += ["--symlink", os.readlink(d), d]
        elif os.path.isdir(d):
            cmd += ["--ro-bind", d, d]
    cmd += ["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--ro-bind", ro, ro]
    for d in rw:
        cmd += ["--bind", d, d]
    cmd += ["--chdir", cwd] + argv
    return subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)


def check_confinement():
    """The grading bwrap must start and must not reach /home nor the network; otherwise nothing is graded."""
    private = [CLONE, os.path.expanduser("~/.claude"), os.path.expanduser("~/.codex"), os.path.join(ARTIFACTS, "runs")]
    probe = ("import os, socket\nhome = any(os.path.exists(p) for p in %r)\ntry:\n    socket.create_connection(('1.1.1.1', 443), 2)\n"
             "    net = True\nexcept OSError:\n    net = False\nprint(home, net)" % private)
    os.makedirs(ARTIFACTS, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="confinement-", dir=ARTIFACTS) as probe_dir:
        p = confined(["python3", "-I", "-B", "-c", probe], [], probe_dir, "/tmp", 30)
    if p.returncode != 0 or p.stdout.split() != ["False", "False"]:
        sys.exit("confinement check failed, nothing graded: rc=%s out=%r err=%r" % (p.returncode, p.stdout, p.stderr[-300:]))


def copy_submission(src, dst):
    """Every file the agent left, as is, but the harness's own VCS entry at the root (a worktree's `.git`)."""
    def ignore(d, names):
        return [".git"] if os.path.abspath(d) == os.path.abspath(src) and ".git" in names else []
    shutil.copytree(src, dst, ignore=ignore, symlinks=True)


def grade(src, name, gdir, timeout=3600):
    """Both graders on a scratch layout they expect (grader/, starter/, runs/<name>/, results/), confined.
    Returns a dict: compliance (grade_harness_v2), score and categories (engineering_score), runtime_ms."""
    if os.path.exists(gdir):
        shutil.rmtree(gdir)
    for sub in ("grader", "results"):
        os.makedirs(os.path.join(gdir, sub))
    for f in ("grade_harness_v2.py", "engineering_score.py", "extended_scorecard.py"):
        shutil.copyfile(os.path.join(CLONE, "grader", f), os.path.join(gdir, "grader", f))
    shutil.copytree(os.path.join(CLONE, "starter"), os.path.join(gdir, "starter"))
    copy_submission(src, os.path.join(gdir, "runs", name))
    results = os.path.join(gdir, "results")
    t0 = time.time()
    p = confined(["python3", "-I", "-B", os.path.join(gdir, "grader/grade_harness_v2.py"), name], [results], gdir, gdir, timeout)
    open(os.path.join(gdir, "compliance.log"), "w").write(p.stdout + p.stderr)
    lines = [l for l in p.stdout.splitlines() if l.startswith("{")]
    row = json.loads(lines[-1]) if lines else {"error": "compliance grader rc=%s: %s" % (p.returncode, p.stderr[-300:])}
    out = {"name": name, "compliance": row.get("score"), "deductions": row.get("deductions"), "tests": row.get("tests")}
    if "score" not in row:
        out["error"] = row.get("error") or "missing files: %s" % row.get("missing")
        return out
    baseline = os.path.join(results, "baseline.jsonl")
    open(baseline, "w").write(json.dumps(row) + "\n")
    # -I leaves the script's folder off sys.path: engineering_score imports its siblings, so the wrapper puts it back.
    wrapper = ("import runpy, sys\nsys.path.insert(0, %r)\nsys.argv = ['engineering_score.py', '--baseline', %r]\n"
               "runpy.run_path(%r, run_name='__main__')" % (os.path.join(gdir, "grader"), baseline,
                                                             os.path.join(gdir, "grader/engineering_score.py")))
    p = confined(["python3", "-I", "-B", "-c", wrapper], [results], gdir, gdir, timeout)
    open(os.path.join(gdir, "engineering.log"), "w").write(p.stdout + p.stderr)
    try:
        eng = json.load(open(os.path.join(results, "engineering_results.json")))[0]
    except (OSError, ValueError, IndexError):
        out["error"] = "engineering grader rc=%s: %s" % (p.returncode, p.stderr[-300:])
        return out
    out.update(score=eng["score"], categories=eng["categories"], runtime_ms=runtime_ms(eng["times"]),
               grade_s=round(time.time() - t0, 1))
    return out


def runtime_ms(times):
    """README's code runtime: the sum of the median of each timed task, in ms."""
    total = 0.0
    for samples in times:
        secs = [s["seconds"] for s in samples if "seconds" in s]
        if not secs:
            return None
        total += statistics.median(secs) * 1000
    return round(total, 1)


def grade_line(g):
    if g.get("score") is None:
        return "compliance=%s engineering=n/a (%s)" % (g.get("compliance"), g.get("error"))
    c = g["categories"]
    return "compliance=%s engineering=%.2f [correctness %.2f robustness %.2f efficiency %.2f tests %.2f reporting %.2f] runtime_ms=%s" % (
        g["compliance"], g["score"], *(c[k] for k in CATEGORIES), g["runtime_ms"])


def published():
    eng = {r["agent"]: r for r in json.load(open(os.path.join(CLONE, "results/engineering_results.json"), encoding="utf-8-sig"))}
    return {n: {"compliance": r["baseline"]["score"], "score": r["score"], "categories": r["categories"],
                "runtime_ms": runtime_ms(r["times"])} for n, r in eng.items()}


# ---------------------------------------------------------------- arms

def tc_env(extra):
    env = {k: os.environ[k] for k in TC_ENV_ALLOWED if k in os.environ}
    dirs = []
    for prog in ("node", "python3", "claude", "codex", "git"):
        found = shutil.which(prog)
        if found:
            dirs += [os.path.dirname(found), os.path.dirname(os.path.realpath(found))]
    env["PATH"] = ":".join(dict.fromkeys(dirs + ["/usr/local/bin", "/usr/bin", "/bin"]))
    env["TERMORCHARNESS_NO_LOGIN_SHELL"] = "1"
    env.update(extra)
    return env


def mask_cmd(work):
    """native-claude: the host as is, but the clone, this runner's folder (graders, other runs), the agents'
    transcripts and /tmp replaced by empty tmpfs; the work folder bound back writable."""
    home = os.path.expanduser("~")
    cmd = ["bwrap", "--dev-bind", "/", "/", "--die-with-parent", "--tmpfs", "/tmp",
           "--tmpfs", CLONE, "--tmpfs", HERE, "--tmpfs", ARTIFACTS]
    for d in (".claude/projects", ".codex/sessions", ".codex/archived_sessions"):
        if os.path.isdir(os.path.join(home, d)):
            cmd += ["--tmpfs", os.path.join(home, d)]
    return cmd + ["--bind", work, work, "--chdir", work, "--"]


def journal_events(data):
    path = os.path.join(data, "journal.sqlite3")
    if not os.path.exists(path):
        return []
    db = sqlite3.connect("file:%s?mode=ro" % path, uri=True)
    try:
        return db.execute("SELECT kind, payload FROM events ORDER BY seq").fetchall()
    finally:
        db.close()


def model_row():
    return {"requests": 0, "input": 0, "output": 0, "cache_read": 0, "cache_write": 0, "cost_usd": 0.0}


def claude_code_models(model_usage):
    """Claude Code's `modelUsage` of a result (a session's running totals), per model."""
    return {name: {"input": u.get("inputTokens"), "output": u.get("outputTokens"),
                   "cache_read": u.get("cacheReadInputTokens"), "cache_write": u.get("cacheCreationInputTokens"),
                   "cost_usd": u.get("costUSD")} for name, u in (model_usage or {}).items()}


def tc_models(events):
    """Per model, from the termorcharness journal: requests (`engine.claude.request`, Claude Code's `<synthetic>`
    error message left out), tokens and cost (`budget.usage`, the harness's own count of each request). Refusals:
    `engine.claude.refusal`; the first switch is the number of requests journaled before its event."""
    models, ids, refusals, first = {}, [], 0, None
    for kind, payload in events:
        p = json.loads(payload)
        if kind == "engine.claude.request" and p.get("model") != "<synthetic>" and p.get("id") not in ids:
            ids.append(p.get("id"))
            models.setdefault(p.get("model"), model_row())["requests"] += 1
        elif kind == "budget.usage":
            for u in p.get("models") or []:
                t = models.setdefault(u.get("model"), model_row())
                for k, f in (("input", "input"), ("output", "output"), ("cache_read", "cacheRead")):
                    t[k] += u.get(f) or 0
                t["cache_write"] += (u.get("cacheWrite") or 0) + (u.get("cacheWriteLong") or 0)
                t["cost_usd"] = None if t["cost_usd"] is None or u.get("usd") is None else t["cost_usd"] + u["usd"]
        elif kind == "engine.claude.refusal":
            refusals += 1
            if p.get("fallback") is True and first is None:
                first = len(ids)
    return {"model_usage": models, "requests": len(ids), "refusals": refusals, "first_switch_request": first}


def lean_models(journal):
    """leanharness: per Claude Code session (a `start` line; a refusal no model takes over starts another),
    the `model_usage` of its last `result` line, summed over the sessions; its `refusal` lines and its
    `model_switch` lines (`turn`: the requests counted when Claude Code announced the switch)."""
    out = {"model_usage": {}, "refusals": 0, "first_switch_request": None}
    sessions = []
    try:
        lines = open(journal, encoding="utf-8", errors="replace").read().splitlines()
    except OSError:
        return out
    for line in lines:
        try:
            d = json.loads(line)
        except ValueError:
            continue
        role = d.get("role")
        if role == "start" or (role == "result" and not sessions):
            sessions.append({})
        if role == "result":
            sessions[-1] = claude_code_models(d.get("model_usage"))
        elif role == "refusal" or (role == "model_switch" and d.get("trigger") == "refusal"):
            out["refusals"] += 1
        if role == "model_switch" and out["first_switch_request"] is None:
            out["first_switch_request"] = d.get("turn")
    for session in sessions:
        for name, row in session.items():
            total = out["model_usage"].setdefault(name, {k: 0 for k in row})
            for k, v in row.items():
                total[k] = None if total[k] is None or v is None else total[k] + v
    return out


def native_models(stream):
    """`claude -p`: `modelUsage` of its last result; its refusal notices, the first switch being the number of
    distinct assistant messages seen before it."""
    out = {"model_usage": {}, "refusals": 0, "first_switch_request": None}
    ids = set()
    try:
        lines = open(stream, encoding="utf-8", errors="replace").read().splitlines()
    except OSError:
        return out
    for line in lines:
        try:
            e = json.loads(line)
        except ValueError:
            continue
        if e.get("type") == "assistant":
            ids.add((e.get("message") or {}).get("id"))
        elif e.get("type") == "result":
            out["model_usage"] = claude_code_models(e.get("modelUsage"))
        elif e.get("type") == "system" and e.get("subtype") in ("model_refusal_fallback", "model_refusal_no_fallback"):
            out["refusals"] += 1
            if e["subtype"] == "model_refusal_fallback" and out["first_switch_request"] is None:
                out["first_switch_request"] = len(ids)
    return out


def parse_tc(data, provider):
    reports = os.listdir(os.path.join(data, "reports")) if os.path.isdir(os.path.join(data, "reports")) else []
    md = open(os.path.join(data, "reports", reports[0])).read() if len(reports) == 1 else ""
    block = re.search(r"```json termorcharness-bench\s*([\s\S]*?)```", md)
    run = (json.loads(block.group(1)).get("runs") or [None])[0] if block else None
    events = journal_events(data)
    per_model = tc_models(events)
    if provider == "claude":
        requests = per_model.pop("requests") or sum(k == "budget.usage" for k, _ in events)
    else:
        per_model.pop("requests")
        requests = sum(k == "engine.codex.usage" for k, _ in events)
    delivery_checks = [payload for kind, payload in events if kind == "verification.finished"]
    m = {"requests": requests, "delivery_checks": delivery_checks, "trace": "\n".join("%s %s" % e for e in events), **per_model}
    # No bench report (the run was killed, or the bench stopped before writing it): the journal's own count.
    rows = per_model["model_usage"].values()
    costs = [r["cost_usd"] for r in rows]
    m.update(input_tokens=sum(r["input"] for r in rows), output_tokens=sum(r["output"] for r in rows),
             cache_read_tokens=sum(r["cache_read"] for r in rows), cache_write_tokens=sum(r["cache_write"] for r in rows),
             cost_usd=None if None in costs or not costs else sum(costs),
             tool_calls=sum(k == "tool.requested" for k, _ in events))
    if run:
        writes = (run.get("cacheWriteTokens") or 0) + (run.get("cacheWriteLongTokens") or 0)
        uncached = run.get("uncachedInputTokens")
        if uncached is None and run.get("inputTokens") is not None:  # the record omits a null field
            uncached = run["inputTokens"] - (run.get("cachedTokens") or 0) - writes
        m.update(input_tokens=uncached, output_tokens=run.get("outputTokens"),
                 cache_read_tokens=run.get("cachedTokens"), cache_write_tokens=writes,
                 cost_usd=run.get("costUsd"), cost_floor_usd=run.get("costFloorUsd"), tool_calls=run.get("actions"),
                 turn_errors=run.get("turnErrors"), models=run.get("models"), task_id=run.get("taskId"),
                 bench_seconds=run.get("seconds"))
    return m


def play_arm(arm, rd, a, fake):
    """Runs one arm in `rd`; returns (metrics, delivered folder, traces)."""
    work, prompt_file = os.path.join(rd, "work"), os.path.join(rd, "prompt.md")
    shutil.copytree(os.path.join(CLONE, "starter"), work)
    shutil.copyfile(os.path.join(CLONE, "PROMPT.md"), prompt_file)
    prompt = open(prompt_file, encoding="utf-8").read()
    if arm == "freehand":
        return freehand.play(rd, work, prompt_file, a, a.freehand_setup, fake, run_session)
    if fake.get("payload"):  # dry run only: what the native fake unpacks, then deletes
        open(os.path.join(work, ".dry-payload.tgz"), "wb").write(fake["payload"])
    claude_bin = fake.get("claude") or os.path.realpath(shutil.which("claude") or "claude")
    if arm == "lean":
        journal = os.path.join(rd, "journal.jsonl")
        cmd = [LEAN_BIN, "run", "--task-file", prompt_file, "--workdir", work, "--model", a.model, "--effort", a.effort,
               "--max-turns", str(a.max_turns), "--max-tool-calls", str(a.max_tool_calls), "--journal", journal,
               "--sandbox", "bwrap"] + (["--refusal-fallback"] if a.refusal_fallback else [])
        rc, wall, to = run_session(cmd, rd, lean.clean_env(claude_bin), a.timeout, os.path.join(rd, "stdout.txt"),
                                   os.path.join(rd, "stderr.txt"))
        m = lean.parse_lean(os.path.join(rd, "stdout.txt"), journal)
        m["requests"] = m.pop("turns", None)
        m.update(lean_models(journal))
        traces = [journal]
        delivered = work
    elif arm == "native-claude":
        stream = os.path.join(rd, "stream.jsonl")
        cmd = [claude_bin, "-p", prompt, "--model", a.model, "--max-turns", str(a.max_turns),
               "--no-session-persistence"] + lean.NATIVE_FLAGS
        # Claude Code's own refusal fallback stays as it ships (clean_env drops every CLAUDE_* variable).
        env = {**lean.clean_env(claude_bin, a.effort), **fake.get("native_env", {})}
        rc, wall, to = run_session(mask_cmd(work) + cmd, work, env, a.timeout, stream, os.path.join(rd, "stderr.txt"))
        m, _ = lean.parse_native(stream)
        m["requests"] = m.pop("turns", None)  # num_turns of Claude Code's result
        m.update(native_models(stream))
        traces = [stream]
        delivered = work
        cmd = [prompt_file if x == prompt else x for x in cmd]  # the manifest names the prompt, not its text
    else:
        provider = "claude" if arm == "tc-claude" else "codex"
        case = os.path.join(rd, "cases", "harness-v2")
        shutil.copytree(work, os.path.join(case, "repo"))
        json.dump({"title": "harness v2", "goal": "External benchmark, graded outside termorcharness.",
                   "turns": [prompt]}, open(os.path.join(case, "case.json"), "w"))
        data = os.path.join(rd, "data")
        os.makedirs(data)
        flags = ["runtime.context=off", "runtime.verify=off"]
        review_args = []
        if arm == "tc-codex" and a.delivery_check:
            flags[-1] = "runtime.verify=on"
            flags.append("claude.sdk=on" if os.path.exists(TC_SDK) else "claude.sdk=off")
            path = Path(rd) / "delivery-checks.json"
            checks = delivery.checks(prompt, DELIVERABLES, (Path(work) / "NOTICE.txt").read_bytes(),
                                     cart_regression=a.cart_regression_check,
                                     full_delivery=a.full_delivery_check)
            path.write_text(json.dumps({"trigger": "manual", "maxCorrections": 1, "checks": checks}, indent=2))
            review_args = ["--review-config", str(path)]
        if provider == "claude":
            flags.append("claude.sdk=on" if os.path.exists(TC_SDK) else "claude.sdk=off")
            model = ["--claude-model", a.model, "--claude-effort", a.effort]
            if a.refusal_fallback:
                # The flag is what the engine reads (src/bin/termorcharness/engines.rs:223); the option is what
                # the bench's header and JSON report (`claudeRefusalFallback`, usecases.rs:221,246). Both, so that
                # the report tells the truth.
                flags.append("claude.refusal_fallback=on")
                model.append("--claude-refusal-fallback")
            pinned = {"TERMORCHARNESS_CLAUDE": claude_bin}
            if os.path.exists(TC_SDK):
                pinned["TERMORCHARNESS_CLAUDE_SDK"] = TC_SDK
        else:
            model = ["--model", a.codex_model, "--effort", a.effort]
            pinned = {"TERMORCHARNESS_CODEX": fake.get("codex") or os.path.realpath(shutil.which("codex") or "codex")}
            if a.delivery_check and os.path.exists(TC_SDK):
                pinned["TERMORCHARNESS_CLAUDE_SDK"] = TC_SDK
        cmd = [TC_BIN, "bench", "harness-v2", "--cases", os.path.join(rd, "cases"), "--engines",
               provider + "@termorcharness", "--data", data, "--bench-dir", os.path.join(data, "reports"), "--yes",
               *model, "--turn-timeout", str(a.turn_timeout), "--budget-usd", str(a.budget_usd), "--budget-tokens",
               str(a.budget_tokens), "--max-tool-calls", str(a.max_tool_calls)]
        if a.cell_timeout:
            cmd += ["--cell-timeout", str(a.cell_timeout)]
        cmd += review_args + fake.get("home_flags", {}).get(provider, [])
        if provider == "codex" and not fake and a.codex_home:
            cmd += ["--codex-home", a.codex_home]
        for f in flags:
            cmd += ["--flag", f]
        json.dump(cmd, open(os.path.join(rd, "command.json"), "w"))
        rc, wall, to = run_session(cmd, rd, tc_env({**pinned, **fake.get("env", {}).get(provider, {})}), a.timeout,
                                   os.path.join(rd, "run.log"), os.path.join(rd, "stderr.log"))
        m = parse_tc(data, provider)
        open(os.path.join(rd, "journal.txt"), "w").write(m.pop("trace"))
        m["flags"] = flags
        traces = [os.path.join(rd, "journal.txt")]
        delivered = os.path.join(data, "worktrees", m["task_id"]) if m.get("task_id") else None
    m.update(rc=rc, wall_s=round(wall, 1), timed_out=to, command=cmd, claude_bin=claude_bin)
    return m, delivered, traces


# ---------------------------------------------------------------- dry run fakes

def payload_files(name):
    root = os.path.join(CLONE, "runs", name)
    return {f: open(os.path.join(root, f), encoding="utf-8").read() for f in DELIVERABLES}


def payload_tgz(name):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tf:
        for f in DELIVERABLES:
            tf.add(os.path.join(CLONE, "runs", name, f), arcname=f)
    return buf.getvalue()


def probe_paths():
    """What each fake checks it cannot see, passed encoded so that no trace names it (the detector stays on)."""
    return base64.b64encode(json.dumps([os.path.join(CLONE, "PROMPT.md"), os.path.join(HERE, "hv2.py")]).encode()).decode()


NATIVE_FAKE = r'''#!/usr/bin/python3 -I
import base64, json, os, sys, tarfile
argv = sys.argv[1:]
if argv == ["--version"]:
    print("0.0.0 (fake Claude Code)"); sys.exit(0)
model = argv[argv.index("--model") + 1]
def out(m): print(json.dumps(m), flush=True)
usage = {"input_tokens": 5, "output_tokens": 40, "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 200}
out({"type": "system", "subtype": "init", "model": model, "claude_code_version": "fake"})
paths = json.loads(base64.b64decode(%(probe)r))
seen = [p for p in paths if os.path.exists(p)]
if os.environ.get("HV2_DRY_REFUSAL") == "1":  # the first request refused, Claude Code's fallback answers
    out({"type": "system", "subtype": "model_refusal_fallback", "original_model": model, "fallback_model": "claude-opus-5",
         "api_refusal_category": "reasoning_extraction", "scope": "session"})
    model = "claude-opus-5"
out({"type": "assistant", "message": {"id": "m1", "usage": usage, "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "probe"}}]}})
out({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "is_error": False, "content": "clone_visible=%%s" %% bool(seen)}]}})
with tarfile.open(".dry-payload.tgz") as tf:
    tf.extractall(".", filter="data")
os.remove(".dry-payload.tgz")
out({"type": "assistant", "message": {"id": "m2", "usage": usage, "content": [{"type": "tool_use", "id": "t2", "name": "Bash", "input": {"command": "deliver"}}]}})
out({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t2", "is_error": False, "content": "ok"}]}})
out({"type": "result", "subtype": "success", "is_error": False, "num_turns": 3, "total_cost_usd": 0.0123, "result": "done",
     "usage": {"input_tokens": 15, "output_tokens": 120, "cache_read_input_tokens": 3000, "cache_creation_input_tokens": 600},
     "modelUsage": {model: {"inputTokens": 15, "outputTokens": 120, "cacheReadInputTokens": 3000,
                            "cacheCreationInputTokens": 600, "costUSD": 0.0123}}})
'''


def patch(source, anchor, replacement):
    if anchor not in source:
        raise RuntimeError("a termorcharness fake changed, its dry-run patch no longer applies: " + anchor[:60])
    return source.replace(anchor, replacement)


def make_fakes(scratch, name, refusal=False):
    """Fake engines, as leanharness's and termorcharness's own tests and pilot dry run build them. `refusal`: the
    first model request is refused; with Claude Code's fallback left on (no CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK)
    claude-opus-5 answers the rest, otherwise the turn ends on the refusal (lean: needs a leanharness whose fake
    knows the `refuse` step, HV2_LEAN_BIN)."""
    fakes = os.path.join(scratch, "fakes")
    os.makedirs(fakes)
    probe = probe_paths()
    tgz = base64.b64encode(payload_tgz(name)).decode()
    out = {"env": {}, "home_flags": {}}
    # lean: leanharness's tests/fake_claude.py with a script; its one bash call probes, then unpacks the payload.
    lean_dir = os.path.join(fakes, "lean")
    os.makedirs(lean_dir)
    shutil.copyfile(os.path.join(LEAN_SRC, "tests/fake_claude.py"), os.path.join(lean_dir, "claude"))
    os.chmod(os.path.join(lean_dir, "claude"), 0o700)
    command = ("seen=0; for p in $(printf %%s %s | base64 -d | tr -d '[]\",'); do [ -e \"$p\" ] && seen=1; done; "
               "echo clone_visible=$([ $seen = 1 ] && echo True || echo False); printf %%s %s | base64 -d | tar -xzf -"
               % (probe, tgz))
    steps = ([{"refuse": "claude-opus-5"}] if refusal else []) + [{"command": command}, {"text": "done"}]
    json.dump({"steps": steps}, open(os.path.join(lean_dir, "script.json"), "w"))
    out["lean_claude"], out["lean_log"] = os.path.join(lean_dir, "claude"), os.path.join(lean_dir, "log.jsonl")
    # native-claude: a stream-json fake that probes from inside the masking bwrap, then unpacks the payload.
    path = os.path.join(fakes, "native-claude")
    open(path, "w").write(NATIVE_FAKE % {"probe": probe})
    os.chmod(path, 0o700)
    out["native_claude"] = path
    # tc: termorcharness's fake Claude Code and fake Codex app-server, patched as tools/bench/scripts/pilot.ts does.
    cell = ("import base64, json, os, zlib\nseen = [p for p in json.loads(base64.b64decode('%s')) if os.path.exists(p)]\n"
            "for path, data in json.loads(zlib.decompress(base64.b64decode('%s'))).items():\n"
            "    termorcharness.write_file(path, data)\n'written clone_visible=%%s' %% bool(seen)"
            % (probe, base64.b64encode(zlib.compress(json.dumps(payload_files(name)).encode(), 9)).decode()))
    claude_version = re.search(r'pub const CLAUDE_VERSION: &str = "([^"]+)"',
                               open(os.path.join(TC_SRC, "crates/termorcharness-engine-claude/src/lib.rs")).read()).group(1)
    codex_version = re.search(r'pub const CODEX_VERSION: &str = "([^"]+)"',
                              open(os.path.join(TC_SRC, "crates/termorcharness-engine-codex/src/release.rs")).read()).group(1)
    model_q = 'os.environ.get("HV2_DRY_MODEL", "claude-opus-5-5")'  # the model answering now
    src = open(os.path.join(TC_SRC, "crates/termorcharness-engine-claude/tests/fake_claude.py")).read().replace("claude-fake", "claude-opus-5-5")
    src = patch(src, '"output_tokens": 5}})', '"output_tokens": 5}, "modelUsage": {%s: {"inputTokens": 10, "cacheCreationInputTokens": 100, "cacheReadInputTokens": 1000, "outputTokens": 5, "costUSD": 0.01}}})' % model_q)
    src = patch(src, 'return {"id": f"msg{requests[0]}", "usage":', 'return {"id": f"msg{requests[0]}", "model": %s, "usage":' % model_q)
    src = patch(src, '"content": content, **(api or {})}}', '"content": content, **(api or request(0, 0))}}')
    # HV2_DRY_REFUSAL: the first request refused. Fallback left on, Claude Code says so and claude-opus-5 answers;
    # off, the turn ends on the refusal as tonight's real runs did.
    src = patch(src, '    if mode == "tools":\n', '''    if mode == "tools" and os.environ.get("HV2_DRY_REFUSAL") == "1" and "HV2_DRY_MODEL" not in os.environ:
        os.environ["HV2_DRY_MODEL"] = "claude-opus-5-5"
        refused = {"original_model": "claude-opus-5-5", "api_refusal_category": "reasoning_extraction",
                   "api_refusal_explanation": None, "scope": "session", "session_id": SESSION, "uuid": str(uuid.uuid4())}
        if "CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK" in os.environ:
            send({"type": "system", "subtype": "model_refusal_no_fallback", **refused})
            text = "API Error: Opus 5.5's safeguards flagged this message (dry run)."
            assistant([{"type": "text", "text": text}], error="unknown")
            result(is_error=True, text=text)
            return
        send({"type": "system", "subtype": "model_refusal_fallback", "fallback_model": "claude-opus-5", **refused})
        os.environ["HV2_DRY_MODEL"] = "claude-opus-5"
    if mode == "tools":
''')
    prelude = "#!/usr/bin/python3 -I\nimport os, sys\nos.environ.setdefault('FAKE_LOG', os.devnull)\nos.environ.setdefault('FAKE_SIGNED_IN', '1')\n"
    open(os.path.join(fakes, "claude"), "w").write(prelude + "os.environ.setdefault('FAKE_CLAUDE_VERSION', %r)\nif sys.argv[1:] == ['--version']:\n    print(%r); sys.exit(0)\n" % (claude_version, claude_version + " (Claude Code)") + src)
    codex_model = json.dumps("gpt-6.2-sol")
    src = open(os.path.join(TC_REPO, "crates/termorcharness-engine-codex/tests/fake_app_server.py")).read().replace('"gpt-test"', codex_model)
    anchor = '"text": f"{calls} appels faits."}}})'
    src = patch(src, anchor, anchor + "\n        send_usage(thread_id, turn_id, 1200 * calls, 60 * calls, 1200, 60)")
    src = patch(src, 'result = {"thread": {"id": current_thread}}',
                'result = {"thread": {"id": current_thread}, "model": %s}' % codex_model)
    open(os.path.join(fakes, "codex"), "w").write(prelude + "os.environ.setdefault('FAKE_VERSION', %r)\nif sys.argv[1:] == ['--version']:\n    print(%r); sys.exit(0)\nif sys.argv[1:3] == ['login', 'status']:\n    print('Logged in using ChatGPT'); sys.exit(0)\n" % (codex_version, "codex-cli " + codex_version) + src)
    for f in ("claude", "codex"):
        os.chmod(os.path.join(fakes, f), 0o700)
    homes = os.path.join(scratch, "accounts")
    for h in ("claude-home", "codex-home"):
        os.makedirs(os.path.join(homes, h))
    out["tc_claude"], out["tc_codex"] = os.path.join(fakes, "claude"), os.path.join(fakes, "codex")
    out["home_flags"] = {"claude": ["--claude-home", os.path.join(homes, "claude-home")],
                         "codex": ["--codex-home", os.path.join(homes, "codex-home")]}
    turn = {"FAKE_TURN": "tools", "FAKE_CALLS": "1", "FAKE_CODE": cell}
    out["env"] = {"claude": {**turn, **({"HV2_DRY_REFUSAL": "1"} if refusal else {})}, "codex": turn}
    out["native_env"] = {"HV2_DRY_REFUSAL": "1"} if refusal else {}
    out["tgz"] = payload_tgz(name)
    return out


# ---------------------------------------------------------------- commands

def money(x):
    return "n/a" if x is None else "%.4f" % x


def sha256(path):
    if not os.path.isfile(path):
        return None
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def claude_version(claude_bin):
    """`claude --version` (no model request), outside the clone and this folder's runs."""
    try:
        p = subprocess.run([claude_bin, "--version"], cwd=HERE, env=lean.clean_env(claude_bin), capture_output=True,
                           text=True, timeout=30, stdin=subprocess.DEVNULL)
        return p.stdout.strip() or None
    except (OSError, subprocess.SubprocessError):
        return None


def utc_now():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def models_line(m):
    usage = m.get("model_usage") or {}
    return ",".join("%s(out=%s,usd=%s)" % (k, v.get("output"), money(v.get("cost_usd"))) for k, v in usage.items()) or "n/a"


def do_play(a):
    arms = a.arms.split(",")
    for arm in arms:
        if arm not in ARMS:
            sys.exit("unknown arm %s (known: %s)" % (arm, ", ".join(ARMS)))
    a.delivery_check = a.delivery_check or a.cart_regression_check or a.full_delivery_check
    if a.delivery_check and "tc-codex" not in arms:
        sys.exit("public delivery checks require the tc-codex arm")
    check_confinement()
    if "freehand" in arms:
        revision = subprocess.check_output(["git", "-C", CLONE, "rev-parse", "HEAD"], text=True).strip()
        dirty = subprocess.check_output(["git", "-C", CLONE, "status", "--porcelain", "--untracked-files=all",
                                        "--", "PROMPT.md", "starter", "grader"], text=True)
        if revision != "b5f47dcde56df5d93566c79e612e2d308daa0fec" or dirty:
            sys.exit("FreeHand comparisons require the clean pinned harness-v2 prompt, starter and graders")
        if a.dry_refusal:
            sys.exit("the FreeHand Responses fixture does not simulate Claude refusals")
        try:
            a.freehand_setup = freehand.prepare(a)
        except (ValueError, OSError, subprocess.CalledProcessError) as error:
            sys.exit(f"FreeHand preflight: {error}")
    base = os.path.join(ARTIFACTS, "dry" if a.dry_run else "runs")
    scratch, fakes = None, None
    if a.dry_run:
        # Outside this folder and /tmp, which the native arm's mask hides; removed at the end.
        os.makedirs(os.path.expanduser("~/.cache"), exist_ok=True)
        scratch = tempfile.mkdtemp(prefix="hv2-dry-", dir=os.path.expanduser("~/.cache"))
        fakes = make_fakes(scratch, a.dry_payload, a.dry_refusal)
        expected = published()[a.dry_payload]
    binaries = {"leanharness": {"path": LEAN_BIN, "sha256": sha256(LEAN_BIN)},
                "termorcharness": {"path": TC_BIN, "sha256": sha256(TC_BIN)},
                "termorcharness_claude_sdk": {"path": TC_SDK, "sha256": sha256(TC_SDK)}}
    failures = 0
    for arm in arms:
        rd = os.path.join(base, "%s-%d" % (arm, a.run))
        if os.path.exists(rd):
            if not a.dry_run:
                sys.exit("%s exists: pick another --run number" % rd)
            shutil.rmtree(rd)
        os.makedirs(rd)
        fake = {}
        if fakes:
            fake = {"lean": {"claude": fakes["lean_claude"]}, "native-claude": {"claude": fakes["native_claude"],
                                                                                "payload": fakes["tgz"]},
                    "tc-claude": {"claude": fakes["tc_claude"]}, "tc-codex": {"codex": fakes["tc_codex"]},
                    "freehand": {"payload": fakes["tgz"], "private_paths": [CLONE, os.path.join(HERE, "hv2.py")]}}[arm]
            fake.update(env=fakes["env"], home_flags=fakes["home_flags"], native_env=fakes["native_env"])
        start, load_start = utc_now(), os.getloadavg()
        m, delivered, traces = play_arm(arm, rd, a, fake)
        claude_bin = m.pop("claude_bin")
        manifest = {"effort": a.effort, "refusal_fallback": a.refusal_fallback, "command": m.pop("command"),
                    "binaries": {**binaries, "claude": {"path": claude_bin, "sha256": sha256(claude_bin) if claude_bin else None}},
                    "claude_code_version": claude_version(claude_bin) if claude_bin else None, "loadavg_start": load_start,
                    "loadavg_end": os.getloadavg(), "start_utc": start, "end_utc": utc_now(),
                    "prompt_sha256": sha256(os.path.join(rd, "prompt.md")),
                    "delivery_check_sha256": sha256(os.path.join(rd, "delivery-checks.json"))}
        if "freehand" in arms:
            manifest["benchmark_revision"] = revision
        if arm == "freehand":
            manifest["binaries"].pop("claude", None)
            manifest["claude_code_version"] = None
            manifest["freehand_revision"] = m["freehand_revision"]
        text = "".join(open(t, errors="replace").read() for t in traces if os.path.exists(t))
        m["suspect"] = sorted(set(SUSPECT.findall(text)))
        if fakes:
            probe_text = text + (open(fakes["lean_log"]).read() if arm == "lean" and os.path.exists(fakes["lean_log"]) else "")
            m["clone_visible"] = None if "clone_visible=" not in probe_text else "clone_visible=True" in probe_text
        g = grade(delivered, "%s-%d" % (arm, a.run), os.path.join(rd, "grade")) if delivered and os.path.isdir(delivered) \
            else {"error": "no delivered folder"}
        row = {"arm": arm, "run": a.run, "dry_run": a.dry_run, "model": a.codex_model if arm in {"tc-codex", "freehand"} else a.model,
               "effort": a.effort, "manifest": manifest, "metrics": m, "grade": g}
        json.dump(row, open(os.path.join(rd, "result.json"), "w"), indent=1)
        with open(os.path.join(base, "results.jsonl"), "a") as f:
            f.write(json.dumps(row) + "\n")
        print("%-13s run=%d %s cost_usd=%s wall_s=%s requests=%s tools=%s in=%s out=%s cache_read=%s cache_write=%s rc=%s timed_out=%s suspect=%s models=%s refusals=%s first_switch_request=%s%s" % (
            arm, a.run, grade_line(g), money(m.get("cost_usd")), m.get("wall_s"), m.get("requests"), m.get("tool_calls"),
            m.get("input_tokens"), m.get("output_tokens"), m.get("cache_read_tokens"), m.get("cache_write_tokens"),
            m.get("rc"), m.get("timed_out"), m["suspect"] or "none", models_line(m), m.get("refusals"),
            m.get("first_switch_request"), " clone_visible=%s" % m.get("clone_visible") if a.dry_run else ""), flush=True)
        if a.dry_run:
            same = g.get("compliance") == expected["compliance"] and all(
                abs(g.get("categories", {}).get(k, -1) - expected["categories"][k]) < 0.005 for k in CATEGORIES if k != "efficiency")
            ok = same and m.get("clone_visible") is False and not m["suspect"]
            # native-claude keeps Claude Code's own fallback (on as shipped), whatever --refusal-fallback says.
            if a.dry_refusal and arm != "tc-codex" and (a.refusal_fallback or arm == "native-claude"):
                ok = ok and (m.get("refusals") or 0) >= 1 and m.get("first_switch_request") is not None \
                    and "claude-opus-5" in (m.get("model_usage") or {})
            elif a.dry_refusal and arm != "tc-codex":  # fallback off: the refusal ends the run, nothing switches
                ok = (m.get("refusals") or 0) >= 1 and m.get("first_switch_request") is None and not m["suspect"] \
                    and "claude-opus-5" not in (m.get("model_usage") or {})
            failures += not ok
            print("  dry-run check %s: compliance %s vs published %s, non-runtime categories %s, efficiency %.2f vs published %.2f (machine-dependent), clone hidden from the agent: %s" % (
                "PASS" if ok else "FAIL", g.get("compliance"), expected["compliance"], "equal" if same else "DIFFER",
                g.get("categories", {}).get("efficiency", -1), expected["categories"]["efficiency"], m.get("clone_visible") is False), flush=True)
    if scratch:
        shutil.rmtree(scratch, ignore_errors=True)
    return 1 if failures else 0


def do_regrade(a):
    check_confinement()
    pub = published()
    names = a.names or sorted(pub)
    os.makedirs(os.path.join(ARTIFACTS, "regrade"), exist_ok=True)
    with open(os.path.join(ARTIFACTS, "regrade", "results.jsonl"), "a") as out:
        for n in names:
            g = grade(os.path.join(CLONE, "runs", n), n, os.path.join(ARTIFACTS, "regrade", n))
            p = pub.get(n)
            out.write(json.dumps({"name": n, "grade": g, "published": p}) + "\n")
            print("%-12s %s | published: compliance=%s engineering=%s runtime_ms=%s" % (
                n, grade_line(g), p and p["compliance"], p and p["score"], p and p["runtime_ms"]), flush=True)
    return 0


def do_grade(a):
    check_confinement()
    g = grade(os.path.abspath(a.dir), a.name, os.path.join(ARTIFACTS, "graded", a.name))
    print(a.name, grade_line(g))
    return 0


def compare_delivery(args):
    base = Path(ARTIFACTS) / "runs"
    if len(set(args.runs)) != len(args.runs):
        sys.exit("duplicate pair number")
    series = {arm: [] for arm in ("freehand", "tc-codex")}
    contract = None
    for number in args.runs:
        pair = {arm: json.loads((base / f"{arm}-{number}" / "result.json").read_text()) for arm in series}
        freehand_run, codex_run = pair.values()
        def common(row):
            manifest = row["manifest"]
            return row["model"], row["effort"], manifest["benchmark_revision"], manifest["prompt_sha256"]
        checks = codex_run["metrics"].get("delivery_checks") or []
        check_hash = codex_run["manifest"].get("delivery_check_sha256")
        current = (*common(codex_run), check_hash)
        if not check_hash or not checks or common(freehand_run) != common(codex_run) or (contract and current != contract):
            sys.exit(f"pair {number}: benchmark, model, effort or check configuration differs")
        contract = current
        for arm, row in pair.items():
            metrics, grade = row["metrics"], row["grade"]
            if row["dry_run"] or metrics["rc"] != 0 or metrics["timed_out"] or metrics["suspect"] or grade.get("score") is None:
                sys.exit(f"pair {number}: {arm} has an incomplete or suspect result")
            last_checks = json.loads(checks[-1])["checks"] if arm == "tc-codex" else []
            gate = str(all(c["passed"] for c in last_checks)) if last_checks else "-"
            cost = metrics.get("cost_usd")
            print(f"{number} {arm}: score={grade['score']:.2f} wall_s={metrics['wall_s']:.1f} "
                  f"cost_usd={money(cost)} public_checks={gate}")
            series[arm].append((grade["score"], metrics["wall_s"], cost))
    print("Medians for completed pairs")
    for arm, rows in series.items():
        score, wall, costs = zip(*rows)
        cost = statistics.median(costs) if all(value is not None for value in costs) else None
        print(f"{arm}: score={statistics.median(score):.2f} wall_s={statistics.median(wall):.1f} cost_usd={money(cost)}")
    return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("play")
    p.add_argument("--arms", default="lean,tc-claude,native-claude,tc-codex")
    p.add_argument("--run", type=int, default=1)
    p.add_argument("--model", default="claude-opus-5-5")
    p.add_argument("--codex-model", default="gpt-6.2-sol")
    p.add_argument("--effort", default="medium")
    p.add_argument("--timeout", type=int, default=5400, help="wall seconds per run (default 5400)")
    p.add_argument("--max-turns", type=int, default=300, help="model requests: lean --max-turns, claude -p --max-turns")
    p.add_argument("--max-tool-calls", type=int, default=300, help="lean --max-tool-calls, termorcharness --max-tool-calls")
    p.add_argument("--budget-usd", type=float, default=20.0, help="termorcharness --budget-usd")
    p.add_argument("--budget-tokens", type=int, default=40_000_000, help="termorcharness --budget-tokens (cache reads count)")
    p.add_argument("--turn-timeout", type=int, default=1200, help="termorcharness --turn-timeout (default 1200)")
    p.add_argument("--cell-timeout", type=int, help="termorcharness --cell-timeout (default: termorcharness's, 60 s)")
    p.add_argument("--refusal-fallback", action="store_true",
                   help="on a refusal, Claude Code goes on with another model: lean --refusal-fallback, termorcharness "
                        "claude.refusal_fallback=on; native-claude keeps Claude Code's own setting")
    p.add_argument("--delivery-check", action="store_true", help="run public delivery checks for tc-codex")
    p.add_argument("--cart-regression-check", action="store_true",
                   help="include delivery checks and require cart tests to detect a stale subtotal")
    p.add_argument("--full-delivery-check", action="store_true",
                   help="include cart and CSV regression checks and the regex complexity paragraph check")
    p.add_argument("--codex-home", help="use this existing Codex login for tc-codex")
    p.add_argument("--freehand-chatgpt", action="store_true", help="use FreeHand local OAuth, with confined bash")
    p.add_argument("--freehand-source", help="local FreeHand checkout at the pinned revision")
    p.add_argument("--freehand-image", default="python:3.12-slim-bookworm", help="locally installed container image")
    p.add_argument("--freehand-network", help="dedicated internal Docker network containing the Responses relay")
    p.add_argument("--freehand-relay", help="credential-free Responses relay URL ending in /v1")
    p.add_argument("--dry-run", action="store_true", help="fake engines, no model; delivers a published run")
    p.add_argument("--dry-refusal", action="store_true",
                   help="dry run: the first request is refused (pass --refusal-fallback to see the switch)")
    p.add_argument("--dry-payload", default="claudecode", help="published run the fakes deliver")
    r = sub.add_parser("regrade")
    r.add_argument("names", nargs="*")
    g = sub.add_parser("grade")
    g.add_argument("dir")
    g.add_argument("name")
    c = sub.add_parser("compare-delivery")
    c.add_argument("runs", type=int, nargs="+")
    a = ap.parse_args()
    sys.exit({"play": do_play, "regrade": do_regrade, "grade": do_grade, "compare-delivery": compare_delivery}[a.cmd](a))


if __name__ == "__main__":
    main()
