# PRD 01 : Cœur minimal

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
