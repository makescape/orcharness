//! orcharness: harness + native kernel, ChatGPT engines (codex app-server)
//! and Claude (Claude Code in stream-json).
//!
//! - [`cli`]: options and what they resolve
//! - [`term`]: display, event view, cards in the terminal
//! - [`engines`]: engines, connection, required accounts
//! - [`accounts`], [`runs`], [`tasks`], [`usecases`], [`flags`], [`journal`], [`api`], [`search`],
//!   [`secrets`]: the commands
//! - [`workers`]: the workers of `--workers`, plain tasks of the same harness
mod accounts;
mod api;
mod cli;
mod engines;
#[cfg(all(test, unix))]
#[path = "../../../tests/support/executable.rs"]
mod executable_fixture;
mod flags;
mod journal;
mod programs;
mod python_env;
#[cfg(all(target_os = "linux", any(test, feature = "tbench")))]
mod redact;
mod runs;
mod search;
mod secrets;
mod tasks;
mod term;
mod usecases;
mod workers;

use std::process::ExitCode;
use term::{paint, RED};

const USAGE: &str = "\
orcharness-kernel <command> [options]

Accounts (through the official binaries: codex app-server, Claude Code)
  login [--device]            ChatGPT login: browser (OAuth PKCE) or device code
  login --engine claude       Claude login (subscription; --console for the API) through `claude auth login`
                              (--account <id>: another account, see `accounts`)
  accounts                    Claude accounts: main, the CLI's account, other accounts
  accounts add <name>         Adds a Claude account, not logged in (then login --engine claude --account <id>)
  accounts rename <id> <name> Renames a Claude account
  accounts remove <id>        Logs out then removes a Claude account (not the main one)
  logout [--engine claude]    Logs out of the account orcharness uses
  status [--engine claude|codex]   Accounts, quotas, Python, sandbox, data folder
  programs [--json]           Engine programs this command would start (Claude Code, Codex, Claude
                              SDK) and their version, without an account or network: what a bench records

Kernel Python
  python-env                  Interpreter a kernel opened now takes, its packages, what the model reads of it
  python-env prepare          Prepares the orcharness Python environment (venv of the machine's Python, pandas, numpy,
                              matplotlib, pillow, python-dotenv pinned by sha256, from pypi.org, ~30 s) in
                              <data>/runtime/python-env; does nothing when it is ready. Flag kernel.python_env turns it off

Execution
  run <repo> <instruction>... One turn per instruction, in a worktree of the repository
  usecase list                Available use cases
  usecase <name>|all          Plays a case (starting repository, turns, checks, report)
  bench [case...|all]         Same cases with each engine, comparison table
  demo <repo> [cell...]       Scripted engine, without an account or network

Tasks (checkpoint: turn number, base for the start, or the hash of a checkpoint in the journal)
  task restore <task> <checkpoint>
                              Brings the task's folder back to that checkpoint, after a backup
                              checkpoint that undoes it; refused during a turn. A folder worked
                              in place comes back too: it is yours
  task fork <task> <checkpoint>
                              New task started from that checkpoint, with the summary of the turns before:
                              worktree of the same repository, or a new folder for a session without a project
                              (refused for a folder of yours)
  task rebase <task> [--with-conflicts]
                              Replays the task's changes on the project's current commit (flag
                              changes.rebase), after a backup checkpoint that undoes it; refused
                              during a turn. A conflict changes nothing and names its files;
                              --with-conflicts writes them in the task's folder, for a turn to resolve
  task publish <task> [--branch name] [--message text] [--allow-tainted]
                              Flag changes.publish: one commit (last checkpoint on the task's
                              base) on a new branch orcharness/<name> pushed to origin with your
                              git credentials, never forced, then a draft pull request (gh
                              logged in) or its address. Project, index and existing branches untouched;
                              refused during a turn, for a folder in place or without a change, if
                              the change holds a secret file or value (no exception),
                              and for a tainted task unless --allow-tainted (noted in the journal)
  task delete <task>
                              Deletes the task's data and its isolated worktree for good.
                              A running turn blocks the deletion.

Checks
  journal check               Analyzes the journal: unfinished turns, runs without a decision, cards without
                              an answer, unchecked tools, secrets in clear, provider refusals and limits,
                              transcripts up to date. Exit code 1 if there is an error
                              (--since 24h by default, --task, --json)
  journal transcript <task>   The task's transcript, projected from the journal (--json: raw NDJSON)
  journal rebuild             Rewrites the transcripts from the journal (--task: one only)
  secret list                 Identities of the secret broker (flag secrets.broker, secret-identities.json):
                              hosts and whether a value is stored (never the value)
  secret set <name>           Stores the value of a declared identity in the machine's vault
                              (keychain on macOS, private files otherwise): read from standard input, or
                              typed without echo in a terminal, never as an argument
  secret remove <name>        Removes an identity's value from the vault
  flags                       Feature flags: value, origin, stage
  flags set <name> on|off|default
                              Stores a flag in the data folder (flags.json)

Search (orcharness.grep outside a task, to measure; flag search.grep or search.index)
  search <folder> <regex>     Lines found in the files git sees, then the time of each pass
                              (--repeat n). With search.index: waits for the HEAD's index and compares each
                              answer with a full scan; exit code 1 if they differ (--json)

Local API, read-only (Unix socket 0600 in the data folder, no TCP)
  api serve                   Serves /v1/health, /v1/tasks, /v1/tasks/<id>/events|transcript, /v1/check,
                              /v1/search, /v1/events until Ctrl-C (--socket for another path)
  api get <path>              One GET request, answer on stdout (e.g. api get /v1/tasks?since=7d)
  api follow                  Follows new events as NDJSON (--after <seq> to resume)

Engines (--engine, --engines), named provider@harness
  codex@orcharness    ChatGPT, run_code in the orcharness kernel (default)
  codex@natif     Native Codex: its tools, its workspace-write sandbox, no approval
  claude@orcharness   Claude, run_code in the orcharness kernel, no Claude Code tool
  claude@natif    Native Claude Code: its tools, its Bash sandbox, edits accepted
  claude@bypass   same in bypassPermissions: no approval, only the sandbox protects
  cursor@natif    frontiere case only: Cursor's cursorsandbox, default policy, no model
                  (outside bench's four default engines)
  opencode@orcharness OpenCode through ACP, its account and providers, run_code in the orcharness kernel,
                  none of its tools (ORCHARNESS_KERNEL_OPENCODE, otherwise opencode from PATH; outside the default engines)
  Old names accepted: orcharness, codex, orcharness-claude, claude, claude-bypass, cursor

Options
  --review-config <JSON> Review policy (trigger, reviewer, checks and limits), with runtime.verify=on
  --consigne-file <f>   run: one instruction read from a file, after those of the command line
  --goal                run: the instructions form a goal the harness pursues from turn to turn
                        (turns runtime.goal on); exit 0 if reached, 3 if blocked or a limit is reached, 1 otherwise
  --goal-check <cmd>    run --goal: command run when the model says the goal is reached (repeatable)
  --goal-max-continuations <n>, --goal-max-minutes <m>, --goal-max-tokens <n>
                        run --goal: limits of the goal (40 continuations, 240 minutes, no token cap)
  --background-wait <m> run: minutes to wait for the background commands the model left
                        after the last instruction, with a turn at each end (30 by default, 0: none)
                        (repeatable); its text does not appear in the process list
  --request-review      Asks for a review at the next candidate, even with a manual policy
  --flag <name>[=on|off] Turns a feature flag on or off for this command (repeatable;
                        also ORCHARNESS_KERNEL_FLAGS=name=on,other=off; order: default < file < env < option)
  --toolchain <folder>  Tool folder (e.g. ~/.config/herd-lite/bin for php) the kernel can read and run,
                        added to its PATH and journaled; refused if it would open the home folder (repeatable)
  --mcp <name>=<sse|http>:<URL> | <name>=stdio:<JSON array>
                        MCP server of the task, reached by the harness and called from the kernel with
                        tools.<name>.<tool>(...); each call goes through the policy (repeatable). URL in http:// or
                        https:// (the system's certificates). stdio: command as a JSON array of strings, e.g.
                        --mcp 'fs=stdio:[\"npx\",\"-y\",\"server\"]', started outside the sandbox with your rights
                        (your environment, in the task's folder); refused on Windows
  --since <duration>    journal check: 30m, 24h, 7d or all (default 24h)
  --task <id>           journal check: one task only
  --json                journal check: JSON report; journal transcript: NDJSON; search: answer;
                        programs: orcharness-programs/1 object
  --socket <path>       api: socket to use (default: <data>/api.sock)
  --after <seq>         api follow: resume after this event (default: the last one)
  --yes                 Accepts every card (otherwise: a question in the terminal: y, t for the turn, T for the task)
  --grant <scope>       With --yes: once (default, card by card), turn or task; a protected path card
                        always stays card by card
  --model <id>          Codex model (default: Codex's)
  --effort <level>      Codex reasoning effort: low, medium, high, xhigh or max
                        (default: the model's)
  --claude-effort <n>   Explicit Claude effort (low, medium, high, xhigh, max)
  --claude-model <id>   Claude model (default: Claude Code's)
  --opencode-model <id> OpenCode model, provider/model (default: OpenCode's)
  --claude-cache-ttl <5m|1h>
                        Cache duration of claude@orcharness (default: 5m with --yes, otherwise Claude
                        Code's, 1 h with a subscription). 5m writes at 1.25x instead of 2x: cheaper if
                        requests follow each other within 5 min, dearer after a longer pause.
                        Native Claude Code always keeps its own setting
  --claude-refusal-fallback
                        Lets Claude Code replay a refusal on another model (off by default:
                        the tested model stays the same and the refusal shows in the bench)
  --data <folder>       Data folder (Linux: $XDG_DATA_HOME/orcharness or ~/.local/share/orcharness,
                        macOS: ~/Library/Application Support/orcharness, Windows: system drive)
  --codex-home <dir>    Reuses an existing CODEX_HOME (e.g. ~/.codex) instead of the isolated account
  --user-rules          Reads the user's rules as Codescape does: ~/.config/orcharness/AGENTS.md,
                        then the native agent's (~/.claude/CLAUDE.md, ~/.codex/AGENTS.md)
  --credentials <mode>  keyring | file | auto: where Codex stores its tokens
                        (default: keyring on macOS, file on Linux and Windows)
  --claude-home <dir>   CLAUDE_CONFIG_DIR to use instead of the isolated account
  --account <id>        Claude account (login, logout, status, run): default, cli or an added account;
                        Codex login: default only, the managed account even if the Codex CLI is logged in
  --console             Claude login: Anthropic Console billing instead of the subscription
  --turn-timeout <s>    Timeout of a turn between two tool results, extended while the model
                        is still writing, up to 4 times (default 900)
  --cell-timeout <s>    Longest run of a kernel cell (default 60)
  --kernel-memory <MiB|off>
                        Memory of a kernel and its processes (default: half the RAM, between 2 and
                        32 GiB; no cap by default in a ORCHARNESS_KERNEL_SANDBOX=container container)
  --cell-cpu <s|off>    CPU time of a cell, all processes and cores of the kernel (default 4 x --cell-timeout)
  --max-tool-calls <n>  Tool calls allowed per turn (default 64)
  --code-mode           run: enable job diagnostics in Python (experimental)
  --budget-tokens <n>   Budget of each task started, in tokens (input, cache and output, all turns included):
                        warning at 80% (budget.warning), the turn stops at 100% after its checkpoint
                        (turn.failed, reason budget); no turn starts after that
  --budget-usd <amount>
                        Same in dollars, equivalent API cost (dated price table of orcharness-kernel-core); no
                        longer applies once a model without a known price serves (budget.unpriced)
  --max-agents <engine=n,...>
                        Turns of one engine at the same time, all tasks included (e.g. codex=2,claude=3);
                        beyond that, the turn waits for a place (turn.queued) instead of starting
  --in-place            run: works in the repository itself, without a worktree. Only in a
                        dedicated container, with ORCHARNESS_KERNEL_SANDBOX=container: the container then serves as
                        sandbox (the container's network and files open to the kernel, journaled).
                        Bench only: binary built with --features tbench
  --workers             run, usecase, bench: the task gets spawn_task, plan_tasks, wait and result; each
                        worker is a task of the same harness, on a worktree, with the command's engine, model,
                        effort and account, stopped at the end of the command. codex@orcharness or
                        claude@orcharness only; refused with --in-place and without the orchestration feature;
                        journaled in task.created (runOptions). Off by default
  --claude-api-key-file <file>
                        Bench only (--features tbench, refused elsewhere): claude@orcharness with the
                        Anthropic API key read from this file, deleted at once, given to Claude Code as
                        ANTHROPIC_API_KEY, masked everywhere, the command's output included. Never an OAuth token
  --claude-oauth-token-file <file>
                        Bench only (--features tbench, refused elsewhere): claude@orcharness with the token
                        of the operator's claude setup-token, read from this file deleted at once,
                        given to Claude Code as CLAUDE_CODE_OAUTH_TOKEN, masked everywhere, the
                        command's output included. Excludes --claude-api-key-file
  --codex-login-file <file>
                        Bench only (--features tbench, refused elsewhere): codex@orcharness with a
                        ChatGPT access token and its account, read from this JSON (access_token, account_id)
                        deleted at once; lent to Codex without a refresh token, never written,
                        masked everywhere, the command's output included. Expired token: refused
  --cases <folder>      Folder of the use cases (default: kernel/bench/fixtures)
  --engine <engine>     Engine of run and usecase (default codex@orcharness)
  --engines <a,b...>    bench: engines compared (default: the four)
  --repeat <n>          bench: passes per case and per engine; search: passes (default 1)
  --bench-dir <dir>     bench: results folder (default: ../apps/inspector/runs, one file
                        YYYY-MM-DD_HH-MM-SS.md per bench, read by the inspector, Benchmarks page)";

fn main() -> ExitCode {
    orcharness_kernel_platform::start_with_no_signal_blocked();
    if std::env::args().skip(1).eq(["--version".to_owned()]) {
        println!("orcharness {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    orcharness_kernel_sandbox::run_launcher_if_asked();
    let options = match cli::parse() {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    // Dropped at every return of `main`: what is still in its pipes is written out.
    #[cfg(all(target_os = "linux", feature = "tbench"))]
    let _redaction = match options.bench_secrets() {
        secrets if secrets.is_empty() => None,
        secrets => match redact::install(&secrets) {
            Ok(redaction) => Some(redaction),
            Err(error) => {
                eprintln!("bench secret filter failed ({error}): stopping");
                return ExitCode::from(2);
            }
        },
    };
    let positional: Vec<&str> = options.positional.iter().map(String::as_str).collect();
    let result = match positional.as_slice() {
        ["login"] => accounts::login(&options).map(|_| true),
        ["logout"] => accounts::logout(&options).map(|_| true),
        ["status"] => accounts::status(&options).map(|_| true),
        ["accounts"] => accounts::list(&options).map(|_| true),
        ["accounts", "add", name] => accounts::add(&options, name).map(|_| true),
        ["accounts", "rename", id, name] => accounts::rename(&options, id, name).map(|_| true),
        ["accounts", "remove", id] => accounts::remove(&options, id).map(|_| true),
        ["run", repo, consignes @ ..] => {
            match runs::run(
                &options,
                repo,
                &consignes.iter().map(|c| c.to_string()).collect::<Vec<_>>(),
            ) {
                Ok(Some(status)) => return runs::goal_exit(status),
                outcome => outcome.map(|_| true),
            }
        }
        ["usecase", which] => return verdict_code(usecases::usecases(&options, which)),
        ["bench", which @ ..] => return verdict_code(usecases::bench(&options, which)),
        ["demo", repo, cells @ ..] => runs::demo(
            &options,
            repo,
            &cells.iter().map(|c| c.to_string()).collect::<Vec<_>>(),
        )
        .map(|_| true),
        ["task", "restore", task, checkpoint] => {
            tasks::restore(&options, task, checkpoint).map(|_| true)
        }
        ["task", "fork", task, checkpoint] => tasks::fork(&options, task, checkpoint).map(|_| true),
        ["task", "rebase", task] => tasks::rebase(&options, task).map(|_| true),
        ["task", "publish", task] => tasks::publish(&options, task).map(|_| true),
        ["task", "delete", task] => tasks::delete(&options, task).map(|_| true),
        ["secret", "set", name] => secrets::set(&options, name).map(|_| true),
        ["secret", "remove", name] => secrets::remove(&options, name).map(|_| true),
        ["secret"] | ["secret", "list"] => secrets::list(&options).map(|_| true),
        ["flags"] | ["flags", "list"] => flags::list(&options).map(|_| true),
        ["flags", "set", name, value] => flags::set(&options, name, value).map(|_| true),
        ["journal", "check"] => journal::check(&options),
        ["journal", "transcript", task] => journal::show_transcript(&options, task).map(|_| true),
        ["journal", "rebuild"] => journal::rebuild_transcripts(&options).map(|_| true),
        ["api", "serve"] => api::serve(&options),
        ["api", "get", target] => api::get(&options, target),
        ["api", "follow"] => api::follow(&options).map(|_| true),
        ["search", dir, pattern] => search::search(&options, dir, pattern),
        ["programs"] => programs::show(&options).map(|_| true),
        ["python-env"] => python_env::status(&options).map(|_| true),
        ["python-env", "prepare"] => python_env::prepare(&options).map(|_| true),
        ["help"] => {
            println!("{USAGE}");
            Ok(true)
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("{} {error}", paint(RED, "error:"));
            ExitCode::FAILURE
        }
    }
}

/// 0 passed, 1 failed, 2 invalid: a script tells a score from a run that measured nothing.
fn verdict_code(result: Result<orcharness_kernel::usecase::Verdict, String>) -> ExitCode {
    match result {
        Ok(verdict) => ExitCode::from(verdict.exit_code()),
        Err(error) => {
            eprintln!("{} {error}", paint(RED, "error:"));
            ExitCode::FAILURE
        }
    }
}
