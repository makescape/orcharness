#!/usr/bin/env python3
"""Aggregates orcharness-bash, claude -p and orcharness-kernel sdk-only (2 repetitions) for the t10-t23 batch."""
import json, collections, os, sys, glob, subprocess

MAP = {
    "bug": "t10-tc-bug", "ventes": "t11-tc-ventes", "inventory": "t12-tc-inventory",
    "slug": "t13-tc-slug", "wordfreq": "t14-tc-wordfreq", "ratelimit": "t15-tc-ratelimit",
    "ledger": "t16-tc-ledger", "slots": "t17-tc-slots", "exprcalc": "t18-tc-exprcalc",
    "orders": "t19-tc-orders",
    "t21-big-refactor": "t21-big-refactor", "t22-big-debug": "t22-big-debug", "t23-big-spec": "t23-big-spec",
}
TASKS = [
    "t10-tc-bug", "t11-tc-ventes", "t12-tc-inventory", "t13-tc-slug", "t14-tc-wordfreq",
    "t15-tc-ratelimit", "t16-tc-ledger", "t17-tc-slots", "t18-tc-exprcalc", "t19-tc-orders",
    "t20-tc-linkaudit", "t21-big-refactor", "t22-big-debug", "t23-big-spec",
]
ARMS = ["lean", "native", "sdk"]
LABEL = {"lean": "orcharness-bash", "native": "claude -p", "sdk": "orcharness-kernel sdk-only"}


def load_local(dirs):
    rows = collections.defaultdict(list)
    for d in dirs:
        for l in open(os.path.join(d, "results.jsonl")):
            r = json.loads(l)
            rows[(r["task"], r["arm"])].append(dict(
                invalid=bool(r.get("invalid")), ok=bool(r["pass"]), cost=r.get("cost_usd"), sec=r["wall_s"] or 0,
                turns=r.get("turns") or 0, tools=r.get("tool_calls") or 0,
                tin=r.get("input_tokens") or 0, tout=r.get("output_tokens") or 0,
                cr=r.get("cache_read_tokens") or 0, cw=r.get("cache_write_tokens") or 0,
                rejudged=bool(r.get("rejudged")), orig=r.get("pass_original"),
            ))
    return rows


def load_sdk(campaign, cases_root=None):
    rows = collections.defaultdict(list)
    for r in json.load(open(campaign))["results"]:
        x = r["record"]["runs"][0]
        task = MAP.get(r["case"], r["case"])
        ok = bool(x["passed"])
        # Rejudging: the 3 big tasks of the 1st repetition failed
        # because setup.sh was missing at staging; the worktree passes the real verifier.
        note = None
        if (not ok) and task in ("t21-big-refactor", "t22-big-debug", "t23-big-spec") and cases_root:
            wts = glob.glob(os.path.join(os.path.dirname(campaign),
                                         "%s-%s-sdk-only/worktrees/*" % (r["repeat"], r["case"])))
            vf = os.path.join(cases_root, task, "verify.sh")
            if wts and os.path.exists(vf):
                p = subprocess.run(["bash", vf, wts[0]], capture_output=True, text=True, timeout=120)
                if p.returncode == 0 and (p.stdout + p.stderr).strip().splitlines()[-1:] == ["PASS"]:
                    ok, note = True, "rejudged (staging without setup.sh)"
        rows[(task, "sdk")].append(dict(
            ok=ok, cost=x["costUsd"], sec=x["seconds"] or 0,
            turns=x.get("actions") or 0, tools=x.get("actions") or 0,
            tin=x.get("inputTokens") or 0, tout=max(0, (x.get("tokens") or 0) - (x.get("inputTokens") or 0)),
            cr=x.get("cachedTokens") or 0, cw=max(0, (x.get("inputTokens") or 0) - (x.get("cachedTokens") or 0)),
            rejudged=bool(note), orig=(False if note else None), tokens=x.get("tokens") or 0,
        ))
    return rows


def avg(xs, k):
    return sum(x[k] for x in xs) / len(xs) if xs and all(x[k] is not None for x in xs) else None


def dollars(value):
    return f"{value:.3f}" if value is not None else "n/d"


def cell(xs):
    if not xs:
        return "n/d"
    n = len(xs)
    return "%d/%d, %s $, %d s, %s t, out %.0f, cw %.0f, cr %.0f" % (
        sum(x["ok"] for x in xs), n, dollars(avg(xs, "cost")), avg(xs, "sec"),
        ("%.1f" % avg(xs, "turns")).rstrip("0").rstrip("."),
        avg(xs, "tout"), avg(xs, "cw"), avg(xs, "cr"))


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else "compare-big.md"
    loc = load_local(sys.argv[2:4] if len(sys.argv) > 3 else [])
    sdk = load_sdk(sys.argv[4], sys.argv[5] if len(sys.argv) > 5 else None)
    attempts = {**loc, **sdk}
    rows = {key: [x for x in xs if not x.get("invalid")] for key, xs in attempts.items()}
    lines = [
        "# Comparison t10 to t23: orcharness-bash, claude -p, orcharness-kernel sdk-only",
        "",
        "Model `claude-opus-5-5`, effort `medium`, cache TTL `5m`, 2 repetitions, alternating arm order.",
        "orcharness-bash = binary `.work/orcharness-bash-after-3252880` (main after PRD 06). `claude -p` = native tools, same TTL/effort.",
        "orcharness-kernel sdk-only = copy `.work/tc-copy`, Agent SDK bridge, harness `lh-cases.ts`. t20 is not in this arm (verifier on the final text).",
        "",
        "Figures: mean of the 2 repetitions. `t` = turns (lean/native) or actions (sdk-only). `out` / `cw` / `cr` = output tokens, cache written, cache read.",
        "For sdk-only, `out` = total tokens minus input, `cw` = input minus cache read (approximation: their journal does not break down like ours).",
        "",
        "| task | orcharness-bash | claude -p | orcharness-kernel sdk-only |",
        "|---|---|---|---|",
    ]
    for t in TASKS:
        lines.append("| %s | %s | %s | %s |" % (t, cell(rows.get((t, "lean"), [])),
                                                cell(rows.get((t, "native"), [])),
                                                cell(rows.get((t, "sdk"), []))))

    def tot(arm, tasks=TASKS):
        xs = [x for t in tasks for x in rows.get((t, arm), [])]
        return xs

    lines += ["", "## Totals of valid attempts", "",
              "| arm | runs | successes | total cost $ | cost / run $ | total duration s | duration / run s | mean turns | output | cache written | cache read |",
              "|---|---|---|---|---|---|---|---|---|---|---|"]
    for arm in ARMS:
        xs = tot(arm)
        n = len(xs)
        if not n:
            continue
        mean_cost = avg(xs, "cost")
        lines.append("| %s | %d | %d/%d | %s | %s | %d | %d | %.1f | %d | %d | %d |" % (
            LABEL[arm], n, sum(x["ok"] for x in xs), n, dollars(mean_cost * n if mean_cost is not None else None),
            dollars(mean_cost), sum(x["sec"] for x in xs), sum(x["sec"] for x in xs) / n,
            avg(xs, "turns"), sum(x["tout"] for x in xs), sum(x["cw"] for x in xs), sum(x["cr"] for x in xs)))

    lines += ["", "| arm | attempts | invalid | cost all attempts $ |", "|---|---|---|---|"]
    for arm in ARMS:
        xs = [x for task in TASKS for x in attempts.get((task, arm), [])]
        if xs:
            mean_cost = avg(xs, "cost")
            lines.append("| %s | %d | %d | %s |" % (LABEL[arm], len(xs), sum(bool(x.get("invalid")) for x in xs),
                         dollars(mean_cost * len(xs) if mean_cost is not None else None)))

    common = [t for t in TASKS if all(rows.get((t, a)) for a in ARMS)]
    lines += ["", "## Totals on the %d common tasks (without t20)" % len(common), "",
              "| arm | runs | successes | total cost $ | cost / run $ | duration / run s |",
              "|---|---|---|---|---|---|"]
    for arm in ARMS:
        xs = tot(arm, common)
        n = len(xs)
        if not n:
            continue
        mean_cost = avg(xs, "cost")
        lines.append("| %s | %d | %d/%d | %s | %s | %d |" % (
            LABEL[arm], n, sum(x["ok"] for x in xs), n, dollars(mean_cost * n if mean_cost is not None else None),
            dollars(mean_cost), sum(x["sec"] for x in xs) / n))

    # rejudging notes
    notes = []
    for t, arm in rows:
        for i, x in enumerate(rows[(t, arm)], 1):
            if x.get("rejudged"):
                notes.append("- %s / %s, repetition %d: graded as a failure at first, rejudged OK (%s)." % (
                    t, LABEL[arm], i, "final text cut at 300 characters" if arm != "sdk" else "staging without setup.sh"))
    if notes:
        lines += ["", "## Rejudgings (without restarting an agent)", ""] + notes

    open(out, "w").write("\n".join(lines) + "\n")
    print("\n".join(lines))


if __name__ == "__main__":
    main()
