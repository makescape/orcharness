#!/usr/bin/env python3
"""Before/after table on the orcharness-kernel bench cases (bug, ventes, inventory).

usage: compare_tc.py --tc CAMPAIGN.json --lean-before D1 D2 --native D1 D2 --lean-after D1 D2 [--md OUT]
Each D is a run.py folder (results.jsonl). Means per case over the repetitions.
"""
import argparse, json, collections

CASES = [("t10-tc-bug", "bug"), ("t11-tc-ventes", "ventes"), ("t12-tc-inventory", "inventory")]


def rows_dirs(dirs, arm):
    out = collections.defaultdict(list)
    for d in dirs:
        for l in open(d.rstrip("/") + "/results.jsonl"):
            r = json.loads(l)
            if r["arm"] == arm:
                out[r["task"]].append(dict(ok=bool(r["pass"]), invalid=bool(r.get("invalid")), cost=r.get("cost_usd"), sec=r["wall_s"],
                                           toks=sum(r.get(k) or 0 for k in ("input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens")),
                                           turns=r.get("turns")))
    return out


def rows_tc(path, engine):
    out = collections.defaultdict(list)
    for r in json.load(open(path))["results"]:
        x = r["record"]["runs"][0]
        if r["arm"] == engine:
            out[r["case"]].append(dict(ok=bool(x["passed"]), cost=x["costUsd"], sec=x["seconds"], toks=x["tokens"], turns=None))
    return out


def usd(rows, averaged=False):
    if not rows or any(r["cost"] is None for r in rows):
        return "n/d"
    return "%.3f" % (sum(r["cost"] for r in rows) / (len(rows) if averaged else 1))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tc"); ap.add_argument("--lean-before", nargs="*", default=[]); ap.add_argument("--native", nargs="*", default=[])
    ap.add_argument("--lean-after", nargs="*", default=[]); ap.add_argument("--md")
    a = ap.parse_args()
    arms = []
    if a.tc:
        arms.append(("orcharness-kernel native (their harness)", lambda c, t: rows_tc(a.tc, "native").get(c, [])))
        arms.append(("orcharness-kernel sdk-only (their harness)", lambda c, t: rows_tc(a.tc, "sdk-only").get(c, [])))
    if a.native:
        d = rows_dirs(a.native, "native"); arms.append(("claude -p native (our harness)", lambda c, t, d=d: d.get(t, [])))
    if a.lean_before:
        d = rows_dirs(a.lean_before, "lean"); arms.append(("orcharness-bash before (4a3acdf)", lambda c, t, d=d: d.get(t, [])))
    if a.lean_after:
        d = rows_dirs(a.lean_after, "lean"); arms.append(("orcharness-bash after", lambda c, t, d=d: d.get(t, [])))
    out = ["| bras | " + " | ".join(n for _, n in CASES) + " | valid attempts | attempts | cost all attempts $ |",
           "|---|" + "---|" * (len(CASES) + 3)]
    for name, f in arms:
        cells, runs, attempts = [], [], []
        for t, c in CASES:
            played = f(c, t)
            attempts += played
            rs = [r for r in played if not r.get("invalid")]
            runs += rs
            if rs:
                cells.append("%d/%d, %s $, %d s, %.0f k tok" % (sum(x["ok"] for x in rs), len(rs), usd(rs, averaged=True),
                             sum(x["sec"] for x in rs) / len(rs), sum(x["toks"] for x in rs) / len(rs) / 1000))
            else:
                cells.append("n/d")
        n = max(1, len(runs))
        out.append("| %s | %s | %d/%d, %s $, %d s | %d | %s |" % (
            name, " | ".join(cells), sum(x["ok"] for x in runs), len(runs), usd(runs, averaged=True),
            sum(x["sec"] for x in runs) / n, len(attempts), usd(attempts)))
    txt = "\n".join(out)
    print(txt)
    if a.md:
        open(a.md, "w").write(txt + "\n")


main()
