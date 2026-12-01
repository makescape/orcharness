//! Directories on a remote machine, to choose a project from the app: its native picker only sees the PC.
//! Only directory names are returned, never file contents, with the permissions of the account that connected.

use std::{fs, io::ErrorKind, path::Path};

const MAX_PARTIAL: usize = 512;
const MAX_ENTRIES: usize = 200;

pub use termorcharness_rpc::files::{Browse, BrowseEntry};

/// `~` and `~/…` start from the account's home directory; nothing means that directory itself.
fn expand(partial: &str, home: Option<&Path>) -> Result<String, String> {
    if partial.starts_with('/') {
        return Ok(partial.to_string());
    }
    let tail = match partial {
        "" | "~" => "/",
        _ => partial
            .strip_prefix('~')
            .filter(|rest| rest.starts_with('/'))
            .ok_or("Saisis un chemin absolu, ou qui commence par ~.")?,
    };
    let home = home.ok_or("Le dossier du compte est inconnu : saisis un chemin absolu.")?;
    Ok(format!(
        "{}{tail}",
        home.display().to_string().trim_end_matches('/')
    ))
}

/// What follows the last `/` filters the subdirectories of what precedes it, case-insensitively.
pub fn browse(partial: &str, home: Option<&Path>) -> Result<Browse, String> {
    let partial = partial.trim();
    if partial.len() > MAX_PARTIAL {
        return Err("Ce chemin est trop long.".into());
    }
    let expanded = expand(partial, home)?;
    let cut = expanded.rfind('/').map_or(0, |at| at + 1);
    let (dir, prefix) = expanded.split_at(cut);
    let parent = match dir.trim_end_matches('/') {
        "" => "/",
        trimmed => trimmed,
    };
    let reader = match fs::read_dir(parent) {
        Ok(reader) => reader,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(Browse {
                parent: parent.into(),
                entries: vec![],
            })
        }
        Err(error) => return Err(format!("{parent} ne se lit pas : {error}")),
    };

    let wanted = prefix.to_lowercase();
    let mut entries: Vec<BrowseEntry> = reader
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with('.') && !wanted.starts_with('.')
                || !name.to_lowercase().starts_with(&wanted)
            {
                return None;
            }
            let path = entry.path();
            // `metadata` follows links: a link to a directory can be selected as a directory.
            fs::metadata(&path).ok()?.is_dir().then(|| BrowseEntry {
                git: path.join(".git").exists(),
                path: path.to_string_lossy().into_owned(),
                name,
            })
        })
        .collect();
    entries.sort_by_key(|entry| entry.name.to_lowercase());
    entries.truncate(MAX_ENTRIES);
    Ok(Browse {
        parent: parent.into(),
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for dir in [
            "Code/termorcharness/.git",
            "Code/colis",
            "code-old",
            ".cache",
            "notes",
        ] {
            fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        fs::write(
            root.path().join("Code/termorcharness.txt"),
            "pas un dossier",
        )
        .unwrap();
        root
    }

    fn names(browse: &Browse) -> Vec<&str> {
        browse
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect()
    }

    fn posix(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }

    #[test]
    fn the_account_folder_lists_visible_folders_only() {
        let root = tree();
        let listing = browse("~/", Some(root.path())).unwrap();
        assert_eq!(names(&listing), ["Code", "code-old", "notes"]);
        assert_eq!(
            names(&browse("", Some(root.path())).unwrap()),
            names(&listing)
        );
        assert_eq!(
            names(&browse("~", Some(root.path())).unwrap()),
            names(&listing)
        );
    }

    #[test]
    fn the_last_segment_filters_without_case() {
        let root = tree();
        assert_eq!(
            names(&browse("~/co", Some(root.path())).unwrap()),
            ["Code", "code-old"]
        );
        assert_eq!(
            names(&browse("~/.ca", Some(root.path())).unwrap()),
            [".cache"]
        );
    }

    #[test]
    fn a_repository_is_marked_and_files_stay_out() {
        let root = tree();
        let listing = browse("~/Code/co", Some(root.path())).unwrap();
        assert_eq!(names(&listing), ["termorcharness", "colis"]);
        assert!(listing.entries[0].git);
        assert!(!listing.entries[1].git);
        assert!(listing.entries[0].path.ends_with("termorcharness"));
    }

    #[test]
    fn a_missing_folder_is_empty_and_a_relative_path_is_refused() {
        let root = tree();
        let listing = browse("~/nulle-part/", Some(root.path())).unwrap();
        assert!(listing.entries.is_empty());
        assert!(posix(Path::new(&listing.parent)).ends_with("nulle-part"));
        assert!(browse("code/termorcharness", Some(root.path())).is_err());
        assert!(browse("~autre/code", Some(root.path())).is_err());
        assert!(browse("~/", None).is_err());
        assert!(browse(&"/a".repeat(300), None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_root_stays_the_root() {
        assert_eq!(browse("/", None).unwrap().parent, "/");
    }
}
