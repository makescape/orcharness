"""Harbor agent: orcharness-bash on a Terminal-Bench task, run on the host (PRD 05).

    ORCHARNESS_BASH_TOKEN_FILE=<0600 file holding the token> PYTHONPATH=bench harbor run -d terminal-bench/terminal-bench@4.1.0 \\
        -a orcharness_bash_agent:OrcharnessBashAgent -m anthropic/claude-opus-5-5 \\
        --ak bin_dir=<dir holding the orcharness-bash binary> --ak max_tool_calls=300

An external agent: orcharness-bash runs on the host with its default backend (`claude -p` on the
operator's Claude subscription) and `--sandbox docker:<task container>`, so only its bash
commands enter the container, through `docker exec`. The container never gets the token, the
binary, Claude Code or a relay. The token (`claude setup-token`) is read from the file named
by ORCHARNESS_BASH_TOKEN_FILE and handed to orcharness-bash alone, which passes it to `claude` alone;
without it, `claude` uses the host's login. The token itself must not be in Harbor's
environment, which Harbor hands to `docker compose` (a task's compose file could interpolate
it into the container), nor in the agent's `--ae` (applied to the container's commands), nor an
API key: this agent refuses to be built if one is, before Harbor starts the trial's environment. The task's instruction goes in a
file (never on a command line, where a model's `pkill -f` would match it); the journal is
written straight to the trial's logs directory, which Harbor keeps as the trial's `agent/`
directory. That directory is mounted in the container: orcharness-bash.txt is created there
exclusively, never through a link the task left (the journal likewise, by orcharness-bash).

The container is the `main` service of the trial's Compose project (Harbor's session id),
listed by its labels, then proved: a random file written through Harbor's exec must be read
back through `docker exec` in that container. Commands run as the user and in the directory
of Harbor's exec (the task's `agent.user`). When Harbor cancels the trial (time limit),
orcharness-bash and its `claude` are killed, then every process of its commands in the container
(those carrying ORCHARNESS_BASH_EXEC=1, see src/sandbox.rs), background ones included, before the
cancellation goes on. At a normal end, the services the model left running stay up for the
verifier, as orcharness-kernel leaves its own (a task may ask for a server the verifier queries).

Image tools: the same as the pinned TermorcharnessAgent.install() gets (git, CA certificates,
ripgrep), installed as root when missing, so a search with `rg` works on both arms alike.
"""

import asyncio
import os
import secrets
import signal
import tempfile
from pathlib import Path

from harbor.agents.base import BaseAgent
from harbor.agents.capabilities import AgentCapabilities
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext

import bench_results as results

TOKEN_ENV = "CLAUDE_CODE_OAUTH_TOKEN"
TOKEN_FILE_ENV = "ORCHARNESS_BASH_TOKEN_FILE"
# Credentials no Harbor agent of the bench may hold: Harbor hands its environment to Docker Compose
# and applies an agent's `--ae` (`extra_env`) to the container's commands.
SECRET_ENV = (TOKEN_ENV, "ANTHROPIC_API_KEY")
# Harbor's main service in a task's compose file.
SERVICE = "main"
# Kills, in the container, every process that carries ORCHARNESS_BASH_EXEC=1 in its environment:
# the commands orcharness-bash's `docker exec` started, and whatever they left in the background
# (a service started by a command already over, in another group or session), which inherit
# the variable. The container is the trial's own (proved in `setup`), so the marker names the
# trial's processes. Passes until none is left: a process may fork while the loop runs. Run as
# the agent's identity: /proc/<pid>/environ of its own processes is readable without
# CAP_SYS_PTRACE, which root lacks in a standard container for another user's. One of its own
# processes left unreadable is counted (`unreadable`): the stop is then not proven. Not found:
# a process that cleared its environment or changed identity (sudo). Bash builtins only.
STOP_COMMANDS = r"""n=0 me=$(id -u)
for pass in 1 2 3 4 5; do
  found= unreadable=0
  for p in /proc/[0-9]*; do
    [ "${p#/proc/}" != $$ ] || continue
    hit=
    if { exec 3< "$p/environ"; } 2>/dev/null; then
      while IFS= read -r -d '' e <&3; do [ "$e" = ORCHARNESS_BASH_EXEC=1 ] && hit=1; done 2>/dev/null
      exec 3<&-
    else
      uid=
      { while read -r key uid _; do [ "$key" = Uid: ] && break; done < "$p/status"; } 2>/dev/null
      [ "$uid" = "$me" ] && unreadable=$((unreadable + 1))
    fi
    [ -n "$hit" ] && kill -KILL "${p#/proc/}" 2>/dev/null && n=$((n + 1)) found=1
  done
  [ -n "$found" ] || break
done
echo "stopped $n unreadable $unreadable"
"""
# What orcharness-bash gets from this process: enough to find `claude` and `docker`, plus the token.
HOST_ENV = ("PATH", "HOME", "LANG", "TERM", "TMPDIR", "DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG",
            "ORCHARNESS_BASH_CLAUDE")
# The container must run orcharness-bash's commands (bash, timeout) and its context reads (realpath).
NEEDED = "command -v bash && command -v timeout && command -v realpath"
# What the pinned TermorcharnessAgent.install() asks Harbor for (git, ca_certificates, ripgrep),
# installed only when missing, with the image's package manager; run as root.
TOOLS = r"""missing=
command -v git >/dev/null || missing="$missing git"
command -v rg >/dev/null || missing="$missing ripgrep"
for f in /etc/ssl/certs/ca-certificates.crt /etc/pki/tls/certs/ca-bundle.crt /etc/ssl/cert.pem; do
  [ -e "$f" ] && break
done
[ -e "$f" ] || missing="$missing ca-certificates"
[ -n "$missing" ] || exit 0
if command -v apt-get >/dev/null; then
  apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq $missing
elif command -v apk >/dev/null; then apk add --no-cache $missing
elif command -v dnf >/dev/null; then dnf install -y -q $missing
elif command -v yum >/dev/null; then yum install -y -q $missing
else echo "no package manager to install:$missing"; exit 1
fi
"""


def launch_args(*, binary: Path, task_file: Path, journal: Path, model: str, max_tool_calls: int,
                cache: bool, skills_dir: str | None, container: str, workdir: str,
                user: str | None = None) -> list[str]:
    """The product's profile (the one orcharness-bash's daemon runs, checked by its test
    `the_daemon_runs_the_benchs_profile`): no request cap (orcharness-kernel has none), the
    meter on, view_media offered. The tool-call limit is the contract's common limit, the
    one orcharness-kernel applies."""
    args = [str(binary), "run", "--backend", "claude", "--task-file", str(task_file),
            "--journal", str(journal), "--model", model,
            "--max-tool-calls", str(max_tool_calls),
            "--sandbox", f"docker:{user + '@' if user else ''}{container}", "--workdir", workdir]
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


def secrets_given(extra_env: dict | None) -> list[str]:
    """Where a credential of SECRET_ENV is set: Harbor's environment or `--ae`. Names, never values."""
    sources = (("Harbor's environment", os.environ), ("--ae", extra_env or {}))
    return [f"{name} ({where})" for name in SECRET_ENV for where, env in sources if env.get(name)]


def open_exclusive(path: Path) -> int:
    """A new file, never an existing one nor a link: the directory is the container's too."""
    return os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)


class OrcharnessBashAgent(BaseAgent):
    # Tasks with an `environment.skills_dir`: orcharness-bash reads it in the container (--skills-dir).
    capabilities = AgentCapabilities(skills=True)

    def __init__(self, *args, bin_dir: str | None = None, max_tool_calls: int | str = 300,
                 cache: str = "on", **kwargs):
        # Here, not in `run`: Harbor builds the agent before it starts the trial's environment.
        if found := secrets_given(kwargs.get("extra_env")):
            raise RuntimeError(f"orcharness-bash agent: {', '.join(found)} would reach the container; pass "
                               f"the token in a file named by {TOKEN_FILE_ENV}")
        super().__init__(*args, **kwargs)
        if cache not in ("on", "off"):
            raise ValueError(f"orcharness-bash agent: cache takes on or off, not {cache!r}")
        if not bin_dir:
            raise ValueError("orcharness-bash agent: --ak bin_dir=<dir with the orcharness-bash binary> is required")
        self.bin_dir = Path(bin_dir).expanduser().resolve()
        self.max_tool_calls = int(max_tool_calls)
        self.cache = cache == "on"

    @staticmethod
    def name() -> str:
        return "orcharness-bash"

    def version(self) -> str | None:
        return "harness"

    async def setup(self, environment: BaseEnvironment) -> None:
        binary = self.bin_dir / "orcharness-bash"
        if not binary.is_file():
            raise RuntimeError(f"orcharness-bash agent: {binary} is missing (see bench/README.md)")
        tools = await environment.exec(command=NEEDED)
        if tools.return_code != 0:
            raise RuntimeError("orcharness-bash agent: the task image lacks bash, timeout or realpath")
        installed = await environment.exec(command=TOOLS, user="root")
        if installed.return_code != 0:
            raise RuntimeError(f"orcharness-bash agent: installing git, ca-certificates and ripgrep failed: "
                               f"{(installed.stdout or '')[-500:]}{(installed.stderr or '')[-500:]}")
        session = getattr(environment, "session_id", None)
        if not session:
            raise RuntimeError("orcharness-bash agent: Harbor gave no session id to find the trial's container")
        # Compose's project name for this trial, as Harbor's docker environment sets it.
        project = session.lower().replace(".", "-")
        code, listed = await host("docker", "ps", "-q", "--no-trunc",
                                  "--filter", f"label=com.docker.compose.project={project}",
                                  "--filter", f"label=com.docker.compose.service={SERVICE}")
        candidates = listed.split()
        if code != 0 or len(candidates) != 1 or len(candidates[0]) != 64:
            raise RuntimeError(f"orcharness-bash agent: not one `{SERVICE}` container in Compose project {project}")
        container = candidates[0]
        # Proof that Harbor's exec and `docker exec` reach the same container; the identity and
        # directory of Harbor's exec are the ones orcharness-bash's commands get.
        proof = f"/tmp/.orcharness-bash-{secrets.token_hex(16)}"
        found = await environment.exec(command=f"printf %s {proof} > {proof} && id -u && id -g && pwd")
        lines = (found.stdout or "").split()
        try:
            code, echoed = await host("docker", "exec", "-u", "0", container, "cat", proof)
        finally:
            await host("docker", "exec", "-u", "0", container, "rm", "-f", proof)
        if found.return_code != 0 or len(lines) != 3 or code != 0 or echoed != proof:
            raise RuntimeError(f"orcharness-bash agent: container {container[:12]} is not the trial's")
        self.container, self.user, self.workdir = container, f"{lines[0]}:{lines[1]}", lines[2]

    async def stop(self, proc: asyncio.subprocess.Process, out: int) -> None:
        """orcharness-bash and its `claude` (one process group), then its commands in the container."""
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        await proc.wait()
        code, said = await host("docker", "exec", "-u", self.user, self.container, "bash", "-c", STOP_COMMANDS)
        # A failed inspection is not "no process left": the verifier may run beside them.
        warning = "" if code == 0 and said.endswith(" unreadable 0") else \
            "; WARNING: the inspection failed, commands may still run in the container"
        os.write(out, f"\norcharness-bash agent: cancelled; in the container: {said} (exit {code}){warning}\n".encode())

    async def run(self, instruction: str, environment: BaseEnvironment, context: AgentContext) -> None:
        logs = Path(self.logs_dir)
        logs.mkdir(parents=True, exist_ok=True)
        env = {k: os.environ[k] for k in HOST_ENV if k in os.environ}
        if os.environ.get(TOKEN_FILE_ENV):
            env[TOKEN_ENV] = Path(os.environ[TOKEN_FILE_ENV]).read_text().strip()
        with tempfile.TemporaryDirectory() as tmp:
            # orcharness-bash's private run directory (socket, system prompt) and `claude`'s temporary
            # files go here: removed after `proc.wait()`, even when orcharness-bash is killed.
            env["TMPDIR"] = tmp
            task = Path(tmp) / "task.md"
            task.write_text(instruction, encoding="utf-8")
            args = launch_args(
                binary=self.bin_dir / "orcharness-bash", task_file=task, journal=logs / results.LEAN_JOURNAL,
                model=(self.model_name or "").split("/", 1)[-1], max_tool_calls=self.max_tool_calls,
                cache=self.cache, skills_dir=getattr(self, "skills_dir", None),
                container=self.container, workdir=self.workdir, user=self.user,
            )
            out = open_exclusive(logs / "orcharness-bash.txt")
            try:
                # Its own process group: `claude` goes with it.
                proc = await asyncio.create_subprocess_exec(*args, env=env, stdin=asyncio.subprocess.DEVNULL,
                                                            stdout=out, stderr=out, start_new_session=True)
                try:
                    code = await proc.wait()
                except asyncio.CancelledError:
                    # Harbor's time limit: nothing of the trial keeps running past it.
                    await self.stop(proc, out)
                    raise
            finally:
                os.close(out)
        # A tool-call limit (3) or an error (1) is a finished trial: the verifier judges, the
        # journal says how orcharness-bash stopped.
        self._exit = "zero" if code == 0 else "non-zero"

    def populate_context_post_run(self, context: AgentContext) -> None:
        """Tokens as Harbor counts them (input with the cache, cache read, output) and the cost
        at orcharness-kernel's prices; the common-format details are read by bench/bench_results.py."""
        journal = Path(self.logs_dir) / results.LEAN_JOURNAL
        metadata = {"harnessExit": getattr(self, "_exit", None)}
        if journal.is_file():
            records = results.read_jsonl(journal)
            totals = results.lean_totals(records)
            context.n_input_tokens = totals["input_tokens"] + totals["cache_read_tokens"] + totals["cache_write_tokens"]
            context.n_cache_tokens = totals["cache_read_tokens"]
            context.n_output_tokens = totals["output_tokens"]
            context.cost_usd = results.lean_cost(records, self.model_name)
            metadata.update(turns=totals["turns"], toolErrors=totals["tool_errors"], stop=totals["stop"])
        context.metadata = metadata
