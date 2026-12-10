# PRD 06: cost and prompt cache (claude backend)

## Context and measurements
Measured diagnosis over 36 runs of the local bench (`bench/local`, `bench/local/analyze_cost.py`,
result in `.work/diag-cout-avant.md`), Opus 5.5, Claude Code 2.1.334, subscription (OAuth):

- Real prices found by least squares (zero gap) in USD per million tokens: uncached input
  5, output 20, 1h cache write 8, **5m cache write 5**, cache read 0.20.
- Context sent at turn 1: orcharness-bash 1.4 to 1.9 k tokens; native `claude -p` 21.8 k (of which about 18.6 k of
  native tool definitions; Claude Code's default system prompt alone is about 2 k).
  Floor of `claude -p` even with a minimal `--system-prompt-file` and `--tools ""`: about 575 fixed tokens
  (injected by Claude Code, `--bare` unavailable with OAuth).
- The cache works: from turn 2, orcharness-bash reads 73 % of the context from the cache (growing prefix),
  but the context is small, so the cache read weighs 2 % of the cost. orcharness-bash's cost splits into
  55 % output, 43 % 1h cache writes, 2 % reads. Native: 40 % output, 42 % 1h writes, 18 % reads.
- At turn 1, only 560 tokens are read from the cache: the system prompt holds `Working directory: <path>`
  (variable from one run to the next), which breaks the shared prefix right after these 560 tokens; the rest
  (about 900 to 1,100 tokens) is written again at each run.
- The default cache TTL of a subscription is 1h ($8/M) while 5m costs $5/M (-37.5 %).
  `CLAUDE_CODE_PROMPT_CACHE_TTL=5m|1h` controls it (orcharness-kernel drives it with `--claude-cache-ttl`).
- orcharness-kernel starts Claude Code with the default system prompt + `--append-system-prompt`,
  `--exclude-dynamic-system-prompt-sections`, `--effort`, `CLAUDE_CODE_PROMPT_CACHE_TTL`, an `sdk` MCP tool.
  orcharness-bash already replaces the system prompt (`--system-prompt-file`): no Claude Code prompt on top.

## Requirements
1. **Stable prefix**: the system prompt (the `--system-prompt-file` file, and the system message of the `api`
   backend) no longer holds any run-specific data (no workdir path, no date). The workdir
   path moves to the head of the first user message (`Working directory: <path>` then the task).
   AGENTS.md and the skills index stay in the system prompt (stable for a given workdir).
2. **Cache TTL**: option `--cache-ttl 5m|1h`, default `5m`. Claude backend: environment variable
   `CLAUDE_CODE_PROMPT_CACHE_TTL` on the `claude` process. Api backend: `cache_control` with
   `"ttl": "1h"` only if 1h is asked (otherwise unchanged). The value is written in the journal's `start` line
   (`cache_ttl`).
3. **Effort**: option `--effort <level>` (claude backend only; refused with `--backend api` with a
   clear message) passed to `claude --effort`. Without the option, behavior is unchanged. Written in the
   journal's `start` line (`effort`).
4. **Fewer turns and less output**: complete `SYSTEM_PROMPT` (keep it short): group inspection,
   editing and verification in as few bash calls as possible (one command that edits then runs the
   tests), do not reread a file just written unless something failed, no narration of the current work nor
   restating of the task, a final answer in 2 to 3 sentences. The prompt keeps the sentence of Claude
   Code's prompt that asks to report a prompt injection in a tool result before continuing: an
   unconditional ban on narration prevented that report (a hypothesis about the fallback model's refusals, not
   proven by a real run).
5. **Measurement**: `bench/local/analyze_cost.py` is kept and documented in `bench/local/README.md`.
6. Core under about 1,500 lines on the default build (AGENTS.md); `cargo fmt --check`,
   `cargo clippy --all-targets -- -D warnings`, `cargo test` (with and without `--features api`) pass.
   The tests never call the real API.

## Out of scope
Reducing the maximum size of tool outputs (16,000 bytes, head + tail, already truncated: measured median
< 3.2 kB per output); changing the api backend beyond the TTL; anything touching the sandbox.

## Success criteria
- At turn 1 of a run, the prefix (tools + system prompt) is identical from one run to the next: the unit
  test checks that the system file is byte for byte identical for two different workdirs.
- `--cache-ttl` and `--effort` visible in the arguments/environment of the `claude` process (tests on `args()` and the environment).
- The local bench gives an average cost per run lower than before (5m cache writes).
