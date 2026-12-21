# Declarative provider instances (`providers.declarative`)

Experimental, off by default. One compiled, contract-tested driver, `openai-compatible`, reaches any
OpenAI-compatible HTTPS endpoint, so adding a provider of that family is an entry of the machine's
`providers.json`, never code. Owner: `kernel/host/src/providers/declarative.rs`.

## Contract

- The engine is OpenRouter's direct engine (`engines/openrouter/`) on the instance's address: same
  transport, tool loop (`run_code` and orcharness's tools), history, usage reporting and limits (8 MiB per
  response, 180 s per HTTP attempt, no redirects, bounded retries before streaming). OpenRouter keeps its address, ids, events,
  journal fields and messages; only the address and the name in errors are parameters.
- Protocol `openai-chat`: `POST <baseUrl>/chat/completions` with `stream: true`, `tools`,
  `stream_options.include_usage`; `max_tokens` only for a model that declares `maxOutputTokens`
  (`Service::omit_unknown_output`). OpenRouter's body is 319c157's (`max_tokens` always, `0` included)
  plus its prompt cache hints since 13/11/2026 (`Service::cache_hints`): a random `session_id` per
  conversation for sticky routing to one provider cache, and the top-level `cache_control` an
  `anthropic/` model needs to cache at all (golden test
  `openrouter_request_bodies_are_byte_identical_to_the_pinned_ones`). A declarative endpoint gets
  neither: it may refuse fields it does not know. Cache writes (`prompt_tokens_details.cache_write_tokens`)
  are counted apart from the input, as 5 minute writes. The bench reads `inputTokens` and
  `cacheWriteTokens` from `usage`. A reported `cachedInputTokens` of zero means no cache hit.
  When the upstream omits its cache counter the optional reading stays absent.
  Events are `openai-compatible.usage` and `openai-compatible.reasoning`. The compatible driver
  replays streamed `reasoning_content` (for example DeepSeek and Kimi) and Gemini tool-call
  thought signatures with the original assistant message when continuing with tool results.
- HTTPS only: `baseUrl` must be `https://` with a host and no credentials, query or fragment; the client
  is built with `https_only(true)` (rustls, platform verification) whatever the URL says.
- The key is the instance's single secret variable `OPENAI_COMPATIBLE_API_KEY`, a reference to the
  machine's vault (keychain on macOS, else a 0600 file). A literal value is refused. It is masked in the
  task, taints it when masked, and is never journaled, returned or put in an error.
- An instance sets an identity only. Sandbox, permission modes (Plan, Auto, Full), `engine_env` and
  taint are those of every kernel-isolated engine.
- Anything wrong (flag off, malformed entry, `http://`, unknown protocol, missing key) keeps the
  instance listed unavailable with its reason; a session on it is refused, never moved elsewhere.
- Flag off: `harness_engines`, `delegate`/`spawn_task` engine lists, Activity and every existing
  instance stay as before. `EngineChoice::parse` knows the registry only; `parse_on`/`engine_named`
  (RPC start, resume, catalogs, models; instance update and removal; agents and workers) add
  the driver only while the flag reads on now. Off, an `openai-compatible-*` entry is listed exactly as
  before the driver existed ("moteur « openai-compatible » inconnu de cette version d’escape"), its key
  cannot be stored or removed, and naming the driver is refused as an unknown engine.

## Instance format

```json
{
  "version": 1,
  "instances": {
    "openai-compatible-groq": {
      "driver": "openai-compatible",
      "label": "Groq",
      "auth": "api-key",
      "home": { "managed": "instances/openai-compatible-groq" },
      "environment": [{
        "name": "OPENAI_COMPATIBLE_API_KEY",
        "secret": "provider-env-openai-compatible-groq-openai_compatible_api_key"
      }],
      "baseUrl": "https://api.groq.com/openai/v1",
      "protocol": "openai-chat",
      "models": [
        { "id": "llama-3.3-70b-versatile", "name": "Llama 3.3 70B",
          "contextTokens": 131072, "maxOutputTokens": 8192, "images": false }
      ]
    }
  }
}
```

- The id is `openai-compatible-<slug>`; the secret reference is `provider-env-<id>-<variable lowercase>`.
  The `home` folder need not exist (nothing is kept there); removing the instance takes its key out of
  the vault and never erases that folder, since orcharness did not make it.
- `models` is a list (1 to 256; `id` required; `name`, `contextTokens`, `maxOutputTokens`, `images`
  optional; unknown fields refused) or `"discover"`: `GET <baseUrl>/models` with the key, the ids of
  `data[]`, at most 256, read at each model listing and connection.
- Store the key with the existing call: `harness_provider_instance_update` with `instance` and
  `apiKey`. Turn the flag on with `flags.json` (`{"providers.declarative": true}`), `ORCHARNESS_KERNEL_FLAGS` or
  `--flag`.

## Limits (phase 1)

- No new RPC and no contract change: the window cannot create such an instance (`add` is refused, the
  driver declares no `apiEndpoints`). `baseUrl`, `protocol` and `models` stay host-side; the instance view
  carries `endpoint: null`. Settings screens are phase 2.
- Listing reads the flag fresh; a connection also needs it on when the harness opened (as the task
  journals it), else it asks for a restart.
- Discovered models carry no capabilities (no context, no images) and may include non-chat models.
- Offered to `delegate`, workers and plans only by a session on a declarative instance, on its own
  instance, as an OpenRouter session is offered OpenRouter (`agent_engines`); sub-agents stay read-only,
  workers no wider than their coordinator. No other session is offered it.
- Activity counts its turns and tokens like OpenRouter's (`activity::counted`), as a row of its own
  added only when the journal holds work of it; without any, the answer is the registry's alone.
- No plain-HTTP local servers (Ollama, llama.cpp without TLS): HTTPS only, by design.
- The request leaves from the host process, as OpenRouter's does, not from the engine sandbox.

## Phase 2: RPC (13/11/2026)

`harness_provider_endpoint_add` (works) takes `{label, baseUrl, models?, apiKey}` (`EndpointAdd`; `models` absent or
`null` writes `"discover"`), checks the entry with the driver's own `check` before a home or a key exists, then adds
it as any API-key instance (`add_api_key_instance`). Refused while the flag reads off. `InstanceView` carries
`baseUrl` for a declarative instance, absent for every other. Renaming, enabling, replacing the key and removing
stay `harness_provider_instance_update` and `_remove`.
