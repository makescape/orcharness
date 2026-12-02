# Banc de comparaison leanharness / termorcharness (PRD 04)

Joue leanharness sur un sous-ensemble de Terminal-Bench, collecte un job termorcharness joué sur les mêmes tâches,
avec le même modèle et les mêmes limites, écrit une ligne JSON par tâche au format commun du PRD 00, puis un rapport Markdown.

| Fichier | Rôle |
| --- | --- |
| [`contract.env`](contract.env) | Contrat commun : corpus, modèle, limite d'appels d'outil et de temps, cache, commit de termorcharness |
| [`subset.txt`](subset.txt) | Les 63 tâches sans GPU du corpus 4.1.0 de `~/lab/sandbox/codeharness-tbench`, dans l'ordre |
| [`leanharness_agent.py`](leanharness_agent.py) | Adaptateur Harbor de leanharness (même logique que celui de termorcharness) |
| [`key_relay.py`](key_relay.py) | Relais côté hôte : garde la clé Anthropic hors des conteneurs de leanharness |
| [`compare.sh`](compare.sh) | Script unique : bras leanharness, collecte des deux bras, rapport (le bras termorcharness n'est jamais lancé, voir Secrets) |
| [`bench_results.py`](bench_results.py) | Format commun (`collect`), rapport (`report`), reproductibilité à ±1 tâche (`repro`) |
| [`test_bench.py`](test_bench.py) | Tests sans Harbor, sans Docker, sans modèle ni vraie clé |

## Ce qui est réutilisé, sans y écrire

- Le corpus Terminal-Bench 4.1.0 et ses images, préparés par `~/lab/sandbox/codeharness-tbench/run3h.sh prepare`.
- Harbor (`harbor run`), avec les mêmes options communes pour les deux bras.

## Prérequis d'un vrai lancement

1. Harbor installé (`uv tool install harbor`), Docker, et le corpus préparé (voir ci-dessus).
2. Un binaire Linux x86_64 statique de leanharness dans un dossier, par exemple :

   ```sh
   cargo zigbuild --release --target x86_64-unknown-linux-musl
   mkdir -p .work/bin && cp target/x86_64-unknown-linux-musl/release/leanharness .work/bin/
   ```

3. Un job Harbor du bras termorcharness, joué hors de ce script avec l'adaptateur du commit `fad3b739` (v0.2.4)
   et les paramètres de la commande de référence affichée par `--dry-run`, dans `.work/bench/jobs/<job>-termorcharness`.
4. La version de Claude Code de ce job (`CLAUDE_VERSION`), vérifiée dans chacun de ses essais.

## Commandes

Vérifier sans rien lancer (aucun appel au modèle, aucun conteneur) :

```sh
bench/compare.sh --dry-run
```

Lancer le bras leanharness (payant : un passage complet par le relais de clé), puis le rapport si le job
termorcharness du même nom est déjà dans `.work/bench/jobs/<job>-termorcharness` (sinon le script s'arrête en le
disant, après le bras leanharness) :

```sh
ANTHROPIC_API_KEY=... CLAUDE_VERSION=2.1.330 LEAN_BIN="$PWD/.work/bin" \
  bench/compare.sh lh-$(date +%Y%m%d-%H%M)
```

`N=<tâches en parallèle>` (4 par défaut), `ONLY="<tâche> <tâche>"` (une partie du sous-ensemble) et
`RELAY_PORT` (port du relais de clé, 8787 par défaut) sont facultatifs. Les jobs Harbor, journaux et résultats vont dans `.work/bench/` :
`.work/bench/<job>/termorcharness.jsonl`, `leanharness.jsonl` et `rapport.md`. Relancer la même commande
avec le même nom de job reprend après un arrêt : un bras dont le job Harbor existe (`.work/bench/jobs/<job>-<bras>`)
n'est pas rejoué, seulement collecté. Le premier lancement enregistre le contrat effectif du job
(`.work/bench/<job>/contract.txt` : paramètres de `contract.env`, `SETUP`, `CLAUDE_VERSION`, empreinte SHA-256
du binaire leanharness, liste des tâches) ; une reprise qui en change un terme (autre `ONLY`, autre binaire, autre
version de Claude Code) est refusée avec la différence, tout comme un job leanharness qui a des essais sans contrat
ou un bras qui a des essais hors de la liste des tâches. Le job termorcharness est vérifié essai par essai
(`bench_results.py check`, sur la configuration que Harbor enregistre dans chaque `result.json`) : agent, modèle,
`engine=claude`, `claude_auth=api-key`, `max_tool_calls`, `turn_timeout`, `claude_version`, multiplicateurs de
temps, aucun autre réglage de l'adaptateur (`effort`, `flags`... ; seul `bin_dir` est libre), un seul essai par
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

Tests (construire d'abord le binaire de debug, que la tâche simulée lance) :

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
| `turns` | lignes `assistant` (requêtes au modèle) | événements `engine.claude.request` |
| jetons | somme des lignes `assistant` | somme de `budget.usage` (`cacheWrite` + `cacheWriteLong` pour l'écriture) |
| `cost_usd` | jetons aux prix de termorcharness (Opus 5.5 : 4 / 0,20 / 5 / 20 $ par million) | dernier `budget.usage` si tarifé |
| `tool_errors` | lignes `tool` avec `is_error` (code non nul ou timeout) | cellules `kernel.result` dont le statut n'est pas `ok` (exception Python) : pas la même mesure, le rapport le dit |
| `duration_s` | `agent_execution` de Harbor | idem |

Erreurs d'infrastructure (`infra_error`) : `AgentSetupTimeoutError`, `EnvironmentStartTimeoutError`,
`NonZeroAgentExitCodeError` (la liste de `codeharness-tbench/bilan.py`), toute autre exception sans note du
vérificateur (panne Docker, job annulé), `ApiError` : un essai leanharness arrêté par l'API et non par le modèle
(erreur de connexion, relais injoignable, clé refusée 401/403, modèle inconnu 404, 429 ou 5xx après les reprises ;
un 400, conversation trop longue par exemple, reste un échec du harness), et `NoJournal` : un essai leanharness sans journal, donc jamais démarré
(garde 97, pas de route vers le relais 96, garde ptrace 95, erreur d'usage 2, binaire non lançable ; la raison est dans `agent/leanharness.txt`). Un essai coupé par la limite de temps
(`AgentTimeoutError`) garde sa note et reste dans la comparaison. L'adaptateur leanharness ne fait jamais échouer
l'essai sur un code de sortie non nul (limite d'appels d'outil, erreur d'API) : le vérificateur juge, le journal dit
pourquoi leanharness s'est arrêté (`stop`, repris dans la ligne commune).

Le rapport compare les tâches jouées par les deux harness sans erreur d'infrastructure (aucune : il refuse de
s'écrire et `compare.sh` échoue) : réussite, coût total et
par tâche réussie, médiane et p90 (rang le plus proche) des tours, jetons, coût, durée et erreurs d'outil, puis les
5 tâches au plus gros écart (verdict différent d'abord, puis écart de jetons totaux) avec le chemin de leurs journaux.

## Secrets

leanharness : la clé n'entre jamais dans le conteneur, ni dans la ligne de commande `docker compose exec` de
Harbor. `compare.sh` lance `key_relay.py` sur l'hôte avec la clé et un jeton aléatoire tiré pour ce lancement, puis
lance Harbor pour ce bras sans la clé. L'adaptateur ne passe au conteneur que le jeton (dans `ANTHROPIC_API_KEY`) et
`--base-url http://<passerelle du conteneur>:<RELAY_PORT>`, avec `--allow-plain-http` (seul le jeton circule en
clair sur le pont Docker, jamais la clé). Le relais n'accepte que `POST /v1/messages` avec ce
jeton, y met la vraie clé, ne suit aucune redirection et masque la clé dans les réponses. Il vérifie la route et
le jeton avant de lire le corps (32 Mo au plus) et ferme toute connexion dont la requête n'est pas reçue en entier sous 60 s. Il traite
au plus 64 connexions à la fois : au-delà, une nouvelle connexion est fermée aussitôt, sans thread. Il écoute sur
toutes les interfaces de l'hôte, car Harbor crée un réseau Docker par essai dont la passerelle n'est pas connue
d'avance ; sans le jeton, il refuse tout. Le jeton
lui-même suit l'ancien chemin de la clé : environnement d'un seul exec qui fait `exec` vers leanharness, qui se
relance sans lui ; garde 97 si un processus ancêtre le garde ; journaux de l'essai nettoyés après coup.

Isolation : le conteneur de la tâche. Le profil Docker par défaut refuse les user namespaces de bubblewrap
(vérifié sous `debian:trixie` : « No permissions to create a new namespace », et `/proc` ne se monte pas même
sans seccomp ni AppArmor), donc l'adaptateur lance leanharness avec `--sandbox none` : le bash du modèle est un
enfant de leanharness, dans le conteneur. Le jeton n'est que dans la mémoire de leanharness ; la garde 95 refuse
de démarrer si Yama (`/proc/sys/kernel/yama/ptrace_scope`) est absent ou à 0, valeur qui laisserait cet enfant
lire la mémoire de son parent. Vérifié dans un conteneur `debian:trixie` (root et utilisateur 1000) avec le vrai
binaire, le vrai relais joint par la passerelle et une API simulée : le bash du modèle ne voit le jeton ni dans
son environnement, ni dans celui de leanharness, et `/proc/<leanharness>/mem` lui est refusé.
`compare.sh` retire de son environnement toute autre variable `CLAUDE*` ou `ANTHROPIC_*` et n'affiche jamais la clé
ni le jeton.

termorcharness : **bras bloqué**, `compare.sh` ne le lance jamais. L'adaptateur épinglé (`fad3b739`) passe la
clé dans l'environnement de l'exec Harbor, donc dans le conteneur, et termorcharness la donne à Claude Code : c'est
contraire à la règle « aucun secret dans le sandbox » d'`AGENTS.md`. Le relais ne peut pas servir : ce commit retire
tout `ANTHROPIC_BASE_URL` hérité et n'accepte aucune passerelle hors de ses constantes. Tant que l'adaptateur de
référence ne sait pas passer par un relais qui garde la clé sur l'hôte, `compare.sh` joue le bras leanharness puis
ne fait que collecter un job termorcharness déjà présent en `.work/bench/jobs/<job>-termorcharness` (s'il manque,
il s'arrête en le disant). `--dry-run` affiche la commande de référence de ce bras, sans la lancer.

## Limites connues

- Effort : leanharness n'envoie pas de paramètre d'effort et termorcharness est lancé sans `--claude-effort` :
  chacun garde la valeur par défaut de son client (API pour l'un, Claude Code pour l'autre), qui peuvent différer.
- Limite d'appels d'outil : le même nombre et la même règle (l'appel au-delà n'est pas exécuté, l'essai s'arrête),
  mais l'unité diffère : une commande bash pour leanharness, une cellule `run_code` pour termorcharness. Le
  nombre de requêtes au modèle n'est pas plafonné à l'identique (termorcharness v0.2.4 n'a pas ce plafond) : le
  PRD 00 compte la limite de tours en appels d'outil, et le rapport le rappelle.
- Relais : le conteneur doit joindre l'hôte par sa passerelle par défaut (Docker sous Linux, réseau en pont) et le
  pare-feu de l'hôte doit laisser passer `RELAY_PORT` depuis les réseaux Docker ; une tâche sans réseau ne joint pas
  le relais, comme elle ne joignait pas l'API.
- `ApiError` n'existe que pour leanharness : le journal de termorcharness v0.2.4 n'a pas d'événement qui distingue
  une panne d'API, et son adaptateur sort toujours en 0. Une panne d'API côté termorcharness reste donc un échec
  jugé, alors que côté leanharness elle exclut la tâche : un biais en faveur de leanharness, visible dans la liste
  des tâches exclues du rapport.
- Cache : `CACHE=on` seulement ; le cache de Claude Code sous termorcharness ne se règle pas depuis ce banc.
- Outils de l'image : termorcharness installe aussi Node.js et Claude Code dans le conteneur, leanharness non.
- Une tâche dont le dossier de travail est `/` n'est pas jouée par leanharness (code 2, classée `NoJournal`) : son journal, dans `/logs/agent`,
  doit rester hors du dossier de travail.
- Sans sandbox dans le conteneur, le modèle peut lire et modifier `/logs/agent` (journal de leanharness, déjà
  masqué) : un modèle qui réécrirait son journal fausserait les jetons comptés pour son essai. Un conteneur lancé
  avec la capacité `SYS_PTRACE` contournerait la garde 95 (non vérifié pour les conteneurs de Harbor).
- La garde contre un enveloppeur qui garderait le jeton suppose que Harbor lance la commande avec bash
  (`read -d ""`) ; sous un autre `sh`, elle ne bloque rien.
- Non vérifié ici : un vrai `harbor run` (Harbor n'est pas installé sur la machine de développement) ; l'adaptateur
  est testé contre des substituts de Harbor et une tâche simulée, à travers le vrai relais vers une API simulée.
