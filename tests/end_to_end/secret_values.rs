//! DEV-ESC-84: the values of the task's secret files are masked in every form a
//! cell may print them in, taint the task, and never reach the journal.
use crate::support::{git, python, tempdir, Collect};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use termorcharness::engine::{
    render_result, Engine, EngineError, EngineStep, ScriptedEngine, ToolResult,
};
use termorcharness::permissions::{Decision, PermissionMode, StaticApprover};
use termorcharness::redact::REDACTED;
use termorcharness::taint::TaintSource;
use termorcharness::{Harness, HarnessConfig};

/// No known token format: only its file says it is a secret.
const VALUE: &str = "Tr0ub4dor-and-3-horses";

fn repo_with_env(dir: &Path, env: &str) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".env"), env).unwrap();
    std::fs::write(repo.join("notes.txt"), "rien\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    repo
}

fn harness(dir: &Path) -> Harness {
    let approver = Arc::new(StaticApprover(Decision::Allow));
    let config = HarnessConfig::new(dir.join("data"));
    Harness::open(config, approver, Arc::new(Collect::default())).unwrap()
}

/// Plays its cells and keeps what the model would read of each result.
pub(crate) struct Recording {
    cells: ScriptedEngine,
    read: Arc<Mutex<Vec<String>>>,
}

impl Recording {
    pub(crate) fn new(cells: &[&str]) -> (Self, Arc<Mutex<Vec<String>>>) {
        let read = Arc::default();
        let engine = Self {
            cells: ScriptedEngine::from_cells(cells),
            read: Arc::clone(&read),
        };
        (engine, read)
    }
}

impl Engine for Recording {
    fn name(&self) -> &str {
        "scripted"
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.cells.start_turn(consigne)
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if let Some(result) = &last {
            self.read.lock().unwrap().push(render_result(result).1);
        }
        self.cells.next(last)
    }
}

/// The forms looked for in the data directory: as is, reversed, hex.
pub(crate) fn plain_forms(value: &str) -> Vec<String> {
    let hex: String = value.bytes().map(|b| format!("{b:02x}")).collect();
    vec![
        value.to_owned(),
        value.chars().rev().collect(),
        hex.clone(),
        hex.to_uppercase(),
    ]
}

/// Every file termorcharness wrote in `data` but the task's folder and its history,
/// which hold `.env` itself: the journal (SQLite and its WAL) and the transcripts.
pub(crate) fn written_by_termorcharness(data: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut folders = vec![data.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap().flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if ["worktrees", "repos", "scratch", "index"].contains(&name.to_str().unwrap_or("")) {
                continue;
            }
            if path.is_dir() {
                folders.push(path);
            } else {
                found.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    found
}

fn assert_absent_from(data: &Path, value: &str) {
    let files = written_by_termorcharness(data);
    assert!(
        files
            .iter()
            .any(|(p, _)| p.to_string_lossy().contains("journal.sqlite3")),
        "the journal is among the files searched"
    );
    for form in plain_forms(value) {
        for (path, bytes) in &files {
            let found = bytes.windows(form.len()).any(|w| w == form.as_bytes());
            // The form itself is never printed: a length and a path say enough.
            assert!(
                !found,
                "a form of {} chars in {}",
                form.len(),
                path.display()
            );
        }
    }
}

fn masked_forms(task: &termorcharness::Task) -> Vec<String> {
    let mut forms: Vec<String> = task
        .taint()
        .iter()
        .filter_map(|source| match source {
            TaintSource::Masked { at, file, form, .. } if at == "cell" && file == ".env" => Some(
                serde_json::to_value(form)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned(),
            ),
            _ => None,
        })
        .collect();
    forms.sort();
    forms.dedup();
    forms
}

/// The name of the file is built: nothing but the masking can see the value.
const READ_VALUE: &str =
    "v = [l.split('=', 1)[1].strip() for l in open('.e' + 'nv') if l.startswith('DB_')][0]\n";

#[test]
fn a_value_printed_in_any_form_is_masked_taints_the_task_and_stays_out_of_the_journal() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let env = format!("# local\nDB_PASSWORD={VALUE}\nPORT=8080\n");
    let repo = repo_with_env(dir.path(), &env);
    let harness = harness(dir.path());
    let mut task = harness.create_task(&repo, "masked-1", "HEAD").unwrap();
    let cell = format!(
        "{READ_VALUE}import base64\n\
         print('raw', v)\n\
         for prefix in ['', 'x', 'xy']:\n    \
             print('b64', base64.b64encode((prefix + v + '!').encode()).decode())\n\
         print('url', base64.urlsafe_b64encode(('?' + v).encode()).decode().rstrip('='))\n\
         print('rev', v[::-1])\n\
         print('hex', v.encode().hex())\n\
         print('HEX', v.encode().hex().upper())\n\
         v"
    );
    let (mut engine, read) = Recording::new(&[&cell]);
    harness.run_turn(&mut task, "Vérifie", &mut engine).unwrap();

    let read = read.lock().unwrap().join("\n");
    let lines: Vec<&str> = read
        .lines()
        .filter(|l| {
            ["raw", "b64", "url", "rev", "hex", "HEX"]
                .iter()
                .any(|p| l.starts_with(p))
        })
        .collect();
    assert_eq!(lines.len(), 8, "{read}");
    for line in &lines {
        assert!(
            line.contains(REDACTED),
            "every printed form is masked: {line}"
        );
    }
    for form in plain_forms(VALUE) {
        assert!(
            !read.contains(&form),
            "the model reads no form of the value"
        );
    }
    assert!(
        read.contains("--- value ---"),
        "the value of the last line is masked too"
    );
    assert_eq!(
        masked_forms(&task),
        ["base64", "hex", "raw", "reversed"],
        "{:?}",
        task.taint()
    );
    let events = harness.journal().task_events("masked-1").unwrap();
    let secrets = events.iter().find(|e| e.kind == "secrets.read").unwrap();
    assert_eq!(
        secrets.payload,
        serde_json::json!({ "files": [{ "path": ".env", "values": 1 }], "cut": false })
    );
    harness.close_task(task).unwrap();
    assert_absent_from(&dir.path().join("data"), VALUE);
}

/// A value cut between two writes of the cell is never published in part: the
/// start waits for the rest, then both leave masked.
#[test]
fn a_value_cut_between_two_chunks_is_masked_and_never_journaled_in_part() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo_with_env(dir.path(), &format!("DB_PASSWORD={VALUE}\n"));
    let harness = harness(dir.path());
    let mut task = harness.create_task(&repo, "masked-2", "HEAD").unwrap();
    let cell = format!(
        "{READ_VALUE}import sys, time\n\
         sys.stdout.write('before\\n'); sys.stdout.flush(); time.sleep(0.3)\n\
         sys.stdout.write('key: ' + v[:9]); sys.stdout.flush(); time.sleep(0.3)\n\
         sys.stdout.write(v[9:] + ' after\\n'); sys.stdout.flush()"
    );
    let (mut engine, read) = Recording::new(&[&cell]);
    harness.run_turn(&mut task, "Lis", &mut engine).unwrap();

    let read = read.lock().unwrap().join("\n");
    assert!(read.contains(&format!("key: {REDACTED} after")), "{read}");
    let events = harness.journal().task_events("masked-2").unwrap();
    let chunks: Vec<&str> = events
        .iter()
        .filter(|e| e.kind == "kernel.output")
        .filter_map(|e| e.payload["text"].as_str())
        .collect();
    assert_eq!(chunks.first(), Some(&"before\n"), "published as it comes");
    assert!(chunks.len() >= 2, "{} chunks", chunks.len());
    assert_eq!(chunks.concat(), format!("before\nkey: {REDACTED} after\n"));
    assert!(
        !chunks.iter().any(|c| c.contains(&VALUE[..9])),
        "the start of the value is never journaled alone"
    );
    assert_eq!(masked_forms(&task), ["raw"]);
    harness.close_task(task).unwrap();
    assert_absent_from(&dir.path().join("data"), VALUE);
}

/// A base64 value after `Bearer `: the `+` ends the token of the redaction, and the
/// value is masked whole all the same, in the journal as in what the model reads.
#[test]
fn a_base64_value_after_bearer_is_masked_whole() {
    if python().is_none() {
        return;
    }
    let value = "Fk3dQ9xLm2Vb7RtYp4Zw+Hn8/Jc5sKe1Ua6";
    let dir = tempdir();
    let repo = repo_with_env(dir.path(), &format!("DB_TOKEN={value}\n"));
    let harness = harness(dir.path());
    let mut task = harness.create_task(&repo, "masked-bearer", "HEAD").unwrap();
    let cell = format!("{READ_VALUE}print('Authorization: Bearer ' + v + ' end')\nv");
    let (mut engine, read) = Recording::new(&[&cell]);
    harness.run_turn(&mut task, "Lis", &mut engine).unwrap();

    let read = read.lock().unwrap().join("\n");
    assert!(
        read.contains(&format!("Authorization: Bearer {REDACTED} end")),
        "{read}"
    );
    let events = harness.journal().task_events("masked-bearer").unwrap();
    let chunks: String = events
        .iter()
        .filter(|e| e.kind == "kernel.output")
        .filter_map(|e| e.payload["text"].as_str())
        .collect();
    assert_eq!(chunks, format!("Authorization: Bearer {REDACTED} end\n"));
    let tail = &value[value.find('+').unwrap()..];
    assert!(
        !read.contains(tail),
        "the end of the value reaches the model"
    );
    assert!(!events.iter().any(|e| e.payload.to_string().contains(tail)));
    harness.close_task(task).unwrap();
    assert_absent_from(&dir.path().join("data"), value);
}

/// Configuration is not a secret: printing it masks nothing and taints nothing.
#[test]
fn banal_values_of_a_dotenv_mask_nothing() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let env = "PORT=8080\nDEBUG=true\nHOST=localhost\nNODE_ENV=production\n\
               APP_NAME=MyApplication\nREGION=us-east-1\nSECRET_KEY=short\n";
    let repo = repo_with_env(dir.path(), env);
    let harness = harness(dir.path());
    let mut task = harness.create_task(&repo, "masked-3", "HEAD").unwrap();
    let cell = "print('localhost production 8080 MyApplication us-east-1 true short')";
    let (mut engine, read) = Recording::new(&[cell]);
    harness.run_turn(&mut task, "Affiche", &mut engine).unwrap();

    let read = read.lock().unwrap().join("\n");
    assert!(read.contains("localhost production 8080 MyApplication us-east-1 true short"));
    assert!(!read.contains(REDACTED), "{read}");
    assert!(task.taint().is_empty(), "{:?}", task.taint());
    let events = harness.journal().task_events("masked-3").unwrap();
    let secrets = events.iter().find(|e| e.kind == "secrets.read").unwrap();
    assert_eq!(secrets.payload["files"][0]["values"], 0);
    harness.close_task(task).unwrap();
}

/// The kernel rewrites `.env` with a value nobody wrote in the code: it is read
/// again, and masked when the next turn prints it.
#[test]
fn a_dotenv_rewritten_by_a_cell_has_its_new_value_masked_at_the_next_turn() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo_with_env(dir.path(), &format!("DB_PASSWORD={VALUE}\n"));
    let harness = harness(dir.path());
    // Out of the sandbox: in Ask and Auto, `.env` is read-only for the kernel.
    let mut task = harness
        .create_task_with(&repo, "masked-4", "HEAD", PermissionMode::Full, None)
        .unwrap();
    let rewrite = "import secrets\n\
                   open('.e' + 'nv', 'w').write('DB_PASSWORD=Nw' + secrets.token_hex(12) + '\\n')";
    let (mut first, _) = Recording::new(&[rewrite]);
    harness.run_turn(&mut task, "Change", &mut first).unwrap();
    let env = std::fs::read_to_string(task.worktree.path.join(".env")).unwrap();
    let new_value = env.trim().strip_prefix("DB_PASSWORD=").unwrap().to_owned();
    assert_ne!(new_value, VALUE);

    let print = format!("{READ_VALUE}print('now', v)");
    let (mut second, read) = Recording::new(&[&print]);
    harness.run_turn(&mut task, "Lis", &mut second).unwrap();

    let read = read.lock().unwrap().join("\n");
    assert!(read.contains(&format!("now {REDACTED}")), "{read}");
    assert!(!read.contains(&new_value));
    let events = harness.journal().task_events("masked-4").unwrap();
    let reads = events.iter().filter(|e| e.kind == "secrets.read").count();
    assert_eq!(reads, 2, "read at the start, then once rewritten");
    harness.close_task(task).unwrap();
    assert_absent_from(&dir.path().join("data"), &new_value);
}

/// A long output whose known value the masking hid is not kept: the file would
/// hold it in clear, and read back once the value changed it would no longer be
/// masked.
// The kernel keeps a cut output only where it can open its folder safely (`dir_fd`):
// Windows says `unsupported` instead (`KeptStatus`, termorcharness-protocol).
#[cfg(not(windows))]
#[test]
fn a_long_output_holding_a_masked_value_is_not_kept() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let env = format!("DB_PASSWORD={VALUE}\n");
    let repo = repo_with_env(dir.path(), &env);
    let harness = crate::support::harness_with_flags(
        dir.path(),
        &["kernel.keep_outputs"],
        Arc::new(Collect::default()),
    );
    let mut task = harness.create_task(&repo, "masked-kept", "HEAD").unwrap();
    let cell = format!(
        "{READ_VALUE}for i in range(100):\n    print(i, 'y' * 500)\nprint(v)\nprint('z' * 500)"
    );
    let (mut engine, read) = Recording::new(&[&cell]);
    harness.run_turn(&mut task, "Affiche", &mut engine).unwrap();
    let shown = read.lock().unwrap().join("\n");
    assert!(!shown.contains(VALUE));
    assert!(
        shown.contains("was not saved: it held a secret value, masked above."),
        "{shown}"
    );
    // Settled by the kernel before it reads the next frame: shut down first.
    harness.close_task(task).unwrap();
    let outputs = dir.path().join("data/scratch/masked-kept/home/outputs");
    let left: Vec<_> = std::fs::read_dir(&outputs)
        .expect("the kernel wrote the output, then deleted it")
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// Emits one event that carries an image as a `data:` URL, then ends the turn.
struct ImageEvent {
    url: String,
    sent: bool,
}

impl Engine for ImageEvent {
    fn name(&self) -> &str {
        "scripted"
    }

    fn start_turn(&mut self, _consigne: &str) -> Result<(), EngineError> {
        Ok(())
    }

    fn next(&mut self, _last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if std::mem::replace(&mut self.sent, true) {
            return Ok(EngineStep::Done);
        }
        Ok(EngineStep::Event {
            kind: "item".into(),
            payload: serde_json::json!({ "imageUrl": self.url }),
        })
    }
}

/// The base64 of an image may hold, by chance, what a known token format looks like
/// (`AKIA` and sixteen letters). The image must be left out of the journal all the
/// same: redacting it first would make it no longer look like an image, and keep it whole.
#[test]
fn an_image_whose_base64_looks_like_a_token_is_still_left_out_of_the_journal() {
    let dir = tempdir();
    let repo = repo_with_env(dir.path(), &format!("DB_TOKEN={VALUE}\n"));
    let harness = harness(dir.path());
    let mut task = harness.create_task(&repo, "image-event", "HEAD").unwrap();
    let body = format!("iVBORw0KGgo{}AKIAABCDEFGHIJKLMNOPzz9", "A".repeat(200));
    let mut engine = ImageEvent {
        url: format!("data:image/png;base64,{body}"),
        sent: false,
    };
    harness.run_turn(&mut task, "Regarde", &mut engine).unwrap();

    let events = harness.journal().task_events("image-event").unwrap();
    let item = events
        .iter()
        .find(|e| e.kind == "engine.item")
        .expect("the engine's event is journaled");
    let journaled = item.payload["imageUrl"].as_str().unwrap();
    assert!(
        journaled.starts_with("[image image/png omise"),
        "the image stays in the journal: {journaled}"
    );
    assert!(!item.payload.to_string().contains(&"A".repeat(200)));
    harness.close_task(task).unwrap();
}
