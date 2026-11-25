<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Backoffice

The local `codeharness-api` API is the backoffice: read-only, named pipe on Windows, Unix socket elsewhere, no TCP. The app serves
it as soon as it opens (`serve_in_background`); without the app, `codeharness api serve --data C:\codeharness`.
`GET /v1/outcomes?since=24h` (`analysis/outcomes.rs`) says what worked and failed: turns, cells, sub-agents, and the latest
failures with their cause. **Look there first** when something does not work: `codeharness api get "/v1/outcomes?since=24h"
--data C:\codeharness`. `apps/inspector/` is its interface (OK / KO page); its relay finds the pipe in `C:\codeharness` (`pipeName`, same
hash as `default_path`).
