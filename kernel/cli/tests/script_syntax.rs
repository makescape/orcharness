//! Every tracked Python and TypeScript script must parse. Nothing else runs most bench and release scripts before a
//! release, so a textual rename that turns an identifier into `name-with-dashes` would ship unnoticed.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn tracked(root: &Path, patterns: &[&str]) -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "--"])
        .args(patterns)
        .output()
        .expect("git runs");
    assert!(output.status.success(), "git ls-files failed");
    String::from_utf8(output.stdout)
        .expect("utf-8 paths")
        .lines()
        .filter(|path| !path.contains("node_modules/"))
        .map(str::to_owned)
        .collect()
}

/// Runs `program args`, feeds it one path per line, and returns its stdout: the paths that do not parse.
fn failures(root: &Path, program: &str, args: &[&str], files: &[String]) -> Option<String> {
    let mut child = match Command::new(program)
        .args(args)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            eprintln!("SKIPPED {program} syntax check: {program} not runnable ({error})");
            return None;
        }
    };
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(files.join("\n").as_bytes())
        .expect("write the file list");
    let output = child.wait_with_output().expect("checker ends");
    assert!(output.status.success(), "{program} checker failed to run");
    Some(String::from_utf8(output.stdout).expect("utf-8 output"))
}

#[test]
fn tracked_scripts_parse() {
    // The repository root, two levels above this package (kernel/cli).
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let python = tracked(&root, &["*.py"]);
    let typescript = tracked(&root, &["*.ts", "*.mjs"]);
    assert!(
        !python.is_empty() && !typescript.is_empty(),
        "no script found"
    );

    let mut broken = String::new();
    if let Some(out) = failures(
        &root,
        "python3",
        &[
            "-I",
            "-c",
            "import ast, sys\nfor p in sys.stdin.read().split():\n    try: ast.parse(open(p, encoding='utf-8').read(), p)\n    except SyntaxError as e: print(f'{p}:{e.lineno}: {e.msg}')",
        ],
        &python,
    ) {
        broken.push_str(&out);
    }
    if let Some(out) = failures(
        &root,
        "bun",
        &[
            "-e",
            "const t = new Bun.Transpiler({ loader: 'ts' }); for (const p of (await Bun.stdin.text()).split('\\n')) { try { t.transformSync(await Bun.file(p).text()) } catch (e) { console.log(`${p}: ${String(e).split('\\n')[0]}`) } }",
        ],
        &typescript,
    ) {
        broken.push_str(&out);
    }
    assert!(broken.is_empty(), "scripts that do not parse:\n{broken}");
}
