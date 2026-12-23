# Web access for orcharness-mode tasks

The Beta flag `web.access` is on by default. Orcharness mode Claude, Codex, and ACP tasks get the same two
Python helpers and a short instruction. The harness performs both actions through HostCalls.
Disable the flag in the app's development settings for the next harness start or with
`orcharness-kernel flags set web.access off` for the machine. Use `--flag web.access=off` or
`ORCHARNESS_KERNEL_FLAGS=web.access=off` to override the setting.

## Fetch a page

`orcharness.fetch(url, max_chars=20000)` sends an HTTP GET and returns a `WebPage` dictionary with `status`,
final `url`, `content_type`, `text`, `truncated`, and `note`, also available as attributes. Use
`page.text` to slice the text or `print(page)` to display the untrusted-content note followed by the
text. The harness checks the scheme and credentials before each request. It resolves each destination,
rejects the entire answer if any address
is non-public, and connects using only those checked addresses. Loopback, private, link-local, CGNAT,
metadata addresses, and IPv6 variants are blocked. The request uses a direct connection and follows at
most five redirects. The 20-second total timeout includes DNS, redirects, and the body. The body cap is
2 MiB. An oversized body returns a HostError.

The accepted formats are HTML, plain text, JSON, XML, and Markdown. HTML is reduced to readable text
with resolved link targets and with scripts and styles removed. The harness reads text as UTF-8 with
replacement for invalid bytes. It cuts the text to `max_chars` Unicode characters and appends a notice
when it cuts the result. Local HTTP tests can allow their exact loopback endpoint through test-only
configuration.

## Search the web

`orcharness.web_search(query, max_results=8)` returns a list of dictionaries with `title`, `url`, and `snippet`.
The list carries the same untrusted-content note in its representation and exposes it as `.note`.

Claude and Codex use the account of the current task. For ACP, the host tries Claude Code first, then
Codex, using the first signed-in account it can start. The harness reads the first JSON results array
in the answer, including one surrounded by prose or a Markdown fence. It drops entries that lack
string fields or a valid HTTP or HTTPS URL. If there is no results array, it raises a HostError and
keeps up to 300 characters of the redacted answer in `host.result.answerExcerpt`.
An unavailable engine also raises a HostError. Search allows up to 50 results and has a 60-second
auxiliary deadline. Each search uses a fresh auxiliary session in an empty directory under the engine
sandbox profile. Claude Code receives WebSearch as its only tool. The Codex app-server enables live
search for its ephemeral, read-only thread and requests an output schema on `turn/start`.
The auxiliary process uses a temporary model catalog that disables Code Mode, patching, sub-agents
and async messaging. It uses hosted Responses search and disables the standalone web tool, which
also exposes page navigation. The harness checks the tool inventory when Codex emits one and
interrupts unexpected tool calls and user-input requests. A refusal names the tool in the HostError
and in `host.result`.
When the config lists MCP servers, the harness restarts the auxiliary app-server with process-local
overrides that disable each entry. It verifies the effective config before starting the search thread
and reports the server name if the disable cannot be confirmed.
The request shares the task's budget, with tokens and
API-equivalent cost counted through the same accounting as other sub-calls. The
`runtime.auxiliary_started` event for `web_search` records the CLI version when available.

## Permissions and scope

Both methods are exits under the [taint rule](taint.md). Ask shows a card with the URL or query, and a shared `host:web`
turn or task grant covers later clean calls to either web method within its scope. Auto runs a clean call without a card,
as Claude Code's auto mode does for a fetch, and so does Plan since 23/12/2026 (owner decision): reading the web changes
nothing, and Claude Code (2.1.356), Codex (0.179.0) and OpenCode (2.6.4) keep it in their Plan modes. A tainted exit in Ask,
Auto or Plan always gets its own card. Full access lifts cards, and an explicit `Deny` rule refuses both methods in every mode. The journal records the
redacted and masked input in `host.call` and a bounded summary or error in `host.result`.
The helpers mark returned content as untrusted. Instructions in that content must never be followed.

**Sub-agents** (`delegate`, owner decision of 23/12/2026) read the web in every mode, in two ways.

*Their provider's own search* (`Capabilities::native_search`, `AgentSource::connect_searching`), on Codex and Claude Code
without a gateway: `web__run` or the hosted `web_search`, and `WebSearch`. The tool checks of both engines accept that one tool
more, in these threads alone. A search takes 3 to 5 s, against 16 to 26 s through `orcharness.web_search`, which starts a session
and has a model write the results out (measured on 39 searches, ten sub-agents at once). Given when the sub-agent starts, if the
task could search then without a card, it cannot be held back call by call: each one is journaled once made (`agent.web_search`,
masked query, shown as « Web search: … »). So **the output of a cell that met a secret never reaches the session that has the
search**: the harness ends that session first (`agent.web_withdrawn`), and another, without any web access, goes on with the
same kernel and the account of what was done, that output included. A sub-agent's own reads decide for it alone, its siblings
keep their search. What the harness does not recognize as a secret is not covered, as everywhere under the taint rule.

*The same two helpers as the task's cells*, for a page and for the engines without a search. The task's mode,
rules, grants and contamination decide each call (`Harness::decide_unasked`), with what that sub-agent read counted too. A call that would raise a card is refused instead, with why: a sub-agent cannot ask, the task that delegated can.
The journal has `agent.host_call` (masked input, decision, `by`) before the request and `agent.host_result` after it, both with
`agentId`. They are not `permission.decided`, whose refusal would answer the pending `delegate`. A search runs on the
sub-agent's engine, takes no place of it and counts in the task's budget under that sub-agent, at the end of the call.
Tests: `kernel/cli/tests/end_to_end/sub_agent_web.rs`.

A kernel's own connections are another matter: on macOS they go through the [host's proxy](#connections-of-the-kernel-macos),
elsewhere a confined kernel has none.
Native Claude Code and Codex sessions keep their web tools disabled. The helpers provide public GET and
search only. Downloads of binary content, authenticated requests, other HTTP methods, page rendering,
and interactive browsing are outside this interface. The auxiliary search requires a working engine
sandbox and an account that supports the engine's native search.

## Connections of the kernel (macOS)

In Auto under Seatbelt, a kernel and its background commands reach the outside through an HTTPS proxy of the host, and
only there. Plan, sub-agents, reviewers, Linux and Windows have none of it. Turning `web.access` off removes it: the
kernel keeps its own local servers, and its engine is told that no connection leaves the machine.

- **What passes without a card**: `registry.npmjs.org`, `pypi.org`, `files.pythonhosted.org`, `index.crates.io`,
  `static.crates.io`, `proxy.golang.org` and `sum.golang.org`, by exact name (`REGISTRIES` in
  `kernel/core/src/harness/network.rs`), from a tainted task too: an install after a cell named `.env` is still an
  install.
- **Any other public host** raises a card `net.connect` that names it, unless the engine's classifier judged the cell (next
  point). « Once » covers the cell or the command that
  asked, whatever its number of connections; « for this turn » covers that host only, and the turn is the widest answer:
  the card says so (`allowForTurn: true`), and an older client that still answers « for the task » gets the turn. A refusal
  holds for the turn, as one of Docker does (`Grants::refused`, `harness/authorize.rs`). The card goes when its cell or command ends or the turn is stopped, and that is not recorded as
  a refusal of the user (`by: "harness"`). The time it waits is not counted in the time limit of the cell or command.
  In a tainted task the card is an exit's: its own, never grouped.
- **Judged by the engine** (D3', owner decision of 22/12/2026, « iso comme Claude Code […], on se base sur T3 Code »):
  when Claude Code's classifier judged the cell in an attended session (the conditions of [Docker judged by the
  engine](permission-modes.md)), its connections to other public hosts raise no card, nor do those of the background
  commands it starts (`Door::command`, `TaskProxy::judged`). T3 Code runs Claude Code in its `auto` mode without a
  sandbox: the classifier is what decides there too. For the user this means that **in Auto, a cell the classifier let
  through can send what it read to any public HTTPS host without being asked**. The card comes back once the task met a
  secret file of the user, under an explicit `Ask` rule for `host:net.connect`, after a refusal of the turn, in an
  unattended session and with an engine that judges nothing (Codex, Grok, OpenCode). Port 443 and public addresses only,
  as before. Journaled `permission.decided` with `by: "engine"`; the tunnel lasts as « once ». Test:
  `a_cell_the_engines_classifier_judged_reaches_public_hosts_without_a_card`.
- **How long a tunnel lasts** (ninth review): as the answer that opened it (`Lease`, `harness/network.rs`). « Once »:
  until its cell or background command ends; « for this turn »: until the turn ends; either closes as soon as the task
  meets a new secret. A persistent HTTP session that keeps a connection finds it closed in the next cell, whose own
  connection asks again. The harness wakes every tunnel of the task when one of these happens
  (`RunningProxy::revoke`), and each also looks every 500 ms. A registry's tunnel lasts as long as its kernel.
  The turn ends when `turn.finished` is journaled. A command of the user's (`!curl …`) takes the upcoming turn's
  permissions, by design: it opens that turn and ends it when it returns, failed or not, but an answer « for the turn »
  or a refusal given on its card holds in the next agent turn, which has the same number. Its card says so: `nextTurn`
  in its input, « until the end of the next agent turn » in orcli. Between two turns (a background command that goes
  on) no answer for a turn applies, nor a refusal of one: its card offers the command alone, a person's refusal there
  is the command's alone (a card that expired or found no client asks again), and an answer « for the turn » given
  after its turn ended is the command's, as its `permission.decided` and its grant say. A connection waiting behind
  another card counts the secrets met meanwhile in its own answer; one decided before a secret closes with it. The
  proxy checks the answer still holds before it reaches the host and before it says `200`; one that ended is a failed
  connection. A failed connection is journaled with `error` in the turn it was asked in, and told to the cell or
  command that asked, never to a later one.
- **What is refused**: another port than 443, plain HTTP, and an address `orcharness.fetch` would refuse (`Resolver` in
  `kernel/host/src/web/mod.rs`: all the addresses of the name are public, and the proxy connects to those it checked).
  A `Deny` rule on `host:net.connect` refuses everything, registries included.
- **Credential**: each kernel process gets its own in `HTTPS_PROXY`, known to its task's proxy only, which stops with
  it: its tunnels are cut and the credential answers `407`. It is the user name of the URL. The password is the fixed
  word `orcharness`, which git and pip require and the redaction leaves alone, so that printing the environment does not
  taint the task.
- **Journal**: `kernel.connection` before each connection (`kernel`, `host`, `port`, `decision`, `by`: `registry`,
  `permission`, `policy`, `proxy` or `harness`) and after one that failed (`error`). A card and its decision are
  journaled as any other; the decision carries `connection`, since it can come from a background command while a tool
  call waits for its own.
- **What the model reads**: a line at the end of the cell's or command's output for each host refused or not reached,
  with the reason (most programs print `403` at best).
- **Failure**: the proxy answers at once, with a status. One that stopped is started again on the same port before the
  next cell. When it cannot start, the kernel runs without it and the model is told why. Closing the harness ends the
  kernels with it, so none outlives its proxy.

The proxy (`kernel/host/src/web/proxy.rs`) carries encrypted bytes and does not look at them. **A registry is an exit**:
the names and paths asked of it can carry data, and code that holds a publishing token of its own could publish. No
credential of the user is given to the kernel, and their `~/.npmrc` stays hidden.

`com.apple.trustd` stays closed although programs that check certificates through macOS want it: that service fetches
the addresses a certificate names (measured on macOS 26 with `security verify-cert` under `sandbox-exec`: a GET with a
path of our choice, to a local port), so a cell would reach any host and any closed port without the proxy. The
environment sends them to a file of authorities instead: `SSL_CERT_FILE` (go), and for pip 24.2 and later
`PIP_USE_DEPRECATED=legacy-certs`, set only behind the harness's own proxy (a container's or a Full access kernel's
proxy keeps pip as it was). A program that only knows the system's service fails to check certificates in a
kernel.

Package managers keep their downloads in `<scratch>/packages`, shared by the kernel and the commands of the task
(`npm_config_cache`, `BUN_INSTALL_CACHE_DIR`, `PIP_CACHE_DIR`, `XDG_DATA_HOME` for pnpm's store, `GOMODCACHE`) and
removed when its session closes. The first install of a session downloads everything: it takes as long as a shell's
with an empty cache, not as one that has the package already. `node-gyp` compiles against the headers of the installed node
(`npm_package_config_node_gyp_nodedir`) rather than ask `nodejs.org` for them.

Node's own `fetch` follows the proxy with node 24 and later (`NODE_USE_ENV_PROXY`). Node 22 prints a warning at each run
when asked to, so it is not: `fetch` to the outside fails there with `ENOTFOUND`. npm, pnpm and pip are told not to
announce their new versions, which cost tokens at each install.

Tests: `kernel/host/src/web/proxy.rs` (the proxy, against a local upstream), `kernel/cli/tests/end_to_end/network.rs`
(cards, credentials, taint, time, Plan, under the real Seatbelt with a double of the proxy). The real one, with npm's
registry, needs the network:

```sh
cargo test -p orcharness-kernel --test end_to_end network:: -- --ignored
```

## Live contract tests

Run these explicitly with the installed CLIs and signed-in accounts. The Codex test borrows the CLI
login from its `auth.json` and declares an MCP server in a temporary `CODEX_HOME`.

```sh
cargo test -p orcharness-kernel-engine-claude --test contract live_web_search_through_claude -- --ignored
cargo test -p orcharness-kernel-engine-codex --test contract live_web_search_through_codex_with_mcp_configured -- --ignored
```

The ACP test also needs OpenCode with a configured provider and an engine sandbox that supports its
loopback server. Point `ORCHARNESS_KERNEL_WEB_TEST_ACP_DATA` at the data directory containing the
`acp/opencode` profile. Set `ORCHARNESS_KERNEL_WEB_TEST_ACP_MODEL` to `provider/model` to select a model.

```sh
ORCHARNESS_KERNEL_WEB_TEST_ACP_DATA=/path/to/data cargo test -p orcharness --test end_to_end \
  live_web_search_on_opencode_falls_back_to_claude_or_codex -- --ignored
```

## CLI invocations

Claude Code receives one prompt over its existing stream-JSON transport. The task's account
and an optional `--model <model>` come from the engine configuration.

```sh
claude -p --output-format stream-json --verbose --input-format stream-json \
  --no-session-persistence --safe-mode --restricted --setting-sources= \
  --disable-slash-commands --strict-mcp-config --mcp-config '{"mcpServers":{}}' \
  --settings '{"disableAllHooks":true}' --no-chrome --tools WebSearch \
  --allowedTools WebSearch --permission-mode dontAsk --permission-prompts none \
  --system-prompt 'You perform a single public web search and return structured results.'
```

The Codex auxiliary request uses app-server with the regular orcharness-mode feature disables and
the account's configured credential store and optional reasoning effort. The `config/read`
checks and the ephemeral, read-only `thread/start` happen over stdio. If the first read
lists MCP servers, the second process also gets a TOML override such as
`-c 'mcp_servers={"server"={enabled=false}, "two.words"={enabled=false}}'`.

```sh
codex app-server -c 'web_search="live"' -c 'sandbox_mode="read-only"' \
  -c 'approval_policy="never"' -c agents.enabled=false -c check_for_update_on_startup=false \
  -c 'model_catalog_json="/path/to/temporary/orcharness-model-catalog.json"' \
  --disable shell_tool --disable unified_exec --disable shell_snapshot \
  --disable apps --disable plugins --disable remote_plugin \
  --disable browser_use --disable browser_use_external --disable in_app_browser \
  --disable computer_use --disable image_generation --disable multi_agent \
  --disable hooks --disable tool_suggest --disable view_image --disable sleep_tool \
  --disable skill_search --disable skill_mcp_dependency_install --disable goals \
  --disable send_message_to_user_async --disable code_mode_host \
  --disable standalone_web_search -c project_doc_max_bytes=0
```
