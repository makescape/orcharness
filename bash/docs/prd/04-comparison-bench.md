# PRD 04: Comparison bench with orcharness-kernel

## Scope
- A orcharness-bash adapter for the existing tooling of `~/lab/sandbox/codeharness-tbench` (same approach as for codeharness/escape).
- A single script that runs both harnesses on the same subset (PRD 00) and writes the results in the common format.
  Gap in force: the script does not run orcharness-kernel, whose pinned adapter (`fad3b739`) puts the Anthropic
  key in the container (against `AGENTS.md`). It runs orcharness-bash, collects a orcharness-kernel job run
  separately, checks that this job follows the contract (model, limits, Claude Code version), then writes the report.
  The "without intervention" criterion therefore holds only for the orcharness-bash arm as long as the reference adapter
  cannot go through a relay that keeps the key on the host.
- Markdown report: success, turns, tokens, cost per successful task, median and p90, and the 5 tasks with the largest gap.
- Third arm (December 2026): orcharness-kernel with its verification (`always` review) and its goal loop,
  against orcharness-kernel with product settings. Owner's exit rule: this arm is kept only if it gains at
  least 5 points of success rate; the report applies it and prices the extra cost (see `bench/README.md`).
