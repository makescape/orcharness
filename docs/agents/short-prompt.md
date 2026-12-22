# Claude's short instructions (`claude.short_prompt`)

In a session served to an app, Claude reads orcharness's own instructions in place of Claude Code's system prompt
followed by ours (owner request of 22/12/2026: Claude Code's result for 10 to 20 % less, never by delivering less).
The CLI, the bench and unattended sessions keep the full instructions their scores were measured with
(`Flags::attended`), as do sub-agents, the other engines and a container made for the run.

- **What the engine gets** (`Capabilities::short_instructions`, `kernel/core/src/engine.rs`): what `run_code` is, the
  rules that are not obvious, how to end. Then the task's notes in a line or two each (`Task::short_context`): what
  holds the kernel is the same text as in the full context, and so are the project rules and the list of skills.
- **Rare rules are read when they come up**: `orcharness.guide(name)` (host call `guide.read`, no card) returns the
  full text for `images`, `search`, `mcp` and `agents`. The instructions name a guide only when the task has what it
  is for. A guide is the same constant as the full instructions use, so the two cannot diverge.
- **How it reaches Claude Code**: `--system-prompt` instead of `--append-system-prompt`, through the SDK bridge too
  (bridge protocol 6; an older bridge is passed over).
- **Turning it off**: Settings, or `ORCHARNESS_KERNEL_FLAGS=claude.short_prompt=off`.

## Why these words

Measured on one request (a production e-commerce API from an empty folder), Opus 5.6 at medium effort, each run in its
own folder, the price of a five-minute cache for all. What decides the cost is what the model writes and thinks, more
than the length of the prompt:

- insistent sentences and sentences about how to work make it think and write more; removing them alone made a cheaper
  version that also delivered fewer features, which was refused;
- « Write dense code […] Never trade a feature, a check or a test for brevity » is what keeps the features at a lower
  price.

So a change of these sentences is a change of what users get: measure it on several runs, comparing features and
defects as well as cost, before keeping it. Tests: `the_short_instructions_name_the_guides_of_what_the_task_has`,
`the_short_instructions_replace_claude_codes_prompt`, `the_claude_auto_classifier_is_on_only_for_a_session_served_to_an_app`.
