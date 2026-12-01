# Claude Code Mode comparison

This benchmark compares the interactive Claude CLI with Code Mode off and on,
then runs the same task through termorcharness's local harness and Claude Agent SDK.
It measures one read-only task with a known answer.

## Workload and protocol

Each run starts in a fresh synthetic directory with 18 Markdown files across
three subdirectories. Claude must resolve relative links using the containing
file's directory, discard URL and fragment-only links, and report missing
targets. The oracle requires 54 checked links and all six exact source/target
pairs, and the runner compares file contents before and after the turn.

- Three runs per configuration by default. The order rotates each round.
- All three request Claude Opus 5.5 at medium effort, using the installed Claude
  executable and its existing CLI account. The runner fingerprints that binary,
  the termorcharness daemon and the SDK bridge.
- The native runs use the interactive CLI in a PTY with manual permissions,
  `Read`, `Glob` and `Grep`, and `REPL` in the Code Mode run. The runner excludes
  user/project settings and additional MCP servers. It confirms startup prompts
  only for the generated fixture and Code Mode opt-in. It does not approve tool
  prompts. A Code Mode run requires both the journal's enabled marker and a real
  REPL tool call.
- termorcharness opens the same fixture as a folder through `harness_start`, using an
  isolated daemon data directory and Plan mode. The journal must confirm the
  SDK kernel connection, kernel isolation and execution of Python through
  `run_code`. Plan mode allows read-only cells without a card.
- Elapsed time starts before launching the configuration and ends on the final
  assistant response in the CLI journal or the harness turn-finished event.
  It covers startup and tool execution. Setup of the fixture, file verification
  and shutdown sit outside that interval.
- The two native configurations measure this tool workload with Code Mode on
  and off. The SDK configuration compares a complete termorcharness run with its own
  permissions, tool surface and runtime. Cache state is uncontrolled. Times
  are descriptive for this case. The report omits token totals because the
  two journals expose different usage scopes.

## Run

Use macOS with the native Claude Code installation, a signed-in account
eligible for Code Mode, Python 3.9+, and a built termorcharness daemon and Claude SDK
bridge. Each run sends one prompt to Claude using the configured account.
The first Code Mode run may record the user's acknowledgement in Claude Code.

```sh
cargo build --locked -p termorcharness-host --bin termorcharnessd
(cd claude-sdk && bun install --frozen-lockfile && bun run build)
python3 -B -m unittest discover -s tools/bench/code-mode -v
python3 -B tools/bench/code-mode/run.py --out /tmp/termorcharness-code-mode-reference.json
```

Use `--repeat 1` for a pilot, or `--arm native-on` for a targeted diagnostic.
Choose a fresh output filename. The runner writes evidence after each run
and returns failure if any run fails. The private directory printed at startup
holds the per-run fixture, native terminal output or termorcharness journal. Native
completion relies on the interactive CLI's local JSONL transcript format,
which can change across Claude Code versions.

## Reference run, 15 November 2026

macOS 26.6.2 arm64, Claude Code 2.1.325, Agent SDK 0.3.318, Opus 5.5 at
medium effort. The [run report](results/2026-11-15-macos-arm64.json) contains
the nine answers, oracle results, tool counts and executable fingerprints.
It excludes the setup pilots.

| Configuration | Passed | Median | Range |
| --- | ---: | ---: | ---: |
| Claude with Code Mode off | 3/3 | 12.07 s | 11.88–13.41 s |
| Claude with Code Mode on | 3/3 | 13.43 s | 12.19–14.12 s |
| termorcharness with Agent SDK | 3/3 | 14.58 s | 13.67–14.72 s |

The Code Mode runs made three to four REPL calls. Each termorcharness run used two
Python cells. All 54 checks and six missing targets matched the oracle in every
run, with identical fixture contents at the end. No tool calls required human
approval under the tested permissions.
