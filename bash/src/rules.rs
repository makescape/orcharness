//! The instructions of a session that has a user (`--user-rules`, given by the daemon): the
//! user's own file, which their engine's CLI reads by itself and which Bash turns off with the
//! CLI's other settings, then the project's. The precedence is Kernel's
//! (docs/agents/project-rules.md). A run without the flag, as the bench's, reads the AGENTS.md
//! of its workdir alone and its prompt stays the same to the byte.

use crate::context::Files;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

/// Of one file, for the model: it is paid at each request.
const LIMIT: usize = 32 << 10;

const HEADER: &str = "\n# The user's instructions\n\nWritten by the user for every project: follow \
them. Where they name a tool you do not have, do the same with `bash`.\n\n";

/// The user's file for `engine`: its CLI's own (Claude Code, Codex), else orcharness's.
/// It is the user's: links are followed, and one that is there but does not read is an error to
/// fix, never another file in its place.
pub fn user(engine: &str) -> Result<Option<(PathBuf, String)>, String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let folder = |variable: &str, default: &str| {
        let set = std::env::var_os(variable).map(PathBuf::from);
        set.filter(|dir| dir.is_absolute())
            .or_else(|| Some(home.as_ref()?.join(default)))
    };
    let mut files = Vec::new();
    if engine.starts_with("claude") {
        files.extend(folder("CLAUDE_CONFIG_DIR", ".claude").map(|dir| dir.join("CLAUDE.md")));
    } else if engine == "codex" {
        for name in ["AGENTS.override.md", "AGENTS.md"] {
            files.extend(folder("CODEX_HOME", ".codex").map(|dir| dir.join(name)));
        }
    }
    files.extend(folder("XDG_CONFIG_HOME", ".config").map(|dir| dir.join("orcharness/AGENTS.md")));
    first(files)
}

fn first(files: Vec<PathBuf>) -> Result<Option<(PathBuf, String)>, String> {
    for path in files {
        let mut bytes = Vec::new();
        // A regular file only, through its links: opening a pipe would wait for a writer.
        let regular = std::fs::metadata(&path).and_then(|info| match info.is_file() {
            true => Ok(()),
            false => Err(std::io::Error::other("not a regular file")),
        });
        let read = regular
            .and_then(|()| File::open(&path))
            .and_then(|file| file.take(4 * LIMIT as u64).read_to_end(&mut bytes));
        match read {
            Ok(_) => return Ok(Some((path, String::from_utf8_lossy(&bytes).into_owned()))),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "Your instructions cannot be read ({}): {error}",
                    path.display()
                ));
            }
        }
    }
    Ok(None)
}

/// The part of the system prompt that takes the place of the workdir's AGENTS.md: `user`, then
/// the project's files.
pub fn section(files: &mut dyn Files, workdir: &Path, engine: &str, user: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(user) = user.map(str::trim_end).filter(|text| !text.is_empty()) {
        out.push_str(HEADER);
        push(&mut out, user, LIMIT);
    }
    for (name, text) in project(files, workdir, engine) {
        out.push_str(&format!("\n# {name}\n\n"));
        // The workdir's AGENTS.md stays whole, as without the flag.
        let limit = if name == "AGENTS.md" {
            usize::MAX
        } else {
            LIMIT
        };
        push(&mut out, text.trim_end(), limit);
    }
    out
}

/// What `engine` reads in the workdir by itself: CLAUDE.md for Claude, AGENTS.md for the
/// others; one that is alone serves them all.
fn project(files: &mut dyn Files, workdir: &Path, engine: &str) -> Vec<(&'static str, String)> {
    let mut read = |name: &'static str| {
        let text = files.read_confined(&workdir.join(name), workdir)?;
        Some((name, text))
    };
    if engine.starts_with("claude") {
        let names = ["CLAUDE.md", "CLAUDE.local.md"];
        let mut own: Vec<_> = names.into_iter().filter_map(&mut read).collect();
        if !own.is_empty() {
            // The one inclusion followed: AGENTS.md, as Kernel reads `@path` (`include.rs`):
            // once, right after the first file that includes it, before what comes next
            // (CLAUDE.local.md overrides it).
            let first = own
                .iter()
                .position(|(_, text)| includes(text).any(|path| path == "AGENTS.md"));
            if let Some(at) = first
                && let Some(shared) = read("AGENTS.md")
            {
                own.insert(at + 1, shared);
            }
            return own;
        }
    }
    let names = ["AGENTS.override.md", "AGENTS.md", "CLAUDE.md"];
    let names = &names[usize::from(engine != "codex")..];
    names
        .iter()
        .find_map(|name| read(name))
        .into_iter()
        .collect()
}

/// The files a CLAUDE.md of the workdir includes: its `@path` words outside code (fenced
/// blocks, inline spans), as paths of the workdir (`./a`, `b/../a`: `a`). None leaves it, nor
/// goes into `.git`. Kernel's rule (`kernel/core/src/harness/rules/include.rs`).
fn includes(text: &str) -> impl Iterator<Item = String> + '_ {
    let mut fenced = false;
    text.lines()
        .filter(move |line| {
            let fence = line.trim_start().starts_with("```");
            fenced ^= fence;
            !fence && !fenced
        })
        // The odd parts between backticks are code.
        .flat_map(|line| line.split('`').step_by(2))
        .flat_map(str::split_whitespace)
        .filter_map(|word| {
            let target = word.strip_prefix('@')?;
            let target = target.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']']);
            if target.is_empty()
                || target.starts_with(['/', '\\', '~'])
                || target.contains(['\\', ':'])
            {
                return None;
            }
            let mut parts: Vec<&str> = Vec::new();
            for part in target.split('/') {
                match part {
                    "" | "." => {}
                    ".." => {
                        parts.pop()?;
                    }
                    name if name.eq_ignore_ascii_case(".git") => return None,
                    name => parts.push(name),
                }
            }
            (!parts.is_empty()).then(|| parts.join("/"))
        })
}

fn push(out: &mut String, text: &str, limit: usize) {
    let end = (0..=limit.min(text.len()))
        .rev()
        .find(|end| text.is_char_boundary(*end));
    let kept = &text[..end.unwrap_or(0)];
    out.push_str(kept);
    if kept.len() < text.len() {
        out.push_str("\n[Cut here: the file is too long, its end is not given.]");
    }
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::Host;
    use std::fs;

    #[test]
    fn an_engine_s_own_user_file_comes_before_orcharness_s() {
        let dir = std::env::temp_dir().join(format!("ob-rules-user-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (own, shared) = (dir.join("CLAUDE.md"), dir.join("AGENTS.md"));
        let read = || first(vec![own.clone(), shared.clone()]);
        assert_eq!(read(), Ok(None));
        fs::write(&shared, "shared").unwrap();
        assert_eq!(read().unwrap().unwrap(), (shared.clone(), "shared".into()));
        fs::write(&own, "own").unwrap();
        assert_eq!(read().unwrap().unwrap(), (own.clone(), "own".into()));
        // There, but not a file that reads: said, not replaced by the other.
        fs::remove_file(&own).unwrap();
        fs::create_dir(&own).unwrap();
        assert!(read().unwrap_err().contains("cannot be read"));
        // A pipe is said at once, never opened; a link to a file reads.
        fs::remove_dir(&own).unwrap();
        let mut mkfifo = std::process::Command::new("mkfifo");
        assert!(mkfifo.arg(&own).status().unwrap().success());
        assert!(read().unwrap_err().contains("not a regular file"));
        fs::remove_file(&own).unwrap();
        std::os::unix::fs::symlink(&shared, &own).unwrap();
        assert_eq!(read().unwrap().unwrap(), (own.clone(), "shared".into()));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_engine_gets_the_project_file_it_reads_by_itself() {
        let dir = std::env::temp_dir().join(format!("ob-rules-project-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let given = |engine: &str| section(&mut Host, &dir, engine, None);
        assert_eq!(given("claude"), "");
        // Alone, a file serves every engine.
        fs::write(dir.join("CLAUDE.md"), "Claude rule.\n").unwrap();
        for engine in ["claude", "codex", "grok"] {
            assert_eq!(given(engine), "\n# CLAUDE.md\n\nClaude rule.\n");
        }
        fs::write(dir.join("AGENTS.md"), "Shared rule.").unwrap();
        assert_eq!(given("claude"), "\n# CLAUDE.md\n\nClaude rule.\n");
        assert_eq!(given("opencode"), "\n# AGENTS.md\n\nShared rule.\n");
        fs::write(dir.join("AGENTS.override.md"), "Codex rule.").unwrap();
        assert_eq!(given("codex"), "\n# AGENTS.override.md\n\nCodex rule.\n");
        assert_eq!(given("grok"), "\n# AGENTS.md\n\nShared rule.\n");
        fs::write(dir.join("CLAUDE.md"), "@./AGENTS.md").unwrap();
        fs::write(dir.join("CLAUDE.local.md"), "Mine. @AGENTS.md").unwrap();
        // Right after the first file that includes it, once: the local file comes after.
        assert_eq!(
            section(&mut Host, &dir, "claude", Some("Speak French.\n")),
            format!(
                "{HEADER}Speak French.\n\n# CLAUDE.md\n\n@./AGENTS.md\n\n# AGENTS.md\n\nShared \
                 rule.\n\n# CLAUDE.local.md\n\nMine. @AGENTS.md\n"
            )
        );
        // Included by the local file alone: after it.
        fs::write(dir.join("CLAUDE.md"), "Claude rule.").unwrap();
        let alone = section(&mut Host, &dir, "claude", None);
        let last = "# CLAUDE.local.md\n\nMine. @AGENTS.md\n\n# AGENTS.md\n\nShared rule.\n";
        assert!(alone.ends_with(last), "{alone}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn agents_md_is_included_by_a_real_include_only() {
        let found = |text: &str| includes(text).collect::<Vec<_>>();
        for text in [
            "@AGENTS.md",
            "See @./AGENTS.md.",
            "@docs/../AGENTS.md",
            "x\n@AGENTS.md)",
        ] {
            assert_eq!(found(text), ["AGENTS.md"], "{text}");
        }
        for text in [
            "Write `@AGENTS.md` to include it.",
            "```\n@AGENTS.md\n```",
            "@../AGENTS.md",
            "@/etc/AGENTS.md",
            "@.git/AGENTS.md",
            "mail@AGENTS.md",
        ] {
            assert!(found(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn a_long_file_is_cut_and_says_so() {
        let dir = std::env::temp_dir();
        let text = format!("{}é", "x".repeat(LIMIT - 1));
        let cut = section(&mut Host, &dir.join("ob-none"), "claude", Some(&text));
        assert!(
            cut.len() < LIMIT + 400 && cut.contains("x\n[Cut here"),
            "{}",
            cut.len()
        );
    }
}
