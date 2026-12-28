<!-- Decision of 08/11/2026: orcharness adopts T3 Code's "provider instances" model. Short rule: AGENTS.md. -->

# Provider instances (T3 Code model)

Decision of 08/11/2026 (request: "adopt t3code's logic for us"). It will eventually replace the `AccountBook` reserved
for Claude, Codex's single account, and the providers belonging to each ACP agent. Until migration is complete, the
existing implementation described in `engine-accounts.md` remains what is running. All new account code follows this
document.

Sources: audit of `pingdotgg/t3code` at commit `78756043` (08/11/2026), read without running anything, cross-checked
by a read-only Codex review. T3 paths are relative to the repository root.

## What T3 Code does (observed)

- **Driver**: a compiled provider type (`builtInDrivers.ts`: codex, claudeAgent, cursor, grok, opencode,
  acpRegistry…). It declares its configuration schema, capabilities and a `create()` that returns a live instance.
- **Instance**: `ProviderInstanceConfig = {driver, displayName?, accentColor?, environment?, enabled?, config?}`
  (`packages/contracts/src/providerInstance.ts:75`), stored by id in `providerInstances` in `<stateDir>/settings.json`,
  written atomically. `config` is opaque and decoded by the driver. The value for an unknown driver is kept unchanged.
- **Default instance**: its id is the driver id (`defaultInstanceIdForDriver`). It exists without an entry in settings,
  avoiding migration of old selections. Other instances: `${driver}_${slug}`, with `_2` appended on collision.
- **Registry**: declaratively reconciles configuration, one reconciliation at a time
  (`ProviderInstanceRegistry.ts:300`). A removed or changed instance has its scope closed before the new one exists.
  A broken instance (driver missing, unreadable configuration, unreadable secret, policy) remains **listed as
  unavailable with its reason**.
- **Secrets**: a variable contains a string or a `SecretReference {provider, reference}` (1Password only). A sensitive
  value entered by the user goes into `ServerSecretStore`, which writes it to a `.bin` file with mode 0600, **not
  encrypted**. It is replaced in `settings.json` and never returned to the client (`valueRedacted`). An empty or
  unreadable secret makes the instance unavailable: never fall back to an inherited identity.
- **Claude**: `homePath` becomes `CLAUDE_CONFIG_DIR`, and HOME is left alone to preserve the keychain. **No sign-in in
  the app**: the user points to a folder already signed in with `claude auth login`. An API key is only passed through
  a generic instance variable.
- **Codex**: `setupMode` is `existing` (`CODEX_HOME`, or a `shadowHomePath` that shares history and keeps `auth.json`
  separate) or `managed`. In `managed`, T3 does its own ChatGPT OAuth, keeps the refresh token and serves the access
  token on demand through a private socket (`CodexManagedTokenBroker.ts`), associated with a `profileKey`.
- **ACP**: the connection is shared per agent (`credentialBinding acp:<agent>`). Instances for the same agent therefore
  share credentials. Changing a connection stops sessions for the whole group and refuses concurrent changes
  (`ProviderAuthService.ts:93`).
- **Thread**: `modelSelection = {instanceId, model, options}`. Changing instance follows
  `decideProviderSessionTransition`, which chooses between `reject`, `create_with_handoff`, `restart_and_resume` and
  `switch_model_in_session`.
- **Adding**: a three-step assistant, Fournisseur → Identité → Config (Provider → Identity → Config) (or "Sign in" for an ACP agent).
- **Usage**: quotas read per instance, tokens aggregated by provider type.

## What orcharness adopts

The diagram shows what each machine owns and where each identity is resolved.

```
  console (UI, ce PC)                         orcharness-kernel-host (une machine : ce PC, orcharness-kerneld ou orcharness-kernel-server)
 +----------------------------+   ids    +-----------------------------------------------------------------+
 |  Forfait et usage          | -------> |   providers/           registre d'instances de la machine        |
 |    une carte par instance  |  opaques |                                                                 |
 |  Ajouter… (assistant)      |          |   providers.json  ---> réconciliation ---> instance vivante      |
 |  ModelPicker               |          |   (sans secret)        une à la fois       ou indisponible       |
 |    rail = instances        | <------- |                                            + raison              |
 |    groupées par driver     |   vues   |        |                                                        |
 +----------------------------+  sans    |        | référence                                              |
                                  secret |        v                                                        |
                                         |   coffre de la machine                                          |
                                         |   (trousseau OS, sinon fichier 0600)                            |
                                         +--------|--------------------------------------------------------+
                                                  | valeur résolue, jamais journalisée
                                                  v
 +--------------------------+   driver   +--------------------------+   env filtré   +--------------------+
 |  ENGINES (orcharness-kernel-host)   | ---------> |  lancement du moteur     | -------------> |  moteur sandboxé   |
 |  drivers compilés,       |            |  home de l'instance      |  engine_env +  |  Claude Code,      |
 |  testés par contrat      |            |  + variables déclarées   |  masquage des  |  Codex            |
 +--------------------------+            +--------------------------+  valeurs       +--------------------+

 journal de la tâche : task.created.instance, task.engine_changed {fromInstance, toInstance}  (append-only)
```

Key point: an instance configures only an **identity** (home, declared variables, secret). The engine's **rights**
remain those of orcharness, whatever the instance: sandbox, `engine_env`, isolation flags.

### Model

- **Driver**: an `ENGINES` entry (`orcharness-kernel-host/src/engines.rs`), always compiled and contract-tested. No configuration
  creates a driver. Each driver declares its capabilities: whether it supports multiple instances, sign-in methods
  (`subscription`, `api-key`, `agent-providers`), the variables it accepts (closed list, for example
  `ANTHROPIC_API_KEY` or `OPENAI_API_KEY`, initially never a launcher variable or base URL), and quota reading.
- **Instance**: `{id, driver, label, home: managed | borrowed, auth, environment, enabled}`. It is stored in
  `<data>/providers.json` on **its machine** (atomic write, no secret), owned by an `orcharness-kernel-host` `providers/` module.
  Its identifiers remain opaque to the console.
- **Ids**: the default instance uses the driver id (`claude`, `codex`, `opencode`), without a file entry. Others:
  `<driver>-<slug>`, with `-2` appended on collision. A removed id is never reused (tombstone).
- **Unavailable rather than absent**: an unknown driver in this build, missing program, unreadable secret or invalid
  configuration keeps the instance on screen with its reason. No fallback to an inherited identity (environment
  variable, CLI login).
- **Credential group** (`credentialBinding` in T3): instances sharing a connection (the providers of an ACP agent,
  a borrowed login) form a group. Signing in or out stops the group's sessions, and a second concurrent change is refused.

### Sign-in, by driver

- **Claude, subscription**: keep what orcharness does better than T3, sign in within the app (`claude auth login
  --claudeai`) in the instance's managed home. orcharness never reads, passes or renews a token of its own instances.
  Account and quotas go through the control protocol. The "Compte du CLI" (CLI account) becomes borrowed instance
  `claude-cli`: orcharness never signs it in or out, or deletes it. Where the engine sandbox cannot hold its files
  (Linux, Windows), it is unavailable with its reason (`engine-accounts.md`), as Codex's and Grok's are.
- **Codex, subscription**: a per-instance managed `CODEX_HOME`, signed in outside the sandbox in that home, which
  keeps and renews its own login (keychain on macOS), as `codex-home` always has. The CLI's **borrowed** login is
  reached by a link to its file, which Codex reads and renews where it is: no token passes through orcharness. We **do not copy**
  T3's own OAuth (`managed`): orcharness never holds a Codex refresh token. The CLI login becomes borrowed instance `codex-cli`.
- **Grok subscription** uses `grok-cli` for the official CLI login and `grok` for the default account.
  Each managed account is a `GROK_HOME` of its own, where the official program keeps its login.
  Device codes use the same RPC as ChatGPT. See [the driver decision and renewal rules](engine-accounts.md).
- **API key** (Anthropic, OpenAI): a driver that declares it accepts it as an instance method. That instance is billed
  to the API, and the card and selector say so. This decision **replaces** "never an API key" for Claude. It does not
  lift the ban on reading or using Claude Code's OAuth token, or on `setup-token` or `CLAUDE_CODE_OAUTH_TOKEN`.
- **ACP agents (OpenCode)**: initially one instance per agent. Its providers (OpenRouter, keys, local models) remain
  its own, signed in through its terminal. orcharness does not see the key, and the credential group is the agent.
- **Bedrock, Vertex**: not before a separate decision (region, project, renewal, identity files).

### Secrets

- An entered value goes in the **vault on the machine running the engine**: OS keychain (Keychain, Credential Manager,
  Secret Service), otherwise a 0600 file in a 0700 data directory, which the screen describes as it is. `providers.json`
  keeps only a reference. A value never crosses the PC for an SSH machine: it is entered in the window and sent by RPC
  to that machine's vault, then is never read back to the console.
- The resolved value enters only the engine process environment, **after** `engine_env` (nothing that loads code). It
  never appears in arguments, terminal scripts, journal or events.
- Before launch, the value is added to known masking values (`secret_values`, DEV-ESC-84). A masked value **taints the
  task as possibly having seen a secret**.
- `AWS_*` and `GOOGLE_*` variables never enter the global environment, which the kernel does not filter (`spawn.rs`).

### Lifecycle and removal

```
   ajoutée ----> connexion ----> prête ----> en usage (sessions)
                    |              |               |
                    v              v               v
               indisponible   désactivée      retrait refusé
               (+ raison)     (gardée)        tant qu'une session tourne

   retirer = annuler la connexion en cours et attendre la fin de son processus
             -> revérifier les sessions sous verrou -> se déconnecter
             -> effacer le home (géré seulement ; un home emprunté n'est jamais effacé)
```

- Three distinct actions: **disable** (instance remains, no session starts on it), **remove** (entry is removed,
  tombstone) and **delete the home**, only for a managed home, after sign-in stops and when there is no session. This
  is `reserve_removal` protocol (`logins.rs`, 08/11/2026): cancel, wait for kill and then wait, recheck.
- Locks use the **instance id** and its group, plus `provider:account`. Thus two accounts with the same name from
  different engines are no longer confused, unlike the current session guard, which filters only by account id.

### Thread, journal, compatibility

- A session carries `instance`, journaled in `task.created.instance`, and `task.engine_changed` gains `fromInstance`
  and `toInstance`. The old fields (`account`, `fromAccount`, `toAccount`) continue to be written while meaningful,
  and an old journal is read through an alias. The journal is never rewritten.
- Changing instance on the next message follows the current engine-change path (close, reopen, summary), as with
  `restart_and_resume` or `create_with_handoff` in T3. An unavailable target instance is refused with its reason.
- Migration without moving anything: `claude-home` becomes instance `claude`, `claude-accounts/<id>/` becomes
  instances `claude-<id>` (same folder, because the path is part of the Claude Code keychain item), `codex-home`
  becomes instance `codex`, and CLI logins become borrowed instances. A durable `(machine, engine, account)` ->
  `instance` alias table supports reading. Import is idempotent, published all at once, and deletes nothing.
- `escape-<provider>-account-v1` (localStorage, per machine) is converted through aliases, and v1 keys are retained
  during the transition. `harness_engine_accounts*` commands and `harness_claude_*` aliases become adapters. With an
  older `orcharness-kernel-server` without instances, the console falls back to accounts and hides what it cannot do.
- Usage: quotas per instance (read live). Tokens and costs **per instance**, from the journal, not only by type as in
  T3. Two instances on the same subscription say so (`duplicateOf`), since they share quotas.

### Screens

- "Forfait et usage" (plan and usage): one card per instance. "Ajouter…" (Add…) opens the assistant
  **"Type de connexion → Fournisseur → Moteur compatible (si plusieurs) → Identité et connexion"** (connection type →
  provider → compatible engine (if more than one) → identity and sign-in) (09/11/2026):
  - subscription, API provider or agent providers from the first screen, according to driver methods;
  - API endpoints declared by the machine are grouped by provider, then filter compatible engines; a single engine
    is selected automatically; keys are available without a dev feature;
  - name and login, or key, are entered together at the last step; "Retour" (Back) clears the key;
  - a single-instance driver that is already signed in says so and offers nothing;
  - the "Fournisseur" (Provider) step replaces the `AddConnectionMenu` menu of 08/11/2026 (removed 09/11/2026).

Mentions of the `api-keys` feature and the old step order in the reports below describe earlier steps. Checking a key
with the cloud retains the driver's limitations: the dialog does not present storing it in the vault as verified
authentication.
- `ModelPicker`: the rail lists instances grouped by driver. The instance name replaces account badges.
- "Réglages → Connexions" (Settings → Connections): the same card per machine, routed to that machine.

## What orcharness does not adopt from T3

- **Multiple instances do not mean multiple isolated identities.** Fx and ACP share their login in T3: orcharness shows
  this with the credential group, without implying there are two accounts.
- **No environment merge without a final filter.** T3 overlays instance variables onto the server environment. orcharness
  starts from an emptied environment, then applies `engine_env`.
- **No direct call using the Claude Code token** (T3 reads it outside macOS for usage and reset:
  `claudeResetCredits.ts`).
- **No own ChatGPT OAuth** or refresh token held by orcharness.
- **No vault presented as encrypted if it is not.** OS keychain first.
- **No variable silently cleared** when its secret source disappears. The instance becomes unavailable.
- **No confusing configuration removal with deleting a home in use.**
- **No per-project override or managed policy yet**: one user, one machine at a time.

## Proposed migration order

1. `providers/` in `orcharness-kernel-host`: model, `providers.json`, ids, aliases, import existing accounts, without changing the
   screen. Old calls become adapters.
2. Locks and removal per instance, with the credential group.
3. Thread and journal: `instance` on the session, `task.created.instance`, `fromInstance` and `toInstance`, read via
   aliases.
4. Multiple Codex instances (`CODEX_HOME` managed per instance, borrowed logins).
5. Vault and `api-key` method, with masking and taint, first for Anthropic and OpenAI.
6. Console: cards per instance, add assistant, `ModelPicker` rail.

Each step is checked with: reading old journals, repeated or interrupted import, older `orcharness-kernel-server`, accounts with
the same name, removal during sign-in or a turn, secret rotation and absence of leaks in events.

## Migration log

**Step 1, completed on 08/11/2026.** `providers/` module in `orcharness-kernel-host`:
- `model.rs`: `InstanceId`, `Home` (`managed` relative to data, refused if outside it, or `borrowed`), `AuthMethod`,
  `EnvVar` (a value or secret reference, never both), `Instance`, `Availability`, `InstanceView`.
- `store.rs`: `providers.json`, version 1. It is written in full through a private temporary file (0600), then
  replaced by rename. An entry orcharness cannot read is kept unchanged. An unreadable file is an error, never replaced,
  and a file with a newer version is never rewritten. A removed id goes in `removed`.
- `mod.rs`: implicit instances for each driver (`<driver>-cli` borrowed if `InstanceSpec.borrowed_login`, then
  `<driver>` in `InstanceSpec.home`). Account folder import (`AccountBook.folders`, `AccountBook.home`) is repeated on
  every read: a new folder becomes an instance, a rename through the old call follows it, and a removed folder removes
  its instance, whose id is never returned. The file is written only if something changed. `instance_of(engine,
  account)` gives the instance for an old engine/account pair without an alias table: `default` gives `<driver>`, `cli`
  gives `<driver>-cli`, every other value `<driver>-<account>`. Availability covers undeclared method, undeclared
  borrowed home, undeclared variable, malformed variable, home outside data, missing folder for a non-default
  instance, and disabled instance. Sign-in remains account reading.
- `InstanceSpec` on each `ENGINES` entry: Claude (`claude-home`, borrowed CLI), Codex (`codex-home`, borrowed CLI),
  Grok (`grok-home/default`, borrowed CLI) and
  every ACP agent (`acp/<id>`, `agent-providers`).
- Read: `harness_provider_instances` (RPC), and `loadProviderInstances(host)` in the console, which returns
  `null` for an older `orcharness-kernel-server`. The command is not in `STARTS_WORK`: it is a read, and the import write is only
  a side effect. No screen changes.
- Tests: `providers::tests` (11), one branch in `rpc::tests`, `tests/provider-instances.test.ts`.

**Step 5, foundations, completed on 08/11/2026.**
- Machine vault: `providers/vault.rs` in `orcharness-kernel-host`.
  - On macOS, it is the session keychain: a generic password for service `orcharness`, with account equal to the reference
    plus a fingerprint of the data directory. It uses the Security framework (`security-framework`, already in the
    tree through rustls), never `security add-generic-password -w`, which would put the value in arguments.
  - Elsewhere, and in tests: one file per secret in `<data>/secrets/` (0700/0600), written completely then renamed,
    unencrypted. A symlink or a file accessible to others is refused.
  - `Vault::backend` says which one is in use, without silent fallback.
  - A reference (`provider-env-<instance>-<variable in lowercase>`) is opaque. A value never appears in `Debug` or
    an error.
- Claude declares `ANTHROPIC_API_KEY`, Codex `OPENAI_API_KEY`, as `api-key` method.
  - Such an instance has one and only one key, by reference, and its own folder.
  - A key written in `providers.json`, or carried by a subscription instance, is refused.
  - A missing key makes the instance unavailable ("key missing from the machine's vault"), with no fallback to an inherited variable. Availability never reads the value.
- `resolve_env` reads the vault at launch. `mask_for_task` passes values to `Harness::add_known_secrets` in
  `orcharness-kernel-core`:
  - they are masked in all forms, like values from a `.env`;
  - they are kept separate from file values, so rereading the folder does not drop them;
  - values shorter than 8 characters are refused;
  - masking taints the task and names the variable.
- `ClaudeConfig::secret_env` sets the key last, after removing inherited `ANTHROPIC*` and
  `engine_env::withhold`. Only `ANTHROPIC_API_KEY` passes, never alongside the CLI login.
- **Not yet offered on screen.** An `api-key` instance would use the subscription in its folder until session launch
  (`session.rs`: `resolve_env`, then `mask_for_task` at each opening and restart, then `secret_env`) is connected.
- Still to do: Codex (same field, and Codex does not yet remove inherited `OPENAI_*`; its app-server may request
  `account/login/start {type:"apiKey"}`, to be checked on the pinned version).
- Not verified: the keychain from the signed app, from `orcharness-kerneld` or after recompilation. A recompiled unsigned binary
  will likely ask for macOS access.

**Step 3, completed on 08/11/2026: the session and journal carry the instance.**
- `task.created` writes `instance` next to `account`. `task.engine_changed` writes `fromInstance` and `toInstance`
  next to `fromAccount` and `toAccount`, which remain written so an older app can read new journals.
- `orcharness-kernel-core` keeps the instance id as an opaque string supplied by the host (`Identity`, `create_task_as`,
  `create_task_in_folder_as`, `WorkerSource::instance`). It knows no engine and does not depend on `orcharness-kernel-host`,
  which calculates the instance through `providers::instance_of`.
- A journal without an instance, or a change written by an older app, is read through this alias (`journaled_alias`,
  passed to `record_engine_change`). Resuming an old journal where it ran writes nothing, and a change records both sides.
- A fork copies the instance from its source, and a worker journals its own.
- `TaskView` (and its type in `platform/harness.ts`) exposes `instance`.
- Since Codex has accounts, resuming without a named account to another engine uses that engine's default account,
  never the same-named account from the other engine.
- Still account-based until step 6: console (local sessions, importing machine sessions, `ModelPicker`,
  `harness_start`/`harness_resume`, which do not yet take an instance), transcript projection for an engine change,
  and CLI `orcharness`, which does not write an instance.
- An instance not coming from an account (`codex-cli`, or an instance created by the assistant) will require preferring
  the journaled instance (`task_instance`) over calculating `instance_of` when resuming.

**Steps 2 and 4, completed on 08/11/2026.**
- Locks: the key for sign-in, sign-out or removal is `<engine>:<instance>` (`login_key` in `logins.rs`, from
  `providers::instance_of`). The removal guard compares each open session's instance (`works_on`): Claude and Codex
  accounts with the same name are no longer confused.
- A borrowed login (`cli`) is refused by the host for sign-in, sign-out and removal, for every engine and before any
  lock. Previously, only the console hid these actions.
- A shared credential group (`credentialBinding`) will be part of the lock key.
- Codex has multiple accounts (`orcharness-kernel-engine-codex/src/accounts.rs`):
  - `default` remains `codex-home`, with its unchanged fallback to the CLI login;
  - others live in `codex-accounts/<id>/` (`account.json` without a secret) and never borrow this login;
  - `cli` borrows it in `codex-cli`, a home without its own login, and is refused if `~/.codex/auth.json` has no
    ChatGPT login.
- The account follows the session, catalog, quotas, sign-in and sign-out. A missing account is refused, never replaced.
  It is imported as instance `codex-<id>`.
- A sub-agent or worker uses its task's account only on the same engine, otherwise that engine's default instance
  (`providers::bind_default`), refused when it is disabled or not ready. A sub-agent also refuses a default instance
  with its own home or secrets (an API key): its task could not mask values it never read.
- Console: the account chosen in "Nouvelle session" (New session) is bound to its engine. Switching between two engines with accounts
  restarts on the default account, unless explicitly selected (`reopenAccount`).
- Remaining for step 6:
  - one account per session: switching from Claude "Travail" (Work) → Codex → Claude returns to the default account;
  - duplicate display of `default` and `cli` when `codex-home` is not signed in;
  - fallback with an older `orcharness-kernel-server`, which responds "Codex n’a qu’un compte" (Codex has only one account);
  - console `SEED`, which still says Codex has no accounts.
- Not verified: an actual sign-in to a second Codex account, and separate keychain entries per `CODEX_HOME`.
- Codex no longer receives any `OPENAI*` or `CODEX_*` inherited from orcharness's environment, for either the engine or
  CLI login renewal. Sole exception: `CODEX_CA_CERTIFICATE`, which only configures TLS trust.
- Identity variables read by binary 0.149.1 (`CODEX_API_KEY`, `CODEX_ACCESS_TOKEN`, `CODEX_AUTH`) were found with
  `strings`, not in its documentation.
- An instance key passes through `CodexConfig::secret_env` (`OPENAI_API_KEY` only). It is set last, never alongside
  the CLI login.
- Not verified: whether app-server bills with `OPENAI_API_KEY` from the environment rather than after an API-key
  sign-in in the home.

**Step 6, completed on 08/11/2026 (console).**
- The console reads instances from each machine (`provider-instances.ts`, `harness_provider_instances`). It keeps a
  session identity as an account, or `instance:<id>` for an API-key instance (`instance-ids.ts`, same mapping as
  `providers::instance_of`).
- `harness_start`, `harness_resume` and `harness_models` receive `instance` as soon as the machine knows instances,
  otherwise `account` as before. Request shapes are all in `identityArgs` (`platform/harness.ts`).
- When a machine responds "unknown method", the accounts screen remains: a subscription is added
  through the old call, an API key is refused.
- Selection memory:
  - the last selected instance is kept per machine and engine in `escape-provider-instance-v1`;
  - `escape-<provider>-account-v1` is read through the same mapping and still written for older builds;
  - a session keeps its account per engine (`accounts`): a Claude "Travail" (Work) → Codex → Claude thread returns
    to "Travail".
- The same subscription (provider, case-insensitive address, organization) is listed once per machine, borrowed login
  first, based on host `duplicateOf`, otherwise from account reads (one extra read per account on an SSH machine).
  - Its duplicate is never selectable: no selector, "Nouvelle session" (New session), tab, card, gauge, "Premiers pas" (Getting started) or machine list.
  - It remains as a gray row "même compte que « … »" (same account as "…") with "Retirer" (Remove), or
    "Se déconnecter" (Sign out) for the default account, which cannot be removed.
- The API key is sent once in `harness_provider_instance_add`, neither kept nor redisplayed by the console. It is
  behind the `api-keys` dev feature.
- Not verified on screen.
- Still per provider, not per instance: analytics.
- `AddConnectionMenu` and `AddAccountDialog` were no longer used by any screen: removed on 09/11/2026, with their test.

**Step 6 on the host, completed on 08/11/2026: sessions start on an instance, and the window manages instances.**
- `harness_provider_instance_add`, `_update` and `_remove` (RPC, in `STARTS_WORK`) go through
  `providers/manage.rs`.
- A subscription instance remains an account of its engine: it is created, renamed and removed through account calls.
- An "API key" instance:
  - has its own `instances/<id>/` folder (0700) and its key in the vault;
  - its id comes from the name (`<engine>-<slug>`, then `-2`), and is never reused;
  - its key is never returned, journaled or put in an error;
  - its entry is written only after the key is in the vault;
  - removal extracts the key before deleting the folder, then marks the id removed. A failure never leaves an orphaned
    secret, and repeating removal resumes where it stopped.
- `harness_start` and `harness_resume` take `instance`, which takes precedence over `account`. The instance must be
  ready, otherwise refusal includes its reason, with no fallback. Resume prefers the journaled instance for the same
  engine.
- Launch goes through `EngineIdentity` (the account, or the instance folder and key). `Launch::connect`
  (`engine_restart.rs`) rereads the key from the vault and masks it (`mask_for_task`) at every start and engine restart.
- The journal for an "API key" instance carries its id as the account: an older app refuses resume instead of using
  the default subscription.
- `harness_models` and `harness_account` take `instance`. An "API key" instance has no quotas ("Facturé à l’API,
  pas de quotas d’abonnement" (Billed to API, no subscription quotas)).
- The same account is never listed twice:
  - previously read identities (case-insensitive address, organization) are kept in `provider-identities.json`, with
    no secret. They are written by account reads, sign-ins and sign-outs, never by a display-time probe, and an unknown
    identity is never treated as a duplicate. A read only adds a connected identity, never forgets one: an expired
    login reads as signed out without an error (the CLI's, and the default account that borrows it), yet stays the same
    account, listed once with its reconnection; only a sign-out or a removal forgets it (11/11/2026);
  - a managed instance signed into the same account as an instance listed before it (CLI login first) carries
    `duplicateOf`, on `InstanceView` and in `harness_engine_accounts`;
  - a sign-in that lands on an account already present is immediately signed out, never the CLI one, with a message
    naming the other one;
  - an unavailable instance of orcharness's own still holds its account: it can be signed out or removed. (Claude's
    borrowed login is no longer unavailable under `engine.sandbox` on Windows and Linux since 02/12/2026, and
    `InstanceSpec::borrowed_refusal` is removed: `engine-accounts.md`.)
- A default Codex with no own login, borrowing the CLI one, has no action on its row: it "utilise le login de « Compte
  du CLI »" (uses the login for "CLI account") (`duplicateAction`, `borrowsCli`).
- Not verified in real use:
  - billing by Claude Code API key in a new folder, and Codex billing;
  - keychain use from the signed app;
  - the "remove during a session" guard for an "API key" instance, which requires a real session.
- Rotating a key reaches sub-agents only when they are next opened.
- The `api-keys` dev feature stays disabled until these points are verified in the app.

**App test, 09/11/2026** (mcp-app-desktop, isolated copy `com.aidesignlab.escape.mcptest`, fresh data,
machine CLI logins).
- Duplicates: default Codex without its own login borrows the CLI one. It has no tab, card, gauge or selector badge,
  and remains a gray row "ChatGPT · Principal : utilise le login de « Compte du CLI »" (ChatGPT · Primary: uses the
  login for "CLI account"), with no action.
- Add a Claude account through Fournisseur → Identité → Connexion (Provider → Identity → Sign-in):
  - sign-in starts and waits for its code;
  - "Retirer…" (Remove…) says "Sa connexion en cours sera annulée d’abord." (Its ongoing sign-in will be cancelled first.);
  - removal succeeds in 484 ms;
  - afterward, `claude-accounts/` is empty, the id is in `removed` and no `claude auth login` remains.
- Under `api-keys`: the "Clé d’API" (API key) choice appears, with a `password` field and no autocomplete. No key
  was saved during the test.
- Fixed after the test:
  - the status sentence counted the hidden duplicate ("3 comptes connectés sur 2" (3 accounts signed in out of 2)):
    only tabs are counted;
  - sign-in for an added account was not launched until rereading the whole list (`signInAdded`), and the card said
    "non connecté" (not signed in) meanwhile: it now starts immediately.
- Remaining: on the very first read, before the host knows the identity (`provider-identities.json`), a duplicate
  briefly appears as a tab.
- Not tried in the app: a real API-key instance, a session launched on an instance, an SSH machine.

**OpenRouter and direct keys, completed on 09/11/2026 (host side).** An "API key" instance has an endpoint (`endpoint`): `anthropic`
or `openrouter` for Claude, `openai` or `openrouter` for Codex, first one by default (`InstanceSpec::endpoints`, read
by the window from `apiEndpoints` in `harness_engines`). Addresses are constants in engine crates. An entry in
`providers.json` naming its own address (`baseUrl`) is unavailable, and an unknown endpoint is not read. The OpenRouter
key is stored as `OPENROUTER_API_KEY`, masked and tainting like the others. Claude Code uses the gateway according to
OpenRouter documentation: `ANTHROPIC_BASE_URL=https://openrouter.ai/api`, key in `ANTHROPIC_AUTH_TOKEN`, empty
`ANTHROPIC_API_KEY`, and aliases `~anthropic/claude-*-latest` in `ANTHROPIC_DEFAULT_*_MODEL` and
`CLAUDE_CODE_SUBAGENT_MODEL` (value chosen by orcharness, not specified in the documentation), without fast mode. Its
catalog is Claude Code's, mapped to its aliases. Codex receives provider `openrouter` in the instance folder's
`config.toml`, rewritten at every start (`base_url` from orcharness, `env_key = "OPENROUTER_API_KEY"`,
`wire_api = "responses"`), and the key only in the environment, never in the file or through a shell. Its catalog comes
from `GET /api/v1/models` read by the host (text `openai/*` models with tools; low/medium/high efforts assumed for
reasoning models); a failure is an error, never an invented list. An OpenRouter instance card says
"OpenRouter · billed per use", without quota windows, with a `note` line from
`GET /api/v1/key`, and "OpenRouter key refused" on a 401. Engine Seatbelt profile already
reaches any host on 443. Not verified without a real key: OpenRouter billing and aliases, Claude Code's catalog through
the gateway, and Codex with an `env_key` provider and `openai/…` names.

### Separate UI entry (09/11/2026)

Configuration now takes place in "Réglages → Fournisseurs" (Settings → Providers) (`#/providers`, engine in `?engine=`), with a list on the left
and details on the right. "Forfait et usage" (plan and usage) keeps the measurements, without identity actions. Adding is engine-first,
then authentication method in one form, without changing the instance model or host APIs. Endpoints remain those
declared by the driver; OpenRouter is a sign-in method for a compatible engine. See `docs/design/accounts.md` for the
flow and secret deletion rules.

## OpenRouter as an engine (09/11/2026)

`openrouter` is a standalone `ENGINES` entry, without a subscription account or implicit login.
Each connection is a managed instance, with `OPENROUTER_API_KEY` in the existing vault and its own HOME/XDG.
The window offers this engine in the left column; the historical Codex/Claude gateways remain readable, but are no
longer offered for addition when an engine with the endpoint id is present. API identities travel through the same
commands, preferences, resumes and model caches as accounts, through `hasIdentities`, without claiming these engines
have a subscription account book (`hasAccounts`).

Execution uses `POST https://openrouter.ai/api/v1/chat/completions` directly, in `orcharness-kernel-host`:
`Driver::Api` shares no program, installation or maintenance lock with OpenCode. Catalog and text/tools filter belong
to `model_catalog/openrouter.rs`. Session ids remain `openrouter/<OpenRouter id>`; the request sends the official id
without this internal prefix. The key stays in the vault, then in the HTTPS Authorization header; no agent config file.

The SSE stream is limited to 8 MiB and 180 s per HTTP attempt. Before streaming, the transport retries connection
failures and temporary HTTP 429, 500, 502, 503, 504 and 529 responses up to four times. It observes numeric
`Retry-After` delays of at most 120 s and stops on a longer delay. Otherwise the wait starts at 15 s and doubles.
Billing, authentication and policy errors are terminal. Cancellation also cancels a pending wait. A broken stream
after acceptance is reported with the turn, so a tool action is never replayed by this transport.
Three consecutive completed responses without visible text or tools fail the turn. Earlier empty responses are
charged and retried against the same message history. The optional `runtime.trace` records the sanitized request
frame and the appended messages; `keep` is the prefix length from the preceding event of the same session.
An empty prefix starts a new trace. A transport retry sends the same body and has its own diagnostic event.
Only tools declared by kernel capabilities are exposed; all arguments are validated before returning calls to the
harness. Results and reasoning details continue in history. An interrupted conversation is reconstructed from the
journal on the next turn through the restart mechanism. Tokens are accumulated per turn; models without images refuse
images produced by tools. Offline tests cover HTTP/SSE, HTTP refusal, missing end, cancellation, fragmented calls,
unknown tools, unexpected results and token counting. These checks do not include a real billed call.

OpenCode remains a separate ACP entry, a kernel engine since 01/12/2026. The Providers page separates "Agents" and "API providers".
Sources: [OpenRouter streaming](https://openrouter.ai/docs/api-reference/streaming),
[OpenRouter tools](https://openrouter.ai/docs/guides/features/tool-calling).

# Local model catalog (09/11/2026)

`orcharness-kernel-host/src/model_catalog/` keeps two embedded public snapshots: `models-dev.json` (community-wide reference,
`https://models.dev/api.json?type=all`, MIT license retained alongside it) and `openrouter.json` (official catalog,
`https://openrouter.ai/api/v1/models`). `snapshot.json` keeps download date, URLs and SHA-256 values; tests check
fingerprints and schemas. The client app's `bun run models:update` refreshes snapshots for the next build, without a key
or additional dependency.

When each host starts, the service copies snapshots to `<data>/model-catalog/` if they are not already there. Each
file is a JSON envelope: `source`, `checkedAtMs`, `fetchedAtMs`, `etag`, `error`, `document` (the source JSON response).
Readers use memory, then a valid file, otherwise the embedded snapshot. There is no network call when selecting an
OpenRouter model or starting a turn.

Refresh starts in the background at startup, then checks its schedule every hour: at most one download per source per
24 h, including failures, with the date persisted across launches. `ORCHARNESS_KERNEL_MODEL_CATALOG=off` starts no refresh
(integration test binaries, with `ORCHARNESS_KERNEL_COMPAT_URL=off`). HTTPS only, no key, 15 s maximum, 32 MiB maximum,
`If-None-Match` when the source provides an ETag. A 304 keeps the data; invalid JSON or network error retains the last
valid document and records the reason in `error` and logs. Writing uses a synchronized temporary file and atomic
replacement. Readers do not wait on the network, and two concurrent refreshes in the same host do not duplicate the
request.

The OpenRouter driver and its former access through Codex read the local official catalog. Quotas and spending for a
key are read using that key, outside this public cache. `models.dev` describes models: it does not create a driver,
prove account access or replace Codex or Claude Code catalogs. Direct connections therefore continue to use their
current engine until integration of the shared API engine.

`harness_model_catalog` (`engine`, `provider`) exposes a preview of this local data, without an instance or key, over
RPC. It refuses an endpoint not declared by the engine and returns `source`, `fetchedAtMs`, `error`, `models`
(`id`, `name`, `context`, `compatible`). `compatible: null` means the public catalog does not prove compatibility;
only the standalone OpenRouter driver determines it using its text/tools filter. This read does not start an engine
process or trigger a download.

### OpenCode, a kernel engine (01/12/2026)

The native OpenCode driver of 09/11/2026 (`opencode serve` on the user's own profile and providers, its own tools
behind harness cards, `opencode-native.json`, the `native-opencode/` folder, the `harness_opencode_*` methods and their
types) is removed. OpenCode runs through its ACP agent ([acp-agents.md](acp-agents.md)) in the app as in the CLI: its
model is given orcharness kernel tools only (`run_code`, and `delegate` when the task delegates), run in the
isolated kernel, and its process runs under the engine sandbox (Linux: a
network namespace of its own; macOS: the machine's loopback; refused on Windows, where `harness_engines` lists it
`enabled: false` with its `unavailable` reason). Its login and providers are its own, in `acp/opencode/` of the data
folder, signed in from its terminal (`terminalLogin` in its descriptor). A factory reset still removes the
`opencode-native.json` and `native-opencode/` that driver left (`reset/ownership.rs`). A task journaled on it
(`engine.opencode.isolation` `native`) refuses to reopen, whatever engine is asked, with a French message that says to
start a new session (`sessions::refuse_native_opencode`): its conversation lived on that driver's server, and its tools
acted outside the kernel.

Isolation per session (12/11/2026): `TaskView.isolation` (`Isolation` in `orcharness-rpc`) is `kernel` (actions only through
`run_code` in the isolated kernel: its sandbox, mode cards, cell journal and taint apply) or `native` (the engine's
own tools: none of these confine them). `harness_engines` gives the same `isolation` per engine, before a session
starts. Sole owner: `engines/isolation.rs` in `orcharness-kernel-host`, from the registry entry; every engine start
(`Launch::connect`, new, reopened, restarted or worker) checks it against `Engine::uses_native_tools`, refuses a
mismatch, then journals `engine.<id>.isolation`. An older server sends no `isolation`: a client must not read its
absence as `kernel`. A kernel session is never offered a native engine for `delegate`, `spawn_task` or `plan_tasks`
(`EngineChoice::agent_engines`), and a native permission that may leave the machine is a taint exit (12/11/2026,
`docs/agents/taint.md`). A native driver also reports each tool event (`EngineStep::NativeTool`: path, command,
`exit`): a native `read` or `shell` that names `.env`, or a result the redaction or known values change, taints the
task, and in Full access a tainted exit is journaled (`nativeExit`) for `journal check`; observation only. Since
01/12/2026 the native engines are the native ACP agents (`agy`, [acp-native-agents.md](acp-native-agents.md)). agy is on
standby: only a build with the cargo feature `agy` has it in `harness_engines` and the registry. Without it, no native
engine exists, and a saved agy instance stays in `providers.json` but is not listed (`engines::STANDBY`).
