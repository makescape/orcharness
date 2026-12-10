# PRD 03 : Déclencheurs (optionnel pour le benchmark)

## Périmètre
- Un agent = un dossier (`AGENTS.md`, `skills/`, `triggers.toml`).
- `triggers.toml` : planifications cron et webhooks (Slack, GitHub) avec secret de signature.
- Une session neuve par déclenchement, journal séparé.
