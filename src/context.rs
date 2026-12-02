//! Stable prompt prefix: system prompt, workdir AGENTS.md and the skills index.
//! Skill bodies are never inlined: the model reads them with bash on demand.

use std::path::Path;

const SYSTEM_PROMPT: &str = "You are a coding agent working in a Linux shell. \
Your only tool is `bash`: use it to inspect files, edit them and run commands. \
Work in the working directory unless told otherwise. Prefer short, non-interactive \
commands; long outputs are truncated. When a skill below matches the task, read its \
SKILL.md with `cat` before acting. When the task is done, reply with a short summary \
and no tool call.";

pub struct Skill {
    pub name: String,
    pub description: String,
    pub path: String,
}

/// Build the system prompt. Its bytes depend only on the files read, never on
/// the task, so it stays identical across turns and tasks (prompt cache).
/// `network` describes what the sandbox can reach (empty: no section).
pub fn system_prompt(workdir: &Path, skills_dir: &Path, network: &str) -> String {
    let mut out = format!(
        "{SYSTEM_PROMPT}\n\nWorking directory: {}\n",
        workdir.display()
    );
    if let Ok(agents) = std::fs::read_to_string(workdir.join("AGENTS.md")) {
        out.push_str("\n# AGENTS.md\n\n");
        out.push_str(agents.trim_end());
        out.push('\n');
    }
    let skills = load_skills(skills_dir);
    if !skills.is_empty() {
        out.push_str("\n# Skills (read with `cat <path>` when relevant)\n\n");
        for s in skills {
            out.push_str(&format!("- {}: {} ({})\n", s.name, s.description, s.path));
        }
    }
    if !network.is_empty() {
        out.push_str("\n# Network\n\n");
        out.push_str(network);
    }
    out
}

/// Read `<skills_dir>/*/SKILL.md` front matter, sorted by name.
pub fn load_skills(skills_dir: &Path) -> Vec<Skill> {
    let Ok(entries) = std::fs::read_dir(skills_dir) else {
        return Vec::new();
    };
    let mut skills: Vec<Skill> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path().join("SKILL.md");
            let text = std::fs::read_to_string(&path).ok()?;
            let dir_name = entry.file_name().to_string_lossy().into_owned();
            let (name, description) = parse_front_matter(&text);
            Some(Skill {
                name: name.unwrap_or(dir_name),
                description: description.unwrap_or_default(),
                path: path.display().to_string(),
            })
        })
        .collect();
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

fn parse_front_matter(text: &str) -> (Option<String>, Option<String>) {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (None, None);
    }
    let (mut name, mut description) = (None, None);
    for line in lines.take_while(|l| l.trim() != "---") {
        if let Some((key, value)) = line.split_once(':') {
            let value = value.trim().trim_matches('"').to_string();
            match key.trim() {
                "name" => name = Some(value),
                "description" => description = Some(value),
                _ => {}
            }
        }
    }
    (name, description)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_lists_skills_without_body() {
        let dir = std::env::temp_dir().join(format!("lh-ctx-{}", std::process::id()));
        let skills = dir.join("skills");
        std::fs::create_dir_all(skills.join("zeta")).unwrap();
        std::fs::create_dir_all(skills.join("alpha")).unwrap();
        std::fs::write(
            skills.join("zeta/SKILL.md"),
            "---\nname: zeta\ndescription: Last one.\n---\nSECRET BODY",
        )
        .unwrap();
        std::fs::write(skills.join("alpha/SKILL.md"), "no front matter").unwrap();
        std::fs::write(dir.join("AGENTS.md"), "Be terse.\n").unwrap();

        let prompt = system_prompt(&dir, &skills, "");
        assert!(prompt.contains("# AGENTS.md\n\nBe terse."));
        assert!(prompt.contains("- zeta: Last one. ("));
        assert!(prompt.find("- alpha:").unwrap() < prompt.find("- zeta:").unwrap());
        assert!(!prompt.contains("SECRET BODY"));
        assert_eq!(
            prompt,
            system_prompt(&dir, &skills, ""),
            "prefix must be stable"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
