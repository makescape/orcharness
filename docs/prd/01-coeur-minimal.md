# PRD 01 — Cœur minimal

## Périmètre
- CLI Rust : `leanharness run --task "<consigne>" --workdir <dossier> [--max-turns N]`.
- Boucle : appel API Anthropic Messages → si `tool_use` bash, exécution → résultat renvoyé → jusqu'à `end_turn` ou limite.
- Outil unique `bash` : commande, timeout, sortie tronquée (tête + queue, taille max configurable) avant retour au modèle.
- Contexte : prompt système court + `AGENTS.md` du workdir + **index** des skills (nom + description d'une ligne).
  Le contenu d'une skill n'est lu que si le modèle fait `cat skills/<nom>/SKILL.md`.
- Préfixe stable pour le cache de prompt (système, outil, AGENTS.md, index) puis l'historique.
- Journal JSONL par tour : rôle, tokens (entrée, sortie, cache lu/écrit), durée, commande, code de sortie.

## Hors périmètre
Sous-agents, multi-moteur, UI, mémoire durable, compaction (sauf troncature des sorties). La session optionnelle
de Claude Code (PRD 05, 03/12/2026) n'est pas une mémoire de leanharness : la transcription reste à Claude Code.

## Prompt /speckit.specify
```
/speckit.specify Construire le cœur de leanharness : une CLI Rust minimale qui exécute une tâche de code avec Claude via l'API Anthropic Messages et un seul outil exposé au modèle, bash. La boucle envoie un prompt système court, le AGENTS.md du dossier de travail et un index des skills (nom et description d'une ligne, lus depuis skills/*/SKILL.md) ; le contenu d'une skill n'entre dans le contexte que si le modèle la lit avec bash. Les sorties de commandes sont tronquées (tête et queue) avant d'être renvoyées. Le préfixe (système, définition de l'outil, AGENTS.md, index) est stable pour profiter du cache de prompt. Chaque tour est écrit dans un journal JSONL avec les tokens d'entrée, de sortie, de cache lu et écrit, la durée, la commande et son code de sortie. Hors périmètre : sous-agents, autres moteurs, UI, mémoire. Critères de succès : le cœur fait moins de 1 500 lignes de Rust, résout une tâche simple de bout en bout, produit le journal attendu, et cargo fmt, clippy -D warnings et test passent.
```
