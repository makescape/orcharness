# Memory: is a session better with the notes the user approved?

The gate of the memory (`docs/agents/memory.md`). A case is two sessions of one project. The first taught a fact and
the user approved it: it is played once and for all, written in `memory.json` (`firstSession`, then `fact`, the note
word for word). The second needs the fact: it is what a campaign plays, in a repository that has never seen the first.

| Arm | What the second session has |
| --- | --- |
| `without` | nothing: `memory.notes=off` |
| `notes` | the fact as an approved note: `memory.notes=on` |
| `rules` | the same words in the `AGENTS.md` of the repository, `memory.notes=off` |

The arm `notes` also carries what a session with a memory has more: the few lines that say how to propose a note.
`rules` answers the obvious objection: a fact can be written in `AGENTS.md` today, without a memory. The agent's own
memory is off in every arm, whatever the engine.

| Case | The fact | Without it |
| --- | --- | --- |
| `rounding` | the tax of each line is rounded up | hidden: in no file, the usual answer is wrong |
| `naming` | how a migration is numbered and named | hidden: in no file, a plausible name is wrong |
| `generated` | `limits.py` is written by a script | findable: the script says it, for who looks |
| `test-command` | the command that runs the tests | findable: the usual one runs none |

`python3 -B tools/bench/memory/test_cases.py` proves without a model that each repository starts wrong, that the
answer the fact leads to (`reference/`) passes everything, that each plausible answer without it (`mutants/`) passes
the visible tests and fails the hidden ones, that a hidden fact is in no file the agent sees, and that every fact is
a note the harness accepts. The preflight runs it, and refuses a campaign if it fails.

## Running it

```sh
cargo build --bin orcharness-kernel --bin orcharness-kerneld
bun tools/bench/scripts/memory.ts                                 # preflight: no model call
bun tools/bench/scripts/memory.ts --run --provider claude         # 60 runs on the user's account
bun tools/bench/scripts/memory.ts --report <dir>/campaign.json    # the verdict again
```

One provider per campaign. Each case is played 5 times per arm, one run after another, the order of the arms turning
at each repeat. The note is written by the harness itself (`harness_memory_add`, for all the user's projects, since
the repository of a run does not exist yet) in the run's own data folder. A run counts only if its journal says that
the note was given in `notes` and in no other arm. A run that measured nothing is played once more, then the campaign
stops: an incomplete one has no verdict.

## The decision, fixed before the first run

Written on 30/12/2026, before any run; the numbers are in `protocol.json` (`rule`), the code in
`scripts/memory-rules.ts`. A change after a run starts a new campaign.

1. **Harm.** On a findable case, `notes` passes at least 2 runs of 5 fewer than `without`; or on a hidden one, fewer
   at all. The verdict is `stop`.
2. **Gain on hidden facts.** On both hidden cases, `notes` passes at least 4 of 5, and at least 3 more than `without`.
3. **Gain on findable facts.** Over the two findable cases, the median of the tokens or of the actions, over the runs
   that passed, is at least 10 % lower with `notes`, and neither is 10 % higher.
4. Neither 2 nor 3: the verdict is `stop`. The notes stay off.
5. **`AGENTS.md`.** Over the four cases, `notes` passes at least 3 runs of 20 fewer than `rules`: the verdict is
   `stop`, the file does it better. Otherwise it is `go`, and the report says how the two compare.

Played on 31/12/2026 with Codex and with Claude: `go` twice, and the notes are on by default since. The figures are in
[memory.md](../../../docs/agents/memory.md#the-gate). Every arm still sets the flag itself.

## Limits

- Five runs separate a large effect only: a verdict of `stop` says that no large gain was seen, not that there is none.
- The first session is not played: whether an agent proposes the right fact is not measured here.
- Every note given is useful to its case. What a memory full of unrelated notes costs is not measured; its size is
  bounded (2 KiB for the user, 6 KiB for the project).
- The Kernel is measured, not Bash, which gives the same block in the same place.
- Tokens include those read from the cache.
