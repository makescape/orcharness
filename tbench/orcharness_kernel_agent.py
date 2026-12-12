"""Harbor agent: orcharness's harness and kernel inside a Terminal-Bench task.

The standard arms run in the task directory under `ORCHARNESS_KERNEL_SANDBOX=container`.
The Codex worktree arms use the Linux sandbox and transfer the coordinator's
checkpoint to the verifier's checkout. `--ak worktree=on` selects this runner
and `--ak workers=on` enables workers on it.

    PYTHONPATH=tbench harbor run -d terminal-bench/terminal-bench@4.0.0 \\
        -a orcharness_kernel_agent:OrcharnessAgent -m openai/gpt-6.1-sol \\
        --ak bin_dir=poc-testing-tmp/tbench/bin

`bin_dir` holds the Linux x86_64 `orcharness`, built with the bench-only
feature that has the container mode (the default build refuses it):

    CARGO_TARGET_DIR=target/linux cargo zigbuild --release \\
        --target x86_64-unknown-linux-musl --features tbench

and a Codex release for Linux
(`codex-x86_64-unknown-linux-musl` and
`codex-code-mode-host-x86_64-unknown-linux-musl`): orcharness's validated
`CODEX_VERSION` or a newer one, which orcharness runs without guarantee (an older
one is refused); tools/bench/decisive/run.sh records its version and has Harbor's
codex agent install the same one (tbench/temoin.sh). The ChatGPT login comes
from the operator's `auth.json` (CODEX_AUTH_JSON_PATH, default
~/.codex/auth.json), read on the operator's machine: only its access token and
account id travel, never the refresh token nor the file, in the trial's secret
file (below), read with `--codex-login-file`. orcharness lends them to Codex
for the session without writing them and fails in French when the token
expires (nothing in the container can renew it: run `codex` once on the
operator's machine for a fresh one); a trial whose token expired before its
run ended is marked `credentialExpired`, and tools/bench/decisive counts it
invalid. Bench-only exception (see tools/bench/decisive/README.md#tooling-gaps).

Every credential (ChatGPT login, Claude API key or OAuth token) reaches the
trial the same way, never in an exec's env (Harbor turns it into `docker
compose exec -e NAME=value` arguments, and every process the run shell starts
would inherit it) nor on a command line: Harbor's file upload into a fresh file
of /installed-agent/orcharness/secrets (the run user's own 0700 directory),
mode 600, whose path alone is passed. orcharness (bench binary only) reads
it and deletes it before anything else starts, refuses to start if it cannot,
masks the value in the journal and in everything the command prints, and this
module removes the file after the run whatever happened and scrubs the values
from every file of /logs/agent.

`--ak engine=claude` runs claude@orcharness instead (`--engine claude@orcharness`):

    PYTHONPATH=tbench harbor run -d terminal-bench/terminal-bench@4.0.0 \\
        -a orcharness_kernel_agent:OrcharnessAgent -m anthropic/claude-opus-5-5 \\
        --ak engine=claude --ak claude_version=2.1.326 --ak effort=max \\
        --ak bin_dir=poc-testing-tmp/tbench/bin

Claude Code is installed in the task container exactly as Harbor's own
`claude-code` agent installs it (`claude_install_command`, the official
bootstrap script, npm on Alpine), at `claude_version` when given. No Codex
binary and no login file is uploaded. Authentication follows that same agent,
from the operator's environment (or `--ae`), one credential kind per run
(`claude_auth_kind`):

- `api-key`: `ANTHROPIC_API_KEY` (or the variable named by `api_key_env`), an
  Anthropic Console key; orcharness reads it with `--claude-api-key-file`.
- `oauth`: `CLAUDE_CODE_OAUTH_TOKEN`, the token the operator made himself with
  `claude setup-token` (his subscription, his responsibility); orcharness
  reads it with `--claude-oauth-token-file`. This is a bench-only exception
  (see tools/bench/decisive/README.md#tooling-gaps, G1).

`--ak claude_auth=api-key|oauth` chooses (tools/bench/decisive/run.sh always passes
it); without it, Harbor's switch `CLAUDE_FORCE_OAUTH` (true: oauth, false:
api-key), else the one credential that is set; both set is refused. The value
travels in the trial's secret file (above); orcharness hands it to Claude
Code under its own name. Every Claude credential of the operator's environment,
used or not, is scrubbed from every file of /logs/agent after the run.

Task skills (Harbor `skills_dir`, `capabilities.skills`): their name,
description and SKILL.md path are listed in the instruction, as Codex lists
them in its context; the model reads a SKILL.md with Python before using it.
The list sent is kept in /logs/agent/skills.txt.

`--ak review=always` (or `on_failure`, `manual`), with `--ak flags=…,runtime.verify=on`,
pre-registers orcharness's review trigger (`--review-config`, a file written at install): the
H3 review arm of tools/bench/decisive. With `--ak engine=claude` it also needs `claude.sdk=on`, which
installs the Agent SDK bridge (gap G4, closed 18/11/2026). The reviewer's read-only kernel is the one child
confined in the container (Landlock without namespaces), or the review is refused. The
metadata says what ran (`reviewTrigger`, `verifications`, `reviews`), and the reviewer's
spending is in the collected cost.

Task MCP servers (`capabilities.mcp_servers`): each one is passed as
`--mcp name=sse:URL` or `--mcp name=http:URL`. orcharness's harness connects to
it and the model calls its tools from the kernel (`tools.<server>.<tool>(...)`), each
call checked and journaled. A stdio server is refused (it would run outside
orcharness's sandbox), and so is an https URL (no TLS in orcharness's MCP client).
"""

import asyncio
import base64
import hashlib
import json
import logging
import os
import re
import shlex
import sqlite3
import tempfile
import time
from contextlib import closing
from pathlib import Path, PurePosixPath

from harbor.agents.capabilities import AgentCapabilities
from harbor.agents.installed.base import BaseInstalledAgent, with_prompt_template
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext

REMOTE = PurePosixPath("/installed-agent/orcharness")
HARNESS = REMOTE / "orcharness"
CODEX = REMOTE / "codex"
# Codex looks for its code-mode host next to its own binary.
CODE_MODE_HOST = REMOTE / "codex-code-mode-host"
DATA = REMOTE / "data"
CODEX_HOME = REMOTE / "codex-home"
LOGS = PurePosixPath("/logs/agent")
WORKTREE_RESULT = REMOTE / "worktree_result.py"
SNAPSHOT_PROGRAM = REMOTE / "journal_snapshot.py"
ENGINES = {"codex": "orcharness", "claude": "claude@orcharness"}
# Harbor's claude-code agent reads the same variable (ModelConnectionSpec, api_key_destination).
API_KEY_ENV = "ANTHROPIC_API_KEY"
# The operator's `claude setup-token` token: bench binary only (`--claude-oauth-token-file`).
OAUTH_ENV = "CLAUDE_CODE_OAUTH_TOKEN"
OAUTH_PREFIX = "sk-ant-oat"
# Harbor's switch for its claude-code agent (claude_code.py, `_should_force_oauth`).
FORCE_OAUTH_ENV = "CLAUDE_FORCE_OAUTH"
CLAUDE_AUTHS = ("api-key", "oauth")
# The run user's own directory (0700) for the trial's secret file (`_upload_secret`): the ChatGPT
# login (`--codex-login-file`) or the Claude OAuth token (`--claude-oauth-token-file`), bench binary
# only, deleted by orcharness as soon as it is read. Never in an exec's env nor on a command line:
# Harbor turns `env` into `docker compose exec -e NAME=value` arguments, and every process the run
# shell starts would inherit it.
SECRETS = REMOTE / "secrets"
# orcharness's review policy for H3 (tools/bench/decisive/README.md, G2): one trigger, the rest default.
REVIEW_TRIGGERS = ("always", "on_failure", "manual")
REVIEW_CONFIG = REMOTE / "review.json"
# The task's instruction, given to orcharness by `--consigne-file`: on the command line it
# showed in the process list, and a model's `pkill -f pretrain.py` (a name from the task) killed
# the harness after 55 minutes (vpp-loss-divergence, 18/11/2026).
CONSIGNE = REMOTE / "consigne.md"
SKILLS = REMOTE / "skills.txt"
# The Claude Agent SDK bridge (kernel/claude-sdk/), found by orcharness next to its own binary.
# Required by claude.sdk=on, hence by the Claude review loop (gap G4, closed 18/11/2026): one
# build per libc, `orcharness-kernel-claude-sdk-x86_64-unknown-linux-<gnu|musl>` in `bin_dir`, made with
# `cd kernel/claude-sdk && bun run build` on Linux x86_64 (gnu, `dist/`) or `bun run build --server` (musl,
# `dist/x86_64-unknown-linux-musl/`). Each comes with the `bridge.json` its build writes, kept in
# `bin_dir` as `<bridge name>.bridge.json`: the harness passes over a bridge without it (`sdk::choose`).
SDK_BRIDGE = REMOTE / "orcharness-kernel-claude-sdk"
SDK_METADATA = REMOTE / "bridge.json"
# The protocol the harness takes (`PROTOCOL_VERSION`), read where the package reads it.
SDK_RS = Path(__file__).resolve().parents[1] / "kernel/engine-claude/src/sdk.rs"
# Printed by the startup check when the agent's user can read the bridge's metadata.
METADATA_READABLE = "ORCHARNESS_KERNEL_BRIDGE_METADATA_READABLE"
# What the bridge says when started without arguments (kernel/claude-sdk/src/protocol.ts): proof it runs.
BRIDGE_USAGE = "An absolute Claude Code executable is required"
# YAML block scalars: the value is on the indented lines that follow.
BLOCK_SCALARS = {">", "|", ">-", "|-", ">+", "|+"}


def bridge_metadata(path: Path, bridge: bytes, sdk_rs: str) -> dict:
    """The `bridge.json` of a bridge built for `bin_dir`, renamed for its place beside orcharness,
    when it gives the sha256 of `bridge`, the bytes that will be sent (not an older binary left
    beside newer metadata, nor one replaced since it was read), and
    says the protocol of `sdk_rs`; otherwise the harness would pass the bridge over or refuse it
    at its first start, and every trial would fail instead of the install."""
    found = re.search(r"pub const PROTOCOL_VERSION: u64 = (\d+);", sdk_rs)
    if found is None:
        raise RuntimeError("orcharness agent: PROTOCOL_VERSION not found in sdk.rs")
    metadata = json.loads(path.read_text())
    if metadata.get("sha256") != hashlib.sha256(bridge).hexdigest():
        raise RuntimeError(
            f"orcharness agent: {path} describes another binary than the bridge beside it: "
            "copy the bridge and its bridge.json from the same build (cd kernel/claude-sdk && bun run build)"
        )
    if metadata.get("protocolVersion") != int(found.group(1)):
        raise RuntimeError(
            f"orcharness agent: {path} says bridge protocol {metadata.get('protocolVersion')}, "
            f"the harness takes {found.group(1)}: rebuild the bridge (cd kernel/claude-sdk && bun run build)"
        )
    return {**metadata, "executable": SDK_BRIDGE.name}


def parse_skills(listing: str) -> list[dict]:
    """Skills from `@@ <path>` lines, each followed by its SKILL.md front matter."""
    skills: list[dict] = []
    key = None
    for line in listing.splitlines():
        if line.startswith("@@ "):
            path = line[3:].strip()
            skills.append({"path": path, "name": PurePosixPath(path).parent.name, "description": ""})
            key = None
            continue
        if not skills:
            continue
        skill = skills[-1]
        match = re.match(r"^([A-Za-z_][\w-]*):\s*(.*)$", line)
        if match:
            key, value = match.group(1), match.group(2).strip()
            if key in ("name", "description") and value not in BLOCK_SCALARS and value:
                skill[key] = value.strip("\"'")
        elif key == "description" and line[:1].isspace() and line.strip():
            skill["description"] = f"{skill['description']} {line.strip()}".strip()
    return skills


def claude_install_command(version: str | None) -> str:
    """Claude Code as Harbor 0.25.0's `claude-code` agent installs it (`ClaudeCode.install`):
    npm on Alpine, the official bootstrap script elsewhere, then `claude --version`."""
    pin = f"@{version}" if version else ""
    flag = f" {shlex.quote(version)}" if version else ""
    return (
        "set -euo pipefail; "
        "if command -v apk &> /dev/null; then"
        f"  npm install -g @anthropic-ai/claude-code{pin};"
        " else"
        f"  curl -fsSL https://downloads.claude.ai/claude-code-releases/bootstrap.sh | bash -s --{flag};"
        " fi && "
        'export PATH="$HOME/.local/bin:$PATH" && '
        "claude --version"
    )


def claude_version_of(output: str) -> str | None:
    """`2.1.322 (Claude Code)` -> `2.1.322`."""
    match = re.search(r"^(\d+\.\d+\.\d+)\b", output.strip().splitlines()[-1] if output.strip() else "")
    return match.group(1) if match else None


def api_key_env(name: str, get_env) -> dict[str, str]:
    """The API key under its own name, as the operator's environment (or Harbor's `--ae`) gives
    it, for the trial's secret file. Refuses an OAuth token."""
    if not re.fullmatch(r"[A-Z][A-Z0-9_]*", name or "") or name == OAUTH_ENV:
        raise RuntimeError(f"orcharness agent: api_key_env must name an API key variable, not {name!r}")
    value = (get_env(name) or "").strip()
    if not value:
        raise RuntimeError(
            f"orcharness agent: {name} is not set in the operator's environment "
            "(an Anthropic API key, as for Harbor's claude-code agent)"
        )
    if value.startswith(OAUTH_PREFIX):
        raise RuntimeError(
            f"orcharness agent: {name} holds a Claude OAuth token, refused as an API key; "
            f"export it as {OAUTH_ENV} and run with claude_auth=oauth"
        )
    return {name: value}


def oauth_token_env(get_env) -> dict[str, str]:
    """The token of `claude setup-token` under its own name (the operator's subscription), for
    the trial's secret file. Refuses anything else."""
    value = (get_env(OAUTH_ENV) or "").strip()
    if not value:
        raise RuntimeError(
            f"orcharness agent: {OAUTH_ENV} is not set in the operator's environment "
            "(run `claude setup-token` yourself and export its token, as for Harbor's claude-code agent)"
        )
    if not value.startswith(OAUTH_PREFIX):
        raise RuntimeError(
            f"orcharness agent: {OAUTH_ENV} does not hold a `claude setup-token` token ({OAUTH_PREFIX}…)"
        )
    return {OAUTH_ENV: value}


def force_oauth(get_env) -> bool | None:
    """Harbor's `CLAUDE_FORCE_OAUTH`: True, False, or None when unset."""
    raw = get_env(FORCE_OAUTH_ENV)
    if raw is None or not raw.strip():
        return None
    value = raw.strip().lower()
    if value in ("1", "true", "yes", "on"):
        return True
    if value in ("0", "false", "no", "off"):
        return False
    raise RuntimeError(f"orcharness agent: {FORCE_OAUTH_ENV} must be true or false")


def claude_auth_kind(requested: str | None, key_env: str, get_env) -> str:
    """The one credential kind claude@orcharness runs on, decided before anything starts:
    `requested` (`--ak claude_auth`), else `CLAUDE_FORCE_OAUTH` as Harbor reads it, else the
    one credential that is set. Never a silent pick: both set without a choice is refused."""
    force = force_oauth(get_env)
    if requested is not None:
        if requested not in CLAUDE_AUTHS:
            raise RuntimeError(f"orcharness agent: claude_auth must be one of {list(CLAUDE_AUTHS)}, not {requested!r}")
        if (requested == "api-key" and force) or (requested == "oauth" and force is False):
            raise RuntimeError(f"orcharness agent: claude_auth={requested} contradicts {FORCE_OAUTH_ENV}")
        return requested
    if force is not None:
        return "oauth" if force else "api-key"
    has_key = bool((get_env(key_env) or "").strip())
    has_token = bool((get_env(OAUTH_ENV) or "").strip())
    if has_key and has_token:
        raise RuntimeError(
            f"orcharness agent: both {key_env} and {OAUTH_ENV} are set; choose with "
            f"--ak claude_auth=api-key|oauth or {FORCE_OAUTH_ENV}"
        )
    if has_token:
        return "oauth"
    if has_key:
        return "api-key"
    raise RuntimeError(
        f"orcharness agent: no Claude credential: export {key_env} (API key) or {OAUTH_ENV} "
        "(`claude setup-token`, run by the operator)"
    )


def codex_login(auth_json: Path) -> dict[str, str]:
    """The access token and account id of a Codex ChatGPT `auth.json`, read on the operator's
    machine: what the trial's secret file holds instead of the file, never the refresh token."""
    try:
        auth = json.loads(auth_json.read_text(encoding="utf-8-sig"))
        tokens = auth["tokens"] if auth.get("auth_mode") == "chatgpt" else {}
        login = {"access_token": tokens["access_token"].strip(), "account_id": tokens["account_id"].strip()}
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        login = {}
    if not login or not all(login.values()):
        raise RuntimeError(f"orcharness agent : {auth_json} ne contient pas de login ChatGPT (lancer `codex login`)")
    return login


def jwt_expiry(token: str) -> int | None:
    """`exp` of a JWT, in seconds; None when unreadable (its signature is the server's business)."""
    try:
        payload = token.split(".")[1]
        exp = json.loads(base64.urlsafe_b64decode(payload + "=" * (-len(payload) % 4)))["exp"]
    except (IndexError, ValueError, KeyError, TypeError):
        return None
    return exp if type(exp) is int and -(2**63) <= exp < 2**63 else None


def claude_secrets(key_env: str, get_env) -> list[str]:
    """Every Claude credential value of the operator's environment, used or not: what the
    logs are scrubbed of."""
    names = dict.fromkeys((key_env, API_KEY_ENV, OAUTH_ENV))
    return [v for v in ((get_env(n) or "").strip() for n in names) if v]


def harness_args(
    engine: str,
    consigne_file: PurePosixPath,
    *,
    model: str,
    effort: str | None,
    flags: list[str],
    turn_timeout: int,
    cell_timeout: int,
    max_tool_calls: int,
    mcp: list[str],
    auth: str = "api-key",
    review: str | None = None,
    worktree: bool = False,
    workers: bool = False,
    goal_minutes: int | None = None,
    secret_file: PurePosixPath | None = None,
) -> list[str]:
    """`orcharness-kernel run` in the task directory (`$dir`), for one engine."""
    if engine not in ENGINES:
        raise RuntimeError(f"orcharness agent: engine must be one of {sorted(ENGINES)}, not {engine!r}")
    if workers and not worktree:
        raise ValueError("orcharness agent: workers require worktree mode")
    args = [str(HARNESS), "run", "$dir", "--consigne-file", str(consigne_file), "--yes", "--grant", "task",
            "--engine", ENGINES[engine], "--data", str(DATA)]
    if not worktree:
        args.insert(5, "--in-place")
    if workers:
        args.append("--workers")
    if engine == "codex":
        args += ["--codex-home", str(CODEX_HOME), "--credentials", "file"]
    args += ["--turn-timeout", str(turn_timeout), "--cell-timeout", str(cell_timeout),
             "--max-tool-calls", str(max_tool_calls)]
    if engine == "codex":
        # The file's path only: orcharness reads it and deletes it before anything starts.
        args += ["--codex-login-file", str(secret_file or SECRETS / "codex-login.json")]
        if model:
            args += ["--model", model]
        if effort:
            args += ["--effort", effort]
    else:
        # The file's path only: orcharness reads it and deletes it before anything starts.
        if auth == "oauth":
            args += ["--claude-oauth-token-file", str(secret_file or SECRETS / "claude-oauth-token")]
        elif auth == "api-key":
            args += ["--claude-api-key-file", str(secret_file or SECRETS / "claude-api-key")]
        else:
            raise RuntimeError(f"orcharness agent: claude_auth must be one of {list(CLAUDE_AUTHS)}, not {auth!r}")
        if model:
            args += ["--claude-model", model]
        if effort:
            args += ["--claude-effort", effort]
    for flag in flags:
        args += ["--flag", flag]
    if review:
        args += ["--review-config", str(REVIEW_CONFIG)]
    if goal_minutes is not None:
        # The task's instruction becomes the goal's objective (`runtime.goal`, docs/agents/goal-loop.md):
        # the harness continues the turn until the model claims it done, telling it the time used.
        args += ["--goal", "--goal-max-minutes", str(goal_minutes)]
    return args + mcp


def flag_on(flags: list[str], name: str) -> bool | None:
    """A flag's value as orcharness reads `--flag` (`kernel/core/src/flags.rs`,
    `parse_assignment`): a bare name is on, `on|true|1` and `off|false|0`, the last one wins;
    None when the flags do not name it. Anything else is refused here, before any container."""
    value = None
    for flag in flags:
        key, sep, raw = flag.partition("=")
        if key.strip() != name:
            continue
        raw = raw.strip() if sep else "on"
        if raw in ("on", "true", "1"):
            value = True
        elif raw in ("off", "false", "0"):
            value = False
        else:
            raise ValueError(f"orcharness agent: flag {name} takes on or off, not {raw!r}")
    return value


def review_config(trigger: str, flags: list[str]) -> str:
    """The `--review-config` file: the trigger alone (reviewer `inherit`, default limits): what
    the reviewer checks is orcharness's own (`runtime/verification.rs`), never the bench's.
    Refused without `runtime.verify=on`, which orcharness requires for it."""
    if trigger not in REVIEW_TRIGGERS:
        raise ValueError(f"orcharness agent: review must be one of {REVIEW_TRIGGERS}, not {trigger!r}")
    if not flag_on(flags, "runtime.verify"):
        raise ValueError("orcharness agent: review needs --ak flags=…,runtime.verify=on")
    return json.dumps({"trigger": trigger})


def review_record(db: sqlite3.Connection) -> dict:
    """What the journal proves of the review loop: the trigger configured last
    (`verification.configured`), the candidates verified (`verification.started`) and the
    reviewer sessions started (`runtime.auxiliary_started` with role `review`) and the verdicts
    they gave (`verification.finished` with `reviewed`). A refused reviewer never journals
    `runtime.auxiliary_started`; a session stopped before its report gives no verdict."""
    configured = [json.loads(r[0]) for r in db.execute(
        "SELECT payload FROM events WHERE kind = 'verification.configured' ORDER BY seq")]
    started = [json.loads(r[0]) for r in db.execute(
        "SELECT payload FROM events WHERE kind = 'runtime.auxiliary_started' ORDER BY seq")]
    verifications = db.execute("SELECT COUNT(*) FROM events WHERE kind = 'verification.started'").fetchone()[0]
    finished = [json.loads(r[0]) for r in db.execute(
        "SELECT payload FROM events WHERE kind = 'verification.finished' ORDER BY seq")]
    return {
        "reviewTrigger": configured[-1].get("trigger") if configured else None,
        "verifications": verifications,
        "reviews": sum(1 for p in started if p.get("role") == "review"),
        "reviewed": sum(1 for p in finished if p.get("reviewed") is True),
    }


def auxiliary_codex_requests(db: sqlite3.Connection) -> list[dict]:
    """`last` of every Codex request of an auxiliary session (reviewer, compaction summary):
    journaled nested in `runtime.auxiliary_event`, never as `engine.codex.usage`
    (kernel/core/src/harness/runtime/auxiliary.rs)."""
    requests = []
    for (payload,) in db.execute(
        "SELECT payload FROM events WHERE kind = 'runtime.auxiliary_event' ORDER BY seq"
    ):
        event = json.loads(payload)
        if event.get("kind") == "codex.usage":
            requests.append(((event.get("payload") or {}).get("tokenUsage") or {}).get("last") or {})
    return requests


def shell_command(args: list[str]) -> str:
    return " ".join('"$dir"' if a == "$dir" else shlex.quote(a) for a in args)


def scrub(directory: Path, secrets: list[str]) -> list[str]:
    """Overwrites each secret with as many `*` in every file under `directory` (the
    SQLite journal included: same length, same layout). Returns the files changed."""
    needles = [s.encode() for s in secrets if s]
    changed = []
    if not needles or not directory.is_dir():
        return changed
    for path in sorted(p for p in directory.rglob("*") if p.is_file() and not p.is_symlink()):
        data = path.read_bytes()
        cleaned = data
        for needle in needles:
            cleaned = cleaned.replace(needle, b"*" * len(needle))
        if cleaned != data:
            path.write_bytes(cleaned)
            changed.append(str(path.relative_to(directory)))
    return changed


def claude_usage(db: sqlite3.Connection) -> dict:
    """What claude@orcharness spent, from the journal's `budget.usage` (orcharness's own count,
    one shape for every engine): input tokens with the cache, cached, output, and the
    API-equivalent cost when every model was priced."""
    rows = [json.loads(r[0]) for r in db.execute(
        "SELECT payload FROM events WHERE kind = 'budget.usage' ORDER BY seq"
    )]
    models = [m for r in rows for m in r.get("models") or []]
    usage = {
        "usageEvents": len(rows),
        "input": sum(m.get("input", 0) + m.get("cacheRead", 0) + m.get("cacheWrite", 0)
                     + m.get("cacheWriteLong", 0) for m in models),
        "cached": sum(m.get("cacheRead", 0) for m in models),
        "output": sum(m.get("output", 0) for m in models),
        "cost": None,
    }
    if rows and rows[-1].get("priced") is True and isinstance(rows[-1].get("usd"), (int, float)):
        usage["cost"] = float(rows[-1]["usd"])
    return usage


# Harbor collects the logs of cancelled trials too. The last published copy survives cancellation.
JOURNAL_SNAPSHOT = f"python3 {SNAPSHOT_PROGRAM} {DATA}/journal.sqlite3 {LOGS}/journal.sqlite3"
JOURNAL_SNAPSHOT_LOG = LOGS / "journal-snapshot.log"
FINAL_JOURNAL_SNAPSHOT = f"{JOURNAL_SNAPSHOT} 2>> {JOURNAL_SNAPSHOT_LOG}"
JOURNAL_SNAPSHOTS = f"""
stop_journal_snapshots() {{
    [ -n "${{snapshots:-}}" ] || return 0
    kill "$snapshots" 2>/dev/null || true
    wait "$snapshots" 2>/dev/null || true
    snapshots=
}}
{JOURNAL_SNAPSHOT} --interval 60 2>> {JOURNAL_SNAPSHOT_LOG} &
snapshots=$!
trap stop_journal_snapshots EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
"""


class OrcharnessAgent(BaseInstalledAgent):
    # Skills are listed in the instruction (name, description, SKILL.md path),
    # as Codex lists them in its context; the model reads them with Python.
    capabilities = AgentCapabilities(skills=True, mcp_servers=True)

    def __init__(
        self,
        *args,
        bin_dir: str | None = None,
        cell_timeout: int | str = 900,
        max_tool_calls: int | str = 2000,
        turn_timeout: int | str = 28800,
        flags: str = "search.grep",
        effort: str | None = None,
        engine: str = "codex",
        claude_version: str | None = None,
        api_key_env: str = API_KEY_ENV,
        claude_auth: str | None = None,
        review: str | None = None,
        worktree: str = "off",
        workers: str = "off",
        goal_minutes: int | str | None = None,
        **kwargs,
    ):
        super().__init__(*args, **kwargs)
        if engine not in ENGINES:
            raise ValueError(f"orcharness agent: engine must be one of {sorted(ENGINES)}, not {engine!r}")
        if claude_auth not in (None, "", *CLAUDE_AUTHS):
            raise ValueError(f"orcharness agent: claude_auth must be one of {list(CLAUDE_AUTHS)}, not {claude_auth!r}")
        self.engine = engine
        if worktree not in ("on", "off") or workers not in ("on", "off"):
            raise ValueError("orcharness agent: worktree and workers take on or off")
        self.worktree = worktree == "on"
        self.workers = workers == "on"
        if self.workers and not self.worktree:
            raise ValueError("orcharness agent: workers require worktree mode")
        if self.worktree and engine != "codex":
            raise ValueError("orcharness agent: worktree mode is registered for Codex")
        self.goal_minutes = int(goal_minutes) if goal_minutes is not None else None
        if self.goal_minutes is not None and self.goal_minutes <= 0:
            raise ValueError("orcharness agent: goal_minutes must be a positive number of minutes")
        self.claude_version = claude_version or None
        self.api_key_env = api_key_env
        self.claude_auth = claude_auth or None
        default = Path(__file__).resolve().parents[1] / "poc-testing-tmp" / "tbench" / "bin"
        self.bin_dir = Path(bin_dir).expanduser().resolve() if bin_dir else default
        self.cell_timeout = int(cell_timeout)
        self.max_tool_calls = int(max_tool_calls)
        self.turn_timeout = int(turn_timeout)
        self.flags = [f for f in flags.split(",") if f]
        if engine == "claude" and flag_on(self.flags, "claude.sdk") is None:
            # Unless the flags name the transport, Claude runs through `claude -p` here, as it did
            # when this arm was first measured; `claude.sdk=on` installs the Agent SDK bridge.
            self.flags.append("claude.sdk=off")
        self.sdk_bridge = engine == "claude" and flag_on(self.flags, "claude.sdk") is True
        self.effort = effort
        # Checked now: a misconfigured review arm fails before any container starts.
        self.review = review or None
        if self.review and engine == "claude" and not self.sdk_bridge:
            # The Claude review loop runs through the Agent SDK only (docs/agents/task-runtime.md):
            # without it the arm could only fail at run time, trial after trial.
            raise ValueError("orcharness agent: review with engine=claude needs --ak flags=…,claude.sdk=on")
        self._review_config = review_config(self.review, self.flags) if self.review else None

    @staticmethod
    def name() -> str:
        return "orcharness"

    def version(self) -> str | None:
        return "harness"

    def _binary(self, name: str) -> Path:
        path = self.bin_dir / name
        if not path.is_file():
            raise RuntimeError(f"orcharness agent: {path} is missing (see the module docstring)")
        # Docker copies a symlink as a symlink. Upload the artifact it names.
        return path.resolve()

    def _auth_json(self) -> Path:
        path = Path(os.environ.get("CODEX_AUTH_JSON_PATH", "~/.codex/auth.json")).expanduser()
        if not path.is_file():
            raise RuntimeError(
                "orcharness agent: no ChatGPT login, set CODEX_AUTH_JSON_PATH to a Codex auth.json"
            )
        return path

    async def install(self, environment: BaseEnvironment) -> None:
        # ripgrep: Harbor's codex agent installs it in every task container, and the
        # model reaches for `rg`; both sides get the same image tools.
        await self.ensure_system_dependencies(environment, ("git", "ca_certificates", "ripgrep"))
        # The kernel runs on the image's Python when there is one (the task's
        # packages are installed there); orcharness's kernel needs 3.9 or later.
        check = await environment.exec(
            command="python3 -c 'import sys; sys.exit(sys.version_info < (3, 9))'",
            user="root",
        )
        if check.return_code != 0:
            manager = await self._get_system_package_manager(environment)
            install_commands = {
                "apt-get": "apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq python3",
                "dnf": "dnf install -y -q python3",
                "yum": "yum install -y -q python3",
                "apk": "apk add --no-cache python3",
            }
            install = install_commands.get(manager) if manager is not None else None
            if install is None:
                raise RuntimeError("orcharness agent: no Python 3.9+ and no known package manager")
            await self.exec_as_root(environment, command=install)
        await self.exec_as_root(environment, command=f"mkdir -p {REMOTE}")
        await environment.upload_file(self._binary("orcharness"), str(HARNESS))
        await environment.upload_file(Path(__file__).with_name("journal_snapshot.py"), str(SNAPSHOT_PROGRAM))
        if self.worktree:
            await environment.upload_file(Path(__file__).with_name("worktree_result.py"), str(WORKTREE_RESULT))
        if self.engine == "codex":
            await environment.upload_file(self._binary("codex-x86_64-unknown-linux-musl"), str(CODEX))
            await environment.upload_file(
                self._binary("codex-code-mode-host-x86_64-unknown-linux-musl"), str(CODE_MODE_HOST)
            )
        # The image may run as another user (USER agent): it owns orcharness's data.
        result = await self.exec_as_agent(environment, command='printf "\nORCHARNESS_KERNEL_ID %s %s\n" "$(id -u)" "$(id -g)"')
        identity = re.search(r"^ORCHARNESS_KERNEL_ID ([0-9]+) ([0-9]+)$", result.stdout or "", re.MULTILINE)
        if identity is None:
            raise RuntimeError("orcharness agent: could not resolve the agent uid/gid")
        owner = ":".join(identity.groups())
        binaries = f"{HARNESS} {CODEX} {CODE_MODE_HOST}" if self.engine == "codex" else str(HARNESS)
        await self.exec_as_root(
            environment,
            command=f"chmod 755 {binaries} && mkdir -p {DATA} {CODEX_HOME} {SECRETS} "
            f"&& chown -R {owner} {DATA} {CODEX_HOME} {SECRETS} && chmod 700 {DATA} {CODEX_HOME} {SECRETS}",
        )
        self._owner = owner
        if self._review_config:
            # Root's file, readable by the agent: the pre-registered review policy.
            await self.exec_as_root(
                environment,
                command=f"printf '%s' {shlex.quote(self._review_config)} > {REVIEW_CONFIG} "
                f"&& chmod 644 {REVIEW_CONFIG}",
            )
        if self.engine == "claude":
            await self._install_claude(environment)
        if self.sdk_bridge:
            await self._install_bridge(environment)

    async def _install_bridge(self, environment: BaseEnvironment) -> None:
        """The bridge built for the image's libc, next to orcharness, which looks there.
        musl is probed first: Alpine's gcompat also provides a glibc loader name. Then the
        bridge is started once, without arguments, as the agent's user: it must answer with its
        own usage error, not a loader's, or every trial would fail at run time instead."""
        probe = await environment.exec(
            command="if [ -e /lib/ld-musl-x86_64.so.1 ]; then echo musl; "
            "elif [ -e /lib64/ld-linux-x86-64.so.2 ]; then echo gnu; fi",
            user="root",
        )
        libc = (probe.stdout or "").strip()
        if libc not in ("gnu", "musl"):
            raise RuntimeError("orcharness agent: neither glibc nor musl in the image, no bridge to run")
        name = f"orcharness-kernel-claude-sdk-x86_64-unknown-linux-{libc}"
        # Read once: the bytes hashed are the bytes sent, whatever replaces the file meanwhile.
        bridge = self._binary(name).read_bytes()
        metadata = bridge_metadata(self._binary(f"{name}.bridge.json"), bridge, SDK_RS.read_text())
        with tempfile.TemporaryDirectory() as tmp:
            local = Path(tmp) / SDK_BRIDGE.name
            local.write_bytes(bridge)
            await environment.upload_file(local, str(SDK_BRIDGE))
            local = Path(tmp) / "bridge.json"
            local.write_text(json.dumps(metadata, indent=2) + "\n")
            await environment.upload_file(local, str(SDK_METADATA))
        await self.exec_as_root(environment, command=f"chmod 755 {SDK_BRIDGE} && chmod 644 {SDK_METADATA}")
        started = await self.exec_as_agent(
            environment,
            command=f"{SDK_BRIDGE} </dev/null 2>&1 | head -c 4000; "
            f"test -r {SDK_METADATA} && echo {METADATA_READABLE}; true",
        )
        if BRIDGE_USAGE not in (started.stdout or ""):
            raise RuntimeError(
                f"orcharness agent: the {libc} Agent SDK bridge does not start in this image: "
                f"{(started.stdout or '').strip()[-300:]}"
            )
        if METADATA_READABLE not in (started.stdout or ""):
            raise RuntimeError(f"orcharness agent: the agent user cannot read {SDK_METADATA}")
        self._bridge_libc = libc

    async def _install_claude(self, environment: BaseEnvironment) -> None:
        """For the agent user, as Harbor's claude-code agent does; the version must be
        the one asked, the same program as the native arm's."""
        await self.ensure_system_dependencies(environment, ("curl", "bash", "nodejs", "npm", "procps"))
        result = await self.exec_as_agent(environment, command=claude_install_command(self.claude_version))
        installed = claude_version_of(result.stdout or "")
        if self.claude_version and installed != self.claude_version:
            raise RuntimeError(
                f"orcharness agent: Claude Code {installed or '?'} installed, {self.claude_version} asked"
            )
        self._claude_version = installed

    @with_prompt_template
    async def run(
        self, instruction: str, environment: BaseEnvironment, context: AgentContext
    ) -> None:
        if self.engine == "claude":
            await self._run_claude(instruction, environment)
            return
        skills_note = await self._skills_note(environment)
        instruction += skills_note
        # The token and its account only, in a file orcharness deletes as soon as it reads it.
        login = codex_login(self._auth_json())
        self._secrets = list(login.values())
        self._codex_expiry = jwt_expiry(login["access_token"])
        await self._upload_consigne(environment, instruction, skills_note)
        secret = await self._upload_secret(environment, json.dumps(login))
        command = shell_command(self._args())
        launch = f"ORCHARNESS_KERNEL_SANDBOX=container ORCHARNESS_KERNEL_CODEX={CODEX} {command}"
        if self.worktree:
            launch = f"""
echo failed > {LOGS}/worktree-status.txt
if baseline=$(python3 {WORKTREE_RESULT} "$dir"); then
    ORCHARNESS_KERNEL_SANDBOX=landlock ORCHARNESS_KERNEL_CODEX={CODEX} {command}
    status=$?
    if python3 {WORKTREE_RESULT} "$dir" {DATA}/journal.sqlite3 "$baseline"; then
        echo applied > {LOGS}/worktree-status.txt
    fi
    (exit "$status")
else
    (exit 1)
fi
"""
        script = f"""
dir="$PWD"
mkdir -p {LOGS}
cp {SKILLS} {LOGS}/skills.txt
{JOURNAL_SNAPSHOTS}
{{ {launch}
}} > {LOGS}/orcharness.txt 2>&1
echo "$?" > {LOGS}/exit-code.txt
stop_journal_snapshots
{FINAL_JOURNAL_SNAPSHOT} || true
exit 0
"""
        await self._run_with_secret(environment, script, secret)

    async def _upload_consigne(self, environment: BaseEnvironment, instruction: str, skills_note: str) -> None:
        """The instruction (`CONSIGNE`) and the skills list (`SKILLS`, copied to the logs) as files
        the agent's user can read, never arguments: no word of the task is in a command line."""
        with tempfile.TemporaryDirectory() as tmp:
            for text, target in ((instruction, CONSIGNE), (skills_note.strip() + "\n", SKILLS)):
                local = Path(tmp) / target.name
                local.write_text(text, encoding="utf-8")
                await environment.upload_file(local, str(target))
        await self.exec_as_root(environment, command=f"chmod 644 {CONSIGNE} {SKILLS}")

    def _args(self) -> list[str]:
        return harness_args(
            self.engine, CONSIGNE,
            model=(self.model_name or "").split("/", 1)[-1],
            effort=self.effort, flags=self.flags, turn_timeout=self.turn_timeout,
            cell_timeout=self.cell_timeout, max_tool_calls=self.max_tool_calls,
            mcp=self._mcp_args(), review=self.review,
            auth=getattr(self, "_claude_auth", "api-key"),
            worktree=self.worktree, workers=self.workers, goal_minutes=self.goal_minutes,
            secret_file=getattr(self, "_secret_file", None),
        )

    async def _upload_secret(self, environment: BaseEnvironment, text: str) -> PurePosixPath:
        """`text` as a fresh file of `SECRETS` (the run user's own 0700 directory), mode 600, owned
        by that user: orcharness reads it and deletes it before anything else starts."""
        target = SECRETS / f"{os.urandom(8).hex()}.secret"
        with tempfile.TemporaryDirectory() as tmp:
            local = Path(tmp) / target.name
            local.touch(mode=0o600)
            local.chmod(0o600)
            local.write_text(text, encoding="utf-8")
            await environment.upload_file(local, str(target))
        owner = getattr(self, "_owner", "0:0")
        await self.exec_as_root(environment, command=f"chown {owner} {target} && chmod 600 {target}")
        self._secret_file = target
        return target

    async def _run_with_secret(self, environment, script, secret):
        """The trial; then its secret file is removed whatever happened (orcharness deleted
        it already unless it never started), and the end time kept for `credentialExpired`."""
        try:
            await self._exec_trial(environment, script)
        finally:
            self._run_ended = time.time()
            await self.exec_as_root(environment, command=f"rm -f {secret}")

    async def _run_claude(self, instruction: str, environment: BaseEnvironment) -> None:
        """claude@orcharness: the key or the token, read from the operator's environment as
        Harbor's claude-code agent reads it, travels in a file orcharness deletes as soon as
        it reads it (`_upload_secret`), never in an exec's env nor on a command line."""
        # Scrubbed whatever happens next, even when the credential is refused below.
        self._secrets = claude_secrets(self.api_key_env, self._get_env)
        kind = claude_auth_kind(self.claude_auth, self.api_key_env, self._get_env)
        if kind == "oauth":
            credential = oauth_token_env(self._get_env)[OAUTH_ENV]
        else:
            credential = api_key_env(self.api_key_env, self._get_env)[self.api_key_env]
        self._claude_auth = kind
        skills_note = await self._skills_note(environment)
        instruction += skills_note
        await self._upload_consigne(environment, instruction, skills_note)
        secret = await self._upload_secret(environment, credential)
        command = shell_command(self._args())
        script = f"""
dir="$PWD"
mkdir -p {LOGS}
cp {SKILLS} {LOGS}/skills.txt
export PATH="$HOME/.local/bin:$PATH"
{JOURNAL_SNAPSHOTS}
ORCHARNESS_KERNEL_SANDBOX=container ORCHARNESS_KERNEL_CLAUDE="$(command -v claude)" {command} > {LOGS}/orcharness.txt 2>&1
echo "$?" > {LOGS}/exit-code.txt
stop_journal_snapshots
{FINAL_JOURNAL_SNAPSHOT} || true
exit 0
"""
        await self._run_with_secret(environment, script, secret)

    async def _exec_trial(self, environment, script, env=None):
        try:
            await self.exec_as_agent(environment, command=script, env=env)
        except (asyncio.CancelledError, TimeoutError):
            # Harbor can cancel the exec before the shell reaches its final copy.
            # Use a separate exec while the trial container is still available.
            try:
                result = await self.exec_as_agent(
                    environment, command=FINAL_JOURNAL_SNAPSHOT, timeout_sec=150,
                )
                if result.return_code != 0:
                    logging.getLogger(__name__).warning(
                        "Échec de la sauvegarde finale du journal (code %s, voir %s)",
                        result.return_code, JOURNAL_SNAPSHOT_LOG,
                    )
            except Exception:
                logging.getLogger(__name__).exception("Impossible de lancer la sauvegarde finale du journal")
            raise

    def _mcp_args(self) -> list[str]:
        """`--mcp` options for the task's MCP servers; refuses what orcharness cannot reach."""
        args = []
        for server in self.mcp_servers or []:
            transport = {"sse": "sse", "streamable-http": "http"}.get(server.transport)
            if transport is None or not (server.url or "").startswith("http://"):
                raise RuntimeError(
                    f"orcharness agent: MCP server {server.name!r} ({server.transport} {server.url or server.command}) "
                    "is not supported: orcharness reaches http:// SSE or streamable-HTTP servers only"
                )
            if server.headers:
                raise RuntimeError(f"orcharness agent: MCP server {server.name!r} needs HTTP headers, not supported")
            args += ["--mcp", f"{server.name}={transport}:{server.url}"]
        return args

    async def _skills_note(self, environment: BaseEnvironment) -> str:
        if not self.skills_dir:
            return ""
        root = shlex.quote(self.skills_dir.rstrip("/") or "/")
        # Only the front matter: the lines between the first two `---`.
        front_matter = "awk 'NR==1 && $0 != \"---\" {exit} NR>1 && $0 == \"---\" {exit} NR>1 {print}'"
        result = await environment.exec(
            command=f'for f in {root}/*/SKILL.md; do [ -f "$f" ] || continue; echo "@@ $f"; {front_matter} "$f"; done',
        )
        skills = parse_skills(result.stdout or "")
        self._skills = [s["name"] for s in skills]
        if not skills:
            return ""
        lines = "\n".join(f"- {s['name']}: {s['description']} ({s['path']})" for s in skills)
        return (
            "\n\nSkills available for this task (read a skill's SKILL.md before doing what it covers):\n"
            + lines
        )

    def _request_cost(self, last: dict) -> float | None:
        """Same pricing as Harbor's Codex agent: LiteLLM, one request at a time."""
        try:
            import litellm
        except ImportError:
            return None
        name = (self.model_name or "").split("/", 1)[-1]
        if not name or not litellm.model_cost.get(name):
            return None
        input_cost, output_cost = litellm.cost_per_token(
            model=name,
            prompt_tokens=last.get("inputTokens") or 0,
            completion_tokens=last.get("outputTokens") or 0,
            cache_read_input_tokens=last.get("cachedInputTokens") or 0,
        )
        return float(input_cost + output_cost)

    @staticmethod
    def _sum_costs(costs: list[float | None]) -> float | None:
        if None in costs:
            return None
        return sum(cost for cost in costs if cost is not None)

    def populate_context_post_run(self, context: AgentContext) -> None:
        """Codex reports the thread total after every request (the last one
        counts) and that request alone (`last`, priced one by one); claude@orcharness is
        read from orcharness's own `budget.usage`. Claude credentials and the ChatGPT token are
        scrubbed first."""
        scrubbed = scrub(Path(self.logs_dir), getattr(self, "_secrets", []))
        journal = self.logs_dir / "journal.sqlite3"
        status = self.logs_dir / "worktree-status.txt"
        worktree_meta = {}
        if self.worktree:
            worktree_meta = {
                "worktreeStatus": status.read_text().strip() if status.is_file() else "missing",
                "workersEnabled": None,
            }
        # The ChatGPT token expired before the run ended: nothing could renew it, so the trial
        # measured the credential, not the arm (decisive.py counts it invalid).
        if hasattr(self, "_codex_expiry"):
            expiry = self._codex_expiry
            worktree_meta["credentialExpired"] = expiry is None or expiry <= getattr(self, "_run_ended", time.time())
        if not journal.is_file():
            if worktree_meta:
                context.metadata = worktree_meta
            return
        exit_file = self.logs_dir / "exit-code.txt"
        with closing(sqlite3.connect(journal.resolve().as_uri() + "?mode=ro", uri=True)) as db:
            cells = db.execute("SELECT COUNT(*) FROM events WHERE kind = 'kernel.result'").fetchone()[0]
            metadata = {
                "engine": ENGINES[self.engine],
                "harnessExitCode": exit_file.read_text().strip() if exit_file.is_file() else None,
                "cells": cells,
                "skills": getattr(self, "_skills", []),
                **worktree_meta,
            }
            if self.worktree:
                metadata["workers"] = db.execute(
                    "SELECT COUNT(*) FROM events WHERE kind = 'worker.spawned'"
                ).fetchone()[0]
                # The handoff independently requires exactly one coordinator.
                for (payload,) in db.execute(
                    "SELECT payload FROM events WHERE kind = 'task.created' ORDER BY seq"
                ):
                    created = json.loads(payload)
                    if not created.get("worker"):
                        metadata["workersEnabled"] = (created.get("runOptions") or {}).get("workers", False)
                        break
            # The proof tools/bench/decisive reads that a review arm reviewed (README, G2).
            metadata.update(review_record(db))
            if self.engine == "claude":
                usage = claude_usage(db)
                # The credential's kind only (api-key or oauth): with oauth the cost is an API equivalent.
                metadata.update(usageEvents=usage["usageEvents"], scrubbedFiles=len(scrubbed),
                                claudeCodeVersion=getattr(self, "_claude_version", None),
                                claudeAuth=getattr(self, "_claude_auth", None),
                                claudeTransport=f"sdk-{self._bridge_libc}" if getattr(self, "_bridge_libc", None) else "cli")
                if usage["usageEvents"]:
                    context.n_input_tokens = usage["input"]
                    context.n_cache_tokens = usage["cached"]
                    context.n_output_tokens = usage["output"]
                    if usage["cost"] is not None:
                        context.cost_usd = usage["cost"]
                context.metadata = metadata
                return
            usages = [
                json.loads(row[0]).get("tokenUsage", {})
                for row in db.execute(
                    "SELECT payload FROM events WHERE kind = 'engine.codex.usage' ORDER BY seq"
                )
            ]
            auxiliary = auxiliary_codex_requests(db)
        metadata["requests"] = len(usages)
        # The reviewer's and the summary's requests, priced and counted like the main ones.
        metadata["auxiliaryRequests"] = len(auxiliary)
        main_cost = 0.0
        if usages:
            if self.worktree:
                # Each worker has its own cumulative total. Sum per-request deltas.
                total = {key: sum((usage.get("last") or {}).get(key) or 0 for usage in usages)
                         for key in ("inputTokens", "cachedInputTokens", "outputTokens", "reasoningOutputTokens")}
            else:
                total = usages[-1].get("total", {})
            context.n_input_tokens = total.get("inputTokens")
            context.n_cache_tokens = total.get("cachedInputTokens")
            context.n_output_tokens = total.get("outputTokens")
            metadata["reasoningOutputTokens"] = total.get("reasoningOutputTokens")
            costs = [self._request_cost(u.get("last", {})) for u in usages]
            main_cost = self._sum_costs(costs)
            context.cost_usd = main_cost
        if auxiliary:
            for field, key in (("n_input_tokens", "inputTokens"), ("n_cache_tokens", "cachedInputTokens"),
                               ("n_output_tokens", "outputTokens")):
                spent = sum(last.get(key) or 0 for last in auxiliary)
                setattr(context, field, (getattr(context, field, None) or 0) + spent)
            costs = [self._request_cost(last) for last in auxiliary]
            auxiliary_cost = self._sum_costs(costs)
            # One unpriced request leaves the attempt unpriced, never priced in part.
            context.cost_usd = (
                main_cost + auxiliary_cost if main_cost is not None and auxiliary_cost is not None else None
            )
        context.metadata = metadata
