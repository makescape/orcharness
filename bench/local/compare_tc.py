#!/usr/bin/env python3
"""Tableau avant/après sur les cas du banc termorcharness (bug, ventes, inventory).

usage: compare_tc.py --tc CAMPAIGN.json --lean-before D1 D2 --native D1 D2 --lean-after D1 D2 [--md OUT]
Chaque D est un dossier de run.py (results.jsonl). Moyennes par cas sur les répétitions.
"""
import argparse, json, collections

CASES = [("t10-tc-bug", "bug"), ("t11-tc-ventes", "ventes"), ("t12-tc-inventory", "inventory")]


def rows_dirs(dirs, arm):
    out = collections.defaultdict(list)
    for d in dirs:
        for l in open(d.rstrip("/") + "/results.jsonl"):
            r = json.loads(l)
            if r["arm"] == arm:
                out[r["task"]].append(dict(ok=bool(r["pass"]), cost=r["cost_usd"], sec=r["wall_s"],
                                           toks=(r.get("input_tokens", 0) + r.get("output_tokens", 0) + r.get("cache_write_tokens", 0) + r.get("cache_read_tokens", 0)),
                                           turns=r.get("turns")))
    return out


def rows_tc(path, engine):
    out = collections.defaultdict(list)
    for r in json.load(open(path))["results"]:
        x = r["record"]["runs"][0]
        if r["arm"] == engine:
            out[r["case"]].append(dict(ok=bool(x["passed"]), cost=x["costUsd"], sec=x["seconds"], toks=x["tokens"], turns=None))
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tc"); ap.add_argument("--lean-before", nargs="*", default=[]); ap.add_argument("--native", nargs="*", default=[])
    ap.add_argument("--lean-after", nargs="*", default=[]); ap.add_argument("--md")
    a = ap.parse_args()
    arms = []
    if a.tc:
        arms.append(("termorcharness natif (leur harnais)", lambda c, t: rows_tc(a.tc, "native").get(c, [])))
        arms.append(("termorcharness sdk-only (leur harnais)", lambda c, t: rows_tc(a.tc, "sdk-only").get(c, [])))
    if a.native:
        d = rows_dirs(a.native, "native"); arms.append(("claude -p natif (notre harnais)", lambda c, t, d=d: d.get(t, [])))
    if a.lean_before:
        d = rows_dirs(a.lean_before, "lean"); arms.append(("leanharness avant (4a3acdf)", lambda c, t, d=d: d.get(t, [])))
    if a.lean_after:
        d = rows_dirs(a.lean_after, "lean"); arms.append(("leanharness après", lambda c, t, d=d: d.get(t, [])))
    out = ["| bras | " + " | ".join(n for _, n in CASES) + " | total/run moyen |", "|---|" + "---|" * (len(CASES) + 1)]
    tot = []
    for name, f in arms:
        cells, runs = [], []
        for t, c in CASES:
            rs = f(c, t); runs += rs
            if rs:
                cells.append("%d/%d, %.3f $, %d s, %.0f k tok" % (sum(x["ok"] for x in rs), len(rs), sum(x["cost"] for x in rs) / len(rs),
                             sum(x["sec"] for x in rs) / len(rs), sum(x["toks"] for x in rs) / len(rs) / 1000))
            else:
                cells.append("n/d")
        n = max(1, len(runs))
        out.append("| %s | %s | %d/%d, %.3f $, %d s |" % (name, " | ".join(cells), sum(x["ok"] for x in runs), len(runs),
                   sum(x["cost"] for x in runs) / n, sum(x["sec"] for x in runs) / n))
    txt = "\n".join(out)
    print(txt)
    if a.md:
        open(a.md, "w").write(txt + "\n")


main()
