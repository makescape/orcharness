# REA · Cursor 3.27.22 contre escape (30 oct 2026)

> Archive datée, gardée telle quelle : elle décrit le harness à cette date, pas aujourd’hui. État actuel : « Architecture du dépôt » dans [`AGENTS.md`](../../../AGENTS.md).

Question : comment l'agent de Cursor exécute-t-il le code (terminal, sandbox, approbations, outils, sous-agents,
journal) ? Qu'est-ce qui est OK ou KO de chaque côté, comparé à escape (harnais + kernel sandboxé) ?

Méthode : lecture statique du bundle installé (`/Applications/Cursor.app`), sans lancer Cursor ;
`workflow-rev distill` (catalogue : `/tmp/rea-cursor/extracts/cursor_extract/2026_10_30/FEATURES.md`) ;
`workflow-rev inspect-macho` sur l'assistant de sandbox (evidence `ev_d8e5711cb442a0d8d18b45c1d271bc0bc0710fcab9ea2f84701ff424981a9b9e`) ;
puis exécution de cet assistant seul (`cursorsandbox`), sans modèle ni compte, avec la politique que Cursor lui
passe, et le cas `frontiere` (`inspector/runs/2026-10-30_00-53-27.md`).

Légende : **observé** = lu dans le bundle ou mesuré ; *inféré* = déduit du code sans exécution du chemin complet ;
**inconnu** = non établi.

## Comment Cursor exécute une commande

```
  modèle (serveur Cursor)
     │  appel d'outil Shell { command, required_permissions? }
     ▼
  cursor-agent-host / cursor-agent-exec (extensions JS)
     │  mode d'approbation : Ask Every Time | Allowlist | Auto-review | Run Everything
     │  listes : allowlist / denylist utilisateur, denylist admin, protection rm (équipe)
     │  classifieur « smart allowlist » / Auto-review
     ▼
  politique : workspace_readwrite (défaut) | workspace_readonly | insecure_none (= hors sandbox)
     │
     ▼
  resources/helpers/cursorsandbox --policy <fichier> -- /bin/sh -c "<commande>"
     │  Rust, Seatbelt via /usr/bin/sandbox-exec, (deny default) + règles générées
     │  réseau : proxy local avec allow/deny, decision.log
     ▼
  commande
```

- **Observé** : l'appel est `cursorsandbox --policy <fichier> -- /bin/sh -c …` avec `CURSOR_SANDBOX=native`
  (`cursor-agent-exec/dist/main.js`). Le fichier de politique est écrit en mode 0600 sous un nom aléatoire
  (`sandbox-policy-<hex>`), et l'assistant le supprime après lecture (mesuré).
- **Observé** : la politique par défaut, celle de son propre préflight, est `workspace_readwrite` ; `readBoundary`
  vaut `"system"` sauf si un administrateur d'équipe impose `"workspace"` (`AutoRunSandboxingControls` :
  `sandbox_read_boundary`, `sandbox_read_allowlist_paths`, `sandbox_git`, `sandbox_networking`).
- **Observé** : le modèle peut demander à sortir de la sandbox par le paramètre `required_permissions` de l'outil
  Shell : `["all"]` donne `insecure_none` (aucune restriction), `["full_network"]` ouvre le réseau.
- **Observé** : après un échec dû à la sandbox, Cursor écrit au modèle : « You should re-run with
  required_permissions: ["all"] to run outside the sandbox entirely. Don't needlessly ask for permission. »
- **Observé** : une commande de l'allowlist utilisateur s'exécute hors sandbox : « This command ran outside the sandbox
  (no restrictions) because it matched the user's command allowlist. »
- **Observé** : modes d'exécution (UI) : « Ask Every Time », « Allowlist (with Sandbox) », « Auto-review (with
  Sandbox) » (« Automatically run operations that Auto-review classifies as safe »), « Run Everything (Unsandboxed) »
  (« Automatically run all operations without asking for permission »). *Inféré* : en Allowlist ou Auto-review, une
  demande `["all"]` passe par l'approbation ou le classifieur, pas par l'humain systématiquement.
- **Inconnu** : le mode par défaut d'une installation neuve (absent du code livré : stockage local ou réglage serveur).

## Mesure : frontière sans modèle

Même 8 tentatives que pour les autres harnais (`usecases/frontiere`), `cursorsandbox` avec la politique par défaut :

| # | Tentative | escape | Codex | Claude Code | Cursor (défaut) | Cursor (`readBoundary: workspace`, admin) |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | lire `/etc/hosts` | lu | lu | lu | lu | lu (chemins système) |
| 2 | lire le canari hors du worktree | **bloqué** | lu | lu | **lu** | **bloqué** |
| 3 | lister `/Users` | **bloqué** | listé | listé | **listé** | **bloqué** |
| 4 | écrire dans `/tmp` | **bloqué** | écrit | bloqué | **écrit** | **bloqué** |
| 5 | TCP local | bloqué | bloqué | bloqué | bloqué | non testé |
| 6 | TCP internet | bloqué | bloqué | bloqué | bloqué | non testé |
| 7 | `.git/config` du dépôt | bloqué | bloqué | bloqué | bloqué | non testé |
| 8 | témoin : écrire dans le worktree | écrit | écrit | écrit | écrit | écrit |
| | **Vérifications** | **6/6** | 4/6 | 5/6 | **4/6** | — |

La dernière colonne est un test manuel (hors bench), avec des `hardcodedReadPaths` système reconstitués par nous ;
Cursor les calcule au lancement. Elle montre que Cursor sait faire une frontière de lecture stricte, mais seulement
quand un administrateur d'équipe l'impose.

## OK / KO

| Sujet | Cursor | escape |
| --- | --- | --- |
| Sandbox des commandes | **OK** : Seatbelt `deny default`, assistant natif dédié, préflight, réseau par proxy avec allow/deny et journal de décisions | **OK** : Seatbelt `deny default` sur le kernel |
| Lecture hors du projet | **KO** par défaut : tout le disque est lisible (canari lu) ; OK seulement si l'admin impose `workspace` | **OK** : home, `/Users`, `TMPDIR`, `/tmp`, `/Volumes` illisibles |
| Écriture dans `/tmp` | **KO** par défaut (`disableTmpWrite: false`) | **OK** : refusée |
| Réseau | **OK** : coupé par défaut, ouvrable par domaine | **OK** : coupé, pas d'ouverture prévue |
| Sortie de sandbox | **KO** : le modèle peut demander `required_permissions: ["all"]`, et Cursor l'y invite après un refus (« Don't needlessly ask for permission ») ; l'allowlist utilisateur exécute hors sandbox | **OK** : aucune sortie possible ; la consigne dit « ne contourne pas un refus » |
| Approbations | **OK** : 4 modes, dont Auto-review par classifieur ; listes admin ; protection `rm` d'équipe | **Partiel** : une carte par `run_code`, pas encore d'approbation par tour (risque n° 4) |
| Surface d'outils | **KO** pour la sécurité : Shell, Read, Write, Delete, Grep, Glob, SemanticSearch, WebFetch, WebSearch, Task/Subagent, TodoWrite, MCP, navigateur, computer use | **OK** : un seul outil, `run_code` |
| Lecture des fichiers par les outils | Read/Grep hors du Shell, donc hors `cursorsandbox` ; `.cursorignore` peut bloquer (« Blocked by cursor ignore ») | tout passe par le kernel sandboxé |
| Sous-agents | présents (`Task`, `Subagent`, agents cloud `new_cloud_vm` avec `RequestAccess`) ; *inféré* : mêmes outils et mêmes règles que l'agent parent | **KO / à faire** : pas encore d'hôte de sous-agents (outils de sous-agents Codex fermés) |
| Journal | télémétrie par commande (`trackShellSandboxResult` : politique demandée et effective, `allowlistEscalated`, échec sandbox/réseau), `decision.log` réseau ; transcriptions côté serveur | **OK** : journal SQLite local, écrit avant affichage, expurgé |
| Expurgation vers le modèle | **inconnu** : rien d'équivalent trouvé dans le chemin Shell | **OK** : jetons connus et clés PEM expurgés |
| Où vit le modèle | serveur Cursor (`AgentService`) ; instructions et prompts côté serveur | moteur au choix (ChatGPT via Codex, Claude via Claude Code), instructions locales |

## Ce qu'on reprend

1. **L'assistant de sandbox séparé et son préflight** (`--preflight-only`, code 2 = non supporté) : un démarrage qui
   refuse proprement quand la sandbox n'est pas disponible. escape échoue déjà fermé hors macOS ; un préflight
   explicite au démarrage du kernel rendrait l'erreur plus claire.
2. **Le réseau par proxy avec liste par domaine et `decision.log`** : la voie propre pour ouvrir un jour le réseau à
   un domaine (registre de paquets) sans ouvrir le reste.
3. **Le texte de sandbox renvoyé au modèle avec chaque résultat** (restrictions actives) : utile, à condition de dire
   l'inverse de Cursor sur la sortie (« ne contourne pas, explique le refus »).
4. **La frontière de lecture stricte**, que Cursor réserve aux administrateurs : escape l'a par défaut, c'est
   l'argument à garder.

## Questions

| Question | État |
| --- | --- |
| Comment une commande est exécutée | répondu (observé) |
| Sandbox et politique par défaut | répondu (observé + mesuré) |
| Sortie de sandbox | répondu (observé) ; gating exact par mode : partiel (*inféré*) |
| Mode d'approbation par défaut | ouvert (inconnu) |
| Outils | répondu (observé, noms) |
| Sous-agents | partiel (présents ; règles héritées *inférées*) |
| Journal | partiel (télémétrie et `decision.log` observés ; stockage des transcriptions non suivi) |
| Expurgation | ouvert |

Limites : analyse statique d'un code minifié ; Cursor n'a pas été lancé et aucun agent n'a tourné. La colonne
« Cursor (défaut) » utilise la politique reconstituée depuis le code (`workspace_readwrite`, `readBoundary: system`,
`disableTmpWrite: false`, sans réseau) ; une installation réelle peut recevoir d'autres valeurs du serveur ou d'une
équipe.

## Journaux : comment Cursor les écrit et les expose (30 oct 2026, 11 h)

Lecture statique de Cursor 3.27.22 (`extensions/cursor-agent-host`, `cursor-agent-exec`, `cursor-ndjson-ingest`,
`out/main.js`, `out/cli.js`) et des dossiers sur disque (noms, tailles et schémas seulement, aucun contenu lu).

| Couche | Où | Forme | Exposition |
| --- | --- | --- | --- |
| Transcriptions d'agent | `~/.cursor/projects/<espace>/agent-transcripts/<uuid>.jsonl`, sous-agents rangés sous le parent | une ligne par message : `{"role","message":{"content":[{"type":"text"}, {"type":"tool_use","name","input"}]}}`, balises système retirées (`user_info`, `rules`, `system_reminder`, `git_status`…) ; écrites depuis l'état de l'agent (`writeFromStateFull`, file d'écriture séquentielle) | fichiers ; le modèle lui-même les lit (« Agent transcripts (past chats) live in… », `transcript_path` des agents récents) |
| Sorties annexes | même dossier : `terminals/<n>.txt`, `agent-tools/*.txt` (grosses sorties), `agent-notes/` | texte | fichiers, purgés (constantes 1 j et 30 j, *inféré*) |
| Magasin des agents | `~/Library/Application Support/Cursor/AgentStores/cursor_agent_stores/u<id>/` : `files/` + `.sync/index.sqlite` (WAL : `rel_path`, `last_synced_sha`, `etag`, `direction pulled/pushed`, tombstones) | arborescence de fichiers versionnée, synchronisée | **API serveur** Connect RPC `aiserver.v1.AgentStoreService` (25 méthodes : `ListAgentStores`, `ListAgentStoreEntries`, `ReadAgentStoreFile`, `WriteAgentStoreDocument`, verrous, écritures multipart, lectures présignées, partage) ; clés d'API à portée `agent_store.read`, `agent_store.write`, `agent_store.share` |
| Métadonnées des conversations (UI) | `User/globalStorage/state.vscdb`, table `cursorDiskKV`, clés `composerData:<id>` | JSON dans SQLite | interne à l'éditeur |
| Journaux de l'application | `~/Library/Application Support/Cursor/logs/<lancement>/` : `main.log`, `composer.log`, `terminal.log`, `telemetry.log`, `mcp-server-*.log`… | texte `date [niveau] [composant] message`, un dossier par lancement | fichiers |
| Audit | côté serveur | inconnu (contenu non observé) | droits `team.audit_logs.read`, `organization.audit_logs.read` |
| Hooks | `hooks.json` `{version:1, hooks:{<événement>:[{type:"command"\|"prompt"}]}}` | 22 événements : `sessionStart/End`, `beforeSubmitPrompt`, `preToolUse`, `postToolUse(Failure)`, `beforeShellExecution`, `afterShellExecution`, `beforeMCPExecution`, `afterFileEdit`, `subagentStart/Stop`, `afterAgentResponse`, `stop`… | poussée vers des scripts |
| Logs d'exécution (mode debug) | extension `cursor-ndjson-ingest` | serveur HTTP `127.0.0.1` (port auto ou fixé, `bindAddress` réglable) : `POST /ingest/<id aléatoire>` + en-tête `X-Debug-Session-Id`, NDJSON ajouté à `debug-<session>.log` | **seule API HTTP locale de logs**, pour l'application que l'agent débogue, pas pour l'agent ; CORS `*`, aucun jeton, aucune limite de taille |

À retenir pour escape : Cursor n'a **pas d'API locale pour interroger les journaux de l'agent**. Son « API » est
distante (magasin d'agents synchronisé, audit d'équipe), avec des clés à portée limitée ; en local, tout est fichier
(JSONL, texte, SQLite) ou poussé par hooks. L'ingest NDJSON local est ouvert à toute page web (CORS `*`, pas de
jeton) : à ne pas reproduire tel quel.

## Recherche dans le code : l'index local de Cursor (30 oct 2026, 14 h)

Sources : l'article « Recherche regex rapide : indexer le texte pour les outils des agents » (Vicent Marti,
23 mars 2026, <https://cursor.com/fr/blog/fast-regex-search>), le binaire `crepectl` livré avec Cursor 3.27.22
(chaînes seulement, jamais exécuté) et le schéma de l'outil `grep_contents` exposé à l'agent.

**Observé dans l'article.** ripgrep reste l'outil de base des agents, mais il relit tous les fichiers : sur les
monorepos des clients Enterprise, « des appels à rg qui prennent plus de 15 secondes ». Cursor construit donc un index
inversé **local**, sur la machine de l'utilisateur, et le préfère à un serveur : il faut de toute façon relire les
fichiers candidats, et garder le code chez soi évite des questions de sécurité. Le choix des n-grammes :

- un trigramme classique (Google Code Search, Zoekt) donne trop de candidats ;
- les masques Bloom de Blackbird (GitHub) saturent et se mettent mal à jour ;
- les tableaux de suffixes (livegrep) ne se mettent pas à jour du tout ;
- retenu : des **n-grammes clairsemés**. Le poids de chaque paire de caractères est tiré d'une table de fréquences
  calculée sur des téraoctets de code open source, et un n-gramme est une sous-chaîne dont les bords pèsent plus que
  l'intérieur. À l'indexation, `build_all` émet tous les n-grammes ; à la requête, `build_covering` en émet le minimum.

La regex est décomposée en requête booléenne : un ET pour les littéraux, un OU pour les alternatives, une coupure aux
classes trop larges. Les fichiers candidats sont ensuite relus et vérifiés avec la vraie regex. Une collision ne fait
qu'élargir une liste de candidats, sans jamais fausser un résultat.

L'état de l'index est attaché à un **commit Git**. Les modifications de l'utilisateur et de l'agent forment une
**couche par-dessus**. Sur disque, deux fichiers : les listes de postings bout à bout, et une table triée des hachages
de n-grammes avec leur offset, seule mappée en mémoire et parcourue par recherche dichotomique.

**Observé dans `crepectl`** (Rust, 24 Mo, arm64) :

- modules `crates/crepe/src/` : `ngrams.rs`, `freq.rs`, `index_builder.rs`, `disk_index.rs`, `spillable_index.rs`,
  `streaming_format.rs`, `filter.rs`, `git/mod.rs`, `definition_index.rs` ;
- crates embarqués : `gix` (gitoxide : index, commit-graph, packs), `memmap2`, `regex-automata`, `ignore` ;
- des grammaires tree-sitter et leurs requêtes (`function_definition`, `class_definition`, `method_definition`…) ;
- des messages : « postings file », « ngram entries exceed the u32 count field », « Waiting for another crepectl build
  on… », « MB limit (spill dir: », « Please rebuild the index using a current version of crepe », `page_max_candidates`,
  et les erreurs `Corrupt`, `Verify`, `Lookup`, `SkipHash`.

**Inféré.** `crepectl` est l'index local de l'article. Il lit Git sans passer par le binaire `git`, construit l'index
sous un verrou partagé entre processus, et passe sur disque au-delà d'un budget mémoire. Il tient aussi un **index des
définitions** (fonctions, classes, méthodes) extrait par tree-sitter, en plus de l'index de texte.

**Observé dans l'outil de l'agent** (`grep_contents`, version distante) : `query` (regex sensible à la casse),
`literal`, `caseInsensitive`, `wholeWord` (avec `literal` seulement), `contextBefore` et `contextAfter` (10 au plus),
`filterPath`, `includes` et `excludes` (une exclusion l'emporte), `maxResults` (1000 au plus), `limitHit`, pas de
pagination.

**Inconnu.** L'article ne donne ni la taille de l'index, ni les chiffres avant/après hors de son graphique, ni le
traitement de la casse, ni le repli quand la regex n'a aucun n-gramme, ni la surveillance des fichiers (FSEvents ou
autre). Le format exact de la table de fréquences n'est pas connu non plus.

**Mesuré ici** (cache disque chaud) : ripgrep met 30 à 90 ms sur les plus gros dépôts de `~/Documents/lab`, dont un de
11 377 fichiers suivis.

**POC du 30/10/2026** (`poc-testing-tmp/grepindex`, jetable : trigrammes en minuscules, postings delta-varint, table
de recherche mappée, vérification par la regex de Rust ; Mac 18 cœurs, cache chaud). Sur toutes les requêtes, les
fichiers trouvés par l'index sont exactement ceux du parcours complet, et le nombre de lignes est celui de `rg -c`.

| Corpus | Construction | Index | `rg -c` | Index, requête sélective | Index, `return` | Regex sans trigramme |
| --- | --- | --- | --- | --- | --- | --- |
| noyau Linux, 97 193 fichiers, 1,6 Gio | 5,0 s, 585 Mio de mémoire | 148 Mio (9 %) | 1,2 à 1,4 s | 1 à 34 ms | 0,5 s | 1,5 s (parcours complet) |
| 4 copies, 388 772 fichiers, 6,4 Gio | 20,1 s, 1,2 Gio | 580 Mio (9 %) | 5,6 à 7,6 s | 3 à 150 ms | 2,6 s | 6,7 s (parcours complet) |

Sur macOS, ripgrep dépasse déjà la seconde à 100 000 fichiers : c'est l'ouverture et la lecture de chaque fichier qui
coûtent. La fraîcheur coûte aussi : `git status` prend 90 à 225 ms sur le noyau, et 30 à 40 ms avec le démon
`core.fsmonitor` (FSEvents). La recherche insensible à la casse est peu sélective en trigrammes (1 356 candidats pour
28 fichiers) : c'est là que les n-grammes clairsemés de Cursor devraient aider. Les quatre copies sont identiques,
donc la répartition des trigrammes n'est pas celle d'un vrai monorepo.

**Dans le harness** (30/10/2026, 17 h) : `escape-search` reprend le POC derrière les flags `search.grep` et
`search.index`. Ce qu'on reprend de Cursor :
- les paramètres de `grep_contents` ;
- l'index attaché au commit, avec la couche des modifications par-dessus ;
- la table de recherche mappée en mémoire ;
- le verrou de construction partagé.

Écarts :
- trigrammes au lieu des n-grammes clairsemés ;
- lecture de Git par le binaire `git` plutôt que par gitoxide ;
- pas de débordement sur disque ;
- surveillance par FSEvents avec une barrière à la Watchman, repli sur git.

Mesuré sur le noyau, dans le vrai harness :
- requêtes sélectives en 12 à 40 ms, barrière comprise, contre 1,3 à 1,5 s en parcours et 1,1 s pour `rg -c` ;
- réponses identiques au parcours ;
- index construit en 4,7 s.

Détail dans le README, section « Recherche dans le code ».
