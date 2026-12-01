"""Harbor agent: leanharness inside a Terminal-Bench task (PRD 04).

    PYTHONPATH=bench harbor run -d terminal-bench/terminal-bench@4.1.0 \\
        -a leanharness_agent:LeanharnessAgent -m anthropic/claude-opus-5-5 \\
        --ak bin_dir=<dir holding a Linux x86_64 static leanharness> --ak max_turns=300

Same shape as termorcharness's agent (tbench/termorcharness_agent.py at the pinned commit):
the binary is uploaded to /installed-agent, the task's instruction goes in a file (never on
a command line, where a model's `pkill -f` would match it), the journal is written to
/logs/agent, which Harbor copies to the trial's `agent/` directory.

The API key (ANTHROPIC_API_KEY of the operator's environment, or `--ae`) travels in the
environment of one exec only, whose shell `exec`s leanharness: no process of the container
keeps it in its environment once leanharness has re-executed itself without it (src/main.rs,
`read_api_key`). It is never written to a file or a command line, and every file of the
trial's logs is scrubbed of it after the run.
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
# The same image tools as termorcharness's agent installs (git, ca_certificates, ripgrep), plus
# the bash that leanharness's one tool runs.
SYSTEM_DEPENDENCIES = ("bash", "git", "ca_certificates", "ripgrep")
# Should Harbor run the command through a wrapper (su, a login shell) that keeps the key in its
# environment, the model's bash could read it there: refuse to start (exit 97) when an ancestor
# readable by this user holds the same key. Bash builtins only, so the key is in no argv.
ANCESTOR_GUARD = (
    'p=$PPID; while [ "$p" -gt 0 ]; do '
    'if [ -r /proc/$p/environ ]; then while IFS= read -r -d "" v; do '
    '[ "$v" != "ANTHROPIC_API_KEY=$ANTHROPIC_API_KEY" ] || '
    '{ echo "leanharness agent: process $p holds the API key, refusing to start" > @LOGS@/leanharness.txt; '
    'exit 97; }; done < /proc/$p/environ; fi; '
    'n=0; while read -r k v; do [ "$k" != PPid: ] || n=$v; done 2>/dev/null < /proc/$p/status; p=$n; done'
)


def launch_command(*, model: str, max_turns: int, cache: bool, skills_dir: str | None,
                   base_url: str | None) -> str:
    """The trial's shell: ends in `exec`, so no shell holding the key stays behind."""
    args = [str(REMOTE / "leanharness"), "run", "--task-file", str(REMOTE / "task.md"),
            "--journal", str(LOGS / results.LEAN_JOURNAL), "--model", model, "--max-turns", str(max_turns)]
    if not cache:
        args.append("--no-cache")
    if skills_dir:
        args += ["--skills-dir", skills_dir]
    if base_url:
        args += ["--base-url", base_url]
    quoted = " ".join(shlex.quote(a) for a in args)
    guard = ANCESTOR_GUARD.replace("@LOGS@", str(LOGS))
    return f'mkdir -p {LOGS} && {{ {guard}; }} && exec {quoted} --workdir "$PWD" > {LOGS}/leanharness.txt 2>&1'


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

    def __init__(self, *args, bin_dir: str | None = None, max_turns: int | str = 300,
                 cache: str = "on", base_url: str | None = None, **kwargs):
        super().__init__(*args, **kwargs)
        if cache not in ("on", "off"):
            raise ValueError(f"leanharness agent: cache takes on or off, not {cache!r}")
        if not bin_dir:
            raise ValueError("leanharness agent: --ak bin_dir=<dir with the leanharness binary> is required")
        self.bin_dir = Path(bin_dir).expanduser().resolve()
        self.max_turns = int(max_turns)
        self.cache = cache == "on"
        self.base_url = base_url or None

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
        key = self._get_env(API_KEY_ENV)
        if not key:
            raise RuntimeError(f"leanharness agent: {API_KEY_ENV} is not set")
        self._secrets = [key]
        with tempfile.TemporaryDirectory() as tmp:
            local = Path(tmp) / "task.md"
            local.write_text(instruction, encoding="utf-8")
            await environment.upload_file(local, str(REMOTE / "task.md"))
        await self.exec_as_root(environment, command=f"chmod 644 {REMOTE / 'task.md'}")
        command = launch_command(
            model=(self.model_name or "").split("/", 1)[-1], max_turns=self.max_turns,
            cache=self.cache, skills_dir=self.skills_dir, base_url=self.base_url,
        )
        # Harbor raises on a non-zero exit. The shell cannot turn leanharness's own exit code into 0
        # (it `exec`s), so a turn limit (3) or an API error (1) arrives here: the trial goes on to
        # the verifier like any other, its journal says how it stopped.
        try:
            await self.exec_as_agent(environment, command=command, env={API_KEY_ENV: key})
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
