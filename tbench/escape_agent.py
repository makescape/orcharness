"""Harbor agent: escape's harness and kernel inside a Terminal-Bench task.

The task container is the sandbox (ESCAPE_SANDBOX=container) and the harness
works in the task directory itself (`run --in-place`), so the verifier sees
what the agent changed. The model only acts through `run_code` cells.

    PYTHONPATH=tbench harbor run -d terminal-bench/terminal-bench@4.0.0 \\
        -a escape_agent:EscapeAgent -m openai/gpt-6.1-sol \\
        --ak bin_dir=poc-testing-tmp/tbench/bin

`bin_dir` holds the Linux x86_64 `escape-harness`, built with the bench-only
feature that has the container mode (the default build refuses it):

    CARGO_TARGET_DIR=target/linux cargo zigbuild --release \\
        --target x86_64-unknown-linux-musl --features tbench

and a Codex release for Linux
(`codex-x86_64-unknown-linux-musl` and
`codex-code-mode-host-x86_64-unknown-linux-musl`): escape's validated
`CODEX_VERSION` or a newer one, which escape runs without guarantee (an older
one is refused); bench/decisive/run.sh records its version and has Harbor's
codex agent install the same one (tbench/temoin.sh). The ChatGPT login is a
copy of an `auth.json` (CODEX_AUTH_JSON_PATH, default ~/.codex/auth.json),
uploaded with mode 600 and deleted after the run; it is never logged. This
copy is a bench-only exception (see BENCH.md).

`--ak engine=claude` runs claude@escape instead (`--engine claude@escape`):

    PYTHONPATH=tbench harbor run -d terminal-bench/terminal-bench@4.0.0 \\
        -a escape_agent:EscapeAgent -m anthropic/claude-opus-5-5 \\
        --ak engine=claude --ak claude_version=2.1.322 --ak effort=medium \\
        --ak bin_dir=poc-testing-tmp/tbench/bin

Claude Code is installed in the task container exactly as Harbor's own
`claude-code` agent installs it (`claude_install_command`, the official
bootstrap script, npm on Alpine), at `claude_version` when given. No Codex
binary and no login file is uploaded. Authentication follows that same agent,
from the operator's environment (or `--ae`), one credential kind per run
(`claude_auth_kind`):

- `api-key`: `ANTHROPIC_API_KEY` (or the variable named by `api_key_env`), an
  Anthropic Console key; escape-harness reads it with `--claude-api-key-env`.
- `oauth`: `CLAUDE_CODE_OAUTH_TOKEN`, the token the operator made himself with
  `claude setup-token` (his subscription, his responsibility); escape-harness
  reads it with `--claude-oauth-token-env`. Bench-only exception (BENCH.md).

`--ak claude_auth=api-key|oauth` chooses (bench/decisive/run.sh always passes
it); without it, Harbor's switch `CLAUDE_FORCE_OAUTH` (true: oauth, false:
api-key), else the one credential that is set; both set is refused. The value
travels in the run's process environment only; escape-harness (bench binary
only) reads it once, removes it from its own environment so that no kernel cell
inherits it, and hands it to Claude Code under the same name. This module never
writes it to disk, never puts it on a command line, and scrubs every Claude
credential of the operator's environment from every file of /logs/agent after
the run.

Task skills (Harbor `skills_dir`, `capabilities.skills`): their name,
description and SKILL.md path are listed in the instruction, as Codex lists
them in its context; the model reads a SKILL.md with Python before using it.
The list sent is kept in /logs/agent/skills.txt.

`--ak review=always` (or `on_failure`, `manual`), with `--ak flags=…,runtime.verify=on`,
pre-registers escape's review trigger (`--review-config`, a file written at install): the
H3 review arm of bench/decisive, Codex only: with `--ak engine=claude` it is refused at
construction (gap G4, no Claude Agent SDK bridge in the container). The reviewer's read-only kernel is the one child
confined in the container (Landlock without namespaces), or the review is refused. The
metadata says what ran (`reviewTrigger`, `verifications`, `reviews`), and the reviewer's
spending is in the collected cost.

Task MCP servers (`capabilities.mcp_servers`): each one is passed as
`--mcp name=sse:URL` or `--mcp name=http:URL`. escape's harness connects to
it and the model calls its tools from the kernel (`escape.mcp(...)`), each
call checked and journaled. A stdio server is refused (it would run outside
escape's sandbox), and so is an https URL (no TLS in escape's MCP client).
"""

import json
import os
import re
import shlex
import sqlite3
from pathlib import Path, PurePosixPath

from harbor.agents.capabilities import AgentCapabilities
from harbor.agents.installed.base import BaseInstalledAgent, with_prompt_template
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext

REMOTE = PurePosixPath("/installed-agent/escape")
HARNESS = REMOTE / "escape-harness"
CODEX = REMOTE / "codex"
# Codex looks for its code-mode host next to its own binary.
CODE_MODE_HOST = REMOTE / "codex-code-mode-host"
DATA = REMOTE / "data"
CODEX_HOME = REMOTE / "codex-home"
LOGS = PurePosixPath("/logs/agent")
ENGINES = {"codex": "escape", "claude": "claude@escape"}
# Harbor's claude-code agent reads the same variable (ModelConnectionSpec, api_key_destination).
API_KEY_ENV = "ANTHROPIC_API_KEY"
# The operator's `claude setup-token` token: bench binary only (`--claude-oauth-token-env`).
OAUTH_ENV = "CLAUDE_CODE_OAUTH_TOKEN"
OAUTH_PREFIX = "sk-ant-oat"
# Harbor's switch for its claude-code agent (claude_code.py, `_should_force_oauth`).
FORCE_OAUTH_ENV = "CLAUDE_FORCE_OAUTH"
CLAUDE_AUTHS = ("api-key", "oauth")
# escape's review policy for H3 (bench/decisive/README.md, G2): one trigger, the rest default.
REVIEW_TRIGGERS = ("always", "on_failure", "manual")
REVIEW_CONFIG = REMOTE / "review.json"
# YAML block scalars: the value is on the indented lines that follow.
BLOCK_SCALARS = {">", "|", ">-", "|-", ">+", "|+"}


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
    """The run's environment for claude@escape: the API key under its own name, as the
    operator's environment (or Harbor's `--ae`) gives it. Refuses an OAuth token."""
    if not re.fullmatch(r"[A-Z][A-Z0-9_]*", name or "") or name == OAUTH_ENV:
        raise RuntimeError(f"escape agent: api_key_env must name an API key variable, not {name!r}")
    value = (get_env(name) or "").strip()
    if not value:
        raise RuntimeError(
            f"escape agent: {name} is not set in the operator's environment "
            "(an Anthropic API key, as for Harbor's claude-code agent)"
        )
    if value.startswith(OAUTH_PREFIX):
        raise RuntimeError(
            f"escape agent: {name} holds a Claude OAuth token, refused as an API key; "
            f"export it as {OAUTH_ENV} and run with claude_auth=oauth"
        )
    return {name: value}


def oauth_token_env(get_env) -> dict[str, str]:
    """The run's environment for claude@escape on the operator's subscription: the token
    of `claude setup-token` under its own name. Refuses anything else."""
    value = (get_env(OAUTH_ENV) or "").strip()
    if not value:
        raise RuntimeError(
            f"escape agent: {OAUTH_ENV} is not set in the operator's environment "
            "(run `claude setup-token` yourself and export its token, as for Harbor's claude-code agent)"
        )
    if not value.startswith(OAUTH_PREFIX):
        raise RuntimeError(
            f"escape agent: {OAUTH_ENV} does not hold a `claude setup-token` token ({OAUTH_PREFIX}…)"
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
    raise RuntimeError(f"escape agent: {FORCE_OAUTH_ENV} must be true or false")


def claude_auth_kind(requested: str | None, key_env: str, get_env) -> str:
    """The one credential kind claude@escape runs on, decided before anything starts:
    `requested` (`--ak claude_auth`), else `CLAUDE_FORCE_OAUTH` as Harbor reads it, else the
    one credential that is set. Never a silent pick: both set without a choice is refused."""
    force = force_oauth(get_env)
    if requested is not None:
        if requested not in CLAUDE_AUTHS:
            raise RuntimeError(f"escape agent: claude_auth must be one of {list(CLAUDE_AUTHS)}, not {requested!r}")
        if (requested == "api-key" and force) or (requested == "oauth" and force is False):
            raise RuntimeError(f"escape agent: claude_auth={requested} contradicts {FORCE_OAUTH_ENV}")
        return requested
    if force is not None:
        return "oauth" if force else "api-key"
    has_key = bool((get_env(key_env) or "").strip())
    has_token = bool((get_env(OAUTH_ENV) or "").strip())
    if has_key and has_token:
        raise RuntimeError(
            f"escape agent: both {key_env} and {OAUTH_ENV} are set; choose with "
            f"--ak claude_auth=api-key|oauth or {FORCE_OAUTH_ENV}"
        )
    if has_token:
        return "oauth"
    if has_key:
        return "api-key"
    raise RuntimeError(
        f"escape agent: no Claude credential: export {key_env} (API key) or {OAUTH_ENV} "
        "(`claude setup-token`, run by the operator)"
    )


def claude_secrets(key_env: str, get_env) -> list[str]:
    """Every Claude credential value of the operator's environment, used or not: what the
    logs are scrubbed of."""
    names = dict.fromkeys((key_env, API_KEY_ENV, OAUTH_ENV))
    return [v for v in ((get_env(n) or "").strip() for n in names) if v]


def harness_args(
    engine: str,
    instruction: str,
    *,
    model: str,
    effort: str | None,
    flags: list[str],
    turn_timeout: int,
    cell_timeout: int,
    max_tool_calls: int,
    mcp: list[str],
    key_env: str = API_KEY_ENV,
    auth: str = "api-key",
    review: str | None = None,
) -> list[str]:
    """`escape-harness run` in the task directory (`$dir`), for one engine."""
    if engine not in ENGINES:
        raise RuntimeError(f"escape agent: engine must be one of {sorted(ENGINES)}, not {engine!r}")
    args = [str(HARNESS), "run", "$dir", instruction, "--in-place", "--yes", "--grant", "task",
            "--engine", ENGINES[engine], "--data", str(DATA)]
    if engine == "codex":
        args += ["--codex-home", str(CODEX_HOME), "--credentials", "file"]
    args += ["--turn-timeout", str(turn_timeout), "--cell-timeout", str(cell_timeout),
             "--max-tool-calls", str(max_tool_calls)]
    if engine == "codex":
        if model:
            args += ["--model", model]
        if effort:
            args += ["--effort", effort]
    else:
        # The variable's name only: escape-harness reads its value from the environment.
        if auth == "oauth":
            args += ["--claude-oauth-token-env", OAUTH_ENV]
        elif auth == "api-key":
            args += ["--claude-api-key-env", key_env]
        else:
            raise RuntimeError(f"escape agent: claude_auth must be one of {list(CLAUDE_AUTHS)}, not {auth!r}")
        if model:
            args += ["--claude-model", model]
        if effort:
            args += ["--claude-effort", effort]
    for flag in flags:
        args += ["--flag", flag]
    if review:
        args += ["--review-config", str(REVIEW_CONFIG)]
    return args + mcp


def review_config(trigger: str, flags: list[str]) -> str:
    """The `--review-config` file: the trigger alone (reviewer `inherit`, default limits).
    Refused without `runtime.verify=on`, which escape-harness requires for it."""
    if trigger not in REVIEW_TRIGGERS:
        raise ValueError(f"escape agent: review must be one of {REVIEW_TRIGGERS}, not {trigger!r}")
    if "runtime.verify=on" not in flags:
        raise ValueError("escape agent: review needs --ak flags=…,runtime.verify=on")
    return json.dumps({"trigger": trigger})


def review_record(db: sqlite3.Connection) -> dict:
    """What the journal proves of the review loop: the trigger configured last
    (`verification.configured`), the candidates verified (`verification.started`) and the
    reviewer sessions started (`runtime.auxiliary_started` with role `review`). A refused
    reviewer never journals `runtime.auxiliary_started`."""
    configured = [json.loads(r[0]) for r in db.execute(
        "SELECT payload FROM events WHERE kind = 'verification.configured' ORDER BY seq")]
    started = [json.loads(r[0]) for r in db.execute(
        "SELECT payload FROM events WHERE kind = 'runtime.auxiliary_started' ORDER BY seq")]
    verifications = db.execute("SELECT COUNT(*) FROM events WHERE kind = 'verification.started'").fetchone()[0]
    return {
        "reviewTrigger": configured[-1].get("trigger") if configured else None,
        "verifications": verifications,
        "reviews": sum(1 for p in started if p.get("role") == "review"),
    }


def auxiliary_codex_requests(db: sqlite3.Connection) -> list[dict]:
    """`last` of every Codex request of an auxiliary session (reviewer, compaction summary):
    journaled nested in `runtime.auxiliary_event`, never as `engine.codex.usage`
    (crates/escape-core/src/harness/runtime/auxiliary.rs)."""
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
    """What claude@escape spent, from the journal's `budget.usage` (escape's own count,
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


class EscapeAgent(BaseInstalledAgent):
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
        **kwargs,
    ):
        super().__init__(*args, **kwargs)
        if engine not in ENGINES:
            raise ValueError(f"escape agent: engine must be one of {sorted(ENGINES)}, not {engine!r}")
        if claude_auth not in (None, "", *CLAUDE_AUTHS):
            raise ValueError(f"escape agent: claude_auth must be one of {list(CLAUDE_AUTHS)}, not {claude_auth!r}")
        self.engine = engine
        self.claude_version = claude_version or None
        self.api_key_env = api_key_env
        self.claude_auth = claude_auth or None
        default = Path(__file__).resolve().parents[1] / "poc-testing-tmp" / "tbench" / "bin"
        self.bin_dir = Path(bin_dir).expanduser().resolve() if bin_dir else default
        self.cell_timeout = int(cell_timeout)
        self.max_tool_calls = int(max_tool_calls)
        self.turn_timeout = int(turn_timeout)
        self.flags = [f for f in flags.split(",") if f]
        if engine == "claude" and not any(f.split("=")[0] == "claude.sdk" for f in self.flags):
            # The Agent SDK bridge, Claude's default transport since 12/11/2026, is not installed
            # in the task container (gap G4): unless the flags name the transport, Claude runs
            # through `claude -p` here, as it did when this arm was measured.
            self.flags.append("claude.sdk=off")
        self.effort = effort
        # Checked now: a misconfigured review arm fails before any container starts.
        self.review = review or None
        if self.review and engine == "claude":
            # Gap G4 (bench/decisive/README.md): the Claude review loop needs claude.sdk=on and
            # the Agent SDK bridge, which this agent does not install in the task container; the
            # arm could only fail at run time, trial after trial.
            raise ValueError(
                "escape agent: review with engine=claude needs the Claude Agent SDK bridge in the "
                "container, which this agent does not install (gap G4); run it on macOS instead"
            )
        self._review_config = review_config(self.review, self.flags) if self.review else None

    @staticmethod
    def name() -> str:
        return "escape"

    def version(self) -> str | None:
        return "harness"

    def _binary(self, name: str) -> Path:
        path = self.bin_dir / name
        if not path.is_file():
            raise RuntimeError(f"escape agent: {path} is missing (see the module docstring)")
        return path

    def _auth_json(self) -> Path:
        path = Path(os.environ.get("CODEX_AUTH_JSON_PATH", "~/.codex/auth.json")).expanduser()
        if not path.is_file():
            raise RuntimeError(
                "escape agent: no ChatGPT login, set CODEX_AUTH_JSON_PATH to a Codex auth.json"
            )
        return path

    async def install(self, environment: BaseEnvironment) -> None:
        # ripgrep: Harbor's codex agent installs it in every task container, and the
        # model reaches for `rg`; both sides get the same image tools.
        await self.ensure_system_dependencies(environment, ("git", "ca_certificates", "ripgrep"))
        # The kernel runs on the image's Python when there is one (the task's
        # packages are installed there); escape's kernel needs 3.9 or later.
        check = await environment.exec(
            command="python3 -c 'import sys; sys.exit(sys.version_info < (3, 9))'",
            user="root",
        )
        if check.return_code != 0:
            manager = await self._get_system_package_manager(environment)
            install = {
                "apt-get": "apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq python3",
                "dnf": "dnf install -y -q python3",
                "yum": "yum install -y -q python3",
                "apk": "apk add --no-cache python3",
            }.get(manager)
            if install is None:
                raise RuntimeError("escape agent: no Python 3.9+ and no known package manager")
            await self.exec_as_root(environment, command=install)
        await self.exec_as_root(environment, command=f"mkdir -p {REMOTE}")
        await environment.upload_file(self._binary("escape-harness"), str(HARNESS))
        if self.engine == "codex":
            await environment.upload_file(self._binary("codex-x86_64-unknown-linux-musl"), str(CODEX))
            await environment.upload_file(
                self._binary("codex-code-mode-host-x86_64-unknown-linux-musl"), str(CODE_MODE_HOST)
            )
        # The image may run as another user (USER agent): it owns escape's data.
        result = await self.exec_as_agent(environment, command='printf "\nESCAPE_ID %s %s\n" "$(id -u)" "$(id -g)"')
        identity = re.search(r"^ESCAPE_ID ([0-9]+) ([0-9]+)$", result.stdout or "", re.MULTILINE)
        if identity is None:
            raise RuntimeError("escape agent: could not resolve the agent uid/gid")
        owner = ":".join(identity.groups())
        binaries = f"{HARNESS} {CODEX} {CODE_MODE_HOST}" if self.engine == "codex" else str(HARNESS)
        await self.exec_as_root(
            environment,
            command=f"chmod 755 {binaries} && mkdir -p {DATA} {CODEX_HOME} "
            f"&& chown -R {owner} {DATA} {CODEX_HOME} && chmod 700 {DATA} {CODEX_HOME}",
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

    async def _install_claude(self, environment: BaseEnvironment) -> None:
        """For the agent user, as Harbor's claude-code agent does; the version must be
        the one asked, the same program as the native arm's."""
        await self.ensure_system_dependencies(environment, ("curl", "bash", "nodejs", "npm", "procps"))
        result = await self.exec_as_agent(environment, command=claude_install_command(self.claude_version))
        installed = claude_version_of(result.stdout or "")
        if self.claude_version and installed != self.claude_version:
            raise RuntimeError(
                f"escape agent: Claude Code {installed or '?'} installed, {self.claude_version} asked"
            )
        self._claude_version = installed

    @with_prompt_template
    async def run(
        self, instruction: str, environment: BaseEnvironment, context: AgentContext
    ) -> None:
        if self.engine == "claude":
            await self._run_claude(instruction, environment)
            return
        auth = CODEX_HOME / "auth.json"
        await environment.upload_file(self._auth_json(), str(auth))
        owner = getattr(self, "_owner", "0:0")
        await self.exec_as_root(environment, command=f"chown {owner} {auth} && chmod 600 {auth}")
        skills_note = await self._skills_note(environment)
        instruction += skills_note
        command = shell_command(self._args(instruction))
        # escape keeps the task's repository in its data directory (`run --in-place`):
        # nothing git-related is written in the task directory, which may be read-only.
        script = f"""
dir="$PWD"
mkdir -p {LOGS}
printf '%s\\n' {shlex.quote(skills_note.strip())} > {LOGS}/skills.txt
ESCAPE_SANDBOX=container ESCAPE_CODEX={CODEX} {command} > {LOGS}/escape.txt 2>&1
echo "$?" > {LOGS}/exit-code.txt
cp {DATA}/journal.sqlite3* {LOGS}/ 2>/dev/null
rm -f {auth}
exit 0
"""
        try:
            await self.exec_as_agent(environment, command=script)
        finally:
            await self.exec_as_root(environment, command=f"rm -f {auth}")

    def _args(self, instruction: str) -> list[str]:
        return harness_args(
            self.engine, instruction,
            model=(self.model_name or "").split("/", 1)[-1],
            effort=self.effort, flags=self.flags, turn_timeout=self.turn_timeout,
            cell_timeout=self.cell_timeout, max_tool_calls=self.max_tool_calls,
            mcp=self._mcp_args(), key_env=self.api_key_env, review=self.review,
            auth=getattr(self, "_claude_auth", "api-key"),
        )

    async def _run_claude(self, instruction: str, environment: BaseEnvironment) -> None:
        """claude@escape: the key or the token travels in the run's environment only
        (Harbor's per-exec env, as for its claude-code agent), never in a file or on a
        command line."""
        # Scrubbed whatever happens next, even when the credential is refused below.
        self._secrets = claude_secrets(self.api_key_env, self._get_env)
        kind = claude_auth_kind(self.claude_auth, self.api_key_env, self._get_env)
        env = oauth_token_env(self._get_env) if kind == "oauth" else api_key_env(self.api_key_env, self._get_env)
        self._claude_auth = kind
        skills_note = await self._skills_note(environment)
        instruction += skills_note
        command = shell_command(self._args(instruction))
        script = f"""
dir="$PWD"
mkdir -p {LOGS}
printf '%s\\n' {shlex.quote(skills_note.strip())} > {LOGS}/skills.txt
export PATH="$HOME/.local/bin:$PATH"
ESCAPE_SANDBOX=container ESCAPE_CLAUDE="$(command -v claude)" {command} > {LOGS}/escape.txt 2>&1
echo "$?" > {LOGS}/exit-code.txt
cp {DATA}/journal.sqlite3* {LOGS}/ 2>/dev/null
exit 0
"""
        await self.exec_as_agent(environment, command=script, env=env)

    def _mcp_args(self) -> list[str]:
        """`--mcp` options for the task's MCP servers; refuses what escape cannot reach."""
        args = []
        for server in self.mcp_servers or []:
            transport = {"sse": "sse", "streamable-http": "http"}.get(server.transport)
            if transport is None or not (server.url or "").startswith("http://"):
                raise RuntimeError(
                    f"escape agent: MCP server {server.name!r} ({server.transport} {server.url or server.command}) "
                    "is not supported: escape reaches http:// SSE or streamable-HTTP servers only"
                )
            if server.headers:
                raise RuntimeError(f"escape agent: MCP server {server.name!r} needs HTTP headers, not supported")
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

    def populate_context_post_run(self, context: AgentContext) -> None:
        """Codex reports the thread total after every request (the last one
        counts) and that request alone (`last`, priced one by one); claude@escape is
        read from escape's own `budget.usage`. Claude credentials are scrubbed first."""
        scrubbed = scrub(Path(self.logs_dir), getattr(self, "_secrets", []))
        journal = self.logs_dir / "journal.sqlite3"
        if not journal.is_file():
            return
        exit_file = self.logs_dir / "exit-code.txt"
        with sqlite3.connect(f"file:{journal}?mode=ro", uri=True) as db:
            cells = db.execute("SELECT COUNT(*) FROM events WHERE kind = 'kernel.result'").fetchone()[0]
            metadata = {
                "engine": ENGINES[self.engine],
                "harnessExitCode": exit_file.read_text().strip() if exit_file.is_file() else None,
                "cells": cells,
                "skills": getattr(self, "_skills", []),
            }
            # The proof bench/decisive reads that a review arm reviewed (README, G2).
            metadata.update(review_record(db))
            if self.engine == "claude":
                usage = claude_usage(db)
                # The credential's kind only (api-key or oauth): with oauth the cost is an API equivalent.
                metadata.update(usageEvents=usage["usageEvents"], scrubbedFiles=len(scrubbed),
                                claudeCodeVersion=getattr(self, "_claude_version", None),
                                claudeAuth=getattr(self, "_claude_auth", None))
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
        if usages:
            total = usages[-1].get("total", {})
            context.n_input_tokens = total.get("inputTokens")
            context.n_cache_tokens = total.get("cachedInputTokens")
            context.n_output_tokens = total.get("outputTokens")
            metadata["reasoningOutputTokens"] = total.get("reasoningOutputTokens")
            costs = [self._request_cost(u.get("last", {})) for u in usages]
            if all(c is not None for c in costs):
                context.cost_usd = sum(costs)
        if auxiliary:
            for field, key in (("n_input_tokens", "inputTokens"), ("n_cache_tokens", "cachedInputTokens"),
                               ("n_output_tokens", "outputTokens")):
                spent = sum(last.get(key) or 0 for last in auxiliary)
                setattr(context, field, (getattr(context, field, None) or 0) + spent)
            costs = [self._request_cost(last) for last in auxiliary]
            main = getattr(context, "cost_usd", None) if usages else 0.0
            # One unpriced request leaves the attempt unpriced, never priced in part.
            context.cost_usd = main + sum(costs) if main is not None and all(c is not None for c in costs) else None
        context.metadata = metadata
