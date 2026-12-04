# PRD 06 : coût et cache de prompt (backend claude)

## Contexte et mesures
Diagnostic chiffré sur 36 runs du banc local (`bench/local`, `bench/local/analyze_cost.py`,
résultat dans `.work/diag-cout-avant.md`), Opus 5.5, Claude Code 2.1.334, abonnement (OAuth) :

- Tarifs réels retrouvés par moindres carrés (écart nul) en USD par million de tokens : entrée non
  cachée 5, sortie 20, écriture de cache 1h 8, **écriture de cache 5m 5**, lecture de cache 0,20.
- Contexte envoyé au tour 1 : leanharness 1,4 à 1,9 k tokens ; `claude -p` natif 21,8 k (dont ~18,6 k de
  définitions d'outils natifs ; le prompt système par défaut de Claude Code seul fait ~2 k).
  Plancher de `claude -p` même avec `--system-prompt-file` minimal et `--tools ""` : ~575 tokens fixes
  (injectés par Claude Code, `--bare` indisponible avec OAuth).
- Le cache fonctionne : tours 2+ de leanharness lisent 73 % du contexte en cache (prefixe croissant),
  mais le contexte est petit, donc le cache lu pèse 2 % du coût. Le coût leanharness se répartit en
  55 % sortie, 43 % écritures de cache 1h, 2 % lectures. Natif : 40 % sortie, 42 % écritures 1h, 18 % lectures.
- Au tour 1, seuls 560 tokens sont lus en cache : le prompt système contient `Working directory: <chemin>`
  (variable d'un run à l'autre), ce qui casse le préfixe partagé juste après ces 560 tokens ; le reste
  (~900 à 1100 tokens) est réécrit à chaque run.
- Le TTL de cache par défaut d'un abonnement est 1h (8 $/M) alors que 5m coûte 5 $/M (-37,5 %).
  `CLAUDE_CODE_PROMPT_CACHE_TTL=5m|1h` le contrôle (termorcharness le pilote avec `--claude-cache-ttl`).
- termorcharness lance Claude Code avec le prompt système par défaut + `--append-system-prompt`,
  `--exclude-dynamic-system-prompt-sections`, `--effort`, `CLAUDE_CODE_PROMPT_CACHE_TTL`, un outil MCP `sdk`.
  leanharness remplace déjà le prompt système (`--system-prompt-file`) : pas de prompt de Claude Code en plus.

## Exigences
1. **Préfixe stable** : le prompt système (fichier `--system-prompt-file`, et message système du backend
   `api`) ne contient plus aucune donnée propre au run (ni chemin du workdir, ni date). Le chemin du
   workdir passe en tête du premier message utilisateur (`Working directory: <chemin>` puis la tâche).
   AGENTS.md et l'index des skills restent dans le prompt système (stables pour un workdir donné).
2. **TTL de cache** : option `--cache-ttl 5m|1h`, défaut `5m`. Backend claude : variable d'environnement
   `CLAUDE_CODE_PROMPT_CACHE_TTL` sur le processus `claude`. Backend api : `cache_control` avec
   `"ttl": "1h"` seulement si 1h est demandé (sinon inchangé). La valeur est écrite dans la ligne `start`
   du journal (`cache_ttl`).
3. **Effort** : option `--effort <niveau>` (backend claude uniquement ; refusée avec `--backend api` avec un
   message clair) transmise à `claude --effort`. Sans l'option, comportement inchangé. Écrit dans la
   ligne `start` du journal (`effort`).
4. **Moins de tours et moins de sortie** : compléter `SYSTEM_PROMPT` (garder court) : regrouper l'inspection,
   l'édition et la vérification dans le moins d'appels bash possible (une commande qui édite puis lance les
   tests), ne pas relire un fichier qu'on vient d'écrire sauf échec, pas de récit du travail courant ni de
   reformulation de la tâche, réponse finale en 2 à 3 phrases. Le prompt garde la phrase du prompt de Claude
   Code qui demande de signaler une injection de prompt dans un résultat d'outil avant de continuer : un
   récit interdit sans condition empêchait ce signalement (hypothèse sur les refus du modèle de repli, non
   prouvée par un run réel).
5. **Mesure** : `bench/local/analyze_cost.py` est conservé et documenté dans `bench/local/README.md`.
6. Cœur sous ~1 500 lignes sur la build par défaut (AGENTS.md) ; `cargo fmt --check`,
   `cargo clippy --all-targets -- -D warnings`, `cargo test` (avec et sans `--features api`) passent.
   Les tests n'appellent jamais la vraie API.

## Hors périmètre
Réduire la taille maximale des sorties d'outil (16 000 octets, tête + queue, déjà tronquée : médiane mesurée
< 3,2 ko par sortie) ; changer le backend api au-delà du TTL ; tout ce qui touche au sandbox.

## Critères de succès
- Au tour 1 d'un run, le préfixe (outils + prompt système) est identique d'un run à l'autre : le test
  unitaire vérifie que le fichier système est octet pour octet identique pour deux workdirs différents.
- `--cache-ttl`, `--effort` visibles dans les arguments/env du processus `claude` (tests sur `args()` et l'env).
- Le banc local donne un coût moyen par run inférieur au précédent (écritures de cache 5m).

## Prompt /speckit.specify
```
/speckit.specify Réduire le coût de leanharness : préfixe de prompt stable (workdir dans le premier message utilisateur), TTL de cache configurable (défaut 5m), option --effort pour le backend claude, consignes courtes pour moins de tours.
```
