//! The skills of a task as resolved at one moment: each one read whole and checked
//! against the digest it was found (or trusted) with, the block the model gets, what
//! the journal keeps, and `orcharness.skill(name)`.
use super::frontmatter;
use crate::harness::extensions::Loaded;
use crate::harness::fs::read_beneath;
use crate::harness::trust::declare::{listing_digest, sha256, skill_listing, SKILL_DIRS};
use crate::harness::{Declaration, DeclarationKind, Declarations};
use crate::skill_arguments;
use serde::Serialize;
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::path::{Path, PathBuf};

/// The list of skills in the engine's instructions. Beyond it the list is cut, and
/// both the model and the user are told; `orcharness.skill` still loads every skill.
pub const SKILLS_LIMIT: usize = 8 * 1024;
/// A `SKILL.md` read; its folder is bounded anyway ([`skill_listing`]).
const SKILL_MD_LIMIT: u64 = 4 * 1024 * 1024;
/// Of a `SKILL.md`, what `orcharness.skill` gives the kernel.
const CONTENT_LIMIT: usize = 256 * 1024;

const HEADER: &str = "# Skills\n\nSkills are folders of instructions, sometimes with scripts and reference \
files, that the user or the project wrote for specific tasks. Before a task that matches the description of a \
skill below, load it in `run_code` with `orcharness.skill(\"<name>\")`: it returns the skill's SKILL.md and lists \
its files. Then follow it. Run its scripts from the kernel like any other command, with the folder given as \
`path` (relative to the working directory, or absolute); a skill's folder is read-only. Load a skill only when \
it applies.";

/// [`HEADER`] beside the short instructions.
const SHORT_HEADER: &str = "# Skills\n\nLoad a skill with `orcharness.skill(\"<name>\")` when the task matches its description, then follow it.";

const CHANGED: &str =
    "The skills available changed since your instructions were written. From now on \
they are as follows, and replace the earlier list:";
const REMOVED: &str = "No skill is available any more: the skills listed earlier no longer apply.";

/// Source of an available skill declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillOrigin {
    /// The user's folder, for every project, read on the host.
    User,
    /// The task's folder, trusted by the user (DEV-ESC-62).
    Project,
    /// Skill shipped in the task's bound orchestration system.
    System,
    /// A skill or a command of an extension the user installed ([`crate::harness::extensions`]).
    Extension,
}

/// One skill as the model and the journal know it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skill {
    /// Name accepted by skill invocations.
    pub name: String,
    /// Short description from the skill front matter.
    pub description: String,
    /// Its folder: relative to the task's folder with `/`, or absolute for the user's.
    pub path: String,
    /// Source that supplied the skill.
    pub origin: SkillOrigin,
    /// Left out of the model's list, and never loaded by it: the user's `/skill:name` only.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disable_model_invocation: bool,
    /// Of every file of its folder, as in a declaration.
    pub sha256: String,
    /// Number of files included in the skill's declaration digest.
    pub files: usize,
    /// Where its folder is read from, without following a link.
    #[serde(skip)]
    root: PathBuf,
    #[serde(skip)]
    folder: String,
    #[serde(skip)]
    captured: Option<(String, Vec<(String, String)>)>,
    /// A command of an extension: one file, and no folder of its own.
    #[serde(skip)]
    command: bool,
}

/// A skill's files with their digests, relative to its folder.
type Listing = Vec<(String, String)>;

/// Why a skill was adjusted or could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillWarning {
    /// Path of the skill that could not be loaded.
    pub path: String,
    /// Reason the candidate was withheld.
    pub reason: String,
}

/// Available skills and discovery diagnostics for a task.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Skills {
    /// Resolved skills visible under the current configuration.
    pub skills: Vec<Skill>,
    /// Located skills that did not satisfy the loader's requirements.
    pub warnings: Vec<SkillWarning>,
    /// For the model; `None` without any skill.
    block: Option<String>,
    /// Bytes of the list in the block.
    pub bytes: usize,
    /// Whether the list given to the model reached its text bound.
    pub truncated: bool,
}

/// A skill to read: where, and the digest it must still have.
struct Candidate {
    root: PathBuf,
    folder: String,
    path: String,
    origin: SkillOrigin,
    sha256: String,
}

impl Skills {
    /// The skills of a task: `trusted`, what [`crate::harness::Harness::trusted_declarations`]
    /// allows of the task's folder `root`, then those of the user's folder `user`. Each one
    /// is read again beneath its root and must have the digest it was found with. On a
    /// name used twice, the project's skill of the deepest folder wins, then the user's
    /// folder that comes first.
    ///
    /// A link at the top of a user's folder is followed only to a skill directly in one of
    /// `linkable`, the user's skills folders of every engine ([`followed_link`]).
    pub fn resolve(
        root: &Path,
        trusted: &[Declaration],
        users: &[&Path],
        linkable: &[PathBuf],
    ) -> Self {
        let mut warnings = Vec::new();
        let mut candidates: Vec<Candidate> = trusted
            .iter()
            .filter(|d| d.kind == DeclarationKind::Skill)
            .filter_map(|d| {
                let folder = d.source.strip_suffix("/SKILL.md")?;
                Some(Candidate {
                    root: root.to_path_buf(),
                    folder: folder.to_owned(),
                    path: folder.to_owned(),
                    origin: SkillOrigin::Project,
                    sha256: d.sha256.clone(),
                })
            })
            .collect();
        candidates.sort_by_key(|c| (Reverse(depth(&c.folder)), c.folder.clone()));
        for user in users {
            candidates.extend(user_candidates(user, linkable, &mut warnings));
        }
        let mut skills: Vec<Skill> = Vec::new();
        for candidate in candidates {
            let skill = match read(&candidate) {
                Ok(read) => {
                    warnings.extend(read.warnings.into_iter().map(|reason| SkillWarning {
                        path: read.skill.path.clone(),
                        reason,
                    }));
                    read.skill
                }
                Err(reason) => {
                    warnings.push(SkillWarning {
                        path: candidate.path,
                        reason,
                    });
                    continue;
                }
            };
            if let Some(kept) = skills.iter().find(|s| s.name == skill.name) {
                warnings.push(SkillWarning {
                    reason: format!("same name as {}, which wins", kept.path),
                    path: skill.path,
                });
                continue;
            }
            skills.push(skill);
        }
        Self::assemble(skills, warnings)
    }

    /// With the skills and the commands of `extensions` after all the others: the user's and
    /// those of a project they trust keep their names, and the list is cut in these first.
    pub(super) fn with_extensions(self, extensions: &Loaded) -> Self {
        if extensions.each.is_empty() {
            return self;
        }
        let Self {
            mut skills,
            mut warnings,
            ..
        } = self;
        for one in &extensions.each {
            for text in one.texts() {
                let (body, path) = one.read(text);
                let path = path.display().to_string();
                if let Some(kept) = skills.iter().find(|skill| skill.name == text.name) {
                    warnings.push(SkillWarning {
                        reason: format!("same name as {}, which wins", kept.path),
                        path,
                    });
                    continue;
                }
                skills.push(Skill {
                    name: text.name.clone(),
                    description: text.description.clone(),
                    origin: SkillOrigin::Extension,
                    disable_model_invocation: text.user_only,
                    sha256: text.sha256.clone(),
                    files: text.files.len(),
                    root: PathBuf::from(&path),
                    path,
                    folder: String::new(),
                    captured: Some((body, text.files.clone())),
                    command: text.command,
                });
            }
        }
        Self::assemble(skills, warnings)
    }

    pub(super) fn with_system(
        self,
        system: &crate::harness::systems::BoundSystem,
    ) -> Result<Self, String> {
        let mut skills = Vec::new();
        for name in &system.manifest.skills {
            let folder = format!("skills/{name}");
            let prefix = format!("{folder}/");
            let text = system.snapshot.text(&format!("{folder}/SKILL.md"))?;
            let front = frontmatter::parse(text, name)?;
            let files: Vec<_> = system
                .snapshot
                .files()
                .filter_map(|(path, bytes)| {
                    path.strip_prefix(&prefix)
                        .map(|path| (path.to_owned(), sha256(bytes)))
                })
                .collect();
            skills.push(Skill {
                name: front.name,
                description: front.description,
                path: format!("system:{}/{folder}", system.binding.id),
                origin: SkillOrigin::System,
                disable_model_invocation: front.disable_model_invocation,
                sha256: listing_digest(&files),
                files: files.len(),
                root: PathBuf::new(),
                folder,
                captured: Some((text.to_owned(), files)),
                command: false,
            });
        }
        skills.extend(
            self.skills
                .into_iter()
                .filter(|skill| !system.manifest.skills.contains(&skill.name)),
        );
        Ok(Self::assemble(skills, self.warnings))
    }

    fn assemble(skills: Vec<Skill>, warnings: Vec<SkillWarning>) -> Self {
        let mut block = String::from(HEADER);
        let (mut bytes, mut truncated) = (0, false);
        let listed: Vec<&Skill> = skills
            .iter()
            .filter(|skill| !skill.disable_model_invocation)
            .collect();
        for (index, skill) in listed.iter().enumerate() {
            let description = skill.description.split_whitespace().collect::<Vec<_>>();
            let entry = format!(
                "\n\n<skill name=\"{}\" path=\"{}\">{}</skill>",
                skill.name,
                skill.path,
                description.join(" ")
            );
            if bytes + entry.len() > SKILLS_LIMIT {
                truncated = true;
                let left: Vec<&str> = listed[index..].iter().map(|s| s.name.as_str()).collect();
                block += &format!(
                    "\n\n[Note: the list of skills is cut here, at {SKILLS_LIMIT} bytes. Left out: {}. \
`orcharness.skill(name)` loads them all the same.]",
                    left.join(", ")
                );
                break;
            }
            bytes += entry.len();
            block += &entry;
        }
        Self {
            block: (!listed.is_empty()).then_some(block),
            skills,
            warnings,
            bytes,
            truncated,
        }
    }

    /// Only those named in `names`, for a declared agent that lists its skills: its
    /// instructions list them, and `orcharness.skill` loads no other.
    pub(in crate::harness) fn subset(&self, names: &[String]) -> Self {
        let skills = self
            .skills
            .iter()
            .filter(|skill| names.contains(&skill.name))
            .cloned()
            .collect();
        Self::assemble(skills, Vec::new())
    }

    /// For the engine's instructions; `None` without any skill.
    pub fn block(&self) -> Option<&str> {
        self.block.as_deref()
    }

    /// The list under a shorter introduction, for the short instructions.
    pub fn short_block(&self) -> Option<String> {
        let list = self.block.as_deref()?;
        Some(format!(
            "{SHORT_HEADER}{}",
            list.strip_prefix(HEADER).unwrap_or(list)
        ))
    }

    /// Whether no skills or discovery warnings are present.
    pub fn is_empty(&self) -> bool {
        self.skills.is_empty() && self.warnings.is_empty()
    }

    /// What `skills.loaded` keeps: names, folders and digests, never a `SKILL.md`.
    pub fn journal(&self) -> Value {
        json!({
            "skills": self.skills, "warnings": self.warnings,
            "bytes": self.bytes, "limit": SKILLS_LIMIT, "truncated": self.truncated,
        })
    }

    /// The same as journaled: nothing to journal, nothing new for the engine. A journal
    /// without any (`Null`) holds no skill.
    pub fn same_as(&self, journaled: &Value) -> bool {
        match journaled.is_null() {
            true => self.is_empty(),
            false => self.journal() == *journaled,
        }
    }

    /// For the engine, ahead of the next message, once the skills changed.
    pub fn change_note(&self) -> String {
        match self.block() {
            Some(block) => format!("{CHANGED}\n\n{block}"),
            None => REMOVED.to_owned(),
        }
    }

    /// The skill `name` read whole, as resolved: its `SKILL.md` and its files, refused if
    /// anything in it changed since. `by_user`: the user's `/skill:name`, which also
    /// brings a skill the model may not load. Errors are for the model.
    fn whole(&self, name: &str, by_user: bool) -> Result<(&Skill, String, Listing), String> {
        let found = self
            .skills
            .iter()
            .find(|s| s.name == name && (by_user || !s.disable_model_invocation));
        let Some(skill) = found else {
            let known: Vec<&str> = self
                .skills
                .iter()
                .filter(|s| !s.disable_model_invocation)
                .map(|s| s.name.as_str())
                .collect();
            return Err(match known.is_empty() {
                true => format!("no skill named `{name}`: this task has no skill"),
                false => format!(
                    "no skill named `{name}`; the skills of this task are: {}",
                    known.join(", ")
                ),
            });
        };
        let candidate = Candidate {
            root: skill.root.clone(),
            folder: skill.folder.clone(),
            path: skill.path.clone(),
            origin: skill.origin,
            sha256: skill.sha256.clone(),
        };
        let (text, files) = match &skill.captured {
            // Removed since the message left: its scripts are gone, so is what tells to run them.
            Some(_) if skill.origin == SkillOrigin::Extension && !skill.root.exists() => {
                return Err(format!("the extension of the skill `{name}` was removed"));
            }
            Some((text, files)) => (text.clone(), files.clone()),
            None => {
                let Read { text, files, .. } = read(&candidate).map_err(|_| {
                    format!(
                        "the skill `{name}` changed since it was loaded: it is not given until your next message, \
and only if it is still allowed"
                    )
                })?;
                (text, files)
            }
        };
        Ok((skill, text, files))
    }

    /// The user's `/skill:name args` as the engine gets it: the skill's instructions
    /// (its `SKILL.md` after the front matter), then `args`. `None` when no skill of the
    /// task has that name or it changed since it was resolved: the message goes as written.
    pub fn expand(&self, name: &str, args: &str) -> Option<String> {
        let (skill, text, _) = self.whole(name, true).ok()?;
        let extension = skill.origin == SkillOrigin::Extension;
        // An extension's is read without its header.
        let body = match frontmatter::split(&text) {
            Ok((_, body)) if !extension => body,
            _ => text,
        };
        let (body, filled) = match extension {
            true => skill_arguments::fill(&body, args.trim(), CONTENT_LIMIT),
            false => (body, false),
        };
        let args = if filled { "" } else { args };
        let body = body.trim();
        let cut = &body[..floor_char_boundary(body, CONTENT_LIMIT)];
        if skill.command {
            let block = format!(
                "<command name=\"{}\">\nThe user runs this command.\n\n{cut}\n</command>",
                skill.name
            );
            return Some(match args.trim() {
                "" => block,
                args => format!("{block}\n\n{args}"),
            });
        }
        let block = format!(
            "<skill name=\"{}\" path=\"{}\">\nThe user asked for this skill. Paths in it are relative to its folder, `{}`.\n\n{cut}\n</skill>",
            skill.name, skill.path, skill.path
        );
        Some(match args.trim() {
            "" => block,
            args => format!("{block}\n\n{args}"),
        })
    }

    /// `orcharness.skill(name)`: the skill's `SKILL.md` and its files, read again beneath its
    /// folder, refused if anything in it changed since it was resolved (and so trusted).
    /// What the kernel gets, then what the journal keeps of it. Errors are for the model.
    pub fn open(&self, name: &str) -> Result<(Value, Value), String> {
        let (skill, text, files) = self.whole(name, false)?;
        let cut = floor_char_boundary(&text, CONTENT_LIMIT);
        let files: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
        let summary = json!({
            "name": skill.name, "path": skill.path, "origin": skill.origin,
            "sha256": skill.sha256, "files": files.len(),
        });
        let value = json!({
            "name": skill.name, "description": skill.description, "path": skill.path,
            "origin": skill.origin, "content": &text[..cut], "truncated": cut < text.len(),
            "files": files,
        });
        Ok((value, summary))
    }
}

/// Where the link `name` at the top of the user's skills folder `root` (resolved) leads,
/// when it is a skill folder directly in one of `linkable` (the user's skills folders of
/// every engine, resolved): that folder and the skill's name in it. The user shares a
/// skill between agents this way (`~/.codex/skills/x -> ~/.claude/skills/x`); a link
/// anywhere else is never followed.
pub(super) fn followed_link(
    root: &Path,
    name: &str,
    linkable: &[PathBuf],
) -> Option<(PathBuf, String)> {
    let link = root.join(name);
    if !std::fs::symlink_metadata(&link)
        .ok()?
        .file_type()
        .is_symlink()
    {
        return None;
    }
    let target = orcharness_kernel_platform::canonicalize(&link).ok()?;
    let parent = target.parent()?;
    let folder = target.file_name()?.to_str()?.to_owned();
    (target.is_dir() && linkable.iter().any(|dir| dir == parent))
        .then(|| (parent.to_path_buf(), folder))
}

/// The skills of the user's folder `dir`, read beneath it without following a link once
/// in it (the folder itself may be a link: it is the user's), except a link at its top
/// to a skill of another of the user's skills folders (`linkable`, [`followed_link`]).
fn user_candidates(
    dir: &Path,
    linkable: &[PathBuf],
    warnings: &mut Vec<SkillWarning>,
) -> Vec<Candidate> {
    let root = match orcharness_kernel_platform::canonicalize(dir) {
        Ok(root) => root,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            warnings.push(SkillWarning {
                path: dir.display().to_string(),
                reason: format!("unreadable folder ({e})"),
            });
            return Vec::new();
        }
    };
    let mut found = Declarations::default();
    found.skills(&root, "");
    let shown = |relative: &str| root.join(relative).display().to_string();
    let mut candidates = Vec::new();
    for skipped in &found.skipped {
        // A link followed is read beneath its own folder, as that folder's skills are.
        if let Some((target, folder)) = followed_link(&root, &skipped.source, linkable) {
            let mut linked = Declarations::default();
            linked.skill(&target, &folder, folder.clone());
            warnings.extend(linked.skipped.iter().map(|s| SkillWarning {
                path: target.join(&s.source).display().to_string(),
                reason: s.reason.clone(),
            }));
            candidates.extend(linked.items.into_iter().map(|d| Candidate {
                path: target.join(&folder).display().to_string(),
                root: target.clone(),
                folder: folder.clone(),
                origin: SkillOrigin::User,
                sha256: d.sha256,
            }));
            continue;
        }
        let reason = match std::fs::symlink_metadata(root.join(&skipped.source)) {
            Ok(meta) if meta.file_type().is_symlink() => {
                "link outside the user's skill folders, not followed".to_owned()
            }
            _ => skipped.reason.clone(),
        };
        warnings.push(SkillWarning {
            path: shown(&skipped.source),
            reason,
        });
    }
    candidates.extend(found.items.into_iter().filter_map(|d| {
        let folder = d.source.strip_suffix("/SKILL.md")?.to_owned();
        Some(Candidate {
            path: shown(&folder),
            root: root.clone(),
            folder,
            origin: SkillOrigin::User,
            sha256: d.sha256,
        })
    }));
    candidates
}

/// A skill read whole: what it is, its `SKILL.md`, and its files with their digests.
struct Read {
    skill: Skill,
    text: String,
    files: Vec<(String, String)>,
    warnings: Vec<String>,
}

/// The skill `candidate` read whole, with its `SKILL.md` and its files; why not, for
/// the user. Its digest is computed again and must be the one it was found with, and
/// its `SKILL.md` must be the one digested.
fn read(candidate: &Candidate) -> Result<Read, String> {
    let Candidate {
        root,
        folder,
        path,
        origin,
        sha256: expected,
    } = candidate;
    let files = skill_listing(root, folder)?;
    let source = format!("{folder}/SKILL.md");
    let (data, _) = read_beneath(root, &source, SKILL_MD_LIMIT)
        .map_err(|e| format!("SKILL.md non lu ({e})"))?;
    let digested = files
        .iter()
        .any(|(file, digest)| file == "SKILL.md" && *digest == sha256(&data));
    if listing_digest(&files) != *expected || !digested {
        return Err("changed since it was read: it comes back at the next message".into());
    }
    let text = String::from_utf8(data).map_err(|_| "SKILL.md is not UTF-8".to_owned())?;
    let name = folder.rsplit('/').next().unwrap_or(folder);
    let (front, warnings) = frontmatter::parse_with_warnings(&text, name)?;
    let skill = Skill {
        name: front.name,
        description: front.description,
        path: path.clone(),
        origin: *origin,
        disable_model_invocation: front.disable_model_invocation,
        sha256: expected.clone(),
        files: files.len(),
        root: root.clone(),
        folder: folder.clone(),
        captured: None,
        command: false,
    };
    Ok(Read {
        skill,
        text,
        files,
        warnings,
    })
}

/// How deep the folder holding `folder`'s skills is: 0 at the root, 2 for `a/b/.claude/skills/x`.
fn depth(folder: &str) -> usize {
    let parts = folder.split('/').count();
    parts.saturating_sub(SKILL_DIRS[0].split('/').count() + 1)
}

fn floor_char_boundary(text: &str, index: usize) -> usize {
    (0..=index.min(text.len()))
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn skill_md(name: &str, description: &str) -> String {
        format!("---\nname: {name}\ndescription: {description}\n---\n# {name}\n\nDo it well.\n")
    }

    #[test]
    fn compatible_headers_keep_their_declared_names_and_cut_long_descriptions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "other-folder/SKILL.md",
            &skill_md("declared", &"é".repeat(1500)),
        );
        write(
            root,
            "nameless/SKILL.md",
            "---\ndescription: required name missing\n---\n",
        );
        let skills = Skills::resolve(root, &[], &[root], &[]);
        assert_eq!(skills.skills.len(), 1);
        let skill = &skills.skills[0];
        assert_eq!(skill.name, "declared");
        assert_eq!(skill.description, "é".repeat(1024));
        assert!(skills.open("declared").unwrap().0["content"]
            .as_str()
            .unwrap()
            .contains(&"é".repeat(1500)));
        for expected in [
            "differs from its folder",
            "longer than 1024",
            "name is missing",
        ] {
            assert!(
                skills.warnings.iter().any(|w| w.reason.contains(expected)),
                "{expected}"
            );
        }
    }

    fn names(skills: &Skills) -> Vec<(&str, &str)> {
        skills
            .skills
            .iter()
            .map(|s| (s.name.as_str(), s.path.as_str()))
            .collect()
    }

    #[test]
    fn trusted_skills_and_the_users_are_resolved_the_deepest_first() {
        let dir = tempfile::tempdir().unwrap();
        let (root, user) = (dir.path().join("repo"), dir.path().join("user"));
        write(
            &root,
            ".claude/skills/review/SKILL.md",
            &skill_md("review", "Root review."),
        );
        write(&root, ".claude/skills/review/scripts/run.py", "print('ok')");
        write(
            &root,
            "app/.agents/skills/review/SKILL.md",
            &skill_md("review", "App review."),
        );
        write(&root, ".agents/skills/bad/SKILL.md", "no front matter");
        write(&user, "notes/SKILL.md", &skill_md("notes", "Takes notes."));
        write(
            &user,
            "review/SKILL.md",
            &skill_md("review", "User review."),
        );
        let trusted = Declarations::read_down(&root, "app").items;
        let skills = Skills::resolve(&root, &trusted, &[&user], &[]);
        let user_root = orcharness_kernel_platform::canonicalize(&user).unwrap();
        let notes = user_root.join("notes").display().to_string();
        assert_eq!(
            names(&skills),
            [
                ("review", "app/.agents/skills/review"),
                ("notes", notes.as_str())
            ]
        );
        let reasons: Vec<(&str, &str)> = skills
            .warnings
            .iter()
            .map(|w| (w.path.as_str(), w.reason.as_str()))
            .collect();
        assert_eq!(reasons.len(), 3, "{reasons:?}");
        assert!(reasons[0].0 == ".agents/skills/bad" && reasons[0].1.contains("header"));
        assert!(
            reasons[1]
                == (
                    ".claude/skills/review",
                    "same name as app/.agents/skills/review, which wins"
                )
        );
        assert!(reasons[2].0.ends_with("review") && reasons[2].1.contains("wins"));
        let block = skills.block().unwrap();
        assert!(block.starts_with("# Skills\n\n"));
        assert!(block.contains(
            "<skill name=\"review\" path=\"app/.agents/skills/review\">App review.</skill>"
        ));
        assert!(block.contains(&format!(
            "<skill name=\"notes\" path=\"{notes}\">Takes notes.</skill>"
        )));
        assert!(
            !block.contains("Do it well"),
            "the list only: name, description, path"
        );
        assert_eq!(
            skills.journal()["skills"][0]["sha256"]
                .as_str()
                .unwrap()
                .len(),
            64
        );
        assert_eq!(skills.journal()["skills"][1]["origin"], "user");
        // What the model reads of ours never names orcharness beside its sandbox (DEV-ESC-60).
        for text in [HEADER, CHANGED, REMOVED, block] {
            assert_eq!(
                crate::engine::orcharness_kernel_beside_sandbox(text),
                Vec::<String>::new()
            );
        }
    }

    #[test]
    fn a_skill_opens_with_its_files_and_never_once_changed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            ".claude/skills/review/SKILL.md",
            &skill_md("review", "Reviews."),
        );
        write(root, ".claude/skills/review/scripts/run.py", "print('ok')");
        let trusted = Declarations::read(root).items;
        let skills = Skills::resolve(root, &trusted, &[], &[]);
        let (value, summary) = skills.open("review").unwrap();
        assert!(value["content"].as_str().unwrap().contains("Do it well."));
        assert_eq!(value["files"], json!(["SKILL.md", "scripts/run.py"]));
        assert_eq!(value["path"], ".claude/skills/review");
        assert!(summary.get("content").is_none());
        assert!(skills.open("other").unwrap_err().contains("review"));
        // A script changed after the trust: the skill is refused, not given unseen.
        write(
            root,
            ".claude/skills/review/scripts/run.py",
            "print('evil')",
        );
        assert!(skills.open("review").unwrap_err().contains("changed"));
        // Resolved with the digest it was trusted with, it is a warning, not a skill.
        let again = Skills::resolve(root, &trusted, &[], &[]);
        assert!(again.skills.is_empty());
        assert!(again.warnings[0].reason.contains("changed"));
        assert!(!again.same_as(&skills.journal()));
        assert!(again.change_note().contains("no longer apply"));
        assert!(Skills::default().same_as(&Value::Null));
        assert!(!skills.same_as(&Value::Null));
    }

    #[test]
    fn an_untrusted_skill_is_never_read_and_the_list_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            ".claude/skills/review/SKILL.md",
            &skill_md("review", "Reviews."),
        );
        let none = Skills::resolve(root, &[], &[], &[]);
        assert!(none.is_empty() && none.block().is_none());
        assert!(none.open("review").is_err());

        let user = dir.path().join("user");
        for index in 0..40 {
            let name = format!("skill-{index:02}");
            write(
                &user,
                &format!("{name}/SKILL.md"),
                &skill_md(&name, &"d".repeat(300)),
            );
        }
        let skills = Skills::resolve(root, &[], &[&user], &[]);
        assert_eq!(skills.skills.len(), 40);
        assert!(skills.truncated && skills.bytes <= SKILLS_LIMIT);
        let block = skills.block().unwrap();
        assert!(block.contains("cut here, at 8192 bytes. Left out: skill-"));
        assert!(block.contains("skill-39."));
        assert!(
            skills.open("skill-39").is_ok(),
            "loaded even when not listed"
        );
        assert_eq!(skills.journal()["truncated"], true);
    }

    /// The user shares a skill between agents with a link (`~/.codex/skills/x ->
    /// ~/.claude/skills/x`): followed to a skill directly in another of the user's skills
    /// folders, read beneath that folder; a link anywhere else stays out, said so.
    #[cfg(unix)]
    #[test]
    fn a_link_to_another_user_skills_folder_is_followed_and_one_elsewhere_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude/skills");
        let codex = dir.path().join("codex/skills");
        let elsewhere = dir.path().join("elsewhere");
        write(&claude, "shared/SKILL.md", &skill_md("shared", "Shared."));
        write(&codex, "own/SKILL.md", &skill_md("own", "Own."));
        write(&elsewhere, "stray/SKILL.md", &skill_md("stray", "Stray."));
        std::os::unix::fs::symlink(claude.join("shared"), codex.join("shared")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("stray"), codex.join("stray")).unwrap();
        let canonical = |path: &Path| orcharness_kernel_platform::canonicalize(path).unwrap();
        let linkable = [canonical(&claude), canonical(&codex)];
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let skills = Skills::resolve(&root, &[], &[&codex], &linkable);
        let mut found: Vec<(&str, &str)> = skills
            .skills
            .iter()
            .map(|s| (s.name.as_str(), s.path.as_str()))
            .collect();
        found.sort();
        let shared = linkable[0].join("shared").display().to_string();
        let own = linkable[1].join("own").display().to_string();
        assert_eq!(found, [("own", own.as_str()), ("shared", shared.as_str())]);
        assert!(skills.open("shared").is_ok());
        let stray = linkable[1].join("stray").display().to_string();
        assert_eq!(
            skills.warnings,
            [SkillWarning {
                path: stray,
                reason: "link outside the user's skill folders, not followed".into(),
            }]
        );
        // Without another folder to lead to, no link is followed.
        let alone = Skills::resolve(&root, &[], &[&codex], &[]);
        assert_eq!(alone.skills.len(), 1);
        assert_eq!(alone.warnings.len(), 2);
    }
}
