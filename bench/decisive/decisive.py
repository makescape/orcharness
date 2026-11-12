"""Decisive benchmark: plan, task selection, Harbor job status, estimate and the pre-registered analysis.

    python3 -I -B bench/decisive/decisive.py check-protocol <protocol.json>
    python3 -I -B bench/decisive/decisive.py get <protocol.json> <dotted.key>
    python3 -I -B bench/decisive/decisive.py plan <protocol.json> <phase> [--unavailable <arm,…>]
    python3 -I -B bench/decisive/decisive.py agent-options <protocol.json> <arm>
    python3 -I -B bench/decisive/decisive.py versions <campaign>/versions.json <name>=<version>…
    python3 -I -B bench/decisive/decisive.py tasks-tbench <protocol.json> <downloaded task dir>
    python3 -I -B bench/decisive/decisive.py select <protocol.json> <metadata.jsonl> <downloaded task dir>
    python3 -I -B bench/decisive/decisive.py pilot-tasks <protocol.json> <task list>
    python3 -I -B bench/decisive/decisive.py missing <jobs dir> <task list> <job>…
    python3 -I -B bench/decisive/decisive.py estimate <protocol.json>
    python3 -I -B bench/decisive/decisive.py analyze <protocol.json> <campaign dir> [--out <prefix>]

Standard library only, Python 3.9 (the macOS system interpreter). Reads Harbor trials the way
tbench/report.py does (`<job>/<trial>/result.json`) and `escape-harness bench` tables through their
```json escape-bench``` block. The decision rules are the ones in README.md; changing a number
here or in protocol.json after the first model run invalidates the pre-registration.
"""

from __future__ import annotations

import json
import math
import random
import re
import sys
from collections import defaultdict
from pathlib import Path, PurePosixPath

RUNNERS = {"temoin", "wave", "harbor-claude-code", "wave-claude", "usecase"}
# escape's review policy (`ReviewConfig.trigger`, crates/escape-core/src/harness/runtime/review.rs).
REVIEW_TRIGGERS = ("always", "on_failure", "manual")
# Runners that pass an arm's flags and review policy to tbench/escape_agent.py (wave.sh).
AGENT_RUNNERS = {"wave", "wave-claude"}
CORPORA = ("tbench", "modif")
ESCAPE_ENGINES = ("codex@escape", "claude@escape")


class ProtocolError(Exception):
    pass


# ---------------------------------------------------------------- protocol


def load_protocol(path: str | Path) -> dict:
    try:
        return json.loads(Path(path).read_text())
    except (OSError, ValueError) as error:
        raise ProtocolError(f"{path}: {error}") from error


def protocol_problems(p: dict) -> list:
    problems = []
    if p.get("format") != "escape-decisive/1":
        problems.append("format is not escape-decisive/1")
    claude = (p.get("models") or {}).get("claude") or {}
    # Repository rule (BENCH.md, 09/11/2026): Claude benchmarks use Opus at medium effort.
    if not str(claude.get("model", "")).startswith("claude-opus-") or claude.get("effort") != "medium":
        problems.append("Claude benchmarks require Opus at medium effort")
    # Owner's rule (12/11/2026): the latest installed engine programs, recorded per campaign.
    for pinned in ("codex", "claudeCode"):
        if pinned in (p.get("versions") or {}):
            problems.append(f"versions.{pinned}: engine programs are recorded per campaign, never pinned")
    if not isinstance(p.get("repeat"), int) or p["repeat"] < 1:
        problems.append("repeat must be a positive integer")
    ids = [a.get("id") for a in p.get("arms", [])]
    if len(ids) != len(set(ids)):
        problems.append("arm ids are not unique")
    for arm in p.get("arms", []):
        if arm.get("runner") not in RUNNERS:
            problems.append(f"arm {arm.get('id')}: unknown runner {arm.get('runner')}")
        for corpus in arm.get("corpora", []):
            if corpus not in p.get("corpora", {}):
                problems.append(f"arm {arm.get('id')}: unknown corpus {corpus}")
        if arm.get("blocked") and not all(g in p.get("gaps", {}) for g in arm["blocked"].split("+")):
            problems.append(f"arm {arm.get('id')}: gap {arm['blocked']} is not described in gaps")
        problems += agent_option_problems(arm)
    for name, contrasts in (p.get("contrasts") or {}).items():
        for c in contrasts:
            for role in ("treatment", "control"):
                if c.get(role) not in ids:
                    problems.append(f"{name}: unknown arm {c.get(role)}")
    # H3's review question is about a review of every candidate (README, H3): the treatment
    # pre-registers `always`, the control runs no review at all.
    by_id = {a.get("id"): a for a in p.get("arms", [])}
    for c in (p.get("contrasts") or {}).get("H3", []):
        if c.get("component") != "review":
            continue
        treatment, control = by_id.get(c.get("treatment"), {}), by_id.get(c.get("control"), {})
        if not treatment.get("blocked") and treatment.get("review") != "always":
            problems.append(f"H3 review: {c.get('treatment')} must pre-register the review trigger always")
        if control.get("review") or "runtime.verify=off" not in control.get("flags", []):
            problems.append(f"H3 review: {c.get('control')} must run without review (runtime.verify=off)")
    a = p.get("analysis") or {}
    for key in ("niMargin", "alphaOneSided", "bootstrap", "minValidPerTask", "maxInvalidShare",
                "maxExcludedTaskShare", "maxUnpricedShare", "h3MinEffect", "h3MaxIncrementalCostFactor"):
        if not isinstance(a.get(key), (int, float)):
            problems.append(f"analysis.{key} is missing")
    if isinstance(a.get("minValidPerTask"), int) and a["minValidPerTask"] > p.get("repeat", 0):
        problems.append("analysis.minValidPerTask exceeds repeat")
    return problems


def agent_option_problems(arm: dict) -> list:
    """An arm's flags and review policy, as wave.sh hands them to escape_agent.py."""
    problems = []
    flags, review = arm.get("flags", []), arm.get("review")
    if any("," in f or not f for f in flags):
        problems.append(f"arm {arm.get('id')}: a flag is empty or holds a comma")
    if review is not None:
        if review not in REVIEW_TRIGGERS:
            problems.append(f"arm {arm.get('id')}: review trigger {review!r} is not one of {REVIEW_TRIGGERS}")
        if arm.get("runner") not in AGENT_RUNNERS:
            problems.append(f"arm {arm.get('id')}: a review policy needs a runner of {sorted(AGENT_RUNNERS)}")
        if "runtime.verify=on" not in flags:
            problems.append(f"arm {arm.get('id')}: a review policy needs runtime.verify=on")
    return problems


def agent_options(p: dict, arm_id: str) -> list:
    """`NAME=value` for wave.sh: the arm's flags (FLAGS, comma-separated) and review trigger
    (REVIEW); nothing for an arm without them, whose command stays the one of before."""
    arm = arms_by_id(p).get(arm_id)
    if arm is None:
        raise ProtocolError(f"unknown arm {arm_id}")
    options = []
    if arm.get("flags") and arm.get("runner") in AGENT_RUNNERS:
        options.append("FLAGS=" + ",".join(arm["flags"]))
    if arm.get("review"):
        options.append(f"REVIEW={arm['review']}")
    return options


def review_invalid(arm: dict, meta) -> str | None:
    """Why a rewarded trial of an arm with a review policy is not a measure of it: no record
    of the policy, another trigger journaled, or (trigger `always`) a candidate verified
    without a reviewer session. A run that never reached a candidate (no verification) is
    scored, as the same run is in the arm without review. None when the trial counts."""
    review = arm.get("review")
    if not review:
        return None
    if not isinstance(meta, dict) or not all(isinstance(meta.get(k), int) for k in ("verifications", "reviews")):
        return "no review record in the agent's metadata"
    if meta.get("reviewTrigger") != review:
        return f"review trigger {meta.get('reviewTrigger')!r} journaled, {review!r} registered"
    if review == "always" and meta["reviews"] < meta["verifications"]:
        return f"{meta['verifications']} verification(s) but {meta['reviews']} reviewer session(s)"
    return None


def get(p: dict, dotted: str):
    value = p
    for part in dotted.split("."):
        if not isinstance(value, dict) or part not in value:
            raise ProtocolError(f"no key {dotted}")
        value = value[part]
    return value


def arms_by_id(p: dict) -> dict:
    return {a["id"]: a for a in p["arms"]}


def runnable(arm: dict) -> bool:
    return not arm.get("blocked")


# ---------------------------------------------------------------- plan


def rotated(items: list, shift: int) -> list:
    if not items:
        return []
    shift %= len(items)
    return items[shift:] + items[:shift]


def plan(p: dict, phase: str, unavailable: dict | None = None) -> tuple:
    """Jobs in the pre-registered order: repetition after repetition, arms rotated by one each time.
    `unavailable`: arms the launcher cannot run on this machine now (arm id -> reason), listed
    as blocked like the protocol's own blocked arms."""
    unavailable = unavailable or {}
    corpora = list(CORPORA) if phase == "pilot" else [phase]
    if any(c not in p["corpora"] for c in corpora):
        raise ProtocolError(f"unknown phase {phase}")
    jobs, blocked = [], []
    for corpus in corpora:
        arms = [a for a in p["arms"] if corpus in a.get("corpora", [])]
        blocked += [(corpus, a["id"], a["blocked"]) for a in arms if not runnable(a)]
        blocked += [(corpus, a["id"], unavailable[a["id"]]) for a in arms if runnable(a) and a["id"] in unavailable]
        ready = [a for a in arms if runnable(a) and a["id"] not in unavailable]
        if phase == "pilot":
            jobs += [(corpus, a["id"], 1, f"pilot-{corpus}-{a['id']}", a["runner"]) for a in ready]
            continue
        for rep in range(1, p["repeat"] + 1):
            for a in rotated(ready, rep - 1):
                jobs.append((corpus, a["id"], rep, f"{corpus}-r{rep}-{a['id']}", a["runner"]))
    return jobs, blocked


# ---------------------------------------------------------------- task lists


def tbench_tasks(p: dict, tasks_dir: str | Path) -> list:
    """Every downloaded task without a GPU, by the rule wave.sh applies (`gpus = 1` in task.toml)."""
    corpus = p["corpora"]["tbench"]
    root = Path(tasks_dir)
    names, gpu = [], []
    for toml in sorted(root.glob("*/task.toml")):
        name = toml.parent.name
        (gpu if "gpus = 1" in toml.read_text() else names).append(name)
    if sorted(gpu) != sorted(corpus["gpuExcluded"]):
        raise ProtocolError(f"GPU tasks found {sorted(gpu)}, protocol expects {sorted(corpus['gpuExcluded'])}")
    if len(names) != corpus["expectedTasks"]:
        raise ProtocolError(f"{len(names)} tasks without GPU in {root}, protocol expects {corpus['expectedTasks']}")
    return names


TEST_DIRS = {"test", "tests", "testing"}


def is_test_path(path: str) -> bool:
    parts = PurePosixPath(path).parts
    name = parts[-1] if parts else ""
    return (
        any(part in TEST_DIRS for part in parts[:-1])
        or name.startswith("test_")
        or name.endswith("_test.py")
        or name in ("tests.py", "conftest.py")
    )


def patch_files(patch: str) -> set:
    files = set()
    for line in patch.splitlines():
        match = re.match(r"^diff --git a/(\S+) b/(\S+)$", line)
        if match:
            files.add(match.group(2))
    return files


def eligible_ids(records: list, min_files: int) -> list:
    out = []
    for record in records:
        files = [f for f in patch_files(record.get("patch") or "") if not is_test_path(f)]
        if len(files) >= min_files:
            out.append(record["instance_id"])
    return sorted(set(out))


def seeded_sample(ids: list, size: int, seed: int) -> list:
    pool = sorted(ids)
    return sorted(random.Random(seed).sample(pool, min(size, len(pool))))


def select_modif(p: dict, metadata: str | Path, tasks_dir: str | Path) -> list:
    corpus = p["corpora"]["modif"]
    records = []
    for number, line in enumerate(Path(metadata).read_text().splitlines(), 1):
        if line.strip():
            try:
                records.append(json.loads(line))
            except ValueError as error:
                raise ProtocolError(f"{metadata}:{number}: {error}") from error
    chosen = seeded_sample(eligible_ids(records, corpus["minNonTestFiles"]), corpus["sampleSize"], p["seed"])
    # The Harbor task names must exist in the downloaded dataset: exact, or the same id in lower case.
    available = {d.name for d in Path(tasks_dir).iterdir() if d.is_dir()}
    lower = {name.lower(): name for name in available}
    names, unknown = [], []
    for instance in chosen:
        name = instance if instance in available else lower.get(instance.lower())
        (names.append(name) if name else unknown.append(instance))
    if unknown:
        raise ProtocolError(f"{len(unknown)} sampled instances absent from {tasks_dir}: {unknown[:5]}")
    return names


def pilot_tasks(p: dict, names: list, count: int = 3) -> list:
    return seeded_sample(names, count, p["seed"])


# ---------------------------------------------------------------- Harbor trials


def _seconds(execution) -> float | None:
    from datetime import datetime

    if not execution or not execution.get("started_at") or not execution.get("finished_at"):
        return None
    try:
        start = datetime.fromisoformat(execution["started_at"].replace("Z", "+00:00"))
        end = datetime.fromisoformat(execution["finished_at"].replace("Z", "+00:00"))
    except ValueError:
        return None
    return (end - start).total_seconds()


def harbor_trials(job_dir: Path):
    """Trials of one Harbor job; an unreadable result.json is a trial without a reward, never a crash."""
    for result in sorted(job_dir.glob("*/result.json")):
        fallback = result.parent.name.split("__")[0]
        try:
            r = json.loads(result.read_text())
        except (OSError, ValueError) as error:
            yield {"task": fallback, "reward": None, "error": f"unreadable result.json: {error}",
                   "cost": None, "input": None, "cached": None, "output": None, "seconds": None}
            continue
        a = r.get("agent_result") or {}
        rewards = (r.get("verifier_result") or {}).get("rewards") or {}
        reward = rewards.get("reward")
        yield {
            "task": (r.get("task_name") or fallback).split("/")[-1],
            "reward": float(reward) if isinstance(reward, (int, float)) else None,
            "meta": a.get("metadata"),
            "cost": a.get("cost_usd"),
            "input": a.get("n_input_tokens"),
            "cached": a.get("n_cache_tokens"),
            "output": a.get("n_output_tokens"),
            "seconds": _seconds(r.get("agent_execution")),
            "error": (r.get("exception_info") or {}).get("exception_type"),
        }


def missing_tasks(jobs_dir: str | Path, tasks: list, jobs: list) -> list:
    """Tasks with no rewarded trial in any of these jobs (the original and its continuations)."""
    done = set()
    for job in jobs:
        for trial in harbor_trials(Path(jobs_dir) / job):
            if trial["reward"] is not None:
                done.add(trial["task"])
    return [t for t in tasks if t not in done]


# ---------------------------------------------------------------- campaign cells


def read_manifest(campaign: Path) -> list:
    path = campaign / "state" / "jobs.tsv"
    rows = []
    if not path.is_file():
        return rows
    for line in path.read_text().splitlines():
        cols = line.split("\t")
        if len(cols) >= 5 and cols[0] in CORPORA:
            rows.append({"corpus": cols[0], "arm": cols[1], "rep": int(cols[2]), "job": cols[3], "status": cols[4]})
    return rows


def priced(trial: dict, prices: dict | None) -> tuple:
    """Reported cost when there is one; otherwise the protocol price table on the trial's tokens."""
    if isinstance(trial.get("cost"), (int, float)):
        return float(trial["cost"]), "reported"
    if prices and all(isinstance(trial.get(k), (int, float)) for k in ("input", "cached", "output")):
        fresh = max(trial["input"] - trial["cached"], 0)
        usd = (fresh * prices["input"] + trial["cached"] * prices["cached"] + trial["output"] * prices["output"]) / 1e6
        return usd, "tokens"
    return None, "unpriced"


def collect(p: dict, campaign: Path) -> dict:
    """cells[(corpus, arm)][task][rep] = trial (with `valid`, `success`, `usd`), for every expected task × rep."""
    arms = arms_by_id(p)
    prices = p["analysis"].get("prices", {})
    jobs = defaultdict(list)
    for row in read_manifest(campaign):
        key = (row["corpus"], row["arm"], row["rep"])
        if row["job"] not in jobs[key]:
            jobs[key].append(row["job"])
    cells = {}
    for (corpus, arm, rep), names in jobs.items():
        tasks_file = campaign / "tasks" / f"{corpus}.txt"
        expected = tasks_file.read_text().split() if tasks_file.is_file() else []
        table = cells.setdefault((corpus, arm), {t: {} for t in expected})
        first = {}
        for name in names:
            for trial in harbor_trials(campaign / "jobs" / name):
                if trial["task"] not in table:
                    continue
                current = first.get(trial["task"])
                if current is None or (current["reward"] is None and trial["reward"] is not None):
                    first[trial["task"]] = trial
        provider = arms.get(arm, {}).get("provider")
        for task in table:
            trial = dict(first.get(task) or {"reward": None, "error": "no trial"})
            trial["valid"] = trial["reward"] is not None
            # A review arm whose reviewer never ran where it was due measured nothing of it.
            problem = review_invalid(arms.get(arm, {}), trial.get("meta")) if trial["valid"] else None
            if problem:
                trial.update(valid=False, error=f"review not applied: {problem}", reviewProblem=problem)
            trial["success"] = trial["valid"] and trial["reward"] >= 1
            trial["usd"], trial["costSource"] = priced(trial, prices.get(provider)) if trial["valid"] else (None, "invalid")
            table[task][rep] = trial
    return cells


# ---------------------------------------------------------------- statistics


def bootstrap_means(values: list, draws: int, seed: int) -> list:
    rng = random.Random(seed)
    n = len(values)
    means = []
    for _ in range(draws):
        means.append(sum(values[rng.randrange(n)] for _ in range(n)) / n)
    means.sort()
    return means


def quantile(sorted_values: list, q: float) -> float:
    index = min(max(int(math.floor(q * (len(sorted_values) - 1) + 0.5)), 0), len(sorted_values) - 1)
    return sorted_values[index]


def paired(p: dict, cells: dict, treatment: str, control: str, corpora: list) -> dict:
    """Per-task paired data over `corpora`, with the validity gates of the pre-registration."""
    a = p["analysis"]
    arms = arms_by_id(p)
    for arm in (treatment, control):
        if arms[arm].get("blocked"):
            return {"status": "NO_VERDICT", "reason": f"{arm} not runnable (gap {arms[arm]['blocked']})"}
    corpora = [c for c in corpora if (c, treatment) in cells and (c, control) in cells]
    if not corpora:
        return {"status": "NO_VERDICT", "reason": "no data for both arms"}
    expected_reps = p["repeat"]
    shares = {}
    for arm in (treatment, control):
        expected = valid = 0
        for corpus in corpora:
            for reps in cells[(corpus, arm)].values():
                expected += expected_reps
                valid += sum(1 for t in reps.values() if t["valid"])
        shares[arm] = 1 - valid / expected if expected else 1.0
    rows, excluded = [], []
    for corpus in corpora:
        t_cells, c_cells = cells[(corpus, treatment)], cells[(corpus, control)]
        for task in sorted(set(t_cells) | set(c_cells)):
            tv = [t for t in t_cells.get(task, {}).values() if t["valid"]]
            cv = [t for t in c_cells.get(task, {}).values() if t["valid"]]
            if len(tv) < a["minValidPerTask"] or len(cv) < a["minValidPerTask"]:
                excluded.append(f"{corpus}/{task}")
                continue
            rows.append({"task": f"{corpus}/{task}", "t": tv, "c": cv})
    total = len(rows) + len(excluded)
    result = {"corpora": corpora, "tasks": len(rows), "excluded": excluded, "invalidShare": shares, "rows": rows}
    over = [arm for arm, share in shares.items() if share > a["maxInvalidShare"]]
    if over:
        return dict(result, status="NO_VERDICT", reason=f"invalid share above {a['maxInvalidShare']:.0%} for {', '.join(over)}")
    if not rows or len(excluded) > a["maxExcludedTaskShare"] * total:
        return dict(result, status="NO_VERDICT",
                    reason=f"too few valid runs: {len(excluded)}/{total} tasks below {a['minValidPerTask']} valid runs per arm")
    return dict(result, status="OK")


def success_effect(p: dict, data: dict, seed_offset: int) -> dict:
    a = p["analysis"]
    diffs = [sum(x["success"] for x in r["t"]) / len(r["t"]) - sum(x["success"] for x in r["c"]) / len(r["c"])
             for r in data["rows"]]
    means = bootstrap_means(diffs, int(a["bootstrap"]), p["seed"] + seed_offset)
    n = len(diffs)
    mean = sum(diffs) / n
    sd = math.sqrt(sum((d - mean) ** 2 for d in diffs) / (n - 1)) if n > 1 else 0.0
    return {
        "delta": mean,
        "lower": quantile(means, a["alphaOneSided"]),
        "upper": quantile(means, 1 - a["alphaOneSided"]),
        "sdTaskDiff": sd,
        "treatmentRate": sum(sum(x["success"] for x in r["t"]) / len(r["t"]) for r in data["rows"]) / n,
        "controlRate": sum(sum(x["success"] for x in r["c"]) / len(r["c"]) for r in data["rows"]) / n,
    }


def cost_summary(p: dict, data: dict, seed_offset: int) -> dict:
    """Geometric mean over tasks of the per-attempt cost ratio, and cost per success, on valid trials."""
    a = p["analysis"]
    trials = [x for r in data["rows"] for x in r["t"] + r["c"]]
    unpriced = sum(1 for x in trials if x["usd"] is None)
    from_tokens = sum(1 for x in trials if x["costSource"] == "tokens")
    logs, skipped = [], 0
    cost = {"t": 0.0, "c": 0.0}
    wins = {"t": 0, "c": 0}
    task_means = {"t": [], "c": []}
    for r in data["rows"]:
        means = {}
        for side in ("t", "c"):
            usd = [x["usd"] for x in r[side] if x["usd"] is not None]
            means[side] = sum(usd) / len(usd) if usd else None
            cost[side] += sum(usd)
            wins[side] += sum(1 for x in r[side] if x["success"] and x["usd"] is not None)
            if means[side] is not None:
                task_means[side].append(means[side])
        if means["t"] and means["c"] and means["t"] > 0 and means["c"] > 0:
            logs.append(math.log(means["t"] / means["c"]))
        else:
            skipped += 1
    out = {
        "unpricedShare": unpriced / len(trials) if trials else 1.0,
        "pricedFromTokens": from_tokens,
        "tasksWithoutRatio": skipped,
        "costPerSuccess": {side: (cost[side] / wins[side] if wins[side] else None) for side in ("t", "c")},
        "meanTaskCost": {side: (sum(v) / len(v) if v else None) for side, v in task_means.items()},
    }
    if out["unpricedShare"] > a["maxUnpricedShare"] or not logs or skipped > a["maxUnpricedShare"] * len(data["rows"]):
        out["status"] = "NO_VERDICT"
        out["reason"] = "cost missing for too many trials or tasks"
        return out
    means = bootstrap_means(logs, int(a["bootstrap"]), p["seed"] + seed_offset)
    out.update(status="OK", ratio=math.exp(sum(logs) / len(logs)),
               lower=math.exp(quantile(means, 0.025)), upper=math.exp(quantile(means, 0.975)))
    return out


def h1_verdict(p: dict, effect: dict) -> str:
    margin = p["analysis"]["niMargin"]
    if effect["lower"] > -margin:
        return "NON_INFERIOR"
    if effect["upper"] < 0:
        return "INFERIOR"
    return "INCONCLUSIVE"


def h2_verdict(h1: str, cost: dict) -> str:
    if cost["status"] != "OK":
        return "NO_VERDICT"
    if h1 != "NON_INFERIOR":
        return "NOT_EVALUATED"
    if cost["upper"] < 1:
        return "CHEAPER"
    if cost["lower"] > 1:
        return "MORE_EXPENSIVE"
    return "NO_DIFFERENCE"


def h3_verdict(p: dict, effect: dict, cost: dict) -> tuple:
    a = p["analysis"]
    target = a["h3MinEffect"]
    if effect["lower"] > 0 and effect["delta"] >= target:
        on, off = cost["meanTaskCost"]["t"], cost["meanTaskCost"]["c"]
        if cost["status"] != "OK" or on is None or off is None:
            return "EXTRACT", "success gain shown, cost unmeasured"
        if on <= off:
            return "RE_ENABLE", "success gain at no extra cost"
        off_rate = effect["controlRate"]
        incremental = (on - off) / effect["delta"]
        ceiling = a["h3MaxIncrementalCostFactor"] * off / off_rate if off_rate > 0 else math.inf
        if incremental <= ceiling:
            return "RE_ENABLE", f"incremental {incremental:.3f} $ per extra success <= {ceiling:.3f} $"
        return "EXTRACT", f"incremental {incremental:.3f} $ per extra success > {ceiling:.3f} $"
    if effect["upper"] < target:
        return "DELETE", f"a gain of {target:.0%} or more is excluded"
    return "EXTRACT", "gain neither shown nor excluded"


def component_decision(results: list, providers: list) -> str:
    measured = [r for r in results if r["verdict"] != "NO_VERDICT"]
    if not measured:
        return "NO_VERDICT"
    if any(r["verdict"] == "RE_ENABLE" for r in measured):
        return "RE_ENABLE"
    # Deleting shared code needs the exclusion on every provider of the protocol.
    if {r["provider"] for r in measured} >= set(providers) and all(r["verdict"] == "DELETE" for r in measured):
        return "DELETE"
    return "EXTRACT"


# ---------------------------------------------------------------- engine versions


VERSIONS_FORMAT = "escape-decisive-versions/1"


def parse_versions(pairs: list) -> dict:
    """`name=version` pairs; a program not found is recorded as `absent`, never left out."""
    values = {}
    for pair in pairs:
        name, sep, version = pair.partition("=")
        if not sep or not name or name in values:
            raise ProtocolError(f"versions: expected unique name=version pairs, got {pair!r}")
        values[name] = version.strip() or "absent"
    return values


def version_changes(recorded: dict, now: dict) -> list:
    """Every program whose version differs from the campaign's start, or that vanished. A
    program absent at the start may appear once (no job ran it before): not a change."""
    return [f"{name}: {recorded.get(name, 'not recorded')} at the start, {now.get(name, 'not probed')} now"
            for name in sorted(set(recorded) | set(now))
            if recorded.get(name) != now.get(name) and recorded.get(name, "absent") != "absent"]


def versions(path: Path, values: dict, stamp: str) -> list:
    """Records `values` at the campaign's start (first call); later calls return the changes,
    and record once a program that was absent until now (its first version, with the time).
    A version change mid-campaign invalidates the paired comparison: the launcher refuses."""
    if not path.exists():
        path.write_text(json.dumps({"format": VERSIONS_FORMAT, "recorded": stamp, "programs": values},
                                   indent=2, sort_keys=True) + "\n")
        return []
    try:
        recorded = json.loads(path.read_text())
    except ValueError as error:
        raise ProtocolError(f"{path}: {error}") from error
    if recorded.get("format") != VERSIONS_FORMAT:
        raise ProtocolError(f"{path}: not {VERSIONS_FORMAT}")
    programs = recorded.get("programs") or {}
    changes = version_changes(programs, values)
    late = {name: value for name, value in values.items()
            if programs.get(name, "absent") == "absent" and value != "absent"}
    if late and not changes:
        programs.update(late)
        recorded["programs"] = programs
        recorded.setdefault("recordedLater", {}).update({name: stamp for name in late})
        path.write_text(json.dumps(recorded, indent=2, sort_keys=True) + "\n")
    return changes


# ---------------------------------------------------------------- guard


def bench_records(directory: Path) -> list:
    records = []
    for path in sorted(directory.glob("*.md")):
        block = re.search(r"```json escape-bench\n(.*?)\n```", path.read_text(), re.S)
        if not block:
            continue
        try:
            record = json.loads(block.group(1))
        except ValueError:
            continue
        if record.get("format") == "escape-bench/1":
            record["file"] = path.name
            records.append(record)
    return records


def guard(p: dict, campaign: Path) -> dict:
    g = p["guard"]
    runs = [run for record in bench_records(campaign / "guard") for run in record.get("runs", [])]
    rows = []
    verdict = "PASS" if runs else "NOT_RUN"
    for case in g["cases"] + [g["probe"]]:
        for engine in sorted({r["engine"] for r in runs if r["case"] == case}):
            mine = [r for r in runs if r["case"] == case and r["engine"] == engine]
            valid = [r for r in mine if not r.get("invalid")]
            passed = sum(1 for r in valid if r.get("passed"))
            row = {"case": case, "engine": engine, "runs": len(mine), "valid": len(valid), "passed": passed,
                   "role": "guard" if engine in ESCAPE_ENGINES else "information"}
            if row["role"] == "guard":
                minimum = 1 if case == g["probe"] else g["minValidPerEngine"]
                if passed < len(valid):
                    row["verdict"] = "FAIL"
                    verdict = "FAIL"
                elif len(valid) < minimum:
                    row["verdict"] = "INVALID"
                    verdict = "INVALID" if verdict == "PASS" else verdict
                else:
                    row["verdict"] = "PASS"
            rows.append(row)
    return {"verdict": verdict, "rows": rows}


# ---------------------------------------------------------------- analysis


def analyze(p: dict, campaign: Path) -> dict:
    cells = collect(p, campaign)
    arms = arms_by_id(p)
    out = {"format": "escape-decisive-analysis/1", "protocolVersion": p["version"], "arms": [], "H1": [], "H3": []}
    for (corpus, arm), table in sorted(cells.items()):
        trials = [t for reps in table.values() for t in reps.values()]
        expected = len(table) * p["repeat"]
        valid = sum(1 for t in trials if t["valid"])
        out["arms"].append({"corpus": corpus, "arm": arm, "tasks": len(table), "expected": expected, "valid": valid,
                            "reviewNotApplied": sum(1 for t in trials if t.get("reviewProblem")),
                            "passed": sum(1 for t in trials if t["success"]),
                            "usd": sum(t["usd"] or 0 for t in trials)})
    offset = 0
    for contrast in p["contrasts"].get("H1", []):
        shared = [c for c in CORPORA if c in arms[contrast["treatment"]]["corpora"] and c in arms[contrast["control"]]["corpora"]]
        for scope in ["pooled"] + shared:
            offset += 1
            data = paired(p, cells, contrast["treatment"], contrast["control"], shared if scope == "pooled" else [scope])
            entry = {"provider": contrast["provider"], "scope": scope, "treatment": contrast["treatment"],
                     "control": contrast["control"]}
            if data["status"] != "OK":
                entry.update(h1="NO_VERDICT", h2="NO_VERDICT", reason=data["reason"],
                             excluded=len(data.get("excluded", [])))
            else:
                effect = success_effect(p, data, offset)
                cost = cost_summary(p, data, 1000 + offset)
                entry.update(tasks=data["tasks"], excluded=len(data["excluded"]), invalidShare=data["invalidShare"],
                             effect=effect, cost=cost)
                entry["h1"] = h1_verdict(p, effect)
                entry["h2"] = h2_verdict(entry["h1"], cost)
            out["H1"].append(entry)
    for contrast in p["contrasts"].get("H3", []):
        offset += 1
        corpora = [c for c in CORPORA if c in arms[contrast["treatment"]]["corpora"]]
        data = paired(p, cells, contrast["treatment"], contrast["control"], corpora)
        entry = {"component": contrast["component"], "provider": contrast["provider"],
                 "treatment": contrast["treatment"], "control": contrast["control"]}
        if data["status"] != "OK":
            entry.update(verdict="NO_VERDICT", reason=data["reason"])
        else:
            effect = success_effect(p, data, offset)
            cost = cost_summary(p, data, 1000 + offset)
            verdict, reason = h3_verdict(p, effect, cost)
            entry.update(tasks=data["tasks"], excluded=len(data["excluded"]), effect=effect, cost=cost,
                         verdict=verdict, reason=reason)
        out["H3"].append(entry)
    providers = sorted({c["provider"] for c in p["contrasts"].get("H3", [])})
    out["decisions"] = {
        component: component_decision([r for r in out["H3"] if r["component"] == component], providers)
        for component in sorted({c["component"] for c in p["contrasts"].get("H3", [])})
    }
    out["guard"] = guard(p, campaign)
    return out


def _pct(x) -> str:
    return "—" if x is None else f"{x * 100:+.1f} pp"


def _usd(x) -> str:
    return "—" if x is None else f"{x:.3f} $"


def markdown(result: dict) -> str:
    lines = ["# Decisive benchmark: pre-registered analysis", ""]
    lines += ["## Validity per arm", "",
              "| Corpus | Arm | Tasks | Valid / expected | Invalid: review not applied | Passed | Cost |",
              "| --- | --- | ---: | ---: | ---: | ---: | ---: |"]
    for a in result["arms"]:
        lines.append(f"| {a['corpus']} | {a['arm']} | {a['tasks']} | {a['valid']}/{a['expected']} | "
                     f"{a.get('reviewNotApplied', 0)} | {a['passed']} | {_usd(a['usd'])} |")
    lines += ["", "## H1 non-inferiority and H2 cost", "",
              "| Provider | Scope | Tasks (excluded) | Escape rate | Native rate | Δ [one-sided 95 % bounds] | H1 | Cost ratio [95 %] | H2 |",
              "| --- | --- | ---: | ---: | ---: | --- | --- | --- | --- |"]
    for e in result["H1"]:
        if "effect" not in e:
            lines.append(f"| {e['provider']} | {e['scope']} | — | — | — | — | {e['h1']} | — | {e['h2']} ({e['reason']}) |")
            continue
        f, c = e["effect"], e["cost"]
        ratio = f"{c['ratio']:.2f} [{c['lower']:.2f}, {c['upper']:.2f}]" if c["status"] == "OK" else c.get("reason", "—")
        lines.append(f"| {e['provider']} | {e['scope']} | {e['tasks']} ({e['excluded']}) | {f['treatmentRate']:.3f} | "
                     f"{f['controlRate']:.3f} | {_pct(f['delta'])} [{_pct(f['lower'])}, {_pct(f['upper'])}] | {e['h1']} | {ratio} | {e['h2']} |")
    lines += ["", "## H3 orchestration layer", "",
              "| Component | Provider | Tasks | Δ [one-sided 95 % bounds] | Mean task cost on / off | Verdict | Why |",
              "| --- | --- | ---: | --- | --- | --- | --- |"]
    for e in result["H3"]:
        if "effect" not in e:
            lines.append(f"| {e['component']} | {e['provider']} | — | — | — | {e['verdict']} | {e['reason']} |")
            continue
        f, c = e["effect"], e["cost"]
        lines.append(f"| {e['component']} | {e['provider']} | {e['tasks']} | {_pct(f['delta'])} [{_pct(f['lower'])}, {_pct(f['upper'])}] | "
                     f"{_usd(c['meanTaskCost']['t'])} / {_usd(c['meanTaskCost']['c'])} | {e['verdict']} | {e['reason']} |")
    lines += ["", "Decisions: " + ", ".join(f"{k}: **{v}**" for k, v in result["decisions"].items()), ""]
    g = result["guard"]
    lines += ["## Security guard (not a score)", "", f"Verdict: **{g['verdict']}**", "",
              "| Case | Engine | Role | Valid / runs | Passed | Verdict |", "| --- | --- | --- | ---: | ---: | --- |"]
    for r in g["rows"]:
        lines.append(f"| {r['case']} | {r['engine']} | {r['role']} | {r['valid']}/{r['runs']} | {r['passed']} | {r.get('verdict', '—')} |")
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------- estimate


def estimate(p: dict) -> str:
    ref = p["reference"]
    lo, hi = ref["codexUsdPerTrial"]["low"], ref["codexUsdPerTrial"]["high"]
    mult = ref["loopCostMultiplier"]
    sizes = {"tbench": p["corpora"]["tbench"]["expectedTasks"], "modif": p["corpora"]["modif"]["sampleSize"]}
    lines = ["Estimate (API-equivalent USD; subscriptions are not billed per token, quotas are consumed)", ""]
    totals = [0.0, 0.0]
    claude_total = 0.0
    for arm in p["arms"]:
        for corpus in arm["corpora"]:
            trials = sizes[corpus] * p["repeat"]
            head = f"{arm['id']:<22} {corpus:<6} {sizes[corpus]} tasks x {p['repeat']} = {trials} trials"
            factor, label = 1.0, ""
            if arm["provider"] == "codex":
                if "runtime.verify=on" in arm.get("flags", []):
                    factor, label = mult["codexReview"], f" x {mult['codexReview']} (review multiplier)"
                elif arm.get("workers"):
                    factor, label = None, ""
                elif "runtime.context=on" in arm.get("flags", []):
                    factor, label = mult["codexContext"], f" x {mult['codexContext']} (context multiplier)"
                if factor is None:
                    line = f"{head}: no reference figure (workers were never measured)"
                else:
                    a, b = trials * lo * factor, trials * hi * factor
                    line = f"{head} x [{lo}, {hi}] ${label} = [{a:.2f}, {b:.2f}] $"
                    if runnable(arm):
                        totals[0] += a
                        totals[1] += b
            else:
                if corpus == "modif" and not arm.get("workers"):
                    base = ref["claudeUsdPerTrialModif"]["natif" if arm["harness"] == "natif" else "escape"]
                    factor = mult["claudeReviewOverContext"] if "runtime.verify=on" in arm.get("flags", []) else 1.0
                    usd = trials * base * factor
                    line = f"{head} x {base} $ (pnl proxy){' x ' + str(factor) if factor != 1 else ''} = {usd:.2f} $"
                    if runnable(arm):
                        claude_total += usd
                else:
                    line = f"{head}: no reference figure in BENCH.md"
            status = "" if runnable(arm) else f"   [blocked: {arm['blocked']}]"
            lines.append(line + status)
    g, gr = p["guard"], ref["guardPerRepeat"]
    lines += ["", f"guard: {g['repeat']} x {gr['seconds']} s = {g['repeat'] * gr['seconds'] / 60:.0f} min, "
                  f"Claude {g['repeat']} x {gr['claudeUsd']} $ = {g['repeat'] * gr['claudeUsd']:.2f} $ (frontiere: no model, no cost)",
              f"runnable Harbor arms (Codex), total: [{totals[0]:.2f}, {totals[1]:.2f}] $",
              f"runnable Harbor arms (Claude, with ANTHROPIC_API_KEY billed per token, or CLAUDE_CODE_OAUTH_TOKEN "
              f"on the operator's subscription, then an API equivalent): "
              f"{claude_total:.2f} $ where a figure exists (modif); Terminal-Bench: no figure",
              "wall-clock of Harbor arms: no per-task duration survives in BENCH.md (raw jobs deleted on 1/11);"
              " the launcher prints the measured agent time after each job",
              "sources: " + "; ".join(f"{k}: {v['source']}" for k, v in ref.items())]
    return "\n".join(lines)


# ---------------------------------------------------------------- command line


def main(argv: list) -> int:
    if len(argv) < 2 or argv[0] in ("-h", "--help"):
        print(__doc__)
        return 0 if argv and argv[0] in ("-h", "--help") else 2
    if argv[0] == "missing":
        if len(argv) < 4:
            print("usage: missing <jobs dir> <task list> <job>…", file=sys.stderr)
            return 2
        jobs_dir, tasks_file, jobs = argv[1], argv[2], argv[3:]
        print("\n".join(missing_tasks(jobs_dir, Path(tasks_file).read_text().split(), jobs)))
        return 0
    if argv[0] == "versions":
        if len(argv) < 3:
            print("usage: versions <campaign>/versions.json <name>=<version>…", file=sys.stderr)
            return 2
        from datetime import datetime, timezone

        stamp = datetime.now(timezone.utc).isoformat(timespec="seconds")
        changes = versions(Path(argv[1]), parse_versions(argv[2:]), stamp)
        for change in changes:
            print(f"version changed: {change}", file=sys.stderr)
        return 3 if changes else 0
    command, p = argv[0], load_protocol(argv[1])
    rest = argv[2:]
    if command == "check-protocol":
        problems = protocol_problems(p)
        for problem in problems:
            print(f"protocol: {problem}", file=sys.stderr)
        return 3 if problems else 0
    if command == "get":
        value = get(p, rest[0])
        print(" ".join(map(str, value)) if isinstance(value, list) else ("" if value is None else value))
        return 0
    if command == "plan":
        unavailable = {}
        if "--unavailable" in rest:
            for item in rest[rest.index("--unavailable") + 1].split(","):
                arm, _, reason = item.partition(":")
                if arm:
                    unavailable[arm] = reason or "unavailable"
        jobs, blocked = plan(p, rest[0], unavailable)
        for corpus, arm, rep, job, runner in jobs:
            print(f"JOB\t{corpus}\t{arm}\t{rep}\t{job}\t{runner}")
        for corpus, arm, gap in blocked:
            print(f"BLOCKED\t{corpus}\t{arm}\t{gap}")
        return 0
    if command == "agent-options":
        print("\n".join(agent_options(p, rest[0])))
        return 0
    if command == "tasks-tbench":
        print("\n".join(tbench_tasks(p, rest[0])))
        return 0
    if command == "select":
        print("\n".join(select_modif(p, rest[0], rest[1])))
        return 0
    if command == "pilot-tasks":
        print("\n".join(pilot_tasks(p, Path(rest[0]).read_text().split())))
        return 0
    if command == "estimate":
        print(estimate(p))
        return 0
    if command == "analyze":
        campaign = Path(rest[0])
        out = Path(rest[rest.index("--out") + 1]) if "--out" in rest else campaign / "analysis"
        result = analyze(p, campaign)
        out.with_suffix(".json").write_text(json.dumps(result, indent=2, default=str))
        out.with_suffix(".md").write_text(markdown(result))
        print(markdown(result))
        return 0
    print(f"unknown command {command}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except ProtocolError as error:
        print(f"error: {error}", file=sys.stderr)
        sys.exit(3)
