# Banc de comparaison leanharness / termorcharness (PRD 04, PRD 05)

Joue leanharness et termorcharness sur un sous-ensemble de Terminal-Bench, avec le même modèle, les mêmes limites, le
même compte Claude (OAuth, abonnement) et la même version de Claude Code, écrit une ligne JSON par tâche au format
commun du PRD 00, puis un rapport Markdown.

| Fichier | Rôle |
| --- | --- |
| [`contract.env`](contract.env) | Contrat commun : corpus, modèle, limite d'appels d'outil et de temps, cache, commit de termorcharness, authentification, version de Claude Code |
| [`subset.txt`](subset.txt) | Les 63 tâches sans GPU du corpus 4.1.0 de `~/lab/sandbox/codeharness-tbench`, dans l'ordre |
| [`leanharness_agent.py`](leanharness_agent.py) | Adaptateur Harbor externe : leanharness sur l'hôte, ses commandes bash dans le conteneur de la tâche |
| [`termorch_oauth_agent.py`](termorch_oauth_agent.py) | Sous-classe de l'adaptateur épinglé de termorcharness : jeton factice, proxy et CA de session dans le conteneur |
| [`oauth_relay.py`](oauth_relay.py) | Relais OAuth côté hôte : remplace le jeton factice par le vrai pour `api.anthropic.com` seulement |
| [`compare.sh`](compare.sh) | Script unique : les deux bras, collecte, rapport |
| [`bench_results.py`](bench_results.py) | Format commun (`collect`), rapport (`report`), reproductibilité à ±1 tâche (`repro`) |
| [`test_bench.py`](test_bench.py) | Tests sans Harbor, sans Docker, sans modèle, sans Claude Code ni vrai jeton |

## Ce qui est réutilisé, sans y écrire

- Le corpus Terminal-Bench 4.1.0 et ses images, préparés par `~/lab/sandbox/codeharness-tbench/run3h.sh prepare`.
- Harbor (`harbor run`), avec les mêmes options communes pour les deux bras.

## Prérequis d'un vrai lancement

1. Harbor installé (`uv tool install harbor`), Docker, `openssl`, et le corpus préparé (voir ci-dessus).
2. Le binaire leanharness de l'hôte dans un dossier (il tourne sur l'hôte, plus dans le conteneur) :

   ```sh
   cargo build --release && mkdir -p .work/bin && cp target/release/leanharness .work/bin/
   ```

3. Claude Code sur l'hôte, à la version `CLAUDE_VERSION` du contrat (`claude --version`, vérifiée par `compare.sh`).
4. Un jeton `claude setup-token` (lancé par l'opérateur) dans `CLAUDE_CODE_OAUTH_TOKEN` : un seul compte pour les
   deux bras.
5. Le dossier `tbench/` de termorcharness au commit `fad3b739` (v0.2.4, `TERMORCH_TBENCH`), par exemple
   `git worktree add /tmp/termorch-fad3b739 fad3b739` dans le dépôt termorcharness, et le binaire Linux
   `termorcharness` de ce commit (`TERMORCH_BIN`, voir la docstring de son adaptateur).
6. Étape 0, avant un premier passage complet : un essai manuel sur une tâche (`ONLY=<tâche>`) montre que Claude Code
   de la version du contrat accepte, dans le conteneur, le proxy et le jeton factice. En cas d'échec, le bras
   termorcharness est collecté à part comme au PRD 04 et le rapport le dit.

## Commandes

Vérifier sans rien lancer (aucun appel au modèle, aucun conteneur) :

```sh
bench/compare.sh --dry-run
```

Lancer les deux bras (consomme l'abonnement : un passage complet de chaque bras), puis le rapport :

```sh
CLAUDE_CODE_OAUTH_TOKEN=... LEAN_BIN="$PWD/.work/bin" TERMORCH_TBENCH=/tmp/termorch-fad3b739/tbench \
  TERMORCH_BIN=<dossier du binaire termorcharness> bench/compare.sh lh-$(date +%Y%m%d-%H%M)
```

`N=<tâches en parallèle>` (4 par défaut), `ONLY="<tâche> <tâche>"` (une partie du sous-ensemble),
`RELAY_PORT` (port du relais OAuth, 8788 par défaut, 0 pour un port libre) et `LEANHARNESS_CLAUDE` (le `claude` de
l'hôte) sont facultatifs. Les jobs Harbor, journaux et résultats vont dans `.work/bench/` :
`.work/bench/<job>/termorcharness.jsonl`, `leanharness.jsonl` et `rapport.md`. Relancer la même commande
avec le même nom de job reprend après un arrêt : un bras dont le job Harbor existe (`.work/bench/jobs/<job>-<bras>`)
n'est pas rejoué, seulement collecté. Le premier lancement enregistre le contrat effectif du job
(`.work/bench/<job>/contract.txt` : paramètres de `contract.env`, dont `AUTH`, `LEAN_BACKEND` et `CLAUDE_VERSION`,
`SETUP`, empreinte SHA-256 du binaire leanharness, liste des tâches) ; une reprise qui en change un terme (autre
`ONLY`, autre binaire, autre version de Claude Code) est refusée avec la différence, tout comme un job leanharness qui a des essais sans contrat
ou un bras qui a des essais hors de la liste des tâches. Le job termorcharness est vérifié essai par essai
(`bench_results.py check`, sur la configuration que Harbor enregistre dans chaque `result.json`) : agent
(`termorch_oauth_agent:TermorchOauthAgent`), modèle, `engine=claude`, `claude_auth=oauth`, `max_tool_calls`,
`turn_timeout`, `claude_version`, multiplicateurs de temps, aucun autre réglage de l'adaptateur (`effort`,
`flags`... ; seuls `bin_dir` et `relay` sont libres), un seul essai par
tâche et le même `task_checksum` que l'essai leanharness de la tâche ; un écart arrête le script. Le
binaire termorcharness utilisé n'y figure pas et n'est donc pas vérifié. Si ce job n'a pas un essai pour chaque tâche (Harbor interrompu), le script
s'arrête en listant les tâches manquantes : supprimer ce dossier et relancer pour rejouer le bras.

Reproductibilité (critère du PRD 04, ±1 tâche) entre deux lancements du même harness sur le même ensemble de
tâches, comptée sur les tâches jugées dans les deux (sans erreur d'infrastructure). Deux harness différents, deux
ensembles de tâches différents (un lancement `ONLY` face à un passage complet) ou aucune tâche commune donnent un
échec ; si les tâches non jugées pourraient faire dépasser la tolérance, le résultat est un échec « incomplet » :

```sh
python3 -I bench/bench_results.py repro .work/bench/<job1>/leanharness.jsonl .work/bench/<job2>/leanharness.jsonl
```

Tests (construire d'abord le binaire de debug, que la tâche simulée lance avec `tests/fake_claude.py` comme
`claude` et un faux `docker` qui exécute `docker exec` en local) :

```sh
cargo build && python3 -I -B -m unittest discover -s bench -t bench
```

## Format commun

Une ligne JSON par essai : `harness`, `task_id`, `success`, `turns`, `input_tokens` (entrée hors cache),
`output_tokens`, `cache_read_tokens`, `cache_write_tokens`, `cost_usd`, `duration_s`, `tool_errors`, plus
`journal` (chemin du journal de l'essai), `infra_error` (voir plus bas, sinon `null`) et `stop` (cause d'arrêt
de leanharness : `end_turn`, `max_tool_calls`, `api_error`... ; `null` pour termorcharness).

| Champ | leanharness (`agent/leanharness.jsonl`) | termorcharness (`agent/journal.sqlite3`) |
| --- | --- | --- |
| `turns` | ligne `summary`, sinon lignes `assistant` (requêtes au modèle) | événements `engine.claude.request` |
| jetons | ligne `summary` (réconciliée avec le `result` de Claude Code), sinon somme des lignes `assistant` (essai coupé) | somme de `budget.usage` (`cacheWrite` + `cacheWriteLong` pour l'écriture) |
| `cost_usd` | jetons aux prix de termorcharness (Opus 5.5 : 4 / 0,20 / 5 / 20 $ par million) | dernier `budget.usage` si tarifé |
| `tool_errors` | lignes `tool` avec `is_error` (code non nul ou timeout) | cellules `kernel.result` dont le statut n'est pas `ok` (exception Python) : pas la même mesure, le rapport le dit |
| `duration_s` | `agent_execution` de Harbor | idem |

Erreurs d'infrastructure (`infra_error`) : `AgentSetupTimeoutError`, `EnvironmentStartTimeoutError`,
`NonZeroAgentExitCodeError` (la liste de `codeharness-tbench/bilan.py`), toute autre exception sans note du
vérificateur (panne Docker, job annulé), `ClaudeError` : un essai leanharness où Claude Code a fini en erreur
(déconnecté, API injoignable, quota ; la ligne `result` ou `error` du journal dit laquelle), `ToolCheck` : un essai
leanharness arrêté parce que `system/init` montrait un autre outil que `bash` (une autre version de Claude Code),
`ApiError` : la même panne avec le backend `api` (erreur de connexion, clé refusée 401/403, modèle inconnu 404, 429
ou 5xx après les reprises ; un 400, conversation trop longue par exemple, reste un échec du harness), et
`NoJournal` : un essai leanharness sans journal, donc jamais démarré (erreur d'usage 2, binaire non lançable ; la
raison est dans `agent/leanharness.txt`). Un essai coupé par la limite de temps
(`AgentTimeoutError`) garde sa note et reste dans la comparaison. L'adaptateur leanharness ne fait jamais échouer
l'essai sur un code de sortie non nul (limite d'appels d'outil, erreur d'API) : le vérificateur juge, le journal dit
pourquoi leanharness s'est arrêté (`stop`, repris dans la ligne commune).

Le rapport compare les tâches jouées par les deux harness sans erreur d'infrastructure (aucune : il refuse de
s'écrire et `compare.sh` échoue) : réussite, coût total et
par tâche réussie, médiane et p90 (rang le plus proche) des tours, jetons, coût, durée et erreurs d'outil, puis les
5 tâches au plus gros écart (verdict différent d'abord, puis écart de jetons totaux) avec le chemin de leurs journaux.

## Secrets

Un seul secret : le jeton `claude setup-token` de `CLAUDE_CODE_OAUTH_TOKEN`, sur l'hôte. `compare.sh` retire de son
environnement toute autre variable `CLAUDE*` ou `ANTHROPIC_*` et n'affiche jamais le jeton.

leanharness : l'adaptateur est un agent externe. leanharness tourne sur l'hôte avec le backend `claude` et
`--sandbox docker:<conteneur de la tâche>` ; le jeton passe de l'environnement de Harbor à leanharness, qui se relance
sans lui et ne le donne qu'à `claude`. Seules les commandes bash du modèle entrent dans le conteneur
(`docker exec ... timeout -s KILL <s> bash -c <commande>`), avec la lecture d'`AGENTS.md` et des skills : ni jeton,
ni relais, ni binaire leanharness, ni Claude Code. Le conteneur est trouvé par son nom d'hôte (par défaut l'identifiant
court du conteneur), vérifié par `docker inspect` ; le journal est écrit directement dans le dossier de logs de
l'essai, hors du conteneur, donc hors d'atteinte du modèle.

termorcharness : l'adaptateur épinglé (`fad3b739`) fait tourner Claude Code dans le conteneur et lui passe
`CLAUDE_CODE_OAUTH_TOKEN` par l'environnement de l'exec. `termorch_oauth_agent.py` (sous-classe, sans modifier
l'adaptateur) lui donne un jeton factice `sk-ant-oat01-<aléa>` (il passe la vérification de préfixe), plus
`HTTPS_PROXY` vers `oauth_relay.py` (par la passerelle par défaut du conteneur, avec un identifiant de proxy tiré pour
ce lancement) et `NODE_EXTRA_CA_CERTS` vers la CA de session, envoyée dans le conteneur ; termorcharness ne retire
pas ces deux variables. Harbor est lancé pour ce bras sans le vrai jeton, et l'adaptateur refuse de démarrer s'il
le voit. `oauth_relay.py` tourne sur l'hôte avec le vrai jeton : au démarrage, `openssl` crée une CA et un certificat
pour `api.anthropic.com` dans un dossier privé, supprimé à l'arrêt (seul le certificat public de la CA est écrit
dans `.work/bench/<job>/relay/ca.pem`). Un `CONNECT` vers `api.anthropic.com:443` est terminé en TLS par le relais :
chaque requête doit porter le jeton factice, remplacé par le vrai, sans suivre de redirection, et le vrai jeton est
masqué dans les réponses. Tout autre hôte est tunnelé sans être lu. Sans l'identifiant de proxy, rien n'est
relayé ; une requête doit arriver en entier sous 60 s (32 Mo au plus), 64 connexions au plus. Aucun en-tête ni corps
n'est journalisé.

## Limites connues

- Jeton factice : depuis un conteneur termorcharness, il permet des appels au modèle sur l'abonnement, à travers le
  relais, le temps du lancement ; le vrai jeton n'y entre jamais. Même limite que le relais de clé du PRD 04.
- Non vérifié ici (étape 0 ci-dessus) : que Claude Code de la version du contrat accepte, dans le conteneur, le proxy
  avec identifiant (`http://<utilisateur>:<mot de passe>@...`), la CA de `NODE_EXTRA_CA_CERTS` et le jeton factice.
- Non vérifié ici : un vrai `harbor run` (Harbor n'est pas installé sur la machine de développement), en particulier
  le nom d'hôte des conteneurs de Harbor (un service compose avec `hostname:` ferait échouer la recherche du
  conteneur, essai classé en erreur d'infrastructure) et le fait que Harbor ne transmette pas son environnement
  (donc le jeton, pour le bras leanharness) aux conteneurs. Les adaptateurs sont testés contre des substituts de
  Harbor, une tâche simulée, un faux `docker`, un faux `claude` et le vrai relais vers une API simulée.

- Effort : ni leanharness ni termorcharness (lancé sans `--claude-effort`) ne règlent l'effort : chacun garde la
  valeur par défaut de Claude Code.
- Prompt système : leanharness remplace celui de Claude Code (`--system-prompt`, thèse du dépôt), termorcharness
  le garde et y ajoute ses consignes : c'est une des différences mesurées.
- Limite d'appels d'outil : le même nombre et la même règle (l'appel au-delà n'est pas exécuté, l'essai s'arrête),
  mais l'unité diffère : une commande bash pour leanharness, une cellule `run_code` pour termorcharness. Le
  nombre de requêtes au modèle n'est pas plafonné à l'identique (termorcharness v0.2.4 n'a pas ce plafond) : le
  PRD 00 compte la limite de tours en appels d'outil, et le rapport le rappelle.
- Relais OAuth : le conteneur termorcharness doit joindre l'hôte par sa passerelle par défaut (Docker sous Linux,
  réseau en pont) et le pare-feu de l'hôte doit laisser passer `RELAY_PORT` depuis les réseaux Docker ; une tâche
  sans réseau ne joint pas le relais. Le bras leanharness n'a pas cette dépendance (Claude Code est sur l'hôte).
- `ClaudeError` et `ApiError` n'existent que pour leanharness : le journal de termorcharness v0.2.4 n'a pas
  d'événement qui distingue une panne d'API, et son adaptateur sort toujours en 0. Une panne côté termorcharness
  reste donc un échec jugé, alors que côté leanharness elle exclut la tâche : un biais en faveur de leanharness,
  visible dans la liste des tâches exclues du rapport.
- Cache : `CACHE=on` seulement ; le cache de Claude Code sous termorcharness ne se règle pas depuis ce banc.
- Outils de l'image : termorcharness installe Node.js et Claude Code dans le conteneur ; leanharness n'y exige que
  `bash`, `timeout` et `realpath` (l'essai échoue à l'installation sinon).
- Une commande arrêtée par son timeout dans le conteneur (`timeout -s KILL`) tue le `bash` de la commande ; ses
  processus en arrière-plan restent jusqu'à la fin du conteneur.
