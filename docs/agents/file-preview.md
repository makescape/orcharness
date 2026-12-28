<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## File preview

### Automatic discovery in Inser

For file mentions and quick file search, Inser walks the session folder one
level at a time with the optional `forIndex: true` field of `harness_list_dir`.
On current Kernel and supported Bash hosts, a nested repository appears by
its directory name. Indexing stops at its `.git` marker, including a file in
a linked checkout. The host checks ancestors again for a queued lookup and
does not load ignore rules from the nested repository. If a listing is cut
before the host can rule out a marker, the result is empty and truncated.
This does not run Git. An explicit browse omits `forIndex` and keeps the
regular explorer behavior. Older Kernel hosts may ignore the added field.

Bash advertises both preview methods with `taskFilesProtocol` 1. They use
the identity recorded for the session folder at creation. A relocated
folder, a missing identity in an older session or a link in the path does
not grant access. The Kernel that supplies settings for Bash cannot supply
these reads on behalf of the active Bash session.

### Explicit preview and explorer

A link to a file in the agent's text, or "Voir le fichier" (View file) in changes, opens that file in the right column (request from 06/11/2026). `file-links.ts` says what a link points to (`fileLink`, including line number) and preserves `C:\…` and `file:` that react-markdown would remove (`threadUrl`). `harness_read_file` (`orcharness-kernel-host/src/files.rs`, RPC) reads the file as it is in the task folder, on its machine: the path comes from a model, so it must be relative to that folder or absolute inside it or the original repository, never elsewhere or in `.git`, without following links (`read_beneath`), at most 1 MB. A remote machine must have an `orcharness-kernel-server` that knows this command, otherwise the preview displays "unknown method".

A filename written in inline code or bold (`calc.py`, `src/main.rs:12`, `C:\…#L3`) opens the same way, if it exists in the task folder (request from 08/11/2026): agent text, while writing and afterward, and sub-agent conversations, which use the same rendering (`ThreadFileLinks.tsx`: `a`, `code`, `strong` from `MARKDOWN_PARTS`). `fileMention` (`file-links.ts`, pure function) determines whether text looks like a file: no spaces or quotes, an extension with a letter or a folder, including line number, never `..`, `.git`, a URL or a folder. Existence is read through `harness_list_dir` on the parent folder, the explorer command, without a new command: `fileProbe` (`file-mentions.ts`) keeps one read per folder and per turn, shared by all names, waits 250 ms before requesting (text being written renders with every word), and forgets everything when a turn ends (`generation` of `ThreadFiles`, set by `ThreadPane`), like `TaskExplorer`'s tree. Only a `file` entry counts (`listedFile`), never a link or folder; it opens under its relative path. A missing name, unreadable or refused folder leaves the text unchanged. Ctrl or ⌘ click, and Ctrl Enter (⌘ Enter), on a name as on a file link open it in a file pane next to the thread (`openBeside`), or in the preview if there is no room, with a toast.

The explorer ("Fichiers" (Files) tab of the right column, request from 07/11/2026) browses this same folder read-only through `harness_list_dir` (`orcharness-kernel-host/src/explorer.rs`, RPC, outside `STARTS_WORK`): one folder at a time, on opening, at most 2,000 entries (`truncated`), with the same refusals as the preview. Traversal without links is the same as `read_beneath`: `list_beneath` in `orcharness-kernel-core` (`Dir::entries` in `orcharness-kernel-platform` on Windows) lists a link as `symlink` without ever opening it. `ignored` follows `.gitignore` files from the root to the folder, read without following links, then git's global exclusions; `.git` is never listed. The tree (`TaskExplorer`, `task-tree.ts`) is reread when the tab opens and at the end of each turn, and its filter reads nothing: it searches what is already loaded. When the column cannot fit open (`asideFits` false, passed up by `SessionPanes` to `App`), the Explorer button in the title bar opens the same column, `RightPanel` on the Files tab, in a dialog (`SessionAsideDialog`, request from 07/11/2026), never automatically when the window shrinks; if the window widens with the dialog open, the column returns to its place showing what it showed.
