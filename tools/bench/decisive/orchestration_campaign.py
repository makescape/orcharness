#!/usr/bin/env python3
"""Live matched termorcharness sessions, separate from the decisive Harbor campaigns."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

# Keep project imports working when the operator uses python -I.
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from orchestration_corpus import (
    CONTINUE, GATE, OID, SUBMIT, compare_tree, expected_entries, schedule, tree_entries,
)
from orchestration_host import (
    RunError, ShutdownUncertain, arm_flags, check_host, check_profile, daemon, events, safe_bootstrap_card, select, write_json,
)
from orchestration_metrics import accounting, workflow_issues

ROOT = HERE.parents[2]
PROTOCOL_PATH = HERE / "termorcharness-orchestration.json"
HARBOR_PROTOCOL = HERE / "protocol.json"
VERSIONED = [HARBOR_PROTOCOL] + sorted(HERE.glob("orchestration_*.py"))


class OperatorApprovalError(RunError):
    """A discretionary approval could not be resolved and delivered."""


def git(repo, *args):
    env = os.environ | {"GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
                        "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z",
                        "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z"}
    proc = subprocess.run(["git", "-C", str(repo), *args], env=env, timeout=15,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
    if proc.returncode:
        raise RunError(f"git {args[0]} failed: {proc.stderr.decode(errors='replace').strip()}")
    return proc.stdout


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as data:
        for block in iter(lambda: data.read(1024 * 1024), b""):
            result.update(block)
    return result.hexdigest()


def make_repo(directory, case):
    repo = directory.resolve()
    repo.mkdir(mode=0o700)
    git(repo, "init", "-q", "-b", "main", "--object-format=sha1")
    for name, contents in case.baseline().items():
        path = repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(contents.encode())
        path.chmod(0o644)
    git(repo, "add", "--", ".")
    git(repo, "-c", "user.name=Campaign", "-c", "user.email=campaign@example.invalid",
        "commit", "-qm", "Campaign baseline", "--no-gpg-sign")
    return repo, git(repo, "rev-parse", "HEAD").decode().strip()


def version(path):
    if path is None:
        return None
    try:
        answer = subprocess.run([str(path), "--version"], check=True, timeout=5, capture_output=True,
                                text=True, stdin=subprocess.DEVNULL)
    except (subprocess.SubprocessError, OSError):
        return None
    return answer.stdout.strip() or answer.stderr.strip() or None


def cross_inventory(binary: Path):
    # `termorcharnessd` has no read-only --version command; never start a daemon just to inventory it.
    available = binary.is_file() and os.access(binary, os.X_OK)
    try:
        fingerprint = digest(binary) if available else None
    except OSError:
        fingerprint = None
    report = [{"runtime": "termorcharness", "executable": "termorcharnessd", "path": str(binary) if available else None,
               "version": None, "sha256": fingerprint, "eligible": False,
               "blocker": ("daemon executable unavailable" if not available else
                           "daemon executable unreadable" if fingerprint is None else
                           "daemon version, identity, model, effort, permissions and complete usage are unverified")}]
    runtimes = [("Claude Code", "claude"), ("Codex CLI", "codex"),
                ("DeepSeek Harness", "dsh"), ("OpenCode", "opencode")]
    for runtime, command in runtimes:
        path = shutil.which(command)
        row = {"runtime": runtime, "executable": command, "path": path, "version": version(path), "eligible": False,
               "blocker": ("no candidate executable on PATH" if not path else
                           "executable identity, common model, effort, account, tool/permission boundary and complete usage are unverified")}
        if runtime == "Codex CLI":
            row["externalBaseline"] = {
                "preflight": "tools/bench/decisive/run.sh --dry-run --phase tbench --codex-baseline",
                "run": "tools/bench/decisive/run.sh --phase tbench --codex-baseline",
                "scope": "existing Harbor native CLI vs termorcharness controls",
            }
        report.append(row)
    return report


def load_profile(path):
    if path is None:
        registered = json.loads(HARBOR_PROTOCOL.read_text())["models"]["codex"]
        profile = {"codex": shutil.which("codex"), "codexHome": os.environ.get("CODEX_HOME") or str(Path.home() / ".codex"),
                   "instance": "codex-cli", **registered}
        if profile["codex"] is None:
            raise RunError("the protocol's Codex CLI is unavailable on PATH")
    else:
        profile = json.loads(path.read_text())
    if not isinstance(profile, dict) or profile.keys() != {"codex", "codexHome", "instance", "model", "effort"}:
        raise RunError("profile must contain only codex, codexHome, instance, model and effort")
    if any(not isinstance(value, str) or not value for value in profile.values()):
        raise RunError("profile values must be nonempty strings")
    binary, home = Path(profile["codex"]), Path(profile["codexHome"])
    if not binary.is_absolute() or not home.is_absolute():
        raise RunError("profile paths must be absolute")
    if not binary.is_file() or not os.access(binary, os.X_OK) or not home.is_dir():
        raise RunError("profile Codex executable or dedicated CODEX_HOME is unavailable")
    profile["codex"] = str(binary.resolve())
    profile["codexHome"] = str(home.resolve())
    return profile


def preflight(binary, profile_path, approval_files=False):
    report = {"mode": "preflight", "inferenceRequested": False, "liveReady": False, "blockers": []}
    if sys.platform not in ("darwin", "linux"):
        report["blockers"].append("termorcharnessd native Unix socket unavailable on this host")
    if not binary.is_file() or not os.access(binary, os.X_OK):
        report["blockers"].append("build termorcharnessd with default orchestration: cargo build --locked -p termorcharness-host --bin termorcharnessd")
    try:
        profile = load_profile(profile_path)
    except (RunError, ValueError, OSError) as error:
        report["blockers"].append(str(error))
        profile = None
    if not sys.stdin.isatty() and not approval_files:
        report["blockers"].append("operator TTY unavailable; a live controller can wait on durable --approval-files receipts")
    if binary.is_file() and sys.platform in ("darwin", "linux"):
        try:
            directory = Path(tempfile.mkdtemp(prefix="esc-pre-", dir="/tmp"))
            report["evidenceDir"] = str(directory)
            with daemon(binary, directory, arm_flags("revision"), profile, time.monotonic() + 55) as (rpc, _):
                status = check_host(rpc)
                report["host"] = {key: status.get(key) for key in
                                  ("sandbox", "engineSandbox", "planControlProtocol", "poolProtocol", "reviewProtocol", "version")}
                report["build"] = rpc.call("server_version")
                if profile is not None:
                    report["resolvedProfile"] = check_profile(rpc, profile)
        except (RunError, ValueError, OSError) as error:
            report["blockers"].append(str(error))
    if profile is not None:
        if not version(profile["codex"]):
            report["blockers"].append("Codex CLI version could not be recorded")
    report["liveReady"] = not report["blockers"]
    return report


def wait_snapshot(rpc, observe):
    while time.monotonic() < rpc.deadline:
        snapshot = rpc.call("subscribe")
        result = observe(snapshot)
        if result is not None:
            return result
        time.sleep(0.15)
    raise RunError("whole-assignment deadline expired")


def answer(rpc, card, decision):
    accepted = rpc.call("harness_answer", {"cardId": card["id"], "decision": decision, "scope": "once"})
    if accepted is False:
        raise RunError(f"native approval card {card['id']} could not be answered")


def budget_gate(rpc, data, repo, owner, budget, interventions, flags=None):
    def observed(snapshot):
        for card in snapshot["cards"]:
            if not safe_bootstrap_card(card, repo, owner):
                raise RunError("unexpected approval before budget installation")
            rows = events(data)
            if select(rows, "turn.started", owner):
                raise RunError("a model turn started before the budget receipt")
            if flags is not None:
                created = select(rows, "task.created", owner)
                if len(created) != 1 or any(
                    created[0]["payload"].get("flags", {}).get(name, {}).get("on") is not enabled
                    for name, enabled in flags.items()
                ):
                    raise RunError("journaled launch flags do not match the preregistered arm")
            limit = rpc.call("harness_budget_set",
                             {"taskId": owner, "shared": True, "tokens": budget["tokens"], "usd": budget["usd"]})
            if limit.get("tokens") != budget["tokens"] or limit.get("usd") != budget["usd"]:
                raise RunError("the native budget does not match the preregistered limit")
            interventions.append({"kind": "fixture-trust", "cardId": card["id"], "decision": "allow"})
            answer(rpc, card, "allow")
            return limit
        if select(events(data), "turn.started", owner):
            raise RunError("no initial trust gate blocked the first model turn")
        if any(task["state"] in ("failed", "closed") for task in snapshot["tasks"] if task["taskId"] == owner):
            raise RunError("coordinator closed before the budget was installed")
        return None
    return wait_snapshot(rpc, observed)


def approval_fingerprint(card):
    encoded = json.dumps(card, sort_keys=True, ensure_ascii=False).encode()
    return hashlib.sha256(encoded).hexdigest()


def decision_path(request_path):
    return request_path.with_name(request_path.name.removesuffix(".request.json") + ".decision.json")


def write_operator_decision(request_path, decision):
    if not request_path.name.endswith(".request.json"):
        raise RunError("choose the exact retained approval request")
    request = json.loads(request_path.read_text())
    if request["fingerprint"] != approval_fingerprint(request["card"]):
        raise RunError("the retained approval request was changed")
    answered = time.time()
    if answered >= request["deadlineUnix"]:
        raise RunError("the request exceeded the whole-assignment deadline")
    response = {"fingerprint": request["fingerprint"], "cardId": request["card"]["id"],
                "decision": decision, "answeredUnix": answered}
    with tempfile.NamedTemporaryFile(mode="w", dir=request_path.parent, delete=False) as temp:
        temp_path = Path(temp.name)
        json.dump(response, temp)
        temp.flush()
        os.fsync(temp.fileno())
    try:
        os.link(temp_path, decision_path(request_path))
    finally:
        temp_path.unlink()
    return response


def operator_decision(card, rpc, directory, approval_files):
    fingerprint = approval_fingerprint(card)
    approvals = directory / "approvals"
    approvals.mkdir(exist_ok=True, mode=0o700)
    request_path = approvals / f"{fingerprint}.request.json"
    stamp = time.time()
    request = {"fingerprint": fingerprint, "card": card, "requestedUnix": stamp,
               "deadlineUnix": stamp + max(0, rpc.deadline - time.monotonic())}
    if request_path.exists():
        raise RunError("the retained approval request already exists")
    write_json(request_path, request)
    if approval_files:
        print(f'Awaiting operator decision for {card["id"]}. Request: {request_path}', flush=True)
        while time.monotonic() < rpc.deadline:
            path = decision_path(request_path)
            if path.exists():
                receipt = json.loads(path.read_text())
                if not isinstance(receipt, dict):
                    raise RunError("operator receipt must be a JSON object")
                answered = receipt.get("answeredUnix")
                if (receipt.get("fingerprint") != fingerprint or receipt.get("cardId") != card["id"]
                        or receipt.get("decision") not in ("allow", "deny")
                        or type(answered) not in (int, float)
                        or not request["requestedUnix"] <= answered < request["deadlineUnix"]):
                    raise RunError("operator receipt does not match the live approval request")
                return receipt["decision"]
            time.sleep(min(0.25, max(0, rpc.deadline - time.monotonic())))
        raise RunError("the operator did not answer before the assignment deadline")
    print(json.dumps(card, ensure_ascii=False, indent=2), flush=True)
    print("Operator decision [allow/deny]: ", end="", flush=True)
    import select as io
    ready, _, _ = io.select([sys.stdin], [], [], max(0, rpc.deadline - time.monotonic()))
    if not ready:
        raise RunError("the operator did not answer before the assignment deadline")
    response = sys.stdin.readline().strip().lower()
    if response not in ("allow", "deny"):
        raise RunError("invalid operator decision; assignment stopped")
    write_operator_decision(request_path, response)
    return response


def handle_operator_approval(card, rpc, directory, approval_files, interventions):
    started = time.monotonic()
    entry = {"kind": "operator-approval", "cardId": card["id"], "task": card["taskId"],
             "name": card["name"], "fingerprint": approval_fingerprint(card),
             "decision": None, "state": "unresolved"}
    interventions.append(entry)
    try:
        try:
            entry["decision"] = operator_decision(card, rpc, directory, approval_files)
        finally:
            entry["waitSeconds"] = time.monotonic() - started
        answer(rpc, card, entry["decision"])
        entry["state"] = "answered"
    except (RunError, OSError, ValueError, KeyboardInterrupt) as error:
        entry["error"] = str(error) or error.__class__.__name__
        raise OperatorApprovalError(entry["error"]) from error


def response_marker(rows, owner, turn, marker):
    observed = [e["payload"].get("text", "") for e in select(rows, "engine.message", owner) if e["turn"] == turn]
    return any(marker in text.splitlines() for text in observed)


def phase_finished(rpc, data, owner, arm, phase, marker, interventions, directory, approval_files):
    seen = set()

    def observed(snapshot):
        for card in snapshot["cards"]:
            if card["id"] not in seen:
                seen.add(card["id"])
                handle_operator_approval(card, rpc, directory, approval_files, interventions)
        task = next((view for view in snapshot["tasks"] if view["taskId"] == owner), None)
        if task is None:
            return None
        if task["state"] in ("failed", "closed"):
            raise RunError(f"coordinator stopped: {task.get('error')}")
        rows = events(data)
        finished = next((row for row in select(rows, "turn.finished", owner) if row["turn"] == phase), None)
        if task["state"] != "idle":
            return None
        if finished is None:
            error = task.get("error") or next(
                (row["payload"].get("error") for row in select(rows, "turn.failed", owner) if row["turn"] == phase),
                None,
            )
            raise RunError(f"coordinator failed before completing stage {phase}: {error or 'no terminal receipt'}")
        if not response_marker(rows, owner, phase, marker):
            raise RunError(f"coordinator did not emit stage {phase} marker {marker}")
        if arm in ("fixed", "revision"):
            plans = select(rows, "plan.declared", owner)
            if len(plans) != 1:
                raise RunError("stage did not declare exactly one native plan")
            expected = {node["id"] for node in plans[0]["payload"]["nodes"]}
            if arm == "revision" and phase >= 2:
                revisions = select(rows, "plan.revised", owner)
                if not revisions:
                    if not select(rows, "plan.revision_proposed", owner):
                        raise RunError("the coordinator completed stage 2 without an additive proposal")
                    if any(item["kind"] == "operator-approval" and item["name"] == "plan_tasks"
                           and item["decision"] == "deny" for item in interventions):
                        raise RunError("the operator declined the additive proposal")
                    holds = rpc.call("harness_plan_state", {"taskId": owner})
                    if holds.get("paused"):
                        raise RunError("revision admission is paused")
                    return None
                proposals = {row["payload"]["proposalId"]: row["payload"]["proposal"]["revision"]
                             for row in select(rows, "plan.revision_proposed", owner)}
                expected.update(proposals[row["payload"]["proposalId"]]["task"]["id"] for row in revisions)
            states = {row["payload"]["node"]: row["payload"]["state"]
                      for row in select(rows, "plan.node", owner)}
            if any(states.get(node) in ("failed", "interrupted") for node in expected):
                raise RunError("a native plan worker failed or was interrupted")
            if not all(states.get(node) == "done" for node in expected):
                return None
        return finished

    return wait_snapshot(rpc, observed)


def verify_file(repo, commit, name, expected):
    if not isinstance(commit, str) or OID.fullmatch(commit) is None:
        return False
    try:
        return git(repo, "show", f"{commit}:{name}") == expected.encode()
    except RunError:
        return False


def verify_applied_checkout(repo, base, commit, directory):
    # Only read the delivered checkout into an evaluator-owned temporary index.
    # This neither assembles the work nor stages anything in the real index.
    index = directory / "grade.index"
    env = os.environ | {"GIT_INDEX_FILE": str(index), "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull}
    for args in (("read-tree", base), ("add", "-A", "--", "."), ("write-tree",)):
        result = subprocess.run(["git", "-C", str(repo), *args], timeout=15, env=env,
                                capture_output=True, check=False)
        if result.returncode:
            raise RunError(f"unable to measure the applied checkout ({args[0]})")
    return result.stdout == git(repo, "rev-parse", f"{commit}^{{tree}}")


def native_review(case):
    # The independent evaluator checks the entire tree separately, including modes.
    outputs = case.parts() | case.discovery()
    checks = ", ".join(f"Path({name!r}).read_bytes() == {text.encode()!r}" for name, text in outputs.items())
    code = f"from pathlib import Path\nall([{checks}])"
    return {"trigger": "manual", "checks": [{"name": "Requested artifact bytes", "code": code}]}


def materialize_submission(rpc, data, repo, owner, case, directory):
    plans = select(events(data), "plan.declared", owner)
    if len(plans) != 1 or not isinstance(plans[0]["payload"].get("plan"), str):
        raise RunError("the coordinator did not declare a unique plan to materialize")
    plan = plans[0]["payload"]["plan"]
    response = rpc.call("harness_plan_assembly", {"taskId": owner, "action": "propose", "plan": plan}, timeout=30)
    proposal = response.get("proposal") if isinstance(response, dict) else None
    candidate = proposal.get("candidate") if isinstance(proposal, dict) else None
    if not isinstance(candidate, str) or OID.fullmatch(candidate) is None:
        raise RunError("the native assembly omitted an exact candidate")
    diff = compare_tree(expected_entries(case), tree_entries(git(repo, "ls-tree", "-r", "-z", candidate)))
    evidence = {"proposal": proposal, "diff": diff, "materialized": None}
    path = directory / "assembly.json"
    write_json(path, evidence)
    if any(diff.values()):
        raise RunError("the proposed native assembly does not match the exact fixture")
    checkpoint = rpc.call("harness_plan_assembly", {"taskId": owner, "action": "materialize", "proposal": proposal},
                          timeout=30)
    evidence["materialized"] = checkpoint
    write_json(path, evidence)
    if not isinstance(checkpoint, dict) or checkpoint.get("commit") != candidate:
        raise RunError("the native materialization did not return the proposed checkpoint")
    return evidence


def verify_submission(rpc, data, repo, owner, case, finished, directory, base):
    commit = finished["payload"].get("checkpoint")
    if not isinstance(commit, str) or OID.fullmatch(commit) is None:
        raise RunError("the coordinator omitted an exact checkpoint")
    tree = git(repo, "rev-parse", f"{commit}^{{tree}}").decode().strip()
    verification = select(events(data), "verification.finished", owner)
    if not any(row["turn"] == finished["turn"] and row["payload"].get("status") == "verified"
               and row["payload"].get("treeUnchanged") is True and row["payload"].get("tree") == tree
               for row in verification):
        raise RunError("no native verification bound to the coordinator's exact tree")
    diff = compare_tree(expected_entries(case), tree_entries(git(repo, "ls-tree", "-r", "-z", commit)))
    result = {"commit": commit, "tree": tree, "diff": diff, "applied": None}
    write_json(directory / "submission.json", result)
    if any(diff.values()):
        raise RunError("the submitted tree does not match the exact fixture")
    current = rpc.call("harness_changes", {"taskId": owner})
    if current.get("checkpoint") != commit or current.get("base") != base:
        raise RunError("the native submission no longer names the verified commit and base")
    applied = rpc.call("harness_apply_changes", {"taskId": owner}, timeout=30)
    result["applied"] = applied
    write_json(directory / "submission.json", result)
    if applied.get("commit") != commit or not verify_applied_checkout(repo, base, commit, directory):
        raise RunError("the native application did not deliver the verified tree")
    return result


def close_tasks(rpc):
    confirmed = False
    rpc.deadline = time.monotonic() + 12
    try:
        snapshot = rpc.call("subscribe")
        for task in snapshot["tasks"]:
            ident = {"taskId": task["taskId"]}
            if task["state"] in ("starting", "running"):
                rpc.call("harness_interrupt", ident, timeout=3)
            if task["state"] not in ("closed", "failed"):
                rpc.call("harness_close", ident, timeout=3)
        confirmed = wait_snapshot(rpc, lambda snap: True if all(
            task["state"] in ("closed", "failed") for task in snap["tasks"]) else None)
    except (RunError, OSError, ValueError):
        pass
    return confirmed


def assignment(binary, protocol, profile, directory, case, arm, approval_files):
    directory.mkdir(mode=0o700)
    repo, base = make_repo(directory / "repo", case)
    owner = "desk-campaign"
    flags, budget = arm_flags(arm), protocol["budget"]
    interventions = []
    pool = None
    result = {"case": case.id, "family": case.family, "arm": arm, "base": base, "flags": flags,
              "outcome": "incomplete", "interventions": interventions, "terminationConfirmed": False}
    write_json(directory / "result.json", result)
    started = time.monotonic()
    try:
        with daemon(binary, directory, flags, profile, started + budget["seconds"]) as (rpc, data):
            try:
                result["host"] = check_host(rpc)
                result["profile"] = check_profile(rpc, profile)
                rpc.call("harness_start", {
                    "taskId": owner, "repo": str(repo), "engine": "codex", "instance": profile["instance"],
                    "placement": "worktree", "workers": arm != "solo", "permissionMode": protocol["permissionMode"],
                    "model": profile["model"], "effort": profile["effort"], "attachments": [],
                    "consigne": case.first_prompt(arm), "runtime": {"context": False, "verify": True},
                })
                result["budgetReceipt"] = budget_gate(rpc, data, repo, owner, budget, interventions, flags)
                phase_finished(rpc, data, owner, arm, 1, CONTINUE, interventions, directory, approval_files)
                for number, prompt in ((2, case.second_prompt(arm)), (3, case.final_prompt(arm))):
                    turn = {"taskId": owner, "consigne": prompt, "attachments": [],
                            "idempotencyKey": f"campaign-phase-{number}"}
                    if number == 3:
                        if arm in ("fixed", "revision"):
                            result["assembly"] = materialize_submission(rpc, data, repo, owner, case, directory)
                        turn.update(review=native_review(case), requestReview=True)
                    interventions.append({"kind": "protocol-message", "stage": number})
                    rpc.call("harness_send", turn)
                    finished = phase_finished(rpc, data, owner, arm, number,
                                              SUBMIT if number == 3 else CONTINUE,
                                              interventions, directory, approval_files)
                issues = workflow_issues(events(data), owner, arm, case,
                                         lambda commit, name, content: verify_file(repo, commit, name, content))
                if issues:
                    result["workflowIssues"] = issues
                    raise RunError("the recorded execution did not exercise its assigned workflow")
                result["submission"] = verify_submission(rpc, data, repo, owner, case, finished, directory, base)
                interventions.append({"kind": "native-delivery"})
                result["outcome"] = "pass"
            except OperatorApprovalError as error:
                result["outcome"] = "incomplete"
                result["operatorApprovalBlocked"] = True
                result["error"] = str(error)
            except (RunError, OSError, ValueError, KeyboardInterrupt) as error:
                result["outcome"] = "fail"
                result["error"] = str(error) or error.__class__.__name__
                if isinstance(error, KeyboardInterrupt):
                    result["operatorCancelled"] = True
            finally:
                result["elapsedSeconds"] = time.monotonic() - started
                result["terminationConfirmed"] = close_tasks(rpc)
                try:
                    pool = rpc.call("harness_budget_pool", {"taskId": owner}, timeout=3)
                except (RunError, OSError, ValueError):
                    pass
    except ShutdownUncertain as error:
        result["outcome"] = "incomplete"
        result["terminationConfirmed"] = False
        result["error"] = str(error)
    except (RunError, OSError, ValueError, KeyboardInterrupt) as error:
        result["error"] = str(error) or error.__class__.__name__
        if isinstance(error, KeyboardInterrupt):
            result["operatorCancelled"] = True
    data = directory / "d"
    rows = events(data)
    write_json(directory / "events.json", rows)
    result["finalPool"] = pool
    result.setdefault("elapsedSeconds", time.monotonic() - started)
    result["operatorWaitSeconds"] = sum(item["waitSeconds"] for item in interventions
                                        if item["kind"] == "operator-approval")
    # Preserve the observed outcome and elapsed time even if a collector
    # rejects an unexpected journal shape. Such a run remains unscoreable
    # without complete accounting.
    write_json(directory / "result.json", result)
    result["accounting"] = accounting(rows, owner, profile["model"], pool)
    if not result["terminationConfirmed"]:
        result["accounting"]["costUsd"] = None
        result["accounting"]["incomplete"].append("execution termination is unconfirmed")
    if not result.get("operatorApprovalBlocked") and (
        result["elapsedSeconds"] > budget["seconds"] or result["accounting"]["knownTokens"] > budget["tokens"]
        or result["accounting"]["knownUsd"] > budget["usd"]
    ):
        result["outcome"] = "fail"
        result["error"] = "assignment crossed its elapsed or reported resource limit"
    write_json(directory / "result.json", result)
    return result


def report_campaign(directory):
    manifest = json.loads((directory / "campaign.json").read_text())
    pairs = {}
    missing = []
    bases = {}
    for job in manifest["jobs"]:
        path = directory / job["folder"] / "result.json"
        if not path.exists():
            missing.append({"case": job["case"], "arm": job["arm"], "reason": "not run"})
            continue
        row = json.loads(path.read_text())
        outcome, cost = row["outcome"], row.get("accounting", {}).get("costUsd")
        if row.get("case") != job["case"] or row.get("arm") != job["arm"]:
            missing.append({"case": job["case"], "arm": job["arm"], "reason": "assignment identity mismatch"})
            continue
        base = row.get("base")
        if not base or base != bases.setdefault(job["case"], base):
            missing.append({"case": job["case"], "arm": job["arm"], "reason": "paired base mismatch"})
            continue
        if outcome == "incomplete" or cost is None:
            missing.append({"case": job["case"], "arm": job["arm"], "reason": row.get("error", "unmeasured cost"),
                            "operatorWaitSeconds": row.get("operatorWaitSeconds")})
            continue
        pairs.setdefault(job["case"], {})[job["arm"]] = {
            "success": outcome == "pass", "usd": cost, "seconds": row["elapsedSeconds"],
            "interventions": sum(item["kind"] == "operator-approval" and item.get("decision") is not None
                                 for item in row["interventions"]),
            "operatorWaitSeconds": row.get("operatorWaitSeconds"),
        }
    arms = manifest["protocol"]["arms"]
    complete = bool(pairs) and not missing and len(pairs) * len(arms) == len(manifest["jobs"])
    complete = complete and all(set(group) == set(arms) for group in pairs.values())
    differences = {}
    if complete:
        for arm in arms[1:]:
            variables = ("success", "usd", "seconds", "interventions")
            differences[arm] = {key: sum(group[arm][key] - group["solo"][key] for group in pairs.values()) / len(pairs)
                                for key in variables}
    return {"status": "complete" if complete else "incomplete",
            "analysis": "descriptive paired differences from solo", "missing": missing,
            "cases": pairs, "pairedMeanDifferences": differences}


def carried_expense(paths):
    receipts = []
    for path in paths:
        path = path.resolve()
        contents = path.read_bytes()
        original = json.loads(contents)
        receipt = original.get("nativePool") or original.get("finalPool") or {}
        usage = original.get("accounting") or {}
        cost = usage.get("costUsd")
        native_cost = receipt.get("knownUsd")
        tokens = usage.get("knownTokens")
        if (
            isinstance(cost, bool) or not isinstance(cost, (float, int))
            or not math.isfinite(cost) or cost < 0
            or original.get("terminationConfirmed") is not True
            or receipt.get("usdComplete") is not True
            or receipt.get("tokensComplete") is not True
            or type(native_cost) not in (int, float) or not math.isclose(cost, native_cost, abs_tol=1e-8)
            or type(tokens) is not int or tokens < 0 or tokens != receipt.get("knownTokens")
        ):
            raise RunError(f"prior receipt has incomplete spend or termination evidence: {path}")
        receipts.append({"path": str(path), "sha256": hashlib.sha256(contents).hexdigest(), "costUsd": cost,
                         "knownTokens": tokens, "budgetTokens": receipt.get("tokens")})
    if len({item["sha256"] for item in receipts}) != len(receipts):
        raise RunError("the same prior receipt was supplied twice")
    return receipts


def campaign_manifest(args, protocol, protocol_digest, order, readiness):
    profile = load_profile(args.profile)
    prior = carried_expense(args.prior_receipt)
    files = [Path(profile["codex"]), args.binary, *VERSIONED]
    return {
        "protocol": protocol,
        "jobs": [dict(case=case.id, arm=arm, folder=f"{index:03}-{arm}")
                 for index, (case, arm) in enumerate(order, 1)],
        "preflight": readiness,
        "configuration": profile,
        "binaryHashes": {str(path): digest(path) for path in files} | {str(args.protocol): protocol_digest},
        "codexVersion": version(profile["codex"]),
        "operatorMode": "files" if args.approval_files else "TTY",
        "priorAttempts": prior,
        "availableAtStartUsd": round(protocol["campaignUsd"] - sum(item["costUsd"] for item in prior), 12),
        "stopOnTokenLimit": any(item["budgetTokens"] is not None
                                and item["knownTokens"] >= item["budgetTokens"] for item in prior),
    }


def comparable_manifest(manifest):
    return manifest | {"preflight": {key: value for key, value in manifest["preflight"].items()
                                     if key != "evidenceDir"}}


def campaign(args):
    readiness = preflight(args.binary, args.profile, args.approval_files)
    if not readiness["liveReady"]:
        print(json.dumps(readiness, ensure_ascii=False, indent=2))
        return 3
    contents = args.protocol.read_bytes()
    protocol = json.loads(contents)
    order = schedule(protocol)
    manifest = campaign_manifest(args, protocol, hashlib.sha256(contents).hexdigest(), order, readiness)
    if args.preregister:
        with args.preregister.open("x", encoding="utf-8") as out:
            json.dump(manifest, out, ensure_ascii=False, indent=2, allow_nan=False)
            out.write("\n")
            out.flush()
            os.fsync(out.fileno())
        print(args.preregister.resolve())
        return 0
    if args.frozen_manifest:
        contents = args.frozen_manifest.read_bytes()
        frozen = json.loads(contents)
        if comparable_manifest(frozen) != comparable_manifest(manifest):
            raise RunError("campaign inputs or host preflight differ from the preregistered manifest")
        manifest["preregistration"] = {"path": str(args.frozen_manifest.resolve()),
                                       "sha256": hashlib.sha256(contents).hexdigest()}
    return start_campaign(args, order, manifest)


def start_campaign(args, order, manifest):
    directory = args.run.absolute()
    if len(os.fsencode(directory / "000-revision" / "d" / "termorcharnessd.sock")) >= 104:
        raise RunError("campaign path is too long; choose a shorter path under /tmp")
    directory.mkdir(mode=0o700)
    write_json(directory / "campaign.json", manifest)
    protocol, profile = manifest["protocol"], manifest["configuration"]
    digests, cli_version = manifest["binaryHashes"], manifest["codexVersion"]
    total, bases = sum(item["costUsd"] for item in manifest["priorAttempts"]), {}
    spend_complete = True
    stop_reason = None
    for job, (case, arm) in zip(manifest["jobs"], order):
        if total + protocol["budget"]["usd"] > protocol["campaignUsd"] + 1e-9:
            stop_reason = "remaining campaign funds do not cover the next full assignment limit"
            break
        if any(digest(Path(name)) != expected for name, expected in digests.items()) or version(profile["codex"]) != cli_version:
            raise RunError("a campaign executable or input changed; results retained")
        print(f'{case.id} / {arm} → {job["folder"]}', flush=True)
        row = assignment(args.binary, protocol, profile, directory / job["folder"], case, arm, args.approval_files)
        if row["base"] != bases.setdefault(case.id, row["base"]):
            raise RunError("paired base commits differ; the campaign cannot be compared")
        usage = row["accounting"]
        cost = usage["costUsd"]
        spend_complete = cost is not None
        total += usage.get("knownUsd", 0) if cost is None else cost
        if row.get("operatorApprovalBlocked"):
            stop_reason = "discretionary operator approval could not be resolved"
            if cost is None:
                stop_reason += "; whole-assignment cost is incomplete"
            break
        if cost is None:
            stop_reason = "incomplete whole-assignment cost"
            break
        if row.get("operatorCancelled"):
            stop_reason = "operator cancelled the assignment"
            break
        if cost > protocol["budget"]["usd"]:
            stop_reason = "an assignment crossed the reported dollar limit"
            break
        if manifest["stopOnTokenLimit"] and usage["knownTokens"] >= protocol["budget"]["tokens"]:
            stop_reason = "token limit was reached again"
            break
    report = report_campaign(directory)
    report["campaignStop"] = stop_reason
    report["knownSpendUsd"] = total
    report["spendComplete"] = spend_complete
    write_json(directory / "analysis.json", report)
    return 0 if report["status"] == "complete" else 2


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group(required=True)
    modes.add_argument("--preflight", action="store_true", help="no inference or assignment starts")
    modes.add_argument("--plan", action="store_true", help="show the deterministic matched assignment order")
    modes.add_argument("--cross-preflight", action="store_true", help="inventory external harnesses without comparison or inference")
    modes.add_argument("--preregister", type=Path, help="write a new campaign manifest without inference")
    modes.add_argument("--run", type=Path, help="explicitly start a live campaign in a new directory")
    modes.add_argument("--report", type=Path, help="report from existing private campaign data")
    modes.add_argument("--decide", type=Path, help="respond to one retained approval request")
    parser.add_argument("--approval-files", action="store_true", help="use a live controller with durable operator decision files")
    parser.add_argument("--decision", choices=("allow", "deny"), help="explicit operator answer to --decide")
    parser.add_argument("--prior-receipt", type=Path, action="append", default=[],
                        help="keep a prior incomplete attempt's proved cost in the campaign allocation")
    parser.add_argument("--protocol", type=Path, default=PROTOCOL_PATH)
    parser.add_argument("--frozen-manifest", type=Path, help="require an exact match with a preregistered campaign")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/termorcharnessd")
    parser.add_argument("--profile", type=Path, help="operator's exact Codex profile JSON")
    parser.add_argument("--output", type=Path, help="write the preflight report to a new file")
    args = parser.parse_args()
    if args.frozen_manifest and not args.run:
        parser.error("--frozen-manifest requires --run")
    args.binary = args.binary.resolve()
    args.protocol = args.protocol.resolve()
    if args.run or args.preregister:
        return campaign(args)
    if args.decide:
        if not args.decision:
            parser.error("--decide requires --decision allow or deny")
        payload = write_operator_decision(args.decide, args.decision)
    elif args.report:
        payload = report_campaign(args.report)
    elif args.cross_preflight:
        payload = {"mode": "cross-harness inventory", "inferenceRequested": False,
                   "comparisonEligible": False, "runtimes": cross_inventory(args.binary)}
    elif args.plan:
        payload = [{"case": case.id, "arm": arm}
                   for case, arm in schedule(json.loads(args.protocol.read_bytes()))]
    else:
        payload = preflight(args.binary, args.profile, args.approval_files)
    if args.output:
        with args.output.open("x") as report:
            json.dump(payload, report, ensure_ascii=False, indent=2)
            report.write("\n")
    print(json.dumps(payload, ensure_ascii=False, indent=2))
    return int(args.preflight and not payload["liveReady"]) * 3


if __name__ == "__main__":
    os.umask(0o077)
    try:
        raise SystemExit(main())
    except (RunError, OSError, ValueError) as error:
        print(error, file=sys.stderr)
        raise SystemExit(2)
