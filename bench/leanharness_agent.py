"""Harbor agent: leanharness on a Terminal-Bench task, run on the host (PRD 05).

    CLAUDE_CODE_OAUTH_TOKEN=... PYTHONPATH=bench harbor run -d terminal-bench/terminal-bench@4.1.0 \\
        -a leanharness_agent:LeanharnessAgent -m anthropic/claude-opus-5-5 \\
        --ak bin_dir=<dir holding the leanharness binary> --ak max_tool_calls=300

An external agent: leanharness runs on the host with its default backend (`claude -p` on the
operator's Claude subscription) and `--sandbox docker:<task container>`, so only its bash
commands enter the container, through `docker exec`. The container never gets the token, the
binary, Claude Code or a relay. The token (`claude setup-token`) is read from this process's
environment and handed to leanharness alone, which passes it to `claude` alone; without it,
`claude` uses the host's login. The task's instruction goes in a file (never on a command
line, where a model's `pkill -f` would match it); the journal is written straight to the
trial's logs directory, which Harbor keeps as the trial's `agent/` directory.

The container is found by its hostname (Docker's default: the short container id), checked
with `docker inspect` on the host; the working directory is the container's, as Harbor's exec
starts it.
"""

import asyncio
import os
import tempfile
from pathlib import Path

from harbor.agents.base import BaseAgent
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext

import bench_results as results

TOKEN_ENV = "CLAUDE_CODE_OAUTH_TOKEN"
# What leanharness gets from this process: enough to find `claude` and `docker`, plus the token.
HOST_ENV = ("PATH", "HOME", "LANG", "TERM", "TMPDIR", "DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG",
            "LEANHARNESS_CLAUDE")
# The container must run leanharness's commands (bash, timeout) and its context reads (realpath).
NEEDED = "command -v bash && command -v timeout && command -v realpath"


def launch_args(*, binary: Path, task_file: Path, journal: Path, model: str, max_tool_calls: int,
                cache: bool, skills_dir: str | None, container: str, workdir: str) -> list[str]:
    """`--max-turns` is one more than the tool calls: a request without a tool call ends the
    run, so the tool-call limit, the one termorcharness applies, always binds first."""
    args = [str(binary), "run", "--backend", "claude", "--task-file", str(task_file),
            "--journal", str(journal), "--model", model,
            "--max-tool-calls", str(max_tool_calls), "--max-turns", str(max_tool_calls + 1),
            "--sandbox", f"docker:{container}", "--workdir", workdir]
    if not cache:
        args.append("--no-cache")
    if skills_dir:
        args += ["--skills-dir", skills_dir]
    return args


async def host(*args: str) -> tuple[int, str]:
    proc = await asyncio.create_subprocess_exec(*args, stdout=asyncio.subprocess.PIPE,
                                                stderr=asyncio.subprocess.STDOUT,
                                                stdin=asyncio.subprocess.DEVNULL)
    out, _ = await proc.communicate()
    return proc.returncode, out.decode(errors="replace").strip()


class LeanharnessAgent(BaseAgent):
    def __init__(self, *args, bin_dir: str | None = None, max_tool_calls: int | str = 300,
                 cache: str = "on", **kwargs):
        super().__init__(*args, **kwargs)
        if cache not in ("on", "off"):
            raise ValueError(f"leanharness agent: cache takes on or off, not {cache!r}")
        if not bin_dir:
            raise ValueError("leanharness agent: --ak bin_dir=<dir with the leanharness binary> is required")
        self.bin_dir = Path(bin_dir).expanduser().resolve()
        self.max_tool_calls = int(max_tool_calls)
        self.cache = cache == "on"

    @staticmethod
    def name() -> str:
        return "leanharness"

    def version(self) -> str | None:
        return "harness"

    async def setup(self, environment: BaseEnvironment) -> None:
        binary = self.bin_dir / "leanharness"
        if not binary.is_file():
            raise RuntimeError(f"leanharness agent: {binary} is missing (see bench/README.md)")
        tools = await environment.exec(command=NEEDED)
        if tools.return_code != 0:
            raise RuntimeError("leanharness agent: the task image lacks bash, timeout or realpath")
        found = await environment.exec(command="cat /etc/hostname && pwd")
        lines = (found.stdout or "").split()
        if found.return_code != 0 or len(lines) != 2:
            raise RuntimeError("leanharness agent: cannot read the container's hostname and directory")
        code, container = await host("docker", "inspect", "--format", "{{.Id}}", lines[0])
        if code != 0 or len(container) != 64:
            raise RuntimeError(f"leanharness agent: no container found for hostname {lines[0]}")
        self.container, self.workdir = container, lines[1]

    async def run(self, instruction: str, environment: BaseEnvironment, context: AgentContext) -> None:
        logs = Path(self.logs_dir)
        logs.mkdir(parents=True, exist_ok=True)
        env = {k: os.environ[k] for k in HOST_ENV if k in os.environ}
        if os.environ.get(TOKEN_ENV):
            env[TOKEN_ENV] = os.environ[TOKEN_ENV]
        with tempfile.TemporaryDirectory() as tmp:
            task = Path(tmp) / "task.md"
            task.write_text(instruction, encoding="utf-8")
            args = launch_args(
                binary=self.bin_dir / "leanharness", task_file=task, journal=logs / results.LEAN_JOURNAL,
                model=(self.model_name or "").split("/", 1)[-1], max_tool_calls=self.max_tool_calls,
                cache=self.cache, skills_dir=getattr(self, "skills_dir", None),
                container=self.container, workdir=self.workdir,
            )
            with open(logs / "leanharness.txt", "wb") as out:
                proc = await asyncio.create_subprocess_exec(*args, env=env, stdin=asyncio.subprocess.DEVNULL,
                                                            stdout=out, stderr=out)
                try:
                    code = await proc.wait()
                except asyncio.CancelledError:
                    # Harbor's time limit: leanharness (and its `claude`) stop with the trial.
                    proc.kill()
                    await proc.wait()
                    raise
        # A tool-call limit (3) or an error (1) is a finished trial: the verifier judges, the
        # journal says how leanharness stopped.
        self._exit = "zero" if code == 0 else "non-zero"

    def populate_context_post_run(self, context: AgentContext) -> None:
        """Tokens as Harbor counts them (input with the cache, cache read, output) and the cost
        at termorcharness's prices; the common-format details are read by bench/bench_results.py."""
        journal = Path(self.logs_dir) / results.LEAN_JOURNAL
        metadata = {"harnessExit": getattr(self, "_exit", None)}
        if journal.is_file():
            totals = results.lean_totals(results.read_jsonl(journal))
            context.n_input_tokens = totals["input_tokens"] + totals["cache_read_tokens"] + totals["cache_write_tokens"]
            context.n_cache_tokens = totals["cache_read_tokens"]
            context.n_output_tokens = totals["output_tokens"]
            context.cost_usd = results.cost_usd(
                self.model_name, totals["input_tokens"], totals["cache_read_tokens"],
                totals["cache_write_tokens"], totals["output_tokens"],
            )
            metadata.update(turns=totals["turns"], toolErrors=totals["tool_errors"], stop=totals["stop"])
        context.metadata = metadata
