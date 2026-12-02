# Comparatif local rapide (sans Harbor, sans Docker)

leanharness (backend `claude`, sandbox bubblewrap, un seul outil `bash`) contre `claude -p` seul
(Claude Code avec ses outils natifs), même modèle, même binaire `claude`, même login OAuth de l'hôte.

- `tasks/tNN-*/` : `task.md` (consigne), `setup.sh <workdir>` (répertoire de départ neuf et déterministe),
  `verify.sh <workdir>` (affiche `PASS` en dernière ligne), `ref.sh <workdir>` (solution de référence,
  sert à valider le vérificateur), `hidden_test.py` éventuel (jamais visible par l'agent).
- `run.py run --out DIR` : joue chaque tâche avec les deux bras (ordre alterné d'une tâche à l'autre),
  écrit `DIR/results.jsonl`, `DIR/runs/<tâche>/<bras>/` (flux brut, journal, verdict, workdir final) et
  `DIR/rapport.md`. Relancer la même commande reprend après une interruption.
- `run.py report --out DIR` : régénère le rapport.

Bras `claude -p` : `claude -p <consigne> --output-format stream-json --verbose --model M --max-turns N
--no-session-persistence --disable-slash-commands --strict-mcp-config --setting-sources= --safe-mode
--permission-mode acceptEdits --allowedTools Bash Read Edit Write Glob Grep NotebookEdit TodoWrite
--disallowedTools WebSearch WebFetch`, lancé dans le workdir temporaire (`/tmp/lhbench-*`), sans
`CLAUDE.md`, MCP ni hooks (login OAuth conservé). Bras leanharness : `leanharness run --model M
--max-turns N --sandbox bwrap`. Aucun jeton n'est lu, affiché ni stocké ; `CLAUDE_CODE_OAUTH_TOKEN` et
`ANTHROPIC_*` sont retirés de l'environnement des deux bras.

Avec `--effort L`, le bras `claude -p` reçoit `CLAUDE_CODE_EFFORT_LEVEL=L` et le bras leanharness
`--effort L` (leanharness ne transmet à `claude` qu'un environnement filtré). TTL du cache : leanharness
écrit en 5 min par défaut (`--cache-ttl 5m`, 5 $/M au lieu de 8 $/M en 1 h), `claude -p` garde le
défaut de l'abonnement (1 h) ; la valeur figure dans la ligne `start` du journal (`cache_ttl`).

## Analyse du coût

`analyze_cost.py RUNDIR [RUNDIR...] [--md OUT.md]` décompose le coût de chaque run par catégorie
(entrée non cachée, sortie, écriture de cache 5 min et 1 h, lecture de cache) et par tour. `RUNDIR` est
un dossier `--out` de `run.py` (il contient `runs/<tâche>/{lean,native}/`). Les prix par catégorie sont
ajustés par moindres carrés sur le coût de chaque run rapporté par Claude Code, puis comparés au tarif
supposé. Exemple : `python3 bench/local/analyze_cost.py .work/bench-local-* --md .work/diag-cout.md`.

Vérifier les vérificateurs sans modèle : pour chaque tâche, `setup.sh` puis `verify.sh` doit échouer,
puis `ref.sh` puis `verify.sh` doit afficher `PASS`.

## Grosses tâches (t21 à t23)

Trois tâches longues (plusieurs fichiers, exploration, nombreux allers-retours avec les tests). Le dépôt de
départ est dans `repo/`, la solution de référence dans `ref/`, les tests cachés dans `hidden/` (jamais copiés
dans le workdir) ; `verify.sh` lance les tests sur une copie privée du workdir et ne le modifie pas.
`meta.json` donne le budget prévu (`timeout` 2400 s, `max_turns` 100) ; `run.py` ne le lit pas encore :
passer `--timeout 2400 --max-turns 100` à la main.

- `t21-big-refactor` : migration du paquet `shopkit` (singleton `CONFIG` remplacé par `Settings` injecté,
  `get_item` renommé `find_item`, journal d'audit, export CSV), spécifiée par la section 2.0 de son README.
- `t22-big-debug` : planificateur `plankit` avec six bugs indépendants ; les tests visibles en révèlent quatre,
  les deux autres (défauts mutables partagés, fins de ligne CRLF) ne sont vérifiés que par les tests cachés.
- `t23-big-spec` : implémentation complète du moteur de requêtes `miniq` à partir de sa spécification
  (README) et d'un squelette.

## Cas du banc termorcharness (t10 à t12) et comparaison

`t10-tc-bug`, `t11-tc-ventes` et `t12-tc-inventory` reprennent les trois cas de
`termorcharness/tools/bench/native-comparison` (mêmes dépôts, mêmes consignes, mêmes oracles ; les deux tours de
`ventes` sont réunis dans une seule consigne). `tc-bench.sh` rejoue leur harnais bun (bras `native` et `sdk-only`)
depuis une copie de travail ; `compare_tc.py` met en regard leurs résultats (`campaign.json`) et ceux de `run.py`
(leanharness avant/après, `claude -p` natif). Les coûts des deux harnais ne sont comparables qu'à cache de prompt
comparable : leur bras natif a un préfixe de prompt différent du nôtre (instructions ajoutées, réglages) et son coût dépend de l'état du cache au moment du run (premier run à froid).

## Lot t10–t23 (cas termorcharness + trois grosses tâches)

`compare_big.py` agrège deux répétitions de `run.py` (bras leanharness et `claude -p`) et une campagne
termorcharness sdk-only (`campaign.json`). Les cas ladder et le workload code-mode sont dans `bench/tc/`
(voir `PROVENANCE.md`). t21–t23 sont des tâches maison plus longues (`meta.json` : 2400 s, 100 tours).
