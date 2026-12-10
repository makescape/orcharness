# PRD 00: Vision and comparison contract

## Why
Check whether a minimal harness (one bash tool, behavior in files) uses fewer tokens than orcharness-kernel
at a comparable success rate, and measure what is lost (security, control, multiple engines).

## Hypotheses to test
1. Fewer tool schemas and skills loaded on demand reduce the input tokens per turn.
2. A single bash tool reduces the number of turns per task.
3. The Terminal-Bench success rate stays within 5 points of orcharness-kernel.

## Rules of the game (the same for both harnesses)
- Same Claude model, same temperature, same turn and time limit per task. The turn limit is
  counted in tool calls (a bash command for orcharness-bash, a `run_code` cell for orcharness-kernel): orcharness-kernel
  v0.2.4 has no cap on requests to the model, so the number of requests is not capped the same way.
- Same Terminal-Bench task subset (taken from `~/lab/sandbox/codeharness-tbench`), same image, same order.
- Prompt cache on for both sides or off for both sides.
- orcharness-kernel in a kernel session (`run_code`), default flags of v0.2.4 (commit fad3b739).

## Metrics
Per task: success, turns, input/output/cache tokens, estimated cost, duration, tool errors.
Aggregated: median and p90, cost per successful task.
