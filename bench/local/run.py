#!/usr/bin/env python3
"""Local comparison (no Harbor, no Docker): leanharness vs `claude -p` alone.

usage: run.py [run|report] --out DIR [--tasks t01,t02] [--model M] [--timeout S] [--max-turns N]
Idempotent: a (task, arm) already in DIR/results.jsonl is not replayed.
Never prints or stores a credential: Claude's own login (~/.claude) is used by `claude`
and the CLAUDE_CODE_OAUTH_TOKEN / ANTHROPIC_* variables are removed from the environment.
"""
import argparse, json, os, queue, re, shutil, signal, subprocess, sys, tarfile, tempfile, threading, time, uuid

HERE = os.path.dirname(os.path.abspath(__file__))
TASKS = os.path.join(HERE, "tasks")
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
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
        threading.Thread(target=lambda: ([q.put(l) for l in p.stdout], p.stdout.close(), q.put(None)), daemon=True).start()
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
                send(proc, {"type": "user", "session_id": "", "parent_tool_use_id": None,
                            "message": {"role": "user", "content": [{"type": "text", "text": text}]}})
                deadline, tools, fired, counted = time.time() + timeout, [], False, None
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
                roles = [json.loads(l).get("role") for l in open(journal, errors="replace") if l.strip()] \
                    if os.path.exists(journal) else []
                if roles.count("tool_start") >= stop_n:
                    open(stop_file, "w").close()
                    created = True
                    info["late_stops"] += int(roles.count("tool") >= stop_n)
            rc = p.returncode
            lines = [json.loads(l) for l in open(journal, errors="replace") if l.strip()] if os.path.exists(journal) else []
            stops = [l for l in lines if l.get("role") == "stop"]
            if k == 0 and stops:
                info["stops_fired"] = 1
                info["stop_lag_ms"] = stops[0].get("lag_ms")
            if os.path.exists(stop_file):
                os.remove(stop_file)  # never consumed: the turn ended first
            if timed_out or (k == 0 and stop_n is not None and not info["stops_fired"]):
                break
    return rc, time.time() - t0, timed_out, info, journals


def parse_native(path):
    m = {"tool_calls": 0, "tool_errors": 0}
    seen = set()
    res = None
    results = []
    try:
        lines = open(path, encoding="utf-8", errors="replace").read().splitlines()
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
            for b in (e.get("message") or {}).get("content") or []:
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
    return m, res


def parse_lean(stdout_path, journal_paths):
    """One summary line per leanharness process on stdout (summed); the journals in order. A result's
    total_cost_usd is Claude Code's running total of the session, which a resumed session carries on."""
    m = {}
    try:
        sums = [json.loads(l) for l in open(stdout_path, encoding="utf-8", errors="replace").read().splitlines() if l.strip()]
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
    except Exception:
        pass
    before = None
    for journal_path in [journal_paths] if isinstance(journal_paths, str) else journal_paths:
        try:
            for l in open(journal_path, encoding="utf-8", errors="replace"):
                d = json.loads(l)
                if d.get("role") == "start":
                    m["model"] = d.get("model"); m["claude_version"] = d.get("claude_code_version")
                if d.get("role") == "result":
                    total = d.get("total_cost_usd")
                    if total is not None:
                        share = total - before if before is not None and total >= before else total
                        m["cost_usd"] = (m.get("cost_usd") or 0) + share; before = total
                    m["is_error"] = d.get("is_error")
                    m["result_text"] = str(d.get("text") or "")[:300]
                    m["final_text"] = str(d.get("text") or "")
        except Exception:
            pass
    return m


def verify(task, work, out_txt, final_txt=None):
    env = dict(os.environ)
    if final_txt:
        env["LH_FINAL_TEXT"] = final_txt  # final answer of the agent, for read-only tasks (t20)
    r = subprocess.run(["bash", os.path.join(TASKS, task, "verify.sh"), work], capture_output=True, text=True, timeout=600, env=env)
    txt = (r.stdout + r.stderr).strip()
    open(out_txt, "w").write(txt + "\n")
    return r.returncode == 0 and txt.splitlines()[-1:] == ["PASS"], txt[-200:]


def status(line, work_status):
    with open(work_status, "a") as f:
        f.write(line + "\n")
    print(line, flush=True)


def do_run(a):
    out = os.path.abspath(a.out); os.makedirs(out, exist_ok=True)
    wstatus = os.path.join(os.path.dirname(os.path.dirname(out)) if os.path.basename(os.path.dirname(out)) == ".work" else out, "status.log")
    wstatus = a.status_log or wstatus
    resf = os.path.join(out, "results.jsonl")
    done = set()
    if os.path.exists(resf):
        for l in open(resf):
            d = json.loads(l)
            if not d.get("invalid"):  # an invalid run is played again by the next `run`, as the pilot does once
                done.add((d["task"], d["arm"]))
    tasks = a.tasks.split(",") if a.tasks else sorted(d for d in os.listdir(TASKS) if re.match(r"t\d\d-", d))
    env = clean_env(a.claude, a.effort, a.cache_ttl)
    scratch = tempfile.mkdtemp(prefix="lhbench-")
    cum = sum(json.loads(l).get("cost_usd") or 0 for l in open(resf)) if os.path.exists(resf) else 0.0
    status("START bench-local %s tasks=%d model=%s timeout=%ds" % (os.path.basename(out), len(tasks), a.model, a.timeout), wstatus)
    for i, task in enumerate(tasks):
        prompt = open(os.path.join(TASKS, task, "task.md")).read().strip()
        mp = os.path.join(TASKS, task, "meta.json")
        meta = json.load(open(mp)) if os.path.exists(mp) else {}
        t_timeout = meta.get("timeout", a.timeout)
        t_turns = meta.get("max_turns", a.max_turns)
        turns, actions = meta.get("turns", [prompt]), meta.get("runtimeActions", [])
        for arm in (["lean", "native"] if (i + a.offset) % 2 == 0 else ["native", "lean"]):
            if arm not in a.arms.split(",") or (task, arm) in done:
                continue
            rd = os.path.join(out, "runs", task, arm); os.makedirs(rd, exist_ok=True)
            work = os.path.join(scratch, task + "-" + arm, "work")
            subprocess.run(["bash", os.path.join(TASKS, task, "setup.sh"), work], check=True, capture_output=True)
            so, se = os.path.join(rd, "stdout.txt"), os.path.join(rd, "stderr.txt")
            if arm == "lean" and len(turns) > 1:
                def lean_cmd(text, journal, extra):
                    c = [a.lean, "run", "--task", text, "--workdir", work, "--model", a.model, "--max-turns", str(t_turns),
                         "--journal", journal, "--sandbox", "bwrap"] + extra
                    return c + (["--cache-ttl", a.cache_ttl] if a.cache_ttl else []) + (["--effort", a.effort] if a.effort else [])
                rc, wall, to, info, journals = play_lean(lean_cmd, turns, actions, work, env, t_timeout, rd,
                                                         os.path.join(os.path.dirname(work), "stop"))
                m = parse_lean(so, journals)
                m.update(info)
                if info["stops_fired"] < info["stops_planned"]:
                    m["invalid"] = "stop never fired"
            elif arm == "lean":
                journal = os.path.join(rd, "journal.jsonl")
                if os.path.exists(journal):
                    os.remove(journal)
                cmd = [a.lean, "run", "--task", prompt, "--workdir", work, "--model", a.model, "--max-turns", str(t_turns),
                       "--journal", journal, "--sandbox", "bwrap"]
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
                m, _ = parse_native(os.path.join(rd, "stream.jsonl"))
                m.update({k: v for k, v in info.items() if k != "session_id"})
                if info["stops_fired"] < info["stops_planned"]:
                    m["invalid"] = "stop never fired"
            else:
                cmd = [a.claude, "-p", prompt, "--model", a.model, "--max-turns", str(t_turns),
                       "--no-session-persistence"] + NATIVE_FLAGS
                rc, wall, to = run_proc(cmd, work, env, t_timeout, os.path.join(rd, "stream.jsonl"), se)
                m, _ = parse_native(os.path.join(rd, "stream.jsonl"))
            traces = [os.path.join(rd, f) for f in os.listdir(rd) if f.startswith("journal") or f == "stream.jsonl"]
            if meta.get("pilot") and any(HIDDEN.search(open(t_, errors="replace").read()) for t_ in traces):
                m["invalid"] = "hidden material named"
            final = os.path.join(rd, "final.txt")
            open(final, "w").write(m.get("final_text") or m.get("result_text") or "")
            ok, vtxt = verify(task, work, os.path.join(rd, "verify.txt"), final)
            with tarfile.open(os.path.join(rd, "work.tar.gz"), "w:gz") as tf:
                tf.add(work, arcname="work")
            shutil.rmtree(os.path.dirname(work), ignore_errors=True)
            row = {"task": task, "arm": arm, "order": i, "pass": ok and not m.get("invalid"), "rc": rc, "timed_out": to,
                   "wall_s": round(wall, 1), "verify": vtxt.splitlines()[-1] if vtxt else ""}
            row.update({k: v for k, v in m.items() if k not in ("result_text", "final_text")})
            row["result_text"] = m.get("result_text", "")
            with open(resf, "a") as f:
                f.write(json.dumps(row) + "\n")
            cum += row.get("cost_usd") or 0
            status("DONE bench-local %s %s pass=%s cost=%s wall=%ss turns=%s tools=%s" % (task, arm, ok, row.get("cost_usd"), row["wall_s"], row.get("turns"), row.get("tool_calls")), wstatus)
            if row.get("is_error") and RATE.search(row.get("result_text") or ""):
                status("ABORT bench-local rate/usage limit suspected: " + (row.get("result_text") or "")[:120], wstatus)
                return 3
            if cum > a.max_cost:
                status("ABORT bench-local cumulative cost %.2f > cap %.2f" % (cum, a.max_cost), wstatus)
                return 4
    shutil.rmtree(scratch, ignore_errors=True)
    do_report(a)
    status("DONE bench-local ALL cost=%.2f" % cum, wstatus)
    return 0


def med(xs):
    xs = sorted(x for x in xs if x is not None)
    return xs[len(xs) // 2] if len(xs) % 2 else (xs[len(xs) // 2 - 1] + xs[len(xs) // 2]) / 2 if xs else None


def f(x, nd=0):
    return "-" if x is None else (("%." + str(nd) + "f") % x)


def do_report(a):
    out = os.path.abspath(a.out)
    rows = [json.loads(l) for l in open(os.path.join(out, "results.jsonl"))]
    L = ["# Comparatif local : leanharness vs claude -p seul", "",
         "Modèle : %s ; versions de Claude Code : %s" % (", ".join(sorted({str(r.get('model')) for r in rows})),
                                                         ", ".join(sorted({str(r.get('claude_version')) for r in rows}))), "",
         "| tâche | bras | réussite | entrée | sortie | cache lu | cache écrit | coût $ | durée s | tours | outils |", "|---|---|---|---|---|---|---|---|---|---|---|"]
    for r in sorted(rows, key=lambda r: (r["task"], r["arm"])):
        L.append("| %s | %s | %s | %s | %s | %s | %s | %s | %s | %s | %s |" % (
            r["task"], "leanharness" if r["arm"] == "lean" else "claude -p",
            "OK" if r["pass"] else ("INVALIDE (%s)" % r["invalid"]) if r.get("invalid") else "ECHEC" + (" (timeout)" if r.get("timed_out") else ""),
            r.get("input_tokens", "-"), r.get("output_tokens", "-"), r.get("cache_read_tokens", "-"), r.get("cache_write_tokens", "-"),
            f(r.get("cost_usd"), 4), f(r.get("wall_s"), 1), r.get("turns", "-"), r.get("tool_calls", "-")))
    L += ["", "## Totaux et moyennes", "", "| bras | tâches | réussies | entrée | sortie | cache lu | cache écrit | coût total $ | durée totale s | tours moy. | outils moy. | coût / réussite $ |", "|---|---|---|---|---|---|---|---|---|---|---|---|"]
    agg = {}
    for arm in ("lean", "native"):
        rs = [r for r in rows if r["arm"] == arm]
        if not rs:
            continue
        n = len(rs); ok = sum(1 for r in rs if r["pass"])
        S = lambda k: sum((r.get(k) or 0) for r in rs)
        agg[arm] = dict(n=n, ok=ok, i=S("input_tokens"), o=S("output_tokens"), cr=S("cache_read_tokens"), cw=S("cache_write_tokens"),
                        cost=S("cost_usd"), wall=S("wall_s"), turns=S("turns") / n, tools=S("tool_calls") / n)
        g = agg[arm]
        L.append("| %s | %d | %d/%d | %d | %d | %d | %d | %.4f | %.1f | %.1f | %.1f | %s |" % (
            "leanharness" if arm == "lean" else "claude -p", n, ok, n, g["i"], g["o"], g["cr"], g["cw"], g["cost"], g["wall"], g["turns"], g["tools"],
            f(g["cost"] / ok, 4) if ok else "-"))
    both = {t for t in {r["task"] for r in rows} if all(any(x["task"] == t and x["arm"] == ar and x["pass"] for x in rows) for ar in ("lean", "native"))}
    L += ["", "Tâches réussies par les deux bras : %d (%s)" % (len(both), ", ".join(sorted(both)) or "-")]
    if both and len(agg) == 2:
        sub = {ar: [r for r in rows if r["arm"] == ar and r["task"] in both] for ar in ("lean", "native")}
        T = lambda ar, k: sum((r.get(k) or 0) for r in sub[ar])
        L += ["", "Sur ces tâches communes (comparaison à réussite égale) :", "", "| bras | entrée+sortie+cache écrit | coût $ | durée s |", "|---|---|---|---|"]
        for ar in ("lean", "native"):
            L.append("| %s | %d | %.4f | %.1f |" % ("leanharness" if ar == "lean" else "claude -p",
                                                   T(ar, "input_tokens") + T(ar, "output_tokens") + T(ar, "cache_write_tokens"), T(ar, "cost_usd"), T(ar, "wall_s")))
    if len(agg) == 2:
        l, n_ = agg["lean"], agg["native"]
        def w(a_, b_, lower=True):
            return "égalité" if a_ == b_ else ("leanharness" if (a_ < b_) == lower else "claude -p")
        L += ["", "## Vainqueur", "",
              "- réussite : %s (%d/%d contre %d/%d)" % (w(l["ok"], n_["ok"], False), l["ok"], l["n"], n_["ok"], n_["n"]),
              "- tokens (entrée + sortie + cache écrit) : %s" % w(l["i"] + l["o"] + l["cw"], n_["i"] + n_["o"] + n_["cw"]),
              "- coût : %s (%.4f $ contre %.4f $)" % (w(l["cost"], n_["cost"]), l["cost"], n_["cost"]),
              "- durée : %s (%.0f s contre %.0f s)" % (w(l["wall"], n_["wall"]), l["wall"], n_["wall"])]
    open(os.path.join(out, "rapport.md"), "w").write("\n".join(L) + "\n")
    print("\n".join(L))


def do_rejudge(a):
    """Re-run verify.sh on the saved final workdirs (after a verifier fix); marks changed rows."""
    out = os.path.abspath(a.out)
    resf = os.path.join(out, "results.jsonl")
    rows = [json.loads(l) for l in open(resf)]
    tasks = a.tasks.split(",") if a.tasks else None
    for r in rows:
        if tasks and r["task"] not in tasks:
            continue
        rd = os.path.join(out, "runs", r["task"], r["arm"])
        tmp = tempfile.mkdtemp(prefix="lhrejudge-")
        with tarfile.open(os.path.join(rd, "work.tar.gz")) as tf:
            tf.extractall(tmp)
        ok, txt = verify(r["task"], os.path.join(tmp, "work"), os.path.join(rd, "verify-rejudged.txt"), os.path.join(rd, "final.txt") if os.path.exists(os.path.join(rd, "final.txt")) else None)
        shutil.rmtree(tmp, ignore_errors=True)
        if ok != r["pass"]:
            r["pass_original"] = r["pass"]; r["pass"] = ok; r["rejudged"] = True
            r["verify"] = txt.splitlines()[-1] if txt else ""
            print("rejudged %s %s -> %s" % (r["task"], r["arm"], ok))
    with open(resf, "w") as f:
        for r in rows:
            f.write(json.dumps(r) + "\n")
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
    ap.add_argument("--lean", default=os.path.join(REPO, "target", "release", "leanharness"))
    ap.add_argument("--claude", default=os.path.expanduser("~/.local/bin/claude"))
    ap.add_argument("--status-log")
    ap.add_argument("--effort", help="low|medium|high|...: CLAUDE_CODE_EFFORT_LEVEL for both arms")
    ap.add_argument("--cache-ttl", choices=["5m", "1h"], help="same prompt-cache TTL for both arms (default: each arm's own)")
    ap.add_argument("--arms", default="lean,native", help="subset of arms to run")
    ap.add_argument("--offset", type=int, default=0, help="shift the alternation of the arm order (1 for a second pass)")
    a = ap.parse_args()
    sys.exit(do_run(a) if a.cmd == "run" else (do_rejudge(a) or 0) if a.cmd == "rejudge" else (do_report(a) or 0))
