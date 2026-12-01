# Banc de comparaison leanharness / termorcharness (PRD 04)

Joue leanharness et termorcharness sur le même sous-ensemble de Terminal-Bench, avec le même modèle et les
mêmes limites, écrit une ligne JSON par tâche au format commun du PRD 00, puis un rapport Markdown.

| Fichier | Rôle |
| --- | --- |
| [`contract.env`](contract.env) | Contrat commun : corpus, modèle, limite de tours et de temps, cache, commit de termorcharness |
| [`subset.txt`](subset.txt) | Les 63 tâches sans GPU du corpus 4.1.0 de `~/lab/sandbox/codeharness-tbench`, dans l'ordre |
| [`leanharness_agent.py`](leanharness_agent.py) | Adaptateur Harbor de leanharness (même logique que celui de termorcharness) |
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

`N=<tâches en parallèle>` (4 par défaut) et `ONLY="<tâche> <tâche>"` (une partie du sous-ensemble) sont
facultatifs. Les jobs Harbor, journaux et résultats vont dans `.work/bench/` :
`.work/bench/<job>/termorcharness.jsonl`, `leanharness.jsonl` et `rapport.md`. Relancer la même commande
avec le même nom de job reprend après un arrêt : un bras dont le job Harbor existe (`.work/bench/jobs/<job>-<bras>`)
n'est pas rejoué, seulement collecté. Si ce job n'a pas un essai pour chaque tâche (Harbor interrompu), le script
s'arrête en listant les tâches manquantes : supprimer ce dossier et relancer pour rejouer le bras.

Reproductibilité (critère du PRD 04, ±1 tâche) entre deux lancements :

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
(garde 97, erreur d'usage 2, binaire non lançable ; la raison est dans `agent/leanharness.txt`). Un essai coupé par la limite de temps
(`AgentTimeoutError`) garde sa note et reste dans la comparaison. L'adaptateur leanharness ne fait jamais échouer
l'essai sur un code de sortie non nul (limite de tours, erreur d'API) : le vérificateur juge, le journal dit
pourquoi leanharness s'est arrêté (`stop`).

Le rapport compare les tâches jouées par les deux harness sans erreur d'infrastructure : réussite, coût total et
par tâche réussie, médiane et p90 (rang le plus proche) des tours, jetons, coût, durée et erreurs d'outil, puis les
5 tâches au plus gros écart (verdict différent d'abord, puis écart de jetons totaux) avec le chemin de leurs journaux.

## Secrets

La clé n'est passée qu'à l'environnement de l'exec qui lance leanharness ; ce shell fait `exec`, et leanharness se
relance sans la clé : aucun processus du conteneur ne la garde. Si Harbor enveloppait la commande (un `su`, un shell
de connexion) dans un processus qui la garde, le lancement s'arrête avec le code 97 au lieu de l'exposer (essai classé `NoJournal`, hors comparaison). Elle n'est
écrite ni dans un fichier ni sur une ligne de commande, et les journaux de l'essai en sont nettoyés après coup.
`compare.sh` retire de son environnement toute autre variable `CLAUDE*` ou `ANTHROPIC_*` et n'affiche jamais la clé.

## Limites connues

- Effort : leanharness n'envoie pas de paramètre d'effort et termorcharness est lancé sans `--claude-effort` :
  chacun garde la valeur par défaut de son client (API pour l'un, Claude Code pour l'autre), qui peuvent différer.
- Limite de tours : une requête au modèle pour leanharness, un appel d'outil (`--max-tool-calls`) pour termorcharness.
- Cache : `CACHE=on` seulement ; le cache de Claude Code sous termorcharness ne se règle pas depuis ce banc.
- Outils de l'image : termorcharness installe aussi Node.js et Claude Code dans le conteneur, leanharness non.
- Une tâche dont le dossier de travail est `/` n'est pas jouée par leanharness (code 2, classée `NoJournal`) : son journal, dans `/logs/agent`,
  doit rester hors du dossier de travail.
- La garde contre un enveloppeur qui garderait la clé suppose que Harbor lance la commande avec bash
  (`read -d ""`) ; sous un autre `sh`, elle ne bloque rien.
- Non vérifié ici : un vrai `harbor run` (Harbor n'est pas installé sur la machine de développement) ; l'adaptateur
  est testé contre des substituts de Harbor et une tâche simulée.
