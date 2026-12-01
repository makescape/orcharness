# leanharness

Prototype de harness d'agent **minimal**, façon Philipp Schmid (Google DeepMind, « I deleted 90% of my harness »),
construit pour être comparé **à armes égales** avec `termorcharness` sur Terminal-Bench.

- Un seul outil exposé au modèle : `bash`.
- Le comportement vit dans des fichiers : `AGENTS.md` + `skills/<nom>/SKILL.md` (chargées à la demande).
- Boucle mince, journal JSONL, secrets jamais dans le sandbox (proxy de sortie).
- Modèle : Claude via l'API Anthropic (même modèle que termorcharness pendant le benchmark).

Les PRD sont dans `docs/prd/`, chacun se termine par un prompt prêt à coller dans `/speckit.specify`.
Ordre : 00 → 01 → 02 → 04 (benchmark) ; 03 (déclencheurs) est optionnel pour la comparaison.
