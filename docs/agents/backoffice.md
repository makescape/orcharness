<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Backoffice

The local `termorch-kernel-api` API is the backoffice: read-only, named pipe on Windows, Unix socket elsewhere, no TCP. The app serves
it as soon as it opens (`serve_in_background`); without the app, `termorch-kernel api serve --data C:\termorch`.
`GET /v1/outcomes?since=24h` (`analysis/outcomes.rs`) says what worked and failed: turns, cells, sub-agents, and the latest
failures with their cause. **Look there first** when something does not work: `termorch-kernel api get "/v1/outcomes?since=24h"
--data C:\termorch`. `apps/inspector/` is its interface (OK / KO page); its relay finds the pipe in `C:\termorch` (`pipeName`, same
hash as `default_path`).
