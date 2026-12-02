#!/usr/bin/env python3
"""Agrège leanharness, claude -p et termorcharness sdk-only (2 répétitions) pour le lot t10-t23."""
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
LABEL = {"lean": "leanharness", "native": "claude -p", "sdk": "termorcharness sdk-only"}


def load_local(dirs):
    rows = collections.defaultdict(list)
    for d in dirs:
        for l in open(os.path.join(d, "results.jsonl")):
            r = json.loads(l)
            rows[(r["task"], r["arm"])].append(dict(
                ok=bool(r["pass"]), cost=r["cost_usd"] or 0, sec=r["wall_s"] or 0,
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
        # Rejugement : les 3 grosses tâches de la 1re répétition ont échoué
        # parce que setup.sh manquait au staging ; le worktree passe le vrai vérifieur.
        note = None
        if (not ok) and task in ("t21-big-refactor", "t22-big-debug", "t23-big-spec") and cases_root:
            wts = glob.glob(os.path.join(os.path.dirname(campaign),
                                         "%s-%s-sdk-only/worktrees/*" % (r["repeat"], r["case"])))
            vf = os.path.join(cases_root, task, "verify.sh")
            if wts and os.path.exists(vf):
                p = subprocess.run(["bash", vf, wts[0]], capture_output=True, text=True, timeout=120)
                if p.returncode == 0 and (p.stdout + p.stderr).strip().splitlines()[-1:] == ["PASS"]:
                    ok, note = True, "rejuged (staging sans setup.sh)"
        rows[(task, "sdk")].append(dict(
            ok=ok, cost=x["costUsd"] or 0, sec=x["seconds"] or 0,
            turns=x.get("actions") or 0, tools=x.get("actions") or 0,
            tin=x.get("inputTokens") or 0, tout=max(0, (x.get("tokens") or 0) - (x.get("inputTokens") or 0)),
            cr=x.get("cachedTokens") or 0, cw=max(0, (x.get("inputTokens") or 0) - (x.get("cachedTokens") or 0)),
            rejudged=bool(note), orig=(False if note else None), tokens=x.get("tokens") or 0,
        ))
    return rows


def avg(xs, k):
    return sum(x[k] for x in xs) / len(xs) if xs else None


def cell(xs):
    if not xs:
        return "n/d"
    n = len(xs)
    return "%d/%d, %.3f $, %d s, %s t, out %.0f, cw %.0f, cr %.0f" % (
        sum(x["ok"] for x in xs), n, avg(xs, "cost"), avg(xs, "sec"),
        ("%.1f" % avg(xs, "turns")).rstrip("0").rstrip("."),
        avg(xs, "tout"), avg(xs, "cw"), avg(xs, "cr"))


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else "compare-big.md"
    loc = load_local(sys.argv[2:4] if len(sys.argv) > 3 else [])
    sdk = load_sdk(sys.argv[4], sys.argv[5] if len(sys.argv) > 5 else None)
    rows = {**loc, **sdk}
    lines = [
        "# Comparatif t10–t23 : leanharness, claude -p, termorcharness sdk-only",
        "",
        "Modèle `claude-opus-5-5`, effort `medium`, TTL de cache `5m`, 2 répétitions, ordre des bras alterné.",
        "leanharness = binaire `.work/leanharness-after-3252880` (main après PRD 06). `claude -p` = outils natifs, même TTL/effort.",
        "termorcharness sdk-only = copie `.work/tc-copy`, pont Agent SDK, harnais `lh-cases.ts`. t20 n'est pas dans ce bras (vérifieur sur le texte final).",
        "",
        "Chiffres : moyenne des 2 répétitions. `t` = tours (lean/natif) ou actions (sdk-only). `out` / `cw` / `cr` = tokens de sortie, cache écrit, cache lu.",
        "Pour sdk-only, `out` = tokens totaux − input, `cw` = input − cache lu (approximation : leur journal ne ventile pas comme le nôtre).",
        "",
        "| tâche | leanharness | claude -p | termorcharness sdk-only |",
        "|---|---|---|---|",
    ]
    for t in TASKS:
        lines.append("| %s | %s | %s | %s |" % (t, cell(rows.get((t, "lean"), [])),
                                                cell(rows.get((t, "native"), [])),
                                                cell(rows.get((t, "sdk"), []))))

    def tot(arm, tasks=TASKS):
        xs = [x for t in tasks for x in rows.get((t, arm), [])]
        return xs

    lines += ["", "## Totaux (tous les runs)", "",
              "| bras | runs | réussites | coût total $ | coût / run $ | durée totale s | durée / run s | tours moy. | sortie | cache écrit | cache lu |",
              "|---|---|---|---|---|---|---|---|---|---|---|"]
    for arm in ARMS:
        xs = tot(arm)
        n = len(xs)
        if not n:
            continue
        lines.append("| %s | %d | %d/%d | %.3f | %.3f | %d | %d | %.1f | %d | %d | %d |" % (
            LABEL[arm], n, sum(x["ok"] for x in xs), n, sum(x["cost"] for x in xs),
            sum(x["cost"] for x in xs) / n, sum(x["sec"] for x in xs), sum(x["sec"] for x in xs) / n,
            avg(xs, "turns"), sum(x["tout"] for x in xs), sum(x["cw"] for x in xs), sum(x["cr"] for x in xs)))

    common = [t for t in TASKS if all(rows.get((t, a)) for a in ARMS)]
    lines += ["", "## Totaux sur les %d tâches communes (hors t20)" % len(common), "",
              "| bras | runs | réussites | coût total $ | coût / run $ | durée / run s |",
              "|---|---|---|---|---|---|"]
    for arm in ARMS:
        xs = tot(arm, common)
        n = len(xs)
        lines.append("| %s | %d | %d/%d | %.3f | %.3f | %d |" % (
            LABEL[arm], n, sum(x["ok"] for x in xs), n, sum(x["cost"] for x in xs),
            sum(x["cost"] for x in xs) / n, sum(x["sec"] for x in xs) / n))

    # notes de rejugement
    notes = []
    for t, arm in rows:
        for i, x in enumerate(rows[(t, arm)], 1):
            if x.get("rejudged"):
                notes.append("- %s / %s, répétition %d : noté échec à l'origine, rejugé OK (%s)." % (
                    t, LABEL[arm], i, "texte final tronqué à 300 caractères" if arm != "sdk" else "staging sans setup.sh"))
    if notes:
        lines += ["", "## Rejugements (sans relancer d'agent)", ""] + notes

    open(out, "w").write("\n".join(lines) + "\n")
    print("\n".join(lines))


if __name__ == "__main__":
    main()
