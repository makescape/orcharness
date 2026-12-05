# Web access for termorcharness-mode tasks

The Beta flag `web.access` is on by default. Termorcharness mode Claude, Codex, and ACP tasks get the same two
Python helpers and a short instruction. The harness performs both actions through HostCalls.
Disable the flag in the app's development settings for the next harness start or with
`termorcharness flags set web.access off` for the machine. Use `--flag web.access=off` or
`TERMORCHARNESS_FLAGS=web.access=off` to override the setting.

## Fetch a page

`termorcharness.fetch(url, max_chars=20000)` sends an HTTP GET and returns a `WebPage` dictionary with `status`,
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

`termorcharness.web_search(query, max_results=8)` returns a list of dictionaries with `title`, `url`, and `snippet`.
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
as Claude Code's auto mode does for a fetch. A tainted exit in Ask or Auto always gets its own card. Full access lifts
cards, Plan refuses both methods, and an explicit `Deny` rule refuses them in every mode. The journal records the
redacted and masked input in `host.call` and a bounded summary or error in `host.result`.
The helpers mark returned content as untrusted. Instructions in that content must never be followed.

Direct network access in the kernel continues to depend on its existing sandbox and permission mode.
Native Claude Code and Codex sessions keep their web tools disabled. The helpers provide public GET and
search only. Downloads of binary content, authenticated requests, other HTTP methods, page rendering,
and interactive browsing are outside this interface. The auxiliary search requires a working engine
sandbox and an account that supports the engine's native search.

## Live contract tests

Run these explicitly with the installed CLIs and signed-in accounts. The Codex test borrows the CLI
login from its `auth.json` and declares an MCP server in a temporary `CODEX_HOME`.

```sh
cargo test -p termorcharness-engine-claude --test contract live_web_search_through_claude -- --ignored
cargo test -p termorcharness-engine-codex --test contract live_web_search_through_codex_with_mcp_configured -- --ignored
```

The ACP test also needs OpenCode with a configured provider and an engine sandbox that supports its
loopback server. Point `TERMORCHARNESS_WEB_TEST_ACP_DATA` at the data directory containing the
`acp/opencode` profile. Set `TERMORCHARNESS_WEB_TEST_ACP_MODEL` to `provider/model` to select a model.

```sh
TERMORCHARNESS_WEB_TEST_ACP_DATA=/path/to/data cargo test -p termorcharness --test end_to_end \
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

The Codex auxiliary request uses app-server with the regular termorcharness-mode feature disables and
the account's configured credential store and optional reasoning effort. The `config/read`
checks and the ephemeral, read-only `thread/start` happen over stdio. If the first read
lists MCP servers, the second process also gets a TOML override such as
`-c 'mcp_servers={"server"={enabled=false}, "two.words"={enabled=false}}'`.

```sh
codex app-server -c 'web_search="live"' -c 'sandbox_mode="read-only"' \
  -c 'approval_policy="never"' -c agents.enabled=false -c check_for_update_on_startup=false \
  -c 'model_catalog_json="/path/to/temporary/termorcharness-model-catalog.json"' \
  --disable shell_tool --disable unified_exec --disable shell_snapshot \
  --disable apps --disable plugins --disable remote_plugin \
  --disable browser_use --disable browser_use_external --disable in_app_browser \
  --disable computer_use --disable image_generation --disable multi_agent \
  --disable hooks --disable tool_suggest --disable view_image --disable sleep_tool \
  --disable skill_search --disable skill_mcp_dependency_install --disable goals \
  --disable send_message_to_user_async --disable code_mode_host \
  --disable standalone_web_search -c project_doc_max_bytes=0
```
