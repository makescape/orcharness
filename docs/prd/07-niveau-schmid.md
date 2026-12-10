# PRD 07 : rattraper le harness à un outil de Philipp Schmid

## Contexte
Référence : Philipp Schmid (Google DeepMind), « I deleted 90% of my harness (And It Got Better) », AI Engineer
Code Summit, mis en ligne le 07/12/2026 (https://www.youtube.com/watch?v=AnUH-wLTizU). Transcription et texte des
slides : `.work/video-schmid-harness.md` (local, non versionné).

- Son outil (slide 11) : `bash` avec `command`, `description` (obligatoires) et `async_after_ms` (défaut
  120 000). Une commande encore active après 120 s passe en arrière-plan : l'appel rend son pid et le chemin de
  son log, le modèle le lit avec `tail` et l'arrête avec `kill`. La sortie complète est enregistrée en fichier.
- Son seul autre outil est `view_media` : `cat screenshot.png` renvoie du binaire que le modèle ne voit pas.
- Son banc (slide 16, Gemini 4 Argon, plus de 350 tâches, une passe par tâche) :

  | harness | score | tokens / tâche | cache lu | $ / tâche |
  |---|---|---|---|---|
  | bash + view_media | 72,7 % | 3,82M | 89 % | 2,33 |
  | bash seul | 74,9 % | 5,30M | 72 % | 5,33 |
  | 8 outils fichiers | 69,4 % | 5,19M | 76 % | 4,68 |
  | 7 outils fichiers | 72,7 % | 5,01M | 84 % | 3,01 |

- Il suit les commandes enchaînées par appel bash (2,2 à 3,7 pour Gemini 4 Carbon, 1,3 à 1,8 pour Gemini 3.5
  Flash, slide 19) et les tokens par tâche réussie (slide 22). Son préfixe au tour 0 fait 574 tokens (slide 13).

État de leanharness au commit 7f7dac7 :
- Schéma de l'outil : `command` et `timeout` seulement (`src/agent.rs:179-193`) ; défaut 120 s, maximum 600 s
  (`src/main.rs:229-230`).
- Au délai, le groupe de processus est tué (`src/bash.rs:144`, `src/sandbox.rs:518`) et le modèle lit
  « rerun with a larger `timeout` » (`src/agent.rs:387-393`). L'arrière-plan n'existe que si le modèle redirige
  lui-même (`src/agent.rs:172`).
- Sortie gardée : 16 000 octets, tête et queue (`src/main.rs:228`). Copie complète seulement avec
  `--keep-outputs`, inactif par défaut (`src/main.rs:241`, `src/main.rs:256`, `src/agent.rs:320-347`).
- Aucune image. Le serveur MCP `lean` ne liste que `bash` (`src/claude.rs:269-273`) et la session s'arrête si
  `system/init` liste autre chose que `mcp__lean__bash` (`src/claude.rs:711`). Le backend api renvoie un résultat
  texte (`src/api.rs:344`).
- Le sandbox ne contient jamais de secret : il ne voit que des jetons `LEAN_SECRET_<NOM>` que le proxy remplace
  côté hôte (`src/proxy.rs:1-7`).
- Le banc mesure tours, tokens et coût par tâche (`.work/compare-big.md`) ; ni commandes par appel, ni taille du
  préfixe.

## User stories

### US1 : une commande longue passe en arrière-plan (P1)
Le modèle lance un build, un serveur ou des tests longs ; passé un délai, la commande continue et le modèle
reçoit de quoi la suivre, au lieu de la voir tuée et de la relancer.

Pourquoi cette priorité : un run qui relance une commande longue paie deux fois son temps et ses tokens ; c'est
le seul changement qui supprime un échec (délai dépassé) au lieu de le rendre moins cher.
Test indépendant : une tâche dont le script dure 150 s réussit sans que le modèle demande un délai plus grand.

Scénarios d'acceptation :
1. Étant donné `async_after` = 2, quand la commande `sleep 5; echo fin` est lancée, alors l'appel rend avant
   5 s un texte qui contient le pid, le chemin d'un log lisible depuis le sandbox et la consigne de lire ce log
   avec `tail` et d'arrêter avec `kill` ; 5 s plus tard le log contient `fin`.
2. Étant donné une commande qui finit avant `async_after`, quand elle est lancée, alors le résultat est
   identique à celui d'aujourd'hui (sortie, code de sortie).
3. Étant donné une commande en arrière-plan, quand la tâche se termine ou que le Stop est déclenché, alors son
   processus n'existe plus.
4. Étant donné une commande en arrière-plan depuis `--max-timeout` secondes, alors elle est tuée et son log se
   termine par une ligne qui le dit.

### US2 : le modèle voit une image (P2)
Le modèle doit lire une capture, un graphique ou une page rendue en image ; il appelle `view_media` et voit
l'image au lieu de recevoir du binaire.

Pourquoi cette priorité : c'est le seul écart chiffré par Schmid (2,33 $ contre 5,33 $ par tâche), mais il ne
sert qu'aux tâches qui contiennent des images.
Test indépendant : une tâche dont la réponse n'est lisible que sur un PNG réussit avec `view_media`.

Scénarios d'acceptation :
1. Étant donné un PNG valide de 100 Ko dans le workdir, quand le modèle appelle `view_media` avec son chemin,
   alors le résultat est un bloc image sur le backend `claude` comme sur le backend `api`.
2. Étant donné un fichier de plus de 3 750 000 octets, ou de plus de 3 000 px sur son plus grand côté, ou qui
   n'est ni PNG, ni JPEG, ni GIF, ni WebP, alors l'appel est une erreur qui nomme la limite ou le type.
3. Étant donné un chemin hors de la vue du sandbox, alors l'appel est une erreur, comme un `cat` du même chemin.
4. Étant donné `--no-view-media`, alors le modèle ne voit que l'outil `bash` (ablation du banc).

### US3 : la sortie complète reste relisible (P3)
Quand une sortie est coupée, le modèle reçoit le chemin d'une copie complète et y cherche ce qui manque au lieu
de relancer la commande.

Pourquoi cette priorité : la médiane mesurée des sorties est sous 3,2 ko (PRD 06), la coupure est rare.
Test indépendant : une commande qui écrit 100 000 octets rend un texte coupé suivi d'un chemin lisible.

Scénarios d'acceptation :
1. Étant donné les options par défaut, quand une sortie dépasse `--max-output-bytes`, alors le résultat finit
   par le chemin d'une copie complète lisible depuis le sandbox.
2. Étant donné `--no-keep-outputs`, alors aucune copie n'est faite.

### US4 : chaque commande dit ce qu'elle fait (P4)
Chaque appel bash porte une phrase courte, écrite au journal, pour suivre un run sans décoder ses scripts.

Pourquoi cette priorité : utile à la lecture, sans effet mesuré sur la réussite ni le coût.
Test indépendant : un run de bout en bout a une `description` non vide sur chaque ligne `tool` du journal.

Scénarios d'acceptation :
1. Étant donné un appel sans `description`, alors il est refusé avec un message qui la demande, comme un
   `command` absent.
2. Étant donné un appel avec `description`, alors elle figure dans la ligne `tool` (et `tool_start`) du
   journal et n'est jamais passée au shell.

### US5 : le banc mesure ce que Schmid mesure (P5)
Le rapport du banc local donne les métriques de Schmid et les ablations qui justifient US1 et US2.

Pourquoi cette priorité : sans elle, US1 et US2 ne peuvent pas être gardées (AGENTS.md : toute fonctionnalité
est justifiée par le benchmark), mais elle ne change rien pour le modèle.
Test indépendant : `bench/local/run.py report` sur un dossier de résultats existant affiche les nouvelles
colonnes.

Scénarios d'acceptation :
1. Étant donné un dossier de résultats, alors le rapport donne par bras : tokens par tâche réussie, part de
   cache lu, commandes par appel bash, taille du préfixe au tour 0.
2. Étant donné les nouvelles tâches image et longues, alors chacune a `setup.sh`, `verify.sh` et `ref.sh`, et
   `ref.sh` suivi de `verify.sh` affiche `PASS`.
3. Étant donné les bras d'ablation, alors le banc joue bash seul contre bash + `view_media`, et arrêt au délai
   contre arrière-plan, avec le même contrat que `.work/compare-big.md`.

## Cas limites
- Commande en arrière-plan qui écrit sans fin : le log est borné (au plus 64 Mio par run, comme les copies de
  sortie, `src/agent.rs:321`) puis tronqué avec une ligne qui le dit.
- Plusieurs commandes en arrière-plan : chacune a son propre log.
- Backend `docker:<conteneur>` : le log et la copie complète sont dans le conteneur, chemin lisible par le modèle.
- `view_media` sur un lien symbolique qui sort de la vue du sandbox : erreur.
- Contexte éditable du backend api (`--editable-context`, `src/api.rs:229`) : une image dans l'historique reste un
  bloc image, jamais du base64 dans `context.json`.

## Exigences fonctionnelles
- FR-001 : l'outil `bash` DOIT prendre `command` et `description` (obligatoires) et `async_after` (secondes,
  défaut 120, borné entre 1 et ce défaut ; entre 1 et `--max-timeout` avec `--no-background`), à la place de
  `timeout`.
- FR-002 : une commande encore active après `async_after` DOIT continuer en arrière-plan ; l'appel DOIT rendre la
  sortie reçue jusque-là, le pid, le chemin d'un log lisible depuis le sandbox, et la consigne `tail` / `kill`.
- FR-003 : une commande en arrière-plan DOIT être tuée à la fin de la tâche, par le Stop, et après
  `--max-timeout` secondes depuis son lancement.
- FR-004 : `--no-background` DOIT rétablir l'arrêt au délai d'aujourd'hui (ablation).
- FR-005 : un second outil `view_media` DOIT prendre `path` et rendre un bloc image (PNG, JPEG, GIF, WebP) sur les
  backends `claude` et `api`, le fichier étant lu à travers le sandbox.
- FR-006 : `view_media` DOIT refuser plus de 3 750 000 octets, plus de 3 000 px sur le plus grand côté, ou un type
  non reconnu à ses octets, avec un message qui nomme la limite.
- FR-007 : `--no-view-media` DOIT retirer `view_media` (le modèle ne voit que `bash`).
- FR-008 : la copie complète d'une sortie coupée DOIT être faite par défaut ; `--no-keep-outputs` la coupe.
- FR-009 : le journal DOIT porter `description`, et pour une commande en arrière-plan `backgrounded`, `pid` et
  le chemin du log ; pour `view_media`, le chemin, le type et la taille, jamais les octets.
- FR-010 : la ligne `start` du journal DOIT porter la taille en octets du prompt système et des définitions
  d'outils envoyés.
- FR-011 : le rapport du banc local DOIT donner tokens par tâche réussie, part de cache lu, commandes par appel
  bash et taille du préfixe, par bras.
- FR-012 : le banc local DOIT contenir deux tâches image et deux tâches à commande de plus de 120 s, et des bras
  d'ablation pour FR-004 et FR-007.

## Critères de succès
- SC-001 : réussite sur t10 à t23 au moins égale à `.work/compare-big.md` (28/28).
- SC-002 : coût par run sur t10 à t23 au plus 5 % au-dessus de 0,124 $ (`.work/compare-big.md`).
- SC-003 : tâches image : bash + `view_media` réussit plus de tâches que bash seul, ou autant pour moins de tokens.
- SC-004 : tâches longues : zéro run perdu par un délai dépassé avec l'arrière-plan, contre le bras
  `--no-background`.
- SC-005 : `src/agent.rs`, `src/bash.rs` et `src/context.rs` font au plus 1 500 lignes à eux trois.
- SC-006 : `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` (avec et sans
  `--features api`) passent, sans appel à la vraie API.

## Hypothèses
- `async_after` est en secondes, pour garder l'unité de `timeout` et de `--max-timeout`.
- Le log d'arrière-plan est écrit dans le sandbox, qui ne contient aucun secret (`src/proxy.rs:1-7`) : il n'est
  pas masqué par le `Redactor` ; ce qui en revient au modèle par un appel bash l'est, comme toute sortie.
- Les limites d'image reprennent celles de termorcharness (`docs/agents/images.md`, dépôt termorcharness) ;
  leur tenue sur le backend `claude` sera vue au premier run réel.

## Hors périmètre
- Sous-agents par auto-appel (Schmid, slide 12) : il faudrait le binaire et un login Claude dans le sandbox, ce
  qu'interdit la règle des secrets (AGENTS.md).
- Code mode typé et MCP (slide 23) : terrain de termorcharness, pas de ce prototype.
- 400 lignes de tête et de queue au lieu de 16 000 octets : médiane mesurée sous 3,2 ko (PRD 06).

## Décisions (10/12/2026)
1. Budget de lignes : le cœur compté par AGENTS.md est la boucle, l'outil bash et le chargement du contexte
   (`src/agent.rs`, `src/bash.rs`, `src/context.rs`), sans `src/main.rs` (options), `src/sandbox.rs`,
   `src/proxy.rs` ni `src/claude.rs`. Ces trois fichiers font 1 384 lignes au commit 7f7dac7.
2. Une commande en arrière-plan garde `--max-timeout` comme plafond dur depuis son lancement.
3. Le modèle peut demander un `async_after` plus court que le défaut, jamais plus long : sur deux runs réels de
   t31 (Opus 5.5), il demandait 300 puis 600 s dès qu'il voyait un build, et la commande n'allait jamais en
   arrière-plan. Avec `--no-background`, le plafond reste `--max-timeout`.
