#!/usr/bin/env python3
"""Met les cinq cas du pilote (t24-t28) joués par run.py en regard des cinq bras de la campagne pilote termorcharness.

usage: compare_pilot.py CAMPAGNE.json [RUNDIR...] [--md OUT.md]
CAMPAGNE.json : résultats d'une campagne pilote (`tools/bench/pilot/results/<date>-pilot.json` de termorcharness).
RUNDIR : dossiers `--out` de run.py (une répétition chacun) ; sans eux, les colonnes leanharness et claude -p local
affichent « non joué ». Par cas et par bras : réussite, coût moyen et total, durée, appels d'outil, tokens (entrée hors
cache, cache lu, cache écrit, sortie) en moyenne, Stops déclenchés et délai max. Un run invalide compte comme non réussi.
"""
import json, os, sys

HERE = os.path.dirname(os.path.abspath(__file__))
CASES = ["multifile", "tool-heavy", "long-context", "stop-continue", "resume-restart"]
STOP_CASES = ("stop-continue", "resume-restart")
LOCAL = [("lean", "leanharness (local)"), ("native", "claude -p (local)")]
PILOT = ["claude-native", "claude-harness", "codex-native", "codex-harness", "pi"]
NOTES = [
    "Modèles : les bras claude-* et les bras locaux jouent Opus 5.5 ; codex-* et pi jouent gpt-6.2-sol. Ne comparer "
    "codex-* et pi qu'entre eux.",
    "Cache : leanharness écrit son cache pour 5 min par défaut (`--cache-ttl`), `claude -p` local garde la durée par "
    "défaut de Claude Code sauf `run.py --cache-ttl` ; dans le pilote, claude-harness écrit pour 5 min et "
    "claude-native garde le défaut. Le coût d'une même tâche change avec la durée d'écriture et l'état du cache.",
    "Coût : en local, celui que Claude Code rapporte (`total_cost_usd`, part de chaque tour) ; dans le pilote, un "
    "équivalent API recalculé depuis les tokens avec la table de prix de termorcharness, un coût inconnu compté à sa "
    "borne haute (`chargedUsd`, marqué « au plus »). Les deux sources ne sont pas identiques.",
    "Stop : en local, `claude -p` reçoit l'interruption dès la lecture du bloc `tool_use` de son deuxième outil (délai "
    "mesuré après lecture de l'événement, comme pour Pi) ; leanharness reçoit son fichier de Stop au relevé de journal "
    "suivant sa ligne `tool_start` (toutes les 20 ms, comme les bras du banc du pilote), arrête la commande bash en "
    "cours et journalise le délai entre la création du fichier et l'interruption. Un Stop arrivé après la fin de "
    "l'outil compté est tardif (« dont k tardifs »), pas un échec.",
    "Redémarrage : en local, leanharness et `claude -p` reprennent tous deux la session de Claude Code elle-même "
    "(`--resume`, transcription gardée par Claude Code) ; dans le pilote, les bras du banc de termorcharness rouvrent "
    "un moteur qui repart d'un récapitulatif du journal (`runtime.context` coupé) ou reprend sa session native, et Pi "
    "rouvre la sienne (`--continue`). Les reprises ne sont pas identiques.",
    "Appels d'outil : comptés à leur départ partout (blocs `tool_use` de `claude -p`, appels `bash` de leanharness, "
    "`startedActions` du pilote) ; un outil de Claude Code n'a pas le même grain qu'un appel `bash` ou `run_code`.",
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
        return "| %s | %s | non joué |%s" % (case, label, " - |" * 10)
    n, ok = len(rs), sum(r["ok"] for r in rs)
    valid = [r for r in rs if not r["invalid"]]
    M = lambda k: mean([r[k] for r in valid])
    costs = [r["cost"] for r in rs]
    late = sum(r["late"] or 0 for r in rs)
    stop = "-" if case not in STOP_CASES else "%d/%d" % (sum(1 for r in rs if r["stops"]), n) + (
        ", dont %d tardifs" % late if late else "")
    lag = max([r["lag"] for r in rs if r["lag"] is not None], default=None)
    bound = " (au plus)" if any(r["bound"] for r in rs) else ""
    return "| %s | %s | %d/%d livrés, %d/%d jugés | %s%s | %s | %s | %s | %s | %s | %s | %s | %s | %s |" % (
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
    L = ["# Pilote : leanharness et claude -p (local) face aux cinq bras de termorcharness", "",
         "Campagne : %s ; répétitions locales : %d" % (os.path.basename(argv[0]), len(argv[1:])), "",
         "| cas | bras | réussite | coût moy. $ | coût total $ | durée moy. s | outils moy. | entrée hors cache | "
         "cache lu | cache écrit | sortie | Stops déclenchés | délai max ms |",
         "|---|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for case in CASES:
        for arm, label in LOCAL:
            L.append(line(case, label, local.get((case, arm))))
        for arm in PILOT:
            L.append(line(case, arm, pilot.get((case, arm))))
    L += ["", "## Ce qui n'est pas comparable", ""] + ["- " + n for n in NOTES]
    text = "\n".join(L) + "\n"
    if md:
        open(md, "w").write(text)
    print(text, end="")


if __name__ == "__main__":
    main(sys.argv[1:])
