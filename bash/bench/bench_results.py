"""Common result format (PRD 00) and comparison report (PRD 04).

    python3 -I bench/bench_results.py collect <orcharness-bash|orcharness-kernel|orcharness-kernel-verify|freehand> <harbor job dir> > results.jsonl
    python3 -I bench/bench_results.py report [--exit-points <n>] <a.jsonl> <b.jsonl> [<c.jsonl>] > rapport.md
    python3 -I bench/bench_results.py repro <run1.jsonl> <run2.jsonl>
    python3 -I bench/bench_results.py check <harbor job dir> <other arm's job dir> <config.path>=<value>...
    python3 -I bench/bench_results.py witness <FreeHand job> <reference arm> <reference job> <model> <FreeHand effort>

One JSON line per trial: harness, task_id, success, turns, input_tokens, output_tokens,
cache_read_tokens, cache_write_tokens, cost_usd, duration_s, tool_errors, `profile` (the harness
profile of orcharness-bash's `start` line: prompt and tool hashes, flags; null otherwise), plus `journal`
(path of the trial's journal), `infra_error` (Harbor exception, ApiError, ClaudeError, ToolCheck
or NoJournal, null
when none) and `stop` (orcharness-bash's stop reason, null for orcharness-kernel).
`input_tokens` counts uncached input only, as the Messages API reports it.
Standard library only: runs with any Python 3.10+.
"""

import hashlib
import json
import math
import re
import sqlite3
import statistics
import sys
from collections import Counter
from contextlib import closing
from datetime import datetime
from pathlib import Path
from urllib.parse import urlsplit

# The bench's arms: the `harness` field of a line. Both orcharness-kernel arms read its journal.
HARNESSES = ("orcharness-bash", "orcharness-kernel", "orcharness-kernel-verify")
FREEHAND_REV = "608160a91accf4c7c445c4a6c0e793cf3388a59a"
WITNESS_TASKS = {"t01-bugfix-stats", "t03-csv-summary"}
# The files actually uploaded by the pinned Harbor adapter, relative to agent/harness/.
FREEHAND_PAYLOAD = {
    "prompt.md": "aea7a9a804c2c1fa32fc42b90b36dd4cc49cc320afddf1f8ea624766e010802c",
    "src/__init__.py": "23cca71ed66bbd86eeef4b75359163caac7aab2e26e61f5d07c6cfe74d549b58",
    "src/agent.py": "bfb1e40526c9451a5412ab32cf6f22e6fe4d5e2f32caf85b3ada45732731fc92",
    "src/auth.py": "b3c90b465edec38826c997af97b2aff5d98195de1e46465ef0def07e951f5782",
    "src/calltrace.py": "3c5a169fbcd62eae40617717a2c4673092ba7cf2116e92784066eac128b694f9",
    "src/compaction.py": "0ad7fe3786ed42e9aea368d79c4ed0f330bfb518df3a8bb27e22bb02561f1188",
    "src/copilot.py": "033b0a474dfd7da38316e569766279f73b5da41f557eac8ec5574ca1cdf09b28",
    "src/progress.py": "25f60499c29b53dd9c724105b07adda95262461de8b622378760844184957542",
    "src/providers.py": "78b5ef0335d8b1052f2a098c72a83d5b04db60815c6e8fb74a222c3d062817c2",
    "src/run.sh": "0e0ae3288170e771264ab5fd822e1a58204671f8b59b16194acaeb37effa1a0c",
    "src/shellenv.py": "05350892dd6ba03e971f3a09627491728dc404ef2c740a5a6212248aab5fdeff",
    "src/wsclient.py": "fd24c9e236e3ffc841ce02cdf85473a56d2e3a212c88fd365bbb4024ae2e5821",
}
# The exit rule (owner's decision): the verify arm against the product-defaults arm.
BASE_ARM, VERIFY_ARM = "orcharness-kernel", "orcharness-kernel-verify"
FIELDS = ("harness", "task_id", "success", "turns", "input_tokens", "output_tokens",
          "cache_read_tokens", "cache_write_tokens", "cost_usd", "duration_s", "tool_errors")
# $ per million tokens: (input, cache read, cache write 5 min, output, cache write 1 h). Same
# figures as orcharness-kernel (kernel/core/src/harness/budget/prices.rs at
# ORCHARNESS_COMMIT, its Claude rows), so both harnesses are priced alike: the models Claude Code
# may fall back to are there. An unknown model (Haiku, left out there too) is never guessed: cost null.
PRICES = {
    "claude-opus-5-5": (4.0, 0.20, 5.0, 20.0, 8.0),
    "claude-opus-5": (5.0, 0.50, 6.25, 25.0, 10.0),
    "claude-opus-4-8": (5.0, 0.50, 6.25, 25.0, 10.0),
    "claude-sonnet-5-5": (2.0, 0.10, 2.5, 10.0, 4.0),
    "claude-fable-5-2": (8.0, 0.20, 10.0, 40.0, 16.0),
    "claude-fable-5-1": (10.0, 0.25, 12.5, 50.0, 20.0),
}


def catalog_cost(model: str | None, tokens) -> float | None:
    """Uncached input, cache read, 5 min cache write, output and 1 h cache write."""
    rates = PRICES.get((model or "").rsplit("/", 1)[-1])
    return sum(t * rate for t, rate in zip(tokens, rates)) / 1e6 if rates else None


def freehand_usage(calls, totals):
    """FreeHand's input totals include cache reads and writes."""
    keys = ("input_tokens", "cached_tokens", "cache_write_tokens", "output_tokens")
    if calls:
        totals = {k: sum(c.get(k, 0) for c in calls) for k in keys}
    if totals.get("input_tokens") is None:
        return {}
    read, written = totals.get("cached_tokens") or 0, totals.get("cache_write_tokens") or 0
    uncached = totals["input_tokens"] - read - written
    output = totals.get("output_tokens") or 0
    if min(uncached, read, written, output) < 0:
        raise ValueError("inconsistent FreeHand counters")
    return dict(input_tokens=uncached, cache_read_tokens=read, cache_write_tokens=written, output_tokens=output)
LEAN_JOURNAL = "orcharness-bash.jsonl"
# Harbor's exceptions that say the infrastructure, not the harness, ended a trial (the list of
# codeharness-tbench/bilan.py), plus any exception without a verifier reward. A time limit
# (AgentTimeoutError) is the harness's: its trial keeps its verifier reward and stays in.
INFRASTRUCTURE = {"AgentSetupTimeoutError", "EnvironmentStartTimeoutError", "NonZeroAgentExitCodeError"}
ORCHARNESS_JOURNAL = "journal.sqlite3"
# Stops of orcharness-bash's claude backend that are not the model's: Claude Code ended in error
# (signed out, API unreachable...; its `result` line says which), or its session exposed
# another tool than `bash` (another Claude Code version).
CLAUDE_STOPS = {"claude_error": "ClaudeError", "tool_check": "ToolCheck"}


def requests(lines: list[dict]) -> list[dict]:
    """The request lines of a orcharness-bash journal, the last one of each `message_id`: the claude
    backend journals a request before its tool call runs, then again if later frames add to it."""
    last = {}
    for i, r in enumerate(lines):
        if r.get("role") == "assistant":
            last[r.get("message_id") or i] = r
    return list(last.values())


# Token kinds of a request line, and their name in Claude Code's `modelUsage`.
MODEL_USAGE = {"input_tokens": "inputTokens", "cache_read_tokens": "cacheReadInputTokens",
               "cache_write_tokens": "cacheCreationInputTokens", "output_tokens": "outputTokens"}
# The same, in the `usage` of Claude Code's `result` (all models together).
RESULT_USAGE = {"input_tokens": "input_tokens", "cache_read_tokens": "cache_read_input_tokens",
                "cache_write_tokens": "cache_creation_input_tokens", "output_tokens": "output_tokens"}


def lean_cost(lines: list[dict], default_model: str | None) -> float | None:
    """Cost of a orcharness-bash journal at each model's price: the model of each request
    (`default_model` for a line without one, the api backend's), raised per kind to Claude
    Code's `modelUsage` when it counted more (frames not seen, another model's requests), and
    for a single model to the `result`'s `usage`. The 5 min writes the `result` counts beyond
    the frames' go to the writes the frames did not split; the rest is priced at the journal's
    `cache_ttl` (its `start` line), else at 1 h as orcharness-kernel does (`split` in
    engine/usage.rs), except the api backend's, which asks 5 min writes only. A model without a
    price leaves the cost unknown."""
    ttl = next((r.get("cache_ttl") for r in lines if r.get("role") == "start"), None)
    model_of = lambda name: (name or default_model or "").rsplit("/", 1)[-1]  # noqa: E731
    per = {}
    for r in requests(lines):
        seen = per.setdefault(model_of(r.get("model")), Counter())
        for key in (*MODEL_USAGE, "cache_write_5m_tokens", "cache_write_1h_tokens"):
            seen[key] += r.get(key) or 0
        # The api backend (its lines carry no `message_id`) asks 5 min breakpoints only
        # (src/api.rs): its writes without a split, in older journals, are 5 min ones.
        if not r.get("message_id") and r.get("cache_write_5m_tokens") is None \
                and r.get("cache_write_1h_tokens") is None:
            seen["cache_write_5m_tokens"] += r.get("cache_write_tokens") or 0
    result = next((r for r in lines if r.get("role") == "result"), {})
    for model, usage in (result.get("model_usage") or {}).items():
        seen = per.setdefault(model, Counter())
        for key, name in MODEL_USAGE.items():
            seen[key] = max(seen[key], (usage or {}).get(name) or 0)
    usage = result.get("usage") or {}
    used = {m: n for m, n in per.items() if any(n[key] for key in MODEL_USAGE)}
    if len(used) <= 1 and any(usage.get(name) for name in RESULT_USAGE.values()):
        model = next(iter(used), model_of(None))
        n = used[model] = per.setdefault(model, Counter())
        for key, name in RESULT_USAGE.items():
            n[key] = max(n[key], usage.get(name) or 0)
    spare = ((usage.get("cache_creation") or {}).get("ephemeral_5m_input_tokens") or 0) \
        - sum(n["cache_write_5m_tokens"] for n in per.values())
    for model in sorted(used):
        n = used[model]
        unsplit = n["cache_write_tokens"] - n["cache_write_5m_tokens"] - n["cache_write_1h_tokens"]
        take = max(0, min(unsplit, spare))
        n["cache_write_5m_tokens"] += take
        spare -= take
        if ttl == "5m":
            n["cache_write_5m_tokens"] += max(0, unsplit - take)
    usd = 0.0
    for model, n in used.items():
        short = min(n["cache_write_5m_tokens"], n["cache_write_tokens"])
        tokens = (n["input_tokens"], n["cache_read_tokens"], short, n["output_tokens"], n["cache_write_tokens"] - short)
        cost = catalog_cost(model, tokens)
        if cost is None:
            return None
        usd += cost
    return usd


def lean_totals(lines: list[dict]) -> dict:
    """Totals of a orcharness-bash journal: its `summary` line (the claude backend reconciles it
    with Claude Code's `result`), else its request lines: a trial cut by the time limit has
    no `summary` line, its requests still count."""
    turns = requests(lines)
    summary = next((r for r in lines if r.get("role") == "summary"), {})
    total = lambda key: summary[key] if key in summary else sum(r.get(key) or 0 for r in turns)  # noqa: E731
    return {
        "turns": summary.get("turns", len(turns)),
        "input_tokens": total("input_tokens"),
        "output_tokens": total("output_tokens"),
        "cache_read_tokens": total("cache_read_tokens"),
        "cache_write_tokens": total("cache_write_tokens"),
        "tool_errors": sum(1 for r in lines if r.get("role") == "tool" and r.get("is_error")),
        "stop": summary.get("stop"),
        "api_error": next((r.get("error") for r in lines if r.get("role") == "error"), None),
    }


def api_failure(error: str | None) -> bool:
    """The API, not the model, ended a run of the api backend: connection lost or refused, key
    refused, rate limit, server error or unknown model, as src/api.rs reports them once its
    retries are spent. A 400 (a conversation too long, a bad request) stays the harness's."""
    if not error:
        return False
    if error.startswith(("transport error", "reading response")):
        return True
    match = re.search(r"(?:^HTTP | a répondu HTTP )(\d{3})(?=[: ]|$)", error)
    return bool(match and (int(match[1]) in (401, 403, 404, 429) or 500 <= int(match[1]) < 600))


def read_jsonl(path: Path) -> list[dict]:
    """A trial killed at its time limit may leave its last line cut, even inside a multibyte
    character: that line alone is dropped. Split the bytes on "\n" only: `splitlines` also
    splits on U+2028, which JSON strings may hold raw."""
    lines = [line for line in path.read_bytes().split(b"\n") if line.strip()]
    records = [json.loads(line.decode("utf-8")) for line in lines[:-1]]
    try:
        records += [json.loads(line.decode("utf-8")) for line in lines[-1:]]
    except (UnicodeDecodeError, json.JSONDecodeError):
        pass
    return records


def orcharness_totals(journal: Path) -> dict:
    """orcharness-kernel's own count (budget.usage, as its Harbor agent reads it), its API
    requests (engine.claude.request) and its failed kernel cells (run_code)."""
    with closing(sqlite3.connect(journal.resolve().as_uri() + "?mode=ro", uri=True)) as db:
        rows = lambda kind: [json.loads(r[0]) for r in db.execute(  # noqa: E731
            "SELECT payload FROM events WHERE kind = ? ORDER BY seq", (kind,))]
        usage = rows("budget.usage")
        terminal = db.execute(
            "SELECT kind,payload FROM events WHERE kind IN ('turn.failed','turn.finished','turn.started') "
            "ORDER BY seq DESC LIMIT 1").fetchone()
        failure = json.loads(terminal[1]) if terminal and terminal[0] == "turn.failed" else {}
        models = [m for r in usage for m in r.get("models") or []]
        total = lambda *keys: sum(m.get(k, 0) for m in models for k in keys)  # noqa: E731
        priced = usage and usage[-1].get("priced") is True and isinstance(usage[-1].get("usd"), (int, float))
        return {
            "stop": failure.get("reason"),
            "api_error": failure.get("error"),
            "provider_kind": (failure.get("refusal") or {}).get("kind"),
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


def freehand_harbor(agent: Path, task: str, model: str | None) -> dict:
    root = agent / "harness"
    if task not in WITNESS_TASKS:
        raise ValueError(f"{task}: outside the software batch of the Harbor control")
    if not root.is_dir():
        return dict(infra_error="NoJournal")
    if not root.resolve().is_relative_to(agent.resolve()):
        raise ValueError(f"{task}: FreeHand folder outside the attempt's artifacts")
    def artifact(name):
        path = (root / name).resolve()
        return path if path.is_relative_to(root.resolve()) and path.is_file() else None
    if any(not (p := artifact(name)) or hashlib.sha256(p.read_bytes()).hexdigest() != expected
           for name, expected in FREEHAND_PAYLOAD.items()):
        raise ValueError(f"{task}: FreeHand control files differ from {FREEHAND_REV}")
    config = artifact("config.json")
    if not config:
        raise ValueError(f"{task}: FreeHand control configuration missing")
    cfg = json.loads(config.read_text())
    if not model or cfg.get("model") != model.split("/", 1)[-1]:
        raise ValueError(f"{task}: model of the FreeHand configuration differs from the Harbor model")
    if cfg.get("provider") != "openai-responses" or cfg.get("auth") != "none" or cfg.get("stream") is not False:
        raise ValueError(f"{task}: FreeHand protocol or authentication mode outside the contract")
    endpoint = urlsplit(cfg.get("api_base") or "")
    if (endpoint.scheme not in {"https", "http"} or not endpoint.hostname or endpoint.username is not None
            or endpoint.path != "/v1" or endpoint.query or endpoint.fragment):
        raise ValueError(f"{task}: FreeHand relay URL outside the contract")
    transport = "openai-responses"
    journal, meta_path = artifact("log/journal.jsonl"), artifact(".state/meta.json")
    meta = json.loads(meta_path.read_text()) if meta_path else {}
    records = read_jsonl(journal) if journal else []
    calls = [r for r in records if r.get("kind") == "model_call"]
    total = freehand_usage(calls, meta)
    if not calls and not meta:
        total["infra_error"] = "NoJournal"
    total.update(transport=transport, effort=cfg.get("reasoning_effort"),
                 witness_revision=FREEHAND_REV, stop=meta.get("status"), journal=str(journal) if records else None,
                 turns=meta.get("model_calls", len(calls) if calls else None),
                 tool_calls=meta.get("tool_calls"))
    return total


def collect(harness: str, job: Path) -> list[dict]:
    """One common-format line per Harbor trial of `job` (`<task>__<id>/result.json`)."""
    if harness not in (*HARNESSES, "freehand"):
        raise ValueError(f"harness: one of {(*HARNESSES, 'freehand')}, got {harness!r}")
    lines = []
    for result_file in sorted(job.glob("*__*/result.json")):
        result = json.loads(result_file.read_text())
        agent_dir = result_file.parent / "agent"
        agent_config = (result.get("config") or {}).get("agent") or {}
        model = agent_config.get("model_name")
        reward = ((result.get("verifier_result") or {}).get("rewards") or {}).get("reward")
        exception = (result.get("exception_info") or {}).get("exception_type")
        line = {
            "harness": harness,
            "task_id": (result.get("task_name") or result_file.parent.name.split("__")[0]).split("/")[-1],
            "task_checksum": result.get("task_checksum"),
            "model": model,
            "effort": (agent_config.get("kwargs") or {}).get("effort"),
            "transport": "claude-code-oauth",
            "success": reward == 1,
            "turns": None, "input_tokens": None, "output_tokens": None,
            "cache_read_tokens": None, "cache_write_tokens": None, "cost_usd": None,
            "duration_s": seconds(result.get("agent_execution")),
            "tool_errors": None,
            "journal": None,
            # orcharness-bash's stop reason (end_turn, max_tool_calls, api_error...); null for orcharness-kernel.
            "stop": None,
            # Without a verifier reward (Docker failure, cancelled job), the harness was not judged.
            "infra_error": exception if exception in INFRASTRUCTURE or (exception and reward is None) else None,
        }
        error = None
        if harness == "freehand":
            adapter = "freehand_witness_agent:FreehandWitnessAgent"
            if adapter not in (agent_config.get("name"), agent_config.get("import_path")) or agent_config.get("env"):
                raise ValueError(f"{line['task_id']}: FreeHand Harbor adapter or environment outside the contract")
            line["transport"] = None
            totals = freehand_harbor(agent_dir, line["task_id"], model)
            line["infra_error"] = line["infra_error"] or totals.pop("infra_error", None)
            line.update(totals)
        elif harness == "orcharness-bash" and (agent_dir / LEAN_JOURNAL).is_file():
            journal = agent_dir / LEAN_JOURNAL
            records = read_jsonl(journal)
            totals = lean_totals(records)
            error = totals.pop("api_error")
            line["infra_error"] = line["infra_error"] or CLAUDE_STOPS.get(totals["stop"])
            totals["cost_usd"] = lean_cost(records, model)
            line.update(totals, journal=str(journal))
            start = next((r for r in records if r.get("role") == "start"), {})
            line["effort"] = start.get("effort", line["effort"])
            line["profile"] = start.get("profile")
            if start.get("backend") == "api":
                line["transport"] = "anthropic-messages"
        elif harness == "orcharness-bash":
            # orcharness-bash never started (usage error 2, no container found, binary not runnable):
            # not a model failure. Its reason is in agent/orcharness-bash.txt.
            line["infra_error"] = line["infra_error"] or "NoJournal"
        elif (agent_dir / ORCHARNESS_JOURNAL).is_file():
            journal = agent_dir / ORCHARNESS_JOURNAL
            totals = orcharness_totals(journal)
            error = totals.pop("api_error")
            if totals.pop("provider_kind") in {"overloaded", "connection", "quota", "spend_cap", "rate_limited"}:
                line["infra_error"] = line["infra_error"] or "ApiError"
            line.update(totals, journal=str(journal))
        else:
            line["infra_error"] = line["infra_error"] or "NoJournal"
        if api_failure(error):
            line["infra_error"] = line["infra_error"] or "ApiError"
        line["cause"] = error or line["stop"] or exception
        if line["infra_error"] in ("ApiError", "ClaudeError"):
            line["outcome"] = "provider_failure"
        elif line["infra_error"]:
            line["outcome"] = "invalid" if line["infra_error"] == "ToolCheck" else "infrastructure"
        elif line["success"]:
            line["outcome"] = "success"
        elif line["stop"] in ("max_turns", "max_tool_calls", "budget", "tool_call_limit") or exception == "AgentTimeoutError":
            line["outcome"] = "limit"
        else:
            line["outcome"] = "task_failure"
        lines.append(line)
    return lines


def profiles(lines: list[dict]) -> set[str]:
    """The distinct harness profiles of `lines` (null: a journal without one, or another harness)."""
    return {json.dumps(line.get("profile"), sort_keys=True) for line in lines}


def one_profile(lines: list[dict], what: str) -> None:
    """Runs of orcharness-bash compare only when they ran the same harness: the same prompt,
    tools and flags (its `start` line's `profile`)."""
    if len(found := profiles(lines)) > 1:
        raise ValueError(f"{what}: {len(found)} different orcharness-bash profiles ({'; '.join(sorted(found))})")


# Harbor kwargs that may differ without changing the measure: where the binary sits on the host,
# the port of the OAuth relay.
FREE_KWARGS = {"bin_dir", "relay"}


def contract_gaps(job: Path, expected: dict[str, str], reference: Path | None = None) -> list[str]:
    """Every term of `expected` (a dotted path of the trial's `config`, `agent.kwargs.max_tool_calls`
    for instance) that a trial of `job` played with another value; any `agent.kwargs` entry that
    `expected` does not name (an `effort`, other `flags`), except FREE_KWARGS; a task played more than
    once; and, with `reference` (the other arm's job), a task whose `task_checksum` differs from
    there. Numbers compare as numbers: Harbor decodes `--ak` values as JSON and stores multipliers
    as floats."""
    def same(got, want: str) -> bool:
        try:
            return float(got) == float(want)
        except (TypeError, ValueError):
            return str(got) == want

    def checksums(directory: Path) -> dict[str, list]:
        seen = {}
        for result_file in sorted(directory.glob("*__*/result.json")):
            result = json.loads(result_file.read_text())
            task = (result.get("task_name") or result_file.parent.name.split("__")[0]).split("/")[-1]
            seen.setdefault(task, []).append(result.get("task_checksum"))
        return seen

    named = {path.split(".", 2)[2] for path in expected if path.startswith("agent.kwargs.")}
    gaps = []
    for result_file in sorted(job.glob("*__*/result.json")):
        config = json.loads(result_file.read_text()).get("config") or {}
        for path, want in expected.items():
            got = config
            for key in path.split("."):
                got = got.get(key) if isinstance(got, dict) else None
            if not same(got, want):
                gaps.append(f"{result_file.parent.name}: {path} = {got!r}, contract {want!r}")
        kwargs = (config.get("agent") or {}).get("kwargs") or {}
        for key in sorted(set(kwargs) - named - FREE_KWARGS):
            gaps.append(f"{result_file.parent.name}: agent.kwargs.{key} = {kwargs[key]!r}, outside the contract")
    played = checksums(job)
    gaps += [f"{task}: {len(sums)} attempts, contract 1" for task, sums in played.items() if len(sums) > 1]
    if reference is not None:
        other = checksums(reference)
        gaps += [f"{task}: task_checksum {sums[0]!r}, {other[task][0]!r} in {reference}"
                 for task, sums in played.items() if task in other and sums[0] != other[task][0]]
    return gaps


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


def gap(lines: list[dict]) -> tuple:
    """A different verdict first, then the largest difference of total tokens."""
    return (len({r["success"] for r in lines}) > 1, max(map(tokens, lines)) - min(map(tokens, lines)))


def duplicates(lines: list[dict]) -> list[str]:
    """`harness/task` with more than one trial: the format is one line per task (PRD 04), and
    keeping one of them would pick a verdict silently."""
    counts = Counter(f"{r['harness']}/{r['task_id']}" for r in lines)
    return sorted(k for k, n in counts.items() if n > 1)


def exit_rule(by: dict, points: int) -> list[str]:
    """The owner's rule: the verify arm is kept only if its success rate beats the product-defaults
    arm by `points` at least, on the tasks both judged (orcharness-bash's exclusions do not enter it),
    with what it spent more in tokens and in cost."""
    base, verify = by[BASE_ARM], by[VERIFY_ARM]
    common = sorted(t for t in base if t in verify and not base[t]["infra_error"] and not verify[t]["infra_error"])
    if not common:
        return ["", "## Exit rule", "", f"No task judged for {BASE_ARM} and {VERIFY_ARM}: rule not applicable."]
    stats = {arm: summary([by[arm][t] for t in common]) for arm in (BASE_ARM, VERIFY_ARM)}
    delta = stats[VERIFY_ARM]["rate"] - stats[BASE_ARM]["rate"]
    spent = {arm: sum(tokens(by[arm][t]) for t in common) for arm in (BASE_ARM, VERIFY_ARM)}
    extra_tokens = 100 * (spent[VERIFY_ARM] / spent[BASE_ARM] - 1) if spent[BASE_ARM] else None
    costs = [stats[arm]["total_cost"] for arm in (BASE_ARM, VERIFY_ARM)]
    extra_cost = 100 * (costs[1] / costs[0] - 1) if None not in costs and costs[0] else None
    kept = delta >= points
    return [
        "", "## Exit rule", "",
        f"{VERIFY_ARM} is kept if it beats {BASE_ARM} by at least {points} points of success rate, "
        f"on the {len(common)} tasks judged for both (one task is worth {fmt(100 / len(common), 1)} "
        "points; two launches of the same arm can differ by one task).", "",
        f"| Measure | {BASE_ARM} | {VERIFY_ARM} |", "| --- | --- | --- |",
        f"| Success | {stats[BASE_ARM]['passed']}/{len(common)} ({fmt(stats[BASE_ARM]['rate'], 1)} %) | "
        f"{stats[VERIFY_ARM]['passed']}/{len(common)} ({fmt(stats[VERIFY_ARM]['rate'], 1)} %) |",
        f"| Total tokens | {fmt(spent[BASE_ARM])} | {fmt(spent[VERIFY_ARM])} |",
        f"| Total cost ($) | {fmt(costs[0], 2)} | {fmt(costs[1], 2)} |", "",
        f"Gap: {delta:+.1f} points; extra cost in tokens: "
        f"{'n/a' if extra_tokens is None else f'{extra_tokens:+.1f} %'}; extra cost in dollars: "
        f"{'n/a' if extra_cost is None else f'{extra_cost:+.1f} %'}.",
        f"Verdict: **{VERIFY_ARM} {'kept' if kept else 'not kept'}** "
        f"({fmt(delta, 1)} points, threshold {points}).",
    ]


def report(runs: list[list[dict]], exit_points: int | None = None) -> str:
    if twice := duplicates([line for lines in runs for line in lines]):
        raise ValueError(f"report: several trials for {', '.join(twice)}")
    by = {}
    for lines in runs:
        for line in lines:
            by.setdefault(line["harness"], {})[line["task_id"]] = line
    if "freehand" in by:
        raise ValueError("report: use witness to check and compare the FreeHand control")
    arms = [h for h in HARNESSES if h in by] + sorted(h for h in by if h not in HARNESSES)
    if len(arms) not in (2, 3):
        raise ValueError(f"report: two or three arms expected, found {arms}")
    for arm in arms:
        one_profile(list(by[arm].values()), f"report: arm {arm}")
    # Same tasks, without an infrastructure error in any arm: the fair comparison.
    shared = sorted(t for t in by[arms[0]] if all(t in by[h] and not by[h][t]["infra_error"] for h in arms))
    excluded = sorted(set().union(*(by[h] for h in arms)) - set(shared))
    if not shared:
        raise ValueError(f"report: no task judged for every arm ({len(excluded)} excluded: "
                         "infrastructure error or not played by every arm)")
    stats = {h: summary([by[h][t] for t in shared]) for h in arms}
    out = [
        "# orcharness-bash / orcharness-kernel comparison bench",
        "",
        f"Tasks compared: {len(shared)} (played by every arm without an infrastructure error).",
        "Common limit: tool calls (bash command / `run_code` cell) and time; the number of requests "
        "to the model is not capped the same way (orcharness-kernel v0.2.4 has no such cap).",
    ]
    for arm in arms:
        attempts = list(by[arm].values())
        delivered = sum(r["success"] for r in attempts)
        cost = summary(attempts)["total_cost"]
        per_delivery = None if cost is None or not delivered else cost / delivered
        out.append(f"{arm}: {delivered}/{len(attempts)} tasks delivered over all attempts, "
                   f"total cost {fmt(cost, 2)} $, cost per delivery {fmt(per_delivery, 2)} $.")
    if VERIFY_ARM in arms:
        out.append(f"{VERIFY_ARM}: orcharness-kernel counts the tool call limit per turn and its goal "
                   "loop opens a turn per restart; for this arm, the effective common limit is time.")
    if excluded:
        out.append(f"Tasks excluded: {len(excluded)} ({', '.join(excluded)}).")
    out += ["", "## Aggregated results", "", "| Measure | " + " | ".join(arms) + " |",
            "| --- |" + " --- |" * len(arms)]
    row = lambda label, f: out.append(f"| {label} | " + " | ".join(f(stats[h]) for h in arms) + " |")  # noqa: E731
    row("Success", lambda s: f"{s['passed']}/{s['tasks']} ({fmt(s['rate'], 1)} %)")
    row("Total cost ($)", lambda s: fmt(s["total_cost"], 2))
    row("Cost per successful task ($)", lambda s: fmt(s["cost_per_success"], 2))
    for key, label, digits in (
        ("turns", "Turns", 0), ("input_tokens", "Input tokens", 0), ("output_tokens", "Output tokens", 0),
        ("cache_read_tokens", "Cache read tokens", 0), ("cache_write_tokens", "Cache written tokens", 0),
        ("cost_usd", "Cost per task ($)", 2), ("duration_s", "Duration (s)", 0), ("tool_errors", "Tool errors", 0),
    ):
        row(f"{label}: median / p90", lambda s: f"{fmt(s[key][0], digits)} / {fmt(s[key][1], digits)}")
    if exit_points is not None and BASE_ARM in arms and VERIFY_ARM in arms:
        out += exit_rule(by, exit_points)
    names = " / ".join(arms)
    out += ["", "Tool errors: not comparable from one harness to the other. orcharness-bash counts each bash command "
            "that exited in error or was cut (a `grep` without a result counts); orcharness-kernel, each "
            "`run_code` cell whose Python code raised an exception.",
            "", "## The 5 tasks with the largest gap", "",
            "Order: different verdict first, then largest gap in total tokens.", "",
            f"| Task | Success {names} | Tokens {names} | Turns {names} | "
            + " | ".join(f"Journal {h}" for h in arms) + " |",
            "| --- |" + " --- |" * (3 + len(arms))]
    verdict = lambda r: "yes" if r["success"] else "no"  # noqa: E731
    for task in sorted(shared, key=lambda t: gap([by[h][t] for h in arms]), reverse=True)[:5]:
        lines = [by[h][task] for h in arms]
        out.append(f"| {task} | {' / '.join(map(verdict, lines))} | {' / '.join(fmt(tokens(r)) for r in lines)} | "
                   f"{' / '.join(fmt(r['turns']) for r in lines)} | "
                   + " | ".join(f"`{r['journal'] or 'absent'}`" for r in lines) + " |")
    return "\n".join(out) + "\n"


def witness_report(candidate: list[dict], reference: list[dict], model: str, effort: str) -> str:
    if not candidate or not reference:
        raise ValueError("witness: both Harbor jobs must hold attempts")
    if twice := duplicates(candidate + reference):
        raise ValueError(f"witness: several attempts for {', '.join(twice)}")
    by_task = {r["task_id"]: r for r in reference}
    pairs = []
    for row in candidate:
        task = row["task_id"]
        other = by_task.get(task, {})
        if (task not in WITNESS_TASKS or not row["task_checksum"] or row["task_checksum"] != other.get("task_checksum")):
            raise ValueError(f"{task}: Harbor digest missing or different from the reference")
        for r in (other, row):
            if (r.get("model") or "").split("/", 1)[-1] != model.split("/", 1)[-1]:
                raise ValueError(f"{task}: the Harbor model differs from {model}")
        if row.get("witness_revision") and row["effort"] != effort:
            raise ValueError(f"{task}: FreeHand effort different from {effort}")
        pairs.append((other, row))
    name = reference[0]["harness"]
    verified = sum(bool(r.get("witness_revision")) for r in candidate)
    out = [f"# FreeHand Harbor control ({FREEHAND_REV[:8]})", "",
           f"Declared model {model}. Expected FreeHand effort {effort}, checked for {verified}/{len(candidate)} attempts.",
           f"The {len(pairs)} tasks of the control have the same Harbor digest as those of the {name} arm.", "",
           "| task | arm | transport | observed effort | verdict | input | output | cache read | cache written | requests | duration s | catalog cost $ |",
           "|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for pair in pairs:
        for r in pair:
            verdict = r.get("infra_error") or ("success" if r["success"] else "failure")
            out.append("| %s | %s | %s | %s | %s | %s | %s | %s | %s | %s | %s | %s |" % (
                r["task_id"], r["harness"], r.get("transport") or "unknown", r.get("effort") or "not given",
                verdict, *(fmt(r[k]) for k in ("input_tokens", "output_tokens", "cache_read_tokens",
                                                "cache_write_tokens", "turns")), fmt(r["duration_s"], 1), fmt(r["cost_usd"], 4)))
    measured = [(ref, run) for ref, run in pairs if not ref["infra_error"] and not run["infra_error"]
                and run.get("transport") and ref.get("transport") == run["transport"]
                and run.get("effort") and ref.get("effort") == run["effort"]]
    out += ["", f"Tasks paired with equal transport and effort: {len(measured)}.",
            "The FreeHand attempts on Responses keep the catalog cost unknown for this Anthropic table."]
    if measured:
        baseline, witness = map(list, zip(*measured))
        for label, rows in ((name, baseline), ("freehand", witness)):
            s = summary(rows)
            out.append(f"{label}: {s['passed']}/{s['tasks']} successes, catalog cost {fmt(s['total_cost'], 4)} $.")
    return "\n".join(out) + "\n"


def repro(first: list[dict], second: list[dict]) -> tuple[bool, str]:
    """Two runs of the same harness on the same tasks agree when their successes differ by one
    task at most. A task not judged in one run (infrastructure error) could have gone either
    way: the agreement holds only if it holds whatever those tasks would have given."""
    harnesses = [{r["harness"] for r in run} for run in (first, second)]
    if any(len(h) != 1 for h in harnesses) or harnesses[0] != harnesses[1]:
        return False, f"harness: a single and identical one expected on both sides, found {harnesses}"
    if twice := duplicates(first) + duplicates(second):
        return False, f"duplicate attempts: {', '.join(twice)}"
    try:
        one_profile(first + second, "profile")
    except ValueError as e:
        return False, str(e)
    tasks =[{r["task_id"] for r in run} for run in (first, second)]
    if tasks[0] != tasks[1]:
        return False, (f"different scopes: {len(tasks[0])} then {len(tasks[1])} tasks, "
                       f"{len(tasks[0] ^ tasks[1])} played on one side only")
    valid = [{r["task_id"]: r for r in run if not r["infra_error"]} for run in (first, second)]
    common = sorted(set(valid[0]) & set(valid[1]))
    if not common:
        return False, "no task judged in both runs"
    a, b = (sum(1 for t in common if run[t]["success"]) for run in valid)
    # Bounds of the full-set gap (first minus second): an unjudged side may have gone either way,
    # a judged side keeps its known outcome.
    low = high = a - b
    unjudged = sorted(tasks[0] - set(common))
    for t in unjudged:
        outcomes = [{int(run[t]["success"])} if t in run else {0, 1} for run in valid]
        gaps = [x - y for x in outcomes[0] for y in outcomes[1]]
        low, high = low + min(gaps), high + max(gaps)
    message = f"successes on {len(common)} common tasks: {a} then {b} (gap {abs(a - b)}, tolerance 1)"
    if max(abs(low), abs(high)) <= 1:
        return True, message
    if low > 1 or high < -1:
        return False, message
    return False, (f"{message}; incomplete: depending on {len(unjudged)} unjudged task(s), the gap would range "
                   f"from {low} to {high}")


def main(argv: list[str]) -> int:
    usage = (__doc__ or "Usage: bench_results.py\n\nSee bench/README.md.").split("\n\n")[1]
    if len(argv) == 3 and argv[0] == "collect":
        try:
            lines = collect(argv[1], Path(argv[2]))
        except ValueError as e:
            print(e, file=sys.stderr)
            return 1
        for line in lines:
            print(json.dumps(line, ensure_ascii=False))
        return 0
    if len(argv) == 6 and argv[0] == "witness":
        _, candidate, arm, reference, model, effort = argv
        try:
            sys.stdout.write(witness_report(collect("freehand", Path(candidate)),
                                            collect(arm, Path(reference)), model, effort))
        except ValueError as e:
            print(e, file=sys.stderr)
            return 1
        return 0
    if argv[:1] == ["report"]:
        points, files = None, argv[1:]
        if files[:1] == ["--exit-points"] and len(files) > 1 and files[1].isdigit():
            points, files = int(files[1]), files[2:]
        if len(files) not in (2, 3):
            print(usage, file=sys.stderr)
            return 2
        try:
            text = report([read_jsonl(Path(p)) for p in files], points)
        except ValueError as e:
            print(e, file=sys.stderr)
            return 1
        sys.stdout.write(text)
        return 0
    if len(argv) >= 4 and argv[0] == "check" and all("=" in a for a in argv[3:]):
        gaps = contract_gaps(Path(argv[1]), dict(a.split("=", 1) for a in argv[3:]), Path(argv[2]))
        print("\n".join(gaps), file=sys.stderr)
        return 1 if gaps else 0
    if len(argv) == 3 and argv[0] == "repro":
        ok, message = repro(read_jsonl(Path(argv[1])), read_jsonl(Path(argv[2])))
        print(message)
        return 0 if ok else 1
    print(usage, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
