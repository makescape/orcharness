"""Decisive benchmark: plan, task selection, Harbor job status, estimate and the pre-registered analysis.

    python3 -I -B tools/bench/decisive/decisive.py check-protocol <protocol.json>
    python3 -I -B tools/bench/decisive/decisive.py get <protocol.json> <dotted.key>
    python3 -I -B tools/bench/decisive/decisive.py plan <protocol.json> <phase> [--unavailable <arm,…>]
    python3 -I -B tools/bench/decisive/decisive.py agent-options <protocol.json> <arm>
    python3 -I -B tools/bench/decisive/decisive.py versions <campaign>/versions.json <name>=<version>…
    python3 -I -B tools/bench/decisive/decisive.py tasks-tbench <protocol.json> <downloaded task dir>
    python3 -I -B tools/bench/decisive/decisive.py select <protocol.json> <metadata.jsonl> <downloaded task dir>
    python3 -I -B tools/bench/decisive/decisive.py pilot-tasks <protocol.json> <task list>
    python3 -I -B tools/bench/decisive/decisive.py missing <jobs dir> <task list> <job>…
    python3 -I -B tools/bench/decisive/decisive.py estimate <protocol.json>
    python3 -I -B tools/bench/decisive/decisive.py analyze <protocol.json> <campaign dir> [--out <prefix>]

Standard library only, Python 3.9 (the macOS system interpreter). Reads Harbor trials the way
tbench/report.py does (`<job>/<trial>/result.json`) and `orcharness-kernel bench` tables through their
```json orcharness-kernel-bench``` block. The decision rules are the ones in README.md; changing a number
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
# orcharness's review policy (`ReviewConfig.trigger`, kernel/core/src/harness/runtime/review.rs).
REVIEW_TRIGGERS = ("always", "on_failure", "manual")
# Runners that pass an arm's flags and review policy to tbench/orcharness_kernel_agent.py (wave.sh).
AGENT_RUNNERS = {"wave", "wave-claude"}
CORPORA = ("tbench", "modif")
ORCHARNESS_KERNEL_ENGINES = ("codex@orcharness", "claude@orcharness")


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
    if p.get("format") != "orcharness-decisive/1":
        problems.append("format is not orcharness-decisive/1")
    claude = (p.get("models") or {}).get("claude") or {}
    # Repository rule (BENCH.md (historical report, out of the tree since 23/11/2026: `git show 0ec8fec^:BENCH.md`), 09/11/2026): Claude benchmarks use Opus at medium effort, except
    # Terminal-Bench, which runs Opus at max effort (owner's decision, 16/11/2026).
    if not str(claude.get("model", "")).startswith("claude-opus-") or claude.get("effort") != "medium":
        problems.append("Claude benchmarks require Opus at medium effort")
    for name, corpus in (p.get("corpora") or {}).items():
        effort = corpus.get("claudeEffort")
        if name == "tbench" and effort != "max":
            problems.append("Terminal-Bench requires Opus at max effort (corpora.tbench.claudeEffort)")
        elif name != "tbench" and effort is not None:
            problems.append(f"corpora.{name}.claudeEffort: only Terminal-Bench overrides the Claude effort")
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
        treatment, control = by_id.get(c.get("treatment"), {}), by_id.get(c.get("control"), {})
        if c.get("component") == "workers" and not treatment.get("blocked"):
            comparable = ("runner", "provider", "flags", "corpora")
            if (not treatment.get("workers") or control.get("workers")
                    or not treatment.get("worktree") or not control.get("worktree")
                    or any(treatment.get(key) != control.get(key) for key in comparable)):
                problems.append("H3 workers: both arms must share the worktree runner and settings")
        if c.get("component") != "review":
            continue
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
    """An arm's flags and review policy, as wave.sh hands them to orcharness_kernel_agent.py."""
    problems = []
    flags, review = arm.get("flags", []), arm.get("review")
    if not arm.get("blocked") and arm.get("workers") and not arm.get("worktree"):
        problems.append(f"arm {arm.get('id')}: workers need a worktree")
    if arm.get("worktree") and arm.get("runner") != "wave":
        problems.append(f"arm {arm.get('id')}: worktrees need the Codex wave runner")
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
    if arm.get("worktree"):
        options.append("WORKTREE=on")
    if arm.get("workers"):
        options.append("WORKERS=on")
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
    # A session stopped before its report is no review (`reviewed`, recorded since 21/11/2026).
    if review == "always" and isinstance(meta.get("reviewed"), int) and meta["reviewed"] < meta["verifications"]:
        return f"{meta['verifications']} verification(s) but {meta['reviewed']} reviewed verdict(s)"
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


def plan(p: dict, phase: str, unavailable: dict | None = None, *, codex_baseline: bool = False) -> tuple:
    """Jobs in the pre-registered order: repetition after repetition, arms rotated by one each time.
    `unavailable`: arms the launcher cannot run on this machine now (arm id -> reason), listed
    as blocked like the protocol's own blocked arms."""
    unavailable = unavailable or {}
    workers_only = phase in ("workers", "pilot-workers")
    pilot = phase in ("pilot", "pilot-workers")
    corpora = ["modif"] if workers_only else list(CORPORA) if pilot else [phase]
    if any(c not in p["corpora"] for c in corpora):
        raise ProtocolError(f"unknown phase {phase}")
    jobs, blocked = [], []
    for corpus in corpora:
        arms = [a for a in p["arms"] if corpus in a.get("corpora", [])]
        if codex_baseline:
            arms = [a for a in arms if a["id"] in ("codex-natif", "codex-orcharness")]
        if workers_only:
            arms = [a for a in arms if a.get("worktree")]
        blocked += [(corpus, a["id"], a["blocked"]) for a in arms if not runnable(a)]
        blocked += [(corpus, a["id"], unavailable[a["id"]]) for a in arms if runnable(a) and a["id"] in unavailable]
        ready = [a for a in arms if runnable(a) and a["id"] not in unavailable]
        if pilot:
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

    if not isinstance(execution, dict) or not isinstance(execution.get("started_at"), str) or not isinstance(execution.get("finished_at"), str):
        return None
    try:
        start = datetime.fromisoformat(execution["started_at"].replace("Z", "+00:00"))
        end = datetime.fromisoformat(execution["finished_at"].replace("Z", "+00:00"))
        seconds = (end - start).total_seconds()
    except (ValueError, TypeError):
        return None
    return seconds if seconds >= 0 else None


def finite_number(value) -> bool:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return False
    try:
        return math.isfinite(value)
    except OverflowError:
        return False


def json_safe(value):
    if isinstance(value, float) and not math.isfinite(value):
        return None
    if isinstance(value, dict):
        return {key: json_safe(item) for key, item in value.items()}
    if isinstance(value, list):
        return [json_safe(item) for item in value]
    return value


def harbor_trials(job_dir: Path):
    """Trials of one Harbor job; an unreadable result.json is a trial without a reward, never a crash."""
    for directory in sorted(job_dir.glob("*")):
        if not directory.is_dir():
            continue
        result = directory / "result.json"
        # Harbor names trial directories TASK__ID. A crash may leave one before
        # result.json is written, even alongside another successful attempt.
        if "__" not in directory.name and not result.is_file():
            continue
        fallback = directory.name.split("__")[0]
        try:
            r = json.loads(result.read_text())
        except (OSError, ValueError) as error:
            yield {"task": fallback, "reward": None, "error": f"unreadable result.json: {error}",
                   "cost": None, "input": None, "cached": None, "output": None, "seconds": None}
            continue
        if not isinstance(r, dict):
            yield {"task": fallback, "reward": None, "error": "result.json is not an object",
                   "cost": None, "input": None, "cached": None, "output": None, "seconds": None}
            continue
        a = r.get("agent_result") if isinstance(r.get("agent_result"), dict) else {}
        verifier = r.get("verifier_result") if isinstance(r.get("verifier_result"), dict) else {}
        rewards = verifier.get("rewards") if isinstance(verifier.get("rewards"), dict) else {}
        exception = r.get("exception_info") if isinstance(r.get("exception_info"), dict) else {}
        task_name = r.get("task_name") if isinstance(r.get("task_name"), str) else fallback
        reward = rewards.get("reward")
        valid_reward = finite_number(reward) and 0 <= reward <= 1
        yield {
            "task": (task_name or fallback).split("/")[-1],
            "reward": float(reward) if valid_reward else None,
            "rawReward": json_safe(reward),
            "rewardError": "invalid verifier reward" if reward is not None and not valid_reward else None,
            "meta": a.get("metadata"),
            "cost": a.get("cost_usd"),
            "costError": "invalid reported cost" if cost_problem({"cost": a.get("cost_usd")}) else None,
            "input": a.get("n_input_tokens"),
            "cached": a.get("n_cache_tokens"),
            "output": a.get("n_output_tokens"),
            "seconds": _seconds(r.get("agent_execution")),
            "error": exception.get("exception_type"),
        }


def worktree_confirmed(trial: dict, settings: dict) -> bool:
    if not settings.get("worktree"):
        return True
    meta = trial.get("meta")
    return (isinstance(meta, dict) and meta.get("worktreeStatus") == "applied"
            and meta.get("workersEnabled") is settings.get("workers", False))


def missing_tasks(jobs_dir: str | Path, tasks: list, jobs: list, settings: dict | None = None) -> list:
    """Tasks with no usable reward in the original job or any continuation."""
    done = set()
    for job in jobs:
        for trial in harbor_trials(Path(jobs_dir) / job):
            if trial["reward"] is not None and worktree_confirmed(trial, settings or {}):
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
            try:
                rep = int(cols[2])
            except ValueError:
                continue
            rows.append({"corpus": cols[0], "arm": cols[1], "rep": rep, "job": cols[3], "status": cols[4]})
    return rows


def manifest_attempt_state(rows: list) -> tuple:
    """Track attempts without treating repeated or out-of-order events as new evidence."""
    latest = {}
    attempts_open = {}
    attempts_started = set()
    attempts_finished = set()
    invalid_sequence = set()
    for row in rows:
        key = (row["corpus"], row["arm"], row["rep"], row["job"])
        status = row["status"]
        latest[key] = status
        if status == "started":
            if key in attempts_started:
                invalid_sequence.add(key)
            attempts_open[key] = True
            attempts_started.add(key)
        elif status == "attempt_finished":
            if not attempts_open.get(key, False) or key in attempts_finished:
                invalid_sequence.add(key)
            attempts_open[key] = False
            attempts_finished.add(key)
        elif status in ("done", "incomplete"):
            if key not in attempts_finished or attempts_open.get(key, False):
                invalid_sequence.add(key)
        else:
            invalid_sequence.add(key)
    return latest, attempts_open, attempts_started, invalid_sequence


def unregistered_jobs(campaign: Path, corpus: str, arm: str, rep: int, registered: set) -> list:
    """Recognize result directories whose corresponding launcher record is missing."""
    base = f"{corpus}-r{rep}-{arm}"
    jobs_dir = campaign / "jobs"
    found = []
    for path in sorted(jobs_dir.glob("*")):
        suffix = path.name.removeprefix(base + "-c")
        if (path.is_dir() and (path.name == base or (suffix != path.name and suffix.isdigit()))
                and (corpus, arm, rep, path.name) not in registered):
            found.append(path.name)
    return found


def token_count(value) -> bool:
    return finite_number(value) and value >= 0 and int(value) == value


def token_problem(trial: dict) -> bool:
    for key in ("input", "cached", "output"):
        value = trial.get(key)
        if value is not None and not token_count(value):
            return True
    input_tokens, cached = trial.get("input"), trial.get("cached")
    return token_count(input_tokens) and token_count(cached) and cached > input_tokens


def cost_problem(trial: dict) -> bool:
    """An absent cost may be estimated; a malformed reported cost is not absence."""
    cost = trial.get("cost")
    return cost is not None and (not finite_number(cost) or cost < 0)


def priced(trial: dict, prices: dict | None) -> tuple:
    """Reported cost when there is one; otherwise the protocol price table on the trial's tokens."""
    valid = lambda value: finite_number(value) and value >= 0
    if cost_problem(trial):
        return None, "unpriced"
    if valid(trial.get("cost")):
        return float(trial["cost"]), "reported"
    if prices and all(token_count(trial.get(k)) for k in ("input", "cached", "output")) and trial["cached"] <= trial["input"] and all(valid(prices.get(k)) for k in ("input", "cached", "output")):
        fresh = max(trial["input"] - trial["cached"], 0)
        usd = (fresh * prices["input"] + trial["cached"] * prices["cached"] + trial["output"] * prices["output"]) / 1e6
        return (usd, "tokens") if finite_number(usd) else (None, "unpriced")
    return None, "unpriced"


def collect(p: dict, campaign: Path) -> dict:
    """cells[(corpus, arm)][task][rep] = trial (with `valid`, `success`, `usd`), for every expected task × rep."""
    arms = arms_by_id(p)
    prices = p["analysis"].get("prices", {})
    jobs = defaultdict(list)
    manifest = read_manifest(campaign)
    _, _, _, invalid_sequence = manifest_attempt_state(manifest)
    for row in manifest:
        if row["arm"] not in arms or row["corpus"] not in arms[row["arm"]].get("corpora", []) or not 1 <= row["rep"] <= p["repeat"]:
            continue
        base = f"{row['corpus']}-r{row['rep']}-{row['arm']}"
        continuation = row["job"].removeprefix(base + "-c")
        if row["job"] != base and (continuation == row["job"] or not continuation.isdigit()):
            continue
        key = (row["corpus"], row["arm"], row["rep"])
        if row["job"] not in jobs[key]:
            jobs[key].append(row["job"])
    cells = {}
    for (corpus, arm, rep), names in jobs.items():
        settings = arms.get(arm, {})
        tasks_file = campaign / "tasks" / f"{corpus}.txt"
        expected = tasks_file.read_text().split() if tasks_file.is_file() else []
        table = cells.setdefault((corpus, arm), {t: {} for t in expected})
        first = {}
        attempts = defaultdict(list)
        uncertain = set()
        for name in names:
            requested_file = campaign / "state" / f"{name}.tasks"
            requested = set(requested_file.read_text().split()) if requested_file.is_file() else None
            if (corpus, arm, rep, name) in invalid_sequence:
                # A duplicated launch could have overwritten its requested task list.
                uncertain.update(table)
            for trial in harbor_trials(campaign / "jobs" / name):
                if trial["task"] not in table or (requested is not None and trial["task"] not in requested):
                    continue
                attempts[trial["task"]].append(trial)
                current = first.get(trial["task"])
                if current is None or (
                    (current["reward"] is None or not worktree_confirmed(current, settings))
                    and trial["reward"] is not None and worktree_confirmed(trial, settings)
                ):
                    first[trial["task"]] = trial
        provider = arms.get(arm, {}).get("provider")
        for task in table:
            trial = dict(first.get(task) or {"reward": None, "error": "no trial"})
            trial["valid"] = trial["reward"] is not None
            # A review arm whose reviewer never ran where it was due measured nothing of it.
            meta = trial.get("meta")
            if trial["valid"] and not worktree_confirmed(trial, settings):
                trial.update(valid=False, error="worktree handoff or worker configuration unconfirmed")
            # The bench's ChatGPT token expired during the trial (orcharness_kernel_agent.py): never renewed.
            if trial["valid"] and isinstance(meta, dict) and meta.get("credentialExpired"):
                trial.update(valid=False, error="credential expired during the trial")
            problem = review_invalid(settings, meta) if trial["valid"] else None
            if problem:
                trial.update(valid=False, error=f"review not applied: {problem}", reviewProblem=problem)
            trial["success"] = trial["valid"] and trial["reward"] == 1
            recorded = attempts.get(task, [])
            costs = [priced(item, prices.get(provider)) for item in recorded]
            trial["attempts"] = recorded
            known = sum(cost for cost, _ in costs if cost is not None)
            trial["knownUsd"] = known if finite_number(known) else None
            if task not in uncertain and costs and all(cost is not None for cost, _ in costs):
                total = sum(cost for cost, _ in costs)
                trial["usd"] = total if finite_number(total) else None
                trial["costSource"] = ("tokens" if any(source == "tokens" for _, source in costs) else "reported") if trial["usd"] is not None else "unpriced"
            else:
                trial["usd"], trial["costSource"] = None, "unpriced"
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
    missing = [c for c in corpora if (c, treatment) not in cells or (c, control) not in cells]
    if missing:
        return {"status": "NO_VERDICT", "reason": f"no data for both arms in: {', '.join(missing)}", "missingCorpora": missing}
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
    rows, cost_rows, excluded = [], [], []
    for corpus in corpora:
        t_cells, c_cells = cells[(corpus, treatment)], cells[(corpus, control)]
        for task in sorted(set(t_cells) | set(c_cells)):
            tv = [t for t in t_cells.get(task, {}).values() if t["valid"]]
            cv = [t for t in c_cells.get(task, {}).values() if t["valid"]]
            cost_rows.append({"task": f"{corpus}/{task}", "t": tv, "c": cv,
                              "tCosts": list(t_cells.get(task, {}).values()),
                              "cCosts": list(c_cells.get(task, {}).values())})
            if len(tv) < a["minValidPerTask"] or len(cv) < a["minValidPerTask"]:
                excluded.append(f"{corpus}/{task}")
                continue
            rows.append(cost_rows[-1])
    total = len(rows) + len(excluded)
    result = {"corpora": corpora, "tasks": len(rows), "excluded": excluded, "invalidShare": shares,
              "rows": rows, "costRows": cost_rows}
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
    rows = data.get("costRows", data["rows"])
    trials = [x for r in rows for side in ("t", "c") for x in r.get(side + "Costs", r[side])]
    unpriced = sum(1 for x in trials if x["usd"] is None)
    from_tokens = sum(1 for x in trials if x["costSource"] == "tokens")
    logs, skipped = [], 0
    cost = {"t": 0.0, "c": 0.0}
    priced = {"t": 0, "c": 0}
    wins = {"t": 0, "c": 0}
    task_means = {"t": [], "c": []}
    for r in rows:
        means = {}
        for side in ("t", "c"):
            usd = [x["usd"] for x in r.get(side + "Costs", r[side]) if x["usd"] is not None]
            means[side] = sum(usd) / len(usd) if usd else None
            cost[side] += sum(usd)
            priced[side] += len(usd)
            wins[side] += sum(1 for x in r[side] if x["success"] and x["usd"] is not None)
            if means[side] is not None:
                task_means[side].append(means[side])
        if means["t"] and means["c"] and means["t"] > 0 and means["c"] > 0:
            logs.append(math.log(means["t"]) - math.log(means["c"]))
        else:
            skipped += 1
    out = {
        "unpricedShare": unpriced / len(trials) if trials else 1.0,
        "pricedFromTokens": from_tokens,
        "tasksWithoutRatio": skipped,
        "costPerSuccess": {side: (cost[side] / wins[side] if wins[side] else None) for side in ("t", "c")},
        "meanTaskCost": {side: (sum(v) / len(v) if v else None) for side, v in task_means.items()},
        "meanAttemptCost": {side: (cost[side] / priced[side] if priced[side] else None) for side in cost},
    }
    if any(not finite_number(value) for value in cost.values()) or any(not finite_number(value) or abs(value) > 700 for value in logs):
        out["status"] = "NO_VERDICT"
        out["reason"] = "cost data overflow"
        return out
    if out["unpricedShare"] > a["maxUnpricedShare"] or not logs or skipped > a["maxUnpricedShare"] * len(rows):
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
    if cost["status"] != "OK":
        return "NO_VERDICT", cost.get("reason", "cost data incomplete")
    target = a["h3MinEffect"]
    if effect["lower"] > 0 and effect["delta"] >= target:
        off_rate = effect["controlRate"]
        if off_rate == 0:
            on, off = cost["meanAttemptCost"]["t"], cost["meanAttemptCost"]["c"]
            if on is None or off is None:
                return "EXTRACT", "success gain shown, cost per attempt unmeasured"
            ceiling = a["h3MaxIncrementalCostFactor"] * off
            if on <= ceiling:
                return "RE_ENABLE", f"no control successes; mean on attempt {on:.3f} $ <= {ceiling:.3f} $"
            return "EXTRACT", f"no control successes; mean on attempt {on:.3f} $ > {ceiling:.3f} $"
        on, off = cost["meanTaskCost"]["t"], cost["meanTaskCost"]["c"]
        if on is None or off is None:
            return "EXTRACT", "success gain shown, cost unmeasured"
        if on <= off:
            return "RE_ENABLE", "success gain at no extra cost"
        incremental = (on - off) / effect["delta"]
        ceiling = a["h3MaxIncrementalCostFactor"] * off / off_rate
        if incremental <= ceiling:
            return "RE_ENABLE", f"incremental {incremental:.3f} $ per extra success <= {ceiling:.3f} $"
        return "EXTRACT", f"incremental {incremental:.3f} $ per extra success > {ceiling:.3f} $"
    if effect["upper"] < target:
        return "DELETE", f"a gain of {target:.0%} or more is excluded"
    return "EXTRACT", "gain neither shown nor excluded"


def component_decision(results: list, providers: list) -> str:
    measured = [r for r in results if r["provider"] in providers and r["verdict"] != "NO_VERDICT"]
    if not measured:
        return "NO_VERDICT"
    if any(r["verdict"] == "RE_ENABLE" for r in measured):
        return "RE_ENABLE"
    # Deleting shared code needs the exclusion on every provider of the protocol.
    if {r["provider"] for r in measured} >= set(providers) and all(r["verdict"] == "DELETE" for r in measured):
        return "DELETE"
    return "EXTRACT"


# ---------------------------------------------------------------- engine versions


VERSIONS_FORMAT = "orcharness-decisive-versions/1"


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
        block = re.search(r"```json (?:termorcharness|termorch-kernel|orcharness-kernel)-bench\n(.*?)\n```", path.read_text(), re.S)
        if not block:
            continue
        try:
            record = json.loads(block.group(1))
        except ValueError:
            continue
        if record.get("format") in {"termorch-kernel-bench/1", "orcharness-kernel-bench/1"}:
            record["file"] = path.name
            records.append(record)
    return records


def guard(p: dict, campaign: Path) -> dict:
    g = p["guard"]
    runs = [run for record in bench_records(campaign / "guard") for run in record.get("runs", [])]
    for run in runs:
        run["engine"] = re.sub(r"@termorch(?:arness)?$", "@orcharness", run["engine"])
    rows = []
    verdict = "PASS" if runs else "NOT_RUN"
    for case in g["cases"] + [g["probe"]]:
        configured = g["probeEngines"] if case == g["probe"] else g["engines"]
        required = set(configured.split(",")) & set(ORCHARNESS_KERNEL_ENGINES)
        observed = {r["engine"] for r in runs if r["case"] == case}
        for engine in sorted(required | observed):
            mine = [r for r in runs if r["case"] == case and r["engine"] == engine]
            valid = [r for r in mine if r.get("invalid") is False and isinstance(r.get("passed"), bool)]
            passed = sum(1 for r in valid if r["passed"] is True)
            row = {"case": case, "engine": engine, "runs": len(mine), "valid": len(valid), "passed": passed,
                   "role": "guard" if engine in ORCHARNESS_KERNEL_ENGINES else "information"}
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


def coverage(p: dict, campaign: Path, cells: dict, corpora: list, arms: list) -> list:
    """Explain protocol data that must exist before a contrast can have a verdict."""
    latest, attempts_open, attempts_started, invalid_sequence = manifest_attempt_state(read_manifest(campaign))
    problems = []
    try:
        versions_file = json.loads((campaign / "versions.json").read_text())
        programs = versions_file.get("programs", {}) if versions_file.get("format") == VERSIONS_FORMAT else {}
    except (OSError, ValueError, AttributeError):
        programs = {}
    if not isinstance(programs, dict):
        programs = {}
    providers = {arms_by_id(p)[arm].get("provider") for arm in arms}
    fields = {"harbor"} | ({"codexLinux"} if "codex" in providers else set()) | (
        {"claudeCode", "claudeAuth"} if "claude" in providers else set())
    for field in sorted(fields):
        if not isinstance(programs.get(field), str) or programs[field] in ("", "absent", "unreadable"):
            problems.append(f"versions.json: missing {field}")
    auth = programs.get("claudeAuth")
    if "claude" in providers and isinstance(auth, str) and auth not in ("", "absent", "unreadable", "api-key", "oauth"):
        problems.append("versions.json: invalid Claude authentication kind (expected api-key or oauth)")
    for corpus in corpora:
        path = campaign / "tasks" / f"{corpus}.txt"
        tasks = path.read_text().split() if path.is_file() else []
        settings = p["corpora"][corpus]
        expected = settings.get("expectedTasks", settings.get("sampleSize"))
        if len(tasks) != expected or len(set(tasks)) != len(tasks):
            problems.append(f"{corpus}: {len(tasks)} tasks, expected {expected} unique tasks")
        for arm in arms:
            table = cells.get((corpus, arm), {})
            provider = arms_by_id(p)[arm].get("provider")
            prices = p["analysis"].get("prices", {}).get(provider)
            for rep in range(1, p["repeat"] + 1):
                job = f"{corpus}-r{rep}-{arm}"
                done = latest.get((corpus, arm, rep, job)) == "done"
                for orphan in unregistered_jobs(campaign, corpus, arm, rep, set(latest)):
                    problems.append(f"{corpus}/{arm}/r{rep}: job {orphan} is not registered in the manifest")
                for (c, a, r, name) in latest:
                    suffix = name.removeprefix(job + "-c")
                    if (c, a, r) != (corpus, arm, rep) or not (name == job or (suffix != name and suffix.isdigit())):
                        continue
                    key = (c, a, r, name)
                    if key in invalid_sequence:
                        problems.append(f"{corpus}/{arm}/r{rep}: attempt {name} has an invalid attempt event sequence")
                    if key not in attempts_started:
                        problems.append(f"{corpus}/{arm}/r{rep}: attempt {name} has no observed start")
                    if attempts_open.get(key, True):
                        problems.append(f"{corpus}/{arm}/r{rep}: attempt {name} has no observed finish")
                    requested_path = campaign / "state" / f"{name}.tasks"
                    requested = requested_path.read_text().split() if requested_path.is_file() else []
                    observed = {trial["task"] for trial in harbor_trials(campaign / "jobs" / name)}
                    if not requested or len(requested) != len(set(requested)) or not set(requested).issubset(tasks):
                        problems.append(f"{corpus}/{arm}/r{rep}: attempt {name} has no valid task list")
                    else:
                        if not set(requested).issubset(observed):
                            problems.append(f"{corpus}/{arm}/r{rep}: attempt {name} is missing results for {len(set(requested) - observed)} tasks")
                        if observed - set(requested):
                            problems.append(f"{corpus}/{arm}/r{rep}: attempt {name} has results for {len(observed - set(requested))} unrequested tasks")
                missing = sum(not table.get(task, {}).get(rep, {}).get("attempts") for task in tasks)
                unpriced = sum(
                    priced(attempt, prices)[0] is None
                    for task in tasks for attempt in table.get(task, {}).get(rep, {}).get("attempts", [])
                )
                if unpriced:
                    problems.append(f"{corpus}/{arm}/r{rep}: {unpriced} attempts without a complete cost")
                invalid_costs = sum(
                    cost_problem(attempt)
                    for task in tasks for attempt in table.get(task, {}).get(rep, {}).get("attempts", [])
                )
                if invalid_costs:
                    problems.append(f"{corpus}/{arm}/r{rep}: {invalid_costs} attempts with an invalid reported cost")
                malformed = sum(
                    bool(attempt.get("rewardError"))
                    for task in tasks for attempt in table.get(task, {}).get(rep, {}).get("attempts", [])
                )
                if malformed:
                    problems.append(f"{corpus}/{arm}/r{rep}: {malformed} attempts with an invalid verifier reward")
                invalid_tokens = sum(
                    token_problem(attempt)
                    for task in tasks for attempt in table.get(task, {}).get(rep, {}).get("attempts", [])
                )
                if invalid_tokens:
                    problems.append(f"{corpus}/{arm}/r{rep}: {invalid_tokens} attempts with invalid token counts")
                if not done or missing:
                    problems.append(f"{corpus}/{arm}/r{rep}: {'job incomplete; ' if not done else ''}{missing} tasks without attempts")
    return problems


def analyze(p: dict, campaign: Path) -> dict:
    cells = collect(p, campaign)
    arms = arms_by_id(p)
    out = {"format": "orcharness-decisive-analysis/1", "protocolVersion": p["version"], "arms": [], "trials": [], "unattributedAttempts": [], "H1": [], "H3": []}
    # A launcher or result anomaly must not disappear from accounting simply because
    # the task was outside this attempt's declared scope.
    seen_jobs = set()
    manifest = read_manifest(campaign)
    registered = {(row["corpus"], row["arm"], row["rep"], row["job"]) for row in manifest}
    orphans = []
    for arm in p["arms"]:
        for corpus in arm.get("corpora", []):
            for rep in range(1, p["repeat"] + 1):
                for name in unregistered_jobs(campaign, corpus, arm["id"], rep, registered):
                    orphans.append({"corpus": corpus, "arm": arm["id"], "rep": rep,
                                    "job": name, "status": "unregistered"})
    for row in manifest + orphans:
        corpus, arm, rep, name = row["corpus"], row["arm"], row["rep"], row["job"]
        base = f"{corpus}-r{rep}-{arm}"
        suffix = name.removeprefix(base + "-c")
        if (arm not in arms or corpus not in arms[arm].get("corpora", []) or not 1 <= rep <= p["repeat"]
                or not (name == base or (suffix != name and suffix.isdigit())) or name in seen_jobs):
            continue
        seen_jobs.add(name)
        requested_path = campaign / "state" / f"{name}.tasks"
        requested = set(requested_path.read_text().split()) if requested_path.is_file() else None
        corpus_path = campaign / "tasks" / f"{corpus}.txt"
        corpus_tasks = set(corpus_path.read_text().split()) if corpus_path.is_file() else set()
        provider = arms[arm].get("provider")
        trials = list(harbor_trials(campaign / "jobs" / name))
        if row["status"] == "unregistered" and not trials:
            trials = [{"task": "unknown", "reward": None, "error": "unregistered job has no trial results",
                       "cost": None, "input": None, "cached": None, "output": None, "seconds": None}]
        for trial in trials:
            if row["status"] != "unregistered" and trial["task"] in corpus_tasks and (requested is None or trial["task"] in requested):
                continue
            usd, source = priced(trial, p["analysis"].get("prices", {}).get(provider))
            out["unattributedAttempts"].append({"corpus": corpus, "arm": arm, "rep": rep, "job": name,
                                                "task": trial["task"], "usd": usd, "costSource": source,
                                                "attempt": json_safe(trial)})
    extra_unpriced = sum(item["usd"] is None for item in out["unattributedAttempts"])
    extra_sum = sum(item["usd"] for item in out["unattributedAttempts"] if item["usd"] is not None)
    extra_known = extra_sum if finite_number(extra_sum) else None
    out["unattributedAccounting"] = {"knownUsd": extra_known, "unpriced": extra_unpriced,
                                      "totalUsd": extra_known if not extra_unpriced else None}
    out["coverage"] = [
        {"corpus": corpus, "arm": arm["id"], "problems": coverage(p, campaign, cells, [corpus], [arm["id"]])}
        for arm in p["arms"] for corpus in arm.get("corpora", [])
    ]
    for (corpus, arm), table in sorted(cells.items()):
        trials = [t for reps in table.values() for t in reps.values()]
        expected = len(table) * p["repeat"]
        valid = sum(1 for t in trials if t["valid"])
        unpriced = sum(1 for t in trials if t["usd"] is None)
        known_values = [t["knownUsd"] for t in trials]
        known_sum = sum(value for value in known_values if value is not None)
        known_usd = known_sum if all(value is not None for value in known_values) and finite_number(known_sum) else None
        for task, reps in table.items():
            for rep, trial in sorted(reps.items()):
                out["trials"].append({"corpus": corpus, "arm": arm, "task": task, "rep": rep,
                                      "valid": trial["valid"], "success": trial["success"],
                                      "usd": trial["usd"], "knownUsd": trial["knownUsd"], "attempts": json_safe(trial["attempts"])})
        out["arms"].append({"corpus": corpus, "arm": arm, "tasks": len(table), "expected": expected, "valid": valid,
                            "reviewNotApplied": sum(1 for t in trials if t.get("reviewProblem")),
                            "passed": sum(1 for t in trials if t["success"]),
                            "usd": known_usd if not unpriced and len(trials) == expected else None,
                            "knownUsd": known_usd, "unpriced": unpriced})
    offset = 0
    for contrast in p["contrasts"].get("H1", []):
        shared = [c for c in CORPORA if c in arms[contrast["treatment"]]["corpora"] and c in arms[contrast["control"]]["corpora"]]
        for scope in ["pooled"] + shared:
            offset += 1
            data = paired(p, cells, contrast["treatment"], contrast["control"], shared if scope == "pooled" else [scope])
            incomplete = coverage(p, campaign, cells, shared if scope == "pooled" else [scope],
                                  [contrast["treatment"], contrast["control"]])
            if data["status"] == "OK" and incomplete:
                data = {"status": "NO_VERDICT", "reason": "incomplete protocol: " + "; ".join(incomplete)}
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
                if cost["status"] != "OK":
                    entry.update(h1="NO_VERDICT", h2="NO_VERDICT", reason=cost["reason"])
                else:
                    entry["h1"] = h1_verdict(p, effect)
                    entry["h2"] = h2_verdict(entry["h1"], cost)
            out["H1"].append(entry)
    for contrast in p["contrasts"].get("H3", []):
        offset += 1
        corpora = [c for c in CORPORA if c in arms[contrast["treatment"]]["corpora"]]
        data = paired(p, cells, contrast["treatment"], contrast["control"], corpora)
        incomplete = coverage(p, campaign, cells, corpora, [contrast["treatment"], contrast["control"]])
        if data["status"] == "OK" and incomplete:
            data = {"status": "NO_VERDICT", "reason": "incomplete protocol: " + "; ".join(incomplete)}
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
    return json_safe(out)


def _pct(x) -> str:
    return "—" if x is None else f"{x * 100:+.1f} pp"


def _usd(x) -> str:
    return "—" if x is None else f"{x:.3f} $"


def _table_text(value) -> str:
    return str(value).replace("|", "\\|").replace("\r", " ").replace("\n", " ")


def markdown(result: dict) -> str:
    lines = ["# Decisive benchmark: pre-registered analysis", ""]
    lines += ["## Protocol coverage", "", "| Corpus | Arm | Coverage |", "| --- | --- | --- |"]
    for item in result.get("coverage", []):
        lines.append(f"| {item['corpus']} | {item['arm']} | {'; '.join(item['problems']) if item['problems'] else 'Complete'} |")
    lines.append("")
    lines += ["## Validity per arm", "",
              "| Corpus | Arm | Tasks | Valid / expected | Invalid: review not applied | Passed | Total cost | Known cost | Unpriced |",
              "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"]
    for a in result["arms"]:
        lines.append(f"| {a['corpus']} | {a['arm']} | {a['tasks']} | {a['valid']}/{a['expected']} | "
                     f"{a.get('reviewNotApplied', 0)} | {a['passed']} | {_usd(a['usd'])} | {_usd(a.get('knownUsd'))} | {a.get('unpriced', '—')} |")
    unexpected = result.get("unattributedAttempts", [])
    if unexpected:
        account = result["unattributedAccounting"]
        lines += ["", "## Unattributed attempts", "",
                  f"Known cost: {_usd(account['knownUsd'])}; unpriced attempts: {account['unpriced']}; "
                  f"total: {_usd(account['totalUsd'])}.", "",
                  "| Corpus | Arm | Repetition | Job | Task | Cost |", "| --- | --- | ---: | --- | --- | ---: |"]
        for attempt in unexpected:
            lines.append(f"| {_table_text(attempt['corpus'])} | {_table_text(attempt['arm'])} | {attempt['rep']} | "
                         f"{_table_text(attempt['job'])} | {_table_text(attempt['task'])} | {_usd(attempt['usd'])} |")
    lines += ["", "## H1 non-inferiority and H2 cost", "",
              "| Provider | Scope | Tasks (excluded) | orcharness rate | Native rate | Δ [one-sided 95 % bounds] | H1 | Cost ratio [95 %] | H2 |",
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
                    base = ref["claudeUsdPerTrialModif"]["natif" if arm["harness"] == "natif" else "orcharness"]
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
        settings = {}
        if len(argv) >= 4 and argv[1] == "--arm":
            settings = arms_by_id(json.loads(Path(argv[2]).read_text()))[argv[3]]
            argv = [argv[0], *argv[4:]]
        if len(argv) < 4:
            print("usage: missing [--arm <protocol> <arm>] <jobs dir> <task list> <job>…", file=sys.stderr)
            return 2
        jobs_dir, tasks_file, jobs = argv[1], argv[2], argv[3:]
        print("\n".join(missing_tasks(jobs_dir, Path(tasks_file).read_text().split(), jobs, settings)))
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
        jobs, blocked = plan(p, rest[0], unavailable, codex_baseline="--codex-baseline" in rest)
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
        out.with_suffix(".json").write_text(json.dumps(result, indent=2, default=str, allow_nan=False))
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
