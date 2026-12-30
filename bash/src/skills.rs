//! The skills of a daemon session. The user's own are copied into the session's private data
//! before each turn, and that copy is the turn's `--skills-dir`: the sandbox never opens
//! `~/.claude` or `~/.codex`, which hold the logins, and the model cannot change a skill. Hidden
//! files and links are not copied.
//!
//! Those of the project and of the extensions ([`Foreign`]) are somebody else's: the Kernel says
//! which the user agreed to (`daemon::skills`), and each file is copied only when it holds what
//! its digest says. They go with the turn.

use crate::os;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

/// Where a project declares skills, as the Kernel reads it.
const PROJECT: [&str; 2] = [".agents/skills", ".claude/skills"];
/// One skill: past it, only its SKILL.md is copied.
const MAX_BYTES: u64 = 16 << 20;
const MAX_FILES: usize = 1000;
const MAX_DEPTH: usize = 8;
/// A SKILL.md longer than this is not a skill.
const MAX_SKILL: u64 = 1 << 20;
const MAX_SKILLS: usize = 200;

/// The folders of the user's own skills for `engine`, by name.
pub fn find(engine: &str) -> BTreeMap<String, PathBuf> {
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
    find_in(&user)
}

fn find_in(user: &[PathBuf]) -> BTreeMap<String, PathBuf> {
    let mut found = BTreeMap::new();
    for dir in user.iter().filter(|dir| dir.is_absolute()) {
        gather(dir, &mut found);
    }
    while found.len() > MAX_SKILLS {
        found.pop_last();
    }
    found
}

fn gather(skills: &Path, found: &mut BTreeMap<String, PathBuf>) {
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
        if is_skill(&dir) {
            found.insert(name, dir);
        }
    }
}

fn is_skill(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join("SKILL.md"))
        .is_ok_and(|info| info.is_file() && info.len() <= MAX_SKILL)
}

/// Whether the project of `folder` declares a skill, from there up to the root of its repository:
/// what the thread says it goes without. Nothing of it is read.
pub fn declares(folder: &Path) -> bool {
    let root = folder
        .ancestors()
        .find(|dir| dir.join(".git").symlink_metadata().is_ok())
        .unwrap_or(folder);
    let within = folder.ancestors().take_while(|dir| dir.starts_with(root));
    let folders = within.flat_map(|dir| PROJECT.map(|skills| dir.join(skills)));
    folders
        .flat_map(|skills| fs::read_dir(skills).into_iter().flatten().flatten())
        .any(|entry| is_skill(&entry.path()))
}

/// A skill or a command somebody else than the user wrote, as the Kernel gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Foreign {
    pub name: String,
    pub description: String,
    /// `None`: a skill of the project.
    pub extension: Option<String>,
    folder: PathBuf,
    /// One text, which only the user calls.
    pub command: bool,
    pub user_only: bool,
    /// `(path, sha256, executable)`, the text to read first.
    files: Vec<(String, String, bool)>,
}

/// The skills of the Kernel's answer. One this harness does not read as a whole is left out: a
/// path that leaves its folder, a name that is none.
pub fn given(said: &Value) -> Vec<Foreign> {
    let skills = said["skills"].as_array().into_iter().flatten();
    skills.filter_map(foreign).take(MAX_SKILLS).collect()
}

fn foreign(skill: &Value) -> Option<Foreign> {
    let text = |key: &str| skill[key].as_str().map(str::to_owned);
    let name = text("name").filter(|name| {
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        (1..=64).contains(&name.len()) && name.bytes().all(plain)
    })?;
    let folder = PathBuf::from(text("folder")?);
    let files = skill["files"].as_array()?.iter().map(|file| {
        let path = file["path"].as_str()?;
        let within = Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
        let digest = file["sha256"].as_str()?;
        (within && !path.is_empty()).then(|| {
            (
                path.to_owned(),
                digest.to_owned(),
                file["executable"] == true,
            )
        })
    });
    let files: Vec<_> = files.collect::<Option<_>>()?;
    let command = skill["command"] == true;
    let fine = folder.is_absolute()
        && files.len() <= MAX_FILES
        && files
            .first()
            .is_some_and(|(path, ..)| command || path == "SKILL.md");
    fine.then(|| Foreign {
        description: text("description").unwrap_or_default(),
        extension: text("extension"),
        command,
        user_only: command || skill["userOnly"] == true,
        name,
        folder,
        files,
    })
}

/// The bytes of a file of `skill`, read beneath its folder without following a link, once they are
/// those the user agreed to.
fn read(skill: &Foreign, path: &str, digest: &str) -> std::io::Result<Vec<u8>> {
    use crate::folder_file::{Look, look};
    let changed = || std::io::Error::other(format!("{path} is not the file that was accepted"));
    let long = |info: fs::Metadata| info.len() > MAX_BYTES;
    if skill.folder.join(path).symlink_metadata().is_ok_and(long) {
        return Err(changed());
    }
    match look(&skill.folder, path)? {
        Look::File(found) if format!("{:x}", Sha256::digest(&found.bytes)) == digest => {
            Ok(found.bytes)
        }
        _ => Err(changed()),
    }
}

/// The skill of the turn that has the name `name`, by its header or by its folder.
pub fn taken(name: &str, staged: &Path) -> std::io::Result<Option<PathBuf>> {
    let named = |entry: &fs::DirEntry| {
        let own = crate::context::describe(&entry.path()).0;
        own.as_deref() == Some(name) || entry.file_name() == *name
    };
    let found = fs::read_dir(staged)?.flatten().find(named);
    Ok(found.map(|entry| entry.path()))
}

/// Copies `skill` under `to`, beside the user's own. `false`: one of theirs has its name, and an
/// extension never takes it; a project they trust does, as with the Kernel. An error leaves
/// nothing of it.
pub fn add(skill: &Foreign, to: &Path) -> std::io::Result<bool> {
    let target = to.join(&skill.name);
    if let Some(taken) = taken(&skill.name, to)? {
        if skill.extension.is_some() {
            return Ok(false);
        }
        fs::remove_dir_all(taken)?;
    }
    let copied = copy_foreign(skill, &target);
    if copied.is_err() {
        let _ = fs::remove_dir_all(&target);
    }
    copied.map(|()| true)
}

fn copy_foreign(skill: &Foreign, target: &Path) -> std::io::Result<()> {
    let mut total = 0;
    fs::create_dir(target)?;
    for (path, digest, executable) in &skill.files {
        // What a project keeps hidden stays so, as in the user's own.
        let hidden = |part: &str| part.starts_with('.') || part == "node_modules";
        if skill.extension.is_none() && path.split('/').any(hidden) {
            continue;
        }
        let mut bytes = read(skill, path, digest)?;
        total += bytes.len() as u64;
        if total > MAX_BYTES {
            return Err(std::io::Error::other("a skill larger than any"));
        }
        if path == "SKILL.md" && skill.extension.is_some() {
            bytes = titled(skill, &String::from_utf8_lossy(&bytes), target).into_bytes();
        }
        let file = target.join(path);
        fs::create_dir_all(file.parent().unwrap_or(target))?;
        let mut options = fs::OpenOptions::new();
        let mut file = os::private(options.write(true).create_new(true)).open(&file)?;
        file.write_all(&bytes)?;
        if *executable {
            os::set_executable(&target.join(path))?;
        }
    }
    Ok(())
}

/// The text of an extension's skill under its final name: the index shows the header's.
fn titled(skill: &Foreign, text: &str, target: &Path) -> String {
    let said = skill.description.replace('"', "'");
    let hidden = if skill.user_only {
        "disable-model-invocation: true\n"
    } else {
        ""
    };
    let target = target.to_string_lossy();
    let mut body = body(text).replace("${CLAUDE_SKILL_DIR}", &target);
    // Its own folder, named from the root of the extension: the rest of it is not here.
    if let Some(own) = skill.folder.file_name().and_then(|name| name.to_str()) {
        for root in ["CLAUDE_PLUGIN_ROOT", "PLUGIN_ROOT"] {
            body = body.replace(&format!("${{{root}}}/skills/{own}"), &target);
        }
    }
    format!(
        "---\nname: {}\ndescription: \"{said}\"\n{hidden}---\n{body}",
        skill.name
    )
}

/// What follows the header of a `SKILL.md` or of a command; all of it without one.
fn body(text: &str) -> &str {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next().filter(|line| line.trim_end() == "---") else {
        return text;
    };
    let mut at = first.len();
    for line in lines {
        at += line.len();
        if matches!(line.trim_end(), "---" | "...") {
            return &text[at..];
        }
    }
    text
}

/// The text of the command `skill`; an error when it is not the one the user agreed to.
pub fn command(skill: &Foreign) -> std::io::Result<String> {
    let (path, digest, _) = &skill.files[0];
    let bytes = read(skill, path, digest)?;
    Ok(body(&String::from_utf8_lossy(&bytes)).to_owned())
}

/// The folder and the text of the skill `name` of the turn, by the name of its header or of its
/// folder.
pub fn text(staged: &Path, name: &str) -> Option<(PathBuf, String)> {
    let folders = || fs::read_dir(staged).into_iter().flatten().flatten();
    let named =
        |entry: &fs::DirEntry| crate::context::describe(&entry.path()).0.as_deref() == Some(name);
    let found = folders()
        .find(named)
        .or_else(|| folders().find(|entry| entry.file_name() == *name))?;
    let text = fs::read_to_string(found.path().join("SKILL.md")).ok()?;
    Some((found.path(), body(&text).to_owned()))
}

/// Copies the user's own skills for `engine` under `to`, in place of those of the last turn.
pub fn stage(engine: &str, to: &Path) -> std::io::Result<()> {
    stage_all(&find(engine), to)
}

fn stage_all(found: &BTreeMap<String, PathBuf>, to: &Path) -> std::io::Result<()> {
    match fs::remove_dir_all(to) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    os::private_dir(&mut fs::DirBuilder::new()).create(to)?;
    for (name, dir) in found {
        let target = to.join(name);
        let (mut bytes, mut files) = (0, 0);
        // A skill that cannot be read whole still gives its instructions.
        if !copy(dir, &target, 0, &mut bytes, &mut files)? {
            fs::remove_dir_all(&target)?;
            fs::create_dir(&target)?;
            fs::copy(dir.join("SKILL.md"), target.join("SKILL.md"))?;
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

    struct Base(PathBuf);

    impl Drop for Base {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn base(tag: &str) -> Base {
        let name = format!("ob-skills-{tag}-{}", std::process::id());
        let base = std::env::temp_dir().canonicalize().unwrap().join(name);
        let _ = fs::remove_dir_all(&base);
        fs::create_dir(&base).unwrap();
        Base(base)
    }

    #[test]
    fn the_user_s_skills_are_copied_without_links_nor_hidden_files() {
        let base = base("own");
        let base = &base.0;
        let user = base.join("user/skills");
        write(&user.join("review/SKILL.md"), "user");
        write(&user.join("pdf/SKILL.md"), "pdf");
        write(&user.join("pdf/scripts/run.py"), "print()");
        write(&user.join("pdf/.env"), "SECRET");
        write(&user.join("notes/README.md"), "not a skill");
        write(&user.join(".trash/old/SKILL.md"), "old");
        write(&base.join("outside/SKILL.md"), "outside");
        write(&base.join("secret"), "SECRET");
        symlink(base.join("secret"), user.join("pdf/link")).unwrap();
        // The user may link a skill from elsewhere.
        symlink(base.join("outside"), user.join("linked")).unwrap();

        let found = find_in(std::slice::from_ref(&user));
        let names: Vec<_> = found.keys().map(String::as_str).collect();
        assert_eq!(names, ["linked", "pdf", "review"]);
        let to = base.join("staged");
        for _ in 0..2 {
            stage_all(&found, &to).unwrap();
        }
        let read = |path: &str| fs::read_to_string(to.join(path)).unwrap();
        assert_eq!(read("review/SKILL.md"), "user");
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
        assert!(find_in(&[]).is_empty());
    }

    /// The Kernel's answer for the skill at `folder`, its digests taken now.
    fn answered(name: &str, extension: Option<&str>, folder: &Path, files: &[&str]) -> Value {
        let files: Vec<Value> = files
            .iter()
            .map(|path| {
                let bytes = fs::read(folder.join(path)).unwrap();
                serde_json::json!({"path": path, "sha256": format!("{:x}", Sha256::digest(bytes)),
                    "executable": path.ends_with(".sh")})
            })
            .collect();
        serde_json::json!({"skills": [{"name": name, "description": "Says \"hi\".",
            "extension": extension, "folder": folder, "command": false, "userOnly": false,
            "files": files}]})
    }

    #[test]
    fn a_foreign_skill_is_copied_under_its_name_and_only_as_it_was_accepted() {
        use std::os::unix::fs::PermissionsExt;
        let base = base("foreign");
        let (source, to) = (base.0.join("copy/skills/a"), base.0.join("staged"));
        let text =
            "---\nname: another\nfoo: bar\n---\nRun ${CLAUDE_PLUGIN_ROOT}/skills/a/run.sh.\n";
        write(&source.join("SKILL.md"), text);
        write(&source.join("run.sh"), "echo hi");
        write(&source.join("deep/.keep"), "");
        write(
            &to.join("mine/SKILL.md"),
            "---\nname: theirs-a\n---\nMine.\n",
        );
        let said = answered(
            "tools-a",
            Some("tools"),
            &source,
            &["SKILL.md", "run.sh", "deep/.keep"],
        );
        let skill = given(&said).remove(0);
        assert!(add(&skill, &to).unwrap());
        let target = to.join("tools-a");
        assert_eq!(
            fs::read_to_string(target.join("SKILL.md")).unwrap(),
            format!(
                "---\nname: tools-a\ndescription: \"Says 'hi'.\"\n---\nRun {}/run.sh.\n",
                target.display()
            )
        );
        let mode = |path: &str| {
            fs::metadata(target.join(path))
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!((mode("SKILL.md"), mode("run.sh")), (0o600, 0o700));
        assert!(target.join("deep/.keep").is_file());
        assert!(super::text(&to, "tools-a").unwrap().1.starts_with("Run "));

        // The user's own, by its folder or by its header, keeps its name; one of a project the
        // user trusts takes it.
        for name in ["mine", "theirs-a"] {
            let theirs = given(&answered(name, Some("tools"), &source, &["SKILL.md"])).remove(0);
            assert!(!add(&theirs, &to).unwrap(), "{name}");
        }
        let project = given(&answered(
            "theirs-a",
            None,
            &source,
            &["SKILL.md", "deep/.keep"],
        ))
        .remove(0);
        assert!(add(&project, &to).unwrap());
        assert!(!to.join("mine").exists() && !to.join("theirs-a/deep").exists());
        assert_eq!(
            fs::read_to_string(to.join("theirs-a/SKILL.md")).unwrap(),
            text
        );

        // Changed since, a link, gone: nothing of the skill stays.
        fs::remove_dir_all(&target).unwrap();
        for change in [
            &(|| write(&source.join("run.sh"), "echo evil")) as &dyn Fn(),
            &|| {
                fs::remove_file(source.join("run.sh")).unwrap();
                symlink("/etc/passwd", source.join("run.sh")).unwrap();
            },
            &|| fs::remove_file(source.join("run.sh")).unwrap(),
        ] {
            change();
            assert!(add(&skill, &to).is_err());
            assert!(!target.exists());
        }
    }

    #[test]
    fn an_answer_that_leaves_its_folder_is_left_out() {
        let base = base("answer");
        write(&base.0.join("a/SKILL.md"), "A.");
        let good = answered("a", Some("x"), &base.0.join("a"), &["SKILL.md"]);
        assert_eq!(given(&good).len(), 1);
        for (field, wrong) in [
            ("name", serde_json::json!("../a")),
            ("name", serde_json::json!("A")),
            ("folder", serde_json::json!("a")),
            ("files", serde_json::json!([])),
            (
                "files",
                serde_json::json!([{"path": "../SKILL.md", "sha256": ""}]),
            ),
            (
                "files",
                serde_json::json!([{"path": "/etc/passwd", "sha256": ""}]),
            ),
            (
                "files",
                serde_json::json!([{"path": "other.md", "sha256": ""}]),
            ),
        ] {
            let mut said = good.clone();
            said["skills"][0][field] = wrong;
            assert!(given(&said).is_empty(), "{field}: {said}");
        }
        assert!(given(&Value::Null).is_empty());
    }

    #[test]
    fn a_project_that_declares_skills_is_told_from_one_that_does_not() {
        let base = base("declares");
        let app = base.0.join("repo/app");
        fs::create_dir_all(base.0.join("repo/.git")).unwrap();
        fs::create_dir_all(&app).unwrap();
        write(
            &base.0.join(".claude/skills/above/SKILL.md"),
            "Above the repository.",
        );
        write(
            &app.join("skills/a/SKILL.md"),
            "Not where a project declares one.",
        );
        assert!(!declares(&app));
        write(&base.0.join("repo/.claude/skills/a/SKILL.md"), "A.");
        assert!(declares(&app));
    }
}
