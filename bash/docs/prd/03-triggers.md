# PRD 03: Triggers (optional for the benchmark)

## Scope
- One agent = one folder (`AGENTS.md`, `skills/`, `triggers.toml`).
- `triggers.toml`: cron schedules and webhooks (Slack, GitHub) with a signing secret.
- A fresh session per trigger, with its own journal.
