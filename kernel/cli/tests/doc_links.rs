//! Relative Markdown links in the maintained documentation must point to files that exist in this repository.
//! Dated archives (`docs/archive/`) are historical records and are not checked.

use std::fs;
use std::path::{Path, PathBuf};

/// Top-level documents that must exist and are always checked.
const ROOT_DOCS: &[&str] = &[
    "README.md",
    "AGENTS.md",
    "rpc/README.md",
    "kernel/README.md",
    "bash/README.md",
    "bash/AGENTS.md",
    "bash/bench/README.md",
    "bash/bench/local/README.md",
    "bash/bench/tc/PROVENANCE.md",
];

#[test]
fn relative_markdown_links_resolve() {
    // The repository root, two levels above this package (kernel/cli).
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for name in ROOT_DOCS {
        let path = root.join(name);
        assert!(path.is_file(), "missing document: {name}");
        files.push(path);
    }
    for entry in read_dir(&root.join("docs/agents")) {
        if entry.extension().is_some_and(|ext| ext == "md") {
            files.push(entry);
        }
    }
    for entry in read_dir(&root.join("bash/docs/prd")) {
        if entry.extension().is_some_and(|ext| ext == "md") {
            files.push(entry);
        }
    }
    collect_named(&root.join("tools/bench"), "README.md", &mut files);
    collect_named(&root.join(".claude/skills"), "SKILL.md", &mut files);
    files.retain(|file| !file.starts_with(root.join("docs/archive")));
    files.sort();

    let mut broken = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", file.display()));
        let dir = file.parent().expect("a document has a parent directory");
        for (line, target) in relative_links(&text) {
            if !dir.join(&target).exists() {
                let shown = file.strip_prefix(&root).unwrap_or(file);
                broken.push(format!("{}:{line} -> {target}", shown.display()));
            }
        }
    }
    assert!(
        broken.is_empty(),
        "{} broken relative Markdown link(s):\n{}",
        broken.len(),
        broken.join("\n")
    );
}

fn read_dir(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("cannot list {}: {error}", dir.display()))
        .map(|entry| entry.expect("readable directory entry").path())
        .collect()
}

/// Every file called `name` under `dir`, at any depth. A missing `dir` contributes nothing.
fn collect_named(dir: &Path, name: &str, out: &mut Vec<PathBuf>) {
    if !dir.is_dir() {
        return;
    }
    for path in read_dir(dir) {
        if path.is_dir() {
            collect_named(&path, name, out);
        } else if path.file_name().is_some_and(|file| file == name) {
            out.push(path);
        }
    }
}

/// `(line number, target)` of each inline link `[text](target)` whose target is a relative path, with any
/// `#fragment` or `?query` removed. Fenced code blocks and inline code spans are ignored.
fn relative_links(text: &str) -> Vec<(usize, String)> {
    let mut links = Vec::new();
    let mut in_fence = false;
    for (index, line) in text.lines().enumerate() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let prose = without_code_spans(line);
        let mut rest = prose.as_str();
        while let Some(start) = rest.find("](") {
            rest = &rest[start + 2..];
            let Some(end) = rest.find(')') else { break };
            let raw = rest[..end].trim();
            rest = &rest[end + 1..];
            // Drop an optional title: [text](path "title").
            let raw = raw.split_whitespace().next().unwrap_or("");
            let raw = raw.trim_start_matches('<').trim_end_matches('>');
            if raw.is_empty()
                || raw.starts_with('#')
                || raw.starts_with("http://")
                || raw.starts_with("https://")
                || raw.starts_with("mailto:")
            {
                continue;
            }
            let target = raw.split(['#', '?']).next().unwrap_or("");
            if !target.is_empty() {
                links.push((index + 1, target.to_string()));
            }
        }
    }
    links
}

/// The line with every `` `code` `` span removed, so that example links inside code are not checked.
fn without_code_spans(line: &str) -> String {
    line.split('`')
        .enumerate()
        .filter(|(index, _)| index % 2 == 0)
        .map(|(_, part)| part)
        .collect()
}
