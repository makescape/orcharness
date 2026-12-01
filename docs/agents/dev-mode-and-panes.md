<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Dev mode

A feature under test lives behind dev mode (**Réglages → Développement** (Settings → Development), `#/dev`, `G D`), off by
default. `apps/desktop/src/dev-mode.ts` keeps the state (`escape-dev-mode-v1`, synchronized between windows): a general switch
and one per feature, which applies only when dev mode is active. To add one: its id in `DEV_FEATURES`, its labels
`dev.feature.<id>` and `dev.feature.<id>.description` in `i18n.ts`, then `useDevFeature('<id>')` where the behavior changes.
The old behavior remains the default until the feature is validated; once validated, remove the entry and old path. Console
side only: no Tauri command.

Features being tried: `acp`, ACP agents (OpenCode, section "Agents ACP"), `workers`, workers (section "Travailleurs"),
`engine-updates`, actions on an engine program (`docs/agents/engine-programs.md`), `app-updates`, termorcharness and termorcharness-server
updates (`docs/agents/release.md`, DEV-ESC-90), and `toasts`, the toast redesign. All code calls `toast()` from
`apps/desktop/src/toasts.ts` (text, tone, then `lead`, `action`, `duration`); do not put toast state back in `App`. `Toaster`
chooses the presentation: the original single toast (`Toast`), or the redesigned stack, whose dust exit lives in
`apps/desktop/src/toast-dust.ts`: dust is used only when a toast leaves, never when it appears (request from 05/11/2026). Details
in `DESIGN.md` ("Mode dev").

Several threads on screen (request from 06/11/2026, based on `devhub-design`) are active by default, outside dev mode, with
their buttons next to search. `apps/desktop/src/session-panes.ts` keeps the layout (`shell:session-panes`), a tree of splits whose
leaves are panes, as pure functions; `screens/SessionPanes.tsx` mounts one `ThreadPane` per pane and a single changes column,
for the active pane. Panes render flat, absolutely positioned from `paneBoxes`, in a fixed DOM order: do not render them
recursively, as a move would unmount the thread and text in an empty pane. Each pane has its own header, even alone
(`PanelHeader` with `pane`, request from 07/11/2026); the handle and close icon appear only when there are multiple panes.
Dragging (`pane-drag.ts`, thread header or sidebar row) uses pointer events, never HTML drag and drop; `placePane` determines
the result of a drop (on an edge, half the target; a pane moved within its own row keeps its share, so A|B|C becomes B|C|A
in thirds, request from 07/11/2026), and `PaneDragLayer` shows the exact box, calculated from the next layout. A handle
between panes snaps within 12 px (`snapPair`, pure function); resizing writes to the DOM and never drags. Panes glide into
place (`data-glide`) only when the layout shape changes (`paneShape`: drop, swap, close, add). Space is counted in panes by
direction (`usePaneRoom`): only this count renders, not width. The active pane is the one in the hash: sidebar and palette
do not change. An already displayed session takes focus; otherwise it replaces the active pane (`showPane`); a session is
only in one pane, and a new pane is always blank (`blankPane`, route `#/new/<n>`); only `NEW_PANE` restores the New session
draft, which is unique. An inactive pane never takes the keyboard: `autoFocus` of `HarnessCardDock` and `NewSession` follows
`active`, as does the folder requested by `NewSession`, otherwise an arriving card would steal focus and Enter would approve
it. Every global shortcut from a composer checks `[data-session-pane]:not([data-active])`. The app starts without a hash: the
last open session is in `localStorage` (`rememberRoute`, `restoreRoute`), like panes and recents (`DURABLE` in
`view-state.ts`); the rest of `view-state` lives only as long as the window. Thread scroll is in `shell:thread:<id>` and is
restored only on its first appearance: changing panes changes the hash without unmounting the thread. A pane can also show a
file (request from 07/11/2026, as in Monocode): `filePane` names `#file:<session>:<path>`, encoded, and `filePaneOf` reads
them; `SessionPanes` mounts `FilePreview` there under the pane header, without a composer or changes column. A file pane has
no route, so it is never `focused`: it moves, swaps and closes like a thread, but clicking inside it does not change the
hash, it never replaces the active thread in the center (`placePane`), and closing the active thread moves focus to another
thread (`closePane`); the last thread has no close icon beside files. `keepPanes` and `useForgetSessions` remove it with its
session (`paneSession`), and `isPaneLayout` rejects an unreadable id or an active file pane. It comes from the explorer: a
file row is dragged by `startPaneDrag` (edge: beside, center: in its place), or onto a composer (`data-cite-drop`,
`CITE_EVENT`), where the path is inserted as inline code at the cursor (`fileCitation`, `MentionInputHandle.cite`); by
keyboard, Ctrl Enter (⌘ Enter) on a row opens it beside the thread (`openBeside` in `pane-drag.ts`, `besidePane`), and if
there is no room a toast says so and the column preview takes over. A started drag never ends as a click (request from
07/11/2026), even if released on its original row: `pane-drag.ts` cancels React Aria's press with `pointercancel`, as when
the browser takes a drag, and swallows the `click` that follows release. A session's journal also has a pane (request from
07/11/2026): `journalPane` names `#journal:<session>`, `journalPaneOf` reads it, and `SessionPanes` mounts `JournalPane`
from `screens/Journal.tsx`, which gets its task from the pane; the `#/journal` screen reads its own from the route, and only
it navigates, so `useJournal` never reads the hash. The Journal button in a thread header puts it to the right, in half its
space, or removes it; without room for another pane, it opens `#/journal?task=` as before. File and journal are attached panes
(`isAttachedPane`): same focus, closing and removal-with-session rules, with `data-attached-pane`. A task's journal is reread
at the end of each of its turns, on screen and in a pane.

No session tabs (decision from 06/11/2026): they duplicated the sidebar, palette and panes, and existed only on Windows.
The title bar holds the window and screen header: `PanelHeader` mounts its actions there through `titlebar` in `useShell`
(request from 06/11/2026), without visible breadcrumbs (request from 07/11/2026, `crumbs` remains for screen readers). A
session pane no longer mounts there (07/11/2026, reverting the 06/11 thread behavior): it keeps its own header, with its
actions and without a visible title (request from 08/11/2026), even alone on screen; Réglages, Approbations, Journal and other
screens still mount there. `apps/desktop/src/session-recents.ts` keeps recent sessions (`shell:recent-sessions`): `Ctrl Tab` and
`Ctrl Maj Tab` cycle through them, in a fixed order while Ctrl is held; the palette puts them first without a search
(`kind: 'recent'`), and a deleted session gives way to the last opened one.

Since 09/11/2026, `claude-sdk`, `runtime-context`, `runtime-verify` are also experimental features.
They take effect on later starts/resumes and are passed in the host session options; an older server without the matching
runtime protocol is refused. See [task-runtime.md](task-runtime.md).
