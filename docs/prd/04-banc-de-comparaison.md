# PRD 04 : Banc de comparaison avec termorcharness

## Périmètre
- Adaptateur leanharness pour l'outillage existant de `~/lab/sandbox/codeharness-tbench` (même logique que pour codeharness/escape).
- Script unique qui lance les deux harness sur le même sous-ensemble (PRD 00) et écrit les résultats au format commun.
  Écart en vigueur : le script ne lance pas termorcharness, dont l'adaptateur épinglé (`fad3b739`) met la clé
  Anthropic dans le conteneur (contraire à `AGENTS.md`). Il joue leanharness, collecte un job termorcharness joué
  à part, vérifie que ce job suit le contrat (modèle, limites, version de Claude Code), puis écrit le rapport.
  Le critère « sans intervention » ne vaut donc que pour le bras leanharness tant que l'adaptateur de référence
  ne sait pas passer par un relais qui garde la clé sur l'hôte.
- Rapport Markdown : réussite, tours, tokens, coût par tâche réussie, médiane et p90, et les 5 tâches où l'écart est le plus grand.
- Troisième bras (décembre 2026) : termorcharness avec sa vérification (revue `always`) et sa boucle d'objectif,
  face à termorcharness en réglages produit. Règle de sortie du propriétaire : ce bras n'est retenu que s'il gagne au
  moins 5 points de taux de réussite ; le rapport l'applique et chiffre le surcoût (voir `bench/README.md`).
