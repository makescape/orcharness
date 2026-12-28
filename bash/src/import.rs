//! A session's first run in a conversation of the machine's own Claude Code or Codex (`--import`),
//! from the copy the daemon checked and kept (`daemon/import.rs`). The original is never given to
//! an engine: Claude Code writes in a session as soon as it loads it.
//!
//! Claude Code forks the file itself. Codex takes no file back with our tools (`thread/resume` and
//! `thread/fork` have no `dynamicTools`): a new thread, with the tools of any other run, starts
//! with the items the conversation holds, word for word. Both then go on in a session of their own.

use crate::conversation::{Owner, claude_account, codex_items};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Before the first message: the history is the engine's own, its tools and folder may not be.
pub const NOTE: &str = "The conversation above was held outside this harness, in the provider's own \
command line, and goes on here from a copy of it. The tools it used are gone: only those you have now \
exist. Files may have changed since: read them again before relying on what it says of them, and never \
replay its commands.";

/// What `claude` is asked besides its session's own id.
pub fn claude_args(file: &Path) -> [String; 3] {
    [
        "--resume".into(),
        file.to_string_lossy().into_owned(),
        "--fork-session".into(),
    ]
}

/// `thread/inject_items` of a thread just started.
pub fn codex_history(thread: &str, file: &Path) -> Result<Value, String> {
    let bytes = std::fs::read(file).map_err(|error| format!("imported conversation: {error}"))?;
    let items = codex_items(&bytes).map_err(|_| "the imported conversation does not read")?;
    Ok(json!({"threadId": thread, "items": items}))
}

/// The account `claude` is signed in with, as a conversation names its own; `home`: the
/// configuration folder of a client's account, else the CLI's own.
pub fn claude_owner(home: Option<&Path>) -> Option<Owner> {
    let file = match home {
        Some(home) => home.join(".claude.json"),
        None => user_home()?.join(".claude.json"),
    };
    let owner = claude_account(&file)?;
    let mut status = crate::claude::base_command(home).ok()?;
    let output = crate::os::detach(status.args(["auth", "status", "--json"]))
        .output()
        .ok()?;
    let status: Value = serde_json::from_slice(&output.stdout).ok()?;
    // The file outlives a sign-out: the login must name the same organization.
    (status["loggedIn"] == true && status["orgId"] == owner.group.as_str()).then_some(owner)
}

/// The user's folder, which holds the CLIs' own.
pub fn user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}
