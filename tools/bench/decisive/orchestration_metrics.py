"""Account for native task and worker attempts without promoting missing usage to zero."""
from collections import Counter, defaultdict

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


def accounting(rows, owner, model):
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
        elif row["kind"] in ("session.start_failed", "engine.execution_unconfirmed", "worker.stopped"):
            failures.append(row)
        elif row["kind"].startswith(("agent.", "sub_agent.", "runtime.auxiliary_", "runtime.continued",
                                     "runtime.turn_continued")):
            agent_attempts.append(row)
    cache_read = 0
    incomplete = []
    reported = [report["payload"]["added"] for reports in usage.values() for report in reports]
    known_tokens = sum(added["tokens"] for added in reported)
    known_usd = sum(added["usd"] for added in reported if added["usd"] is not None)
    if any(added["usd"] is None for added in reported):
        incomplete.append("some task usage is unpriced")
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
    if arm == "solo":
        delegated = select(rows, "agent.started", owner)
        return ["solo launched or planned delegated work"] if declared or workers or delegated else []
    if declared or any(row["payload"].get("plan") for row in workers):
        return ["delegation used a plan"]
    checkpoints = {row["payload"].get("checkpoint") for row in select(rows, "turn.finished")
                   if row["task"] in {worker["payload"]["task"] for worker in workers}}
    return [f"no delegated worker produced {name}" for name, content in case.parts().items()
            if not any(verify_file(commit, name, content) for commit in checkpoints)]
