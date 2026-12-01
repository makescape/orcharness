# PRD 00 — Vision et contrat de comparaison

## Pourquoi
Vérifier si un harness minimal (1 outil bash, comportement en fichiers) consomme moins de tokens que termorcharness
à taux de réussite comparable, et mesurer ce qu'on perd (sécurité, contrôle, multi-moteur).

## Hypothèses à tester
1. Moins de schémas d'outils et des skills chargées à la demande réduisent les tokens d'entrée par tour.
2. Un seul outil bash réduit le nombre de tours par tâche.
3. Le taux de réussite Terminal-Bench reste dans ±5 points de termorcharness.

## Règles du jeu (identiques pour les deux harness)
- Même modèle Claude, même température, même limite de tours et de temps par tâche. La limite de tours se
  compte en appels d'outil (commande bash pour leanharness, cellule `run_code` pour termorcharness) : termorcharness
  v0.2.4 n'a pas de plafond de requêtes au modèle, le nombre de requêtes n'est donc pas plafonné à l'identique.
- Même sous-ensemble de tâches Terminal-Bench (repris de `~/lab/sandbox/codeharness-tbench`), même image, même ordre.
- Cache de prompt activé des deux côtés ou désactivé des deux côtés.
- termorcharness en session kernel (`run_code`), flags par défaut de la v0.2.4 (commit fad3b739).

## Métriques
Par tâche : réussite, tours, tokens entrée/sortie/cache, coût estimé, durée, erreurs d'outil.
Agrégées : médiane et p90, coût par tâche réussie.

## Prompt /speckit.specify
```
/speckit.specify Définir le contrat de comparaison entre leanharness (harness minimal à un outil bash, comportement en AGENTS.md + skills/) et termorcharness (v0.2.4, commit fad3b739, session kernel run_code) sur Terminal-Bench. Fixer : le sous-ensemble de tâches (repris de ~/lab/sandbox/codeharness-tbench), le modèle Claude et ses paramètres, les limites de tours et de temps, la politique de cache de prompt, et le format commun des résultats (une ligne JSON par tâche : harness, task_id, success, turns, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, duration_s, tool_errors). Critères de succès : les deux harness produisent ce format sur les mêmes tâches, une exécution est reproductible à ±1 tâche près, et un rapport compare médianes, p90 et coût par tâche réussie.
```
