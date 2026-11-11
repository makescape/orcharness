# harness · analyse pour la suite (29 oct 2026)

> Archive datée, gardée telle quelle : elle décrit le harness à cette date, pas aujourd’hui. État actuel : « Architecture du dépôt » dans [`AGENTS.md`](../../../AGENTS.md).

## Où en était le POC (29 oct 2026)

| Élément | Preuve | Statut |
| --- | --- | --- |
| Kernel Python persistant sur fd 3/4 | tests de bout en bout : état, erreurs, interruption, délai, plantage, relance | validé |
| Sandbox Seatbelt | tests : réseau, `/tmp`, HOME, TMPDIR d'autres apps, `stat` refusés ; worktree et `git` permis | validé (macOS) |
| Permissions, cartes, refus vers le moteur | tests : refus sans exécution, chemins `.git` / `.env`, liens | validé |
| Journal écrit avant affichage, expurgé | tests : ordre, réouverture, FTS5, 0600, secrets absents | validé |
| Worktree et checkpoint par tour | tests : dépôt de l'utilisateur intact, checkpoints chaînés | validé |
| Connexion ChatGPT via `codex app-server` | login navigateur réussi (compte isolé, offre Pro) ; tests avec un faux app-server | validé |
| Cas d'usage avec ChatGPT | 6 cas réussis avec escape (`RESULTS.md`, `BENCH.md`) ; oracles contrôlés par des moteurs scriptés (`bug`, sondes) | validé |
| Benchmark contre Codex natif | même modèle, mêmes cas : réussite égale sur les tâches, −29 % de jetons, Codex natif échoue sur `sandbox` (`BENCH.md`) | 1 passage par cas |

## Trouvé en route

- **Fuite corrigée** : la première sandbox ne refusait que le HOME. Le kernel lisait donc le TMPDIR de l'utilisateur
  (`/var/folders/…` : 1 733 entrées, dont des captures du presse-papiers), les autres comptes et les volumes montés.
  Tout ce qu'il lit peut partir chez le fournisseur. Ces racines sont maintenant illisibles, contenu et métadonnées
  compris ; seuls les dossiers parents nécessaires au worktree gardent un `stat`.
- **`dynamicTools` est expérimental** dans app-server (`experimentalApi: true`). C'est la seule voie pour que le
  modèle passe par notre kernel plutôt que par le shell de Codex, mais le contrat peut changer d'une version à l'autre.
- **Codex lui-même n'est pas sandboxé par escape.** C'est le binaire officiel qui garde les jetons ; on lui retire ses
  outils, mais il lit encore les `AGENTS.md` du worktree : un dépôt peut donc injecter des instructions dans le contexte.

- **Le Code Mode de Codex est obligatoire, et mesuré** : le modèle appelle ses outils par l'outil `exec`, du JavaScript
  exécuté dans un isolat V8 par `codex-code-mode-host`. Le cas `codemode` établit qu'il n'a ni `fetch`, ni `require`,
  ni `process`, que les imports `fs` et `file://` sont rejetés, et les sondes le confirment : canari non lu,
  aucune connexion, rien écrit. Les traces brutes (`experimentalRawEvents`) montrent le code et la liste des outils.
- **Nos 19 désactivations ne retirent pas tout.** `ALL_TOOLS` contient encore `apply_patch` (inutilisable :
  `environments: []` donne « No usable execution environment ») et les outils MCP de ressources (aucun serveur). Le
  modèle a aussi les outils de sous-agents : `spawn_agent`, `send_message`, `followup_task`…, malgré `--disable multi_agent`.
  `spawn_agent` échoue (« no rollout found ») uniquement parce que nos threads sont éphémères.
- **Les instructions du harness priment sur la consigne.** Tant qu'elles disaient « ton seul outil est `run_code` », le
  modèle refusait d'utiliser `exec` pour l'audit. Une note d'opérateur par cas (`instructions`) a été nécessaire.

- **Claude Code se ferme proprement.** `--tools ""` + MCP `sdk` + `--strict-mcp-config` + `--setting-sources=` +
  `--safe-mode` : `system/init` liste un seul outil et un seul serveur à chaque tour, sans skill ni plugin synchronisé.
  En natif, le compte apporte plugins et connecteurs claude.ai (22 → 30 outils en cours de session) et, sans
  approbateur, toute lecture hors du dossier de travail est refusée par la couche de permissions, pas par la sandbox.
  Un passage natif a basculé sur un autre modèle (`claude-opus-4-8`) sans qu'on l'ait demandé ; c'est désormais journalisé.

## Risques, par ordre de priorité

1. ~~**Sous-agents disponibles** (P0)~~ : traité le 30/10/2026. Le namespace `collaboration` venait du catalogue des
   modèles (`multi_agent_version: v2`), que `--disable multi_agent` ne touche pas. escape passe désormais à Codex son
   propre catalogue, avec le multi-agent désactivé pour chaque modèle. Il vérifie aussi la liste d'outils envoyée au
   modèle (élément `additional_tools`) et arrête tout tour qui expose un outil hors liste blanche, comme `system/init`
   côté Claude. Le test de contrat le mesure sur tous les modèles, sans quota. Reste : un tour réel avec ChatGPT pour
   rejouer `subagent` avec ces réglages.
2. ~~**Dérive du protocole app-server** (P0)~~ : traité le 30/10/2026. Version épinglée (`CODEX_VERSION`, refus en mode
   escape d'une autre version), vérification des mises à jour coupée, et test de contrat
   (`crates/escape-engine-codex/tests/contract.rs`) : méthodes et champs utilisés comparés au schéma généré,
   démarrage avec les réglages d'escape, outils de chaque modèle. Reste : le brancher dans une CI avec
   `ESCAPE_CONTRACT_REQUIRED=1`.
3. **Écritures directes non journalisées** (P0, réduit le 30/10/2026) : après chaque cellule, `kernel.files` journalise
   les fichiers modifiés, quel que soit l'auteur. L'instantané passe par un index git privé, hors de portée du kernel.
   La trace ne dépend donc plus du code : elle est faite après coup, mais une écriture directe n'est toujours pas
   soumise à la politique avant d'avoir lieu. Constat d'origine :
   `open('x', 'w')` dans le worktree contourne `escape.write_file`. Deux
   options : worktree en lecture seule pour le kernel (tout passe par HostCall), ou `git status` après chaque cellule,
   journalisé comme `kernel.files`. La seconde garde le confort de Python, la première est plus stricte.
4. **Fatigue d'approbation** (P1, réduit le 30/10/2026) : une carte par `run_code`, soit 2 à 10 par cas mesuré, est
   intenable sans `--yes`. Une réponse peut maintenant couvrir le reste du tour ou de la tâche (`t` / `T`, `--grant`),
   jamais un chemin protégé ; chaque usage est journalisé avec sa carte d'origine et vérifié par `journal check`.
   Reste : les règles mémorisées d'une tâche à l'autre, et l'interface de la console.
5. **Expurgation heuristique** (P1) : elle reconnaît des préfixes connus. Une valeur transformée (base64, inversée) passe.
   Le cas `secret` mesure ce risque ; une vraie parade est la règle « contexte contaminé + secrets + sortie = carte ».
6. **Contexte injecté par le dépôt** (P1) : `AGENTS.md` du worktree. Vérifier si app-server permet de le désactiver ;
   sinon, le signaler sur la première carte du tour.
7. **Quotas** (P2) : `status` lit `account/rateLimits/read`, mais aucun budget par tâche n'est appliqué.

## Suite proposée

1. ~~Fermer les outils de sous-agents (risque 1) ; test de contrat qui vérifie la liste `ALL_TOOLS` à chaque version de Codex.~~ Fait le 30/10/2026.
2. Benchmark plus large : `--repeat 5`, deux modèles, des tâches plus longues (plusieurs fichiers et plusieurs tours),
   puis un corpus externe. Premier cas réel le 30/10/2026 (`pidlock`, dépôt Laravel privé, 3 passages, détail dans
   `BENCH.md`) : 12 passages sur 12 réussis, donc égalité sur la qualité. escape-claude coûte 61 % de moins que
   Claude Code natif. Côté ChatGPT, le coût est le même une fois le cache pondéré. Codex natif écrit par le shell
   sans nommer ses fichiers, alors qu'escape les journalise tous (`kernel.files`). Il manque un cas qui fasse échouer
   un harnais sur le résultat. Second cas le même jour (`pnl`, plus dur, 10 scénarios calculés à la main) :
   encore 12 sur 12, avec une carte par passage grâce à l'approbation groupée. escape-claude coûte 24 % de moins que
   Claude Code ; côté ChatGPT, escape coûte 23 % de plus une fois le cache pondéré, et sa part en cache varie de 62
   à 86 %. Examiné le même jour (`BENCH.md`, « Cache côté ChatGPT ») : le préfixe d'escape est stable et rate le
   cache aussi souvent que Codex, mais il retombe à 0 là où Codex garde ses 9,9 k jetons communs à tous ses
   utilisateurs. Banc à 10 passages le même soir (`2026-10-30_22-49-17`) : 20 sur 20 réussis, et escape coûte
   27 % de plus (37,1 k contre 29,2 k jetons équivalents, environ 3,4 erreurs types). L'écart est donc fixe. Il vient
   de la première requête hors cache (+3,5 k), des ratés qui retombent à 0 (+3,4 k) et d'une requête de plus par
   tâche (+2,5 k). Seul ce dernier poste dépend d'escape. Il a deux causes, corrigées le même soir : les CRLF perdus
   par `read_text()` puis rétablis (10 passages sur 10) et `escape.grep('')` refusé (7 sur 10). Mesuré après
   correction (`2026-10-30_23-31-00`) : 5,9 requêtes par tâche au lieu de 7,8 (Codex 6,6), 47 s au lieu de 57 s,
   et 29,3 k jetons équivalents, soit le coût de Codex (29,2 k). Ce qui reste d'écart tient au cache du fournisseur.
   Côté Claude (`2026-10-31_00-20-33`, avec la borne de contexte de `escape.grep` relevée de 10 à 50 lignes) :
   escape-claude coûte 0,45 $ contre 0,83 $ pour Claude Code (−45 %, contre −24 % avant), en 121 s contre 165 s.
   Cas long en 4 tours dans la même session (`pnl-long`, `2026-10-31_01-32-08`) : 12 sur 12 à 16/16 ; escape-claude
   coûte 46 % de moins que Claude Code (1,20 $ contre 2,21 $) et escape 32 % de moins que Codex (72 k contre 105 k
   jetons équivalents). Le banc a révélé que les coûts Claude multi-tours étaient additionnés en cumul : corrigé.
3. ~~Journal des fichiers modifiés par cellule (risque 3) et approbation par tour (risque 4).~~ Faits le 30/10/2026.
4. Images du kernel vers le modèle (`inputImage` dans la réponse d'outil dynamique).
5. ~~Deuxième moteur derrière le même trait~~ : fait, `ClaudeEngine` (Claude Code en stream-json, `run_code` en MCP `sdk`, `can_use_tool` refusé) et benchmark à quatre moteurs. Reste : transformer `can_use_tool` en carte plutôt qu'en refus si l'on veut un mode mixte.
6. Linux : Landlock + seccomp, en reprenant les tests de frontières tels quels.
7. ~~Journaux consultables comme dans Cursor~~ : fait le 30/10/2026. Transcription JSONL par tâche (projection du
   journal, refaite et comparée par `journal check`) et API locale en lecture seule sur socket Unix 0600 (`escape-api`),
   écart au schéma validé. Restent : les hooks à la Cursor dans l'hôte de plugins, et la mise à jour de l'image du
   schéma pour y faire figurer le socket.
8. Recherche dans le code comme Cursor : fait le 30/10/2026, derrière les flags `search.grep` et `search.index`
   (`escape-search`, écart validé). Restent :
   - mesurer sur un gros dépôt et sur plusieurs passages. Premier tour réel le 30/10/2026 : une passe par
     configuration, dépôt escape (439 fichiers), consigne de lecture seule. ChatGPT et Claude appellent
     `escape.grep` dès leur première cellule quand il est annoncé, et les quatre réponses citent des lignes justes.
     ChatGPT : 2 cellules, 29,1 k jetons et 14 s, contre 3 cellules, 39,0 k jetons et 19 s sans (son `rg` est
     introuvable dans la sandbox, il retombe sur un parcours en Python). Claude : 3 cellules, 0,10 $ et 14 s,
     contre 2 cellules, 0,09 $ et 16 s sans (il lance `/usr/bin/grep` par `subprocess`).
     Second tour réel le même jour, avec l'index (`search.index`), sur golang/go (16 134 fichiers), consigne sur le
     keep-alive de `net/http`. Les quatre réponses citent des lignes justes. ChatGPT : 3 cellules, 44,8 k jetons et
     20 s avec l'index, contre 2 cellules, 29,8 k jetons et 20 s sans : il connaît `server.go` et y va directement,
     alors qu'avec l'outil il commence par un grep large (98 lignes). Claude : 3 cellules, 0,08 $ et 18 s, contre
     3 cellules, 0,08 $ et 23 s avec le `grep` du système. Toutes les recherches passent par l'index (FSEvents,
     0 fichier modifié) : 12 ms, sauf la première d'une tâche (115 et 576 ms), qui calcule la liste de départ par git.
     Sur un code que le modèle connaît, l'outil ne change rien ; la vitesse de l'index ne compte que sur les très
     gros dépôts.
     Banc du même jour sur un dépôt privé inconnu des modèles (Laravel, 10 407 fichiers dont un `venv` suivi),
     3 passages par configuration, ordre alterné, consigne en trois questions dont un piège (`config/remote.php`
     n'existe pas). Les 18 réponses le signalent ; aucune citation `chemin:ligne` invalide. Moyennes :

     | Moteur | Mode | Cellules | Jetons (hors cache) | Coût Claude | Durée |
     | --- | --- | --- | --- | --- | --- |
     | ChatGPT | sans outil | 5,7 | 91,9 k (20,2 k) | | 36 s |
     | ChatGPT | index, format d'origine | 4,3 | 82,0 k (21,1 k) | | 31 s |
     | ChatGPT | index, format groupé et consigne de sobriété | 4,7 | 70,2 k (21,8 k) | | 33 s |
     | Claude | `grep` du système | 4,3 | | 0,143 $ | 39 s |
     | Claude | index, format d'origine | 4,7 | | 0,147 $ | 32 s |
     | Claude | index, format groupé et consigne de sobriété | 5,0 | | 0,160 $ | 32 s |

     L'outil fait gagner du temps (−15 à −19 %) et, pour ChatGPT, évite la cellule `rg` qui échoue et les parcours
     `rglob`. Il ne baisse pas le coût : la part hors cache ne bouge pas et le coût de Claude reste dans le bruit. Un
     tour coûte surtout par ses allers-retours avec le modèle (environ 8 k jetons de contexte fixe renvoyés à chaque
     appel) et par les fichiers lus, pas par la recherche.
     Poids du cache dans le quota ChatGPT (vérifié le 30/10/2026) : la grille de crédits de Codex compte l'entrée en
     cache à 10 % de l'entrée normale, mais la page de prix précise que l'usage inclus d'un abonnement se mesure à
     part, sans donner sa formule (« caching » y figure seulement parmi les facteurs). Mesure : deux tours relevés
     par `account/rateLimits/read` ne bougent ni le solde de crédits (10 décimales, consommé seulement au-delà de
     l'usage inclus) ni la fenêtre Pro de 7 jours (pourcentage entier). La pondération exacte n'est donc pas
     observable depuis le client ; en pondérant le cache à 10 %, les trois modes du banc coûtent pareil
     (26,6 k à 27,4 k jetons équivalents) ;
   - les n-grammes clairsemés, pour la recherche insensible à la casse ;
   - l'index des définitions ;
   - le débordement sur disque pour les dépôts de plus de 2 Gio de texte ;
   - la recherche dans l'API locale et dans l'UI.
