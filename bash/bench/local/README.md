# Comparatif local rapide

leanharness (backend `claude`, sandbox bubblewrap, un seul outil `bash`) contre `claude -p` seul
(Claude Code avec ses outils natifs), même modèle, même binaire `claude`, même login OAuth de l'hôte.

- `tasks/tNN-*/` : `task.md` (consigne), `setup.sh <workdir>` (répertoire de départ neuf et déterministe),
  `verify.sh <workdir>` (affiche `PASS` en dernière ligne), `ref.sh <workdir>` (solution de référence,
  sert à valider le vérificateur), `hidden_test.py` éventuel (jamais visible par l'agent).
- `run.py run --out DIR` : joue chaque tâche avec les deux bras (ordre alterné d'une tâche à l'autre),
  écrit `DIR/results.jsonl`, `DIR/runs/<tâche>/<bras>/attempt-*/` (flux brut, journal, verdict, workdir final) et
  `DIR/rapport.md`. Relancer la même commande reprend le même contrat avec les empreintes des fixtures
  et des exécutables. Une tentative invalide peut être remplacée une fois au prochain lancement.
  Le rapport garde son coût et son verdict en plus du résultat du remplacement.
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

## Ablations sur l’API Messages

Le comparatif historique utilise les bras `lean,native` sur Claude Code OAuth. Le bras facultatif `lean-api`
utilise le binaire leanharness compilé avec la fonctionnalité Cargo `api`, l’endpoint `--api-base` (Anthropic
par défaut) et la clé `ANTHROPIC_API_KEY`. Le modèle est choisi avec `--model`. Le plafond par requête est de
8 192 jetons de sortie. `--effort` configure les bras OAuth. Le témoin [FreeHand est collecté dans Harbor](../README.md#témoin-harbor-freehand).

Les cas Stop et reprise du pilote sont affichés comme indisponibles pour le bras direct, dont le protocole local
ne reproduit pas ces deux tours. Le rapport apparie les tâches par transport. Il distingue le coût catalogue,
calculé sur quatre catégories de jetons (entrée non cachée, sortie, cache lu, cache écrit avec son TTL), du montant
remonté par Claude Code. Le coût catalogue repose sur la table commune figée du banc. Un coût inconnu est représenté
par un tiret.

`--arms lean-api --factorial meter,context,cache,prompt` ajoute 16 configurations au total (tous les réglages
désactivés et les 15 combinaisons restantes). On peut ne donner qu’un sous-ensemble des axes. Les axes activent
respectivement `--meter`, `--editable-context`, `--cache-history` et `--no-python-rule`. Le rapport rapproche les
paires qui ne diffèrent que d’un axe. Les lectures de cache mesurent le cache effectivement obtenu. Un
nouveau dossier de résultat ne garantit pas un cache fournisseur froid.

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
`meta.json` donne le budget prévu (`timeout` 2400 s, `max_turns` 100) ; `run.py` le lit pour chaque tâche
(`bench/local/run.py`, boucle de `run_campaign`).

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

## Lot t10 à t23 (cas termorcharness + trois grosses tâches)

`compare_big.py` agrège deux répétitions de `run.py` (bras leanharness et `claude -p`) et une campagne
termorcharness sdk-only (`campaign.json`). Les cas ladder et le workload code-mode sont dans `bench/tc/`
(voir `PROVENANCE.md`). t21 à t23 sont des tâches maison plus longues (`meta.json` : 2400 s, 100 tours).

## Cas du pilote termorcharness (t24 à t28)

Les cinq cas du banc pilote de termorcharness (`tools/bench/pilot/`, campagne du 03/12/2026), importés par
`bench/tc/import.sh` (voir `bench/tc/PROVENANCE.md`) :

- `t24-pilot-multifile` : migration de `ledger` des euros flottants vers des centimes entiers, quatre fichiers et les tests ;
- `t25-pilot-tool-heavy` : audit (`audit.json`) puis migration de 31 appels dans 16 fichiers ;
- `t26-pilot-long-context` : dix règles et deux amendements répartis dans une spécification de 110 Ko ;
- `t27-pilot-stop-continue` : la tâche de `multifile`, Stop au deuxième outil du tour 1, puis le message `continue` ;
- `t28-pilot-resume-restart` : idem, avec redémarrage du processus avant `continue`.

t27 et t28 rejouent le dépôt et l'oracle de t24. `meta.json` donne tous les tours (`turns`), les actions prévues
(`runtimeActions`), le délai par tour du pilote (`timeout` 1200 s) et `max_turns` 100 ; `run.py` le lit.

### Oracle scellé

Les oracles, références et mutants du pilote ne sont dans ce dépôt que chiffrés (`bench/tc/pilot/hidden.enc`, copié tel
quel). `verify.sh` et `ref.sh` appellent `bench/tc/pilotcase.py`, qui descelle seulement la partie utile du cas
(`oracle.py`, ou `reference/` pour le selfcheck) avec le `pilot-vault.ts` de termorcharness, lancé par `bun`
(`bench/tc/pilot_unseal.ts`, aucune cryptographie copiée), dans un dossier privé (0700) hors du workdir. Le
vérifieur juge une copie privée du workdir, n'affiche que le verdict (`PASS`, ou `FAIL:` et l'étiquette publique du
check) et supprime le dossier privé quoi qu'il arrive (exception, SIGTERM, SIGINT, SIGHUP ; un SIGKILL peut laisser un
`/tmp/lhpilot-*`, à supprimer à la main). `verify.txt` et `work.tar.gz` d'un run ne contiennent donc aucun texte caché.

Deux variables :

- `LH_TERMORCH_DIR` (obligatoire) : un checkout termorcharness qui contient `tools/bench/scripts/pilot-vault.ts` ;
- `LH_PILOT_KEY_FILE` (défaut `~/.config/termorcharness-pilot/vault.key`) : le fichier de la clé, passé sur l'entrée
  standard de `bun` seulement, jamais lu par les scripts du banc ni affiché.

Limite : le pilote garde sa clé hors de tout fichier parce que les bras natifs lisent tout le dossier personnel. Ici le
bras `claude -p` peut lire `hidden.enc` et le fichier de clé. `run.py` rend invalide un run dont le flux ou le journal
nomme le matériel caché (mêmes marqueurs que `hiddenMarkers` du pilote, plus `pilotcase.py`, `pilot_unseal` et
`lhpilot-`), mais ne voit pas un agent qui l'atteindrait sans le nommer.

### Stop et redémarrage

Le Stop est celui du pilote (`stopAfterActions` 2), une fois le deuxième outil du tour 1 commencé :

- bras `claude -p` : dès que `run.py` lit le bloc `tool_use` de cet outil dans le flux, il envoie l'interruption de
  Claude Code (`control_request` `interrupt`, ce que fait le Stop d'un utilisateur) ;
- bras leanharness : `run.py` passe `--stop-file <fichier>` (hors du workdir) et relit le journal toutes les 20 ms ;
  à la deuxième ligne `tool_start`, il crée le fichier. leanharness arrête alors la commande bash en cours (bwrap),
  envoie la même interruption, journalise une ligne `stop` (`lag_ms` : délai entre la création du fichier et
  l'interruption) et supprime le fichier.

Le tour 2 (`continue`) reprend la même session. Pour t27, dans le même processus : `claude -p` reçoit un second message
utilisateur, leanharness `--then continue`. Pour t28, le processus est fermé puis relancé sur la session ouverte au
tour 1 : `--session-id <uuid>` puis `--resume <uuid>`, pour les deux bras (leanharness écrit alors un second journal,
`journal-2.jsonl`). La transcription de cette session est celle de Claude Code, dans son propre dossier
(`~/.claude/projects/`) ; leanharness ne garde aucune mémoire (PRD 05, décision du 03/12/2026).

Chaque run note `stops_planned`, `stops_fired`, `stop_lag_ms`, `late_stops` et `restarts`. Un Stop tardif (l'outil
compté avait déjà fini : leanharness avait journalisé sa ligne `tool` avant la création du fichier, ou Claude Code a
rendu son résultat sans erreur après l'interruption) est compté à part, jamais comme un échec, comme le `lateStop` du
pilote. Un run dont le Stop ne s'est jamais déclenché est invalide, comme dans le pilote : son tour 2 n'est pas joué, il
compte comme non réussi, et le `run.py run` suivant sur le même dossier le rejoue.

### Commandes

```sh
cargo build --release                                    # le binaire du bras leanharness (target/release)
export LH_TERMORCH_DIR=<checkout termorcharness>
export LH_PILOT_KEY_FILE=~/.config/termorcharness-pilot/vault.key   # la valeur par défaut
bash bench/local/selfcheck.sh                            # sans modèle : départ en échec, référence et mutants
cargo build                                              # target/debug/leanharness, pour test_run.py
python3 -I -B -m unittest discover -s bench/local -t bench/local   # Stop, continue, redémarrage (faux claude)
T=t24-pilot-multifile,t25-pilot-tool-heavy,t26-pilot-long-context,t27-pilot-stop-continue,t28-pilot-resume-restart
for i in 1 2 3; do python3 bench/local/run.py run --out .work/pilot-$i --tasks $T --effort medium --offset $i; done
python3 bench/local/compare_pilot.py "$LH_TERMORCH_DIR/tools/bench/pilot/results/2026-12-03-pilot.json" \
  .work/pilot-1 .work/pilot-2 .work/pilot-3 --md .work/pilot-comparaison.md
```

Trois répétitions comme le pilote (Opus 5.5, effort `medium`) : 3 × (5 runs leanharness + 5 runs `claude -p`), soit
30 runs payants, dont 12 à deux tours (plus un rejeu par run invalide).

## Métriques de Schmid, ablations et tâches image et longues (PRD 07)

### Métriques par bras

Le rapport ajoute, pour chaque transport, un tableau par bras :

- jetons par tâche livrée : entrée non cachée, sortie, cache lu et cache écrit de toutes les tentatives (invalides
  comprises), divisés par le nombre de tâches réussies ;
- part de cache lu : cache lu / (cache lu + cache écrit), sur toutes les tentatives ;
- appels bash et commandes par appel : chaque commande d'un appel `bash` est découpée sur `&&`, `||`, `;`, `|` et
  les fins de ligne (`split_commands` de `run.py`), sans couper les chaînes entre guillemets, les commentaires, les
  `$((...))` ni le corps d'un heredoc. Les lignes `tool` du journal leanharness comptent si elles n'ont pas de clé
  `tool` ou ont `tool: "bash"` (un appel `view_media` ne compte pas) ; pour `claude -p`, ce sont les blocs
  `tool_use` de l'outil `Bash` du flux ;
- préfixe en octets : `system_bytes + tools_bytes` de la première ligne `start` du journal, soit le prompt système et
  les définitions d'outils envoyés au tour 0. Un tiret quand la ligne ne les porte pas (bras `claude -p`, anciens
  runs) ; deux valeurs `min à max` si elles varient d'une tentative à l'autre.

Ces métriques sont relues dans les traces de chaque tentative (`journal*.jsonl`, `stream.jsonl`) au moment du
rapport : `run.py report --out DIR` les donne aussi pour un dossier de résultats antérieur.

### Bras d'ablation

- `lean-nomedia` : le bras `lean` avec `--no-view-media` (le modèle n'a que `bash`) ;
- `lean-nobg` : le bras `lean` avec `--no-background` (une commande est tuée à son délai au lieu de passer en
  arrière-plan).

Ils passent par le même transport OAuth que `lean`, avec le même contrat de campagne, et jouent aussi les cas à deux
tours. Exemple :

```sh
python3 bench/local/run.py run --out .work/prd07-media-1 --arms lean,lean-nomedia \
  --tasks t29-media-chart,t30-media-screenshot --effort medium
python3 bench/local/run.py run --out .work/prd07-long-1 --arms lean,lean-nobg \
  --tasks t31-long-build,t32-long-server --effort medium
```

Le premier bras sélectionné sert de référence aux comparaisons appariées : mettre `lean` en tête.

### Tâches image (t29, t30)

`setup.sh` dessine les PNG avec `pngdraw.py` (bibliothèque standard seule : `zlib` et `struct`, police bitmap 5 x 7).
Le texte n'existe qu'en pixels compressés : `strings` ou `grep` sur le fichier ne le trouvent pas. L'empreinte de
`pngdraw.py` fait partie du contrat de campagne.

- `t29-media-chart` : `chart.png`, histogramme des inscriptions mensuelles ; la réponse (mois de la barre la plus
  haute et valeur imprimée au-dessus) n'est lisible que sur l'image ;
- `t30-media-screenshot` : `mockup.png`, maquette approuvée d'une barre d'outils ; `toolbar.json` a une couleur et un
  libellé qui ne lui correspondent pas, et rien dans les fichiers texte ne dit lesquels.

### Tâches longues (t31, t32)

Chacune exige une commande de plus de 120 s, le délai par défaut d'un appel `bash` :

- `t31-long-build` : `./build.sh` dure environ 150 s et écrit `dist/app.bin`, qui contient des octets tirés au
  moment du build ; la réponse est sa somme de contrôle. Le vérificateur contrôle aussi que le build a duré au moins
  145 s (`dist/build.log`) ;
- `t32-long-server` : `server.py` met environ 130 s à démarrer, puis répond sur un port local libre (affiché et
  écrit dans `server.port`). Le vérificateur exige la bonne réponse et la requête dans `server.log`, le journal
  d'accès du serveur. Le serveur s'arrête seul 15 min après son démarrage s'il a été oublié.

`ref.sh` joue la vraie durée : `selfcheck.sh` prend donc environ cinq minutes de plus.
