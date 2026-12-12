#!/usr/bin/env python3
"""Prepare a matched mission campaign or grade a retained Git checkpoint offline."""
import argparse
import hashlib
import json
from pathlib import Path
import sqlite3
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from decisive import cost_summary, finite_number, h3_verdict, json_safe, paired, success_effect
from orchestration_campaign import HARBOR_PROTOCOL, PROTOCOL_PATH, git
from orchestration_corpus import Case, OID, compare_tree, expected_entries, schedule, tree_entries
from orchestration_host import RunError, events, select

ARMS = ("solo", "manual-0.2.24", "missions")
MANUAL_REVISION = "30d3fed2c8ecfcb7e8e151bbaf7fab0b2e6d4562"
TURN_ENDS = ("turn.finished", "turn.failed", "turn.interrupted")


def preparation():
    return _registration_and_protocol()[0]


def _registration_and_protocol():
    corpus_bytes = PROTOCOL_PATH.read_bytes()
    protocol_bytes = HARBOR_PROTOCOL.read_bytes()
    corpus = json.loads(corpus_bytes)
    protocol = json.loads(protocol_bytes)
    providers = sorted({contrast["provider"] for contrast in protocol["contrasts"]["H3"]
                        if contrast["component"] == "workers"})
    assignments = []
    for repeat in range(1, protocol["repeat"] + 1):
        order = schedule(corpus | {"arms": list(ARMS), "orderSeed": corpus["orderSeed"] + repeat - 1})
        assignments.extend({"case": case.id, "arm": arm, "repeat": repeat} for case, arm in order)
    registration = {
        "format": "orcharness-mission-campaign/1",
        "modelRequested": False,
        "manualRevision": MANUAL_REVISION,
        "decisiveProtocolDigest": hashlib.sha256(protocol_bytes).hexdigest(),
        "corpusProtocolDigest": hashlib.sha256(corpus_bytes).hexdigest(),
        "liveReady": False,
        "blockers": [
            "The scripted host probes and native process-scope stop proofs must pass first.",
            "The live runner needs isolated provider credentials and an empty external MCP configuration.",
        ],
        "providers": {provider: {"verdict": "NO_VERDICT"} for provider in providers},
        "decidingContrast": ["missions", "solo"],
        "informationalContrast": ["missions", "manual-0.2.24"],
        "assignments": assignments,
    }
    registration["registrationDigest"] = hashlib.sha256(
        json.dumps(registration, sort_keys=True).encode()
    ).hexdigest()
    return registration, protocol


def grade_checkpoint(repo, rows, coordinator, final_turn, case) -> dict[str, object]:
    """Grade the controller's designated final turn, from the Git object database."""
    identity: dict[str, object] = {"case": case.id, "coordinator": coordinator, "turn": final_turn}
    failure = identity | {"success": False}
    starts = select(rows, "turn.started", coordinator)
    if not starts or starts[-1]["turn"] != final_turn:
        return failure | {"reason": "missing designated final coordinator turn"}
    if sum(event["turn"] == final_turn for event in starts) != 1:
        return failure | {"reason": "ambiguous final coordinator turn start"}
    ends = [event for event in rows if event["task"] == coordinator
            and event["turn"] == final_turn and event["kind"] in TURN_ENDS]
    if len(ends) != 1 or ends[0]["seq"] <= starts[-1]["seq"]:
        return failure | {"reason": "missing or ambiguous final coordinator turn termination"}
    if ends[0]["kind"] != "turn.finished":
        return failure | {"reason": "final coordinator turn did not finish"}
    payload = ends[0]["payload"]
    commit = payload.get("checkpoint") if isinstance(payload, dict) else None
    if not isinstance(commit, str) or OID.fullmatch(commit) is None:
        return failure | {"reason": "missing exact final checkpoint"}
    try:
        # The evaluator reads commits even when the checkout has diverged.
        kind = git(repo, "--no-replace-objects", "cat-file", "-t", commit).strip()
        if kind != b"commit":
            return failure | {"reason": "final checkpoint is not a commit"}
        actual = git(repo, "--no-replace-objects", "ls-tree", "-r", "-z", commit)
    except RunError:
        return failure | {"reason": "final checkpoint object is unavailable"}
    diff = compare_tree(expected_entries(case), tree_entries(actual))
    return identity | {"success": not any(diff.values()), "checkpoint": commit, "diff": diff}


def report_measurements(measurements, *, registration_digest=None):
    """Evaluate the H3 rule conditionally on the supplied data, per provider."""
    registration, protocol = _registration_and_protocol()
    if registration_digest is not None and registration_digest != registration["registrationDigest"]:
        raise ValueError("the measurement receipts must name the exact matched registration")
    protocol["arms"] = [{"id": arm} for arm in ARMS]
    assignments = {(row["case"], row["arm"], row["repeat"]) for row in registration["assignments"]}
    cases = sorted({case for case, _, _ in assignments})
    cells = {provider: {("missions", arm): {case: {} for case in cases} for arm in ARMS}
             for provider in registration["providers"]}
    if not isinstance(measurements, list):
        raise ValueError("measurements must be an array of retained assignment receipts")
    required = {"provider", "case", "arm", "repeat", "valid", "grade", "usd"}
    for row in measurements:
        if not isinstance(row, dict) or not required <= row.keys():
            raise ValueError("measurement receipt is missing required fields")
        provider, case, arm, repeat = (row["provider"], row["case"], row["arm"], row["repeat"])
        if (not all(isinstance(value, str) for value in (provider, case, arm))
                or provider not in cells or type(repeat) is not int
                or (case, arm, repeat) not in assignments):
            raise ValueError("measurement outside the matched registration")
        cell = cells[provider][("missions", arm)][case]
        if repeat in cell:
            raise ValueError("duplicate measurement for one assignment")
        valid, grade, usd = row["valid"], row["grade"], row["usd"]
        success = grade.get("success") if isinstance(grade, dict) else None
        if type(valid) is not bool or type(success) is not bool:
            raise ValueError("measurement validity and checkpoint success must be booleans")
        if grade.get("case") != case:
            raise ValueError("checkpoint grade belongs to a different assignment case")
        if success and (not isinstance(grade.get("checkpoint"), str) or not OID.fullmatch(grade["checkpoint"])):
            raise ValueError("a successful measurement requires an exact checkpoint")
        if usd is not None and (not finite_number(usd) or usd < 0):
            raise ValueError("measured dollars must be finite and nonnegative")
        cell[repeat] = {"valid": valid, "success": success, "usd": usd,
                        "costSource": "reported" if usd is not None else "unpriced"}

    providers = {}
    for provider, provider_cells in cells.items():
        main = paired(protocol, provider_cells, "missions", "solo", ["missions"])
        manual = paired(protocol, provider_cells, "missions", "manual-0.2.24", ["missions"])
        result: dict[str, object] = {"verdict": "NO_VERDICT"}
        providers[provider] = result
        result["manualComparison"] = (
            success_effect(protocol, manual, 1) if manual["status"] == "OK" else {"reason": manual["reason"]}
        )
        if main["status"] != "OK":
            result["reason"] = main["reason"]
            continue
        result["effect"] = effect = success_effect(protocol, main, 0)
        if any(trial["usd"] is None for row in main["costRows"]
               for trial in row["tCosts"] + row["cCosts"]):
            result["reason"] = "cost was unmeasured"
            continue
        result["cost"] = cost = cost_summary(protocol, main, 0)
        outcome, reason = h3_verdict(protocol, effect, cost)
        if outcome == "NO_VERDICT":
            result["reason"] = reason
            continue
        result["h3"] = {"conditionalOutcome": outcome, "reason": reason}
        # A certified executor and isolated runner must bind their evidence
        # to this registration before H3 can support a campaign verdict.
        result["reason"] = "campaign certification requires scripted host probe evidence and isolated run receipts"
    return {
        "format": "orcharness-mission-analysis/1",
        "registrationDigest": registration["registrationDigest"],
        "providers": providers,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group(required=True)
    modes.add_argument("--plan", action="store_true", help="print the matched assignments without starting a daemon")
    modes.add_argument("--grade", type=Path, help="read a retained run's data directory")
    modes.add_argument("--report", type=Path, help="evaluate H3 without certifying the reported measurements")
    parser.add_argument("--repo", type=Path, help="repository with the coordinator's checkpoint")
    parser.add_argument("--coordinator")
    parser.add_argument("--final-turn", type=int)
    parser.add_argument("--family", choices=("simple", "independent", "late"))
    parser.add_argument("--seed", type=int)
    args = parser.parse_args()
    if args.plan:
        result = preparation()
    elif args.report:
        receipt = json.loads(args.report.read_text())
        if not isinstance(receipt, dict) or not isinstance(receipt.get("registrationDigest"), str):
            raise ValueError("the measurement receipts must name the exact matched registration")
        result = report_measurements(receipt.get("measurements"), registration_digest=receipt["registrationDigest"])
    else:
        if (not args.repo or not args.coordinator or not args.final_turn or args.final_turn < 1
                or args.family is None or args.seed is None):
            parser.error("--grade requires --repo, --coordinator, --final-turn, --family and --seed")
        result = grade_checkpoint(
            args.repo, events(args.grade.resolve()), args.coordinator, args.final_turn, Case(args.family, args.seed)
        )
    print(json.dumps(json_safe(result), indent=2, allow_nan=False))
    return 0 if args.plan or args.report or result["success"] else 1


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError, sqlite3.Error) as error:
        print(error, file=sys.stderr)
        raise SystemExit(2)
