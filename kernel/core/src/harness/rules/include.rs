//! `@path` inclusions of a rule file, followed only inside the task's folder.
use super::block::{read_of, Audience, Origin, Read, Skipped, FILE_LIMIT, MAX_DEPTH};
use crate::harness::fs::read_beneath;
use crate::taint::is_secret_path;
use std::path::Path;

/// A file of the folder, then the files it includes, each once for the engines
/// of the file that includes it: the task's folder and that audience are `at`.
pub(super) fn include(
    at: (&Path, Audience),
    path: String,
    data: &[u8],
    depth: usize,
    seen: &mut Vec<(String, Audience)>,
    reads: &mut Vec<Read>,
    skipped: &mut Vec<Skipped>,
) {
    let (root, audience) = at;
    seen.push((path.clone(), audience));
    let mut read = read_of(path.clone(), Origin::Project, data);
    read.file.audience = audience;
    let targets = match depth < MAX_DEPTH {
        true => inclusions(&read.text),
        false => Vec::new(),
    };
    reads.push(read);
    let base = path.rsplit_once('/').map_or("", |(dir, _)| dir);
    for target in targets {
        let Some(target) = resolve(base, &target) else {
            continue;
        };
        if seen.contains(&(target.clone(), audience)) {
            continue;
        }
        if is_secret_path(&target) {
            seen.push((target.clone(), audience));
            skipped.push(Skipped {
                path: target,
                reason: "secret file cannot be included in project rules".into(),
            });
            continue;
        }
        match read_beneath(root, &target, FILE_LIMIT) {
            Ok((data, _)) => include(at, target, &data, depth + 1, seen, reads, skipped),
            // A word that only looks like a path (`@types/node`, a handle).
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                seen.push((target.clone(), audience));
                skipped.push(Skipped {
                    path: target,
                    reason: e.to_string(),
                });
            }
        }
    }
}

/// `@path` words outside code, as Claude Code reads them in a `CLAUDE.md`.
fn inclusions(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        // Inline code spans: the odd parts between backticks.
        for (part, outside) in line.split('`').zip([true, false].into_iter().cycle()) {
            if !outside {
                continue;
            }
            for word in part.split_whitespace() {
                let Some(target) = word.strip_prefix('@') else {
                    continue;
                };
                let target = target.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']']);
                if !target.is_empty() && !found.iter().any(|f| f == target) {
                    found.push(target.to_owned());
                }
            }
        }
    }
    found
}

/// `target` from the folder `base`, as a normalized path inside the folder: an
/// absolute path, `~`, a way out by `..` or into `.git` is no inclusion.
fn resolve(base: &str, target: &str) -> Option<String> {
    if target.starts_with(['/', '\\', '~']) || target.contains(['\\', ':']) {
        return None;
    }
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{Rules, RulesFor};

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn sensitive_includes_are_skipped_and_reported_without_reading_their_text() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(root, "AGENTS.md", "@.env @docs/guide.md @.env.example");
        write(root, ".env", "SYNTHETIC_DOTENV_MARKER");
        write(root, ".env.example", "Ordinary environment template.");
        write(
            root,
            "docs/guide.md",
            "Ordinary project instructions. @../keys/id_rsa",
        );
        write(root, "keys/id_rsa", "SYNTHETIC_KEY_MARKER");
        let rules = Rules::read(root, "", &[]);
        let block = rules.block(RulesFor::Codex).unwrap();
        assert!(block.contains("Ordinary project instructions."));
        assert!(block.contains("Ordinary environment template."));
        assert!(!block.contains("SYNTHETIC_DOTENV_MARKER"));
        assert!(!block.contains("SYNTHETIC_KEY_MARKER"));
        let report = rules.journal();
        let skipped = report["skipped"].as_array().unwrap();
        assert_eq!(skipped.len(), 2);
        assert_eq!(skipped[0]["path"], ".env");
        assert_eq!(skipped[1]["path"], "keys/id_rsa");
        assert!(skipped
            .iter()
            .all(|entry| entry["reason"].as_str().unwrap().contains("secret")));
        let paths: Vec<_> = rules.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["AGENTS.md", "docs/guide.md", ".env.example"]);
    }

    #[test]
    fn inclusions_stay_inside_the_folder_and_outside_code() {
        let dir = tempfile::tempdir().unwrap();
        let (root, outside) = (dir.path().join("repo"), dir.path().join("secret.md"));
        std::fs::write(&outside, "SECRET").unwrap();
        write(
            &root,
            "AGENTS.md",
            "See @docs/style.md, @../secret.md and @/etc/hosts.\n`@docs/code.md`\n```\n@docs/fence.md\n```\nkevin@docs/mail.md @types/node",
        );
        write(&root, "docs/style.md", "Style: @nested.md");
        write(&root, "docs/nested.md", "Nested rule. @../AGENTS.md");
        write(&root, "docs/code.md", "CODE");
        write(&root, "docs/fence.md", "FENCE");
        let rules = Rules::read(&root, "", &[]);
        let paths: Vec<&str> = rules.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["AGENTS.md", "docs/style.md", "docs/nested.md"]);
        let block = rules.block(RulesFor::Codex).unwrap();
        for absent in ["SECRET", "CODE", "FENCE"] {
            assert!(!block.contains(absent), "{absent}");
        }
        assert_eq!(resolve("docs", "../../x.md"), None);
        assert_eq!(resolve("", ".git/config"), None);
        assert_eq!(resolve("a", "./b/../c.md").as_deref(), Some("a/c.md"));
    }
}
