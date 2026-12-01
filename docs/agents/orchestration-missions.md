# Orchestrator Missions (DEV-ESC-112)

The desktop development feature `orchestrator` defaults to off. The
coordinator keeps its thread and composer. The right column adds Missions,
using the existing session catalog and worker relationship from
`task.created.worker.coordinator`. A row opens the worker transcript inside
the column and does not change the active task. The column preserves the
selected tab per session. A missing worker transcript shows a loading or
read error state.

The coordinator presents its own pending card first, then workers' pending
cards in mission order. A dock carries the worker's title. Its answer uses
the original card and machine association, and the worker remains the
owner of the pending approval. The dock is in the thread and remains
available when the right column is hidden.

A worker counts as waiting when it has a permission card. No separate
dashboard or permission path is introduced.
