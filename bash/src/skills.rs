//! The skills of a daemon session: the project's and the user's, as Kernel finds them.
//! They are copied into the session's private data before each turn, and that copy is the
//! turn's `--skills-dir`: the sandbox never opens `~/.claude` or `~/.codex`, which hold the
//! logins, and the model cannot change a skill. Hidden files and links are not copied.

use crate::os;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Where a project keeps its skills, the first that names one wins.
const PROJECT: [&str; 3] = [".agents/skills", ".claude/skills", "skills"];
/// One skill: past it, only its SKILL.md is copied.
const MAX_BYTES: u64 = 16 << 20;
const MAX_FILES: usize = 1000;
const MAX_DEPTH: usize = 8;
/// A SKILL.md longer than this is not a skill.
const MAX_SKILL: u64 = 1 << 20;
const MAX_SKILLS: usize = 200;

#[derive(Debug, PartialEq)]
pub struct Found {
    pub dir: PathBuf,
    /// `project` or `user`.
    pub source: &'static str,
}

/// The skill folders of `engine` in `folder`, by name.
pub fn find(folder: Option<&Path>, engine: &str) -> BTreeMap<String, Found> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let var = |name: &str, default: &str| {
        std::env::var_os(name)
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(home.as_ref()?.join(default)))
    };
    let config = var("XDG_CONFIG_HOME", ".config").map(|dir| dir.join("orcharness/skills"));
    let native = if engine.starts_with("claude") {
        vec![var("CLAUDE_CONFIG_DIR", ".claude").map(|dir| dir.join("skills"))]
    } else {
        vec![
            home.as_ref().map(|home| home.join(".agents/skills")),
            var("CODEX_HOME", ".codex").map(|dir| dir.join("skills")),
        ]
    };
    let user: Vec<PathBuf> = native.into_iter().chain([config]).flatten().collect();
    find_in(folder, &user)
}

fn find_in(folder: Option<&Path>, user: &[PathBuf]) -> BTreeMap<String, Found> {
    let mut found = BTreeMap::new();
    let project = folder.and_then(|folder| folder.canonicalize().ok());
    if let Some(project) = &project {
        // From the session's folder up to the root of its repository.
        let root = project
            .ancestors()
            .find(|dir| dir.join(".git").symlink_metadata().is_ok())
            .unwrap_or(project);
        for dir in project.ancestors().take_while(|dir| dir.starts_with(root)) {
            for skills in PROJECT {
                // A project's link never reaches outside the project.
                gather(&dir.join(skills), "project", Some(root), &mut found);
            }
        }
    }
    for dir in user.iter().filter(|dir| dir.is_absolute()) {
        gather(dir, "user", None, &mut found);
    }
    while found.len() > MAX_SKILLS {
        found.pop_last();
    }
    found
}

fn gather(
    skills: &Path,
    source: &'static str,
    within: Option<&Path>,
    found: &mut BTreeMap<String, Found>,
) {
    for entry in fs::read_dir(skills).into_iter().flatten().flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') || name.chars().any(char::is_control) || found.contains_key(&name)
        {
            continue;
        }
        let Ok(dir) = entry.path().canonicalize() else {
            continue;
        };
        let skill = dir.join("SKILL.md");
        let regular = fs::symlink_metadata(&skill)
            .is_ok_and(|info| info.is_file() && info.len() <= MAX_SKILL);
        if regular && within.is_none_or(|root| dir.starts_with(root)) {
            found.insert(name, Found { dir, source });
        }
    }
}

/// Copies the skills of `engine` in `folder` under `to`, in place of those of the last turn.
pub fn stage(folder: Option<&Path>, engine: &str, to: &Path) -> std::io::Result<()> {
    stage_all(&find(folder, engine), to)
}

fn stage_all(found: &BTreeMap<String, Found>, to: &Path) -> std::io::Result<()> {
    match fs::remove_dir_all(to) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    os::private_dir(&mut fs::DirBuilder::new()).create(to)?;
    for (name, skill) in found {
        let target = to.join(name);
        let (mut bytes, mut files) = (0, 0);
        // A skill that cannot be read whole still gives its instructions.
        if !copy(&skill.dir, &target, 0, &mut bytes, &mut files)? {
            fs::remove_dir_all(&target)?;
            fs::create_dir(&target)?;
            fs::copy(skill.dir.join("SKILL.md"), target.join("SKILL.md"))?;
        }
    }
    Ok(())
}

/// `false` when the folder is over a limit or holds a file that cannot be copied.
fn copy(
    from: &Path,
    to: &Path,
    depth: usize,
    bytes: &mut u64,
    files: &mut usize,
) -> std::io::Result<bool> {
    fs::create_dir(to)?;
    let Ok(entries) = fs::read_dir(from) else {
        return Ok(false);
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let hidden = name.to_string_lossy().starts_with('.') || name == "node_modules";
        let Ok(kind) = entry.file_type() else {
            return Ok(false);
        };
        if hidden || !(kind.is_dir() || kind.is_file()) {
            continue;
        }
        let (source, target) = (entry.path(), to.join(&name));
        *files += 1;
        if *files > MAX_FILES || depth == MAX_DEPTH {
            return Ok(false);
        }
        if kind.is_dir() {
            if !copy(&source, &target, depth + 1, bytes, files)? {
                return Ok(false);
            }
            continue;
        }
        *bytes += entry.metadata().map_or(MAX_BYTES + 1, |info| info.len());
        if *bytes > MAX_BYTES || fs::copy(&source, &target).is_err() {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn project_and_user_skills_are_copied_without_links_nor_hidden_files() {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ob-skills-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (repo, user) = (base.join("repo"), base.join("user/skills"));
        let app = repo.join("app");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&app).unwrap();
        write(&repo.join(".claude/skills/review/SKILL.md"), "project");
        write(&app.join(".agents/skills/near/SKILL.md"), "near");
        write(&user.join("review/SKILL.md"), "user");
        write(&user.join("pdf/SKILL.md"), "pdf");
        write(&user.join("pdf/scripts/run.py"), "print()");
        write(&user.join("pdf/.env"), "SECRET");
        write(&user.join("notes/README.md"), "not a skill");
        write(&user.join(".trash/old/SKILL.md"), "old");
        write(&base.join("outside/SKILL.md"), "outside");
        write(&base.join("secret"), "SECRET");
        symlink(base.join("secret"), user.join("pdf/link")).unwrap();
        // The user may link a skill from elsewhere; a project may not leave its repository.
        symlink(base.join("outside"), user.join("linked")).unwrap();
        symlink(base.join("outside"), repo.join(".claude/skills/escape")).unwrap();

        let found = find_in(Some(&app), std::slice::from_ref(&user));
        let names: Vec<_> = found.iter().map(|(n, f)| (n.as_str(), f.source)).collect();
        assert_eq!(
            names,
            [
                ("linked", "user"),
                ("near", "project"),
                ("pdf", "user"),
                ("review", "project")
            ]
        );
        let to = base.join("staged");
        for _ in 0..2 {
            stage_all(&found, &to).unwrap();
        }
        let read = |path: &str| fs::read_to_string(to.join(path)).unwrap();
        assert_eq!(read("review/SKILL.md"), "project");
        assert_eq!(read("pdf/scripts/run.py"), "print()");
        assert!(!to.join("pdf/.env").exists() && !to.join("pdf/link").exists());

        // Over the limit: the instructions alone.
        write(
            &user.join("pdf/big.bin"),
            &"x".repeat(MAX_BYTES as usize + 1),
        );
        stage_all(&found, &to).unwrap();
        assert_eq!(read("pdf/SKILL.md"), "pdf");
        assert!(!to.join("pdf/scripts").exists());
        assert!(find_in(None, &[]).is_empty());
        fs::remove_dir_all(&base).unwrap();
    }
}
