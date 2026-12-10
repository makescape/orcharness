#!/usr/bin/env python3
"""Décomposition du coût par catégorie et par tour, à partir des runs bench-local.

usage: analyze_cost.py RUNDIR [RUNDIR...] [--md OUT.md]
RUNDIR = dossier .work/bench-local-*/ (contient runs/<tâche>/{lean,native}/...).
Les prix par catégorie sont ajustés par moindres carrés sur le total_cost_usd de
chaque run (modelUsage.costUSD), puis comparés au prix catalogue supposé.
"""
import json, os, sys

CATS = ["input", "output", "cw5m", "cw1h", "cread"]


def load_lean(path):
    turns, res, start = {}, None, None
    for l in open(path):
        d = json.loads(l)
        r = d.get("role")
        if r == "start":
            start = d
        elif r == "assistant":
            turns[d["message_id"]] = d  # dernier état du message
        elif r == "result":
            res = d
    t = []
    for i, d in enumerate(turns.values(), 1):
        t.append(dict(n=i, input=d["input_tokens"], output=d["output_tokens"],
                      cw5m=d.get("cache_write_5m_tokens", 0), cw1h=d.get("cache_write_1h_tokens", 0),
                      cread=d["cache_read_tokens"]))
    mu = next(iter((res or {}).get("model_usage", {}).values()), {})
    cost = mu.get("costUSD")
    return t, cost, None


def load_native(path):
    turns, res = {}, None
    for l in open(path):
        d = json.loads(l)
        if d.get("type") == "assistant":
            m = d["message"]
            turns[m["id"]] = m.get("usage", {})
        elif d.get("type") == "result":
            res = d
    t = []
    for i, u in enumerate(turns.values(), 1):
        cc = u.get("cache_creation") or {}
        cw5, cw1 = cc.get("ephemeral_5m_input_tokens", 0), cc.get("ephemeral_1h_input_tokens", 0)
        if not cc:
            cw5 = u.get("cache_creation_input_tokens", 0)
        t.append(dict(n=i, input=u.get("input_tokens", 0), output=u.get("output_tokens", 0),
                      cw5m=cw5, cw1h=cw1, cread=u.get("cache_read_input_tokens", 0)))
    cost = (res or {}).get("total_cost_usd")
    u = (res or {}).get("usage", {})
    cc = u.get("cache_creation") or {}
    tot = dict(input=u.get("input_tokens", 0), output=u.get("output_tokens", 0),
               cw5m=cc.get("ephemeral_5m_input_tokens", 0), cw1h=cc.get("ephemeral_1h_input_tokens", 0),
               cread=u.get("cache_read_input_tokens", 0))
    return t, cost, tot


def solve(A: list[list[float]], b: list[float]):
    n = len(A[0])
    M = [[sum(r[i] * r[j] for r in A) for j in range(n)] + [sum(r[i] * y for r, y in zip(A, b))] for i in range(n)]
    for i in range(n):
        p = max(range(i, n), key=lambda k: abs(M[k][i]))
        M[i], M[p] = M[p], M[i]
        if abs(M[i][i]) < 1e-12:
            continue
        for k in range(n):
            if k != i:
                f = M[k][i] / M[i][i]
                M[k] = [a - f * c for a, c in zip(M[k], M[i])]
    return [M[i][n] / M[i][i] if abs(M[i][i]) > 1e-12 else float("nan") for i in range(n)]


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    md = sys.argv[sys.argv.index("--md") + 1] if "--md" in sys.argv else None
    if md:
        args.remove(md)
    runs = []
    for d in args:
        with open(os.path.join(d, "results.jsonl")) as results:
            for row in map(json.loads, results):
                if row.get("invalid") or row["arm"] not in ("lean", "native") or row.get("restarts"):
                    continue
                arm, task = row["arm"], row["task"]
                filename, load = ("journal.jsonl", load_lean) if arm == "lean" else ("stream.jsonl", load_native)
                relative = row.get("attempt_dir") or os.path.join("runs", task, arm)
                path = os.path.join(d, relative, filename)
                if os.path.isfile(path):
                    t, cost, totals = load(path)
                    if totals is None:
                        totals = {c: sum(x[c] for x in t) for c in CATS}
                    runs.append(dict(dir=os.path.basename(d.rstrip("/")), task=task, arm=arm, turns=t, cost=cost, totals=totals))
    # prix ajustés (USD / Mtok) par moindres carrés, une catégorie par écriture de cache (5m, 1h) ;
    # l'entrée non cachée (négligeable : <10 tokens par tour) et toute catégorie absente des
    # données gardent le prix mesuré.
    rows = [r for r in runs if r["cost"] is not None]
    def tot(r, c): return r["totals"][c]
    cats = CATS
    measured = dict(input=5.0, output=20.0, cw5m=5.0, cw1h=8.0, cread=0.20)
    fit = [c for c in cats if c != "input" and any(tot(r, c) for r in rows)]
    fixed = [c for c in cats if c not in fit]
    price = dict(measured)
    if fit:
        A = [[tot(r, c) / 1e6 for c in fit] for r in rows]
        b = [r["cost"] - sum(measured[c] * tot(r, c) for c in fixed) / 1e6 for r in rows]
        price.update(zip(fit, solve(A, b)))
    A = [[tot(r, c) / 1e6 for c in cats] for r in rows]
    b = [r["cost"] for r in rows]
    out = []
    out.append("# Décomposition du coût (bench-local)\n")
    out.append("Prix ajustés par moindres carrés sur total_cost_usd (USD / M tokens) : " +
               ", ".join("%s=%.2f" % (c, price[c]) for c in cats) +
               "  (fixés au prix mesuré : %s).\n" % ", ".join(fixed))
    res = 0
    for r, a, y in zip(rows, A, b):
        res = max(res, abs(sum(x * price[c] for x, c in zip(a, cats)) - y))
    out.append("Écart maximal modèle vs coût réel : %.4f $\n" % res)
    for arm in ("lean", "native"):
        sel = [r for r in rows if r["arm"] == arm]
        if not sel:
            continue
        out.append("\n## Bras %s (%d runs)\n" % (arm, len(sel)))
        out.append("| catégorie | tokens | coût $ | part |")
        out.append("|---|---|---|---|")
        T = {c: sum(tot(r, c) for r in sel) for c in cats}
        C = {c: T[c] * price[c] / 1e6 for c in cats}
        S = sum(C.values())
        for c in cats:
            out.append("| %s | %d | %.4f | %.0f%% |" % (c, T[c], C[c], 100 * C[c] / S))
        out.append("| total modèle | | %.4f | |" % S)
        out.append("| total mesuré | | %.4f | |" % sum(r["cost"] for r in sel))
        # taille du contexte au tour 1 et au dernier tour
        f1 = [t["input"] + t["cw1h"] + t["cw5m"] + t["cread"] for r in sel for t in r["turns"][:1]]
        out.append("\nTaille du contexte envoyé au tour 1 (input+cache lu+cache écrit) : min %d, médiane %d, max %d tokens"
                   % (min(f1), sorted(f1)[len(f1) // 2], max(f1)))
        hit1 = [t["cread"] for r in sel for t in r["turns"][:1]]
        out.append("Cache lu au tour 1 (préfixe stable partagé entre runs) : min %d, médiane %d, max %d"
                   % (min(hit1), sorted(hit1)[len(hit1) // 2], max(hit1)))
        # part des tours suivants
        later = [t for r in sel for t in r["turns"][1:]]
        ctxs = [t["input"] + t["cw1h"] + t["cw5m"] + t["cread"] for t in later]
        hr = [t["cread"] / max(1, t["input"] + t["cw1h"] + t["cw5m"] + t["cread"]) for t in later]
        out.append("Tours 2+ : %d tours, contexte moyen %d tokens, taux de lecture cache moyen %.0f%%" %
                   (len(later), sum(ctxs) / max(1, len(ctxs)), 100 * sum(hr) / max(1, len(hr))))
        out.append("Coût moyen par tour : %.4f $ (tours moyens par run %.1f)" %
                   (S / sum(len(r["turns"]) for r in sel), sum(len(r["turns"]) for r in sel) / len(sel)))
    # par tour, un run exemple par bras
    out.append("\n## Détail par tour (t07-json-merge, premier dossier)\n")
    for arm in ("lean", "native"):
        for r in rows:
            if r["arm"] == arm and r["task"].startswith("t07"):
                out.append("\n%s : coût mesuré %.4f $\n" % (arm, r["cost"]))
                out.append("| tour | input | output | cache écrit 5m | cache écrit 1h | cache lu | coût $ |")
                out.append("|---|---|---|---|---|---|---|")
                for t in r["turns"]:
                    c = sum((t[k] if (k != "output" or arm == "lean") else 0) * price[k] for k in cats) / 1e6
                    out.append("| %d | %d | %s | %d | %d | %d | %.4f |" % (t["n"], t["input"], t["output"] if arm == "lean" else "n/d", t["cw5m"], t["cw1h"], t["cread"], c))
                break
    txt = "\n".join(out)
    print(txt)
    if md:
        open(md, "w").write(txt + "\n")


main()
