# harness · état face au schéma (30 oct 2026, macOS seulement)

> Archive datée, gardée telle quelle : elle décrit le harness à cette date, pas aujourd’hui. État actuel : « Architecture du dépôt » dans [`AGENTS.md`](../../../AGENTS.md).

Référence : [`docs/schema-escape-v2.png`](../schema-escape-v2.png). **Fait** = codé et testé ; **partiel** = une
partie du bloc ; **absent** = rien encore. Les éléments marqués « proposé » sur le schéma ne sont pas comptés : ils
attendent une validation avant d'être codés. Linux (Landlock, seccomp, cgroup v2) est hors de ce bilan.

## Harness (escape-core)

| Bloc | État | Ce qui existe | Ce qui manque |
| --- | --- | --- | --- |
| 2 · Pilotage des agents et des tours | partiel | boucle par tâche, interruption, 64 appels d'outil par tour au plus, `turn.failed` | file des tâches (slots), reprise, détection de boucle ; P1 budgets jetons et $ par tâche, plafond global d'agents |
| 3 · Couche moteurs | partiel | Claude Code (stream-json) et Codex app-server (SIWC) pilotés ; P0 versions épinglées, binaire versionné, mises à jour coupées ; P0 contrats hors ligne (protocole, outils, `system/init`) | modèle du schéma pour Claude (outils de Claude Code + acceptEdits, chaque `canUseTool` en carte) : aujourd'hui `run_code` seul ; contrats sur transcripts par version ; moteur API natif (plus tard) |
| 5 · Permissions | partiel | politique allow/ask/deny, cartes, refus vers le moteur, chemins protégés ; approbation groupée par tour ou par tâche (en mémoire, jamais sur un chemin protégé, vérifiée par `journal check`) | `canUseTool` → carte, politique des réglages Claude (11 règles), confiance par dépôt, porte humaine avant merge ; P1 contexte contaminé, règles mémorisées entre tâches |
| Hôte de plugins | absent | | manifestes, activation, consentement, supervision d'escape-exthost |
| Planificateur cron (MVP) | absent | | |
| IPC par canaux du spawn | partiel | fd 3/4 du kernel, stdio des moteurs | `ipc::Channel` vers l'UI (le trait `EventSink` est prêt) ; P1 backpressure bornée de bout en bout, fuzzing des codecs |
| 8 · Checkpoints et worktrees | fait | worktree détaché, checkpoint par tour, hooks du dépôt coupés ; écritures `openat` + `O_NOFOLLOW` (équivalent macOS de `RESOLVE_BENEATH`) | |
| 6 · Supervision de la sandbox | fait (macOS) | Seatbelt `deny default` ; groupe de processus tué si le harness meurt (kill -9 testé) ; P0 DNS, UDP, sockets Unix et `SSH_AUTH_SOCK` bloqués (testés) | trait Sandbox (proposé) ; une cellule qui fait `setsid` sort du groupe (pas de PDEATHSIG ni de cgroup sur macOS) |
| 9 · Journal SQLite WAL | partiel | écrit avant publication, FTS5, aucun rejeu automatique, P1 secrets expurgés et fichiers 0600 ; analyse de santé (`journal check`) ; transcription JSONL par tâche, projetée au fil de l'eau, refaite depuis le journal et comparée par `journal check` ; refus d'outil journalisés avec leur motif (`tool.denied`) | autres projections persistées (état des tâches pour l'UI), blobs par hash ; P1 sauvegarde avant migration (`VACUUM INTO`) |
| Proxy de clés + courtier SIWC | absent | les abonnements passent par les CLI officielles, qui gardent leurs jetons | proxy loopback avec jeton factice, clés Console et Platform |

## Kernel (escape-kernel)

| Bloc | État | Ce qui existe | Ce qui manque |
| --- | --- | --- | --- |
| 7 · Un process par tâche, sous sandbox | fait | lancé et supervisé par le harness, écriture limitée au worktree et au scratch | pool chaud |
| `run(code)`, état persistant | fait | variables, imports, DataFrames gardés entre appels et tours | |
| Protocole fd 3/4 | fait | `Init Exec Interrupt HostCall/HostReply Output Result` | |
| Fichiers et outils sous contrôle du harness | partiel | écritures par `escape.write_file` (HostCall, politique, journal) ; recherche par `escape.grep` (HostCall en lecture seule, résumé journalisé, flags `search.grep` et `search.index`) ; `kernel.files` après chaque cellule : tout fichier modifié est journalisé, même par `open()` ou un sous-processus ; chaînes d'outils déclarées (`--toolchain`) lisibles et dans le PATH | une écriture directe est tracée après coup, pas soumise à la politique avant (risque n° 3, réduit) ; réseau et MCP par HostCall |
| Durcissement | partiel | P0 même suite d'évasion (cas `frontiere` + tests) | P1 codec fd 3/4 fuzzé ; harnais de pannes complet (EOF en pleine trame) |

## Autres processus enfants (escape-sandbox, même profil par enfant)

| Processus | État | Notes |
| --- | --- | --- |
| Claude Code | partiel | sous Seatbelt derrière le flag `engine.sandbox` (beta) : compte lu, session ouverte ; tour réel avec modèle non mesuré |
| Codex app-server | partiel | sous Seatbelt derrière le même flag : compte, quotas et catalogue lus ; tour réel (dont `codex-code-mode-host`) non mesuré |
| Serveurs MCP et LSP | absent | relance 5 fois puis désactivation |
| Extensions de palier 4 | absent | |

## Autour

| Bloc | État | Notes |
| --- | --- | --- |
| UI Tauri 2 | absent ici | `console/` a l'interface et son propre `escape-core` (persistance) ; le harness n'y est pas branché |
| Fournisseurs | partiel | Anthropic et ChatGPT par abonnement ; clés Console et Platform (proxy), OpenRouter, modèles locaux absents |
| Stockage local | fait | SQLite WAL, worktrees ; secrets dans le trousseau, tenus par les CLI officielles |
| API locale des journaux (écart validé le 30/10/2026) | fait | lecture seule sur socket Unix 0600 (`escape-api`, `api serve`) : tâches, événements, transcriptions, analyse, recherche, suivi par long poll ; journal en `query_only`, autre uid refusé, pas de TCP ni de CORS | le schéma dit « aucun socket en écoute » : l'écart reste à reporter sur l'image ; les hooks à la Cursor iront dans l'hôte de plugins |
| Recherche dans le code (écart validé le 30/10/2026) | fait, derrière flags | `escape-search` : parcours des fichiers que git voit (`search.grep`, beta) ; index de trigrammes du commit de base, partagé entre tâches, plus les fichiers modifiés par FSEvents avec barrière ou par git (`search.index`, experimental). Réponses identiques au parcours sur le noyau Linux, 12 à 40 ms contre 0,5 à 1,5 s | n-grammes clairsemés, index des définitions (tree-sitter), débordement sur disque au-delà de 2 Gio de texte, filtres git (LFS, fins de ligne) ; à reporter sur l'image du schéma |
| Qualité, observabilité | partiel | moteurs simulés (équivalent des cassettes), contrats, `journal check`, transcriptions, API locale, feature flags ; manquent la CI macOS, le modèle de menace écrit, les budgets de perf, le fuzzing, les tests par propriétés, OpenTelemetry local, le rejeu d'une session. Les CLI officielles émettent leur propre télémétrie (`cc-plugin-telemetry`, analytics de Codex) : « zéro télémétrie sortante » n'est pas tenu. |

## Vérifier avec les abonnements

Dans le nouveau dossier de données, il faut d'abord se reconnecter : les jetons de l'ancien dossier sont rangés sous
une clé dérivée de son chemin.

```bash
cd harness
cargo test --workspace                              # 124 tests, sans quota
cargo run -q -- login && cargo run -q -- login --engine claude
cargo run -q -- status --flag engine.sandbox       # comptes lus depuis le profil des moteurs
cargo run -q -- usecase all --yes                   # ChatGPT, moteurs non sandboxés (référence)
cargo run -q -- usecase all --yes --engine escape-claude
cargo run -q -- usecase all --yes --flag engine.sandbox                         # même chose, moteurs sandboxés
cargo run -q -- usecase all --yes --engine escape-claude --flag engine.sandbox
cargo run -q -- journal check --since 24h           # 0 erreur attendue ; les refus du fournisseur sont des avertissements
cargo run -q -- journal transcript <tâche>          # relire un tour comme une conversation
cargo run -q -- api serve & cargo run -q -- api follow   # suivre un bench depuis un autre terminal
```

Si un tour sandboxé échoue, `/usr/bin/log show --last 5m --style compact --predicate 'eventMessage CONTAINS "deny("'` donne
le refus Seatbelt à ajouter (ou à garder) dans `Services::Engine`.
