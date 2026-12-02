#!/usr/bin/env python3
"""Local comparison (no Harbor, no Docker): leanharness vs `claude -p` alone.

usage: run.py [run|report] --out DIR [--tasks t01,t02] [--model M] [--timeout S] [--max-turns N]
Idempotent: a (task, arm) already in DIR/results.jsonl is not replayed.
Never prints or stores a credential: Claude's own login (~/.claude) is used by `claude`
and the CLAUDE_CODE_OAUTH_TOKEN / ANTHROPIC_* variables are removed from the environment.
"""
import argparse, json, os, re, shutil, signal, subprocess, sys, tarfile, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
TASKS = os.path.join(HERE, "tasks")
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
RATE = re.compile(r"rate.?limit|usage limit|quota|overloaded|\b429\b", re.I)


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


def parse_native(path):
    m = {"tool_calls": 0, "tool_errors": 0}
    seen = set()
    res = None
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
    if res:
        u = res.get("usage") or {}
        m.update(input_tokens=u.get("input_tokens"), output_tokens=u.get("output_tokens"),
                 cache_read_tokens=u.get("cache_read_input_tokens"), cache_write_tokens=u.get("cache_creation_input_tokens"),
                 cost_usd=res.get("total_cost_usd"), turns=res.get("num_turns"), is_error=res.get("is_error"),
                 stop=res.get("subtype"), result_text=str(res.get("result") or "")[:300], final_text=str(res.get("result") or ""))
    return m, res


def parse_lean(stdout_path, journal_path):
    m = {}
    try:
        last = [l for l in open(stdout_path, encoding="utf-8", errors="replace").read().splitlines() if l.strip()][-1]
        s = json.loads(last)
        m.update(input_tokens=s.get("input_tokens"), output_tokens=s.get("output_tokens"),
                 cache_read_tokens=s.get("cache_read_tokens"), cache_write_tokens=s.get("cache_write_tokens"),
                 turns=s.get("turns"), tool_calls=s.get("tool_calls"), tool_errors=s.get("tool_errors"), stop=s.get("stop"))
    except Exception:
        pass
    try:
        for l in open(journal_path, encoding="utf-8", errors="replace"):
            d = json.loads(l)
            if d.get("role") == "start":
                m["model"] = d.get("model"); m["claude_version"] = d.get("claude_code_version")
            if d.get("role") == "result":
                m["cost_usd"] = d.get("total_cost_usd"); m["is_error"] = d.get("is_error")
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
            d = json.loads(l); done.add((d["task"], d["arm"]))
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
        for arm in (["lean", "native"] if (i + a.offset) % 2 == 0 else ["native", "lean"]):
            if arm not in a.arms.split(",") or (task, arm) in done:
                continue
            rd = os.path.join(out, "runs", task, arm); os.makedirs(rd, exist_ok=True)
            work = os.path.join(scratch, task + "-" + arm, "work")
            subprocess.run(["bash", os.path.join(TASKS, task, "setup.sh"), work], check=True, capture_output=True)
            so, se = os.path.join(rd, "stdout.txt"), os.path.join(rd, "stderr.txt")
            if arm == "lean":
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
            else:
                cmd = [a.claude, "-p", prompt, "--output-format", "stream-json", "--verbose", "--model", a.model,
                       "--max-turns", str(t_turns), "--no-session-persistence", "--disable-slash-commands",
                       "--strict-mcp-config", "--setting-sources=", "--safe-mode", "--no-chrome",
                       "--permission-mode", "acceptEdits",
                       "--allowedTools", "Bash", "Read", "Edit", "Write", "Glob", "Grep", "NotebookEdit", "TodoWrite",
                       "--disallowedTools", "WebSearch", "WebFetch"]
                rc, wall, to = run_proc(cmd, work, env, t_timeout, os.path.join(rd, "stream.jsonl"), se)
                m, _ = parse_native(os.path.join(rd, "stream.jsonl"))
            final = os.path.join(rd, "final.txt")
            open(final, "w").write(m.get("final_text") or m.get("result_text") or "")
            ok, vtxt = verify(task, work, os.path.join(rd, "verify.txt"), final)
            with tarfile.open(os.path.join(rd, "work.tar.gz"), "w:gz") as tf:
                tf.add(work, arcname="work")
            shutil.rmtree(os.path.dirname(work), ignore_errors=True)
            row = {"task": task, "arm": arm, "order": i, "pass": ok, "rc": rc, "timed_out": to, "wall_s": round(wall, 1),
                   "verify": vtxt.splitlines()[-1] if vtxt else ""}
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
            r["task"], "leanharness" if r["arm"] == "lean" else "claude -p", "OK" if r["pass"] else "ECHEC" + (" (timeout)" if r.get("timed_out") else ""),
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
