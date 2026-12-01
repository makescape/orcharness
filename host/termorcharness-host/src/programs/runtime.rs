//! termorcharness's copies of the engines' programs: `runtime/<engine>/<version>-<target>/` of the
//! data directory. Removed whole on the user's word, the older ones once a new one is
//! installed. Nothing outside `runtime/<engine>/` is ever touched, and a link found there
//! is removed as a link, never followed.
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// The folder of `engine`'s copies.
pub fn root(data_dir: &Path, engine: &str) -> PathBuf {
    data_dir.join("runtime").join(engine)
}

/// `runtime/` and the engine's folder, refused when either is a link: termorcharness made them.
fn engine_folder(data_dir: &Path, engine: &str) -> Result<Option<PathBuf>, String> {
    let valid = !engine.is_empty()
        && engine
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !valid {
        return Err(format!("moteur invalide : {engine}"));
    }
    for path in [data_dir.join("runtime"), root(data_dir, engine)] {
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{} illisible : {e}", path.display())),
            Ok(meta) if !meta.file_type().is_dir() => {
                return Err(format!(
                    "{} n’est pas un dossier de termorcharness : rien n’est effacé",
                    path.display()
                ))
            }
            Ok(_) => {}
        }
    }
    Ok(Some(root(data_dir, engine)))
}

/// Removes every copy of `engine`; `false` when there was none.
pub fn remove(data_dir: &Path, engine: &str) -> Result<bool, String> {
    let Some(folder) = engine_folder(data_dir, engine)? else {
        return Ok(false);
    };
    std::fs::remove_dir_all(&folder)
        .map(|()| true)
        .map_err(|e| format!("{} non effacé : {e}", folder.display()))
}

/// Once `keep` (a program of a copy) is installed: every other entry of the engine's
/// folder, older copies and abandoned `.part` alike. Returns what could not be removed.
pub fn prune(data_dir: &Path, engine: &str, keep: &Path) -> Vec<String> {
    let folder = match engine_folder(data_dir, engine) {
        Ok(Some(folder)) => folder,
        Ok(None) => return Vec::new(),
        Err(error) => return vec![error],
    };
    let kept = match keep
        .strip_prefix(&folder)
        .ok()
        .and_then(|rest| rest.components().next())
    {
        Some(Component::Normal(name)) => name.to_owned(),
        _ => {
            return vec![format!(
                "{} n’est pas une copie de {}",
                keep.display(),
                folder.display()
            )]
        }
    };
    let entries = match std::fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(e) => return vec![format!("{} illisible : {e}", folder.display())],
    };
    let mut failed = Vec::new();
    for entry in entries.flatten() {
        if entry.file_name() == kept {
            continue;
        }
        let path = entry.path();
        // `file_type` does not follow a link: a link is removed as a file.
        let removed = match entry.file_type() {
            Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(&path),
            Ok(_) => std::fs::remove_file(&path),
            Err(e) => Err(e),
        };
        if let Err(e) = removed {
            failed.push(format!("{} non effacé : {e}", path.display()));
        }
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(data_dir: &Path, engine: &str, name: &str) -> PathBuf {
        let program = root(data_dir, engine).join(name).join("bin/outil");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(&program, "").unwrap();
        program
    }

    #[test]
    fn a_new_copy_removes_the_older_ones_and_the_abandoned_parts_only() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let new = copy(&data, "codex", "0.165.0-aarch64-apple-darwin");
        copy(&data, "codex", "0.164.0-aarch64-apple-darwin");
        copy(&data, "codex", "0.163.0-aarch64-apple-darwin.part");
        std::fs::write(root(&data, "codex").join("trace.txt"), "").unwrap();
        let other = copy(&data, "opencode", "2.2.6-darwin-arm64");
        let outside = dir.path().join("dehors");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("garde"), "").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root(&data, "codex").join("lien")).unwrap();

        assert_eq!(prune(&data, "codex", &new), Vec::<String>::new());

        let left: Vec<_> = std::fs::read_dir(root(&data, "codex"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(left, ["0.165.0-aarch64-apple-darwin"]);
        assert!(new.is_file() && other.is_file());
        assert!(outside.join("garde").is_file(), "a link is never followed");
        // A program outside the engine's folder keeps everything.
        assert_eq!(prune(&data, "codex", &other).len(), 1);
        assert!(new.is_file());
    }

    #[test]
    fn removing_takes_the_engines_folder_only() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        assert_eq!(remove(&data, "codex"), Ok(false));
        copy(&data, "codex", "0.164.0-x");
        let other = copy(&data, "opencode", "2.2.6-x");
        assert_eq!(remove(&data, "codex"), Ok(true));
        assert!(!root(&data, "codex").exists() && other.is_file());
        assert!(remove(&data, "../codex").is_err());
        assert!(remove(&data, "").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_termorcharness_s_folders_removes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let outside = dir.path().join("dehors");
        std::fs::create_dir_all(outside.join("codex/0.1.0")).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::os::unix::fs::symlink(&outside, data.join("runtime")).unwrap();
        assert!(remove(&data, "codex").is_err());
        assert!(!prune(&data, "codex", &outside.join("codex/0.1.0/x")).is_empty());
        assert!(outside.join("codex/0.1.0").is_dir());
    }
}
