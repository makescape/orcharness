# Banc de comparaison leanharness / termorcharness (PRD 04)

Joue leanharness et termorcharness sur le même sous-ensemble de Terminal-Bench, avec le même modèle et les
mêmes limites, écrit une ligne JSON par tâche au format commun du PRD 00, puis un rapport Markdown.

| Fichier | Rôle |
| --- | --- |
| [`contract.env`](contract.env) | Contrat commun : corpus, modèle, limite d'appels d'outil et de temps, cache, commit de termorcharness |
| [`subset.txt`](subset.txt) | Les 63 tâches sans GPU du corpus 4.1.0 de `~/lab/sandbox/codeharness-tbench`, dans l'ordre |
| [`leanharness_agent.py`](leanharness_agent.py) | Adaptateur Harbor de leanharness (même logique que celui de termorcharness) |
| [`key_relay.py`](key_relay.py) | Relais côté hôte : garde la clé Anthropic hors des conteneurs de leanharness |
| [`compare.sh`](compare.sh) | Script unique : les deux bras l'un après l'autre, collecte, rapport |
| [`bench_results.py`](bench_results.py) | Format commun (`collect`), rapport (`report`), reproductibilité à ±1 tâche (`repro`) |
| [`test_bench.py`](test_bench.py) | Tests sans Harbor, sans Docker, sans modèle ni vraie clé |

## Ce qui est réutilisé, sans y écrire

- Le corpus Terminal-Bench 4.1.0 et ses images, préparés par `~/lab/sandbox/codeharness-tbench/run3h.sh prepare`.
- L'adaptateur Harbor de termorcharness (`tbench/termorcharness_agent.py`), extrait par `git archive` du commit
  épinglé dans `contract.env` vers `.work/bench/`, sans toucher au dépôt termorcharness.
- Harbor (`harbor run`), avec les mêmes options communes pour les deux bras.

## Prérequis d'un vrai lancement

1. Harbor installé (`uv tool install harbor`), Docker, et le corpus préparé (voir ci-dessus).
2. Un binaire Linux x86_64 statique de leanharness dans un dossier, par exemple :

   ```sh
   cargo zigbuild --release --target x86_64-unknown-linux-musl
   mkdir -p .work/bin && cp target/x86_64-unknown-linux-musl/release/leanharness .work/bin/
   ```

3. Le binaire `termorcharness` construit au commit `fad3b739` (v0.2.4) avec la feature `tbench`
   (voir l'en-tête de `tbench/termorcharness_agent.py` du dépôt termorcharness), dans un dossier.
4. La version de Claude Code que termorcharness pilote dans chaque conteneur (`CLAUDE_VERSION`).

## Commandes

Vérifier sans rien lancer (aucun appel au modèle, aucun conteneur) :

```sh
bench/compare.sh --dry-run
```

Lancer le vrai benchmark (payant : deux passages complets avec la clé Anthropic) :

```sh
ANTHROPIC_API_KEY=... CLAUDE_VERSION=2.1.330 \
  LEAN_BIN="$PWD/.work/bin" TERMORCH_BIN=/chemin/du/dossier/termorcharness \
  bench/compare.sh lh-$(date +%Y%m%d-%H%M)
```

`N=<tâches en parallèle>` (4 par défaut), `ONLY="<tâche> <tâche>"` (une partie du sous-ensemble) et
`RELAY_PORT` (port du relais de clé, 8787 par défaut) sont facultatifs. Les jobs Harbor, journaux et résultats vont dans `.work/bench/` :
`.work/bench/<job>/termorcharness.jsonl`, `leanharness.jsonl` et `rapport.md`. Relancer la même commande
avec le même nom de job reprend après un arrêt : un bras dont le job Harbor existe (`.work/bench/jobs/<job>-<bras>`)
n'est pas rejoué, seulement collecté. Le premier lancement enregistre le contrat effectif du job
(`.work/bench/<job>/contract.txt` : paramètres de `contract.env`, `SETUP`, `CLAUDE_VERSION`, empreinte SHA-256
des deux binaires, liste des tâches) ; une reprise qui en change un terme (autre `ONLY`, autre binaire, autre
version de Claude Code) est refusée avec la différence, tout comme un job qui a des essais sans contrat ou des
essais hors de la liste des tâches. Si ce job n'a pas un essai pour chaque tâche (Harbor interrompu), le script
s'arrête en listant les tâches manquantes : supprimer ce dossier et relancer pour rejouer le bras.

Reproductibilité (critère du PRD 04, ±1 tâche) entre deux lancements du même harness, comptée sur les tâches
jugées dans les deux (sans erreur d'infrastructure) ; deux harness différents ou aucune tâche commune donnent un échec :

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
`journal` (chemin du journal de l'essai) et `infra_error` (exception Harbor, sinon `null`).

| Champ | leanharness (`agent/leanharness.jsonl`) | termorcharness (`agent/journal.sqlite3`) |
| --- | --- | --- |
| `turns` | lignes `assistant` (requêtes au modèle) | événements `engine.claude.request` |
| jetons | somme des lignes `assistant` | somme de `budget.usage` (`cacheWrite` + `cacheWriteLong` pour l'écriture) |
| `cost_usd` | jetons aux prix de termorcharness (Opus 5.5 : 4 / 0,20 / 5 / 20 $ par million) | dernier `budget.usage` si tarifé |
| `tool_errors` | lignes `tool` avec `is_error` (code non nul ou timeout) | cellules `kernel.result` dont le statut n'est pas `ok` (exception Python) : pas la même mesure, le rapport le dit |
| `duration_s` | `agent_execution` de Harbor | idem |

Erreurs d'infrastructure (`infra_error`) : `AgentSetupTimeoutError`, `EnvironmentStartTimeoutError`,
`NonZeroAgentExitCodeError` (la liste de `codeharness-tbench/bilan.py`), toute autre exception sans note du
vérificateur (panne Docker, job annulé), et `NoJournal` : un essai leanharness sans journal, donc jamais démarré
(garde 97, pas de route vers le relais 96, erreur d'usage 2, binaire non lançable ; la raison est dans `agent/leanharness.txt`). Un essai coupé par la limite de temps
(`AgentTimeoutError`) garde sa note et reste dans la comparaison. L'adaptateur leanharness ne fait jamais échouer
l'essai sur un code de sortie non nul (limite d'appels d'outil, erreur d'API) : le vérificateur juge, le journal dit
pourquoi leanharness s'est arrêté (`stop`).

Le rapport compare les tâches jouées par les deux harness sans erreur d'infrastructure (aucune : il refuse de
s'écrire et `compare.sh` échoue) : réussite, coût total et
par tâche réussie, médiane et p90 (rang le plus proche) des tours, jetons, coût, durée et erreurs d'outil, puis les
5 tâches au plus gros écart (verdict différent d'abord, puis écart de jetons totaux) avec le chemin de leurs journaux.

## Secrets

leanharness : la clé n'entre jamais dans le conteneur, ni dans la ligne de commande `docker compose exec` de
Harbor. `compare.sh` lance `key_relay.py` sur l'hôte avec la clé et un jeton aléatoire tiré pour ce lancement, puis
lance Harbor pour ce bras sans la clé. L'adaptateur ne passe au conteneur que le jeton (dans `ANTHROPIC_API_KEY`) et
`--base-url http://<passerelle du conteneur>:<RELAY_PORT>`. Le relais n'accepte que `POST /v1/messages` avec ce
jeton, y met la vraie clé, ne suit aucune redirection et masque la clé dans les réponses. Il écoute sur toutes les
interfaces de l'hôte (la passerelle de chaque réseau Docker de Harbor) ; sans le jeton, il refuse tout. Le jeton
lui-même suit l'ancien chemin de la clé : environnement d'un seul exec qui fait `exec` vers leanharness, qui se
relance sans lui ; garde 97 si un processus ancêtre le garde ; journaux de l'essai nettoyés après coup.
`compare.sh` retire de son environnement toute autre variable `CLAUDE*` ou `ANTHROPIC_*` et n'affiche jamais la clé
ni le jeton.

termorcharness : **la clé entre dans son conteneur** (limite non corrigée ici). L'adaptateur épinglé
(`fad3b739`) la passe dans l'environnement de l'exec Harbor (donc sur la ligne de commande `docker compose exec`
de l'hôte), le shell qui supervise l'essai et sa copie du journal la gardent, et termorcharness la donne à Claude
Code. Le relais ne peut pas servir : ce commit retire tout `ANTHROPIC_BASE_URL` hérité et n'accepte aucune
passerelle hors de ses constantes. Le corriger demande de modifier termorcharness, donc de changer la référence
mesurée. Pour ce bras, utiliser une clé dédiée au banc, plafonnée en dépense, et la révoquer après la mesure.

## Limites connues

- Effort : leanharness n'envoie pas de paramètre d'effort et termorcharness est lancé sans `--claude-effort` :
  chacun garde la valeur par défaut de son client (API pour l'un, Claude Code pour l'autre), qui peuvent différer.
- Limite d'appels d'outil : le même nombre et la même règle (l'appel au-delà n'est pas exécuté, l'essai s'arrête),
  mais l'unité diffère : une commande bash pour leanharness, une cellule `run_code` pour termorcharness.
- Relais : le conteneur doit joindre l'hôte par sa passerelle par défaut (Docker sous Linux, réseau en pont) et le
  pare-feu de l'hôte doit laisser passer `RELAY_PORT` depuis les réseaux Docker ; une tâche sans réseau ne joint pas
  le relais, comme elle ne joignait pas l'API.
- Cache : `CACHE=on` seulement ; le cache de Claude Code sous termorcharness ne se règle pas depuis ce banc.
- Outils de l'image : termorcharness installe aussi Node.js et Claude Code dans le conteneur, leanharness non.
- Une tâche dont le dossier de travail est `/` n'est pas jouée par leanharness (code 2, classée `NoJournal`) : son journal, dans `/logs/agent`,
  doit rester hors du dossier de travail.
- La garde contre un enveloppeur qui garderait le jeton suppose que Harbor lance la commande avec bash
  (`read -d ""`) ; sous un autre `sh`, elle ne bloque rien.
- Non vérifié ici : un vrai `harbor run` (Harbor n'est pas installé sur la machine de développement) ; l'adaptateur
  est testé contre des substituts de Harbor et une tâche simulée, à travers le vrai relais vers une API simulée.
