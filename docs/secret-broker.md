# Secret broker (`secrets.broker`, experimental, off by default)

Code in a cell calls an HTTPS service under an identity the user declared on this machine. The harness adds the
identity's credential to the request; the model and the kernel never see it. Owner:
`crates/termorcharness-core/src/harness/secret_broker/` (`identities.rs` file format, `request.rs` pure checks, `send.rs`
network edge, `tests.rs`).

## Contract

- Kernel: only while the flag is on for the task (the kernel's `init` frame lists the helper, `helpers: ["service"]`;
  off, the field is absent and `termorcharness` has no `service` attribute, as before; a sub-agent's kernel never has it),
  `termorcharness.service(identity, url, method="GET", headers=None, body=None, json=None)` returns a
  `ServiceResponse` (`.status`, `.ok`, `.headers` with lower-case names, `.text`, `.json()`); a refusal raises
  `HostError` with its reason. The host call is `secret.call` with `identity`, `url`, `http_method`, `headers`, `body`
  (`method` is taken by the kernel protocol itself).
- Same path as an MCP call (`tools.<server>.<tool>`): `host.call` journaled, checks, permission, execution, `host.result`. No new RPC method,
  card kind or TypeScript contract change: the card is an ordinary `host_call` card named `secret.call`, summary
  "Appeler GET https://… sous l'identité gh", input = the call's parameters (never the credential).
- Flag off: `secret.call` (reachable only through `termorcharness.call`) is refused exactly as an unknown host method:
  `unknown host method: secret.call`, `permission.decided` by policy, no taint label, no `secret.call` event.
- Checked before any card (a refusal asks nobody): flag on, identities file readable and valid, identity declared,
  `https://` URL, host and port declared for the identity, headers valid, body within bounds, a value stored.
- Every call takes its own card that cannot be grouped, in every permission mode, Full access and Plan included
  (`permissions::ALWAYS_ASKED`); a policy rule may refuse it, never allow it. It is an exit (`taint::EXITS`): a tainted
  task's card carries the taint label as for `mcp.call`. Sub-agents cannot call it (read-only).
- After the card, everything is checked again (the file may have changed), then the value is read from the vault.

## Identities file

`<data>/secret-identities.json`, read on every call (applied without restart). Absent, unreadable, over 64 KiB or
malformed: every call is refused with the reason, no identity of it is used. Unknown fields are errors.

    {
      "version": 1,
      "identities": [
        { "name": "gh", "hosts": ["api.github.com"], "header": "Authorization: Bearer {secret}" },
        { "name": "internal", "hosts": ["api.corp.example:8443"], "header": "X-Api-Key: {secret}" }
      ]
    }

- `name`: lowercase letters, digits, `-`, `_`, starting with a letter, 64 characters at most; unique.
- `hosts`: 1 to 16 exact host names (or IPv4), optional `:port` (443 by default). No scheme, path, user, wildcard or
  IPv6; a sub-domain is another host.
- `header`: `Name: text{secret}text`, `{secret}` exactly once; never a header the client writes (`Host`,
  `Content-Length`, `Transfer-Encoding`, `Connection`, `User-Agent`, `Proxy-Authorization`…).
- The value: the machine's vault, the one that holds the instances' API keys (`termorcharness-host` `providers::vault`:
  macOS login keychain, else a 0600 file in `<data>/secrets/`), under the reference `secret-identity-<name>`. The host
  hands it to the harness as `HarnessConfig::secret_store` (`termorcharness_host::secret_identities::VaultStore`); a harness
  without a store refuses every call (the CLI's own `run` has none).
- The three CLI commands below are refused while the flag is off (13/11/2026): exit 1 naming `secrets.broker`,
  before the identities file or the vault is read and before any value is asked.
- Stored with the CLI (`termorcharness secret set <name> [--data <dir>]`): read from standard input (one trailing line
  break dropped) or typed without echo at a terminal (termios; Windows: pipe it), never from argv; refused for an
  identity the file does not declare, for a value under 8 characters (the masking could not see it), with surrounding
  spaces or a control character. `secret remove <name>` takes it out (an undeclared name too, to clean up);
  `secret list` prints each declared identity, its hosts and whether a value is stored, never the value.

## Hard rules

- HTTPS only, rustls with the platform verifier (`termorcharness_mcp::Tls`, the same as MCP); no way to disable it.
  `http://` is refused, never upgraded. Credentials inside the URL are refused.
- No redirect is followed: a 3xx answer (other than 304) is a refusal naming the status, never the location.
- The credential header cannot be set by the call (any case): refused, not dropped. `Accept-Encoding` is fixed to
  `identity` so the answer is readable text.
- Bounds: request body 1 MiB, answer body 1 MiB (refused above, never truncated), answer head 32 KiB, 100 answer
  headers, 32 call headers (16 KiB), URL 8 KiB, 30 s for connecting, TLS, sending and reading the whole answer. Name
  resolution gets at most 10 s of those 30 (in its own thread; the system resolver cannot be cancelled, its late
  answer is dropped). A stored value under 8 characters is never sent.
- The value goes into the request head only, written to the TLS stream; the head is zeroed afterwards. It never
  reaches the kernel process, its argv or environment, a card, the journal or an error message.
- The answer (status, headers, text) is masked for the value in every form (`secret_values`: raw, reversed, hex,
  base64, URL, JSON) before it reaches the kernel; a masking taints the task (`masked`, method `secret.call`). The
  usual result scan (redaction, the task's secret files) then applies as to any host result.
- Once an answer reached the kernel, the value joins the task's masking registry under `identity <name>`, in memory
  only: at once for the rest of the cell (`CellSecrets::provide`), then for the task's life in this harness
  (`add_known_secrets`). An echo in a form the exit masking cannot see (one character, a bar) and rebuilt by a later
  cell or turn is masked and taints. A reopened task learns it again at its next call.

## What the model sees

The helper's docstring (above) and, on a refusal, an English reason that says what to do: the declared identities,
the declared hosts, the header it may not set, the redirect it should replace by the final URL. With the flag on,
`Capabilities.service` adds one sentence to the engine instructions (`SERVICE_INSTRUCTIONS`: a declared identity can
be called, its secret is never visible, only its hosts, a human approves each call) and names the helper in
`run_code`'s description; sub-agents get neither (`Flags::without`). Off, instructions, `run_code`'s description and
tools are byte for byte those of 319c157 for every combination of grep, MCP, delegate and workers
(`secret_broker/capabilities_off.json`, dumped from the pinned code), but for the base instructions' later changes,
made the same way in the snapshot: the MCP helpers' wording, and on 28/11/2026 one sentence on grouping steps and
keeping what was read in variables. Wording rule: never put "termorcharness" and "sandbox" in
one model-facing sentence; say "an isolated kernel".

## Journal

- `host.call` (`method: secret.call`, the parameters) and `host.result` (`ok`, then the summary or the error).
- `secret.call` for every call that passed its checks, sent or failed: `identity`, `host`, `method`, `path` (512
  characters at most), `requestBytes`, `status`, `responseBytes`, `ok`, `error`, `masked` when the answer held the
  value. Never a header value, a body or the credential.

## Not in phase 1

Asking the human for a missing secret by card (needs a new card kind), Settings screens and RPC to declare
identities and store their values. The CLI writes the vault of `--data`: point it at the app's data directory.

## Phase 2: RPC and the request for a missing value (13/11/2026)

- `harness_secret_identities` (reads): `SecretIdentities` (`file`, `state`, `reason`, each identity as declared with
  `stored` and `vaultError`, `vault`: `keychain` | `file`). Never a value.
- `harness_secret_identities_save` (works): `{identities: [{name, hosts, header}]}`, checked whole by
  `Identities::parse`, then the file is replaced. The value of an identity that is no longer declared is taken out of
  the vault with its declaration.
- `harness_secret_value_set` (works, `{name, value}`) and `harness_secret_value_remove` (`{name}`): the vault only;
  the answer is the list again, never the value. Same rules as the CLI (`secret_identities::store`).
- Refused while the flag is off, naming it, before any file is read. Lines above that say "no RPC" describe phase 1.
- The missing-value card: a call that lacks nothing but its identity's stored value is no longer refused before its
  card. Its ordinary `secret.call` card carries `secretRequest: {identity, hosts}` (`permissions::SecretRequest`,
  `Broker::precheck`); the window asks the human for the value, keeps it with `harness_secret_value_set`, then
  allows. The value never passes through the card, its answer or the journal. Allowed without a value, the call is
  refused to the model as before ("no credential stored"). Every other refusal still asks nobody. An older window
  shows the plain card.
