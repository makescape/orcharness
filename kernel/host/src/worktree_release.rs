//! The worktree of a closed session, released only as its user saw it: the preview
//! (`harness_worktree_release_preview`) gives a token for the state it read, and the
//! release (`harness_worktree_release` with `previewToken`) takes place only if that state is
//! found again, the session held and its project locked (`Harness::release_copy`).
//!
//! The tokens live in this process: a host started again knows none, and asks for a new
//! preview. A release that took place is in the journal with the digest of its token, so a
//! client whose answer was lost reads its receipt, from this host or the next.
//!
//! A release without a token is the one of older clients, unchanged
//! (`HarnessHost::release_worktree`).
use crate::sessions::Hold;
use crate::HarnessHost;
use orcharness_kernel_core::harness::{
    CopyRelease, CopyState, Kept, ReleaseReceipt, WorktreeCopy, WorktreeRelease,
};
use orcharness_rpc::worktree_release::{
    WorktreeActivity, WorktreeCopyView, WorktreeIgnoredGroup, WorktreeKeptReason,
    WorktreePublication, WorktreeRecoveryPoint, WorktreeReleaseGuarantees, WorktreeReleaseReceipt,
    WorktreeReleaseReply,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long a preview may be confirmed: longer than a client shows one (two minutes in
/// Inser), so that closing its terminals fits in.
const TOKEN_LIFE: Duration = Duration::from_secs(5 * 60);
/// Previews that may be confirmed at once; beyond, the oldest ends. Each keeps a mark of 16
/// bytes per ignored file.
const MAX_TOKENS: usize = 16;
/// Folders of ignored files shown, the largest; the totals count them all.
const MAX_GROUPS: usize = 200;
/// Longest wait for another release of the same worktree, whose receipt answers this one.
const RELEASE_WAIT: Duration = Duration::from_secs(30);
/// Said with `not_closed`, and as the reason an older client gets.
pub(crate) const CLOSE_FIRST: &str = "close the session before releasing its worktree";

/// What a token stands for.
#[derive(Clone)]
struct Permit {
    token: String,
    task_id: String,
    seen: WorktreeCopy,
    /// Both, whichever ends first: one stops while the machine sleeps, the other may be set.
    until: Instant,
    expires_at_ms: i64,
}

impl Permit {
    fn ended(&self) -> bool {
        Instant::now() >= self.until || now_ms() >= self.expires_at_ms
    }
}

/// The previews this host gave a token for.
#[derive(Default)]
pub(crate) struct Permits(Mutex<Vec<Permit>>);

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn digest(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

impl Permits {
    fn all(&self) -> MutexGuard<'_, Vec<Permit>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn give(&self, task_id: &str, mut seen: WorktreeCopy) -> Result<Permit, String> {
        if let WorktreeCopy::Present(state) = &mut seen {
            state.compact();
        }
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|e| e.to_string())?;
        let permit = Permit {
            token: random.iter().map(|byte| format!("{byte:02x}")).collect(),
            task_id: task_id.to_owned(),
            seen,
            until: Instant::now() + TOKEN_LIFE,
            expires_at_ms: now_ms() + TOKEN_LIFE.as_millis() as i64,
        };
        let mut all = self.all();
        // One ended a moment ago is still told from one never given.
        if all.len() >= MAX_TOKENS {
            all.remove(0);
        }
        all.push(permit.clone());
        Ok(permit)
    }

    fn find(&self, token: &str) -> Option<Permit> {
        self.all().iter().find(|p| p.token == token).cloned()
    }

    /// The previews of a worktree that is gone.
    fn forget(&self, task_id: &str) {
        self.all().retain(|permit| permit.task_id != task_id);
    }
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

fn receipt(receipt: ReleaseReceipt) -> WorktreeReleaseReceipt {
    WorktreeReleaseReceipt {
        receipt: receipt.receipt,
        path: shown(&receipt.path),
        checkpoint: receipt.checkpoint,
    }
}

fn kept(reason: WorktreeKeptReason, detail: impl Into<String>) -> WorktreeReleaseReply {
    WorktreeReleaseReply::Kept {
        reason,
        detail: detail.into(),
    }
}

/// A view that names nothing yet.
fn empty(task_id: &str, path: String, task_closed: bool) -> WorktreeCopyView {
    WorktreeCopyView {
        task_id: task_id.to_owned(),
        path,
        managed: true,
        task_closed,
        branch: None,
        head: None,
        tracked: Vec::new(),
        untracked: Vec::new(),
        ignored: Vec::new(),
        ignored_groups: Vec::new(),
        ignored_files: 0,
        ignored_bytes: 0,
        ignored_private: Vec::new(),
        submodules: Vec::new(),
        links: Vec::new(),
        unrecoverable: Vec::new(),
        recovery: Vec::new(),
        published: None,
        activities: Vec::new(),
        shared_with: Vec::new(),
        kept: Vec::new(),
        released: None,
        preview_token: None,
        expires_at_ms: None,
        guarantees: None,
    }
}

fn view(task_id: &str, task_closed: bool, state: &CopyState) -> WorktreeCopyView {
    let held = state.inventory.clone();
    let short: String = state.checkpoint.chars().take(12).collect();
    let mut unrecoverable = held.unrecoverable;
    let within = held.ignored_files;
    unrecoverable.extend(within.private.iter().map(|name| format!("private: {name}")));
    let published = state
        .published
        .as_ref()
        .map(|published| WorktreePublication {
            branch: published.branch_name().to_owned(),
            commit: published.commit.clone(),
        });
    let mut left = vec![
        format!("checkpoint {short} (refs/orcharness/checkpoints/{task_id})"),
        "the session and its history".to_owned(),
    ];
    let branches = (published.iter().map(|published| &published.branch)).chain(&held.branch);
    for branch in branches {
        let named = format!("branch {branch}");
        if !left.contains(&named) {
            left.push(named);
        }
    }
    WorktreeCopyView {
        branch: held.branch,
        head: Some(held.head),
        tracked: held.tracked,
        untracked: held.untracked,
        ignored: held.ignored,
        ignored_files: within.files(),
        ignored_bytes: within.bytes(),
        ignored_groups: (within.groups.iter().take(MAX_GROUPS))
            .map(|group| WorktreeIgnoredGroup {
                path: group.path.clone(),
                whole: group.whole,
                files: group.files,
                bytes: group.bytes,
            })
            .collect(),
        ignored_private: within.private,
        submodules: held.submodules,
        links: held.links,
        unrecoverable,
        recovery: vec![WorktreeRecoveryPoint {
            name: match (state.unapplied, &published) {
                (false, _) => format!("checkpoint {short}"),
                (true, Some(on)) => format!("checkpoint {short}, on the branch {}", on.branch),
                (true, None) => format!("checkpoint {short}, not applied to the project"),
            },
            saved: !state.unapplied || published.is_some(),
        }],
        published,
        activities: state
            .activities
            .iter()
            .map(|label| WorktreeActivity {
                kind: "operation",
                label: label.clone(),
            })
            .collect(),
        shared_with: state.shared_with.clone(),
        kept: left,
        ..empty(task_id, shown(&state.path), task_closed)
    }
}

impl HarnessHost {
    /// `harness_worktree_release_preview`: what an older client reads (`status`), and the
    /// inventory a release under its token is held to.
    pub(crate) fn preview_worktree_release(&self, task_id: &str) -> Result<Value, String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let mut open = false;
        let held = self.hold(task_id, Hold::ReleaseWorktree, |session| {
            open = session.is_some_and(|session| !session.stopped());
            Ok(())
        })?;
        let open = open || ready.prepared.hides(task_id);
        // An open session goes on taking messages while its worktree is read.
        let _held = (!open).then_some(held);
        // First: it settles a release an earlier stop left halfway, which `status` cannot see.
        let copy = ready.harness.worktree_copy(task_id);
        let status = match open {
            true => WorktreeRelease::Retained {
                reason: CLOSE_FIRST.into(),
            },
            false => ready
                .harness
                .release_worktree(task_id, true)
                .map_err(|error| error.to_string())?,
        };
        let mut answer = serde_json::to_value(status).map_err(|error| error.to_string())?;
        let copy = match copy {
            Ok(copy) => copy,
            // An older client still has its answer; a newer one finds no inventory, which is
            // never read as nothing to lose.
            Err(error) => {
                eprintln!("[orcharness] worktree of {task_id} not read for its release: {error}");
                return Ok(answer);
            }
        };
        let mut shown = match &copy {
            WorktreeCopy::Present(state) => view(task_id, !open, state),
            WorktreeCopy::Released(done) => WorktreeCopyView {
                released: Some(receipt(done.clone())),
                ..empty(task_id, shown(&done.path), !open)
            },
            WorktreeCopy::Unmanaged { path, .. } => WorktreeCopyView {
                managed: false,
                ..empty(task_id, shown(path), !open)
            },
        };
        if shown.released.is_none() {
            let permit = ready.releases.give(task_id, copy)?;
            shown.preview_token = Some(permit.token);
            shown.expires_at_ms = Some(permit.expires_at_ms);
            shown.guarantees = Some(WorktreeReleaseGuarantees {
                exclusive: true,
                revalidated: true,
                keeps_on_drift: true,
            });
        }
        let copy = serde_json::to_value(shown).map_err(|error| error.to_string())?;
        if let (Value::Object(answer), Value::Object(copy)) = (&mut answer, copy) {
            answer.extend(copy);
        }
        Ok(answer)
    }

    /// `harness_worktree_release` under the token of a preview. An answer that keeps the
    /// worktree says it is untouched; an error says nothing of it: preview again.
    /// `discard_ignored`: the ignored files that preview showed go with it.
    pub(crate) fn release_previewed_worktree(
        &self,
        task_id: &str,
        token: &str,
        discard_ignored: bool,
    ) -> Result<WorktreeReleaseReply, String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let mut open = false;
        let deadline = Instant::now() + RELEASE_WAIT;
        let _held = loop {
            let held = self.hold(task_id, Hold::ReleaseWorktree, |session| {
                open = session.is_some_and(|session| !session.stopped());
                Ok(())
            });
            match held {
                Ok(held) => break held,
                // The same request sent again, the first one still at work: "kept" would not be
                // true, and its receipt comes.
                Err(refusal) if refusal == Hold::ReleaseWorktree.refusal(task_id) => {
                    if Instant::now() >= deadline {
                        return Err(refusal);
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(refusal) => return Ok(kept(WorktreeKeptReason::Busy, refusal)),
            }
        };
        let digest = digest(token);
        // Asked again, its answer lost: this host may have been started since.
        let done = ready
            .harness
            .released_under(task_id, &digest)
            .map_err(|error| error.to_string())?;
        if let Some(done) = done {
            return Ok(WorktreeReleaseReply::Released(receipt(done)));
        }
        let permit = match ready.releases.find(token) {
            Some(permit) if permit.task_id != task_id => {
                return Ok(kept(
                    WorktreeKeptReason::Changed,
                    "this preview is of another session",
                ))
            }
            Some(permit) if !permit.ended() => permit,
            Some(_) => {
                return Ok(kept(
                    WorktreeKeptReason::Expired,
                    "this preview is too old: preview again",
                ))
            }
            None => {
                return Ok(kept(
                    WorktreeKeptReason::Expired,
                    "this host does not know this preview: preview again",
                ))
            }
        };
        if open || ready.prepared.hides(task_id) {
            return Ok(kept(WorktreeKeptReason::NotClosed, CLOSE_FIRST));
        }
        let seen = match &permit.seen {
            WorktreeCopy::Present(seen) => seen,
            WorktreeCopy::Unmanaged { reason, .. } => {
                return Ok(kept(WorktreeKeptReason::NotManaged, reason))
            }
            WorktreeCopy::Released(_) => return Err("a released worktree has no preview".into()),
        };
        let released = ready
            .harness
            .release_copy(task_id, seen, discard_ignored, &digest)
            .map_err(|error| error.to_string())?;
        Ok(match released {
            CopyRelease::Released(done) => {
                ready.releases.forget(task_id);
                WorktreeReleaseReply::Released(receipt(done))
            }
            CopyRelease::Kept(reason, detail) => kept(
                match reason {
                    Kept::Changed => WorktreeKeptReason::Changed,
                    Kept::Busy => WorktreeKeptReason::Busy,
                    Kept::Shared => WorktreeKeptReason::Shared,
                    Kept::NotManaged => WorktreeKeptReason::NotManaged,
                    Kept::Unrecoverable => WorktreeKeptReason::Unrecoverable,
                },
                detail,
            ),
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use orcharness_kernel_core::engine::ScriptedEngine;
    use orcharness_kernel_core::flags::{write_file, Flag};
    use orcharness_kernel_core::harness::Harness;
    use serde_json::json;
    use std::path::PathBuf;
    use std::process::Command;

    const TASK: &str = "desk-release-1";
    const PREVIEW: &str = "harness_worktree_release_preview";
    const RELEASE: &str = "harness_worktree_release";

    /// A repository and a closed session on it, its one turn applied to the project.
    struct Setup {
        dir: tempfile::TempDir,
        repo: PathBuf,
        data: PathBuf,
        worktree: PathBuf,
        host: HarnessHost,
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    impl Setup {
        fn new() -> Option<Self> {
            orcharness_kernel_sandbox::testing::backend_or_skip()?;
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path().join("repo");
            std::fs::create_dir(&repo).unwrap();
            std::fs::write(repo.join("a.txt"), "a\n").unwrap();
            std::fs::write(repo.join(".gitignore"), "cache/\n").unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            git(&repo, &["add", "."]);
            git(&repo, &["commit", "-q", "-m", "init"]);
            let data = dir.path().join("data");
            std::fs::create_dir(&data).unwrap();
            write_file(&data, Flag::ChangesPublish, Some(true)).unwrap();
            let host = HarnessHost::open(data.clone());
            let setup = Self {
                worktree: data.join("worktrees").join(TASK),
                dir,
                repo,
                data,
                host,
            };
            setup.session(TASK);
            setup.host.apply_changes(TASK).unwrap();
            Some(setup)
        }

        fn harness(&self) -> &Harness {
            &self.host.ready_ref().unwrap().harness
        }

        /// A session closed after one turn that wrote a file.
        fn session(&self, task: &str) {
            let mut opened = self
                .harness()
                .create_task(&self.repo, task, "HEAD")
                .unwrap();
            let written = opened.worktree.path.join(format!("{task}.txt"));
            std::fs::write(written, "by the turn\n").unwrap();
            let mut engine = ScriptedEngine::from_cells::<&str>(&[]);
            self.harness()
                .run_turn(&mut opened, "Write", &mut engine)
                .unwrap();
            self.harness().close_task(opened).unwrap();
        }

        /// The next process on the same data folder.
        fn restarted(self) -> Self {
            let Self {
                dir,
                repo,
                data,
                worktree,
                host,
            } = self;
            drop(host);
            Self {
                host: HarnessHost::open(data.clone()),
                dir,
                repo,
                data,
                worktree,
            }
        }

        fn call(&self, method: &str, params: Value) -> Value {
            crate::rpc::dispatch(&self.host, method, params).unwrap()
        }

        fn preview(&self) -> Value {
            self.call(PREVIEW, json!({ "taskId": TASK }))
        }

        fn token(&self) -> Value {
            self.preview()["previewToken"].clone()
        }

        fn release(&self, token: &Value) -> Value {
            self.call(RELEASE, json!({ "taskId": TASK, "previewToken": token }))
        }

        fn release_giving_up(&self, task: &str, token: &Value) -> Value {
            let call = json!({ "taskId": task, "previewToken": token, "discardIgnored": true });
            self.call(RELEASE, call)
        }

        fn registered(&self) -> bool {
            git(&self.repo, &["worktree", "list", "--porcelain"]).contains(TASK)
        }

        /// Kept for `reason`, said with `detail`, and there as before.
        fn kept(&self, token: &Value, reason: &str, detail: &str) {
            self.kept_by(self.release(token), reason, detail);
        }

        /// The same, the user giving up the ignored files.
        fn kept_giving_up(&self, token: &Value, reason: &str, detail: &str) {
            self.kept_by(self.release_giving_up(TASK, token), reason, detail);
        }

        fn kept_by(&self, answer: Value, reason: &str, detail: &str) {
            assert_eq!(answer["outcome"], "kept", "{answer}");
            assert_eq!(answer["reason"], reason, "{answer}");
            let said = answer["detail"].as_str().unwrap();
            assert!(said.contains(detail), "{said}");
            assert!(self.worktree.is_dir() && self.registered());
            let aside = self
                .data
                .join("worktrees")
                .join(format!(".releasing-{TASK}"));
            assert!(!aside.exists());
        }
    }

    /// The contract, whole: a clean worktree goes, and its receipt is the same however and
    /// whenever it is read again; reopened, the session finds its files.
    #[test]
    fn a_clean_worktree_is_released_and_its_receipt_read_again() {
        let Some(setup) = Setup::new() else { return };
        let status = setup.call("harness_status", Value::Null);
        assert_eq!(status["worktreeReleaseProtocol"], 1);
        let seen = setup.preview();
        // What an older client reads is still there.
        assert_eq!(seen["status"], "ready", "{seen}");
        assert_eq!(seen["taskId"], TASK);
        assert_eq!(
            (&seen["managed"], &seen["taskClosed"]),
            (&json!(true), &json!(true))
        );
        for list in [
            "tracked",
            "untracked",
            "ignored",
            "submodules",
            "links",
            "unrecoverable",
            "activities",
            "sharedWith",
        ] {
            assert_eq!(seen[list], json!([]), "{list}");
        }
        assert_eq!(seen["recovery"][0]["saved"], true);
        assert_eq!(seen["head"], git(&setup.repo, &["rev-parse", "HEAD"]));
        assert_eq!(
            (&seen["branch"], &seen["released"]),
            (&Value::Null, &Value::Null)
        );
        assert_eq!(
            seen["guarantees"],
            json!({ "exclusive": true, "revalidated": true, "keepsOnDrift": true })
        );
        assert!(seen["expiresAtMs"].as_i64().unwrap() > now_ms());
        assert!(setup.worktree.is_dir(), "a preview removes nothing");

        let token = &seen["previewToken"];
        let done = setup.release(token);
        assert_eq!(done["outcome"], "released", "{done}");
        assert_eq!(done["path"], seen["path"]);
        assert!(!setup.worktree.exists() && !setup.registered());
        // The answer lost, the same request again; then a preview; then from another host.
        assert_eq!(setup.release(token), done);
        let receipt = json!({
            "receipt": done["receipt"], "path": done["path"], "checkpoint": done["checkpoint"],
        });
        let again = setup.preview();
        assert_eq!(again["released"], receipt);
        assert_eq!(again["status"], "released");
        assert!(again.get("previewToken").is_none() && again.get("guarantees").is_none());
        let setup = setup.restarted();
        assert_eq!(setup.release(token), done);
        assert_eq!(setup.preview()["released"], receipt);

        let reopened = setup.harness().reopen_task(TASK).unwrap().task;
        let written = setup.worktree.join(format!("{TASK}.txt"));
        assert_eq!(std::fs::read_to_string(&written).unwrap(), "by the turn\n");
        setup.harness().close_task(reopened).unwrap();
        // Made again: the former release says nothing of this one.
        setup.kept(token, "expired", "preview again");
        assert_eq!(setup.preview()["released"], Value::Null);
        let second = setup.release(&setup.token());
        assert_eq!(second["outcome"], "released");
        assert_ne!(second["receipt"], done["receipt"]);
    }

    #[test]
    fn a_file_created_after_the_preview_keeps_the_worktree_and_is_named() {
        let Some(setup) = Setup::new() else { return };
        let token = setup.token();
        let late = setup.worktree.join("late notes.txt");
        std::fs::write(&late, "work").unwrap();
        setup.kept(&token, "changed", "new, untracked: late notes.txt");
        assert_eq!(std::fs::read_to_string(&late).unwrap(), "work");
        // Seen, it still holds the worktree: nothing else has it.
        let seen = setup.preview();
        assert_eq!(seen["untracked"], json!(["late notes.txt"]));
        setup.kept(&seen["previewToken"], "unrecoverable", "late notes.txt");
        // Gone, the worktree is what the first preview showed.
        std::fs::remove_file(&late).unwrap();
        assert_eq!(setup.release(&token)["outcome"], "released");
    }

    /// Whatever kind of work appears after the preview.
    #[test]
    fn no_kind_of_work_is_lost_to_a_release() {
        let Some(setup) = Setup::new() else { return };
        let at = |name: &str| setup.worktree.join(name);
        let base = git(&setup.repo, &["rev-parse", "HEAD"]);
        // What the answer says, the work, and what makes it safe or undoes it.
        type Case<'a> = (&'a str, &'a dyn Fn(), &'a dyn Fn());
        let cases: [Case; 6] = [
            (
                "new, modified: a.txt",
                &|| std::fs::write(at("a.txt"), "changed").unwrap(),
                &|| std::fs::write(at("a.txt"), "a\n").unwrap(),
            ),
            (
                "new, modified: a.txt",
                &|| std::fs::remove_file(at("a.txt")).unwrap(),
                &|| std::fs::write(at("a.txt"), "a\n").unwrap(),
            ),
            (
                "new, ignored: cache/",
                &|| {
                    std::fs::create_dir(at("cache")).unwrap();
                    std::fs::write(at("cache/model.bin"), "hours of work").unwrap();
                },
                &|| std::fs::remove_dir_all(at("cache")).unwrap(),
            ),
            (
                "link: data -> /elsewhere",
                &|| std::os::unix::fs::symlink("/elsewhere", at("data")).unwrap(),
                &|| std::fs::remove_file(at("data")).unwrap(),
            ),
            (
                "nowhere else: commit",
                &|| {
                    std::fs::write(at("a.txt"), "committed").unwrap();
                    git(&setup.worktree, &["commit", "-q", "-am", "mine"]);
                    // Its files are the former ones again: the commit alone is at stake.
                    git(&setup.worktree, &["reset", "-q", "--soft", &base]);
                    git(&setup.worktree, &["reset", "-q"]);
                    std::fs::write(at("a.txt"), "a\n").unwrap();
                },
                // Held by a branch, it survives the worktree.
                &|| {
                    let log = ["log", "-g", "-1", "--grep=mine", "--format=%H"];
                    let lost = git(&setup.worktree, &log);
                    git(&setup.repo, &["branch", "kept", &lost]);
                },
            ),
            (
                "in use: a git command holds the index",
                &|| std::fs::write(admin(&setup).join("index.lock"), "").unwrap(),
                &|| std::fs::remove_file(admin(&setup).join("index.lock")).unwrap(),
            ),
        ];
        let token = setup.token();
        for (said, work, end) in cases {
            work();
            setup.kept(&token, "changed", said);
            end();
        }
        let done = setup.release(&token);
        assert_eq!(done["outcome"], "released", "{done}");
        assert_eq!(git(&setup.repo, &["show", "kept:a.txt"]), "committed");
    }

    fn admin(setup: &Setup) -> PathBuf {
        setup.repo.join(".git/worktrees").join(TASK)
    }

    /// What the preview shows is enough to say no: ignored files and changes not applied are
    /// among what would be lost.
    #[test]
    fn what_a_preview_shows_as_lost_keeps_the_worktree_even_unchanged() {
        let Some(setup) = Setup::new() else { return };
        std::fs::create_dir(setup.worktree.join("cache")).unwrap();
        std::fs::write(setup.worktree.join("cache/model.bin"), "x").unwrap();
        let seen = setup.preview();
        assert_eq!(seen["status"], "retained");
        assert_eq!(seen["ignored"], json!(["cache/"]));
        // Not lost against the user's will: only the release may give them up.
        assert_eq!(seen["unrecoverable"], json!([]));
        setup.kept(&seen["previewToken"], "unrecoverable", "ignored: cache/");
        std::fs::remove_dir_all(setup.worktree.join("cache")).unwrap();

        let other = "desk-release-2";
        setup.session(other);
        let seen = setup.call(PREVIEW, json!({ "taskId": other }));
        assert_eq!(seen["recovery"][0]["saved"], false);
        let answer = setup.call(
            RELEASE,
            json!({ "taskId": other, "previewToken": seen["previewToken"] }),
        );
        assert_eq!(answer["reason"], "unrecoverable", "{answer}");
        assert!(setup.data.join("worktrees").join(other).is_dir());
    }

    /// Dependencies and builds, which every worktree has: shown with their size, they go when
    /// the user says so, and only as they were shown.
    #[test]
    fn ignored_files_go_only_when_given_up_and_as_they_were_shown() {
        let Some(setup) = Setup::new() else { return };
        let write = |name: &str, content: &str| {
            let path = setup.worktree.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        write("cache/modules/a/index.js", "12345");
        write("cache/modules/b/index.js", "123");
        write("src/cache/x.bin", "1");
        let seen = setup.preview();
        assert_eq!(
            seen["ignoredGroups"],
            json!([
                { "path": "cache/", "whole": true, "files": 2, "bytes": 8 },
                { "path": "src/cache/", "whole": true, "files": 1, "bytes": 1 },
            ])
        );
        assert_eq!(
            (&seen["ignoredFiles"], &seen["ignoredBytes"]),
            (&json!(3), &json!(9))
        );
        assert_eq!(
            (&seen["ignoredPrivate"], &seen["links"]),
            (&json!([]), &json!([]))
        );
        let token = &seen["previewToken"];
        setup.kept(token, "unrecoverable", "removed only with discardIgnored");

        // Git says the same of `cache/`: what is in it is not.
        write("cache/modules/late.js", "work");
        setup.kept_giving_up(token, "changed", "new, ignored: cache/modules/late.js");
        std::fs::remove_file(setup.worktree.join("cache/modules/late.js")).unwrap();
        write("cache/modules/b/index.js", "changed");
        setup.kept_giving_up(
            token,
            "changed",
            "changed, ignored: cache/modules/b/index.js",
        );
        std::fs::remove_dir_all(setup.worktree.join("src/cache")).unwrap();
        setup.kept_giving_up(token, "changed", "gone, ignored: 1 files");

        // Without a preview, nobody was shown what would go.
        let untied = json!({ "taskId": TASK, "discardIgnored": true });
        let refused = crate::rpc::dispatch(&setup.host, RELEASE, untied).unwrap_err();
        assert!(refused.contains("previewToken"), "{refused}");
        assert!(setup.worktree.is_dir());
        // Another file still holds it: the option gives up nothing else.
        let token = setup.token();
        write("notes.txt", "work");
        setup.kept_giving_up(&setup.token(), "unrecoverable", "untracked: notes.txt");
        std::fs::remove_file(setup.worktree.join("notes.txt")).unwrap();
        let done = setup.release_giving_up(TASK, &token);
        assert_eq!(done["outcome"], "released", "{done}");
        assert!(!setup.worktree.exists() && !setup.registered());
        let events = setup.harness().journal().task_events(TASK).unwrap();
        let released = events.iter().find(|e| e.kind == "task.worktree_released");
        assert_eq!(
            released.unwrap().payload["discardedIgnored"],
            json!({ "files": 2, "bytes": 12 })
        );
    }

    /// The rule that masks the values of these files, at any depth.
    #[test]
    fn a_private_ignored_file_always_keeps_the_worktree() {
        let Some(setup) = Setup::new() else { return };
        std::fs::write(
            setup.repo.join(".git/info/exclude"),
            ".env*\n*.key\nnode_modules/\nlocal/\n",
        )
        .unwrap();
        let write = |name: &str| {
            let path = setup.worktree.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "TOKEN=x").unwrap();
        };
        // Nobody's: a package's own, and a template.
        write("node_modules/pkg/test/.env");
        write("node_modules/pkg/test/server.key");
        write(".env.example");
        let free = setup.preview();
        assert_eq!(free["ignoredPrivate"], json!([]));
        for name in [
            ".env",
            "deploy/prod/server.key",
            "local/deep/er/.env.production",
        ] {
            write(name);
            let seen = setup.preview();
            assert_eq!(seen["ignoredPrivate"], json!([name]));
            assert_eq!(seen["unrecoverable"], json!([format!("private: {name}")]));
            setup.kept_giving_up(&seen["previewToken"], "unrecoverable", name);
            assert!(setup.worktree.join(name).exists());
            // And one that appeared since a preview that showed none.
            setup.kept_giving_up(&free["previewToken"], "changed", name);
            std::fs::remove_file(setup.worktree.join(name)).unwrap();
        }
        let done = setup.release_giving_up(TASK, &setup.token());
        assert_eq!(done["outcome"], "released", "{done}");
    }

    /// Work that a branch holds with the very same files is found again without the session.
    #[test]
    fn work_published_on_a_branch_lets_the_worktree_go() {
        let Some(setup) = Setup::new() else { return };
        let origin = setup.dir.path().join("origin.git");
        git(
            &setup.repo,
            &["init", "-q", "--bare", origin.to_str().unwrap()],
        );
        git(
            &setup.repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        let task = "desk-release-2";
        setup.session(task);
        let preview = || setup.call(PREVIEW, json!({ "taskId": task }));
        let release =
            |token: &Value| setup.call(RELEASE, json!({ "taskId": task, "previewToken": token }));
        let before = preview();
        assert_eq!(
            (&before["published"], &before["recovery"][0]["saved"]),
            (&Value::Null, &json!(false))
        );
        let call = json!({ "taskId": task, "branch": "feature" });
        let published = setup.call("harness_publish_changes", call);
        // Published since: no more what the first preview showed.
        let answer = release(&before["previewToken"]);
        assert_eq!(
            (&answer["reason"], &answer["detail"]),
            (&json!("changed"), &json!("its work was published"))
        );

        let seen = preview();
        assert_eq!(
            seen["status"], "retained",
            "what an older client reads is unchanged"
        );
        assert_eq!(
            seen["published"],
            json!({ "branch": "orcharness/feature", "commit": published["commit"] })
        );
        assert_eq!(seen["recovery"][0]["saved"], true);
        let kept = seen["kept"].as_array().unwrap();
        assert!(kept.contains(&json!("branch orcharness/feature")), "{seen}");

        // The local branch goes, the one pushed remains; then none is left.
        git(&setup.repo, &["branch", "-q", "-D", "orcharness/feature"]);
        let answer = release(&seen["previewToken"]);
        assert_eq!(answer["reason"], "changed", "{answer}");
        assert!(answer["detail"]
            .as_str()
            .unwrap()
            .contains("orcharness/feature"));
        let remote = preview();
        assert_eq!(remote["published"]["branch"], "origin/orcharness/feature");
        let tracking = "refs/remotes/origin/orcharness/feature";
        git(&setup.repo, &["update-ref", "-d", tracking]);
        assert_eq!(release(&remote["previewToken"])["reason"], "changed");
        let none = preview();
        assert_eq!(none["published"], Value::Null);
        let answer = release(&none["previewToken"]);
        assert_eq!(answer["reason"], "unrecoverable", "{answer}");
        assert!(setup.data.join("worktrees").join(task).is_dir());

        let commit = published["commit"].as_str().unwrap();
        git(&setup.repo, &["update-ref", tracking, commit]);
        let done = release(&preview()["previewToken"]);
        assert_eq!(done["outcome"], "released", "{done}");
        // And the session still finds its files.
        let reopened = setup.harness().reopen_task(task).unwrap().task;
        assert!(reopened.worktree.path.join(format!("{task}.txt")).exists());
        setup.harness().close_task(reopened).unwrap();
    }

    /// Committed by the user in the worktree, on a branch: the same, as long as the commit
    /// holds what the last turn left.
    #[test]
    fn work_committed_on_a_branch_there_counts_only_with_the_same_files() {
        let Some(setup) = Setup::new() else { return };
        let task = "desk-release-2";
        setup.session(task);
        let worktree = setup.data.join("worktrees").join(task);
        let preview = || setup.call(PREVIEW, json!({ "taskId": task }));
        let release =
            |token: &Value| setup.call(RELEASE, json!({ "taskId": task, "previewToken": token }));
        git(&worktree, &["add", "-A"]);
        git(&worktree, &["commit", "-q", "-m", "mine"]);
        // Detached: no branch reaches it.
        let seen = preview();
        assert_eq!(seen["published"], Value::Null);
        assert_eq!(release(&seen["previewToken"])["outcome"], "kept");
        git(&worktree, &["switch", "-q", "-c", "mine"]);
        // A branch, but with other files than the checkpoint: one of them is nowhere else.
        std::fs::write(worktree.join("a.txt"), "other").unwrap();
        git(&worktree, &["commit", "-q", "-am", "more"]);
        std::fs::write(worktree.join("a.txt"), "a\n").unwrap();
        let seen = preview();
        assert_eq!(seen["published"], Value::Null);
        assert_eq!(release(&seen["previewToken"])["outcome"], "kept");
        git(&worktree, &["commit", "-q", "-am", "back"]);
        let seen = preview();
        assert_eq!(seen["published"]["branch"], "mine", "{seen}");
        assert_eq!(
            (&seen["branch"], &seen["activities"]),
            (&json!("mine"), &json!([]))
        );
        let done = release(&seen["previewToken"]);
        assert_eq!(done["outcome"], "released", "{done}");
        let name = format!("mine:{task}.txt");
        assert_eq!(git(&setup.repo, &["show", &name]), "by the turn");
    }

    #[test]
    fn a_token_of_another_session_ended_or_unknown_is_refused() {
        let Some(setup) = Setup::new() else { return };
        let other = "desk-release-2";
        setup.session(other);
        let foreign = setup.call(PREVIEW, json!({ "taskId": other }))["previewToken"].clone();
        setup.kept(&foreign, "changed", "another session");
        setup.kept(&json!("00"), "expired", "does not know this preview");
        setup.kept(&json!(""), "expired", "does not know this preview");
        let permits = &setup.host.ready_ref().unwrap().releases;
        // By the clock of the machine, then by the time that went by.
        for ended in [true, false] {
            let token = setup.token();
            for permit in permits.all().iter_mut().filter(|p| p.token == token) {
                match ended {
                    true => permit.expires_at_ms = now_ms() - 1,
                    false => permit.until = Instant::now(),
                }
            }
            setup.kept(&token, "expired", "too old");
        }
        // The tokens of a process end with it.
        let token = setup.token();
        let setup = setup.restarted();
        setup.kept(&token, "expired", "does not know this preview");
        assert_eq!(setup.release(&setup.token())["outcome"], "released");
    }

    #[test]
    fn previews_are_bounded_and_the_oldest_ends_first() {
        let permits = Permits::default();
        let copy = || WorktreeCopy::Unmanaged {
            path: PathBuf::new(),
            reason: String::new(),
        };
        let first = permits.give("desk-a", copy()).unwrap().token;
        let second = permits.give("desk-b", copy()).unwrap().token;
        for _ in 0..MAX_TOKENS - 1 {
            permits.give("desk-c", copy()).unwrap();
        }
        assert!(permits.find(&first).is_none() && permits.find(&second).is_some());
        assert_eq!(permits.all().len(), MAX_TOKENS);
        permits.forget("desk-c");
        assert_eq!(permits.all().len(), 1);
    }

    /// A turn that starts after the preview, or one a stop cut: the worktree is in use.
    // The scripted open session does not exist in the build of the SSH server.
    #[cfg(not(feature = "server"))]
    #[test]
    fn a_running_or_unfinished_turn_keeps_the_worktree() {
        let Some(setup) = Setup::new() else { return };
        let token = setup.token();
        let running = crate::session::Session::reset_fixture(setup.data.clone(), TASK, None);
        setup.host.sessions().unwrap().insert(TASK.into(), running);
        setup.kept(&token, "not_closed", "close the session");
        let seen = setup.preview();
        assert_eq!(
            (&seen["status"], &seen["taskClosed"]),
            (&json!("retained"), &json!(false))
        );
        assert!(
            setup.host.refuse_held(TASK).is_ok(),
            "an open session is not held by its preview"
        );
        setup.host.close(TASK).unwrap();
        while !setup.host.sessions().unwrap()[TASK].stopped() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let journal = setup.harness().journal();
        journal
            .append(TASK, Some(2), "turn.started", json!({}))
            .unwrap();
        setup.kept(&token, "changed", "a turn that did not end");
        let seen = setup.preview();
        assert_eq!(seen["activities"][0]["kind"], "operation");
        setup.kept(&seen["previewToken"], "busy", "a turn that did not end");
        journal
            .append(TASK, Some(2), "turn.interrupted", json!({}))
            .unwrap();
        // Another operation on the session: said, not waited for.
        let held = setup.host.hold(TASK, Hold::Publish, |_| Ok(())).unwrap();
        setup.kept(&token, "busy", "being published");
        drop(held);
        assert_eq!(setup.release(&token)["outcome"], "released");
    }

    /// The same request twice at once: one removal, and its receipt for both.
    #[test]
    fn simultaneous_releases_under_one_token_get_one_receipt() {
        let Some(setup) = Setup::new() else { return };
        let token = setup.token();
        let gate = std::sync::Barrier::new(4);
        let answers: Vec<_> = std::thread::scope(|scope| {
            let calls: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        gate.wait();
                        setup.release(&token)
                    })
                })
                .collect();
            calls.into_iter().map(|call| call.join().unwrap()).collect()
        });
        assert_eq!(answers[0]["outcome"], "released");
        assert!(
            answers.iter().all(|answer| *answer == answers[0]),
            "{answers:?}"
        );
        let events = setup.harness().journal().task_events(TASK).unwrap();
        let removed = events.iter().filter(|e| e.kind == "task.worktree_released");
        assert_eq!(removed.count(), 1);
    }

    /// The user's own folder is never at stake, whatever is asked.
    #[test]
    fn a_session_in_place_is_never_released() {
        let Some(setup) = Setup::new() else { return };
        let folder = setup.dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("mine.txt"), "mine").unwrap();
        let task = "desk-in-place";
        let opened = setup
            .harness()
            .create_task_in_folder(&folder, task)
            .unwrap();
        setup.harness().close_task(opened).unwrap();
        let seen = setup.call(PREVIEW, json!({ "taskId": task }));
        assert_eq!(
            (&seen["managed"], &seen["status"]),
            (&json!(false), &json!("retained"))
        );
        for token in [&seen["previewToken"], &json!("00")] {
            let answer = setup.call(RELEASE, json!({ "taskId": task, "previewToken": token }));
            assert_eq!(answer["outcome"], "kept", "{answer}");
        }
        let answer = setup.call(
            RELEASE,
            json!({ "taskId": task, "previewToken": seen["previewToken"] }),
        );
        assert_eq!(answer["reason"], "not_managed");
        assert_eq!(
            std::fs::read_to_string(folder.join("mine.txt")).unwrap(),
            "mine"
        );
    }

    /// A host killed during a release, before it was journaled as done: the worktree was not
    /// checked for good yet, and comes back with whatever it holds. After: it goes.
    #[test]
    fn a_release_cut_halfway_is_taken_back_or_ended_by_the_next_host() {
        let Some(setup) = Setup::new() else { return };
        let token = setup.token();
        let aside = setup
            .data
            .join("worktrees")
            .join(format!(".releasing-{TASK}"));
        let payload = |setup: &Setup| {
            json!({
                "checkpoint": git(&setup.repo, &[
                    "rev-parse", &format!("refs/orcharness/checkpoints/{TASK}"),
                ]),
                "path": setup.worktree, "tokenDigest": digest(token.as_str().unwrap()),
            })
        };
        let journal = setup.harness().journal();
        journal
            .append(TASK, None, "task.worktree_release_started", payload(&setup))
            .unwrap();
        std::fs::write(setup.worktree.join("late.txt"), "work").unwrap();
        std::fs::rename(&setup.worktree, &aside).unwrap();

        let setup = setup.restarted();
        assert!(!aside.exists() && setup.registered());
        let late = setup.worktree.join("late.txt");
        assert_eq!(std::fs::read_to_string(&late).unwrap(), "work");
        let seen = setup.preview();
        assert_eq!(
            (&seen["released"], &seen["untracked"]),
            (&Value::Null, &json!(["late.txt"]))
        );
        std::fs::remove_file(late).unwrap();

        let journal = setup.harness().journal();
        for kind in ["task.worktree_release_started", "task.worktree_released"] {
            journal.append(TASK, None, kind, payload(&setup)).unwrap();
        }
        std::fs::rename(&setup.worktree, &aside).unwrap();
        let setup = setup.restarted();
        assert!(!aside.exists() && !setup.registered() && !setup.worktree.exists());
        // The client whose answer the stop took reads what happened.
        let done = setup.release(&token);
        assert_eq!(done["outcome"], "released");
        assert_eq!(setup.preview()["released"]["receipt"], done["receipt"]);
        let reopened = setup.harness().reopen_task(TASK).unwrap().task;
        assert!(setup.worktree.join(format!("{TASK}.txt")).exists());
        setup.harness().close_task(reopened).unwrap();
    }
}
