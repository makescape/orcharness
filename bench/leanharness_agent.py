"""Harbor agent: leanharness inside a Terminal-Bench task (PRD 04).

    PYTHONPATH=bench harbor run -d terminal-bench/terminal-bench@4.1.0 \\
        -a leanharness_agent:LeanharnessAgent -m anthropic/claude-opus-5-5 \\
        --ak bin_dir=<dir holding a Linux x86_64 static leanharness> --ak max_tool_calls=300 \\
        --ak relay=8787   # with bench/key_relay.py listening on the host, LEANHARNESS_RELAY_TOKEN set

Same shape as termorcharness's agent (tbench/termorcharness_agent.py at the pinned commit):
the binary is uploaded to /installed-agent, the task's instruction goes in a file (never on
a command line, where a model's `pkill -f` would match it), the journal is written to
/logs/agent, which Harbor copies to the trial's `agent/` directory.

The Anthropic key never enters the container, nor Harbor's `docker compose exec` command
line: this agent does not read it. bench/key_relay.py holds it on the host and swaps it in
for a random relay token (LEANHARNESS_RELAY_TOKEN), the only credential leanharness gets.
`--ak relay=<port>` reaches the relay through the container's default gateway (the host on
Docker's Linux bridge); `--ak relay=<host>:<port>` names it. The token travels in the
environment of one exec only, whose shell `exec`s leanharness, which re-executes itself
without it (src/main.rs, `read_secrets`); every file of the trial's logs is scrubbed of it.
The relay speaks plain HTTP on the host bridge: leanharness gets `--allow-plain-http`, which only
the token, never the key, crosses.

Isolation: the task container. Docker's default profile refuses the user namespaces bubblewrap
needs (checked in debian:trixie: "No permissions to create a new namespace", and /proc cannot be
mounted even with seccomp and AppArmor off), so leanharness runs with `--sandbox none`. Its bash
then runs as its child, in the container: the guard below refuses to start (exit 95) unless Yama's
ptrace scope (1 or more) keeps that child from reading leanharness's memory, where the token is.
"""

import shlex
import tempfile
from pathlib import Path, PurePosixPath

from harbor.agents.capabilities import AgentCapabilities
from harbor.agents.installed.base import BaseInstalledAgent, NonZeroAgentExitCodeError, with_prompt_template
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext

import bench_results as results

# Module globals read at call time: the tests point them at a temporary directory.
REMOTE = PurePosixPath("/installed-agent/leanharness")
LOGS = PurePosixPath("/logs/agent")
API_KEY_ENV = "ANTHROPIC_API_KEY"
RELAY_TOKEN_ENV = "LEANHARNESS_RELAY_TOKEN"
ROUTE = "/proc/net/route"
YAMA = "/proc/sys/kernel/yama/ptrace_scope"
# The same image tools as termorcharness's agent installs (git, ca_certificates, ripgrep), plus
# the bash that leanharness's one tool runs.
SYSTEM_DEPENDENCIES = ("bash", "git", "ca_certificates", "ripgrep")
# Should Harbor run the command through a wrapper (su, a login shell) that keeps the relay token
# (in ANTHROPIC_API_KEY, the container's only credential) in its environment, the model's bash
# could read it there: refuse to start (exit 97) when an ancestor readable by this user holds it.
# Bash builtins only, so the token is in no argv.
ANCESTOR_GUARD = (
    'p=$PPID; while [ "$p" -gt 0 ]; do '
    'if [ -r /proc/$p/environ ]; then while IFS= read -r -d "" v; do '
    '[ "$v" != "ANTHROPIC_API_KEY=$ANTHROPIC_API_KEY" ] || '
    '{ echo "leanharness agent: process $p holds the API key, refusing to start" > @LOGS@/leanharness.txt; '
    'exit 97; }; done < /proc/$p/environ; fi; '
    'n=0; while read -r k v; do [ "$k" != PPid: ] || n=$v; done 2>/dev/null < /proc/$p/status; p=$n; done'
)


# The default gateway of /proc/net/route (little-endian hex) as a dotted address in $gw.
GATEWAY = (
    'gw=; while read -r _ d g _; do if [ "$d" = 00000000 ]; then '
    'gw=$((16#${g:6:2})).$((16#${g:4:2})).$((16#${g:2:2})).$((16#${g:0:2})); break; fi; done < @ROUTE@; '
    '[ -n "$gw" ] || { echo "leanharness agent: no default route to reach the key relay" > @LOGS@/leanharness.txt; '
    'exit 96; }'
)

# Without Yama (file absent) or with scope 0, bash could read its parent's memory: refuse.
PTRACE_GUARD = (
    's=0; read -r s 2>/dev/null < @YAMA@; [ "$s" -ge 1 ] 2>/dev/null || '
    '{ echo "leanharness agent: ptrace_scope is not 1 or more, bash could read the token, refusing to start" '
    '> @LOGS@/leanharness.txt; exit 95; }'
)


def launch_command(*, model: str, max_tool_calls: int, cache: bool, skills_dir: str | None, relay: str) -> str:
    """The trial's shell: ends in `exec`, so no shell holding the token stays behind.
    `--max-turns` is one more than the tool calls: a request without a tool call ends the
    run, so the tool-call limit, the one termorcharness applies, always binds first."""
    args = [str(REMOTE / "leanharness"), "run", "--task-file", str(REMOTE / "task.md"),
            "--journal", str(LOGS / results.LEAN_JOURNAL), "--model", model,
            "--max-tool-calls", str(max_tool_calls), "--max-turns", str(max_tool_calls + 1),
            "--sandbox", "none", "--allow-plain-http"]
    if not cache:
        args.append("--no-cache")
    if skills_dir:
        args += ["--skills-dir", skills_dir]
    quoted = " ".join(shlex.quote(a) for a in args)
    guard = ANCESTOR_GUARD.replace("@LOGS@", str(LOGS))
    guard += "; " + PTRACE_GUARD.replace("@YAMA@", YAMA).replace("@LOGS@", str(LOGS))
    if ":" in relay:
        locate, base_url = "true", shlex.quote(f"http://{relay}")
    else:
        locate, base_url = GATEWAY.replace("@ROUTE@", ROUTE).replace("@LOGS@", str(LOGS)), f'"http://$gw:{relay}"'
    return (f'mkdir -p {LOGS} && {{ {guard}; }} && {{ {locate}; }} && '
            f'exec {quoted} --base-url {base_url} --workdir "$PWD" > {LOGS}/leanharness.txt 2>&1')


def scrub(directory: Path, secrets: list[str]) -> list[str]:
    """Overwrites each secret with as many `*` in every file under `directory`."""
    needles = [s.encode() for s in secrets if s]
    changed = []
    for path in sorted(p for p in directory.rglob("*") if p.is_file() and not p.is_symlink()):
        data = path.read_bytes()
        cleaned = data
        for needle in needles:
            cleaned = cleaned.replace(needle, b"*" * len(needle))
        if cleaned != data:
            path.write_bytes(cleaned)
            changed.append(str(path.relative_to(directory)))
    return changed


class LeanharnessAgent(BaseInstalledAgent):
    capabilities = AgentCapabilities(skills=True, mcp_servers=False)

    def __init__(self, *args, bin_dir: str | None = None, max_tool_calls: int | str = 300,
                 cache: str = "on", relay: int | str | None = None, **kwargs):
        super().__init__(*args, **kwargs)
        if cache not in ("on", "off"):
            raise ValueError(f"leanharness agent: cache takes on or off, not {cache!r}")
        if not bin_dir:
            raise ValueError("leanharness agent: --ak bin_dir=<dir with the leanharness binary> is required")
        # Harbor decodes `--ak` values as JSON: `relay=8787` arrives as an int.
        relay = "" if relay is None else str(relay)
        host, _, port = relay.rpartition(":")
        if not port.isdigit() or not all(c.isalnum() or c in ".-" for c in host):
            raise ValueError("leanharness agent: --ak relay=<port> or <host>:<port> of bench/key_relay.py is required")
        self.bin_dir = Path(bin_dir).expanduser().resolve()
        self.max_tool_calls = int(max_tool_calls)
        self.cache = cache == "on"
        self.relay = relay

    @staticmethod
    def name() -> str:
        return "leanharness"

    def version(self) -> str | None:
        return "harness"

    async def install(self, environment: BaseEnvironment) -> None:
        binary = self.bin_dir / "leanharness"
        if not binary.is_file():
            raise RuntimeError(f"leanharness agent: {binary} is missing (see bench/README.md)")
        await self.ensure_system_dependencies(environment, SYSTEM_DEPENDENCIES)
        await self.exec_as_root(environment, command=f"mkdir -p {REMOTE}")
        # Docker copies a symlink as a symlink: upload the file it names.
        await environment.upload_file(binary.resolve(), str(REMOTE / "leanharness"))
        await self.exec_as_root(environment, command=f"chmod 755 {REMOTE / 'leanharness'}")

    @with_prompt_template
    async def run(self, instruction: str, environment: BaseEnvironment, context: AgentContext) -> None:
        token = self._get_env(RELAY_TOKEN_ENV)
        if not token:
            raise RuntimeError(f"leanharness agent: {RELAY_TOKEN_ENV} (the key relay's token) is not set")
        self._secrets = [token]
        with tempfile.TemporaryDirectory() as tmp:
            local = Path(tmp) / "task.md"
            local.write_text(instruction, encoding="utf-8")
            await environment.upload_file(local, str(REMOTE / "task.md"))
        await self.exec_as_root(environment, command=f"chmod 644 {REMOTE / 'task.md'}")
        command = launch_command(
            model=(self.model_name or "").split("/", 1)[-1], max_tool_calls=self.max_tool_calls,
            cache=self.cache, skills_dir=self.skills_dir, relay=self.relay,
        )
        # Harbor raises on a non-zero exit. The shell cannot turn leanharness's own exit code into 0
        # (it `exec`s), so a tool-call limit (3) or an API error (1) arrives here: the trial goes on to
        # the verifier like any other, its journal says how it stopped.
        try:
            await self.exec_as_agent(environment, command=command, env={API_KEY_ENV: token})
            self._exit = "zero"
        except NonZeroAgentExitCodeError:
            self._exit = "non-zero"

    def populate_context_post_run(self, context: AgentContext) -> None:
        """Tokens as Harbor counts them (input with the cache, cache read, output) and the cost
        at termorcharness's prices; the common-format details are read by bench/bench_results.py."""
        logs = Path(self.logs_dir)
        scrubbed = scrub(logs, getattr(self, "_secrets", []))
        journal = logs / results.LEAN_JOURNAL
        metadata = {"harnessExit": getattr(self, "_exit", None), "scrubbedFiles": len(scrubbed)}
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
