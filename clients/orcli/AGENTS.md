# orcli working agreements

Follow the [workspace versioning rules](../../.claude/rules/versioning.md). orcli inherits the
same version and `v0.1.X` tag as Kernel and Bash. Keep preview installs in a separate `ORCLI_HOME`.

This directory owns the terminal product, including the command line, the installer and updater of the harness
package, and its own update. It is a consumer of `makescape/orcharness`, never a fork of it.

- The harness is not linked in. orcli reaches the installed `orcharness-kerneld` and speaks the RPC of
  `orcharness-rpc`, from the same workspace at `../../rpc`. On Linux and macOS every
  orcli on a data folder shares one daemon on its socket `<data>/orcharness-kerneld.sock`, started in the
  background when none answers and left running when orcli closes; on Windows, which has no socket,
  each command starts its own with `--stdio` (`src/daemon.rs`).
- Keep the client independent of Kernel and Bash implementation crates. Fix a harness bug in its own
  crate with its own tests. Run the client checks against the same workspace and locked contract.
- orcli has its own installation and its own data folder. It never opens the data of another
  consumer (Codescape, inser): one harness per data folder.
- Permission, journal and sandbox guarantees belong to the daemon. Do not reimplement or bypass them here.
  `--yolo` only asks the daemon for its `full` mode; it never skips a check on the client side.
- Keep code, comments and documentation in English.
- Every user-visible text exists in English and French, side by side where it is used: `tr!("…", "…")`
  for a fixed text, `trf!` for one with values (`src/i18n.rs`). English is the default; `--lang fr` or
  `ORCLI_LANG=fr` switch to French, and `/lang` at runtime. Tests run in French by default and check
  English with `i18n::with(Lang::En, …)`. What the daemon says (its errors, its notices) is shown as
  received, except notices `DESIGN.md` lists by kind (`engine.claude.rate_limit` goes to the sidebar,
  `task.mode_changed` is said in orcli's words): match them on their `kind`, and show any text
  that no longer parses as received. A slash command answers to its names in both languages.
- orcli runs on Windows, Linux and macOS. Platform-specific behaviour (AltGr as Ctrl+Alt, a paste
  that arrives as keys on Windows) stays behind `cfg!(windows)` with its reason in a comment, and the
  code builds and passes clippy for every target below.
- The interface follows `DESIGN.md`: its colours, its layout and its icon. Change it there first.
- Work on a branch, in a worktree when another session may use the checkout. Once the validation below
  passes, commit, push and merge each finished change without asking (owner's standing request,
  05/12/2026: they test right after). Keep unrelated changes intact.
- After each merge, rebuild and install orcli yourself from the main checkout on `main`:
  `scripts/install.sh --skip-harness` (owner's standing request, 09/12/2026), then check
  `orcli --version` and `orcli status`. Never ask the owner to run it. If it refuses
  because the installed harness speaks another protocol, run `scripts/install.sh`.
- After a merge, remove the clean task-owned Git worktree. Keep any
  worktree with changes or commits whose integration is unverified.

Validation:

```
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo clippy --target x86_64-unknown-linux-gnu --all-targets -- -D warnings
cargo clippy --target aarch64-apple-darwin --all-targets -- -D warnings
```

The ignored tests of `src/tui/mod.rs` run real turns through a real daemon (see their comments);
run them after a change to how orcli talks to the harness.
