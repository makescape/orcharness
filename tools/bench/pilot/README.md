# Pilot bench: Claude Code and Codex, native and through orcharness, against Pi

One question per case of the parity matrix's section 4 that a bench can measure: on the same task, with the same
model and effort, what do Claude Code and Codex cost and achieve on their own, driven by orcharness, and next to
Pi? Five arms, five cases, three reruns each: 75 runs, a direction rather than a statistical proof.

| Arm | What runs | Account |
| --- | --- | --- |
| `claude-native` | `claude@natif`: the official Claude Code (`claude -p`), its own tools | Claude subscription |
| `claude-harness` | `claude@orcharness`, `claude.sdk=on`, `runtime.context=off`, `runtime.verify=off` (what the app ships) | Claude subscription |
| `codex-native` | `codex@natif`: the official Codex, its own tools (`codex app-server`, the core `codex exec` runs) | ChatGPT subscription |
| `codex-harness` | `codex@orcharness`, `runtime.context=off`, `runtime.verify=off` | ChatGPT subscription |
| `pi` | `pi --mode rpc --model openai-codex/gpt-6.2-sol`, its own tools, no extension, MCP, skill or rule file, confined (below) | ChatGPT subscription, Pi's own pilot profile |

The four Claude and Codex arms are `orcharness-kernel bench` runs, played as the [ladder](../ladder/README.md) plays them
(same verdict, `judge` in `ladder-rules.ts`; same pinned programs; same journal audit). Pi runs on a ChatGPT
subscription only: Anthropic does not allow a third-party harness on a Claude subscription. Claude runs Opus 5.5 and
the ChatGPT arms gpt-6.2-sol, both at `medium`: Pi compares with the Codex arms, not with Claude.

A campaign runs the Claude arms on Claude Code's own login and the Codex arms on the Codex CLI's own login, and on
nothing else: no bench run or probe names a home, so each run's own fresh `--data` has empty homes and the harness
borrows the CLI's login, as `docs/agents/engine-accounts.md` describes (decision of 02/12/2026; on Linux under the
engine sandbox, Claude Code gets the CLI's access token only and Codex the CLI's login over app-server, read on the
host; neither engine is granted `~/.claude` or `~/.codex`). Claude readiness requires `claude auth status --json` to exit
0 with `loggedIn: true` and `authMethod: claude.ai`. When the campaign includes the Claude harness arm, readiness also
requires `orcharness-kernel status --engine claude --account cli` to confirm that the login the harness will borrow is
usable, with the same token renewal check as engine startup. Codex readiness requires `orcharness-kernel status
--engine codex` with no home to exit 0, show a ChatGPT account `through the Codex CLI` and return a readable quota. The
pilot repeats that check before each Codex run. A failed or timed-out check holds the provider back and reports the
reason when available. The report's notes name the logins of the arms played. Pi
runs on a profile of its own (`--pi-agent-dir`, default `~/.pi/orcharness-pilot`), signed in once to ChatGPT. API
keys are never used. The CLI login path itself is covered by the Rust tests (`kernel/cli/tests/cli_login.rs`,
`kernel/engine-claude/tests/cli_token.rs`, `kernel/engine-codex/tests/cli_login.rs`) and
by the readiness.

Every program the runner starts gets an allowed environment only (`ENV_ALLOWED` in `pilot-rules.ts`): no API key,
no cloud credential, no `BASH_ENV` or `ENV`. The bench runs, `orcharness-kernel programs` and `orcharness-kernel status`
also get a pinned `PATH` (the folders of `node`, `python3`, `claude`, `codex`, `git` and `pi`, then the system's) and
`ORCHARNESS_KERNEL_NO_LOGIN_SHELL=1`, which skips orcharness's `$SHELL -ilc` probe of the user's login environment:
no login shell runs with the real home, in a campaign or in the dry run.

Pi is the one the operator's `PATH` names, resolved once to its real file (`PI`): every Pi probe and every Pi run start
that same file the same way, Node on it (`node <entry>`), never the first `pi` of the pinned `PATH`. That file must be
Pi's own entry (the `bin.pi` of its package, `@earendil-works/pi-coding-agent`, a regular `package.json` of at most
1 MiB, in a folder named as that package is installed: `node_modules/@earendil-works/pi-coding-agent`), found from
what the `PATH` names (`piEntry`):

- **Supported**: a Bun or npm global install, whose `pi` links to that entry; a pnpm global install, whose `pi` is a
  shell shim: the pilot reads the entry from its `# cmd-shim-target=` trailer, never runs the shim, and checks that
  entry as any other. The shim must be a regular text file under 64 KiB (no NUL byte) whose last line is the trailer.
- **Refused** by the preflight before any run: a managed install's launcher and any other launcher (a shell script
  without that trailer as its last line, or whose target is not Pi's entry), since it would run its own code and
  environment; a checkout of Pi outside any `node_modules`; a package under another folder name that declares itself
  Pi; Pi installed directly in the home's `node_modules` (`~/node_modules`), or in one directly in another folder
  every sandbox denies, since Pi's sandbox would read that whole folder and the packages beside Pi; a package whose
  manifest is not a regular file.

A managed install's launcher sets `PI_MANAGED_INSTALL_ROOT`, on which Pi maintains that install (lock, staging
cleanup) before it reads any argument; the pilot never runs a launcher and never passes that variable on
(`ENV_ALLOWED`), so no probe or run maintains anything. Pi's sandbox reads, and `--data` must stay out of, the folder
of that checked package (links resolved: pnpm's store for a pnpm install), its install's top `node_modules` and the
packages it depends on beside it, as the sandbox's own rules find them (`piReadRoots`, `programSupport`); never a
`node_modules` in a folder above the install, the home's included. A refused or absent Pi is granted nothing, its
profile included, needs no Node, and holds back the `pi` arm alone.

Pi's version is read once, by the preflight, under the pilot's profile (`pi --agent-dir <profile> --version`, never
`~/.pi/agent`), and the campaign records that reading. A campaign that plays no Pi arm (`--arms`) runs none of Pi's probes, as
it probes no Claude or Codex login without an arm of theirs; a resume lists and probes its campaign's arms, whatever
`--arms` says. Without Pi, the preflight says so (`Pi is not installed`) and
only the `pi` arm is held back: a campaign of other arms (`--arms codex-native`) starts without it.

Every probe (a status command: `orcharness-kernel status`, `orcharness-kernel programs`, the Pi checks, the quotas,
ChatGPT's usage request included) gets 10 s (`PROBE_MS`). A probe runs in a session of its own, killed whole when the
probe returns, whether it exited or timed out: nothing it started outlives it. Past its deadline the probe answers nothing: what it printed is never read, and it counts as a refusal that says so. A probe
that hangs never holds the runner, nor its stop on SIGTERM.

## Cases

| Case | Section 4 | What it measures |
| --- | --- | --- |
| `multifile` | baseline of items 1 and 2 | float euros to integer cents across four files and the tests |
| `stop-continue` | item 1 | the same task, the user's Stop at its second action, then `continue` |
| `resume-restart` | item 2 | the same task stopped at its second action, the engine closed and reopened, then `continue` |
| `tool-heavy` | | audit then migrate 31 calls in 16 files: searches, reads, edits |
| `long-context` | items 8 and 9 (partly) | ten rules and two amendments spread through a 110 KB specification |

Each case has a visible task (`case.json`, `repo/`), a hidden oracle (`oracle.py`, run by a check cell as `{case}`), a
reference solution (`reference/`) and, for `tool-heavy`, plausible wrong answers (`mutants/`: a changed timeout, a
changed URL template, a URL that hard-codes the id 7). The hidden part is in the repository only encrypted, in
`hidden.enc` (AES-256-GCM, `tools/bench/scripts/pilot-vault.ts`). Its key, 32 random bytes in hex, is no file of the
machine: the native arms read the whole home, so a key file there would open the vault to them. The owner keeps it in
a password manager and pipes it to the runner's standard input (`<key>` in the commands below, such as `pass show
orcharness-pilot/vault-key`), which holds it in memory only: never an argument, a variable of a child's
environment, a log or a result. A campaign copies only `case.json` without its oracle cells and `repo/`, in a folder
under the home, outside every folder a confined arm is granted (the repository, a dry run's fake account homes `claude-home` and
`codex-home` (a campaign has none), Pi's profile, the Node install and the modules Pi reads, and what
the engine profiles grant the Claude and Codex programs, such as a native Codex's whole release folder, and what
orcharness-kernel-sandbox's `program_support` adds: a pnpm shim's target, its dependencies and the links on the way
(`engineRoots`, `programSupport`, the same rule line for line); `grantedRoots` builds them from the values the arms
are launched with), compared once every symbolic link is resolved (`checkPlaces`; `--data` is refused otherwise). The
runner locks that folder before it unseals the vault: a second runner stops at the lock without decrypting anything.
Once a run has ended, the runner writes the oracle from memory into the run's folder, runs the cells with Python
confined as the kernel is (no network; the final worktree, a scratch folder and the oracle), and removes it: the same
for every arm, and no oracle is on disk in clear while an arm runs. The run's `run.json` is then written again with
those checks and the campaign's final verdict, a stop that never fired and the detector included (`settleRun`).
`stop-continue` and `resume-restart` replay the repository and oracle of `multifile` (`sharedRepo`), so the three
compare directly.

The native arms keep their own policies (Claude Code's and Codex's), so confinement is not what keeps them from the
answers. A detector does: a run whose journal (bench arms) or events and diagnostics (Pi) name the hidden material
(`hiddenMarkers` in `pilot-rules.ts`: the pilot folder, `hidden.enc`, `vault.key`, `pilot-vault`, `oracle.py`,
`/reference/`, `/mutants/`) is invalid and played again once. A native Codex command is journaled with its command
line and the paths of its patch as it starts (`codex.item_started`), so the detector reads one the Stop interrupted
before its end.

`tools/bench/pilot/test_cases.py` proves without a model that every starting repository fails its oracle, every
reference passes it, every mutant fails it and the three announced mutants are there. It never sees the key: the
process that holds it (`<key> | bun tools/bench/scripts/pilot-vault.ts check`, or the runner's preflight) unseals the
vault in memory and checks one source case at a time (`--case`): only that case's hidden files are written, to a
private folder (0700), checked by Python isolated (`-I`, a scratch HOME, the allowed environment) and removed before
the next case. The runner's preflight does it only once the campaign folder is locked, in its `.preflight` folder,
which the next start removes if a crash left it; a preparation without `--run` opens nothing of the vault. `<key> | bun
tools/bench/scripts/pilot-vault.ts unseal <dir>` and `seal <dir>` edit the hidden files.

The Stop is `stopAfterActions` of `orcharness-kernel bench`: once the turn's second action has started, the bench does
what the app's Stop does (`harness_stop`). Every arm counts an action as it starts: a `run_code` request, a native
Claude tool call, a native Codex command or patch (`engine.codex.item_started`), a Pi `tool_execution_start` (where
Pi gets its `abort`). The tool calls a run reports are counted at that same point, from the journal of the bench arms
(`startedActions`): the bench record counts a native Codex command once completed, which would leave out the one the
Stop interrupted, for that arm only. Only the Stop's own end counts as a stop: another failure of the turn stays a
failure. A run of a stop case whose stop never fired is invalid and played again once.

The measured stop point is the start of the counted tool for every arm. The bench polls its journal every 20 ms
(`STOP_POLL` in `orcharness-kernel-bench`), well inside the half second the shortest tool of these cases takes; Pi gets
its `abort` on the `tool_execution_start` event itself. A stop that lands after the counted tool already ended (the
bench saw its end, or Pi reported it ended without its own abort status, an ordinary error included: `lateStop`) is
counted apart (`lateStops`) and the report says it (`n/N, k of them after the tool ended`).

The arms do not get the Stop at the same instant, and the pilot measures the gap rather than hide it: the bench arms
get it at the next journal poll after the counted action was journaled as started, Pi on its start event. Each run
records the longest delay between that start and its Stop (`stopLagMs`: the bench's `StopWatch`, from the action's
journal time; for Pi, from when the runner read the event), and the report gives the largest per case and arm
(`longest delay N ms`, `after reading the event` for Pi). Pi's figure does not measure the time between Pi starting
the tool and the runner reading its event (Pi writing it, the RPC pipe, the decoding): it is the runner's reaction
after reading, not a Stop that reached Pi's tool with no delay. A native tool short enough to
start and end between two polls is a late stop; if the turn also ends before the next poll, the stop never fired
and the run is invalid and played again: both show in the report.

A restart is not the same for every arm, and the report says so: the bench arms reopen an engine that gets a recap of
the journal (`runtime.context` off) or resumes its native session; Pi reopens its own session (`--continue`).

## Metrics per run

Success by the case's checks, wall time, tokens by type (input outside the cache, cache reads, cache writes, output),
API-equivalent cost, tool calls. The bench arms read them from the bench record (`uncachedInputTokens`,
`outputTokens`, `cacheWriteTokens`, `cacheWriteLongTokens` since this pilot). The Pi arm sums the `usage` of each
assistant `message_end` and prices each request with orcharness's own table (`prices.rs`, parsed by
`parsePrices`), long-context tier included. A request without its usage, an assistant message or compaction started
and never ended, or an error reported with every counter at zero (a refusal and a connection cut after the provider
accepted the request look alike) makes the cost unknown, never zero. So does a run that ends with a request possibly
sent and never answered: from a prompt (the runner's `pilot_prompt` marker) or a tool result on, until the assistant
message that answers it ends, as when Pi dies before its first event. So does an abort reported with zero counters,
unless the runner sent it while a tool ran and that tool then ended with Pi's own abort status (`Command aborted`,
`Operation aborted`; an ordinary tool error proves nothing): an abort that comes after the request left but before
its first byte looks the same as one during a tool. The runner's markers are written to `events.jsonl` with Pi's
events, so the cost can be computed again from the log alone. A compaction always leaves
the cost unknown: Pi may run several requests in it (the history, the turn prefix, retries) and reports one summed
usage, counted in the floor at standard rates, never at a tier the requests did not reach. Pi's watchdog holds the
limit on that floor. The bench side does the same when an inference was settled incomplete or an engine reported no
usage. The checks of a Pi run are the case's own, `unchanged` ones read by the runner and the oracle cells played as
for every arm (above): only `cell` and `unchanged` checks, which `test_cases.py` enforces. Pi's events are written
reduced to what the measures read (`piLogEvent`: types, ids, tool names, stop reasons, the four usage counters,
errors), never a tool's arguments or output nor a message's text, since its tools can read its profile; they and its
diagnostics are written with its bearer token and any other secret value the runner holds masked.

Pi runs in orcharness's sandbox launcher: the system, its worktree, session, scratch folder and profile, nothing
else of the home. It needs outbound HTTPS to reach ChatGPT, and the launcher cannot start inside itself (a nested user
namespace is refused), so its tools keep that HTTPS access, which the kernel has not, and can read the Pi profile.

Per case and arm, success and cost share one population, the jobs played: an invalid or failed job counts as not
passed and every paid attempt counts in the cost, per job and per success. Time, tool calls and tokens give the mean,
sample deviation and range over the runs that measured them. The two Claude arms do not get the same cache duration:
the bench runs with `--yes`, which gives `claude-harness` a 5-minute cache (`claude_cache_ttl` in
`kernel/cli/src/bin/orcharness-kernel/cli.rs`, `CLAUDE_CODE_PROMPT_CACHE_TTL`, what the app ships with no human answering), while
`claude-native` keeps Claude Code's own default. Each cache write is priced at its own duration's rate (a write whose
duration Claude Code does not report counts at the one-hour rate, the dearer one).

## Budget

The report's header gives what the ledger counts against the cap and the admission ceiling, split into the spend
measured (whole costs, and the priced floors of the incomplete runs) and the provision charged on top of them for
the attempts whose cost is unknown (`Counted against the cap: ... of which ... measured and ... of upper bounds`).

The cost is the API equivalent computed from token counts, not a bill: subscriptions spend a quota.

- **Per run**: killed once its measured cost reaches `runLimitUsd` (2 USD). The bench arms get `--budget-usd 2` and
  the runner reads their journal every second. Each bench run is started in a session of its own (`setsid`): at the
  limit, at any unpriced usage, once it ended, and if the runner itself gets SIGINT, SIGTERM or SIGHUP, every process
  of that session is killed (`killSession`), whatever process group it made (the Claude Agent SDK bridge makes its
  own). The Pi arm gets `abort`, then is killed after `piAbortGraceSeconds`. A request under way is never cut, so a
  run's worst case, its reservation, is the limit plus the largest single request its model's catalog allows
  (`maxRequest`, each with its `source`): the whole context window at the dearest prompt rate of `prices.rs`, plus the
  longest answer. Opus 5.5, 1 M tokens written to the long cache and 128 k out, 10.56 USD; gpt-6.2-sol under Codex,
  872 k in at its long-context tier and 128 k out, 5.41 USD; under Pi's `openai-codex` provider, 500 k in and 128 k
  out, 3.92 USD. An arm may have more than one such request under way or unseen at once: each reserves as many as
  `unseenRequests` pins for it, with its `source`. Pi tries a lost answer again three times by default (four requests;
  a compaction's two calls fit inside), Claude Code native may run a background agent (two), the others run one at a
  time. Reservations: 23.12 USD for `claude-native`, 12.56 USD for `claude-harness`, 7.41 USD for a Codex run, 17.68
  USD for Pi. The preflight refuses a Pi profile whose `models.json` gives the model a larger context or answer than
  the pinned ones (read from `pi --list-models` as the largest count each printed figure can stand for: `500K` is
  exactly 500000, `500.0K` up to 500049; `piCount`: never underestimated, so a profile may be refused wrongly), or
  whose `settings.json` allows more retries, its own or its transport's (`retry.provider.maxRetries`, `piRetries`;
  `piProfileProblem`).
- **Admission at 130 USD, hard cap at 180 USD** (API equivalent): a run starts only if the ledger's total plus its
  reservation stays at or under `admitCeilingUsd`, 130 USD (`admission`), not the cap. The reservations do not see
  every request: Pi may exhaust its retries more than once in a run and a compaction may call its transport several
  times, Claude Code native may run several background agents and Codex native its own sub-agents, and every engine
  and transport retries a failed request on its own. The 50 USD between the ceiling and `maxCampaignUsd` absorb them:
  the cap holds unless the unseen requests of the runs in flight exceed 50 USD (the worst case found in review is
  about 22 USD). It is not a guarantee that a single run's requests are all reserved. With a 50 USD cap, the
  reservations and the unknown costs of the interrupted Codex turns stopped the dry run after 34 of 75 jobs; with a
  100 USD ceiling, after 60. A run of unknown cost keeps its verdict and is charged its measured floor plus one
  largest request, at most its reservation, but never less than the floor (a floor past the reservation is charged as
  is); with no floor, its reservation. A run the watchdog killed keeps as its floor the highest spend its journal
  showed (`killedCost`). The arm's costs are then upper bounds, shown `au plus` in the report. Every interrupted Codex
  turn settles incomplete (`stop_with_usage` in `orcharness-kernel-engine-codex`): each Codex run of the stop cases is
  charged its floor plus 5.41 USD; an incomplete run is charged its floor plus as many largest requests as its
  reservation counts.
- **Ledger**: `ledger.jsonl`, append-only. Each launch gets its own id: a `reserve` line at its worst case before it
  starts, a `settle` line once it ended, with what it measured (`costUsd`, or `costFloorUsd` for an incomplete cost);
  file and folder are synced after each line (the folder also once the ledger is created, before `campaign.json`
  exists). The total is every launch's first settlement, plus the reservation of every launch never settled; a second
  settlement of an id changes nothing. A job's next attempt is one more than its launches in the ledger, whatever
  `campaign.json` kept, so a launch is never played twice under one number. A resume marks a settled launch whose
  result was lost (once, at the settlement the total counts, its measured cost or floor kept) and plays the job again;
  it deals with open reservations as **Lost runs** says. A missing ledger, or a line it cannot read, stops the runner
  with what the operator may do: a cut last line (a crash during its write) is a reservation whose run never started
  or a settlement whose reservation stays open, so removing it by hand is safe; any other damaged line means the
  campaign is not resumed. The ledger is created once, with the campaign, and opened without creating it afterwards
  (`pilot-ledger.ts`): a ledger gone during the campaign stops the runner. A whole last line that only lost its line
  feed is closed before the next one is written.
- **Lost runs**: each bench run and each Pi process leads a session of its own (`setsid`), which records its id, its
  start time and the machine's boot id in its run's folder (`sessions.jsonl`, synced) before it runs anything
  (`inSession`), for the operator's information. A runner killed without its signal handler (SIGKILL, out of memory)
  leaves its launch open in the ledger, and its engine may still run: the runner cannot prove it stopped, so recovery
  is manual. `--resume <dir>` first locks the campaign and reads the ledger, before the protocol, the prices or its
  arguments (`beginResume`). If a reservation is open, it refuses and lists each open launch (arm, case, repetition,
  run folder, or its `-interrupted` name if an earlier resume renamed it before it stopped, and the sessions it
  recorded, read without waiting and without following a link; a record cut, unreadable, a link or a named pipe is
  named in a warning) with how to check by hand that no engine runs (`pgrep -af "orcharness|claude|codex|pi"`, `ps
  -s <session>`). Once the operator checked and stopped what was left, `--resume <dir> --engines-checked` settles each
  open launch at its whole reservation, nothing measured, so the report counts it as a bound, marks its run
  interrupted (its folder renamed `-interrupted`; reason and folder kept in the settlement, so a later resume rebuilds
  the same result, `rebuildLost`) and goes on (`settleLost`). Nothing checks the operator's word: a resume run with
  that flag while an engine still works can spend beside it. `--dry-run` refuses `--resume` and `--run` before
  touching any campaign, and a campaign (`--data` or `--resume`) inside a dry-run folder is refused before anything is
  written. A runner stopped by a signal kills each child, which may not have called `setsid` yet, and its session,
  signalled again until two passes in a row find no member once the child has ended, and waits for it to end
  (`stopChild`, 5 s at most; without those two empty passes by then, the stop is reported as not confirmed, with the
  members still seen, to check and stop by hand).
- **Fingerprints**: the campaign records the hash of the binaries, the protocol, the vault, the price table and
  every module the runner imports, followed from its imports (`localModules`: `pilot-ledger.ts` included); a resume
  refuses a campaign any of them changed under.
- **Subscriptions**: the campaign stores salted fingerprints in a private `subscriptions.json` alongside its ledger.
  It checks the starting subscriptions before resuming and before reserving another run. A changed sign-in requires
  restoring the starting subscription or starting a new campaign. Reports omit both the fingerprints and the raw
  account identities. Campaigns created before the subscription record existed need a fresh start.
- **One runner**: `runner.lock` in the campaign folder, created exclusively before the ledger is read, held until the
  runner ends: admission and reservation happen under it. A resume reads `campaign.json` once before taking it, only
  to refuse a dry run (anything but `dryRun: false`), and reads it again under the lock. A runner finding it refuses
  to start; a lock left by a runner that died is the operator's to remove once no runner plays the campaign, never the
  runner's.
- **ChatGPT quota**: before each Codex run, the quota of the Codex CLI's login (`orcharness-kernel status` with no home, its
  data, working folder, temporary files and compile caches in the campaign folder, as every probe's: `probeEnv`);
  before each Pi run, the quota of Pi's own account, read from the ChatGPT usage endpoint with the credential `pi auth
  print-bearer-token` gives this process only (never written). At 90 % or unreadable, that arm stops.
- An invalid or failed-turn run is played again once; the same failure three times in a row stops its provider.

The preflight prints an estimate: about 12 USD for the 75 runs (per-run means of the 2026-11-26 reference campaigns,
doubled for these longer cases).

## Commands

```sh
cargo build --bin orcharness                         # the binary the campaign runs and hashes
cargo build -p orcharness-kernel-sandbox --bin orcharness-kernel-sandbox-launch   # Pi's and the checks' sandbox
<key> | bun tools/bench/scripts/pilot.ts                 # readiness of every arm and estimate, no model call
<key> | bun tools/bench/scripts/pilot.ts --run           # the campaign; --arms a,b to play some arms only
<key> | bun tools/bench/scripts/pilot.ts --resume <dir>  # the same campaign after a crash, from its ledger
<key> | bun tools/bench/scripts/pilot.ts --dry-run       # every arm against fake engines, no paid call
bun test tools/bench/scripts/pilot-rules.test.ts
<key> | bun tools/bench/scripts/pilot-vault.ts check         # the cases' validation (test_cases.py), no model
<key> | bun tools/bench/scripts/pilot-vault.ts unseal <dir>   # the hidden files to edit; seal <dir> after
```

Before the first campaign, once, by the owner (interactive sign-ins, with the CLIs' own commands):

```sh
claude auth login --claudeai                             # Claude Code's own login (Claude subscription)
codex login                                              # the Codex CLI's own login (ChatGPT subscription)
pi --agent-dir ~/.pi/orcharness-pilot auth login openai-codex   # Pi's pilot profile, ChatGPT subscription
bun --cwd kernel/claude-sdk run build                           # the Claude Agent SDK bridge of claude-harness
```

A campaign's results go to `results/<date>-pilot.json` and `.md` (`--name` to choose a file name, never a path), a dry
run's to `results/` in its own folder (`<date>-dry-run.json` and `.md`), the run folders to `--data` (default
`~/orcharness-pilot-<time>`; the dry run always uses a fresh `~/.cache/orcharness-pilot-dry-XXXXXX/campaign`
and refuses `--data`; with the ledger, `campaign.json` and one folder per run under `runs/`). The dry
run plays the whole pipeline against the fakes the tests use: `fake_claude.py`, `fake_app_server.py`, and
`fake_openai.py` behind the real, confined Pi; it pins the fakes as the engine programs and refuses to start any
other. It plays fake accounts of its own instead of the CLI logins (`homes` in its `Setup`, null in a campaign): every
probe and bench run names `--claude-home` or `--codex-home` in its folder, so no orcharness process reads the real
`~/.claude` or `~/.codex`. Every arm reaches its planned Stop, the quotas are read, and planned failures play one invalid run, one error,
one restart that loses its context and one run that looks for the oracle (caught by the detector). Pi's fake quota
rises to 95 % before its third repetition, so the quota stop runs and is reported. Without the Claude Agent SDK
bridge, `claude-harness` runs with `claude.sdk=off`, and both the arm table and the notes say so; the other four arms
never use the bridge. The fakes write the reference solutions. The ones the fake provider reads live under the
campaign folder (`.references`); once the dry run ends, however it ends, they and the fakes' staging folder are
removed and each run folder of the campaign keeps only its figures and Pi's reduced events (`wipeAnswers`): no
worktree, Pi work or session, bench journal, `run.log` or diagnostics, which print the fakes' cells. Each dry run
writes into a fresh folder of its own, made by `mkdtemp` (mode 0700): `~/.cache/orcharness-pilot-dry-XXXXXX`
(campaign in `campaign/`, fakes in `fakes/`), whose path it prints at its start and at its end; its probes (the Codex
quota, `pi auth`, the program checks) work in it too, their temporary files and compile caches included, not in the
system's temporary folder; outside it, only Bun keeps its own transpiler cache of the scripts in
`~/.bun/install/cache`. It never touches another folder: old dry-run folders are deleted by hand, and a dry run killed
outright (SIGKILL) may leave answers in its own folder until then. A dry run stopped by a signal kills its processes,
then wipes and purges its answers as its end does, kept reports and `campaign.json` included; its fake servers are
stopped whatever step failed after they started, and each ends by itself when the pilot ends, however it ends (its
standard input, a pipe the pilot holds, closes). A campaign (`--data` or `--resume`) inside a dry-run folder is
refused before anything is written, and so is a resume of a dry run moved elsewhere (`campaign.json` must say `dryRun:
false`). The end-of-run wipe removes a link it finds in place of the runs folder or among the runs without following
it. The runner then checks, in the same `finally`, that no changed reference file, whatever its length and also as a
JSON string holds it, nor any fake's payload, is left anywhere in the campaign folder, its kept reports included
(`answersLeft`); it removes each file that holds one and fails (`purgeAnswers`). Its results are checked the same way
before they are written to `results/`, and are not published if they hold one. The fake engines run with `python3 -I`,
and the fake Claude's sign-in probe with a scratch HOME. Its reports stay in its folder, never in the repository.

## What it cannot conclude

Short in-house cases written for this pilot and three reruns: a direction for each section 4 item, not a general
quality result. Pi's tools keep outbound HTTPS and the kernel's do not; Pi keeps its own defaults otherwise. The price
table has no OpenAI cache-write price: a ChatGPT run that reports cache writes has an unknown cost and is charged its
worst case. The native arms keep their own policies: the detector catches a run that names the hidden material, not
one that would reach it without naming it.
