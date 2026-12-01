//! Experimental `sandbox.windows_guard` (off by default): which ACL denials guard a
//! worktree's `.git` from a confined cell on Windows. Written without a Windows
//! machine and never executed there (`docs/agents/windows.md`).
//!
//! This is the decision of the `.git` guard, over the kinds of entry seen at launch, so
//! that it can be tested anywhere; `appcontainer::launch` turns it into deny entries for the write
//! capability of the worktree.
//!
//! Why `FILE_DELETE_CHILD` may be denied on `.git` without stopping git (reasoned from
//! `appcontainer/acl.rs`, not measured): NTFS lets a file be deleted, or replaced by a
//! rename over it, by whoever holds `DELETE` on the file itself OR `FILE_DELETE_CHILD`
//! on its folder. The grant of a writable root is `MODIFY` (0x001301FF), and `MODIFY`
//! includes `DELETE` (0x00010000). Condition: the files of `.git` inherit that grant.
//! Then `index.lock`, `index`, `HEAD`, refs and objects each hold their own `DELETE`, so
//! git's lock-file renames, loose objects, ref updates and `gc` do not need the folder's
//! right; only the guarded entries lose `DELETE` (in `acl::WRITE`, 0x000D0156), so only
//! they are held by the folder's denial. The worktree root already lives with that
//! denial whenever a protected path such as `.env` sits in it. Not covered when the
//! condition fails: a file of `.git` whose own DACL grants no `DELETE` and relied on the
//! folder's `FILE_DELETE_CHILD` can no longer be replaced (commits may break in such a
//! repository); an existing hook with a protected DACL and an explicit write grant keeps
//! it (the denial inherited from `hooks` does not reach it). Nor, inheritance on, an
//! existing hook with an explicit allow entry for the capability: explicit entries come
//! before inherited ones in the canonical order. Nothing of it was observed.
//!
//! Also here, for the same flag: the read-only check of the backend's known
//! preconditions ([`windows_preconditions`]), over plain values ([`unmet`]).

use std::io;
use std::path::{Path, PathBuf};

/// An entry as seen without following it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Directory,
    /// A symbolic link, a junction or any other reparse point: never followed, never
    /// guarded (git reads what it leads to, which keeps its own rules).
    Link,
    /// Anything else (a device, a socket): not guarded.
    Other,
}

/// What a denial takes from the write capability of the worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Taken {
    /// Every way to change the entry (`acl::WRITE`, `DELETE` included), inherited by
    /// what lies beneath it when it is a directory.
    Changes { inherit: bool },
    /// Its own removal or rename (`DELETE`), and the removal through it of its
    /// children (`FILE_DELETE_CHILD`), not inherited: a `.git` directory, whose other
    /// children keep their own `DELETE`.
    Removal,
    /// `FILE_DELETE_CHILD` only, not inherited: the folder of a guarded entry.
    ChildRemoval,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Denial {
    pub(crate) path: PathBuf,
    pub(crate) taken: Taken,
}

/// The denials guarding the `.git` of the worktree `root`, from what `kind_of` sees
/// now (`None`: absent). Nothing when `on` is false, nothing for an absent `.git` or
/// one that is a link. A regular `.git` file (a linked worktree's): its changes, and
/// the root's `FILE_DELETE_CHILD`. A `.git` directory: the changes of each of
/// [`crate::GIT_SETTINGS`] present as a file or a directory, then its own removal and
/// the root's `FILE_DELETE_CHILD`. Fixed names: nothing is read from the checkout.
pub(crate) fn git_denials(
    on: bool,
    root: &Path,
    kind_of: impl Fn(&Path) -> io::Result<Option<Kind>>,
) -> io::Result<Vec<Denial>> {
    if !on {
        return Ok(Vec::new());
    }
    let git = root.join(crate::GIT_ENTRY);
    let deny = |path: PathBuf, taken| Denial { path, taken };
    let mut denials = Vec::new();
    match kind_of(&git)? {
        Some(Kind::File) => {
            denials.push(deny(git, Taken::Changes { inherit: false }));
        }
        Some(Kind::Directory) => {
            for name in crate::GIT_SETTINGS {
                let setting = git.join(name);
                let inherit = match kind_of(&setting)? {
                    Some(Kind::File) => false,
                    Some(Kind::Directory) => true,
                    Some(Kind::Link | Kind::Other) | None => continue,
                };
                denials.push(deny(setting, Taken::Changes { inherit }));
            }
            denials.push(deny(git, Taken::Removal));
        }
        Some(Kind::Link | Kind::Other) | None => return Ok(Vec::new()),
    }
    denials.push(deny(root.to_path_buf(), Taken::ChildRemoval));
    Ok(denials)
}

/// What the precondition check of `sandbox.windows_guard` reads ([`unmet`]): plain values,
/// so that it can be tested anywhere. Paths are kept as given, never resolved.
#[derive(Debug, Clone, Default)]
pub(crate) struct Facts {
    /// The launcher a launch would use, when one is found (only whether it is).
    pub(crate) launcher: Option<String>,
    /// `%USERPROFILE%`.
    pub(crate) home: Option<String>,
    /// The folder of the users' profiles (`C:\Users`).
    pub(crate) profiles: String,
    /// termorcharness's data folder.
    pub(crate) data: String,
}

/// `path` is `root` or lies beneath it, compared as Windows names paths: case-insensitive,
/// `/` and `\` alike, trailing separators ignored. Nothing is resolved: no link, junction,
/// `..` or short name is followed, so a path that reaches a folder another way is not seen.
fn beneath(path: &str, root: &str) -> bool {
    let normal = |text: &str| text.replace('/', "\\").to_lowercase();
    let (path, root) = (normal(path), normal(root));
    let (path, root) = (path.trim_end_matches('\\'), root.trim_end_matches('\\'));
    !root.is_empty() && (path == root || path.starts_with(&format!("{root}\\")))
}

/// The known preconditions of the Windows backend that `facts` do not meet, one French
/// sentence each. Only what `docs/agents/windows.md` records is checked; each is cited.
pub(crate) fn unmet(facts: &Facts) -> Vec<String> {
    let mut unmet = Vec::new();
    // windows.md: "Every child goes through a launcher (`--termorcharness-sandbox-launch`,
    // called at the start of `main`)." Not where it lies: the host starts it with its own
    // rights, and it gives the AppContainer attributes to what it starts, so a per-user
    // launcher can work.
    if facts.launcher.is_none() {
        unmet.push(
            "lanceur termorcharness-sandbox-launch.exe introuvable (ni TERMORCHARNESS_SANDBOX_LAUNCHER, \
             ni à côté de l'exécutable) : aucun kernel ne pourra démarrer"
                .to_owned(),
        );
    }
    // windows.md: "On Windows, data is in `C:\termorcharness`, because `git` fails in
    // AppContainer under `%USERPROFILE%`."
    if let Some(home) = facts
        .home
        .as_deref()
        .filter(|home| beneath(&facts.data, home))
    {
        unmet.push(format!(
            "le dossier de données {} est dans le profil {home} : git échoue dans AppContainer \
             sous %USERPROFILE% ; utiliser C:\\termorcharness",
            facts.data
        ));
    // windows.md: "A folder under `C:\Users` is outside the sandbox's reach: neither git nor
    // Node can `stat` `C:\Users`, whose DACL only administrators can change."
    } else if beneath(&facts.data, &facts.profiles) {
        unmet.push(format!(
            "le dossier de données {} est sous {} : hors de portée de la sandbox, git n'y \
             fonctionne pas ; utiliser C:\\termorcharness",
            facts.data, facts.profiles
        ));
    }
    unmet
}

/// Experimental `sandbox.windows_guard`, never executed: the known preconditions of the
/// AppContainer backend that this machine does not meet, for the host's log. It only
/// reads (the environment, the launcher's place as `available()` finds it), never
/// launches, grants or creates anything, and decides nothing: [`crate::backend`] and
/// every launch are the same whatever it says. Empty: none of the known ones is unmet.
/// `None` outside Windows.
pub fn windows_preconditions(data: &Path) -> Option<Vec<String>> {
    #[cfg(windows)]
    {
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
        let facts = Facts {
            launcher: crate::appcontainer::launcher_path().as_deref().map(text),
            profiles: home
                .as_deref()
                .and_then(Path::parent)
                .map_or_else(|| r"C:\Users".to_owned(), text),
            home: home.as_deref().map(text),
            data: text(data),
        };
        Some(unmet(&facts))
    }
    #[cfg(not(windows))]
    {
        let _ = data;
        None
    }
}

/// Experimental `sandbox.windows_trial_launch`, off, never run: the sentence of one trial
/// launch through the AppContainer launcher (`appcontainer/probe.rs`), for the host's log.
/// It decides nothing. Exists on every platform so that its callers compile everywhere;
/// `None` outside Windows, where nothing is launched.
pub fn windows_trial_launch(scratch: &Path, cancelled: &dyn Fn() -> bool) -> Option<String> {
    #[cfg(windows)]
    return Some(crate::appcontainer::windows_diagnosis(scratch, cancelled).sentence);
    #[cfg(not(windows))]
    {
        let _ = (scratch, cancelled);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const ROOT: &str = "w";

    /// `ROOT` joined with `parts`, by `Path::join`: the platform's separator, never a
    /// string with one in it.
    fn at(parts: &[&str]) -> PathBuf {
        parts
            .iter()
            .fold(PathBuf::from(ROOT), |path, part| path.join(part))
    }

    /// `kind_of` over a fixed listing.
    fn seen(entries: &[(&[&str], Kind)]) -> impl Fn(&Path) -> io::Result<Option<Kind>> {
        let map: BTreeMap<PathBuf, Kind> = entries
            .iter()
            .map(|(parts, kind)| (at(parts), *kind))
            .collect();
        move |path| Ok(map.get(path).copied())
    }

    fn denials(on: bool, entries: &[(&[&str], Kind)]) -> Vec<Denial> {
        git_denials(on, Path::new(ROOT), seen(entries)).unwrap()
    }

    fn denial(parts: &[&str], taken: Taken) -> Denial {
        Denial {
            path: at(parts),
            taken,
        }
    }

    const FILE: Taken = Taken::Changes { inherit: false };
    const TREE: Taken = Taken::Changes { inherit: true };
    const GIT: &[&str] = &[".git"];

    #[test]
    fn a_git_directory_guards_the_settings_it_has_and_itself() {
        let all: [(&[&str], Kind); 6] = [
            (GIT, Kind::Directory),
            (&[".git", "config"], Kind::File),
            (&[".git", "config.worktree"], Kind::File),
            (&[".git", "commondir"], Kind::File),
            (&[".git", "hooks"], Kind::Directory),
            (&[".git", "index"], Kind::File),
        ];
        assert_eq!(
            denials(true, &all),
            [
                denial(&[".git", "config"], FILE),
                denial(&[".git", "config.worktree"], FILE),
                denial(&[".git", "commondir"], FILE),
                denial(&[".git", "hooks"], TREE),
                denial(GIT, Taken::Removal),
                denial(&[], Taken::ChildRemoval),
            ]
        );
        // Each setting on its own: only what exists is guarded.
        for (index, name) in crate::GIT_SETTINGS.iter().enumerate() {
            let one = [(GIT, Kind::Directory), all[index + 1]];
            let taken = if *name == "hooks" { TREE } else { FILE };
            assert_eq!(
                denials(true, &one),
                [
                    denial(&[".git", name], taken),
                    denial(GIT, Taken::Removal),
                    denial(&[], Taken::ChildRemoval),
                ],
                "{name}"
            );
        }
        // None of them: the directory still cannot be moved away and replaced.
        assert_eq!(
            denials(true, &[(GIT, Kind::Directory)]),
            [
                denial(GIT, Taken::Removal),
                denial(&[], Taken::ChildRemoval)
            ]
        );
    }

    #[test]
    fn a_setting_that_is_a_link_or_a_device_is_not_followed() {
        let entries: [(&[&str], Kind); 4] = [
            (GIT, Kind::Directory),
            (&[".git", "config"], Kind::Link),
            (&[".git", "hooks"], Kind::Link),
            (&[".git", "commondir"], Kind::Other),
        ];
        assert_eq!(
            denials(true, &entries),
            [
                denial(GIT, Taken::Removal),
                denial(&[], Taken::ChildRemoval)
            ]
        );
    }

    #[test]
    fn a_git_file_is_guarded_with_its_folder() {
        assert_eq!(
            denials(true, &[(GIT, Kind::File)]),
            [denial(GIT, FILE), denial(&[], Taken::ChildRemoval)]
        );
    }

    /// A link or a junction is what git follows, not what the rule may hold: nothing,
    /// as on macOS and Linux. Nor is anything under it looked at.
    #[test]
    fn a_git_link_or_reparse_point_guards_nothing() {
        let entries: [(&[&str], Kind); 3] = [
            (GIT, Kind::Link),
            (&[".git", "config"], Kind::File),
            (&[".git", "hooks"], Kind::Directory),
        ];
        assert!(denials(true, &entries).is_empty());
        assert!(denials(true, &[(GIT, Kind::Other)]).is_empty());
    }

    #[test]
    fn no_git_guards_nothing() {
        assert!(denials(true, &[]).is_empty());
        // Settings without their `.git` are not the worktree's.
        assert!(denials(true, &[(&[".git", "config"], Kind::File)]).is_empty());
    }

    #[test]
    fn the_flag_off_guards_nothing_and_looks_at_nothing() {
        let looked = std::cell::Cell::new(false);
        let denials = git_denials(false, Path::new(ROOT), |_| {
            looked.set(true);
            Ok(Some(Kind::Directory))
        })
        .unwrap();
        assert!(denials.is_empty());
        assert!(!looked.get());
    }

    #[test]
    fn an_entry_that_cannot_be_seen_is_an_error_not_a_skip() {
        let refused = |_: &Path| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        assert!(git_denials(true, Path::new(ROOT), refused).is_err());
        let setting = |path: &Path| match path.ends_with(".git") {
            true => Ok(Some(Kind::Directory)),
            false => Err(io::Error::from(io::ErrorKind::PermissionDenied)),
        };
        assert!(git_denials(true, Path::new(ROOT), setting).is_err());
    }

    fn facts(launcher: Option<&str>, data: &str) -> Facts {
        Facts {
            launcher: launcher.map(str::to_owned),
            home: Some(r"C:\Users\kev".into()),
            profiles: r"C:\Users".into(),
            data: data.into(),
        }
    }

    #[test]
    fn a_machine_installed_launcher_and_the_default_data_folder_meet_everything() {
        let ok = facts(
            Some(r"C:\Program Files\termorcharness\termorcharness-sandbox-launch.exe"),
            r"C:\termorcharness",
        );
        assert!(unmet(&ok).is_empty());
        // A name that only starts like the profiles' folder is not in it.
        let near = facts(Some(r"C:\termorcharness\launch.exe"), r"C:\Users2\data");
        assert!(unmet(&near).is_empty());
    }

    #[test]
    fn a_missing_launcher_is_said() {
        let unmet = unmet(&facts(None, r"C:\termorcharness"));
        assert_eq!(unmet.len(), 1);
        assert!(unmet[0].starts_with("lanceur termorcharness-sandbox-launch.exe introuvable"));
    }

    /// The host starts the launcher with its own rights: where it lies is not a
    /// precondition, a per-user install included.
    #[test]
    fn a_per_user_launcher_is_not_said() {
        for launcher in [
            r"C:\Users\kev\AppData\Local\Programs\termorcharness\launch.exe",
            "C:/Users/kev/launch.exe",
        ] {
            assert!(unmet(&facts(Some(launcher), r"C:\termorcharness")).is_empty());
        }
    }

    /// Case and separators do not hide a data folder under the profiles.
    #[test]
    fn a_data_folder_is_compared_whatever_the_case_and_separators() {
        let launcher = Some(r"C:\termorcharness\launch.exe");
        for data in [
            r"c:\users\KEV\data",
            "C:/Users/kev/data",
            r"C:\USERS\Public\d\",
        ] {
            assert_eq!(unmet(&facts(launcher, data)).len(), 1, "{data}");
        }
    }

    #[test]
    fn a_data_folder_in_the_profile_or_under_the_profiles_is_said_once() {
        let launcher = Some(r"C:\termorcharness\launch.exe");
        let home = unmet(&facts(launcher, r"C:\Users\kev\AppData\termorcharness\"));
        assert_eq!(home.len(), 1);
        assert!(home[0].contains("est dans le profil"), "{}", home[0]);
        let other = unmet(&facts(launcher, r"C:\Users\Public\termorcharness"));
        assert_eq!(other.len(), 1);
        assert!(other[0].contains(r"est sous C:\Users"), "{}", other[0]);
        // No launcher and a data folder out of reach: two sentences.
        let both = unmet(&facts(None, r"C:\Users\kev\d"));
        assert_eq!(both.len(), 2);
    }
}
