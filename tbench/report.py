"""Terminal-Bench report: Harbor jobs side by side, task by task.

    ~/.local/share/uv/tools/harbor/bin/python tbench/report.py \\
        poc-testing-tmp/tbench/jobs/<job> [<job>…] > report.md

Each trial counts once: reward (1 = the verifier passed), API-equivalent cost
(LiteLLM prices, as Harbor computes them for Codex), tokens and agent time.
RAYANE is the table of the tweet of 31/10/2026 (Unharnessed, 5 attempts per
task), kept as an outside reference for the 16 tasks it lists.
"""

import json
import sys
from collections import defaultdict
from datetime import datetime
from pathlib import Path

# task: (Sol 6.1 Codex successes out of 5, Unharnessed cost $, Sol 6.1 Codex cost $)
RAYANE = {
    "biped-contact-dynamics": (4, 1.52, 2.83),
    "cad-model": (5, 0.26, 0.35),
    "coq-block-bound": (5, 0.47, 0.57),
    "embedding-drift-monitor": (5, 0.58, 0.79),
    "fin-saccr-rwa": (5, 0.85, 1.36),
    "formal-crypto": (5, 0.66, 1.18),
    "heat-pump-warranty": (5, 0.53, 0.69),
    "ks-solver-cpp": (4, 0.98, 4.47),
    "layout-config-recreation2": (5, 0.34, 0.53),
    "legacy-utility-triage": (5, 0.75, 1.62),
    "mp-checkpoint-consolidation": (5, 0.65, 1.00),
    "mvcc-lsm-compaction": (5, 0.24, 0.32),
    "payments-pipeline-fix": (4, 1.28, 1.56),
    "pretrain-shard-corruption": (5, 0.66, 3.03),
    "satb-audio-transcription": (5, 0.46, 0.79),
    "session-window-debug": (4, 0.40, 0.44),
}


def seconds(execution: dict | None) -> float | None:
    if not execution or not execution.get("started_at") or not execution.get("finished_at"):
        return None
    start = datetime.fromisoformat(execution["started_at"].replace("Z", "+00:00"))
    end = datetime.fromisoformat(execution["finished_at"].replace("Z", "+00:00"))
    return (end - start).total_seconds()


def trials(job: Path):
    for result in sorted(job.glob("*/result.json")):
        r = json.loads(result.read_text())
        config = r.get("config") or {}
        agent = (config.get("agent") or {}).get("import_path") or (config.get("agent") or {}).get("name")
        task = r.get("task_name") or result.parent.name.split("__")[0]
        task = task.split("/")[-1]
        a = r.get("agent_result") or {}
        rewards = (r.get("verifier_result") or {}).get("rewards") or {}
        yield {
            "agent": "termorcharness" if agent and "termorcharness" in agent else (agent or "?"),
            "task": task,
            "reward": rewards.get("reward"),
            "cost": a.get("cost_usd"),
            "input": a.get("n_input_tokens"),
            "cached": a.get("n_cache_tokens"),
            "output": a.get("n_output_tokens"),
            "seconds": seconds(r.get("agent_execution")),
            "error": (r.get("exception_info") or {}).get("exception_type"),
        }


def money(value):
    return "—" if value is None else f"{value:.2f} $".replace(".", ",")


def main(jobs: list[str]) -> None:
    by = defaultdict(lambda: defaultdict(list))
    for job in jobs:
        for trial in trials(Path(job)):
            by[trial["agent"]][trial["task"]].append(trial)
    agents = sorted(by, key=lambda a: (a != "termorcharness", a))
    tasks = sorted({t for a in agents for t in by[a]})
    head = ["Tâche"]
    for agent in agents:
        head += [f"{agent} réussite", f"{agent} coût", f"{agent} durée"]
    head += ["Rayane : Codex /5", "Rayane : coût Unharnessed", "Rayane : coût Codex"]
    print("| " + " | ".join(head) + " |")
    print("|" + " --- |" * len(head))
    for task in tasks:
        row = [task]
        for agent in agents:
            runs = by[agent].get(task, [])
            if not runs:
                row += ["—", "—", "—"]
                continue
            passed = sum(1 for t in runs if t["reward"] == 1)
            errors = sum(1 for t in runs if t["error"])
            costs = [t["cost"] for t in runs if t["cost"] is not None]
            times = [t["seconds"] for t in runs if t["seconds"] is not None]
            row += [
                f"{passed}/{len(runs)}" + (f" ({errors} erreur)" if errors else ""),
                money(sum(costs) / len(costs)) if costs else "—",
                f"{sum(times) / len(times) / 60:.1f} min".replace(".", ",") if times else "—",
            ]
        ref = RAYANE.get(task)
        row += [f"{ref[0]}/5", money(ref[1]), money(ref[2])] if ref else ["—", "—", "—"]
        print("| " + " | ".join(row) + " |")
    print()
    # Fair comparison: tasks every agent played without an infrastructure error.
    shared = [
        task for task in tasks
        if all(by[a].get(task) and not any(t["error"] for t in by[a][task]) for a in agents)
    ]
    if len(agents) > 1:
        print(f"Sur les {len(shared)} tâches jouées par chaque moteur sans erreur d'infrastructure :")
        for agent in agents:
            runs = [t for task in shared for t in by[agent][task]]
            passed = sum(1 for t in runs if t["reward"] == 1)
            cost = sum(t["cost"] or 0 for t in runs)
            time = sum(t["seconds"] or 0 for t in runs)
            print(
                f"- **{agent}** : {passed}/{len(runs)} réussis, {money(cost)}, "
                f"temps d'agent {time / 3600:.1f} h".replace(".", ",")
            )
        print()
        print("Tous les passages :")
    for agent in agents:
        runs = [t for task in tasks for t in by[agent].get(task, [])]
        passed = sum(1 for t in runs if t["reward"] == 1)
        cost = sum(t["cost"] or 0 for t in runs)
        time = sum(t["seconds"] or 0 for t in runs)
        tokens = sum((t["input"] or 0) + (t["output"] or 0) for t in runs)
        print(
            f"- **{agent}** : {passed}/{len(runs)} réussis, coût total {money(cost)}, "
            f"{tokens / 1e6:.1f} M jetons, temps d'agent {time / 3600:.1f} h".replace(".", ",")
        )


if __name__ == "__main__":
    main(sys.argv[1:])
