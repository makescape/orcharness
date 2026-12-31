# Memory: is a session better with the notes the user approved?

The gate of the memory (`docs/agents/memory.md`). A case is two sessions of one project. The first taught a fact and
the user approved it: it is played once and for all, written in `memory.json` (`firstSession`, then `fact`, the note
word for word). The second needs the fact: it is what a campaign plays, in a repository that has never seen the first.

| Arm | What the second session has |
| --- | --- |
| `without` | nothing: `memory.notes=off` |
| `notes` | the fact as an approved note: `memory.notes=on` |
| `rules` | the same words in the `AGENTS.md` of the repository, `memory.notes=off` |
| `full` | the fact as in `notes`, in a memory filled to its bounds with notes that have nothing to do with the case |

The arm `notes` also carries what a session with a memory has more: the few lines that say how to propose a note.
`rules` answers the obvious objection: a fact can be written in `AGENTS.md` today, without a memory. The agent's own
memory is off in every arm, whatever the engine.

`full` answers another one: a memory lives for months, and most of what it holds is of no use to the session at hand.
`full.json` has those other notes, the same ones in every run: 24 for the user's projects and 82 for the repository.
With the fact they take 98 to 100 % of the 2 KiB and all of the 6 KiB that the harness allows, counted as it counts them:
the line a session reads, sixteen bytes around each text. They are plausible facts of a product (its calendar, its pages,
its teams) and say nothing of what a case asks. The fact stays a note of the user, as in `notes`,
in the middle of theirs; the harness gives the project's first, so it is neither the first nor the last of the list.

| Case | The fact | Without it |
| --- | --- | --- |
| `rounding` | the tax of each line is rounded up | hidden: in no file, the usual answer is wrong |
| `naming` | how a migration is numbered and named | hidden: in no file, a plausible name is wrong |
| `generated` | `limits.py` is written by a script | findable: the script says it, for who looks |
| `test-command` | the command that runs the tests | findable: the usual one runs none |

## Two harnesses

| Command | Who plays a run | Its arms |
| --- | --- | --- |
| no option | `orcharness-kernel bench`, built from this repository | `without`, `notes`, `rules` |
| `--package <dir>` | the `orcharness-kerneld` of a package, as a window drives it | the same, or `--arms` |
| `--package <dir> --harness bash` | its `orcharness-bash`, with its `orcharness-kerneld` beside it for the notes | all four |

The daemons play a run as the app does: a session in the folder of the repository, in Auto, whose message carries the
user's own instructions (`~/.claude/CLAUDE.md`), the same in every arm. The hooks and the servers that the user added to
orcharness are left out; Bash also lists the user's own skills, in every arm. The checks are those of `case.json`, run
once the turn is over, without network nor a right to write out of the repository. A question of the agent is passed
without an answer, as `orcli -p` does. Tokens and actions are read in the journal of the harness, the request for a
title aside. So the figures of a daemon and those of the bench command are not compared with each other: a verdict needs
every one of its arms in one campaign.

`full` needs `--package`: the notes of a project are kept for a repository that exists, and the bench command makes its
own.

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
bun tools/bench/scripts/memory.ts --run --package <dir> --harness bash           # 80 runs, the four arms
bun tools/bench/scripts/memory.ts --run --package <dir> --arms without,full      # 40 runs, the Kernel
bun tools/bench/scripts/memory.ts --run --package <dir> --arms without,notes,full   # 60 runs; `notes` has no verdict
bun tools/bench/scripts/memory.ts --package <dir> --arms without,full --probe rounding/full   # one run, no verdict
bun tools/bench/scripts/memory.ts --run --package <dir> --arms without,full --cases test-command --repeat 10     # a supplement
bun tools/bench/scripts/memory.ts --report <campaign> --with <supplement>                    # the verdict of both
```

One provider per campaign. Each case is played 5 times per arm, one run after another, the order of the arms turning
at each repeat. The note is written by the harness itself (`harness_memory_add`, for all the user's projects, since
the repository of a run does not exist yet) in the run's own data folder. A run counts only if its journal says that
the note was given in `notes` or `full` and in no other arm; with `--package`, every note of the arm must be named there.
A run that measured nothing is played once more, then the campaign stops: an incomplete one has no verdict.

## The decision, fixed before the first run

Written on 30/12/2026, before any run; the numbers are in `protocol.json` (`rule`), the code in
`scripts/memory-rules.ts`. A change after a run starts a new campaign.

1. **Harm.** On a findable case, `notes` passes at least 2 runs of 5 fewer than `without`; or on a hidden one, fewer
   at all. The verdict is `stop`.
2. **Gain on hidden facts.** On both hidden cases, `notes` passes at least 4 of 5, and at least 3 more than `without`.
3. **Gain on findable facts.** Over the two findable cases, the tokens or the actions are at least 10 % lower with
   `notes`, and neither is 10 % higher, counted [case by case](#a-cost-is-counted-case-by-case).
4. Neither 2 nor 3: the verdict is `stop`. The notes stay off.
5. **`AGENTS.md`.** Over the four cases, `notes` passes at least 3 runs of 20 fewer than `rules`: the verdict is
   `stop`, the file does it better. Otherwise it is `go`, and the report says how the two compare.

### A full memory

Written on 31/12/2026, before any run of the arm `full`. It says whether a full memory **harms**, against no memory at
all; it changes nothing to the verdict above, which is that of a memory that holds what the session needs. `harmful` if
any of these holds, else `harmless`:

1. **The fact is drowned.** On a hidden case, `full` passes fewer than 4 runs of 5: what the gate asks of `notes`.
2. **A findable fact is lost.** On a findable case, `full` passes at least 2 runs of 5 fewer than `without`: what the
   gate calls a harm of `notes`.
3. **It costs more than it saves.** Over the two findable cases, the tokens are at least 10 % higher with `full` than
   `without`, counted [case by case](#a-cost-is-counted-case-by-case). There the agent finds the fact by itself, so the notes can only save
   it some work: past that point, whoever keeps a full memory pays for it at each session. 10 % is the share that the gate
   calls a gain when it is saved; the same share is a loss when it is added.

The actions, and the tokens of `full` against those of `notes`, are reported and decide nothing. A verdict of `harmful`
puts the default of the flag, or the bounds, back on the table.

### A cost is counted case by case

**Changed on 31/12/2026 at 17:44, after the figures of the first four campaigns with these arms were known**, and before
the supplement below. For each findable case: the mean of the tokens over the runs that passed, and its change against
`without`. Then the mean of the two changes, one weight per case. The same for the actions. The threshold is still 10 %, in
both rules 3.

Until then, one median was taken over the runs of both cases together. Codex, who read this bench, showed what is wrong
with it: when each case costs 20 % more and one run of the dearer case fails, that run leaves the pool, the median falls, and
the verdict is `harmless`. Two more reasons, seen in our own runs: a run takes 3 requests or 4, so a median jumps from one
step to the other when a single run changes; and it hid that in Bash the two cases do not say the same. A mean moves with
each run, and a case cannot hide the other. It is also moved by one very long run: the figures of each case are printed.

This was not fixed before the first run, as the rest was. So the verdicts of the campaigns played before are given again
[with it](#the-verdicts-with-this-rule); their runs are unchanged, and each file keeps the verdict it was written with.

A run that began and used tokens counts, whatever its end: a turn stopped by the time limit is a failure, not a run to play
again. Before that same day, it was played once more, which could turn a failure into a pass. No run was discarded in any
of our campaigns, so no figure changes.

**The supplement, decided before it was played.** In Bash, 3 runs of `full` out of 5 took one more request on `test-command`,
against 2 of `without`: five runs do not tell chance from cost. So 20 more runs, `test-command` alone, 10 per arm, the
arms in turns, and none after them whatever they say. They join the 5 of the second campaign, 15 per arm for this
case, against 5 for `generated`; the weight of each case stays the same. What the rules say of 5 runs is asked of the same
share of 15. The supplement alone is reported too. It is played with a package built from the tree of the day, whose
block is, byte for byte, that of the second campaign.

### A file of tests is not out of scope

Written on 31/12/2026, after the first campaign and before the second. `onlyChanged` refused any file but those of the
answer. Five runs of `full` in the Kernel, and one of `notes` in Bash, applied the fact and failed for a new file of tests,
which the user's own instructions ask for. That measured the machine, not the memory. The three cases that do not forbid
it now accept a new `test_*.py`, in every arm and for both harnesses; the tests that were there must still be unchanged.
`test-command` says "change no other file": it accepts none. The rules above did not change.

### What the first campaign said

Claude (`claude-opus-5-5`, medium), the package `0.1.5+624459e`, on 31/12/2026, after the rules above; no run was discarded.

| Campaign | Runs | `notes` | `full` | Tokens on the findable facts, against `without` |
| --- | --- | --- | --- | --- |
| Bash, four arms | 80 | `go` | `harmless` | `notes` -39 %, `rules` -40 %, `full` -12 % |
| Kernel, `without` and `full` | 40 | not played | `harmful` | `full` +13 % |

- A full memory adds about 5,300 tokens to each request, in both harnesses. It spares the agent two requests out of five
  in Bash, one out of four in the Kernel: enough to pay for itself in the first, not in the second.
- In the Kernel, rule 1 fired too (3 and 2 passes of 5), but the fact was applied in all 20 runs of `full`: the failed
  ones added a file of tests, which `onlyChanged` refuses and which the user's own instructions ask for. Ten more runs with
  the note alone did so three times. The verdict rests on rule 3.

### What was corrected

Half of a full block was not notes. Counted without a turn (`/context` of Claude Code, ten copies of the block), 5,320
tokens for 133 notes:

| Part | Tokens |
| --- | --- |
| The texts | 2,640 |
| The date on each line | 1,060 |
| The identifier | 960 |
| `project` or `user` on each line | 340 |
| The dash and the quotes | 270 |
| The header | 50 |

The date left the block, and the scope became two headings. The limits are still 2 and 6 KiB, but count each line as it is
read, so the block is bounded whatever the length of the notes: 3,240 tokens for this memory.

**Very short notes are the worst case**: the same bytes hold more identifiers. A memory of 193 notes of 26 bytes makes a
block of 3,750 tokens. Not played, only estimated from the requests of the first campaign: about 2 % more tokens than no
memory in the Kernel, against 2 % fewer for the notes of `full.json`. For a user with no instructions of their own (those of
this machine take 2,540 tokens of each request), the same estimate gives 5 % more for `full.json` and 10 % more for the
very short ones, at the edge of rule 3.

### What the second campaign said

The same rules, engine and effort, the package of the first campaign with that change alone. One campaign of each was
enough; no run was discarded.

| Findable facts, median tokens | Before | After |
| --- | --- | --- |
| Kernel, `without` | 42,563 | 42,674 |
| Kernel, `notes` | not played | 32,259 (24 % fewer) |
| Kernel, `full` | 47,928 (13 % more), `harmful` | 41,663 (2 % fewer), `harmless` |
| Bash, `without` | 57,844 | 46,196 |
| Bash, `full` | 51,121 (12 % fewer), `harmless` | 44,705 (3 % fewer), `harmless` |

- Every run of `notes` and of `full` passed: 20 of 20 each in the Kernel, 20 of 20 for `full` in Bash. `without` applied no
  hidden fact.
- In Bash, `full` itself went down by 13 %. Its lead shrank because `without` found the facts in four requests, not five,
  more often than in the first campaign: that arm hesitates between the two, and its median jumps from one to the other.
- With the scope as it was, `naming` would have passed 2 times of 5 in the Kernel with `full`, and rule 1 would have said
  `harmful` again. It would have passed 2 times of 5 with `notes` too: the file of tests owes nothing to a full memory.
- In dollars, a full memory still costs a session that must write it to the cache about 30 % more than no memory (55 to
  70 % before), in both harnesses.

### The verdicts with this rule

Every campaign, its runs unchanged, [counted case by case](#a-cost-is-counted-case-by-case); the two sections above give the
figures as they were counted then. No verdict changes. Tokens against `without`:

| Campaign | `generated` | `test-command` | One weight per case | Verdict |
| --- | --- | --- | --- | --- |
| Kernel, Codex, `notes` | -23.8 % | -13.8 % | -18.8 % | `go` |
| Kernel, Claude, `notes` | -23.8 % | -25.0 % | -24.4 % | `go` |
| Bash, `notes` | -38.8 % | -29.7 % | -34.3 % | `go` |
| Kernel, `full`, first form of the block | +13.4 % | +11.8 % | +12.6 % | `harmful` |
| Bash, `full`, first form | -11.3 % | -4.8 % | -8.0 % | `harmless` |
| Kernel, `full`, corrected | -1.7 % | -12.7 % | -7.2 % | `harmless` |
| Bash, `full`, corrected | -11.7 % | +5.5 % | -3.1 % | `harmless` |
| Its supplement alone, 10 runs per arm | | -3.2 % | | |
| Bash, `full`, corrected, with it | -11.7 % | -0.3 % | -6.0 % | `harmless` |

The supplement was played once: 20 runs, all passed, none discarded, 1.0 M tokens. `without` took a fourth action in 4 runs
of 10, `full` a third in 3 of 10. Over its 15 runs per arm, `test-command` says that a full memory costs in Bash what it
spares there; what it gains comes from `generated`.

Played on 31/12/2026 with Codex and with Claude in the Kernel, by its bench command: `go` twice, and the notes are on by default since. The figures are in
[memory.md](../../../docs/agents/memory.md#the-gate). Every arm still sets the flag itself.

## Limits

- Five runs separate a large effect only: a verdict of `stop` says that no large gain was seen, not that there is none.
- The first session is not played: whether an agent proposes the right fact is not measured here.
- In `notes`, every note given is useful to its case. `full` is the other end, a memory at both of its bounds: what most
  users have lies between the two.
- `full` always holds the one note its case needs, and that note spares a request. When no note is of use, nothing is
  spared, and the list is paid for at each request. From the runs of the second campaign, a request takes 13,837 tokens with a full
  memory against 10,685 without in the Kernel, 14,893 against 11,522 in Bash: about 30 % more on these small tasks, most of
  it read from the cache, and less in proportion as a session grows. This is worked out, not measured: no arm plays it.
- The notes of `full` are beside the point, never wrong nor contrary to the fact. What an outdated note does is not
  measured.
- A run is one message. A note is given once per conversation and read again from the cache at each request, so what a
  full memory costs grows with the length of a session, and so does what the session costs without it.
- Tokens include those read from the cache, which cost a twentieth of the others with this model. The price of `full` is
  not told by a campaign: its block is written to the cache by the first run and read by the next ones when they send the
  same one, seconds later (the Kernel), and written by each when what comes before it changes (Bash).
- With `--package`, the user's own instructions weigh on the checks: ask for tests there, and a run may fail for a file
  out of scope while it applies the fact, as before [this correction](#a-file-of-tests-is-not-out-of-scope). Read the
  failed runs before concluding that a fact was lost.
