#!/usr/bin/env python3
"""Sets the five pilot cases (t24-t28) played by run.py next to the five arms of the orcharness-kernel pilot campaign.

usage: compare_pilot.py CAMPAIGN.json [RUNDIR...] [--md OUT.md]
CAMPAIGN.json: results of a pilot campaign (orcharness-kernel's `tools/bench/pilot/results/<date>-pilot.json`).
RUNDIR: `--out` folders of run.py (one repetition each); without them, the orcharness-bash and local claude -p columns
show "not played". Per case and per arm: success, mean and total cost, duration, tool calls, tokens (uncached
input, cache read, cache written, output) on average, Stops fired and max delay. An invalid run counts as not successful.
"""
import json, os, sys

HERE = os.path.dirname(os.path.abspath(__file__))
CASES = ["multifile", "tool-heavy", "long-context", "stop-continue", "resume-restart"]
STOP_CASES = ("stop-continue", "resume-restart")
LOCAL = [("lean", "orcharness-bash (local)"), ("native", "claude -p (local)")]
PILOT = ["claude-native", "claude-harness", "codex-native", "codex-harness", "pi"]
NOTES = [
    "Models: the claude-* arms and the local arms play Opus 5.5; codex-* and pi play gpt-6.2-sol. Compare "
    "codex-* and pi only with each other.",
    "Cache: orcharness-bash writes its cache for 5 min by default (`--cache-ttl`), local `claude -p` keeps Claude Code's "
    "default lifetime unless `run.py --cache-ttl`; in the pilot, claude-harness writes for 5 min and "
    "claude-native keeps the default. The cost of the same task changes with the write lifetime and the state of the cache.",
    "Cost: locally, the one Claude Code reports (`total_cost_usd`, share of each turn); in the pilot, an "
    "API equivalent recomputed from the tokens with orcharness-kernel's price table, an unknown cost counted at its "
    "upper bound (`chargedUsd`, marked \"at most\"). The two sources are not identical.",
    "Stop: locally, `claude -p` receives the interruption as soon as the `tool_use` block of its second tool is read (delay "
    "measured after reading the event, as for Pi); orcharness-bash receives its Stop file at the journal check "
    "following its `tool_start` line (every 20 ms, like the arms of the pilot bench), stops the running bash "
    "command and journals the delay between the creation of the file and the interruption. A Stop that arrives after the end of "
    "the counted tool is late (\"of which k late\"), not a failure.",
    "Restart: locally, orcharness-bash and `claude -p` both resume Claude Code's own session "
    "(`--resume`, transcript kept by Claude Code); in the pilot, the arms of the orcharness-kernel bench reopen "
    "an engine that starts again from a recap of the journal (`runtime.context` off) or resumes its native session, and Pi "
    "reopens its own (`--continue`). The resumptions are not identical.",
    "Tool calls: counted at their start everywhere (`tool_use` blocks of `claude -p`, `bash` calls of orcharness-bash, "
    "the pilot's `startedActions`); a Claude Code tool does not have the same grain as a `bash` or `run_code` call.",
]


def mean(xs):
    xs = [x for x in xs if x is not None]
    return sum(xs) / len(xs) if xs else None


def fmt(x, nd=0):
    return "-" if x is None else ("%." + str(nd) + "f") % x


def load_pilot(path):
    rows = {}
    for r in json.load(open(path))["results"]:
        x = r.get("run") or {}
        rows.setdefault((r["case"], r["arm"]), []).append(dict(
            invalid=bool(x.get("invalid")), ok=r.get("outcome") == "passed" and not x.get("invalid"), cost=r.get("chargedUsd", r.get("costUsd")),
            sec=x.get("seconds"), tools=x.get("actions"), tin=x.get("uncachedInputTokens"), cr=x.get("cachedTokens"),
            cw=(x.get("cacheWriteTokens") or 0) + (x.get("cacheWriteLongTokens") or 0), tout=x.get("outputTokens"),
            stops=x.get("stoppedTurns"), lag=x.get("stopLagMs"), late=x.get("lateStops"), bound=r.get("costUsd") is None))
    return rows


def load_local(dirs):
    task_case = {}
    for t in os.listdir(os.path.join(HERE, "tasks")):
        mp = os.path.join(HERE, "tasks", t, "meta.json")
        if os.path.exists(mp) and json.load(open(mp)).get("pilot"):
            task_case[t] = json.load(open(mp))["pilot"]
    rows = {}
    for d in dirs:
        for l in open(os.path.join(d, "results.jsonl")):
            r = json.loads(l)
            if r["task"] in task_case:
                rows.setdefault((task_case[r["task"]], r["arm"]), []).append(dict(
                    invalid=bool(r.get("invalid")), ok=bool(r["pass"]), cost=r.get("cost_usd"), sec=r.get("wall_s"), tools=r.get("tool_calls"),
                    tin=r.get("input_tokens"), cr=r.get("cache_read_tokens"), cw=r.get("cache_write_tokens"),
                    tout=r.get("output_tokens"), stops=r.get("stops_fired"), lag=r.get("stop_lag_ms"),
                    late=r.get("late_stops"), bound=False))
    return rows


def line(case, label, rs):
    if not rs:
        return "| %s | %s | not played |%s" % (case, label, " - |" * 10)
    n, ok = len(rs), sum(r["ok"] for r in rs)
    valid = [r for r in rs if not r["invalid"]]
    M = lambda k: mean([r[k] for r in valid])
    costs = [r["cost"] for r in rs]
    late = sum(r["late"] or 0 for r in rs)
    stop = "-" if case not in STOP_CASES else "%d/%d" % (sum(1 for r in rs if r["stops"]), n) + (
        ", of which %d late" % late if late else "")
    lag = max([r["lag"] for r in rs if r["lag"] is not None], default=None)
    bound = " (at most)" if any(r["bound"] for r in rs) else ""
    return "| %s | %s | %d/%d delivered, %d/%d judged | %s%s | %s | %s | %s | %s | %s | %s | %s | %s | %s |" % (
        case, label, ok, n, ok, len(valid), fmt(M("cost"), 3), bound,
        fmt(sum(costs), 2) if all(c is not None for c in costs) else "-", fmt(M("sec"), 1),
        fmt(M("tools"), 1), fmt(M("tin")), fmt(M("cr")), fmt(M("cw")), fmt(M("tout")), stop, fmt(lag))


def main(argv):
    md = None
    if "--md" in argv:
        md = argv[argv.index("--md") + 1]
        del argv[argv.index("--md"):argv.index("--md") + 2]
    if not argv:
        sys.exit(__doc__)
    pilot, local = load_pilot(argv[0]), load_local(argv[1:])
    L = ["# Pilot: orcharness-bash and claude -p (local) against the five orcharness-kernel arms", "",
         "Campaign: %s; local repetitions: %d" % (os.path.basename(argv[0]), len(argv[1:])), "",
         "| case | arm | success | mean cost $ | total cost $ | mean duration s | mean tools | uncached input | "
         "cache read | cache written | output | Stops fired | max delay ms |",
         "|---|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for case in CASES:
        for arm, label in LOCAL:
            L.append(line(case, label, local.get((case, arm))))
        for arm in PILOT:
            L.append(line(case, arm, pilot.get((case, arm))))
    L += ["", "## What is not comparable", ""] + ["- " + n for n in NOTES]
    text = "\n".join(L) + "\n"
    if md:
        open(md, "w").write(text)
    print(text, end="")


if __name__ == "__main__":
    main(sys.argv[1:])
