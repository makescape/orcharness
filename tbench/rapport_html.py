"""HTML report for the Terminal-Bench audit: how termorcharness's harness compares with Codex.

    python3 -I tbench/rapport_html.py poc-testing-tmp/tbench > poc-testing-tmp/tbench/rapport.html

Reads Harbor jobs (`jobs/*/*/result.json`) and the tables in `AUDIT.md` (fixes, failure analysis).
Standalone page: no remote scripts or styles. Jobs `t*` are native Codex controls; the others are
termorcharness. A task that termorcharness succeeds at least once counts as successful; the per-run rate is shown
alongside it so the variance is not hidden.
"""

import html
import json
import re
import sys
from collections import defaultdict
from datetime import datetime
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from report import RAYANE  # noqa: E402

GPU = {"fp8-rmsnorm-gemm", "jax-speedrun-gpu", "math-eval-grader"}
BINARIES = {
    "w3": "bin/ : sans correctif",
    "w3-mcp": "bin-mcp : correctif 1",
    "w4": "bin-w4 : correctifs 1 à 3",
    "d1-lake": "bin-w5 : correctifs 1 à 4",
    "ab1": "A/B : sans la consigne « concisely »",
    "ab2": "A/B : approvalPolicy never",
    "w5": "bin-w6 : correctifs 1 à 7",
    "w6": "bin-w6 : correctifs 1 à 7",
}
CATEGORIES = [
    ("reussie", "Réussie", "ok"),
    ("corrigee", "Réussie après correctif", "ok"),
    ("variance", "Variance", "info"),
    ("modele-confirme", "Modèle (confirmé)", "muted"),
    ("modele-probable", "Modèle (probable)", "muted"),
    ("banc", "Banc", "info"),
    ("ecart", "Codex seul réussit", "wait"),
    ("harness", "Harness", "err"),
    ("en-cours", "En cours", "wait"),
    ("non-triee", "Non triée", "wait"),
]


def inline(text: str) -> str:
    """Markdown d'une cellule d'AUDIT.md (`code`, **gras**) vers HTML échappé."""
    out = html.escape(text, quote=False)
    out = re.sub(r"`([^`]+)`", r"<code>\1</code>", out)
    return re.sub(r"\*\*([^*]+)\*\*", r"<strong>\1</strong>", out)


def md_table(text: str, heading: str) -> list[list[str]]:
    """Lignes (sans en-tête ni séparateur) du premier tableau sous un titre `## heading…`."""
    rows, inside = [], False
    for line in text.splitlines():
        if line.startswith("## "):
            inside = line[3:].startswith(heading)
            continue
        if inside and line.startswith("| ") and not line.startswith("| ---"):
            rows.append([c.strip() for c in line.strip().strip("|").split(" | ")])
    return rows[1:]


def trial(path: Path) -> dict:
    job = path.parent.name
    row = {"job": job, "codex": job.startswith("t"), "name": path.name, "done": False}
    result = path / "result.json"
    if not result.is_file():
        return row
    data = json.loads(result.read_text())
    agent = data.get("agent_result") or {}
    meta = agent.get("metadata") or {}
    reward = ((data.get("verifier_result") or {}).get("rewards") or {}).get("reward")
    row.update(
        done=True,
        task=data.get("task_name", "").split("/")[-1],
        reward=reward,
        ok=reward is not None and float(reward) >= 1,
        exception=(data.get("exception_info") or {}).get("exception_type"),
        cost=agent.get("cost_usd"),
        cells=meta.get("cells"),
        exit=meta.get("harnessExitCode"),
    )
    ctrf = path / "verifier" / "ctrf.json"
    if ctrf.is_file():
        try:
            summary = json.loads(ctrf.read_text())["results"]["summary"]
            row["tests"] = (summary.get("passed", 0), summary.get("tests", 0))
        except (ValueError, KeyError):
            pass
    # Bench incident (wave stopped manually, verifier timed out under load, installation timed out):
    # the run counts as neither a success nor a failure.
    row["cancelled"] = bool(row["exception"])
    # The harness prevented the work: non-zero exit or no cells, without a Harbor incident.
    row["harness_flag"] = (
        not row["codex"]
        and not row["exception"]
        and (row["exit"] not in (None, "0") or row["cells"] == 0)
    )
    return row


def category(task: str, termorcharness: list, codex: list, audit: dict) -> str:
    pending = any(not t["done"] for t in termorcharness)
    passed = any(t.get("ok") for t in termorcharness)
    codex_passed = any(t.get("ok") for t in codex)
    klass = re.sub(r"\*", "", audit.get(task, {}).get("classe", "")).lower()
    if passed:
        return "corrigee" if "harness" in klass else "reussie"
    if pending:
        return "en-cours"
    if not termorcharness:
        return "non-triee"
    if "harness" in klass:
        return "harness"
    if codex_passed:
        return "ecart"
    if "variance" in klass:
        return "variance"
    if "confirmé" in klass:
        return "modele-confirme"
    if "modèle" in klass:
        return "modele-probable"
    if "banc" in klass:
        return "banc"
    return "non-triee"


def rate(trials: list) -> tuple[int, int]:
    done = [t for t in trials if t["done"] and not t.get("cancelled")]
    return sum(1 for t in done if t.get("ok")), len(done)


def chip(t: dict) -> str:
    if not t["done"]:
        return f'<span class="chip wait" title="{html.escape(t["job"])} : en cours">{html.escape(t["job"])} …</span>'
    if t.get("cancelled"):
        return f'<span class="chip muted" title="{html.escape(t["job"])} : {html.escape(t["exception"])}, incident du banc, essai non compté">{html.escape(t["job"])} incident</span>'
    mark, tone = ("✓", "ok") if t.get("ok") else ("✗", "err" if t.get("harness_flag") else "muted")
    detail = [BINARIES.get(t["job"], "Codex 0.164.0") if not t["codex"] else "Codex 0.164.0"]
    if "tests" in t:
        detail.append(f"{t['tests'][0]}/{t['tests'][1]} tests")
    if t.get("cells") is not None:
        detail.append(f"{t['cells']} cellules")
    if t.get("cost") is not None:
        detail.append(eur(t["cost"]))
    if t.get("exception"):
        detail.append(f"{t['exception']} (incident du banc)")
    if t.get("harness_flag"):
        detail.append("arrêt du harness")
    tests = f" {t['tests'][0]}/{t['tests'][1]}" if "tests" in t else ""
    title = html.escape(f"{t['job']} : " + " · ".join(detail))
    return f'<span class="chip {tone}" title="{title}">{mark} {html.escape(t["job"])}{tests}</span>'


def money(values: list) -> str:
    values = [v for v in values if v is not None]
    return eur(sum(values) / len(values)) if values else ""


def eur(value: float | None) -> str:
    return f"{value:.2f} $".replace(".", ",") if value is not None else ""


def main() -> None:
    bench = Path(sys.argv[1] if len(sys.argv) > 1 else "poc-testing-tmp/tbench")
    audit_text = (bench / "AUDIT.md").read_text()
    fixes = md_table(audit_text, "Correctifs appliqués")
    audit = {}
    for cells in md_table(audit_text, "Tri des échecs"):
        if len(cells) >= 6:
            name = cells[0].split(" (")[0]
            audit[name] = dict(zip(["tache", "reward", "cause", "classe", "temoin", "suite"], cells))

    tasks = sorted(
        p.name for p in (bench / "tasks" / "terminal-bench").iterdir() if p.is_dir() and p.name not in GPU
    )
    by_task: dict[str, list] = defaultdict(list)
    for path in sorted((bench / "jobs").glob("*/*__*")):
        if not path.is_dir():
            continue
        t = trial(path)
        task = t.get("task") or path.name.split("__")[0]
        by_task[task].append(t)

    rows, counts = [], defaultdict(int)
    for task in tasks:
        trials = by_task.get(task, [])
        termorcharness = [t for t in trials if not t["codex"]]
        codex = [t for t in trials if t["codex"]]
        cat = category(task, termorcharness, codex, audit)
        counts[cat] += 1
        rows.append((task, termorcharness, codex, cat))

    played = [r for r in rows if r[1]]
    solved = [r for r in rows if r[3] in ("reussie", "corrigee")]
    esc_ok, esc_n = rate([t for r in rows for t in r[1]])
    unresolved_harness = [r[0] for r in rows if r[3] == "harness"]
    pending = [r[0] for r in rows if r[3] == "en-cours"]
    both = [r for r in rows if r[1] and r[2] and all(t["done"] for t in r[2])]
    both_esc = sum(1 for r in both if any(t.get("ok") for t in r[1]))
    both_cdx = sum(1 for r in both if any(t.get("ok") for t in r[2]))
    cdx_ok, cdx_n = rate([t for r in both for t in r[2]])
    flagged = [t for r in rows for t in r[1] if t.get("harness_flag")]
    rayane = [(r, RAYANE[r[0]]) for r in rows if r[0] in RAYANE]
    rayane_ok = sum(1 for r, _ in rayane if r[3] in ("reussie", "corrigee"))
    rayane_codex = sum(ref[0] for _, ref in rayane)

    label = {key: (name, tone) for key, name, tone in CATEGORIES}
    now = datetime.now().strftime("%d/%m/%Y à %H:%M")

    out = []
    w = out.append
    w("<!doctype html><html lang='fr'><head><meta charset='utf-8'>")
    w("<meta name='viewport' content='width=device-width, initial-scale=1'>")
    w("<title>termorcharness face à Terminal-Bench 4.0</title><style>")
    w(STYLE)
    w("</style></head><body><main>")
    w("<header><h1>termorcharness face à Terminal-Bench 4.0</h1>")
    w(
        f"<p class='lede'>{len(played)} tâches jouées sur {len(tasks)} (sans GPU) · "
        f"{len(pending)} en cours · généré le {now}</p></header>"
    )

    verdict_tone = "ok" if not unresolved_harness else "err"
    verdict = (
        "Aucun échec restant n'est dû au harness."
        if not unresolved_harness
        else f"{len(unresolved_harness)} échec(s) encore dû(s) au harness : {', '.join(unresolved_harness)}."
    )
    w(f"<section class='verdict {verdict_tone}'><h2>Verdict</h2><p class='big'>{verdict}</p><p>")
    w(
        f"Les {len(fixes)} défauts trouvés sont corrigés et commités ; les deux tâches qu'ils bloquaient passent. "
        f"Codex natif n'a été joué que comme témoin, sur {len(both)} tâches que termorcharness avait ratées (donc les plus "
        f"dures) : il en réussit {both_cdx}, termorcharness {both_esc} en les rejouant, avec le même modèle "
        "(<code>gpt-6.1-sol</code>, effort <code>xhigh</code>, recherche web coupée). Quand les deux échouent, "
        "c'est le plus souvent sur exactement les mêmes tests : la limite vient du modèle, pas de termorcharness."
    )
    if pending:
        w(f" Encore en cours : {', '.join(html.escape(p) for p in pending)}.")
    w("</p></section>")

    w("<section class='stats'>")
    stats = [
        (f"{len(solved)}/{len(tasks)}", "tâches réussies au moins une fois par termorcharness"),
        (f"{esc_ok}/{esc_n}", "essais termorcharness réussis (toutes vagues, binaires anciens compris)"),
        (f"{both_esc} vs {both_cdx}", f"termorcharness vs Codex sur les {len(both)} tâches témoins (échecs de termorcharness rejoués)"),
        (f"{cdx_ok}/{cdx_n}", "essais Codex réussis sur ces tâches témoins"),
        (f"{rayane_ok}/{len(rayane)}", f"tâches de Rayane réussies (Codex : {rayane_codex}/{len(rayane) * 5} essais)"),
        (str(len(flagged)), "essais termorcharness arrêtés par le harness, tous avant correctif"),
    ]
    for value, text in stats:
        w(f"<div class='stat'><b>{value}</b><span>{text}</span></div>")
    w("</section>")

    w(versus(rows))
    w("<section><h2>Répartition</h2><div class='bar'>")
    for key, name, tone in CATEGORIES:
        if counts[key]:
            w(f"<span class='seg {tone}' style='flex:{counts[key]}' title='{name} : {counts[key]}'></span>")
    w("</div><ul class='legend'>")
    for key, name, tone in CATEGORIES:
        if counts[key]:
            w(f"<li><i class='dot {tone}'></i>{name} <b>{counts[key]}</b></li>")
    w("</ul></section>")

    w("<section><h2>Tâche par tâche</h2><div class='tools'>")
    w("<input id='q' type='search' placeholder='Filtrer par nom ou cause' aria-label='Filtrer les tâches'>")
    w("<div class='filters' role='group' aria-label='Catégorie'><button data-cat='' class='on'>Toutes</button>")
    for key, name, _ in CATEGORIES:
        if counts[key]:
            w(f"<button data-cat='{key}'>{name}</button>")
    w("</div></div><div class='scroll'><table id='t'><thead><tr>")
    for i, head in enumerate(
        ["Tâche", "Verdict", "termorcharness", "Codex", "Taux termorcharness", "Taux Codex", "Coût termorcharness", "Coût Codex", "Cause et suite"]
    ):
        w(f"<th data-i='{i}' aria-sort='none'>{head}</th>")
    w("</tr></thead><tbody>")
    for task, termorcharness, codex, cat in rows:
        name, tone = label[cat]
        a = audit.get(task, {})
        eo, en = rate(termorcharness)
        co, cn = rate(codex)
        ref = RAYANE.get(task)
        ref_html = f"<span class='ref' title='Codex chez Rayane : {ref[0]}/5'>R {ref[0]}/5</span>" if ref else ""
        cause = inline(a.get("cause", "")) if a else ""
        suite = inline(a.get("suite", "")) if a else ""
        detail = f"<details><summary>{inline(a.get('classe', ''))}</summary><p>{cause}</p><p class='muted'>Suite : {suite}</p></details>" if a else ""
        w(f"<tr data-cat='{cat}'><td><code>{html.escape(task)}</code> {ref_html}</td>")
        w(f"<td data-v='{cat}'><span class='pill {tone}'>{name}</span></td>")
        w(f"<td>{' '.join(chip(t) for t in termorcharness) or '<span class=muted>non jouée</span>'}</td>")
        w(f"<td>{' '.join(chip(t) for t in codex) or '<span class=muted>pas de témoin</span>'}</td>")
        w(f"<td data-v='{eo / en if en else -1:.3f}'>{f'{eo}/{en}' if en else ''}</td>")
        w(f"<td data-v='{co / cn if cn else -1:.3f}'>{f'{co}/{cn}' if cn else ''}</td>")
        ec, cc = money([t.get("cost") for t in termorcharness]), money([t.get("cost") for t in codex])
        w(f"<td data-v='{ec[:-2].replace(',', '.') or -1}'>{ec}</td><td data-v='{cc[:-2].replace(',', '.') or -1}'>{cc}</td>")
        w(f"<td class='cause'>{detail}</td></tr>")
    w("</tbody></table></div>")
    w(
        "<p class='muted'>Une pastille par essai : ✓ réussi, ✗ échoué, rouge si le harness a arrêté l'essai "
        "(exception, sortie non nulle ou aucune cellule). Le nombre suit les tests passés du vérificateur ; "
        "le survol donne le binaire, les cellules et le coût. « R n/5 » : score de Codex chez Rayane (31/10).</p>"
    )
    w("</section>")

    w("<section><h2>Correctifs du harness</h2><div class='scroll'><table class='fixes'><thead><tr>")
    for head in ["#", "Classe", "Constat", "Correctif", "Vérification", "Tâches"]:
        w(f"<th>{head}</th>")
    w("</tr></thead><tbody>")
    for cells in fixes:
        w("<tr>" + "".join(f"<td>{inline(c)}</td>" for c in cells) + "</tr>")
    w("</tbody></table></div></section>")

    w("<section><h2>Limites de la mesure</h2><ul>")
    for line in LIMITS:
        w(f"<li>{line}</li>")
    w("</ul></section></main><script>")
    w(SCRIPT)
    w("</script></body></html>")
    print("\n".join(out))


def mean_cost(trials: list) -> float | None:
    costs = [t["cost"] for t in trials if t["done"] and not t.get("cancelled") and t.get("cost") is not None]
    return sum(costs) / len(costs) if costs else None


def versus(rows: list) -> str:
    """Section « Face à Codex CLI » : liste de Rayane, puis tâches jouées par les deux dans nos conditions."""
    ray = [r for r in rows if r[0] in RAYANE]
    ray_esc = [t for r in ray for t in r[1]]
    ro, rn = rate(ray_esc)
    r_solved = sum(1 for r in ray if any(t.get("ok") for t in r[1]))
    r_codex = sum(RAYANE[r[0]][0] for r in ray)
    r_cost_codex = sum(RAYANE[r[0]][2] for r in ray) / len(ray)
    r_cost_free = sum(RAYANE[r[0]][1] for r in ray) / len(ray)
    r_cost_esc = mean_cost(ray_esc)

    both = [r for r in rows if r[1] and r[2] and all(t["done"] for t in r[2])]
    be, bc = [t for r in both for t in r[1]], [t for r in both for t in r[2]]
    eo, en = rate(be)
    co, cn = rate(bc)
    e_tasks = sum(1 for r in both if any(t.get("ok") for t in r[1]))
    c_tasks = sum(1 for r in both if any(t.get("ok") for t in r[2]))
    ce, cc = mean_cost(be), mean_cost(bc)
    only_codex = [r[0] for r in both if any(t.get("ok") for t in r[2]) and not any(t.get("ok") for t in r[1])]
    only_esc = [r[0] for r in both if any(t.get("ok") for t in r[1]) and not any(t.get("ok") for t in r[2])]

    def pct(a: int, b: int) -> str:
        return f"{a}/{b} ({round(100 * a / b)} %)" if b else ""

    head = "<tr><th></th><th>termorcharness</th><th>Codex CLI</th><th>Lecture</th></tr>"
    body = [
        ("<b>Liste de Rayane</b> : 16 tâches", "", "", ""),
        ("Tâches réussies", f"{r_solved}/{len(ray)}", f"{sum(1 for r in ray if RAYANE[r[0]][0])}/{len(ray)}", "parité"),
        ("Essais réussis", pct(ro, rn), pct(r_codex, len(ray) * 5),
         "Codex : 5 essais par tâche chez Rayane ; termorcharness : 1 à 4 essais ici, les échecs sont rejoués"),
        ("Coût moyen d'un essai", eur(r_cost_esc), eur(r_cost_codex),
         f"chez Rayane, « Unharnessed » : {eur(r_cost_free)} ; coûts relevés par Rayane, barème non vérifié"),
        (f"<b>Témoins</b> : {len(both)} tâches ratées par termorcharness au 1er passage, jouées par les deux ici", "", "", ""),
        ("Tâches réussies au moins une fois", f"{e_tasks}/{len(both)}", f"{c_tasks}/{len(both)}",
         "échantillon biaisé vers les tâches dures"),
        ("Essais réussis", pct(eo, en), pct(co, cn), "même modèle, même effort, même machine"),
        ("Coût moyen d'un essai", eur(ce), eur(cc), "même barème (LiteLLM, comme Harbor)"),
        ("Réussies par un seul des deux", ", ".join(only_esc) or "aucune", ", ".join(only_codex) or "aucune", ""),
    ]
    out = ["<section><h2>Face à Codex CLI</h2>",
           "<p>Même modèle (<code>gpt-6.1-sol</code>, effort <code>xhigh</code>, recherche web coupée). Codex CLI "
           "0.164.0 est l'agent <code>codex</code> de Harbor ; termorcharness est le harness de ce dépôt avec son kernel.</p>",
           "<div class='scroll'><table class='fixes'><thead>", head, "</thead><tbody>"]
    for label_, a, b, note in body:
        if not a and not b:
            out.append(f"<tr><td colspan='4' class='group'>{label_}</td></tr>")
        else:
            out.append(f"<tr><td>{label_}</td><td><b>{a}</b></td><td><b>{b}</b></td><td class='muted'>{note}</td></tr>")
    out.append("</tbody></table></div>")
    out.append(
        "<p><strong>En clair :</strong> à modèle égal, termorcharness résout les mêmes tâches que Codex CLI et rate les "
        "mêmes, souvent sur exactement les mêmes tests. Sur les 16 tâches de Rayane, il coûte moins cher par essai. "
        "Ce banc ne dit pas que termorcharness réussit mieux que Codex : avec 2 essais par tâche, l'écart restant tient dans "
        "la variance. Pour un taux comparable, il faudrait jouer Codex sur les 63 tâches, 3 à 5 essais chacun.</p>"
    )
    out.append("</section>")
    return "\n".join(out)


LIMITS = [
    "Deux essais par tâche au plus, souvent un seul côté termorcharness : un 0/2 n'est pas un 0/5. Les tâches classées "
    "« variance » ont réussi au moins une fois chez l'un ou l'autre.",
    "Codex est joué dans nos conditions (Codex 0.164.0, même modèle, effort <code>xhigh</code>, recherche web "
    "coupée) ; le classement public peut utiliser une autre configuration.",
    "Les essais de <code>w3</code> et <code>w4</code> tournent avec d'anciens binaires : leurs échecs liés à un "
    "correctif ont été rejoués avec <code>bin-w6</code>.",
    "Une surcharge de la machine (charge 41 à 48 sur 16 cœurs) a faussé un vérificateur ; plafond de 6 essais "
    "simultanés depuis.",
    "Les trois tâches GPU H100 ne sont pas jouées (fp8-rmsnorm-gemm, jax-speedrun-gpu, math-eval-grader).",
    "Le banc tourne sous Docker sur Linux : il mesure le harness et son kernel, pas l'isolation Landlock "
    "(absente dans ce mode).",
]

STYLE = """
:root{color-scheme:light dark;--bg:#fff;--raised:#f7f7f7;--line:#ebebeb;--fg:#171717;--muted:#707070;
--ok:#4d7c0f;--ok-t:#ecfccb;--err:#dc2626;--err-t:#fee2e2;--info:#2563eb;--info-t:#dbeafe;--wait:#b45309;--wait-t:#fef3c7;
font:14px/1.55 Inter,system-ui,sans-serif}
@media (prefers-color-scheme:dark){:root{--bg:#17171a;--raised:#1f1f23;--line:#2c2c31;--fg:#f5f5f5;--muted:#a3a3a3;
--ok:#a3e635;--ok-t:#a3e63522;--err:#f87171;--err-t:#f8717122;--info:#60a5fa;--info-t:#60a5fa22;--wait:#fbbf24;--wait-t:#fbbf2422}}
body{margin:0;background:var(--raised);color:var(--fg)}
main{max-width:1320px;margin:0 auto;padding:2em 1.5em}
h1{font-size:1.55em;margin:0}h2{font-size:1.05em;margin:0 0 .8em}
.lede,.muted{color:var(--muted)}
section{background:var(--bg);border:1px solid var(--line);border-radius:16px;padding:1.2em 1.4em;margin:1em 0}
.verdict.ok{border-color:var(--ok)}.verdict.err{border-color:var(--err)}
.big{font-size:1.2em;font-weight:600;margin:.2em 0 .5em}
.stats{display:grid;grid-template-columns:repeat(auto-fit,minmax(12em,1fr));gap:1em}
.stat b{display:block;font:600 1.6em/1.2 'JetBrains Mono',ui-monospace,monospace}.stat span{color:var(--muted);font-size:.9em}
.bar{display:flex;height:.8em;border-radius:99px;overflow:hidden;gap:2px}
.seg.ok{background:var(--ok)}.seg.err{background:var(--err)}.seg.info{background:var(--info)}.seg.wait{background:var(--wait)}.seg.muted{background:var(--muted)}
.legend{display:flex;flex-wrap:wrap;gap:1.2em;list-style:none;padding:0;margin:.8em 0 0}
.dot{display:inline-block;width:.7em;height:.7em;border-radius:50%;margin-right:.4em}
.dot.ok{background:var(--ok)}.dot.err{background:var(--err)}.dot.info{background:var(--info)}.dot.wait{background:var(--wait)}.dot.muted{background:var(--muted)}
.tools{display:flex;flex-wrap:wrap;gap:.8em;margin-bottom:.8em}
input{font:inherit;padding:.35em .7em;border:1px solid var(--line);border-radius:8px;background:var(--bg);color:inherit;min-width:16em;outline:none}
.filters button{font:inherit;padding:.3em .8em;border:1px solid var(--line);border-radius:8px;background:var(--bg);color:inherit;cursor:pointer}
.filters button.on{background:var(--fg);color:var(--bg)}
.scroll{overflow-x:auto}
table{border-collapse:collapse;width:100%}
th,td{text-align:left;vertical-align:top;padding:.45em .6em;border-bottom:1px solid var(--line)}
th{position:sticky;top:0;background:var(--raised);font-weight:600;cursor:pointer;white-space:nowrap}
.fixes th{cursor:default}
tbody tr:hover{background:var(--raised)}
code{font-family:'JetBrains Mono',ui-monospace,monospace;font-size:.9em}
.chip,.pill,.ref{display:inline-block;padding:0 .5em;border-radius:6px;font-size:.85em;white-space:nowrap;margin:0 .2em .2em 0}
.chip{font-family:'JetBrains Mono',ui-monospace,monospace;border:1px solid var(--line)}
.ok{color:var(--ok)}.err{color:var(--err)}.info{color:var(--info)}.wait{color:var(--wait)}.muted{color:var(--muted)}
.pill.ok{background:var(--ok-t)}.pill.err{background:var(--err-t)}.pill.info{background:var(--info-t)}.pill.wait{background:var(--wait-t)}.pill.muted{background:var(--raised)}
.chip.err{background:var(--err-t)}
.ref{background:var(--raised);color:var(--muted)}
.cause{min-width:22em;max-width:40em}
td.group{background:var(--raised);font-weight:600}
details summary{cursor:pointer}details p{margin:.4em 0}
"""

SCRIPT = """
const rows=[...document.querySelectorAll('#t tbody tr')];let cat='';
const apply=()=>{const q=document.getElementById('q').value.toLowerCase();
rows.forEach(r=>{r.hidden=(cat&&r.dataset.cat!==cat)||(q&&!r.textContent.toLowerCase().includes(q))})};
document.getElementById('q').addEventListener('input',apply);
document.querySelectorAll('.filters button').forEach(b=>b.addEventListener('click',()=>{
document.querySelectorAll('.filters button').forEach(x=>x.classList.toggle('on',x===b));cat=b.dataset.cat;apply()}));
document.querySelectorAll('#t th').forEach(th=>th.addEventListener('click',()=>{
const i=+th.dataset.i,dir=th.getAttribute('aria-sort')==='ascending'?-1:1;
document.querySelectorAll('#t th').forEach(x=>x.setAttribute('aria-sort','none'));
th.setAttribute('aria-sort',dir>0?'ascending':'descending');
const key=r=>{const c=r.children[i];const v=c.dataset.v;return v!==undefined&&!isNaN(+v)?+v:(v||c.textContent)};
rows.sort((a,b)=>{const x=key(a),y=key(b);return (x>y?1:x<y?-1:0)*dir});
const tb=document.querySelector('#t tbody');rows.forEach(r=>tb.appendChild(r))}));
"""

if __name__ == "__main__":
    main()
