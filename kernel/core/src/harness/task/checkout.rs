//! A linked task's public checkpoints do not identify the directory that
//! currently holds its uncommitted changes. Bind that directory when Git
//! creates it. A read must never reopen a task or adopt an existing checkout.

use crate::harness::Harness;
use orcharness_kernel_git::{self as git, Worktree};
use orcharness_kernel_platform::canonicalize;
use orcharness_kernel_sandbox::{linked_directories, linked_repository};
use orcharness_kernel_store::journal::Event;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Binding {
    origin: String,
    common: String,
    folder: String,
    admin: String,
}

#[cfg(unix)]
fn identity(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let m = path.symlink_metadata().ok()?;
    let birth = m
        .created()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    (m.is_dir() && m.ino() != 0 && !birth.is_zero() && canonicalize(path).ok()? == path)
        .then(|| format!("{}:{}:{}", m.dev(), m.ino(), birth.as_nanos()))
}

#[cfg(not(unix))]
fn identity(_: &Path) -> Option<String> {
    None
}

fn binding(origin: &Path, folder: &Path, common: &Path) -> Option<(Binding, PathBuf)> {
    let origin_id = identity(origin)?;
    let common_id = identity(common)?;
    let folder_id = identity(folder)?;
    let repo = origin.join(".git");
    if repo != common && linked_repository(origin).as_deref() != Some(common) {
        return None;
    }
    let (shared, admin) = linked_directories(folder)?;
    if shared != common {
        return None;
    }
    let binding = Binding {
        origin: origin_id,
        common: common_id,
        folder: folder_id,
        admin: identity(&admin)?,
    };
    Some((binding, admin))
}

/// This optional proof never makes a previously supported project unstartable.
pub(in crate::harness) fn record(payload: &mut Value, worktree: &Worktree, common: &Path) {
    if let Some((binding, _)) = binding(&worktree.repo, &worktree.path, common) {
        payload["checkoutIdentity"] = json!(binding);
    }
}

/// A checked linked worktree at the time of this read.
#[derive(Debug, PartialEq, Eq)]
pub struct CheckedWorktree {
    /// Sequence of the task creation.
    pub created: i64,
    /// Timestamp of the task creation.
    pub created_ms: i64,
    /// Sequence of the checkout creation.
    pub generation: i64,
    /// The project the task started from.
    pub origin: String,
    /// The task's checkout.
    pub folder: String,
    /// Its own verified Git administration directory.
    pub admin_dir: String,
    /// Identity of the checkout directory.
    pub identity: String,
}

impl Harness {
    fn checkout_events(&self, id: &str) -> Option<(Event, Event)> {
        let journal = self.journal();
        let [created]: [Event; 1] = journal
            .task_events_matching(id, "task.created")
            .ok()?
            .try_into()
            .ok()?;
        let mut current = created.clone();
        let mut releasing = false;
        for event in journal.task_events_matching(id, "task.worktree_*").ok()? {
            if event.seq <= created.seq {
                return None;
            }
            match event.kind.as_str() {
                "task.worktree_release_started" | "task.worktree_released" => releasing = true,
                "task.worktree_release_cancelled" if releasing => releasing = false,
                "task.worktree_recreated" if releasing => {
                    current = event;
                    releasing = false;
                }
                _ => return None,
            }
        }
        (!releasing).then_some((created, current))
    }

    /// Only Kernel-created, still bound linked worktrees can be read locally.
    /// A release, even an interrupted one, revokes the proof immediately.
    pub fn checked_worktree(&self, id: &str) -> Option<CheckedWorktree> {
        git::validate_task_id(id).ok()?;
        let events = self.checkout_events(id)?;
        let (created, checkout) = &events;
        let p = &created.payload;
        if created.seq <= 0
            || created.ts_ms <= 0
            || p["inPlace"] != false
            || p.get("gitDir") != Some(&Value::Null)
            || p["checkpointRef"] != format!("refs/orcharness/checkpoints/{id}")
        {
            return None;
        }
        let origin = Path::new(p["repo"].as_str()?);
        let common = Path::new(p["commonDir"].as_str()?);
        let folder = Path::new(p["worktree"].as_str()?);
        let slot = canonicalize(&self.config.data_dir)
            .ok()?
            .join("worktrees")
            .join(id);
        if folder != slot || folder == origin {
            return None;
        }
        let first: Binding = serde_json::from_value(p.get("checkoutIdentity")?.clone()).ok()?;
        let recorded: Binding =
            serde_json::from_value(checkout.payload.get("checkoutIdentity")?.clone()).ok()?;
        if first.origin != recorded.origin || first.common != recorded.common {
            return None;
        }
        let (actual, admin) = binding(origin, folder, common)?;
        if actual != recorded || self.checkout_events(id)? != events {
            return None;
        }
        Some(CheckedWorktree {
            created: created.seq,
            created_ms: created.ts_ms,
            generation: checkout.seq,
            origin: origin.to_str()?.into(),
            folder: folder.to_str()?.into(),
            admin_dir: admin.to_str()?.into(),
            identity: actual.folder,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use crate::harness::task::linked_git::tests::Fixture;
    use crate::harness::{Identity, WorktreeReader};
    use crate::permissions::PermissionMode;
    use std::fs;

    #[test]
    fn worktree_reader_is_a_plan_kernel_not_a_second_owner() {
        let Some(f) = Fixture::new() else { return };
        let h = &f.harness;
        let project = f.project("project");
        let owner = h.create_task(&project, "owner", "HEAD").unwrap();
        let checkout = owner.worktree.path.clone();
        let proof = h.checked_worktree("owner").unwrap();
        let read = WorktreeReader {
            task_id: owner.id.clone(),
            created: proof.created,
            generation: proof.generation,
            identity: proof.identity,
        };
        let file = checkout.join("sillon.txt");
        fs::write(&file, "LIN\nCHANVRE").unwrap();
        let private = f.root.join("data/sessions/side");
        fs::create_dir_all(&private).unwrap();
        let start = |folder: &std::path::Path, reader| {
            h.create_worktree_reader(folder, "side", Identity::default(), reader)
        };
        assert!(start(&project, read.clone()).is_err());
        assert!(start(&checkout, read.clone()).is_err());
        for mismatch in [
            WorktreeReader {
                created: 0,
                ..read.clone()
            },
            WorktreeReader {
                generation: read.generation + 1,
                ..read.clone()
            },
            WorktreeReader {
                identity: "other".into(),
                ..read.clone()
            },
            WorktreeReader {
                task_id: "side".into(),
                ..read.clone()
            },
        ] {
            assert!(start(&private, mismatch).is_err());
        }
        assert!(h.journal().task_events("side").unwrap().is_empty());
        let mut side = start(&private, read).unwrap();
        assert_eq!(side.worktree.path, private);
        assert_eq!(side.kernel.config.worktree, checkout);
        assert_eq!(side.mode(), PermissionMode::Plan);
        assert!(side.is_worktree_reader());
        assert!(!side
            .kernel
            .config
            .helpers
            .iter()
            .any(|name| name == "rlm_jobs"));
        assert!(side.enable_code_mode().is_err());
        assert!(h.set_mode(&mut side, PermissionMode::Auto).is_err());
        assert_eq!(
            f.cell(
                &mut side,
                "[m['path'] for m in orcharness.grep('CHANVRE').matches]"
            ),
            "['sillon.txt']"
        );
        assert_eq!(
            f.cell(&mut side, "open('sillon.txt').read()"),
            "'LIN\\nCHANVRE'"
        );
        assert_eq!(f.cell(&mut side, "try:\n    open('sillon.txt','w').close()\n    answer = 'changed'\nexcept OSError:\n    answer = 'refused'\nanswer"),"'refused'");
        assert_eq!(fs::read_to_string(&file).unwrap(), "LIN\nCHANVRE");
        assert!(!project.join("sillon.txt").exists());
        assert!(!private.join("sillon.txt").exists());
        h.close_task(side).unwrap();
        fs::write(&file, "SEIGLE").unwrap();
        let mut resumed = h.reopen_task("side").unwrap().task;
        assert_eq!(
            f.cell(&mut resumed, "open('sillon.txt').read()"),
            "'SEIGLE'"
        );
        h.close_task(owner).unwrap();
        h.delete_task("owner").unwrap();
        assert!(h.reading_worktree(&resumed).is_err());
        assert!(h.user_shell(&mut resumed, "true").is_err());
        h.close_task(resumed).unwrap();
        assert!(h.reopen_task("side").is_err());
    }

    #[test]
    fn worktree_reader_never_follows_the_owner_into_a_recreated_checkout() {
        let Some(f) = Fixture::new() else { return };
        let h = &f.harness;
        let owner = h
            .create_task(&f.project("project"), "owner", "HEAD")
            .unwrap();
        let proof = h.checked_worktree("owner").unwrap();
        let read = WorktreeReader {
            task_id: owner.id.clone(),
            created: proof.created,
            generation: proof.generation,
            identity: proof.identity,
        };
        let private = f.root.join("data/sessions/question");
        fs::create_dir_all(&private).unwrap();
        let side = h
            .create_worktree_reader(&private, "question", Identity::default(), read)
            .unwrap();
        h.close_task(owner).unwrap();
        let reading = h.reading_worktree(&side).unwrap().unwrap();
        assert!(h.release_worktree("owner", false).is_err());
        assert!(h.checked_worktree("owner").is_some());
        drop(reading);
        assert!(matches!(
            h.release_worktree("owner", false).unwrap(),
            crate::harness::WorktreeRelease::Released { .. }
        ));
        assert!(h.reading_worktree(&side).is_err());
        let reopened = h.reopen_task("owner").unwrap().task;
        let newer = h.checked_worktree("owner").unwrap();
        assert_eq!(newer.folder, proof.folder);
        assert_ne!(newer.generation, proof.generation);
        assert!(h.reading_worktree(&side).is_err());
        h.close_task(side).unwrap();
        assert!(h.reopen_task("question").is_err());
        h.delete_task("question").unwrap();
        assert!(reopened.worktree.path.join("a.txt").is_file());
        h.close_task(reopened).unwrap();
    }

    #[test]
    fn worktree_reader_protects_the_owner_from_deletion_only_while_reading() {
        let Some(f) = Fixture::new() else { return };
        let h = &f.harness;
        let owner = h
            .create_task(&f.project("project"), "owner", "HEAD")
            .unwrap();
        let folder = owner.worktree.path.clone();
        h.close_task(owner).unwrap();
        let reading = std::fs::File::open(&folder).unwrap();
        reading.try_lock_shared().unwrap();
        assert!(h.delete_task("owner").is_err());
        assert!(folder.join("a.txt").is_file());
        assert!(h.checked_worktree("owner").is_some());
        drop(reading);
        h.delete_task("owner").unwrap();
        assert!(!folder.exists());
    }
}
