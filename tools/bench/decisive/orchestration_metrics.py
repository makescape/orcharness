"""Account for native task and worker attempts without promoting missing usage to zero."""
from collections import Counter, defaultdict
import math

from orchestration_host import select


def metered(rows):
    amounts = [row["payload"]["added"] for row in rows]
    return {
        "tokens": sum(amount["tokens"] for amount in amounts),
        "usd": sum(amount["usd"] for amount in amounts)
        if amounts and all(amount["usd"] is not None for amount in amounts) else None,
        "usageSequences": [row["seq"] for row in rows],
    }


def inference_attempts(rows, starts, terminals, usage, incomplete):
    attempts = []
    for key, start in starts.items():
        task, turn = key
        own = [row for row in rows if (row["task"], row["turn"]) == key]
        end = terminals.get(key)
        stop = end["seq"] if end else float("inf")
        auxiliary_ranges = []
        for aux in select(own, "runtime.auxiliary_started"):
            finish = next((row for row in select(own, "runtime.auxiliary_finished")
                           if row["seq"] > aux["seq"] and row["payload"]["role"] == aux["payload"]["role"]), None)
            after = finish["seq"] if finish else stop
            auxiliary_ranges.append((aux["seq"], after))
            charges = [row for row in usage[key] if aux["seq"] < row["seq"] < after]
            attempts.append({
                "task": task, "turn": turn, "kind": aux["payload"]["role"], "seq": aux["seq"],
                "outcome": finish["payload"].get("ok") if finish else None, **metered(charges),
            })
        engine_rows = [row for row in usage[key] if row["payload"].get("source") == "engine"
                       and not any(begin < row["seq"] < end for begin, end in auxiliary_ranges)]
        # A correction (`runtime.continued`) and a continuation after an API error the session survived
        # (`runtime.turn_continued`) each start a new request; the request an API error ended is an
        # attempt of its own, with that outcome, never merged into the next one.
        restarts = sorted(select(own, "runtime.continued") + select(own, "runtime.turn_continued"),
                          key=lambda row: row["seq"])
        begins = [start["seq"]] + [row["seq"] for row in restarts]
        ended_by = [row["kind"] for row in restarts] + [None]
        for begin, after, ender in zip(begins, begins[1:] + [stop], ended_by):
            charges = [row for row in engine_rows if begin < row["seq"] < after]
            outcome = "api_error" if ender == "runtime.turn_continued" else end["kind"] if end else None
            attempts.append({"task": task, "turn": turn, "kind": "main", "seq": begin,
                             "outcome": outcome, **metered(charges)})
        for agent in select(own, "agent.started"):
            agent_id = agent["payload"]["agentId"]
            charges = [row for row in usage[key] if row["payload"].get("source") == "agent"
                       and row["payload"].get("agentId") == agent_id
                       and row["payload"].get("toolId") == agent["payload"]["toolId"]]
            finish = next((row for row in select(own, "agent.finished") if row["seq"] > agent["seq"]
                           and row["payload"].get("agentId") == agent_id
                           and row["payload"].get("toolId") == agent["payload"]["toolId"]), None)
            attempts.append({
                "task": task, "turn": turn, "kind": "sub-agent", "seq": agent["seq"],
                "outcome": finish["payload"].get("ok") if finish else None, **metered(charges),
            })
    for attempt in attempts:
        if attempt["usd"] is None or attempt["outcome"] is None:
            incomplete.append(f"unconfirmed {attempt['kind']} attempt at journal seq {attempt['seq']}")
    return sorted(attempts, key=lambda attempt: attempt["seq"])


def accounting(rows, owner, model, pool=None):
    registrations = [row for row in select(rows, "task.created")
                     if row["task"] == owner or (row["payload"].get("worker") or {}).get("coordinator") == owner]
    task_ids = {row["task"] for row in registrations}
    starts, terminals, usage, agent_attempts = {}, {}, defaultdict(list), []
    failures = []
    for row in rows:
        if row["task"] not in task_ids:
            continue
        turn = (row["task"], row["turn"])
        if row["kind"] == "turn.started":
            starts[turn] = row
        elif row["kind"] in ("turn.finished", "turn.failed", "turn.interrupted"):
            terminals[turn] = row
        elif row["kind"] == "budget.usage":
            usage[turn].append(row)
        elif row["kind"] in ("session.start_failed", "engine.execution_unconfirmed", "plan.held", "worker.stopped"):
            failures.append(row)
        elif row["kind"].startswith(("agent.", "sub_agent.", "runtime.auxiliary_", "runtime.continued",
                                     "runtime.turn_continued")):
            agent_attempts.append(row)
    known_tokens, known_usd, cache_read = 0, 0.0, 0
    unmeasured = select(rows, "budget.pool_unmeasured", owner)
    incomplete = [f"unmeasured pool activity at journal seq {row['seq']}" for row in unmeasured]
    for row in select(rows, "budget.pool_usage", owner):
        delta = row["payload"]["delta"]
        known_tokens += delta["tokens"]
        known_usd += delta["knownUsd"]
        if delta["usd"] is None:
            incomplete.append(f"unpriced pool delta at journal seq {row['seq']}")
    turns = []
    for key, row in starts.items():
        end = terminals.get(key)
        reports = [entry["payload"] for entry in usage[key]]
        engines = {entry.get("model") for report in reports for entry in report.get("models", [])}
        if engines != {model}:
            incomplete.append(f"{key[0]} turn {key[1]}: exact model or usage unconfirmed")
        if end is None:
            incomplete.append(f"{key[0]} turn {key[1]}: no terminal event")
        cache_read += sum(entry.get("cacheRead", 0) for report in reports for entry in report.get("models", []))
        turns.append({
            "task": key[0], "turn": key[1], "startSeq": row["seq"],
            "endSeq": end["seq"] if end else None, "state": end["kind"] if end else "unknown",
            "ended": end["payload"] if end else None,
            "seconds": (end["ts"] - row["ts"]) / 1000 if end else None,
            "reportedModels": sorted(str(name) for name in engines),
            "usage": reports,
        })
    for row in registrations:
        if not any(row["task"] == task for task, _ in starts):
            incomplete.append(f"{row['task']}: registered task has no measured turn")
    intents = select(rows, "plan.attempt_intent", owner)
    registered_intents = {(row["payload"].get("worker") or {}).get("intentSeq") for row in registrations}
    for row in intents:
        if row["seq"] not in registered_intents:
            incomplete.append(f"plan attempt at journal seq {row['seq']} has no registered worker")
    if not starts:
        incomplete.append("no model turns observed")
    if pool is None:
        incomplete.append("no final native budget receipt")
    elif (
        not pool.get("tokensComplete")
        or not pool.get("usdComplete")
        or pool.get("knownTokens") != known_tokens
        or not math.isclose(pool.get("knownUsd", -1), known_usd, abs_tol=1e-8)
    ):
        incomplete.append("native budget receipt is incomplete or disagrees with recorded deltas")
    local_tokens = sum(report["payload"]["added"]["tokens"] for reports in usage.values() for report in reports)
    if local_tokens != known_tokens:
        incomplete.append("task usage and shared pool tokens disagree")
    local_costs = [report["payload"]["added"]["usd"] for reports in usage.values() for report in reports]
    if (any(cost is None for cost in local_costs)
            or not math.isclose(sum(cost for cost in local_costs if cost is not None), known_usd, abs_tol=1e-8)):
        incomplete.append("task usage and shared pool cost disagree or are incomplete")
    attempts = inference_attempts(rows, starts, terminals, usage, incomplete)
    attributed = Counter((attempt["task"], attempt["turn"], seq)
                         for attempt in attempts for seq in attempt["usageSequences"])
    for (task, turn), reports in usage.items():
        for report in reports:
            count = attributed[(task, turn, report["seq"])]
            if count != 1:
                incomplete.append(f"usage at {task} turn {turn} journal seq {report['seq']} "
                                  f"attributed to {count} inference attempts")
    if sum(attempt["tokens"] for attempt in attempts) != known_tokens:
        incomplete.append("some usage could not be associated with one inference attempt")
    return {
        "registeredTasks": registrations, "launchIntents": intents,
        "turns": turns, "inferenceAttempts": attempts, "auxiliaryEvents": agent_attempts, "failures": failures,
        "knownTokens": known_tokens, "knownUsd": known_usd, "cacheReadTokens": cache_read,
        "costUsd": known_usd if not incomplete else None, "incomplete": incomplete,
    }


def workflow_issues(rows, owner, arm, case, verify_file):
    declared = select(rows, "plan.declared", owner)
    workers = select(rows, "worker.spawned", owner)
    revisions = select(rows, "plan.revised", owner)
    accepted = {row["payload"]["node"]: row["payload"]["accepted"]["commit"]
                for row in select(rows, "plan.node", owner) if row["payload"].get("accepted")}
    if arm == "solo":
        delegated = select(rows, "agent.started", owner)
        return ["solo launched or planned delegated work"] if declared or workers or revisions or delegated else []
    if arm == "delegation":
        if declared or revisions or any(row["payload"].get("plan") for row in workers):
            return ["delegation used a plan"]
        checkpoints = {row["payload"].get("checkpoint") for row in select(rows, "turn.finished")
                       if row["task"] in {worker["payload"]["task"] for worker in workers}}
        return [f"no delegated worker produced {name}" for name, content in case.parts().items()
                if not any(verify_file(commit, name, content) for commit in checkpoints)]
    if len(declared) != 1 or not isinstance(declared[0]["payload"].get("automatic"), dict):
        return ["missing a unique native automatic plan"]
    plan_nodes = declared[0]["payload"]["nodes"]
    combines = [node for node in plan_nodes if node.get("combine") and node.get("after")]
    if len(combines) != 1:
        return ["missing the required combining node"]
    check = combines[0]
    launched = [row for row in workers if row["payload"].get("node") == check["id"]]
    if len(launched) != 1 or launched[0]["payload"].get("toolId") != "plan.auto-advance":
        return ["the join was not admitted by the native scheduler"]
    if check["id"] not in accepted or any(
        not verify_file(accepted[check["id"]], name, content) for name, content in case.parts().items()
    ):
        return ["the combining checkpoint lacks the expected predecessor files"]
    inputs = launched[0]["payload"].get("combine", {}).get("merged", [])
    if not set(check["after"]).issubset({part["node"] for part in inputs}):
        return ["the native join did not record all its inputs"]
    if any(not any(
        part.get("to") is not None
        and accepted.get(part["node"]) == part["to"]
        and verify_file(part["to"], name, content)
        for part in inputs
    ) for name, content in case.parts().items()):
        return ["a required file had no accepted predecessor provenance"]
    if arm == "fixed":
        return ["the fixed plan was revised"] if revisions else []
    proposals = {row["payload"]["proposalId"]: row["payload"]["proposal"]
                 for row in select(rows, "plan.revision_proposed", owner)}
    if len(revisions) != 1 or revisions[0]["payload"]["proposalId"] not in proposals:
        return ["missing a unique approved additive revision"]
    revision = proposals[revisions[0]["payload"]["proposalId"]]["revision"]
    node = revision["task"]["id"]
    if node not in accepted or any(
        not verify_file(accepted[node], name, content) for name, content in case.discovery().items()
    ):
        return ["the additive worker did not produce its required evidence"]
    return []
