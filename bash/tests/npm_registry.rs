//! Paid end-to-end regression. Runs an installed Claude Code and pnpm in the native sandbox.
#![cfg(unix)]

use serde_json::Value;
use std::fs;
use std::process::Command;

#[test]
#[ignore = "uses two real Claude Code turns and downloads hono and zod from the npm registry"]
fn pnpm_add_installs_a_loadable_package() {
    let root = std::env::temp_dir().join(format!("orcharness-pnpm-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    fs::write(
        project.join("package.json"),
        r#"{"name":"registry-test","private":true,"engines":{"node":">=22"}}"#,
    )
    .unwrap();
    let first = "pnpm add hono && test -s pnpm-lock.yaml && node -e \"require('hono')\"";
    let second = "pnpm add zod && pnpm install --frozen-lockfile && node -e \"require('hono'); require('zod')\"";
    run(&project, root.join("first.jsonl"), first);
    assert!(project.join("pnpm-lock.yaml").is_file());
    assert!(project.join("node_modules/hono/package.json").is_file());
    run(&project, root.join("second.jsonl"), second);
    assert!(project.join("node_modules/zod/package.json").is_file());
    fs::remove_dir_all(root).unwrap();
}

fn run(project: &std::path::Path, journal: std::path::PathBuf, command: &str) {
    let prompt = format!(
        "Run only this command, once, without changing environment or configuration: `{command}`. Report the exit code."
    );
    let output = Command::new(env!("CARGO_BIN_EXE_orcharness-bash"))
        .args(["run", "--npm-registry", "--workdir"])
        .arg(project)
        .arg("--journal")
        .arg(&journal)
        .args(["--max-turns", "4", "--task", &prompt])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "runner failed, inspect {}",
        journal.display()
    );
    let rows: Vec<Value> = fs::read_to_string(&journal)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(rows.iter().any(|r| r["role"] == "proxy"
        && r["host"] == "registry.npmjs.org"
        && r["port"] == 443
        && r["decision"] == "allowed"));
    assert!(
        rows.iter()
            .any(|r| r["role"] == "tool" && r["command"] == command && r["exit_code"] == 0)
    );
    assert!(rows.iter().any(|r| r["role"] == "summary"
        && r["tool_calls"] == 1
        && r["tool_errors"] == 0
        && r["output_tokens"].as_u64().unwrap_or(0) > 0));
}
