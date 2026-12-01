# PRD 03 — Déclencheurs (optionnel pour le benchmark)

## Périmètre
- Un agent = un dossier (`AGENTS.md`, `skills/`, `triggers.toml`).
- `triggers.toml` : planifications cron et webhooks (Slack, GitHub) avec secret de signature.
- Une session neuve par déclenchement, journal séparé.

## Prompt /speckit.specify
```
/speckit.specify Permettre de lancer un agent leanharness sans intervention : un agent est un dossier contenant AGENTS.md, skills/ et un fichier triggers.toml qui déclare des planifications cron et des webhooks entrants (Slack, GitHub) avec vérification de signature. Chaque déclenchement ouvre une session neuve avec son propre journal ; aucune exécution manquée n'est rattrapée en rafale au redémarrage. Critères de succès : une planification déclenche bien la tâche à l'heure prévue, un webhook signé lance une session et un webhook non signé est rejeté.
```
