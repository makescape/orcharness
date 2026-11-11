"""Harbor agent: escape's harness and kernel inside a Terminal-Bench task.

The task container is the sandbox (ESCAPE_SANDBOX=container) and the harness
works in the task directory itself (`run --in-place`), so the verifier sees
what the agent changed. The model only acts through `run_code` cells.

    PYTHONPATH=harness/tbench harbor run -d terminal-bench/terminal-bench@4.0.0 \\
        -a escape_agent:EscapeAgent -m openai/gpt-6.1-sol \\
        --ak bin_dir=poc-testing-tmp/tbench/bin

`bin_dir` holds the Linux x86_64 `escape-harness`, built with the bench-only
feature that has the container mode (the default build refuses it):

    CARGO_TARGET_DIR=target/linux cargo zigbuild --release \\
        --target x86_64-unknown-linux-musl --features tbench

and the Codex release
pinned by escape (`codex-x86_64-unknown-linux-musl` and
`codex-code-mode-host-x86_64-unknown-linux-musl`). The ChatGPT login is a
copy of an `auth.json` (CODEX_AUTH_JSON_PATH, default ~/.codex/auth.json),
uploaded with mode 600 and deleted after the run; it is never logged. This
copy is a bench-only exception (see harness/BENCH.md).

Task skills (Harbor `skills_dir`, `capabilities.skills`): their name,
description and SKILL.md path are listed in the instruction, as Codex lists
them in its context; the model reads a SKILL.md with Python before using it.
The list sent is kept in /logs/agent/skills.txt.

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
        **kwargs,
    ):
        super().__init__(*args, **kwargs)
        default = Path(__file__).resolve().parents[2] / "poc-testing-tmp" / "tbench" / "bin"
        self.bin_dir = Path(bin_dir).expanduser().resolve() if bin_dir else default
        self.cell_timeout = int(cell_timeout)
        self.max_tool_calls = int(max_tool_calls)
        self.turn_timeout = int(turn_timeout)
        self.flags = [f for f in flags.split(",") if f]
        self.effort = effort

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
        await self.exec_as_root(
            environment,
            command=f"chmod 755 {HARNESS} {CODEX} {CODE_MODE_HOST} && mkdir -p {DATA} {CODEX_HOME} "
            f"&& chown -R {owner} {DATA} {CODEX_HOME} && chmod 700 {DATA} {CODEX_HOME}",
        )
        self._owner = owner

    @with_prompt_template
    async def run(
        self, instruction: str, environment: BaseEnvironment, context: AgentContext
    ) -> None:
        auth = CODEX_HOME / "auth.json"
        await environment.upload_file(self._auth_json(), str(auth))
        owner = getattr(self, "_owner", "0:0")
        await self.exec_as_root(environment, command=f"chown {owner} {auth} && chmod 600 {auth}")
        skills_note = await self._skills_note(environment)
        instruction += skills_note
        model = (self.model_name or "").split("/", 1)[-1]
        args = [
            str(HARNESS), "run", "$dir", instruction, "--in-place", "--yes", "--grant", "task",
            "--engine", "escape", "--data", str(DATA), "--codex-home", str(CODEX_HOME),
            "--credentials", "file", "--turn-timeout", str(self.turn_timeout),
            "--cell-timeout", str(self.cell_timeout), "--max-tool-calls", str(self.max_tool_calls),
        ]
        if model:
            args += ["--model", model]
        if self.effort:
            args += ["--effort", self.effort]
        for flag in self.flags:
            args += ["--flag", flag]
        args += self._mcp_args()
        command = " ".join('"$dir"' if a == "$dir" else shlex.quote(a) for a in args)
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
        counts) and that request alone (`last`, priced one by one)."""
        journal = self.logs_dir / "journal.sqlite3"
        if not journal.is_file():
            return
        with sqlite3.connect(f"file:{journal}?mode=ro", uri=True) as db:
            usages = [
                json.loads(row[0]).get("tokenUsage", {})
                for row in db.execute(
                    "SELECT payload FROM events WHERE kind = 'engine.codex.usage' ORDER BY seq"
                )
            ]
            cells = db.execute("SELECT COUNT(*) FROM events WHERE kind = 'kernel.result'").fetchone()[0]
        exit_file = self.logs_dir / "exit-code.txt"
        metadata = {
            "harnessExitCode": exit_file.read_text().strip() if exit_file.is_file() else None,
            "cells": cells,
            "requests": len(usages),
            "skills": getattr(self, "_skills", []),
        }
        if usages:
            total = usages[-1].get("total", {})
            context.n_input_tokens = total.get("inputTokens")
            context.n_cache_tokens = total.get("cachedInputTokens")
            context.n_output_tokens = total.get("outputTokens")
            metadata["reasoningOutputTokens"] = total.get("reasoningOutputTokens")
            costs = [self._request_cost(u.get("last", {})) for u in usages]
            if all(c is not None for c in costs):
                context.cost_usd = sum(costs)
        context.metadata = metadata
