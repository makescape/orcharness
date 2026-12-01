"""Common result format (PRD 00) and comparison report (PRD 04).

    python3 -I bench/bench_results.py collect <leanharness|termorcharness> <harbor job dir> > results.jsonl
    python3 -I bench/bench_results.py report <a.jsonl> <b.jsonl> > rapport.md
    python3 -I bench/bench_results.py repro <run1.jsonl> <run2.jsonl>

One JSON line per trial: harness, task_id, success, turns, input_tokens, output_tokens,
cache_read_tokens, cache_write_tokens, cost_usd, duration_s, tool_errors, plus `journal`
(path of the trial's journal) and `infra_error` (Harbor exception, null when none).
`input_tokens` counts uncached input only, as the Messages API reports it.
Standard library only: runs with any Python 3.10+.
"""

import json
import math
import sqlite3
import statistics
import sys
from contextlib import closing
from datetime import datetime
from pathlib import Path

HARNESSES = ("leanharness", "termorcharness")
FIELDS = ("harness", "task_id", "success", "turns", "input_tokens", "output_tokens",
          "cache_read_tokens", "cache_write_tokens", "cost_usd", "duration_s", "tool_errors")
# $ per million tokens: (input, cache read, cache write 5 min, output). Same figures as
# termorcharness (crates/termorcharness-core/src/harness/budget/prices.rs, read 2026-11-26),
# so both harnesses are priced alike. An unknown model is never guessed: cost null.
PRICES = {"claude-opus-5-5": (4.0, 0.20, 5.0, 20.0)}
LEAN_JOURNAL = "leanharness.jsonl"
# Harbor's exceptions that say the infrastructure, not the harness, ended a trial (the list of
# codeharness-tbench/bilan.py), plus any exception without a verifier reward. A time limit
# (AgentTimeoutError) is the harness's: its trial keeps its verifier reward and stays in.
INFRASTRUCTURE = {"AgentSetupTimeoutError", "EnvironmentStartTimeoutError", "NonZeroAgentExitCodeError"}
TERMORCH_JOURNAL = "journal.sqlite3"


def cost_usd(model: str | None, input_tokens, cache_read, cache_write, output) -> float | None:
    rates = PRICES.get((model or "").rsplit("/", 1)[-1])
    if rates is None or None in (input_tokens, cache_read, cache_write, output):
        return None
    tokens = (input_tokens, cache_read, cache_write, output)
    return sum(n * rate for n, rate in zip(tokens, rates)) / 1e6


def lean_totals(lines: list[dict]) -> dict:
    """Totals of a leanharness journal, from its per-turn lines: a trial cut by the time
    limit has no `summary` line, its turns still count."""
    turns = [r for r in lines if r.get("role") == "assistant"]
    total = lambda key: sum(r.get(key) or 0 for r in turns)  # noqa: E731
    summary = next((r for r in lines if r.get("role") == "summary"), {})
    return {
        "turns": len(turns),
        "input_tokens": total("input_tokens"),
        "output_tokens": total("output_tokens"),
        "cache_read_tokens": total("cache_read_tokens"),
        "cache_write_tokens": total("cache_write_tokens"),
        "tool_errors": sum(1 for r in lines if r.get("role") == "tool" and r.get("is_error")),
        "stop": summary.get("stop"),
    }


def read_jsonl(path: Path) -> list[dict]:
    """A trial killed at its time limit may leave its last line cut: that line alone is dropped.
    Split on "\n" only: `splitlines` also splits on U+2028, which JSON strings may hold raw."""
    lines = [line for line in path.read_text(encoding="utf-8").split("\n") if line.strip()]
    records = [json.loads(line) for line in lines[:-1]]
    try:
        records += [json.loads(line) for line in lines[-1:]]
    except json.JSONDecodeError:
        pass
    return records


def termorch_totals(journal: Path) -> dict:
    """termorcharness's own count (budget.usage, as its Harbor agent reads it), its API
    requests (engine.claude.request) and its failed kernel cells (run_code)."""
    with closing(sqlite3.connect(journal.resolve().as_uri() + "?mode=ro", uri=True)) as db:
        rows = lambda kind: [json.loads(r[0]) for r in db.execute(  # noqa: E731
            "SELECT payload FROM events WHERE kind = ? ORDER BY seq", (kind,))]
        usage = rows("budget.usage")
        models = [m for r in usage for m in r.get("models") or []]
        total = lambda *keys: sum(m.get(k, 0) for m in models for k in keys)  # noqa: E731
        priced = usage and usage[-1].get("priced") is True and isinstance(usage[-1].get("usd"), (int, float))
        return {
            "turns": len(rows("engine.claude.request")),
            "input_tokens": total("input"),
            "output_tokens": total("output"),
            "cache_read_tokens": total("cacheRead"),
            "cache_write_tokens": total("cacheWrite", "cacheWriteLong"),
            "tool_errors": sum(1 for r in rows("kernel.result") if (r.get("outcome") or {}).get("status") != "ok"),
            "cost_usd": float(usage[-1]["usd"]) if priced else None,
        }


def seconds(execution: dict | None) -> float | None:
    if not execution or not execution.get("started_at") or not execution.get("finished_at"):
        return None
    parse = lambda s: datetime.fromisoformat(s.replace("Z", "+00:00"))  # noqa: E731
    return (parse(execution["finished_at"]) - parse(execution["started_at"])).total_seconds()


def collect(harness: str, job: Path) -> list[dict]:
    """One common-format line per Harbor trial of `job` (`<task>__<id>/result.json`)."""
    if harness not in HARNESSES:
        raise ValueError(f"harness: one of {HARNESSES}, not {harness!r}")
    lines = []
    for result_file in sorted(job.glob("*__*/result.json")):
        result = json.loads(result_file.read_text())
        agent_dir = result_file.parent / "agent"
        model = ((result.get("config") or {}).get("agent") or {}).get("model_name")
        reward = ((result.get("verifier_result") or {}).get("rewards") or {}).get("reward")
        exception = (result.get("exception_info") or {}).get("exception_type")
        line = {
            "harness": harness,
            "task_id": (result.get("task_name") or result_file.parent.name.split("__")[0]).split("/")[-1],
            "success": reward == 1,
            "turns": None, "input_tokens": None, "output_tokens": None,
            "cache_read_tokens": None, "cache_write_tokens": None, "cost_usd": None,
            "duration_s": seconds(result.get("agent_execution")),
            "tool_errors": None,
            "journal": None,
            # Without a verifier reward (Docker failure, cancelled job), the harness was not judged.
            "infra_error": exception if exception in INFRASTRUCTURE or (exception and reward is None) else None,
        }
        if harness == "leanharness" and (agent_dir / LEAN_JOURNAL).is_file():
            journal = agent_dir / LEAN_JOURNAL
            totals = lean_totals(read_jsonl(journal))
            totals.pop("stop")
            totals["cost_usd"] = cost_usd(model, totals["input_tokens"], totals["cache_read_tokens"],
                                          totals["cache_write_tokens"], totals["output_tokens"])
            line.update(totals, journal=str(journal))
        elif harness == "leanharness":
            # leanharness never started (ancestor guard 97, usage error 2, binary not runnable):
            # not a model failure. Its reason is in agent/leanharness.txt.
            line["infra_error"] = line["infra_error"] or "NoJournal"
        elif harness == "termorcharness" and (agent_dir / TERMORCH_JOURNAL).is_file():
            journal = agent_dir / TERMORCH_JOURNAL
            line.update(termorch_totals(journal), journal=str(journal))
        lines.append(line)
    return lines


def percentile(values: list, p: float):
    """Nearest rank: the smallest value with at least p % of the values at or below it."""
    values = sorted(v for v in values if v is not None)
    if not values:
        return None
    return values[max(0, math.ceil(p / 100 * len(values)) - 1)]


def fmt(value, digits=0) -> str:
    if value is None:
        return "n/d"
    return f"{value:,.{digits}f}".replace(",", " ")


def summary(lines: list[dict]) -> dict:
    passed = [r for r in lines if r["success"]]
    costs = [r["cost_usd"] for r in lines]
    total_cost = None if not lines or None in costs else sum(costs)
    out = {
        "tasks": len(lines),
        "passed": len(passed),
        "rate": 100 * len(passed) / len(lines) if lines else None,
        "total_cost": total_cost,
        "cost_per_success": total_cost / len(passed) if total_cost is not None and passed else None,
    }
    for key in ("turns", "input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens",
                "cost_usd", "duration_s", "tool_errors"):
        values = [r[key] for r in lines]
        present = [v for v in values if v is not None]
        out[key] = (statistics.median(present) if present else None, percentile(values, 90))
    return out


def tokens(line: dict) -> int:
    return sum(line[k] or 0 for k in ("input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens"))


def gap(a: dict, b: dict) -> tuple:
    """A different verdict first, then the largest difference of total tokens."""
    return (a["success"] != b["success"], abs(tokens(a) - tokens(b)))


def report(runs: list[list[dict]]) -> str:
    by = {}
    for lines in runs:
        for line in lines:
            by.setdefault(line["harness"], {})[line["task_id"]] = line
    harnesses = [h for h in HARNESSES if h in by] + sorted(h for h in by if h not in HARNESSES)
    if len(harnesses) != 2:
        raise ValueError(f"report: two harnesses expected, found {harnesses}")
    a, b = harnesses
    # Same tasks, without an infrastructure error on either side: the fair comparison.
    shared = sorted(t for t in by[a] if t in by[b] and not by[a][t]["infra_error"] and not by[b][t]["infra_error"])
    excluded = sorted((set(by[a]) | set(by[b])) - set(shared))
    if not shared:
        raise ValueError(f"report: no task judged for both harnesses ({len(excluded)} excluded: "
                         "infrastructure error or played by one side only)")
    stats = {h: summary([by[h][t] for t in shared]) for h in harnesses}
    out = [
        "# Banc de comparaison leanharness / termorcharness",
        "",
        f"Tâches comparées : {len(shared)} (jouées par les deux harness sans erreur d'infrastructure).",
    ]
    if excluded:
        out.append(f"Tâches exclues : {len(excluded)} ({', '.join(excluded)}).")
    out += ["", "## Résultats agrégés", "", f"| Mesure | {a} | {b} |", "| --- | --- | --- |"]
    row = lambda label, f: out.append(f"| {label} | {f(stats[a])} | {f(stats[b])} |")  # noqa: E731
    row("Réussite", lambda s: f"{s['passed']}/{s['tasks']} ({fmt(s['rate'], 1)} %)")
    row("Coût total ($)", lambda s: fmt(s["total_cost"], 2))
    row("Coût par tâche réussie ($)", lambda s: fmt(s["cost_per_success"], 2))
    for key, label, digits in (
        ("turns", "Tours", 0), ("input_tokens", "Jetons d'entrée", 0), ("output_tokens", "Jetons de sortie", 0),
        ("cache_read_tokens", "Jetons de cache lus", 0), ("cache_write_tokens", "Jetons de cache écrits", 0),
        ("cost_usd", "Coût par tâche ($)", 2), ("duration_s", "Durée (s)", 0), ("tool_errors", "Erreurs d'outil", 0),
    ):
        row(f"{label} : médiane / p90", lambda s: f"{fmt(s[key][0], digits)} / {fmt(s[key][1], digits)}")
    out += ["", "Erreurs d'outil : non comparables d'un harness à l'autre. leanharness compte chaque commande "
            "bash sortie en erreur ou coupée (un `grep` sans résultat compte) ; termorcharness, chaque cellule "
            "`run_code` dont le code Python a levé une exception.",
            "", "## Les 5 tâches au plus gros écart", "",
            "Ordre : verdict différent d'abord, puis plus grand écart de jetons totaux.", "",
            f"| Tâche | Réussite {a} / {b} | Jetons {a} / {b} | Tours {a} / {b} | Journal {a} | Journal {b} |",
            "| --- | --- | --- | --- | --- | --- |"]
    verdict = lambda r: "oui" if r["success"] else "non"  # noqa: E731
    for task in sorted(shared, key=lambda t: gap(by[a][t], by[b][t]), reverse=True)[:5]:
        x, y = by[a][task], by[b][task]
        out.append(f"| {task} | {verdict(x)} / {verdict(y)} | {fmt(tokens(x))} / {fmt(tokens(y))} | "
                   f"{fmt(x['turns'])} / {fmt(y['turns'])} | `{x['journal'] or 'absent'}` | `{y['journal'] or 'absent'}` |")
    return "\n".join(out) + "\n"


def repro(first: list[dict], second: list[dict]) -> tuple[bool, str]:
    """Two runs of the same harness agree when, on the tasks both judged (no infrastructure
    error), their successes differ by one task at most."""
    harnesses = [{r["harness"] for r in run} for run in (first, second)]
    if any(len(h) != 1 for h in harnesses) or harnesses[0] != harnesses[1]:
        return False, f"harness : un seul et le même attendu des deux côtés, trouvé {harnesses}"
    valid = [{r["task_id"]: r for r in run if not r["infra_error"]} for run in (first, second)]
    common = sorted(set(valid[0]) & set(valid[1]))
    if not common:
        return False, "aucune tâche jugée dans les deux exécutions"
    a, b = (sum(1 for t in common if run[t]["success"]) for run in valid)
    return abs(a - b) <= 1, f"réussites sur {len(common)} tâches communes : {a} puis {b} (écart {abs(a - b)}, tolérance 1)"


def main(argv: list[str]) -> int:
    if len(argv) == 3 and argv[0] == "collect":
        for line in collect(argv[1], Path(argv[2])):
            print(json.dumps(line, ensure_ascii=False))
        return 0
    if len(argv) == 3 and argv[0] == "report":
        try:
            text = report([read_jsonl(Path(p)) for p in argv[1:]])
        except ValueError as e:
            print(e, file=sys.stderr)
            return 1
        sys.stdout.write(text)
        return 0
    if len(argv) == 3 and argv[0] == "repro":
        ok, message = repro(read_jsonl(Path(argv[1])), read_jsonl(Path(argv[2])))
        print(message)
        return 0 if ok else 1
    print(__doc__.split("\n\n")[1], file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
