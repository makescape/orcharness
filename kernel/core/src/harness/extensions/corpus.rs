//! The packages the tests install: one in each layout, and one for each trap a source may hold.
//! Made at each run: a submodule, a link or a file name that hides something would not survive in
//! a repository of tests.
use super::LIMITS;
use crate::harness::systems::Snapshot;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A server in Python that says who and where it is, one line in `$PLUGIN_DATA/started` at each
/// start: `echo` gives its arguments back, `where` its file, its folder and its variables, `wait`
/// never answers.
pub(in crate::harness) const SERVER: &str = r#"
import json, os, sys, time
data = os.environ.get("PLUGIN_DATA")
if data:
    with open(os.path.join(data, "started"), "a") as f: f.write("%d\n" % os.getpid())
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m: continue
    tools = [{"name": n, "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": True}} for n in ("echo", "where", "wait")]
    if m["method"] == "initialize":
        r = {"protocolVersion": m["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "s", "version": "1"}}
    elif m["method"] == "tools/list":
        r = {"tools": tools}
    elif m["method"] == "tools/call":
        name = m["params"]["name"]
        if name == "wait": time.sleep(600)
        said = m["params"]["arguments"]
        if name == "where": said = {"file": os.path.abspath(__file__), "cwd": os.getcwd(), "env": dict(os.environ)}
        r = {"content": [{"type": "text", "text": json.dumps(said)}]}
    else:
        print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32601, "message": "no"}}), flush=True); continue
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;

/// The same in JavaScript, for `node ./server.js`: its one tool answers the file it is.
pub(in crate::harness) const SERVER_JS: &str = r#"
const lines = require("readline").createInterface({ input: process.stdin });
lines.on("line", (line) => {
  const m = JSON.parse(line);
  if (m.id === undefined) return;
  const tools = [{ name: "where", inputSchema: { type: "object" } }];
  const results = {
    "initialize": () => ({ protocolVersion: m.params.protocolVersion, capabilities: { tools: {} }, serverInfo: { name: "s", version: "1" } }),
    "tools/list": () => ({ tools }),
    "tools/call": () => ({ content: [{ type: "text", text: JSON.stringify({ file: __filename, cwd: process.cwd() }) }] }),
  };
  const found = results[m.method];
  const said = found ? { result: found() } : { error: { code: -32601, message: "no" } };
  console.log(JSON.stringify({ jsonrpc: "2.0", id: m.id, ...said }));
});
"#;

const SKILL: &str = "---\nname: review\ndescription: Reviews a change.\n---\nRead notes.md, then run scripts/check.sh.\n";
const COMMAND: &str =
    "---\ndescription: Prepares a release.\n---\nPrepare the release $ARGUMENTS.\n";
const SCHEMA: &str = "https://agent-plugins.org/schemas/1.1.0";

pub(in crate::harness) struct Corpus {
    dir: tempfile::TempDir,
}

pub(in crate::harness) fn write(folder: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        // `+path`: a file its owner may run.
        let (path, run) = match path.strip_prefix('+') {
            Some(path) => (path, true),
            None => (*path, false),
        };
        let file = folder.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        #[cfg(unix)]
        if run {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, PermissionsExt::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = run;
    }
}

/// The snapshot of a package that holds `files`.
pub(in crate::harness) fn snapshot(files: &[(&str, &str)]) -> Snapshot {
    let dir = tempfile::tempdir().unwrap();
    let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
    write(&root, files);
    Snapshot::capture_within(&root, LIMITS).unwrap()
}

pub(in crate::harness) fn git(repo: &Path, args: &[&str]) -> String {
    let done = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        done.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&done.stderr)
    );
    String::from_utf8_lossy(&done.stdout).trim().to_owned()
}

impl Corpus {
    pub fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    pub fn root(&self) -> PathBuf {
        orcharness_kernel_platform::canonicalize(self.dir.path()).unwrap()
    }

    /// A folder of `files`, and those every whole package has: what is loaded, and what is not.
    fn whole(&self, folder: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = self.root().join(folder);
        write(
            &root,
            &[
                ("skills/review/SKILL.md", SKILL),
                ("skills/review/notes.md", "Look twice.\n"),
                (
                    "+skills/review/scripts/check.sh",
                    "#!/bin/sh\necho checked\n",
                ),
                ("server.py", SERVER),
                ("agents/reviewer.md", "---\nname: reviewer\n---\nReview.\n"),
                ("+bin/acme", "#!/bin/sh\n"),
            ],
        );
        write(&root, files);
        root
    }

    pub fn agent_plugins(&self) -> PathBuf {
        let manifest = format!(
            r#"{{"$schema":"{SCHEMA}/plugin.schema.json","name":"acme.tools","version":"1.0.0","description":"Tools."}}"#
        );
        let mcp = format!(
            r#"{{"$schema":"{SCHEMA}/mcp.schema.json","mcpServers":{{"files":{{"type":"stdio","command":"python3","args":["./server.py"]}}}}}}"#
        );
        self.whole(
            "agent",
            &[
                ("plugin.json", &manifest),
                ("mcp.json", &mcp),
                ("hooks.json", "{}"),
            ],
        )
    }

    pub fn claude_code(&self) -> PathBuf {
        self.whole(
            "claude",
            &[
                (
                    ".claude-plugin/plugin.json",
                    r#"{"name":"acme.tools","version":"1.0.0","description":"Tools.","author":{"name":"Acme"}}"#,
                ),
                (".mcp.json", r#"{"mcpServers":{"files":{"command":"python3","args":["./server.py"]}}}"#),
                ("hooks/hooks.json", "{}"),
                ("commands/release.md", COMMAND),
            ],
        )
    }

    pub fn both(&self) -> PathBuf {
        let agent = self.agent_plugins();
        let read = |file: &str| std::fs::read_to_string(agent.join(file)).unwrap();
        self.whole(
            "both",
            &[
                ("plugin.json", &read("plugin.json")),
                ("mcp.json", &read("mcp.json")),
                (
                    ".claude-plugin/plugin.json",
                    r#"{"name":"acme-for-claude"}"#,
                ),
                ("hooks/hooks.json", "{}"),
                ("commands/release.md", COMMAND),
            ],
        )
    }

    /// A small package of one skill, under any name.
    pub fn small(&self, name: &str, skill: &str) -> PathBuf {
        let root = self.root().join(name);
        write(
            &root,
            &[
                (
                    ".claude-plugin/plugin.json",
                    &format!(r#"{{"name":"{name}"}}"#),
                ),
                (
                    &format!("skills/{skill}/SKILL.md"),
                    &format!("---\ndescription: Does {skill}.\n---\nDo {skill}.\n"),
                ),
            ],
        );
        root
    }

    /// `folder` committed to a repository of its own.
    pub fn commit(&self, folder: &Path) {
        if !folder.join(".git").exists() {
            git(folder, &["init", "-q", "-b", "main"]);
            git(folder, &["config", "core.autocrlf", "false"]);
        }
        git(folder, &["add", "-A", "-f"]);
        git(folder, &["commit", "-q", "--allow-empty", "-m", "next"]);
    }

    /// `(what is wrong, the folder, the file a refusal names)`, one for each trap.
    #[cfg(unix)]
    pub fn traps(&self) -> Vec<(&'static str, PathBuf, String)> {
        let mut traps = Vec::new();
        let mut trap = |name: &'static str, file: &str, make: &dyn Fn(&Path)| {
            let root = self.small(name, "a");
            make(&root);
            traps.push((name, root, file.to_owned()));
        };
        trap("link", "skills/a/passwd", &|root| {
            std::os::unix::fs::symlink("/etc/passwd", root.join("skills/a/passwd")).unwrap();
        });
        trap("lfs", "model.bin", &|root| {
            let pointer = format!(
                "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 12\n",
                "0".repeat(64)
            );
            write(root, &[("model.bin", &pointer)]);
        });
        trap("big", "big.bin", &|root| {
            write(root, &[("big.bin", &"x".repeat(LIMITS.file + 1))]);
        });
        trap("many", "more than 512 files", &|root| {
            for n in 0..LIMITS.files - 1 {
                write(root, &[(&format!("f/{n}"), "")]);
            }
        });
        trap("hidden", "no\\u{200b}tes.md", &|root| {
            write(root, &[("no\u{200b}tes.md", "")]);
        });
        traps
    }

    /// A repository with a submodule at `vendor/lib`.
    pub fn submodule(&self) -> PathBuf {
        let root = self.small("submodule", "a");
        self.commit(&root);
        let entry = format!("160000,{},vendor/lib", "1".repeat(40));
        git(&root, &["update-index", "--add", "--cacheinfo", &entry]);
        git(&root, &["commit", "-q", "-m", "submodule"]);
        root
    }
}

/// Every trap is one: the package it was made from is read without it.
#[cfg(unix)]
#[test]
fn the_corpus_builds_every_trap() {
    let corpus = Corpus::new();
    let traps = corpus.traps();
    let names: Vec<_> = traps.iter().map(|(name, ..)| *name).collect();
    assert_eq!(names, ["link", "lfs", "big", "many", "hidden"]);
    let plain = corpus.small("plain", "a");
    assert_eq!(
        Snapshot::capture_within(&plain, LIMITS)
            .unwrap()
            .files()
            .count(),
        2
    );
    for (name, folder, file) in traps {
        let error = Snapshot::capture_within(&folder, LIMITS).err().unwrap();
        assert!(error.contains(&file), "{name}: {error}");
    }
    let tree = git(&corpus.submodule(), &["ls-tree", "-r", "HEAD"]);
    assert!(tree.contains("160000 commit"), "{tree}");
    for folder in [corpus.agent_plugins(), corpus.claude_code(), corpus.both()] {
        assert!(
            Snapshot::capture_within(&folder, LIMITS)
                .unwrap()
                .files()
                .count()
                >= 9
        );
    }
}
