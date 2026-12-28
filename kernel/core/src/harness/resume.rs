//! Reopening a task after the app that ran it stopped: same worktree and
//! checkpoints, a new kernel, and a recap of the earlier turns taken from the
//! journal, for an engine that starts a new conversation.

mod adopted;
pub(super) mod capabilities;
mod native;
mod recap;
mod reopen;

pub use adopted::{adopted_session, Adopted};
pub(super) use native::NativeSessionCleanup;
pub use native::{native_resume_barred, native_session, NativeSession};
pub(super) use recap::{fork_recap, side_question_recap, variant_recap};
pub use recap::{left_behind, recap, renewed_recap, restart_recap, switched_recap};
pub(super) use reopen::{journaled_account, journaled_instance, journaled_mode, last_engine};
pub use reopen::{unfinished_turn, Reopened};

#[cfg(test)]
pub(super) mod tests {
    use orcharness_kernel_store::journal::Event;
    use serde_json::Value;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub(crate) fn repo(dir: &Path) -> PathBuf {
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .status()
                .unwrap()
                .success();
            assert!(ok);
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);
        repo
    }

    pub(crate) fn event(seq: i64, turn: Option<u32>, kind: &str, payload: Value) -> Event {
        Event {
            seq,
            ts_ms: seq,
            task_id: "t".into(),
            turn,
            kind: kind.into(),
            payload,
        }
    }
}
