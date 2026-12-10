# Plan et tâches : PRD 07 rattraper le harness à un outil de Philipp Schmid

PRD : `docs/prd/07-niveau-schmid.md` · base : `feat/prd-07` depuis `main` @ 7f7dac7

## Contexte technique
- Rust édition 2024, `rust-version` 1.88, dépendances `serde_json` et `ureq` seulement (`Cargo.toml`) ;
  fonctionnalité `api` pour le backend direct.
- Outil bash : schéma et description `src/agent.rs:168-193`, exécution `run_tool` `src/agent.rs:357`, journal et
  copies de sortie `Harness::bash` `src/agent.rs:298-355`.
- Processus : `bash::run` / `run_io` `src/bash.rs:58-178` (groupes tués à la fin, `Groups`), sandbox
  `Sandbox::exec` `src/sandbox.rs:492` (docker avec `timeout -s KILL`, `src/sandbox.rs:518`; bwrap par session).
- Backends : MCP `lean` `src/claude.rs:254-287`, contrôle `system/init` `src/claude.rs:699-715`, appel d'outil
  `src/claude.rs:857`, `--allowedTools` `src/claude.rs:80` ; api `src/api.rs:115` (définition), `src/api.rs:344`
  (appel), contexte éditable `src/api.rs:162`.
- Banc : `bench/local/run.py` (bras, `parse_lean` `bench/local/run.py:287`), tâches `bench/local/tasks/tNN-*/`.
- Checks : `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`,
  `cargo clippy --all-targets --features api -- -D warnings`, `cargo test --features api` ; banc :
  `cargo build && python3 -I -B -m unittest discover -s bench/local -t bench/local` et `python3 -I -B -m unittest discover -s bench -t bench`.

## Contrôle des règles (AGENTS.md et CLAUDE.md)
| règle | effet sur ce plan | passe ? |
|---|---|---|
| rester minimal, ajout justifié par le banc | US5 ajoute les tâches et ablations qui jugent US1 et US2 | oui |
| cœur sous ~1 500 lignes (décision 1) | `view_media` dans un nouveau module `src/media.rs` ; le cœur est mesuré (SC-005) | oui |
| un seul outil sans PRD | ce PRD est celui du second outil | oui |
| aucun secret au sandbox | log et copies écrits dans le sandbox, qui ne voit que des jetons (`src/proxy.rs:1-7`) | oui |
| chaque tour journalisé avec ses tokens | inchangé ; champs ajoutés (FR-009, FR-010) | oui |
| fmt, clippy, test avant commit | T090 | oui |
| docs en français, code en anglais | README et ce fichier en français | oui |
| pas de shim (CLAUDE.md) | `--keep-outputs` supprimé, remplacé par `--no-keep-outputs` ; `timeout` remplacé par `async_after` | oui |

## Conception par story

### US1 arrière-plan
La commande est lancée par un enveloppeur shell, dans le sandbox, qui écrit sa sortie dans
`$TMPDIR/lh-bg/<n>.log` (chemin vu du sandbox), attend au plus `async_after` secondes, puis :
- si elle a fini : renvoie la sortie et le code de sortie comme aujourd'hui ;
- sinon : imprime la sortie reçue, puis une ligne marqueur avec pid et chemin du log ; la commande reste dans
  son groupe de processus, tué par `Groups` à la fin de la tâche (backend `none`), avec la session (bwrap) ou
  par un `kill` de groupe à la fin de la tâche (docker), et par le Stop.
- Plafond dur : `timeout -s KILL <max_timeout>` autour de la commande ; le log finit par une ligne qui le dit.
- Log borné à 64 Mio par run (même quota que les copies, `src/agent.rs:321`).
- `--no-background` garde l'arrêt au délai actuel, avec `async_after` lu comme délai.
- Schéma : `command`, `description` obligatoires, `async_after` entier.
- Journal ligne `tool` : `description`, `async_after`, et si passée en arrière-plan `backgrounded: true`, `pid`,
  `log`.

### US2 view_media
- `src/media.rs` : `impl Harness<'_> { pub fn view_media(&mut self, input) }`. Lecture par
  `self.sandbox.exec` (`stat` puis `base64`), donc même vue que bash sur les trois sandbox.
- Type reconnu aux octets (signatures PNG, JPEG, GIF, WebP), dimensions lues dans l'en-tête, limites FR-006.
- Compte comme un appel d'outil (`max_tool_calls`, `totals.tool_calls`).
- claude : `tools/list` liste `view_media` si `cfg.view_media` ; `--allowedTools` et le contrôle
  `system/init` attendent `mcp__lean__bash` et `mcp__lean__view_media` ; résultat MCP
  `{"type":"image","data":..,"mimeType":..}`.
- api : définition d'outil en plus, `tool_result` avec un bloc `image` base64 ; le contexte éditable remplace
  l'image par un texte `[image: <chemin>]` dans `context.json` et garde le bloc dans la requête.
- Journal : `{"role":"tool","tool":"view_media","path","media_type","bytes","width","height"}`.
- FR-010 : la ligne `start` (claude et api) porte `system_bytes` et `tools_bytes`.

### US3 copie complète par défaut
`keep_outputs` vrai par défaut (socle fait), `--no-keep-outputs`. Vérifier le cas claude + `none` cité dans
l'aide (`src/main.rs:33`) : la copie doit être lisible depuis le sandbox, sinon le dire dans le message.

### US4 description
Refus sans `description` dans `run_tool` comme pour `command` (`src/agent.rs:363-366`).

### US5 banc
- `bench/local/run.py` : bras `lean-nomedia` (`--no-view-media`) et `lean-nobg` (`--no-background`) ;
  métriques par bras : tokens par tâche réussie, part de cache lu (lu / (lu + écrit)), commandes par appel bash
  (découpe sur `&&`, `||`, `;`, `|`, fin de ligne, hors heredoc et chaînes), `system_bytes + tools_bytes`.
- Tâches : `t29-media-chart` (valeur lisible seulement sur un PNG), `t30-media-screenshot` (défaut visible sur une
  capture), `t31-long-build` (script de 150 s qui produit un artefact), `t32-long-server` (serveur lent à
  interroger pendant qu'il tourne). Fixtures déterministes, sans réseau.

## Complexité justifiée
Aucune.

## Tâches
Format : `- [ ] TNNN [P] [USn] <verbe> <chemin exact> (check : <commande>)`

### Phase 1 : socle (fait par l'orchestrateur avant les agents)
- [x] T001 Ajouter `background`, `view_media` à `Config` et `pub(crate) sandbox` à `Harness` dans
  `src/agent.rs` (check : `cargo build`)
- [x] T002 Remplacer `--keep-outputs` par `--no-keep-outputs`, ajouter `--no-background` et `--no-view-media`
  dans `src/main.rs` (check : `cargo test`)

### Phase 2 : US1, US3, US4 (agent A, possède `src/agent.rs`, `src/bash.rs`, `src/sandbox.rs`, `src/context.rs`, `src/main.rs`, `README.md`)
- [x] T010 [US4] Rendre `description` obligatoire et journalisée dans `src/agent.rs` (check : test refus sans
  description)
- [x] T011 [US1] Remplacer `timeout` par `async_after` dans le schéma et la description de `src/agent.rs`
  (check : test du schéma)
- [x] T012 [US1] Écrire l'enveloppeur d'arrière-plan et son marqueur pour `none` et `bwrap` dans
  `src/bash.rs` / `src/sandbox.rs` (check : test scénarios 1, 2, 3 d'US1)
- [x] T013 [US1] Porter l'enveloppeur sur `docker:<conteneur>` dans `src/sandbox.rs` (check : test unitaire de
  la commande construite ; run docker réel si un conteneur est disponible, sinon dit non fait)
- [x] T014 [US1] Plafond `--max-timeout` et quota de log dans `src/bash.rs` / `src/agent.rs` (check : test
  scénario 4 avec un plafond de 2 s)
- [x] T015 [US1] Journaliser `backgrounded`, `pid`, `log` dans `src/agent.rs` (check : test sur le journal)
- [x] T016 [US3] Vérifier la copie par défaut sur chaque sandbox dans `src/agent.rs` (check : test sortie de
  100 000 octets)
- [x] T017 Mettre à jour les options et le comportement de bash dans `README.md` (check : `grep` des options)

### Phase 3 : US2 (agent B, possède `src/media.rs` nouveau, `src/claude.rs`, `src/api.rs` ; une ligne `mod media;` dans `src/main.rs`)
- [x] T020 [P] [US2] Écrire `src/media.rs` : lecture via sandbox, type, dimensions, limites, journal (check :
  tests sur PNG, JPEG, GIF, WebP minimaux construits en mémoire, refus taille, dimensions, type)
- [x] T021 [P] [US2] Servir `view_media` dans `src/claude.rs` : `tools/list`, `--allowedTools`, contrôle
  `system/init`, routage par nom, bloc image MCP (check : tests `args()` et `mcp_answer`)
- [x] T022 [P] [US2] Servir `view_media` dans `src/api.rs` : définition, routage, bloc image, contexte éditable
  (check : `cargo test --features api`)
- [x] T023 [P] [US2] Écrire `system_bytes` et `tools_bytes` dans la ligne `start` de `src/claude.rs` et
  `src/api.rs` (check : test sur la ligne `start`)

### Phase 4 : US5 (agent C, possède `bench/local/**`)
- [x] T030 [P] [US5] Ajouter les métriques au rapport dans `bench/local/run.py` (check :
  `python3 -I -B -m unittest discover -s bench/local -t bench/local`)
- [x] T031 [P] [US5] Ajouter les bras `lean-nomedia` et `lean-nobg` dans `bench/local/run.py` (check : test des
  commandes construites)
- [x] T032 [P] [US5] Créer `bench/local/tasks/t29-media-chart` et `t30-media-screenshot` (check : `ref.sh` puis
  `verify.sh` affiche `PASS`, `verify.sh` sans réponse échoue)
- [x] T033 [P] [US5] Créer `bench/local/tasks/t31-long-build` et `t32-long-server` (check : idem)
- [x] T034 [P] [US5] Documenter dans `bench/local/README.md` (check : relecture)

### Phase 5 : finition (orchestrateur)
- [x] T090 Intégrer A, B, C sur `feat/prd-07`, lancer tous les checks du contexte technique (check : sorties
  collées dans le rapport)
- [x] T091 Mesurer `wc -l src/agent.rs src/bash.rs src/context.rs` (SC-005)
- [x] T092 Lancer un run réel court par backend disponible avec une image et une commande longue (check :
  journal)
- [x] T093 Banc complet SC-001 à SC-004 : `python3 bench/local/run.py run --out .work/bench-prd07 ...` (check :
  rapport ; s'il n'est pas lancé, le dire)

## Dépendances et parallélisme
- Phase 1 avant tout. Phases 2, 3 et 4 en parallèle, chacune dans son worktree, sur les fichiers qu'elle possède.
- Contrats partagés : noms d'options (`--no-background`, `--no-view-media`, `--no-keep-outputs`), champs de
  journal (`description`, `backgrounded`, `pid`, `log`, `tool`, `system_bytes`, `tools_bytes`), nom d'outil
  `view_media`. B appelle `crate::agent::tool_description` et `input_schema` sans les modifier.
- Phase 5 après les trois.

## Couverture
| FR / SC | tâches |
|---|---|
| FR-001 | T010, T011 |
| FR-002 | T012, T013 |
| FR-003 | T012, T013, T014 |
| FR-004 | T002, T012 |
| FR-005 | T020, T021, T022 |
| FR-006 | T020 |
| FR-007 | T002, T021, T022 |
| FR-008 | T002, T016 |
| FR-009 | T010, T015, T020 |
| FR-010 | T023 |
| FR-011 | T030 |
| FR-012 | T031, T032, T033 |
| SC-001, SC-002 | T093 |
| SC-003, SC-004 | T031, T032, T033, T093 |
| SC-005 | T091 |
| SC-006 | T090 |

## Phase 6 : convergence (10/12/2026)
Constats après intégration, contre le PRD :
- SC-001 à SC-004 : non lancés (banc complet payant et long). Commande :
  `python3 bench/local/run.py run --out .work/bench-prd07 --arms lean,lean-nomedia,lean-nobg` (voir
  `bench/local/README.md`).
- SC-004 ne départage pas en l'état : sur deux runs réels de t31 (Opus 5.5, effort low), le modèle a demandé
  lui-même `async_after` 300 puis 600 ; la commande de 150 s n'est jamais passée en arrière-plan. Le bras
  `--no-background` aura donc le même résultat tant que le modèle choisit le délai.
- FR-003 : le Stop entre deux appels ne tuait pas les jobs en arrière-plan sur bwrap (session gardée) ; corrigé.

- [x] T100 [US1] Tuer les jobs en arrière-plan au Stop entre deux appels dans `src/claude.rs` (check :
  `cargo test --test claude a_stop_between_two_calls_kills_the_background_jobs`, échoue sans le correctif)
- [x] T101 [US5] Retirer de `bench/local/tasks/t31-long-build/task.md` la durée annoncée du build (check :
  run réel, PASS)
- [x] T102 [US1] Borner `async_after` au défaut quand l'arrière-plan est actif : `max_async_after` calculé dans
  `src/main.rs`, appliqué dans `src/agent.rs` (décision 3 du PRD ; check :
  `cargo test async_after_is_capped` et `cargo test agent::`)

## Résultats du banc (10/12/2026)
Contrat de `.work/compare-big.md` (Opus 5.5, effort medium, cache 5m, 2 passes, ordre alterné), Claude Code
2.1.341, script `.work/run-prd07.sh`, résultats `.work/bench-prd07-*`. La référence de `compare-big.md` date de
Claude Code 2.1.334 : un témoin du même jour rejoue t10 à t23 avec le binaire de `main` d'avant le PRD 07
(7f7dac7, `.work/bench-prd07-control-*`).

| critère | mesure | verdict |
|---|---|---|
| SC-001 | t10 à t23 : 28/28 (témoin 28/28) | atteint |
| SC-002 | 0,1576 $ par run contre 0,1541 $ pour le témoin du même jour, soit +2,3 % (0,124 $ en 2.1.334 : la hausse touche aussi le témoin) | atteint |
| SC-003 | t29 et t30 : 4/4 dans les deux bras ; 0,0201 $ et 9 339 tokens par tâche réussie avec `view_media`, 0,1175 $ et 48 469 sans (le modèle décode le PNG en Python) | atteint |
| SC-004 | t31 et t32 : 4/4 dans les deux bras, aucun délai dépassé ; un passage en arrière-plan avec le PRD 07, et 4 demandes de plus de 120 s sans lui | atteint, mais peu discriminant |
| SC-005 | 1 500 lignes | atteint |
| SC-006 | fmt, clippy et test, avec et sans `api` | atteint |

Constat hors périmètre : dans 24 runs témoins sur 28 (18 sur 28 avec le PRD 07), la première commande finit par
`ls ~/.claude/skills`, absent du sandbox, et l'appel compte comme une erreur (code 2).

## Banc complet (10/12/2026)
Toutes les tâches (t01 à t32), bras `lean`, `lean-nomedia` et `lean-nobg`, un passage, Opus 5.5, effort medium,
cache 5m, Claude Code 2.1.341, résultats `.work/bench-prd07-full`. Les vérificateurs de t24 à t28 ont été rejoués
avec `LH_TERMORCH_DIR` (oublié au lancement, `bench/local/README.md:115`), sans relancer d'agent.

| bras | réussites | coût par run |
|---|---|---|
| `lean` (PRD 07 complet) | 31/32 | 0,0976 $ |
| `lean-nomedia` | 32/32 | 0,1038 $ |
| `lean-nobg` | 32/32 | 0,1032 $ |

Seul échec : t08 dans le bras `lean` ; le modèle a laissé l'ancien nom dans un texte de `render()` et l'a dit dans
sa réponse finale (t08 a réussi 3 fois sur 3 dans les bancs précédents).

