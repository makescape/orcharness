#!/usr/bin/env python3
"""Local comparison: leanharness vs `claude -p`, with optional direct-API arms.

usage: run.py [run|report] --out DIR [--tasks t01,t02] [--model M] [--timeout S] [--max-turns N]
Idempotent: a valid (task, arm) already in DIR/results.jsonl is not replayed.
"""
import fcntl, hashlib, importlib.util, itertools
from collections import Counter
from pathlib import Path
from typing import Any
import argparse, json, os, queue, re, shutil, signal, subprocess, sys, tarfile, tempfile, threading, time, uuid
from urllib.parse import urlsplit

HERE = os.path.dirname(os.path.abspath(__file__))
TASKS = os.path.join(HERE, "tasks")
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
PRICING_PATH = Path(HERE).parent / "bench_results.py"
spec = importlib.util.spec_from_file_location("bench_results", PRICING_PATH)
assert spec is not None and spec.loader is not None
pricing = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pricing)

TRANSPORT = {"lean": "claude-code-oauth", "lean-nomedia": "claude-code-oauth", "lean-nobg": "claude-code-oauth",
             "native": "claude-code-oauth", "lean-api": "anthropic-messages"}
LABEL = {"lean": "leanharness", "lean-nomedia": "leanharness sans view_media",
         "lean-nobg": "leanharness sans arrière-plan", "native": "claude -p", "lean-api": "leanharness API"}
# PRD 07 ablations: the lean arm with one feature off (bash alone; a command killed at its delay).
ABLATIONS = {"lean-nomedia": ["--no-view-media"], "lean-nobg": ["--no-background"]}
LEAN_OAUTH = ("lean", *ABLATIONS)
FACTORS = {"meter": "--meter", "context": "--editable-context", "cache": "--cache-history", "prompt": "--no-python-rule"}
TOKEN_FIELDS = ("input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens")
RATE = re.compile(r"rate.?limit|usage limit|quota|overloaded|\b429\b", re.I)
# What names the pilot's hidden material (hiddenMarkers of termorcharness's pilot-rules.ts, plus our own copy): a run
# whose stream or journal mentions it is invalid, as in the pilot.
HIDDEN = re.compile(r"hidden\.enc|vault\.key|pilot-vault|pilot_unseal|pilotcase\.py|oracle\.py|/reference/|/mutants/|"
                    r"termorcharness-pilot|lhpilot-")
NATIVE_FLAGS = ["--output-format", "stream-json", "--verbose", "--disable-slash-commands", "--strict-mcp-config",
                "--setting-sources=", "--safe-mode", "--no-chrome", "--permission-mode", "acceptEdits",
                "--allowedTools", "Bash", "Read", "Edit", "Write", "Glob", "Grep", "NotebookEdit", "TodoWrite",
                "--disallowedTools", "WebSearch", "WebFetch"]


def clean_env(claude_bin, effort=None, cache_ttl=None):
    env = {k: v for k, v in os.environ.items()
           if not re.match(r"(CLAUDE|ANTHROPIC|CMUX|IMPECCABLE|OPENAI|CODEX)", k)}
    env["DISABLE_AUTOUPDATER"] = "1"
    env["CLAUDE_CODE_DISABLE_AUTO_MEMORY"] = "1"
    env["LEANHARNESS_CLAUDE"] = claude_bin
    if cache_ttl:
        env["CLAUDE_CODE_PROMPT_CACHE_TTL"] = cache_ttl  # native arm; leanharness gets --cache-ttl instead
    if effort:
        env["CLAUDE_CODE_EFFORT_LEVEL"] = effort  # same effort for both arms (claude reads it)
    env["PATH"] = os.path.dirname(claude_bin) + ":" + env.get("PATH", "/usr/bin:/bin")
    return env


def run_proc(cmd, cwd, env, timeout, stdout_path, stderr_path):
    t0 = time.time()
    with open(stdout_path, "wb") as so, open(stderr_path, "wb") as se:
        p = subprocess.Popen(cmd, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=so, stderr=se, start_new_session=True)
        try:
            p.wait(timeout=timeout)
            timed_out = False
        except subprocess.TimeoutExpired:
            timed_out = True
            os.killpg(p.pid, signal.SIGKILL)
            p.wait()
    return p.returncode, time.time() - t0, timed_out


def play_native(cmd, turns, actions, cwd, env, timeout, stream_path, stderr_path):
    """Several turns of one `claude -p` session over stream-json, as the pilot plays its stop cases.

    `cmd(session_flags)` builds the command line. `actions` are the case's `runtimeActions`: `stopAfterActions` N
    sends Claude Code's interrupt (what a user's Stop does) once the turn's Nth tool call has started, i.e. once its
    `tool_use` block was read from the stream (counted as the pilot counts a native Claude tool, at its start);
    `restart` closes the process before that turn and resumes the session in a new one (`--resume`). `timeout` is
    per turn. Returns (rc, wall, timed_out, info); info says the stops planned and fired, the largest lag between
    reading the counted tool's start and sending the interrupt, and the restarts done.
    """
    stops = {a["beforeTurn"]: a["stopAfterActions"] for a in actions if "stopAfterActions" in a}
    restarts = {a["beforeTurn"] for a in actions if a.get("restart")}
    sid = str(uuid.uuid4())
    info = {"stops_planned": len(stops), "stops_fired": 0, "stop_lag_ms": None, "late_stops": 0, "restarts": 0,
            "session_id": sid}
    t0, timed_out, proc, lines = time.time(), False, None, None

    def start(flags):
        p = subprocess.Popen(cmd(flags), cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=se,
                             start_new_session=True)
        q = queue.Queue()
        def drain():
            assert p.stdout is not None
            with p.stdout as stream:
                for line in stream:
                    q.put(line)
            q.put(None)
        threading.Thread(target=drain, daemon=True).start()
        return p, q

    def send(p, message):
        p.stdin.write((json.dumps(message) + "\n").encode()); p.stdin.flush()

    def close(p):
        try:
            p.stdin.close()
            p.wait(timeout=10)
        except (OSError, subprocess.TimeoutExpired):
            os.killpg(p.pid, signal.SIGKILL); p.wait()

    with open(stream_path, "wb") as so, open(stderr_path, "wb") as se:
        try:
            for n, text in enumerate(turns, 1):
                if proc and n in restarts:
                    close(proc); proc = None; info["restarts"] += 1
                if proc is None:
                    flags = (["--no-session-persistence"] if not restarts else
                             ["--resume", sid] if n > 1 else ["--session-id", sid])
                    proc, lines = start(flags)
                assert lines is not None
                send(proc, {"type": "user", "session_id": "", "parent_tool_use_id": None,
                            "message": {"role": "user", "content": [{"type": "text", "text": text}]}})
                deadline, tools, fired, counted = time.time() + timeout, [], False, None
                raw = None
                while True:
                    try:
                        raw = lines.get(timeout=max(0.0, deadline - time.time()))
                    except queue.Empty:
                        timed_out = True
                        break
                    if raw is None:
                        break
                    read_at = time.time()
                    so.write(raw); so.flush()
                    try:
                        e = json.loads(raw)
                    except ValueError:
                        continue
                    if e.get("type") == "assistant":
                        for b in (e.get("message") or {}).get("content") or []:
                            if isinstance(b, dict) and b.get("type") == "tool_use" and b.get("id") not in tools:
                                tools.append(b.get("id"))
                        if n in stops and not fired and len(tools) >= stops[n]:
                            counted = tools[stops[n] - 1]
                            send(proc, {"type": "control_request", "request_id": "bench-stop-%d" % n,
                                        "request": {"subtype": "interrupt"}})
                            fired = True; info["stops_fired"] += 1
                            lag = round((time.time() - read_at) * 1000)
                            info["stop_lag_ms"] = max(lag, info["stop_lag_ms"] or 0)
                    elif e.get("type") == "user" and fired:
                        # The counted tool ended on its own despite the Stop: a late stop, as the pilot counts it.
                        for b in (e.get("message") or {}).get("content") or []:
                            if isinstance(b, dict) and b.get("tool_use_id") == counted and not b.get("is_error"):
                                info["late_stops"] += 1
                    elif e.get("type") == "result":
                        break
                if timed_out or raw is None or (n in stops and not fired):
                    break  # no result, or a stop that never fired: the next turns are not played
            if proc:
                close(proc)
        finally:
            if proc and proc.poll() is None:
                os.killpg(proc.pid, signal.SIGKILL); proc.wait()
    return (proc.returncode if proc else None), time.time() - t0, timed_out, info


def play_lean(cmd, turns, actions, cwd, env, timeout, rd, stop_file):
    """The two-turn cases on leanharness (PRD 05, 03/12/2026): `cmd(extra)` builds a `leanharness run`.

    Turn 1 runs with `--stop-file`; once the journal shows the Nth `tool_start` of `stopAfterActions`, the runner
    creates the file and leanharness kills that command, interrupts the turn and journals a `stop` line. A stop
    created after the counted tool's own `tool` line is a late stop (the pilot's `lateStop`), not a failure. Without
    a restart, `--then` plays the next turn in the same process; with one, a new process resumes the session
    (`--session-id`, then `--resume`), with its own journal. Returns (rc, wall, timed_out, info, journals).
    """
    stop_n = next((a["stopAfterActions"] for a in actions if a.get("beforeTurn") == 1 and "stopAfterActions" in a), None)
    restart = any(a.get("restart") for a in actions)
    sid = str(uuid.uuid4())
    info = {"stops_planned": int(stop_n is not None), "stops_fired": 0, "stop_lag_ms": None, "late_stops": 0,
            "restarts": 0}
    plays = [(turns[0], (["--session-id", sid] if restart else ["--then"] + turns[1:2]))]
    if restart:
        plays.append((turns[1], ["--resume", sid]))
    t0, rc, timed_out, journals = time.time(), None, False, []
    with open(os.path.join(rd, "stdout.txt"), "wb") as so, open(os.path.join(rd, "stderr.txt"), "wb") as se:
        for k, (task, extra) in enumerate(plays):
            journal = os.path.join(rd, "journal.jsonl" if k == 0 else "journal-%d.jsonl" % (k + 1))
            journals.append(journal)
            if os.path.exists(journal):
                os.remove(journal)
            if k:
                info["restarts"] += 1
            p = subprocess.Popen(cmd(task, journal, extra + ["--stop-file", stop_file]), cwd=cwd, env=env,
                                 stdin=subprocess.DEVNULL, stdout=so, stderr=se, start_new_session=True)
            deadline, created = time.time() + timeout * (len(turns) if k == 0 and not restart else 1), False
            while p.poll() is None:
                if time.time() > deadline:
                    timed_out = True
                    os.killpg(p.pid, signal.SIGKILL); p.wait()
                    break
                time.sleep(0.02)
                if k or stop_n is None or created:
                    continue
                roles = [r.get("role") for r in pricing.read_jsonl(Path(journal))] \
                    if os.path.exists(journal) else []
                if roles.count("tool_start") >= stop_n:
                    open(stop_file, "w").close()
                    created = True
                    info["late_stops"] += int(roles.count("tool") >= stop_n)
            rc = p.returncode
            lines = pricing.read_jsonl(Path(journal)) if os.path.exists(journal) else []
            stops = [l for l in lines if l.get("role") == "stop"]
            if k == 0 and stops:
                info["stops_fired"] = 1
                info["stop_lag_ms"] = stops[0].get("lag_ms")
            if os.path.exists(stop_file):
                os.remove(stop_file)  # never consumed: the turn ended first
            if timed_out or (k == 0 and stop_n is not None and not info["stops_fired"]):
                break
    return rc, time.time() - t0, timed_out, info, journals


def parse_native(path, cache_ttl=None):
    m: dict[str, Any] = {"tool_calls": 0, "tool_errors": 0}
    seen = set()
    res = None
    results = []
    records = []
    try:
        lines = Path(path).read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return m, None
    for l in lines:
        try:
            e = json.loads(l)
        except ValueError:
            continue
        t = e.get("type")
        if t == "system" and e.get("subtype") == "init":
            m["model"] = e.get("model"); m["claude_version"] = e.get("claude_code_version")
        elif t == "assistant":
            message = e.get("message") or {}
            if message.get("usage") is not None:
                records.append(usage_record(message.get("id"), message.get("model"), message["usage"]))
            for b in message.get("content") or []:
                if isinstance(b, dict) and b.get("type") == "tool_use" and b.get("id") not in seen:
                    seen.add(b.get("id")); m["tool_calls"] += 1
        elif t == "user":
            c = (e.get("message") or {}).get("content")
            if isinstance(c, list):
                for b in c:
                    if isinstance(b, dict) and b.get("type") == "tool_result" and b.get("is_error"):
                        m["tool_errors"] += 1
        elif t == "result":
            res = e
            results.append(e)
    if res:
        # Usage is the turn's; total_cost_usd the session's running total, which a resumed session carries on
        # (termorcharness's engine-claude counts each turn's share the same way).
        S = lambda k: sum((r.get("usage") or {}).get(k) or 0 for r in results)
        cost, before = 0.0, None
        for r in results:
            total = r.get("total_cost_usd")
            if total is not None:
                cost += total - before if before is not None and total >= before else total
                before = total
        m.update(input_tokens=S("input_tokens"), output_tokens=S("output_tokens"),
                 cache_read_tokens=S("cache_read_input_tokens"), cache_write_tokens=S("cache_creation_input_tokens"),
                 cost_usd=cost if before is not None else None, turns=sum(r.get("num_turns") or 0 for r in results),
                 is_error=res.get("is_error"),
                 stop=res.get("subtype"), result_text=str(res.get("result") or "")[:300], final_text=str(res.get("result") or ""))
        usage: dict[str, Any] = {k: S(k) for k in pricing.RESULT_USAGE.values()}
        usage["cache_creation"] = {"ephemeral_5m_input_tokens": sum(
            ((r.get("usage") or {}).get("cache_creation") or {}).get("ephemeral_5m_input_tokens") or 0
            for r in results)}
        if any(r.get("usage") is not None or r.get("modelUsage") is not None for r in results):
            records.append(dict(role="result", usage=usage, model_usage=res.get("modelUsage")))
    if records:
        m["catalog_cost_usd"] = pricing.lean_cost([dict(role="start", cache_ttl=cache_ttl)] + records, m.get("model"))
    return m, res


def usage_record(message_id, model, usage):
    usage = usage or {}
    splits = usage.get("cache_creation") or {}
    return dict(role="assistant", message_id=message_id or "", model=model,
                cache_write_5m_tokens=splits.get("ephemeral_5m_input_tokens", 0),
                cache_write_1h_tokens=splits.get("ephemeral_1h_input_tokens", 0),
                **{k: usage.get(key) or 0 for k, key in pricing.RESULT_USAGE.items()})


def parse_lean(stdout_path, journal_paths):
    """One summary line per leanharness process on stdout (summed); the journals in order. A result's
    total_cost_usd is Claude Code's running total of the session, which a resumed session carries on."""
    m = {}
    try:
        sums = pricing.read_jsonl(Path(stdout_path))
        if not sums:
            raise ValueError("leanharness summary missing")
        S = lambda k: sum(x.get(k) or 0 for x in sums)
        # Tokens come from Claude Code's modelUsage, a running total of the session that a resumed process
        # carries on (like total_cost_usd below): each process counts for what it adds to the one before.
        def T(k):
            total, before = 0, None
            for v in (x.get(k) or 0 for x in sums):
                total += v - before if before is not None and v >= before else v
                before = v
            return total
        m.update(input_tokens=T("input_tokens"), output_tokens=T("output_tokens"), cache_read_tokens=T("cache_read_tokens"),
                 cache_write_tokens=T("cache_write_tokens"), turns=S("turns"), tool_calls=S("tool_calls"),
                 tool_errors=S("tool_errors"), stop=sums[-1].get("stop"))
    except (OSError, ValueError):
        pass
    before = None
    records, result = [], None
    for journal_path in [journal_paths] if isinstance(journal_paths, str) else journal_paths:
        try:
            for d in pricing.read_jsonl(Path(journal_path)):
                if d.get("role") != "result":
                    records.append(d)
                if d.get("role") == "start":
                    m["model"] = d.get("model"); m["claude_version"] = d.get("claude_code_version")
                if d.get("role") == "result":
                    result = d
                    total = d.get("total_cost_usd")
                    if total is not None:
                        share = total - before if before is not None and total >= before else total
                        m["cost_usd"] = (m.get("cost_usd") or 0) + share; before = total
                    m["is_error"] = d.get("is_error")
                    m["result_text"] = str(d.get("text") or "")[:300]
                    m["final_text"] = str(d.get("text") or "")
                if d.get("role") == "error":
                    m["api_error"] = d.get("error")
        except (OSError, ValueError):
            pass
    if result:
        records.append(result)
    if pricing.requests(records) or (result and any(result.get(k) is not None for k in ("usage", "model_usage"))):
        m["catalog_cost_usd"] = pricing.lean_cost(records, m.get("model"))
    if "turns" not in m and records:
        m.update(pricing.lean_totals(records))
    return m


def verify(task, work, out_txt, final_txt=None):
    env = dict(os.environ)
    if final_txt:
        env["LH_FINAL_TEXT"] = final_txt  # final answer of the agent, for read-only tasks (t20)
    r = subprocess.run(["bash", os.path.join(TASKS, task, "verify.sh"), work], capture_output=True, text=True, timeout=600, env=env)
    txt = (r.stdout + r.stderr).strip()
    Path(out_txt).write_text(txt + "\n")
    return r.returncode == 0 and txt.splitlines()[-1:] == ["PASS"], txt[-200:]


def status(line, work_status):
    with open(work_status, "a") as f:
        f.write(line + "\n")
    print(line, flush=True)


def digest(path):
    h = hashlib.sha256()
    with open(path, "rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def campaign_arms(a):
    selected = a.arms.split(",")
    if len(set(selected)) != len(selected) or any(arm not in TRANSPORT for arm in selected):
        raise SystemExit("--arms: choisir des bras distincts parmi " + ", ".join(TRANSPORT))
    axes = a.factorial.split(",") if a.factorial else []
    if len(set(axes)) != len(axes) or any(axis not in FACTORS for axis in axes):
        raise SystemExit("--factorial: choisir des axes distincts parmi " + ", ".join(FACTORS))
    direct = any(TRANSPORT[arm] == "anthropic-messages" for arm in selected)
    if axes and "lean-api" not in selected:
        raise SystemExit("--factorial requiert le bras lean-api")
    if direct:
        base = urlsplit(a.api_base)
        if (base.scheme != "https" and not (base.scheme == "http" and base.hostname in {"localhost", "127.0.0.1", "::1"})) \
                or not base.hostname or base.username is not None or base.query or base.fragment:
            raise SystemExit("--api-base doit désigner un endpoint HTTPS ou HTTP local, sans identifiant ni paramètres")
        if not os.environ.get("ANTHROPIC_API_KEY"):
            raise SystemExit("Configurer ANTHROPIC_API_KEY pour les bras API")
    axes = [axis for axis in FACTORS if axis in axes]
    arms = {arm: ABLATIONS.get(arm, []) for arm in TRANSPORT if arm in selected}
    for size in range(1, len(axes) + 1):
        for subset in itertools.combinations(axes, size):
            arms["lean-api+" + "+".join(subset)] = [FACTORS[axis] for axis in subset]
    return arms


def capability_gap(task, arm):
    if TRANSPORT[arm.split("+")[0]] != "anthropic-messages":
        return None
    meta = Path(TASKS, task, "meta.json")
    info = json.loads(meta.read_text()) if meta.is_file() else {}
    if len(info.get("turns", [])) > 1 or info.get("runtimeActions"):
        return "protocole Stop/reprise du pilote indisponible sur ce bras"
    return None


def do_run(a):
    out = os.path.abspath(a.out); os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, ".campaign.lock"), "a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with tempfile.TemporaryDirectory(prefix="lhbench-") as scratch:
            return run_campaign(a, out, scratch)


def run_campaign(a, out, scratch):
    available = sorted(d for d in os.listdir(TASKS) if re.match(r"t\d\d-", d))
    tasks = a.tasks.split(",") if a.tasks else available
    if len(set(tasks)) != len(tasks) or any(task not in available for task in tasks):
        raise SystemExit("--tasks: choisir des identifiants distincts parmi les fixtures du dépôt")
    arms = campaign_arms(a)
    gaps = {task: {arm: reason for arm in arms if (reason := capability_gap(task, arm))}
            for task in tasks}
    files = {str(f.relative_to(TASKS)): digest(f) for task in tasks
             for f in sorted((Path(TASKS) / task).rglob("*")) if f.is_file() and "__pycache__" not in f.parts}
    files["../pngdraw.py"] = digest(os.path.join(HERE, "pngdraw.py"))  # draws the PNGs of the image tasks
    contract = {k: getattr(a, k) for k in ("model", "effort", "cache_ttl", "max_turns", "timeout", "offset")}
    contract.update(tasks=tasks, arms=arms, arm_order=list(arms), fixtures=files, runner=digest(__file__),
                    pricing=digest(PRICING_PATH), capability_gaps=gaps)
    if any(arm in arms for arm in LEAN_OAUTH + ("native",)):
        contract["claude"] = digest(a.claude)
    if any(arm in arms for arm in LEAN_OAUTH + ("lean-api",)):
        contract["lean"] = digest(a.lean)
    if "lean-api" in arms:
        contract["api_base"] = a.api_base
    manifest = Path(out, "campaign.json")
    if manifest.exists():
        if json.loads(manifest.read_text()) != contract:
            raise SystemExit("Contrat de campagne différent. Utilisez un nouveau dossier.")
    elif Path(out, "results.jsonl").exists():
        raise SystemExit("Cette campagne historique n’a pas de manifeste. Utilisez un nouveau dossier.")
    else:
        staged = manifest.with_suffix(".tmp")
        staged.write_text(json.dumps(contract, sort_keys=True, indent=2) + "\n")
        staged.replace(manifest)
    wstatus = os.path.join(os.path.dirname(os.path.dirname(out)) if os.path.basename(os.path.dirname(out)) == ".work" else out, "status.log")
    wstatus = a.status_log or wstatus
    resf = os.path.join(out, "results.jsonl")
    prior = pricing.read_jsonl(Path(resf)) if os.path.exists(resf) else []
    done = {(r["task"], r["arm"]) for r in prior if not r.get("invalid")}
    attempts = Counter((r["task"], r["arm"]) for r in prior)
    env = clean_env(a.claude, a.effort, a.cache_ttl)
    api_env = {k: v for k, v in env.items() if not k.startswith("CLAUDE")}
    if "lean-api" in arms:
        api_env["ANTHROPIC_API_KEY"] = os.environ["ANTHROPIC_API_KEY"]
    costs = [guard_cost(r) for r in prior]
    cum = sum(cost for cost in costs if cost is not None)
    unknown_costs = sum(cost is None for cost in costs)
    if cum > a.max_cost:
        status("ABORT bench-local cumulative cost %.2f > cap %.2f" % (cum, a.max_cost), wstatus)
        do_report(a)
        return 4
    status("START bench-local %s tasks=%d model=%s timeout=%ds" % (os.path.basename(out), len(tasks), a.model, a.timeout), wstatus)
    for i, task in enumerate(tasks):
        prompt = Path(TASKS, task, "task.md").read_text().strip()
        mp = Path(TASKS, task, "meta.json")
        meta = json.loads(mp.read_text()) if mp.is_file() else {}
        t_timeout = meta.get("timeout", a.timeout)
        t_turns = meta.get("max_turns", a.max_turns)
        turns, actions = meta.get("turns", [prompt]), meta.get("runtimeActions", [])
        order = list(arms) if (i + a.offset) % 2 == 0 else list(reversed(arms))
        for arm in order:
            key = (task, arm)
            if arm in gaps[task] or key in done or attempts[key] >= 2:
                continue
            base = arm.split("+")[0]
            transport = TRANSPORT[base]
            parent = Path(out, "runs", task, arm)
            parent.mkdir(parents=True, exist_ok=True)
            rd = tempfile.mkdtemp(prefix="attempt-", dir=parent)
            work = os.path.join(scratch, task + "-" + arm, "work")
            subprocess.run(["bash", os.path.join(TASKS, task, "setup.sh"), work], check=True, capture_output=True)
            so, se = os.path.join(rd, "stdout.txt"), os.path.join(rd, "stderr.txt")
            if base == "lean-api":
                journal = os.path.join(rd, "journal.jsonl")
                cmd = [a.lean, "run", "--backend", "api", "--base-url", a.api_base, "--task", prompt,
                       "--workdir", work, "--model", a.model, "--max-turns", str(t_turns), "--max-tokens", "8192",
                       "--journal", journal, "--sandbox", "bwrap"] + arms[arm]
                if a.cache_ttl:
                    cmd += ["--cache-ttl", a.cache_ttl]
                rc, wall, to = run_proc(cmd, work, api_env, t_timeout, so, se)
                m = parse_lean(so, journal)
                if not os.path.isfile(journal):
                    m["invalid"] = "journal leanharness absent"
            elif arm in LEAN_OAUTH and len(turns) > 1:
                def lean_cmd(text, journal, extra):
                    c = [a.lean, "run", "--task", text, "--workdir", work, "--model", a.model, "--max-turns", str(t_turns),
                         "--journal", journal, "--sandbox", "bwrap"] + arms[arm] + extra
                    return c + (["--cache-ttl", a.cache_ttl] if a.cache_ttl else []) + (["--effort", a.effort] if a.effort else [])
                rc, wall, to, info, journals = play_lean(lean_cmd, turns, actions, work, env, t_timeout, rd,
                                                         os.path.join(os.path.dirname(work), "stop"))
                m = parse_lean(so, journals)
                m.update(info)
                if info["stops_fired"] < info["stops_planned"]:
                    m["invalid"] = "stop never fired"
            elif arm in LEAN_OAUTH:
                journal = os.path.join(rd, "journal.jsonl")
                if os.path.exists(journal):
                    os.remove(journal)
                cmd = [a.lean, "run", "--task", prompt, "--workdir", work, "--model", a.model, "--max-turns", str(t_turns),
                       "--journal", journal, "--sandbox", "bwrap"] + arms[arm]
                if a.cache_ttl:
                    cmd += ["--cache-ttl", a.cache_ttl]
                if a.effort:  # leanharness gives claude an allowlisted env: the variable never reaches it
                    cmd += ["--effort", a.effort]
                rc, wall, to = run_proc(cmd, work, env, t_timeout, so, se)
                m = parse_lean(so, journal)
            elif len(turns) > 1:
                model = ["--model", a.model, "--max-turns", str(t_turns)]
                rc, wall, to, info = play_native(lambda flags: [a.claude, "-p", "--input-format", "stream-json"] + flags
                                                 + model + NATIVE_FLAGS, turns, actions, work, env, t_timeout,
                                                 os.path.join(rd, "stream.jsonl"), se)
                m, _ = parse_native(os.path.join(rd, "stream.jsonl"), a.cache_ttl)
                m.update({k: v for k, v in info.items() if k != "session_id"})
                if info["stops_fired"] < info["stops_planned"]:
                    m["invalid"] = "stop never fired"
            else:
                cmd = [a.claude, "-p", prompt, "--model", a.model, "--max-turns", str(t_turns),
                       "--no-session-persistence"] + NATIVE_FLAGS
                rc, wall, to = run_proc(cmd, work, env, t_timeout, os.path.join(rd, "stream.jsonl"), se)
                m, _ = parse_native(os.path.join(rd, "stream.jsonl"), a.cache_ttl)
            traces = [os.path.join(rd, f) for f in os.listdir(rd) if f.startswith("journal") or f == "stream.jsonl"]
            if meta.get("pilot") and any(HIDDEN.search(Path(t_).read_text(errors="replace")) for t_ in traces):
                m["invalid"] = "hidden material named"
            final = os.path.join(rd, "final.txt")
            Path(final).write_text(m.get("final_text") or m.get("result_text") or "")
            ok, vtxt = verify(task, work, os.path.join(rd, "verify.txt"), final)
            with tarfile.open(os.path.join(rd, "work.tar.gz"), "w:gz") as tf:
                tf.add(work, arcname="work")
            shutil.rmtree(os.path.dirname(work), ignore_errors=True)
            cause = m.get("api_error") or m.get("result_text") or ""
            provider_error = pricing.api_failure(m.get("api_error")) or (m.get("is_error") and RATE.search(cause))
            if provider_error:
                m.setdefault("invalid", "panne fournisseur")
            row = {"task": task, "arm": arm, "transport": transport,
                   "replaces": next((r.get("attempt_dir") for r in reversed(prior)
                                     if (r["task"], r["arm"]) == key), None),
                   "attempt_dir": os.path.relpath(rd, out), "order": i, "pass": bool(ok and not m.get("invalid")), "rc": rc, "timed_out": to,
                   "wall_s": round(wall, 1), "verify": vtxt.splitlines()[-1] if vtxt else ""}
            row.update({k: v for k, v in m.items() if k not in ("result_text", "final_text")})
            row["result_text"] = m.get("result_text", "")
            with open(resf, "a") as f:
                f.write(json.dumps(row) + "\n")
            cost = guard_cost(row)
            if cost is None:
                unknown_costs += 1
            else:
                cum += cost
            status("DONE bench-local %s %s pass=%s cost=%s wall=%ss turns=%s tools=%s" % (task, arm, row["pass"], cost, row["wall_s"], row.get("turns"), row.get("tool_calls")), wstatus)
            if provider_error:
                status("ABORT bench-local provider failure", wstatus)
                do_report(a)
                return 3
            if cum > a.max_cost:
                status("ABORT bench-local cumulative cost %.2f > cap %.2f" % (cum, a.max_cost), wstatus)
                do_report(a)
                return 4
    do_report(a)
    status("DONE bench-local ALL known_cost=%.4f unpriced_attempts=%d" % (cum, unknown_costs), wstatus)
    return 0


def guard_cost(row):
    reported = row.get("cost_usd")
    return reported if reported is not None else row.get("catalog_cost_usd")


def f(x, nd=0):
    return "-" if x is None else (("%." + str(nd) + "f") % x)


def total(rows, field):
    values = [r.get(field) for r in rows]
    return sum(values) if values and all(value is not None for value in values) else None


def split_commands(script):
    """The commands of a bash script, cut on `&&`, `||`, `;`, `|` and newlines; quoted strings, comments, `$((...))`
    and heredoc bodies stay whole. A count of commands per call, not a parser: `$(a; b)` counts two."""
    parts, cur, heredocs, i, n = [], [], [], 0, len(script)

    def cut():
        text = "".join(cur).strip()
        if text:
            parts.append(text)
        cur.clear()

    while i < n:
        c = script[i]
        if c == "\\":
            if script[i + 1:i + 2] != "\n":  # a backslash-newline joins two lines
                cur.append(script[i:i + 2])
            i += 2
        elif c == "'":
            end = script.find("'", i + 1)
            end = n if end < 0 else end + 1
            cur.append(script[i:end]); i = end
        elif c == '"':
            end = i + 1
            while end < n and script[end] != '"':
                end += 2 if script[end] == "\\" else 1
            cur.append(script[i:end + 1]); i = end + 1
        elif script.startswith("$((", i):
            end = script.find("))", i)
            end = n if end < 0 else end + 2
            cur.append(script[i:end]); i = end
        elif c == "#" and (i == 0 or script[i - 1] in " \t\n;&|("):
            end = script.find("\n", i)
            i = n if end < 0 else end
        elif script.startswith("<<", i) and not script.startswith("<<<", i):
            m = re.compile(r"<<(-?)[ \t]*(?:'([^']*)'|\"([^\"]*)\"|([^\s;&|<>()]+))").match(script, i)
            if not m:
                cur.append("<<"); i += 2
                continue
            word = m.group(2) if m.group(2) is not None else m.group(3) if m.group(3) is not None else m.group(4)
            heredocs.append((word.replace("\\", ""), m.group(1) == "-"))
            cur.append(m.group(0)); i = m.end()
        elif script.startswith(("&&", "||"), i):
            cut(); i += 2
        elif c in ";|\n":
            cut(); i += 2 if script.startswith("|&", i) else 1
            if c == "\n":
                for word, tabs in heredocs:  # skip each body up to its delimiter line
                    while i < n:
                        end = script.find("\n", i)
                        end = n if end < 0 else end
                        line = script[i:end]
                        i = end + 1
                        if (line.lstrip("\t") if tabs else line) == word:
                            break
                heredocs.clear()
        else:
            cur.append(c); i += 1
    cut()
    return parts


def trace_metrics(out, row):
    """What the saved traces of an attempt say: bash calls and the commands they hold, and the prefix sent at turn 0
    (`system_bytes` + `tools_bytes` of the first `start` line; None on traces that lack them, as the native arm's)."""
    rd = Path(out, row.get("attempt_dir") or Path("runs", row["task"], row["arm"]))
    commands, prefix = [], None
    for journal in sorted(rd.glob("journal*.jsonl"), key=lambda p: (p.name != "journal.jsonl", p.name)):  # play order
        for d in pricing.read_jsonl(journal):
            if d.get("role") == "start" and prefix is None:
                sizes = d.get("system_bytes"), d.get("tools_bytes")
                prefix = sum(sizes) if None not in sizes else None
            if d.get("role") == "tool" and d.get("tool", "bash") == "bash" and isinstance(d.get("command"), str):
                commands.append(d["command"])
    stream, seen = rd / "stream.jsonl", set()
    for e in pricing.read_jsonl(stream) if stream.is_file() else []:
        for b in ((e.get("message") or {}).get("content") or []) if e.get("type") == "assistant" else []:
            if isinstance(b, dict) and b.get("type") == "tool_use" and b.get("name") == "Bash" \
                    and b.get("id") not in seen and isinstance((b.get("input") or {}).get("command"), str):
                seen.add(b.get("id")); commands.append(b["input"]["command"])
    return {"bash_calls": len(commands), "bash_commands": sum(len(split_commands(c)) for c in commands),
            "prefix_bytes": prefix}


def arm_metrics(measured, delivered):
    """Per arm: tokens per delivered task (all attempts' tokens), cache read share, commands per bash call, prefix."""
    tokens = [sum(r.get(k) or 0 for k in TOKEN_FIELDS) for r in measured if any(r.get(k) is not None for k in TOKEN_FIELDS)]
    read, write = total(measured, "cache_read_tokens"), total(measured, "cache_write_tokens")
    calls, commands = sum(r["bash_calls"] for r in measured), sum(r["bash_commands"] for r in measured)
    prefixes = sorted({r["prefix_bytes"] for r in measured if r["prefix_bytes"] is not None})
    return {"tokens_per_pass": sum(tokens) / delivered if tokens and delivered else None,
            "cache_read_share": read / (read + write) if read is not None and write is not None and read + write else None,
            "commands_per_call": commands / calls if calls else None,
            "prefix": "-" if not prefixes else str(prefixes[0]) if len(prefixes) == 1 else "%d à %d" % (prefixes[0], prefixes[-1])}


def do_report(a):
    out = Path(a.out).resolve()
    data, contract = out / "results.jsonl", out / "campaign.json"
    attempts = [dict(r, **trace_metrics(out, r)) for r in (pricing.read_jsonl(data) if data.is_file() else [])]
    manifest = json.loads(contract.read_text()) if contract.is_file() else {}
    names = list(manifest.get("arm_order") or dict.fromkeys(r["arm"] for r in attempts))
    labels = {arm: LABEL[arm.split("+")[0]] + arm.removeprefix(arm.split("+")[0]) for arm in names}
    arms = {transport: [arm for arm in names if TRANSPORT[arm.split("+")[0]] == transport]
            for transport in dict.fromkeys(TRANSPORT.values())}
    # A valid replacement supersedes the invalid measurement, while both attempts stay in expenses.
    valid = {(r["task"], r["arm"]): r for r in attempts if not r.get("invalid")}
    L = ["# Comparatif local", "",
         "Entrée non cachée, sortie, cache lu et cache écrit sont des catégories disjointes.",
         "Le coût catalogue estimé applique les mêmes prix USD / million de jetons à chaque bras.",
         "Le coût remonté par Claude Code correspond à son estimation sur le transport OAuth.", ""]
    for transport, group in arms.items():
        if not group:
            continue
        L += [f"## {transport}", "",
              "| tâche | bras | tentative | verdict | entrée | sortie | cache lu | cache écrit | catalogue $ | remonté $ | durée s | requêtes | outils |",
              "|---|---|---|---|---|---|---|---|---|---|---|---|---|"]
        seen = Counter()
        for r in sorted(attempts, key=lambda row: (row["task"], row["arm"])):
            if r["arm"] not in group:
                continue
            key = (r["task"], r["arm"])
            seen[key] += 1
            verdict = "OK" if r["pass"] else "ÉCHEC"
            if r.get("invalid"):
                verdict = f"INVALIDE ({r['invalid']})"
            elif r.get("timed_out"):
                verdict += " (timeout)" if not r["pass"] else " (après timeout)"
            n = str(seen[key]) + (" (remplacement)" if r.get("replaces") or seen[key] > 1 else "")
            values = [r["task"], labels[r["arm"]], n, verdict, *(f(r.get(k)) for k in TOKEN_FIELDS),
                      f(r.get("catalog_cost_usd"), 4), f(r.get("cost_usd"), 4), f(r.get("wall_s"), 1),
                      f(r.get("turns")), f(r.get("tool_calls"))]
            L.append("| " + " | ".join(values) + " |")
        for task, gaps in manifest.get("capability_gaps", {}).items():
            for arm, cause in gaps.items():
                if arm in group:
                    L.append(f"| {task} | {labels[arm]} | 0 | Indisponible ({cause}) |" + " - |" * 9)
        L += ["", "| bras | tentatives | invalides | valides | livrées | catalogue toutes tentatives $ | remonté toutes tentatives $ | catalogue / livraison $ |",
              "|---|---|---|---|---|---|---|---|"]
        for arm in group:
            measured = [r for r in attempts if r["arm"] == arm]
            judged = [r for (task, ar), r in valid.items() if ar == arm]
            delivered = sum(r["pass"] for r in judged)
            cost = total(measured, "catalog_cost_usd")
            L.append("| %s | %d | %d | %d | %d | %s | %s | %s |" % (
                labels[arm], len(measured), sum(bool(r.get("invalid")) for r in measured), len(judged), delivered,
                f(cost, 4), f(total(measured, "cost_usd"), 4),
                f(cost / delivered if cost is not None and delivered else None, 4)))
        L += ["", "Jetons par tâche livrée : les quatre catégories, toutes tentatives comprises. Part de cache lu : "
              "lu / (lu + écrit). Commandes par appel bash : découpe sur `&&`, `||`, `;`, `|` et fin de ligne, hors "
              "chaînes, commentaires et heredocs. Préfixe : prompt système et définitions d'outils du tour 0, en octets.", "",
              "| bras | jetons / livraison | part de cache lu | appels bash | commandes / appel | préfixe octets |",
              "|---|---|---|---|---|---|"]
        for arm in group:
            measured = [r for r in attempts if r["arm"] == arm]
            m = arm_metrics(measured, sum(r["pass"] for (task, ar), r in valid.items() if ar == arm))
            L.append("| %s | %s | %s | %d | %s | %s |" % (
                labels[arm], f(m["tokens_per_pass"]), f(m["cache_read_share"], 3), sum(r["bash_calls"] for r in measured),
                f(m["commands_per_call"], 2), m["prefix"]))
        if len(group) < 2:
            continue
        baseline = group[0]
        L += ["", f"Comparaisons appariées avec {labels[baseline]}. Les mesures de coût et de durée portent sur les tâches réussies par les deux bras.", "",
              "| bras | tâches avec 2 essais valides | réussites référence / bras | réussites communes | catalogue référence / bras $ | remonté référence / bras $ | durée référence / bras s |",
              "|---|---|---|---|---|---|---|"]
        for arm in group[1:]:
            pairs = [(r, valid[(task, arm)]) for (task, ar), r in valid.items()
                     if ar == baseline and (task, arm) in valid]
            wins = [(left, right) for left, right in pairs if left["pass"] and right["pass"]]
            ref, measured = (list(part) for part in zip(*wins)) if wins else ([], [])
            L.append("| %s | %d | %d / %d | %d | %s / %s | %s / %s | %s / %s |" % (
                labels[arm], len(pairs), sum(left["pass"] for left, _ in pairs), sum(right["pass"] for _, right in pairs),
                len(wins), f(total(ref, "catalog_cost_usd"), 4), f(total(measured, "catalog_cost_usd"), 4),
                f(total(ref, "cost_usd"), 4), f(total(measured, "cost_usd"), 4),
                f(total(ref, "wall_s"), 1), f(total(measured, "wall_s"), 1)))
        L.append("")
    if any(arm.startswith("lean-api+") for arm in names):
        factorial_report(L, valid)
    (out / "rapport.md").write_text("\n".join(L) + "\n")
    print("\n".join(L))


def factorial_report(lines, valid):
    lines += ["## Effets par facteur", "",
              "Chaque paire garde la tâche et les trois autres réglages identiques.",
              "Les écarts moyens avec le facteur activé portent sur les réussites communes.", "",
              "| facteur | paires valides | réussites inactif / actif | réussites communes | écart catalogue $ | écart durée s |",
              "|---|---|---|---|---|---|"]
    for axis in FACTORS:
        pairs = []
        for (task, arm), row in valid.items():
            base, *enabled = arm.split("+")
            if base != "lean-api" or axis not in enabled:
                continue
            off = "+".join([base] + [other for other in enabled if other != axis])
            if (task, off) in valid:
                pairs.append((valid[(task, off)], row))
        if not pairs:
            continue
        wins = [(off, on) for off, on in pairs if off["pass"] and on["pass"]]
        def delta(field):
            if not wins or any(off.get(field) is None or on.get(field) is None for off, on in wins):
                return None
            return sum(on[field] - off[field] for off, on in wins) / len(wins)
        lines.append("| %s | %d | %d / %d | %d | %s | %s |" % (
            axis, len(pairs), sum(off["pass"] for off, _ in pairs), sum(on["pass"] for _, on in pairs),
            len(wins), f(delta("catalog_cost_usd"), 4), f(delta("wall_s"), 1)))
    lines.append("")


def do_rejudge(a):
    out = Path(a.out).resolve()
    with (out / ".campaign.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return rejudge(a, out)


def rejudge(a, out):
    """Re-run verify.sh on the saved final workdirs (after a verifier fix); marks changed rows."""
    resf = out / "results.jsonl"
    rows = pricing.read_jsonl(resf)
    tasks = a.tasks.split(",") if a.tasks else None
    for r in rows:
        if tasks and r["task"] not in tasks:
            continue
        rd = os.path.join(out, r.get("attempt_dir") or os.path.join("runs", r["task"], r["arm"]))
        tmp = tempfile.mkdtemp(prefix="lhrejudge-")
        with tarfile.open(os.path.join(rd, "work.tar.gz")) as tf:
            tf.extractall(tmp)
        ok, txt = verify(r["task"], os.path.join(tmp, "work"), os.path.join(rd, "verify-rejudged.txt"), os.path.join(rd, "final.txt") if os.path.exists(os.path.join(rd, "final.txt")) else None)
        shutil.rmtree(tmp, ignore_errors=True)
        ok = ok and not r.get("invalid")
        if ok != r["pass"]:
            r["pass_original"] = r["pass"]; r["pass"] = ok; r["rejudged"] = True
            r["verify"] = txt.splitlines()[-1] if txt else ""
            print("rejudged %s %s -> %s" % (r["task"], r["arm"], ok))
    staged = resf.with_suffix(".tmp")
    staged.write_text("".join(json.dumps(r) + "\n" for r in rows))
    staged.replace(resf)
    do_report(a)


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["run", "report", "rejudge"])
    ap.add_argument("--out", required=True)
    ap.add_argument("--tasks")
    ap.add_argument("--model", default="claude-opus-5-5")
    ap.add_argument("--timeout", type=int, default=900)
    ap.add_argument("--max-turns", type=int, default=40)
    ap.add_argument("--max-cost", type=float, default=25.0)
    ap.add_argument("--lean", type=os.path.abspath, default=os.path.join(REPO, "target", "release", "leanharness"))
    ap.add_argument("--claude", type=os.path.abspath, default=os.path.expanduser("~/.local/bin/claude"))
    ap.add_argument("--status-log")
    ap.add_argument("--effort", help="low|medium|high|...: CLAUDE_CODE_EFFORT_LEVEL for both arms")
    ap.add_argument("--cache-ttl", choices=["5m", "1h"], help="same prompt-cache TTL for both arms (default: each arm's own)")
    ap.add_argument("--arms", default="lean,native", help="lean,lean-nomedia,lean-nobg,native,lean-api")
    ap.add_argument("--api-base", default="https://api.anthropic.com", help="endpoint commun des bras Anthropic Messages")
    ap.add_argument("--factorial", metavar="AXES", help="axes à croiser sur lean-api : meter,context,cache,prompt")
    ap.add_argument("--offset", type=int, default=0, help="shift the alternation of the arm order (1 for a second pass)")
    a = ap.parse_args()
    sys.exit(do_run(a) if a.cmd == "run" else (do_rejudge(a) or 0) if a.cmd == "rejudge" else (do_report(a) or 0))
