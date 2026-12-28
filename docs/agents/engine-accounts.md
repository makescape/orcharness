<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Engine accounts

> Current state. The target model (provider instances, based on T3 Code, decision of 08/11/2026) is in
> `provider-instances.md`: all new account code follows it, and each migration step updates that file.

**Claude** follows the t3code model (decision of 05/11/2026): the user signs in within orcharness, Claude Code
keeps its login in a `CLAUDE_CONFIG_DIR`, and reads and renews it itself. orcharness never reads, passes or renews
a token, and makes no inference using this account. No direct API calls with the Claude Code identity. The same rule
holds for Codex and Grok, in Kernel and in Bash (DEV-INS-325, 28/12/2026): **the official program signs in, keeps its
login and renews it; orcharness names it the folder, never opens it**.
The account and quotas are read from the control protocol, without inference: `initialize` (`account`) and `get_usage`
(`rate_limits`, as in T3 Code), in `engine/account.rs` of `orcharness-kernel-engine-claude`; the journal (`engine.claude.rate_limit`,
which carries the account) is the fallback. A session refuses to start without a sign-in: `claude auth status` says so
(`ClaudeEngine::connect`), except for a session prepared ahead, whose engine process is started first and whose
`initialize` answer is the check when it names an account with its token source (`connect_started`, 01/12/2026,
[prepared sessions](prepared-sessions.md)); `auth status` still decides when it names none. Hermes has two separate paths: its direct Anthropic provider and its
experimental official plugin that drives the CLI. See [Claude, OAuth, and context control](claude-runtime-context.md)
for their differences, the 09/11/2026 sources, and proposed consequences for our runtime.

Multiple Claude subscription accounts (request of 06/11/2026): `default` is `claude-home`, the others live in
`claude-accounts/<id>/` in the data, with an `account.json` (name, date, never a secret). Sign in with
`claude auth login --claudeai` (`--email` optional), never setup-token or `CLAUDE_CODE_OAUTH_TOKEN`. An API key
does not exist yet: it will come as an instance method (`provider-instances.md`, decision of 08/11/2026), never
through the inherited environment, whose `ANTHROPIC*` variables remain removed.
The account is selected in `ModelPicker` and passed with the session (`account` in commands, absent = `default`);
`task.created.account` journals it, `task.engine_changed` carries `fromAccount` and `toAccount`, and resume reads it
(`journaled_account`, `default` for an older journal). Changing it follows the engine-change path. Sub-agents use the
task's account; sub-agents of a Codex task use the default account. Removing an account is refused while a session
uses it or a sign-out for that account is in progress. A sign-in still pending (an added account whose page was closed,
08/11/2026) no longer blocks removal: `reserve_removal` (`logins.rs` in `orcharness-kernel-host`) cancels it, then waits for its
reservation to drop, which happens only after `claude auth login` is killed and waited for (`login_detached_as`), so
the folder is no longer being written when it is deleted; after 40 s (`SIGN_IN_STOP`, longer than the 30 s for
`claude auth status`, which does not read the cancellation), removal fails and the account stays. This wait happens
outside the session lock, which the check "no session on this account" then reacquires for the duration of removal.
The console also cancels the sign-in it knows about before calling remove, for an older `orcharness-kernel-server` that still
refuses it ("Réessayer" (retry) works). `default` cannot be removed: it remains the account of a session without
`account`. When not signed in, it leaves a machine's list as soon as another account can run (`shown`, called by
`claude_account_list`, the `AccountBook` on the Claude entry in `orcharness-kernel-host/src/engines.rs`, request of 07/11/2026),
except during its sign-in; by itself, it remains, because signing into it is the entry point.
These accounts are named Claude only in this entry and in the engine crate: the host serves them through
`HarnessHost::engine_accounts` and related methods, the console through `loadEngineAccounts` and
`useEngineAccountsOn(engine, machine)` (`accounts.ts`, provider lists), and "Forfait et usage" (plan and usage), "Réglages → Connexions" (Settings → Connections)
(`HostAccounts`), `ModelPicker` and "Nouvelle session" (New session) use them for every engine whose registry says `accounts`.
The last selected account is stored per provider, `escape-<provider>-account-v1`: `orcharness-claude-account-v1` for
Claude, the previous key. A session has only one `account`, that of the engine with multiple accounts (`accountsEngine`:
its own, otherwise the first in the registry).

The **CLI account** (`cli`, "Compte du CLI" (CLI account), request of 06/11/2026, based on T3 Code) replaces the rule
"escape does not borrow the login from `~/.claude`": Claude Code runs there with its default configuration, without
`CLAUDE_CONFIG_DIR` and with the real HOME, with the same isolation flags as every orcharness session
(`--setting-sources=`, `--safe-mode`, `--strict-mcp-config`, `--tools ""`, `--disable-slash-commands`,
`CLAUDE*` and `ANTHROPIC*` variables removed). It uses `--no-session-persistence` whenever it runs
in the user's own `~/.claude`. Listed only if `claude auth status` says
it is signed in; orcharness does not sign it in or out, writes nothing in `~/.claude`, and its menu only keeps
"Actualiser" (Refresh).
Under Seatbelt with `engine.sandbox`, the profile opens `~/.claude` and `~/.claude.json` with their sibling files
`~/.claude.json.<suffix>` allowed to be created (`writable_siblings` in `orcharness-kernel-sandbox`, a Seatbelt regex), nothing
else from HOME, because Claude Code saves it by taking a lock `~/.claude.json.lock` and renaming a
`~/.claude.json.tmp.<pid>.<hex>` (measured on 07/11/2026 with 2.1.319: without them, its lock is refused and the save
is lost, without the turn failing). On Linux and Windows with `engine.sandbox`, enabled by default since 08/11/2026
(DEV-ESC-85, `permission-modes.md`), neither Landlock nor an AppContainer grants that family of names: **the CLI account
starts nothing there** (`CLI_UNCONFINABLE`, DEV-INS-325, 28/12/2026). It stays listed with its reason
(`CLI_UNCONFINABLE_REASON`): sign in once to an account of the app. From 02/12 to 28/12/2026 orcharness read the CLI's
current access token there and passed it to Claude Code; Anthropic's terms leave the credentials of a subscription to its
own programs ([legal and compliance](https://code.claude.com/docs/en/legal-and-compliance)), so that path is removed with
its renewals, its private transcripts and its account binding. A task it left behind restarts from its recap.
On macOS nothing changes (keychain, Seatbelt grant above). The SSH machine (`host`) runs it as on macOS, without a profile.

A sign-in takes no code from a client either: `harness_login_code` is gone. Claude Code opens the browser itself; where
none answers, the account's view gives the command to run in a terminal of that machine (`signInCommand`,
`accounts::terminal_sign_in`), and Claude Code asks for the page's code there.

The **default account falls back on the CLI login** while it has none of its own, as Codex's does (`cli_fallback`,
`ClaudeConfig::on_cli_login`, 02/12/2026, as t3code and Synara detect an existing login): when `claude auth status`
says `claude-home` is signed out and the CLI's Claude Code is signed in, the engine starts on the CLI account instead.
The default account's own login always comes first and is never replaced by the CLI's. The rule is Codex's (its default
account runs on `codex-home`, else the CLI's login, whoever named it): in the host the main instance (`claude`, the
default account), whether the window names it (it always does) or a client its account or nothing is named (a
sub-agent on another engine), sets `Bound::cli_fallback` (`bind_entry`, 06/12/2026; from 02/12 it was set only when
nothing was named, so no session of the window ever fell back and a machine signed in only through Claude Code was
refused with `NOT_LOGGED_IN`); the CLI's runs, with or without `--account default`. Another account's instance, an
API key, an OpenRouter gateway or a home named with `--claude-home` never falls back. With neither signed in the start
is refused with `NOT_LOGGED_IN`, which names `claude auth login` beside orcharness's own sign-in. The listing already leaves a signed-out default account out beside the CLI account
(`shown`), which is then the first one. `orcharness-kernel login --engine claude` without `--account` says "Already logged in
through Claude Code" instead of starting a sign-in, only once the start path's own check passes (`cli_login_usable`);
otherwise it says why and signs in orcharness's own account (`--account default` does so anyway). `orcharness-kernel
status` says "via Claude Code (login du CLI)". The same for Codex: the CLI's runs take `codex-home`, else the login of the
Codex CLI (`with_cli_login`) once `codex-home` says it has none; `orcharness-kernel login` says "Already logged in to
ChatGPT through the Codex CLI" once Codex itself answers so, and its sign-in and sign-out only ever touch
`codex-home` (`kernel/cli/tests/cli_login.rs`). Secret values are masked in Claude Code's stderr before it is cut short
(`stream::Masker`, values cut between two reads included), errors keep a short redacted tail
(`engine_exit::masked_tail`).

**Outside the sandbox** (Linux, macOS and Windows alike, unless said; never a model call). The user's official CLIs acting
on their own login, by design:
- `claude auth status --json` in the CLI's own configuration (`auth::cli_status`): reads whether the CLI's Claude Code is
  signed in, for the listing, `status`, `login` and the sign-in check of the CLI account; renews nothing (measured).
- `claude auth login` itself, into orcharness's isolated account folder, on Linux and Windows (`linux.md`), and
  the CLI binary's Codex sign-in on Windows (an AppContainer receives no localhost callback).
- `codex app-server` on a orcharness account's own home in the machine host (`orcharness-kernel-host`, so
  `orcharness-kerneld` and the app), on every platform: the window's sign-in and sign-out (`harness_login`,
  `harness_logout`) and its account reads (`harness_account`). `codex_config` builds it from `CodexConfig::isolated`,
  which sets no engine profile (`sandbox: None`).
- `grok login --device-auth`, `grok logout` and `grok agent stdio` in the home of a Grok account, to sign it in and out and
  to ask who is signed in and where the plan's limit stands (`kernel/engine-acp/src/grok.rs`); no session, no model.
- `<program> --version`, to choose and show the installed programs.
Everything else stays in the sandbox: from the CLI binary, the status reads of orcharness's own accounts and Codex's
app-server for its own home, its sign-in included (Linux and macOS); and every engine.

**Grok subscription** (DEV-TOAUTH-2 to 5, 12/12/2026; official program since 28/12/2026, DEV-INS-325)

Kernel runs xAI's own program over the Agent Client Protocol (`grok agent stdio`, which xAI documents for other
applications), in `kernel/engine-acp/src/grok.rs`. The direct driver of 12/12, which kept the tokens and called the CLI's
proxy with its headers, is removed. Bash runs the same program without a session (`bash/src/native.rs`).

What keeps its model on the kernel, as the contract test checks it with the real program and a fake xAI on the loopback
(`kernel/engine-acp/tests/grok.rs`, `ORCHARNESS_KERNEL_GROK`, validated with 1.0.116):

- An agent profile leaves it `search_tool` and `use_tool`, which reach the kernel's MCP server alone. Both `tools` and
  `disallowedTools` are needed: a name it does not know in `tools` brings its whole set back.
- The profile is on the command line (`--agent-profile`). Given with the session, it is lost by `session/load`, and the
  model gets its own shell back.
- `GROK_CLAUDE_*_ENABLED=0`, `GROK_CURSOR_*_ENABLED=0` and a `HOME` of its own: otherwise it starts the MCP servers and the
  hooks the user set up for Claude Code and Cursor.
- Its session opens in an empty folder and its sandbox denies the project. `yoloMode` turns off its own judge of the calls:
  the kernel's cards decide.
- Any other tool, or any other MCP server, ends the session (`grok::strayed`). So any version of the program runs.

Accounts:

- Each has a folder, `grok-home/<account>/agent/` (0700), with its `GROK_HOME` in `home/`. The program signs in there by
  device code (`grok login --device-auth`); the daemon shows xAI's page and its code, and nothing else.
- `grok-cli` is the login of the machine's CLI, named to the program where that CLI keeps it (`GROK_AUTH_PATH`): it renews
  it there, under the lock beside it. Seatbelt opens `~/.grok/auth.json` and its siblings alone. Landlock cannot, so on
  Linux under `engine.sandbox` that account is refused with its reason, as Claude's and Codex's are.
- `grok` uses its own login first. Only the absence of that login permits the CLI's. A named account never changes.
- `_x.ai/auth/info` and `_x.ai/billing` say who is signed in and the plan's window (`accounts/grok/quota.rs`): not
  documented by xAI, read when the account is shown, never at a start. An unread limit leaves the account connected.
- An account signed in before 28/12 asks to be signed in again; its former `credentials.json` goes at that moment, or when
  the account is signed out or removed.

Gone with the direct driver: the choice of a context window and of a compaction threshold (the program compacts by
itself), and Grok on a machine without the program. Kernel's Grok does not run on Windows, as no ACP agent does.

**ChatGPT sign-in** (DEV-TOAUTH-6, 11/12/2026)

Orcharness uses the [Codex CLI path in T3 Code](https://github.com/pingdotgg/t3code/blob/main/apps/server/src/provider/CodexCliAuth.ts).
The official [app-server account methods](https://developers.openai.com/codex/app-server/)
already own the browser callback, device authorization and token exchange. This keeps
one credential owner per account and avoids implementing a second OAuth client.
Claude Code likewise handles its own login, with a final `auth status` check.
- `orcharness-kernel login --engine codex` (CLI binary): app-server under the engine profile on Linux and macOS (flag
  `engine.sandbox`, on by default), without one on Windows. By device code on Linux (`auth::DEVICE_CODE_ONLY`), where the profile listens on no port so the
  browser's localhost callback never comes back, and wherever `--device` is given; elsewhere the browser and its
  localhost callback. The URL and code are printed.
- A local daemon advertises `loginMethods: ["browser", "device"]` for Codex in `harness_engines`.
  `harness_login` accepts `provider: "chatgpt"`, an optional `account` and an optional
  `loginMethod`. An explicit browser flow uses the official helper on that machine,
  including Linux. The device flow opens no browser. Omitting the method preserves
  the platform default (device on Linux, browser elsewhere). The SSH server only
  accepts explicit `device` for ChatGPT. The URL and the code to type are read with
  `harness_login_device_code` (same params as `harness_login_url`: `provider`, optional `account`), which answers `null`
  until app-server gave them, then `{ "url": "...", "code": "..." }` until ChatGPT authorizes the sign-in
  (`account/login/completed`): the code and the link are spent then and both reads answer `null`, while the account
  stays reserved for the checks that follow. `harness_login_url` keeps answering the bare URL, the device code's one
  included. Both reads project one prompt. Cancellation clears it immediately.
  A successful notification must carry the active login ID. A final `account/read`
  must confirm a ChatGPT account before the client sees a successful sign-in.
- The daemon binds a pending provider sign-in to the connection that started it.
  When that client disconnects, it cancels that attempt and clears its prompt.
  A second client closing has no effect on the first. The account stays reserved
  while the provider finishes cancellation.

**Where Codex keeps an Orcharness account's login** (`cli_auth_credentials_store`, `CodexConfig::isolated`): `file`
on Linux and Windows, `auth.json` in the account's `CODEX_HOME` (a folder private to the user); `keyring` on macOS. The
sandboxed app-server that runs the turns reaches no system keyring on Linux (the engine profile grants neither the D-Bus
session bus nor `/run/user`; measured by a review with Codex 0.171.0 under `--landlock-only`: `login status` failed
with `failed to load CLI auth from keyring … Operation not permitted`, and reached `Not logged in` with `file`) nor on
Windows (AppContainer). Linux uses `file` since 02/12/2026: a login an earlier build left in the keyring is not
migrated, since the sandbox could never use it; sign that account in again.

Codex alone reads and renews a login, in the `CODEX_HOME` of its account: every turn runs there, whatever the store
(DEV-INS-325, 28/12/2026; from 12/12 a turn on a file-backed account ran in a separate home and was given its access
token). The daemon checks after a sign-in that the file is there, and restricts it to the user (0600 on Unix).
The login of the machine's own CLI is reached from `codex-cli`, a home of orcharness's that links to `auth.json` and
`auth.lock` of the CLI (`CodexConfig::on_cli_login`): Codex saves through the link, in place up to 0.166 and by a rename
beside the real file from 0.167, under the lock the user's own Codex takes. Seatbelt opens those files and
their siblings by name (`writable_siblings`), nothing else of `~/.codex`. Landlock grants a folder or nothing, and Windows
makes no such link for a plain user: there the CLI account is refused with its reason (`cli_unconfinable`), under
`engine.sandbox` on Linux and always on Windows. An access token given by hand to a benchmark
(`--codex-login-file`) is the only one that ever crosses the app-server connection.
Two identities: with the managed `default` account signed in as A in the keyring and the Codex CLI signed in as B,
the account's home now looks signed out, so its runs fall back on the CLI's login (`with_cli_login`) and use B, and
`orcharness-kernel login` alone says "Already logged in to ChatGPT through the Codex CLI". To get A back, sign the managed account
in from a window (`harness_login` on that account), or from the CLI on the daemon's own data:
`orcharness --data <dataDir> login --account default`, `<dataDir>` as `harness_status` answers it, the absolute folder the
daemon opened (its `ORCHARNESS_KERNEL_DATA`, relative or set by a service where this terminal does not see it); when the daemon runs on the default
folder of the same user, leave `--data` out. The CLI reads only `--data` (else its default folder): with another one
it would sign in another folder's account and leave the daemon's on B, and it refuses an empty `--data` (an unset
variable), which would put the data in the current folder. Codex accepts `default` alone there, and refuses it with `--codex-home`, which could be the CLI's home
signed in as B. Both sign in the account's own home, never the CLI's, and a home with a login of its own never
borrows the CLI's.

The `claude@natif` bench engine (`bench --account cli`)
does not have these flags, since it measures Claude Code as-is: it receives `--setting-sources=project,local` and
`--strict-mcp-config` to leave out settings, plugins, hooks, global `CLAUDE.md` and MCP servers from `~/.claude`,
as with the empty folder for the `default` account (measured on 07/11/2026: otherwise 172 MCP tools and 10 k context
tokens). `project` alone still let Claude Code's walk up the task's parent folders reach the home folder: for a task
under `~`, `~/.claude/CLAUDE.md` and `~/.claude/rules` came in as project memory (measured with 2.1.336, 4 474 tokens
a request in the pilot of 03/12/2026). Since 04/12/2026 `--settings` also sets `claudeMdExcludes` to
`<home>/.claude/**` (an absolute path: `~` is not expanded there), and the task's own `CLAUDE.md` stays
(`native_claude_on_the_cli_login_leaves_the_global_claude_md_out`, offline contract test). A `CLAUDE.md` at the root of
the home folder is still read for a task under it, as Claude Code reads it for any project there. The `default`
account's native run walks up the same real home and was not changed. The `bench` table records the account
(`claudeAccount`). The binary is found as in T3 Code: connection
shell PATH (`orcharness-kernel-platform/src/shell_path.rs`), shell wrappers ignored, npm `.cmd` shim followed to the `.exe`.

**Codex** uses `codex-home` first, otherwise the login of the Codex CLI through `with_cli_login()`, in a home linked to
it (above). orcharness never copies nor opens that file, and never renews the login instead of Codex.
During a turn, an `account/rateLimits/updated` window past one of Claude Code's early-warning thresholds (2.1.333: the
five-hour window at 90 % within its first 72 %; the weekly one at 75 %, 50 % or 25 % within its first 60 %, 35 % or
15 %) journals `engine.codex.rate_limits` once per threshold and reset (`windows`: `limit` as `codex-secondary`,
`usedPercent`, `threshold`, `windowDurationMins`, `resetsAt`), which the transcript shows as a notice.

A thread can change engines (request of 06/11/2026, replaces "a thread cannot change engines"): the `ModelPicker` rail
shows both engines, and only choosing a model from the other one takes effect, starting with the next message.
`setSessionEngine` keeps `runningEngine` until then; `deliverMessage` then closes the task and reopens it on the new
engine (`switchHarnessEngine`, `harness_resume`), with the summary and a new kernel. `task.engine_changed`
(`record_engine_change`) records it in the thread and identifies the engine for each turn; the previous engine can be
read from `engine.<name>.…` events. Since 07/12/2026 a host announcing `engineSwitchProtocol: 1` also switches an open
session in place, its kernel kept, when `harness_send` names `engine` ([engine-switch.md](engine-switch.md)). An engine whose process stopped restarts the same way, in the same session, on the
next turn (DEV-ESC-100, 08/11/2026, `engine-restarts.md`).

The model and effort are selected in the composer. The catalog comes from the engine (`harness_models`: `codex debug models`,
Claude Code's `initialize`, without inference), and the choice is sent with every message (`Turn.model`,
`Engine::set_model`), stored on the local session (`setSessionModel`). It applies to this and subsequent turns without
restarting the engine: `turn/start` for Codex, `set_model` and `apply_flag_settings` in Claude's control protocol.
Codex `ultra` effort has been removed: it delegates to sub-agents, which are disabled in orcharness. Fast mode follows the
same path (`ModelChoice.fast`, `ModelInfo.fast`): Codex declares it per model (`service_tiers`) and receives it as
`serviceTier` on `turn/start`; Claude Code declares it through `supportsFastMode` and receives it through
`--fast-mode on` and then `apply_flag_settings` (`fastMode`); without this, an SDK session returns
`sdk_opt_in_required`. It costs more usage, and Claude also uses usage credits.
With the CLI login, `codex-home` has no account: `codex debug models` returns the embedded list there, without the
account's models. `cli_catalog` reads the CLI's `models_cache.json` directly for an accepted writer version.
For a different writer, the selected binary first parses just the models in its private home with
`debug models -c model_catalog_json=…`. A rejection falls back to its normal list. This never changes the
accepted executable versions. Both `harness_models` and `harness_model_catalog` can include an
optional ISO `releaseDate` from the local provider catalog or the endpoint's creation timestamp.
Missing dates are omitted. Claude aliases use the resolved model for the lookup. These verbs depend on versions: recheck them when changing `CODEX_VERSION` or
`CLAUDE_VERSION`, and a verb missing from a newer Claude Code fails the turn that uses it.

`CODEX_VERSION` is the Codex version validated by the contract test: the one orcharness downloads (changing it requires
updating the `PACKAGES` sha256 values and the compatibility manifest), and the only one the CLI and bench run. The app
also accepts the machine's Codex at another version that the manifest says is `supported` ("Engine programs" below).
Under the engine profile a native Codex reads its whole package when it is one (`codex-package.json` beside its `bin`,
`node_modules` included), else only the one file its path resolves to: a lone binary (`~/.local/bin/codex`) gets no
companion file such as `codex-code-mode-host`, and a package install is the supported way to have them.
Claude Code's version is not required (decision of 06/11/2026): orcharness neither bundles nor installs Claude Code, and
uses the machine's version. `CLAUDE_VERSION` (2.1.319 on 07/11/2026) is the version validated by the contract test,
which also tries every control protocol verb orcharness sends, without an account; `can_use_tool` is checked only by an
actual turn (`kernel/cli/tests/cli_login.rs`, ignored by default). The contract tests prefer it when the native installer kept it;
when Claude Code is missing, the command offered installs the latest (`curl -fsSL https://claude.ai/install.sh | bash`,
`irm https://claude.ai/install.ps1 | iex` on Windows), never this version.
The baseline remains `check_init`: a session exposing a tool other than ours is stopped, and the version is journaled
in its `system/init`. The MCP server orcharness hosts for Claude Code is called `kernel` (DEV-ESC-60, 07/11/2026): the
model sees `mcp__kernel__run_code` and `mcp__kernel__delegate`, checked by `check_init`, `can_use_tool`,
`--allowedTools` and the contract test; an older journal says `mcp__escape__…`, and analysis (`analysis/replay`)
accepts both names when reading.
On the console side, a repository path is validated with `isAbsolutePath` and named with `folderName`
(`local-sessions.ts`), never with `startsWith('/')` or `split('/')`: the folder selector returns `C:\…` on Windows.
Attachments go in `.orcharness-attachments/` in the worktree (`attachments.rs` in `orcharness-kernel-host`), where the kernel and
engine can read them. Checkpoints exclude the reserved directory independently of its ignore file. Each attachment is
created exclusively; if its name aliases an existing file on the current filesystem, a bounded retry chooses another
name without overwriting either attachment.
