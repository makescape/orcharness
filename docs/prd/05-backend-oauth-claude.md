# PRD 05 : Backend Claude par OAuth (abonnement) via `claude -p`

## Contexte
leanharness appelle aujourd'hui `POST /v1/messages` avec `x-api-key` (`src/api.rs`). Kevin veut que le
backend par défaut passe par l'abonnement Claude, comme termorcharness : la CLI officielle `claude -p`
garde le login OAuth, leanharness ne fait que la piloter. Étude détaillée (chemins dans termorcharness) :
`.work/study-05.md` du dépôt principal.

Justification par le banc (AGENTS.md) : le bras termorcharness passe par Claude Code ; un bras
leanharness sur le même transport, le même compte et la même version de Claude Code compare les harness,
pas les transports. Le coût rapporté reste un équivalent API calculé depuis les tokens.

## Périmètre

### 1. Un trait `Backend`
- Ce qui ne dépend pas du fournisseur reste commun : exécution de `bash` (sandbox, proxy, troncature),
  contexte (prompt court, `AGENTS.md`, index des skills), journal, masquage des secrets, limites.
- Un backend reçoit la tâche, le prompt système et un rappel `run_bash(input) -> résultat`, et rend
  l'arrêt (`end_turn`, `max_turns`, `max_tool_calls`, erreur) en écrivant ses tours au journal.
- `--backend claude` (défaut) et `--backend api` (secours). Le backend `api` garde la boucle actuelle et
  passe derrière une feature cargo `api` (désactivée par défaut) : le budget du cœur (~1 500 lignes) se
  mesure sur la build par défaut.

### 2. Backend `claude` (défaut)
- Processus : `claude` (variable `LEANHARNESS_CLAUDE`, sinon le `PATH`), lancé sur l'hôte, hors sandbox,
  dans le workdir, avec :
  `-p --output-format stream-json --verbose --input-format stream-json --no-session-persistence
  --disable-slash-commands --tools "" --strict-mcp-config
  --mcp-config '{"mcpServers":{"lean":{"type":"sdk","name":"lean"}}}' --allowedTools mcp__lean__bash
  --setting-sources= --safe-mode --no-chrome --permission-mode default --permission-prompt-tool stdio
  --system-prompt <prompt leanharness> --model <id>`.
  `--bare` est exclu : il interdit l'OAuth.
  `--no-session-persistence` reste le défaut ; seule exception, la session optionnelle ci-dessous.
- Session optionnelle (décision du propriétaire, 03/12/2026, pour les cas à deux tours du banc pilote) :
  `--session-id <uuid>` ouvre une session que Claude Code garde, `--resume <uuid>` la reprend dans un nouveau
  processus (les deux s'excluent ; sans elles, rien ne change). La transcription est celle de Claude Code, dans
  son propre dossier (`~/.claude/projects/`) : leanharness ne stocke aucune mémoire. `--stop-file <chemin>` est le
  Stop : quand le fichier apparaît, la commande bash en cours est arrêtée (bwrap), l'`interrupt` existant est
  envoyé, une ligne `stop` (avec son délai) est journalisée et le fichier est supprimé ; avec ce
  fichier, une ligne `tool_start` précède chaque appel bash pour qu'un banc voie une action commencer. `--then <texte>` envoie un second message
  utilisateur dans le même processus une fois le premier tour terminé.
- Modèle unique par défaut : `CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK=1` est posé, un refus du modèle ne
  bascule pas sur un autre modèle et l'exécution reste sur `--model` ; elle s'arrête sur `refusal` (code 1).
  Bascule sur refus optionnelle, décision du 03/12/2026 (un essai réel sur `claude-opus-5-5` arrêté par un
  refus après 119 s, sans rien livrer) : `--refusal-fallback` (backend `claude` seulement, inactif par
  défaut) ne pose pas cette variable et pose `CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL=1` ; Claude Code reprend
  alors la réponse refusée sur un autre modèle et le garde pour la session. Sans cette route par défaut,
  Claude Code 2.1.336 ne bascule que pour les catégories de refus de sa table (`claude-opus-5-5` : `bio` et
  `frontier_llm` vers `claude-opus-5`, `cyber` vers `claude-opus-4-8`) : le refus `reasoning_extraction` de
  l'essai finissait sur `model_refusal_no_fallback` (essai `lean-4`). Avec elle, l'essai `lean-11` a basculé
  sur `claude-opus-5` après le second refus (Claude Code réessaie une fois sur le même modèle). Un banc doit dire quel modèle a produit le résultat : le journal porte une
  ligne `refusal` et une ligne `model_switch`, le `summary` la liste `models` (voir Journal).
- Un seul outil, sans processus MCP séparé (approche de termorcharness, `engine/mcp.rs`) : la requête de
  contrôle `initialize` déclare `sdkMcpServers: ["lean"]` ; leanharness répond lui-même aux messages MCP
  relayés en `control_request` de sous-type `mcp_message` (`initialize`, `tools/list` avec le seul outil
  `bash` et son schéma actuel, `ping`, `tools/call`). `tools/call` passe par le même `run_bash` que
  l'API : sandbox bubblewrap, proxy de sortie, journal.
- Fermé par défaut : l'événement `system/init` doit lister exactement `mcp__lean__bash`, sinon arrêt
  avant tout appel. Tout `can_use_tool` est refusé sauf pour `mcp__lean__bash` ; un `tools/call` vers un
  autre outil reçoit `isError`. Toute autre requête de contrôle reçoit une erreur, journalisée.
- Prompt : `--system-prompt` remplace celui de Claude Code par celui de leanharness (thèse du dépôt :
  contexte minimal) ; tâche envoyée comme premier message utilisateur stream-json.
- Correspondance des options :
  `--max-tool-calls` compté sur `tools/call` ; l'appel en trop n'est pas exécuté (résultat `isError`),
  puis interruption (`control_request` `interrupt`) et code de sortie 3.
  `--max-turns` compté en requêtes au modèle (identifiants `message.id` distincts) ; au-delà,
  interruption et code 3.
  `--max-tokens` → `CLAUDE_CODE_MAX_OUTPUT_TOKENS` ; `--no-cache` → `DISABLE_PROMPT_CACHING=1` ;
  `--temperature` refusé avec ce backend (Claude Code ne l'expose pas).
- Skills à la demande : inchangé. L'index (nom + description) est dans le prompt, le modèle lit
  `SKILL.md` avec `bash` ; `--disable-slash-commands` et `--setting-sources=` coupent les skills, plugins,
  hooks et `CLAUDE.md` de Claude Code lui-même.

### 3. Authentification et secrets
- Défaut : le login de l'hôte (`claude auth login`), lu par Claude Code seul ; leanharness ne lit jamais
  `~/.claude/.credentials.json` ni le trousseau.
- Option : `CLAUDE_CODE_OAUTH_TOKEN` (jeton de `claude setup-token`, lancé par Kevin) ; lu au démarrage
  par le re-exec existant (`read_secrets`) et passé à `claude` seulement. Jamais en argv, jamais au
  journal, masqué par le `Redactor`.
- Environnement de `claude` : vidé puis liste blanche (`PATH`, `HOME`, `LANG`, `TERM`, `TMPDIR`) plus
  `DISABLE_AUTOUPDATER=1` et `CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK=1` (avec `--refusal-fallback` :
  `CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL=1` à sa place) ; toute variable héritée `CLAUDE*` ou `ANTHROPIC*` est retirée (une seule
  identité, comme `inherited_identity` de termorcharness).
- Sandbox : rien ne change pour `bash` (env en liste blanche, `$HOME` en tmpfs). `--sandbox none` est
  refusé avec le backend `claude` sur l'hôte : `bash` lirait `~/.claude`. Seul l'exécuteur `docker`
  (banc, ci-dessous) remplace bubblewrap.

### 4. Journal
- Une ligne par requête au modèle, depuis les événements `assistant` : `message.usage` dédoublonné par
  `message.id` (Claude Code répète la même requête sur plusieurs trames), avec `input_tokens`,
  `output_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens` (et la répartition 5 min /
  1 h quand elle est donnée). Mêmes champs qu'aujourd'hui, `bench/bench_results.py` n'a pas à changer.
  `--include-partial-messages` : la requête est journalisée dès son `message_start` (entrée et cache),
  puis fusionnée avec ses trames et son `message_delta` sous le même identifiant.
- Réconciliation avec l'événement `result` (`usage`, `modelUsage`, `num_turns`, `total_cost_usd`) : un
  écart est journalisé, le total du `result` fait foi (par modèle pour `modelUsage`, comme le coût du banc).
- Refus et bascule : une ligne `refusal` (tour, modèle qui refuse, `message_id`, `category`) quand une requête finit sur
  `stop_reason: refusal`, ou sur l'avis `system/model_refusal_no_fallback` ; une ligne `model_switch` (tour,
  `from`, `to`, `trigger`) sur l'avis `system/model_refusal_fallback` ou `system/model_fallback`, ou quand une
  requête vient d'un autre modèle que la précédente sans avis (`trigger: observed`) ; un avis qui répète la
  bascule déjà vue n'ajoute pas de ligne. Le `summary` porte `models` : par modèle qui a répondu, ses tokens
  (entrée, sortie, cache lu et écrit), du `modelUsage` du `result` ou des requêtes vues s'il compte plus.
- Analyse : chaque ligne porte `ts_ms` (heure Unix UTC en millisecondes) ; une requête porte `duration_ms`
  (jusqu'à sa première trame) et `wall_ms` (jusqu'à sa dernière trame d'usage, sa vraie durée) ; une ligne
  `tool` porte `timeout_asked`, `timeout_s` et `output_bytes` ; la ligne `result` porte `safety_stops` et
  `terminal_reason` du `result` de Claude Code. Champs ajoutés seulement, aucun renommé.
- Ligne de départ : backend, version de Claude Code (`claude_code_version` de `system/init`), modèle,
  type d'identité (`apiKeySource`, jamais une valeur), liste des outils vue dans `system/init`.

### 5. Backend `api` (secours)
- Inchangé (`x-api-key`, `ANTHROPIC_API_KEY`), feature cargo `api`. Le relais de clé du banc n'ayant plus
  d'usage, `--allow-plain-http` et `bench/key_relay.py` sont supprimés (pas de compatibilité gardée).

### 6. Codex
- Non implémenté dans ce PRD : ce n'est pas simple. termorcharness pilote `codex app-server` avec un
  outil dynamique et une attestation de la liste d'outils (`experimentalRawEvents`), ~4 950 lignes. Le
  trait `Backend` doit pouvoir l'accueillir ; un PRD 06 le fera si le banc le justifie.

### 7. Banc : les deux bras sur l'OAuth, jeton sur l'hôte
- Contrat (`bench/contract.env`) : `AUTH=oauth`, `LEAN_BACKEND=claude`, `CLAUDE_VERSION` (passe du
  lancement au contrat : la même version de Claude Code pour les deux bras). `compare.sh` exige
  `CLAUDE_CODE_OAUTH_TOKEN` (jeton `claude setup-token`, un seul compte pour les deux bras) et vérifie
  `claude --version` de l'hôte contre `CLAUDE_VERSION`.
- Bras leanharness (`bench/leanharness_agent.py`) : agent Harbor externe (pas *installed*), qui lance
  leanharness **sur l'hôte** avec `--backend claude --sandbox docker:<utilisateur>@<conteneur>` et le journal
  écrit directement dans le dossier de logs de l'essai. Nouvel exécuteur `docker:[<utilisateur>@]<conteneur>` :
  chaque commande devient `docker exec -i -e LEANHARNESS_EXEC=1 [-u <utilisateur>] -w <workdir> <conteneur>
  timeout -s KILL <s> bash -c <cmd>` (l'arrêt d'un `docker exec` client ne tue pas le processus du conteneur,
  d'où `timeout` dedans, et le marqueur qui permet à l'adaptateur de l'arrêter quand Harbor annule l'essai) ;
  `AGENTS.md` et l'index des skills sont lus par ce même exécuteur. Le conteneur ne voit que les commandes et
  le marqueur : ni jeton, ni relais, ni binaire leanharness. Le jeton n'entre pas dans l'environnement de
  Harbor (transmis à `docker compose`) : l'adaptateur le lit dans un fichier privé (`LEANHARNESS_TOKEN_FILE`).
  Le conteneur est le service `main` du projet Compose de l'essai, prouvé par un fichier aléatoire relu. Disparaissent : l'upload du binaire, les gardes ptrace et ancêtres,
  la passerelle, `--allow-plain-http`, le nettoyage du jeton dans les logs.
- Bras termorcharness : `compare.sh` le lance enfin. L'adaptateur épinglé (`fad3b739`, mode
  `claude_auth=oauth` déjà présent) fait tourner Claude Code dans le conteneur ; on ne le modifie pas.
  Nouveau `bench/termorch_oauth_agent.py` (sous-classe de `TermorcharnessAgent`) : le conteneur reçoit un
  jeton factice au format `sk-ant-oat01-<aléa>` (passe la vérification de préfixe), `HTTPS_PROXY` vers
  la passerelle et `NODE_EXTRA_CA_CERTS` vers une CA de session uploadée ; termorcharness ne retire pas
  ces deux variables (`engine_env.rs`). Nouveau `bench/oauth_relay.py` (remplace `key_relay.py`) sur
  l'hôte : CA et certificat éphémères générés par `openssl` au démarrage, TLS terminé pour
  `api.anthropic.com` seulement, `Authorization: Bearer <factice>` remplacé par le vrai jeton (corps non
  compressé exigé pour le masquage), tout autre hôte tunnelé (`CONNECT`) sans être lu, vers une adresse
  publique seulement ; aucun en-tête ni corps journalisé.
- Étape 0, avant tout le reste : un essai manuel sur une tâche montre que Claude Code (version du contrat)
  accepte ce proxy et ce jeton factice. En cas d'échec, le bras termorcharness reste collecté à part
  comme au PRD 04, et le rapport le dit.
- `bench_results.py check` attend `agent.kwargs.claude_auth=oauth` et le nouvel agent.
- Limite connue, identique au relais actuel : depuis le conteneur termorcharness, le jeton factice
  permet des appels au modèle sur l'abonnement, le temps du lancement ; le vrai jeton n'y entre jamais.

## Hors périmètre
Backend Codex, ACP, pont Agent SDK en TypeScript (termorcharness l'a, `claude -p` suffit ici), reprise de
session par leanharness lui-même (récapitulatif, mémoire propre ; seule la session optionnelle de Claude Code
ci-dessus est admise, depuis le 03/12/2026), compaction, confinement du processus `claude` lui-même (il n'a aucun
outil).

## Critères de succès
- Sans `ANTHROPIC_API_KEY`, `leanharness run` résout une tâche simple sur le login de l'hôte ; le journal
  a les tokens d'entrée, de sortie, de cache lu et écrit de chaque requête, cohérents avec `result`.
- Un test de contrat sans modèle (faux `claude` en Python, comme `tests/fake_claude.py` de
  termorcharness) prouve : les flags ci-dessus, l'arrêt si `system/init` montre un autre outil, le refus
  des `can_use_tool` étrangers, les limites `--max-tool-calls` et `--max-turns`, le dédoublonnage par
  `message.id`.
- Un test prouve que ni `CLAUDE_CODE_OAUTH_TOKEN` ni le contenu de `~/.claude` n'apparaissent dans
  l'environnement, l'argv, les fichiers du sandbox, le journal ou le contexte du modèle.
- `--backend api` passe les tests existants avec `--features api`.
- `bench/compare.sh --dry-run` montre les deux bras en OAuth ; un lancement réel joue les deux bras sans
  intervention, et aucun fichier de logs ni environnement de conteneur ne contient le vrai jeton.
- Cœur sous ~1 500 lignes sur la build par défaut ; `cargo fmt --check`, `cargo clippy -- -D warnings`,
  `cargo test` (avec et sans `--features api`) et `python3 -m pytest bench` passent.

## Questions ouvertes
- Harbor n'est plus installé sur la machine : le nom du conteneur (projet compose, service) et la prise
  en compte de `--ae` dans l'env des `exec` restent à vérifier sur la version utilisée.
- Budget du cœur : le compter sans la feature `api` est la proposition de ce PRD ; à confirmer dans
  `AGENTS.md`.

## Prompt /speckit.specify
```
/speckit.specify Faire du backend par défaut de leanharness l'abonnement Claude via la CLI officielle `claude -p` (OAuth géré par Claude Code), à la manière de termorcharness. Introduire un trait Backend : exécution de bash, contexte, journal, masquage et limites restent communs ; `--backend claude` (défaut) et `--backend api` (l'appel direct actuel avec x-api-key, derrière une feature cargo `api`). Le backend claude lance `claude -p` en stream-json dans les deux sens, sans outil natif (`--tools ""`), sans settings, plugins, hooks ni slash commands (`--setting-sources= --safe-mode --disable-slash-commands --strict-mcp-config`, jamais `--bare` qui interdit l'OAuth), avec le prompt système de leanharness, et expose au modèle un seul outil `bash` via un serveur MCP de type sdk servi par leanharness sur le protocole de contrôle stdio ; chaque appel s'exécute dans le sandbox bubblewrap existant. La session s'arrête si `system/init` montre un autre outil ; toute autre permission est refusée. Les limites d'appels d'outil et de requêtes sont appliquées par leanharness. Les tokens (entrée, sortie, cache lu et écrit) sont journalisés par requête depuis les événements `assistant`, dédoublonnés par `message.id` et réconciliés avec l'événement `result`. L'auth est le login de l'hôte, ou un jeton `claude setup-token` passé à `claude` seulement ; aucun credential n'entre dans le sandbox, et `--sandbox none` est refusé avec ce backend. Codex n'est pas implémenté. Adapter le banc : contrat en OAuth avec la même version de Claude Code pour les deux bras ; le bras leanharness tourne sur l'hôte et n'exécute que ses commandes bash dans le conteneur Harbor (`--sandbox docker:<conteneur>`) ; le bras termorcharness, adaptateur épinglé inchangé, reçoit un jeton factice et passe par un relais OAuth sur l'hôte (HTTPS_PROXY et une CA de session) qui substitue le vrai jeton pour api.anthropic.com seulement ; key_relay.py et --allow-plain-http disparaissent. Critères de succès : une tâche simple réussie sans ANTHROPIC_API_KEY ; un test de contrat avec un faux claude couvre flags, garde de l'outil unique, refus des permissions, limites et dédoublonnage des tokens ; un test prouve qu'aucun credential n'apparaît dans l'environnement, l'argv, les fichiers du sandbox, le journal ou le contexte du modèle ; compare.sh joue les deux bras sans intervention sans que le vrai jeton entre dans un conteneur ; le cœur reste sous ~1 500 lignes sur la build par défaut ; fmt, clippy -D warnings, cargo test (avec et sans --features api) et les tests Python du banc passent.
```
