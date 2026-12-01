#!/usr/bin/env python3
"""Run a matched termorcharness corpus benchmark and score exact results from its journal."""

import argparse
import json
import os
import re
import sqlite3
import subprocess
import tempfile
import time
from pathlib import Path

PARTITIONS = ("north", "south", "west")
EVIDENCE = (
    "The webhook ack succeeded while the database commit was still pending. "
    "When the failed transaction was retried, the customer was charged twice.",
    "We acknowledged the provider callback before the transaction finished. "
    "The follow-up retry later issued a duplicate debit to the same account.",
    "An early acknowledgement escaped the transaction boundary. There were two "
    "charges after the same event was replayed and the first transaction rolled back.",
)
DISTRACTORS = (
    "The transaction committed before we acknowledged the webhook. A replay was deduplicated.",
    "The webhook acknowledgement preceded an unrelated read transaction. No debit was issued.",
    "The browser displayed the same confirmed charge twice. The ledger has one debit.",
    "A retry produced two email receipts. The database recorded one charge.",
)
PROMPT = """Analyze the reports under corpus/ in the worktree. Identify every ID where a webhook was acknowledged before its write transaction completed and a retry caused a duplicate actual charge. Only count cases where both conditions are confirmed. Use run_code to load and filter the files, keeping large data in Python. Do not change files. Return only a JSON array of matching IDs, sorted lexicographically."""


def fixture(worktree):
    worktree.mkdir()
    oracle = []
    for partition_index, partition in enumerate(PARTITIONS):
        folder = worktree / "corpus" / partition
        folder.mkdir(parents=True)
        targets = (5 + partition_index, 27 + partition_index * 3, 62 + partition_index)
        for index in range(80):
            incident = f"{partition}-{index:03d}"
            if index in targets:
                note = EVIDENCE[targets.index(index)]
                oracle.append(incident)
            else:
                note = DISTRACTORS[index % len(DISTRACTORS)]
            boilerplate = "\n".join(
                f"{minute:03d}m Health snapshot. Retry jitter stable. Billing queue polled."
                for minute in range(96)
            )
            (folder / f"{incident}.txt").write_text(
                f"Incident {incident}\n\n{boilerplate}\n\nInvestigation outcome\n{note}\n",
                encoding="utf-8",
            )
    git = ["git", "-C", str(worktree)]
    subprocess.run([*git, "init", "-q", "-b", "main"], check=True)
    subprocess.run([*git, "add", "corpus"], check=True)
    subprocess.run(
        [*git, "-c", "user.name=termorcharness Bench", "-c", "user.email=bench@example.invalid",
         "commit", "-qm", "Corpus fixture"], check=True,
    )
    return sorted(oracle)


def score(data, runtime, oracle, returncode, elapsed):
    journal = data / "journal.sqlite3"
    if not journal.is_file():
        return {"runtime": runtime, "exitCode": returncode, "seconds": elapsed, "passed": False,
                "reason": "No journal was created"}
    with sqlite3.connect(journal) as db:
        db.execute("PRAGMA query_only = ON")
        events = [(kind, json.loads(payload)) for kind, payload in db.execute(
            "SELECT kind, payload FROM events ORDER BY seq"
        )]
    response = next((p.get("text", "") for kind, p in reversed(events) if kind == "engine.message"), "")
    try:
        answer = json.loads(re.sub(r"^```(?:json)?\s*|\s*```$", "", response.strip()))
    except json.JSONDecodeError:
        answer = None
    usage = {"engine": {"tokens": 0, "usd": 0.0}, "agent": {"tokens": 0, "usd": 0.0}}
    for kind, event in events:
        if kind == "budget.usage" and event.get("source") in usage:
            fields = usage[event["source"]]
            fields["tokens"] += event["added"]["tokens"]
            if event["priced"] and fields["usd"] is not None:
                fields["usd"] += event["added"]["usd"]
            else:
                fields["usd"] = None
    queries = [p for kind, p in events if kind == "kernel.query_finished"]
    unknown = any(kind == "budget.unmeasured" for kind, _ in events)
    fitted = (runtime == "baseline" and not queries or runtime == "rlm" and len(queries) == 3
              and all(p["status"] == "ok" and p["measured"] for p in queries))
    return {"runtime": runtime, "exitCode": returncode, "seconds": elapsed, "answer": answer,
            "correct": answer == oracle, "passed": returncode == 0 and answer == oracle and fitted
            and not unknown and usage["engine"]["tokens"] > 0, "usage": usage,
            "queries": queries, "usageMissing": unknown}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--model", required=True)
    parser.add_argument("--codex-home", type=Path, help="Use an existing authenticated Codex home")
    parser.add_argument("--effort", default="low")
    parser.add_argument("--budget-tokens", type=int, default=160000)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--reverse", action="store_true", help="Run the RLM arm first")
    options = parser.parse_args()
    binary = options.binary.resolve(strict=True)
    root = Path(tempfile.mkdtemp(prefix="termorcharness-rlm-bench-")).resolve()
    print(f"Run evidence in {root}", flush=True)
    oracle = fixture(root / "fixture")
    report = {"model": options.model, "effort": options.effort, "budgetTokens": options.budget_tokens,
              "oracle": oracle, "arms": []}
    arms = ("rlm", "baseline") if options.reverse else ("baseline", "rlm")
    # Preserve the invoking operator's connection. Explicit flags select each arm.
    env = {key: value for key, value in os.environ.items() if key != "TERMORCHARNESS_FLAGS"}
    with options.output.open("x", encoding="utf-8") as output:
        for runtime in arms:
            data = root / runtime
            instruction = PROMPT
            if runtime == "rlm":
                instruction += " For each of north, south and west, choose candidate excerpts locally and call termorcharness.llm_query exactly once on that partition. Aggregate the three results in Python."
            args = [str(binary), "--data", str(data), "--yes", "--engine", "codex@termorcharness",
                    "--model", options.model, "--effort", options.effort, "--budget-tokens", str(options.budget_tokens),
                    "--flag", f"kernel.rlm={'on' if runtime == 'rlm' else 'off'}"]
            if options.codex_home:
                args += ["--codex-home", str(options.codex_home.resolve(strict=True))]
            args += ["run", str(root / "fixture"), instruction]
            started = time.monotonic()
            with (root / f"{runtime}.log").open("w", encoding="utf-8") as log:
                try:
                    result = subprocess.run(args, env=env, stdout=log, stderr=subprocess.STDOUT, timeout=240)
                    status = result.returncode
                except subprocess.TimeoutExpired:
                    status = 124
            report["arms"].append(score(data, runtime, oracle, status, round(time.monotonic() - started, 3)))
            output.seek(0)
            json.dump(report, output, indent=2)
            output.write("\n")
            output.truncate()
            output.flush()
    return 0 if all(arm["passed"] for arm in report["arms"]) else 1


if __name__ == "__main__":
    raise SystemExit(main())
