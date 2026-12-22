//! DEV-ESC-94: a cell that writes a secret file and prints it in the same cell.
//! The output is published as it comes until a secret file changes; from then
//! on it waits for the end of the cell, when the file's value is known, and
//! leaves masked. No chunk, no host call and no event shown to the console
//! carries the value, whatever wrote the file.
use crate::secret_values::{plain_forms, written_by_orcharness, Recording};
use crate::support::{git, python, tempdir, Collect};
use orcharness_kernel::kernel::{ExecHandler, KernelSupervisor, Outcome};
use orcharness_kernel::permissions::{Decision, PermissionMode, StaticApprover};
use orcharness_kernel::protocol::Stream;
use orcharness_kernel::redact::REDACTED;
use orcharness_kernel::taint::TaintSource;
use orcharness_kernel::{Harness, HarnessConfig, Task};
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A repository without any secret file, which ignores them: `kernel.files`
/// does not list an ignored `.env`.
fn repo(dir: &Path) -> std::path::PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".env*\nvalue-*.txt\n").unwrap();
    std::fs::write(repo.join("notes.txt"), "rien\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    repo
}

fn harness(dir: &Path) -> (Harness, Arc<Collect>) {
    let sink = Arc::new(Collect::default());
    let config = HarnessConfig::new(dir.join("data"));
    let approver = Arc::new(StaticApprover(Decision::Allow));
    let harness = Harness::open(config, approver, Arc::clone(&sink) as _).unwrap();
    (harness, sink)
}

/// The value a cell made, which it also wrote to `value-<name>.txt`: the test
/// learns it there, the journal never.
fn value_of(task: &Task, name: &str) -> String {
    let path = task.worktree.path.join(format!("value-{name}.txt"));
    std::fs::read_to_string(path).unwrap()
}

/// A value nobody wrote in the code: made by the cell, kept for the test.
fn make_value(name: &str) -> String {
    format!(
        "import base64, os, secrets, shutil, subprocess, sys, time\n\
         v = 'Wr1' + secrets.token_hex(12)\n\
         open('value-{name}.txt', 'w').write(v)\n"
    )
}

/// Every form searched in the data directory: as is, reversed, hex, base64.
fn forms(value: &str) -> Vec<String> {
    let mut forms = plain_forms(value);
    forms.push(base64(value.as_bytes()));
    forms
}

/// Standard base64 with padding, as Python's `base64.b64encode`.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(match i <= chunk.len() {
                true => char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]),
                false => '=',
            });
        }
    }
    out
}

#[test]
fn base64_is_pythons() {
    assert_eq!(base64(b"Wr1"), "V3Ix");
    assert_eq!(base64(b"Wr1a"), "V3IxYQ==");
    assert_eq!(base64(b"Wr1ab"), "V3IxYWI=");
}

/// No form of `value` in the journal (SQLite and WAL), the transcripts, nor
/// any event the console was shown.
fn assert_nowhere(data: &Path, sink: &Collect, value: &str) {
    let files = written_by_orcharness(data);
    assert!(files
        .iter()
        .any(|(p, _)| p.to_string_lossy().contains("journal.sqlite3")));
    let shown = serde_json::to_string(&*sink.0.lock().unwrap()).unwrap();
    for form in forms(value) {
        for (path, bytes) in &files {
            let found = bytes.windows(form.len()).any(|w| w == form.as_bytes());
            assert!(
                !found,
                "a form of {} chars in {}",
                form.len(),
                path.display()
            );
        }
        assert!(
            !shown.contains(&form),
            "a form of {} chars shown to the console",
            form.len()
        );
    }
}

fn masked(task: &Task, file: &str) -> Vec<String> {
    let mut forms: Vec<String> = task
        .taint()
        .iter()
        .filter_map(|source| match source {
            TaintSource::Masked { file: f, form, .. } if f == file => Some(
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

/// The ticket's case: `.env` created by the cell, printed as is, cut between
/// two writes and in base64, then the cell's last line is the value itself.
#[test]
fn a_dotenv_written_then_printed_in_the_same_cell_never_reaches_the_journal() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let (harness, sink) = harness(dir.path());
    // Out of the sandbox: `.env` is read-only for a sandboxed kernel.
    let mut task = harness
        .create_task_with(&repo, "written-1", "HEAD", PermissionMode::Full, None)
        .unwrap();
    // The name is built: only the masking can find the value.
    let cell = format!(
        "{}print('first')\n\
         os.makedirs('pkg/__pycache__', exist_ok=True)\n\
         open('pkg/notes.md', 'w').write('ordinary')\n\
         print('second')\n\
         time.sleep(0.4)\n\
         orcharness.info()\n\
         open('.e' + 'nv', 'w').write('API_TOKEN=' + v + '\\n')\n\
         print('raw', v)\n\
         sys.stdout.write('cut ' + v[:7]); sys.stdout.flush(); time.sleep(0.2)\n\
         sys.stdout.write(v[7:] + ' end\\n'); sys.stdout.flush()\n\
         print('b64', base64.b64encode(v.encode()).decode())\n\
         orcharness.info()\n\
         print('last')\n\
         v",
        make_value("dotenv")
    );
    let (mut engine, read) = Recording::new(&[&cell]);
    harness.run_turn(&mut task, "Crée", &mut engine).unwrap();
    let value = value_of(&task, "dotenv");

    // What the model reads: every form masked, the last line's value too.
    let read = read.lock().unwrap().join("\n");
    assert!(read.contains(&format!("raw {REDACTED}")), "{read}");
    assert!(read.contains(&format!("cut {REDACTED} end")), "{read}");
    assert!(read.contains(&format!("b64 {REDACTED}")), "{read}");
    assert!(read.contains("--- value ---"), "{read}");
    assert!(!read.contains(&value));

    // Published as it came until `.env` changed, then held to the end of the cell.
    let events = harness.journal().task_events("written-1").unwrap();
    let order: Vec<String> = events
        .iter()
        .filter_map(|e| match e.kind.as_str() {
            "kernel.output" => Some(e.payload["text"].as_str().unwrap().to_owned()),
            "host.call" | "kernel.result" => Some(e.kind.clone()),
            _ => None,
        })
        .collect();
    // The start of the value waited for the rest, never journaled alone.
    assert!(order.contains(&"cut ".to_owned()), "{order:?}");
    // A frame is what one read of the kernel's output pipe got: lines written close
    // together may share one.
    let mut merged: Vec<String> = Vec::new();
    let text = |item: &str| item != "host.call" && item != "kernel.result";
    for item in order {
        match merged.last_mut() {
            Some(last) if text(last) && text(&item) => last.push_str(&item),
            _ => merged.push(item),
        }
    }
    assert_eq!(
        merged,
        [
            "first\nsecond\n".to_owned(),
            "host.call".to_owned(),
            "host.call".to_owned(),
            format!("raw {REDACTED}\ncut {REDACTED} end\nb64 {REDACTED}\nlast\n"),
            "kernel.result".to_owned(),
        ],
        "an ordinary file streams, a secret file holds the rest back"
    );
    // Output that waits for a look is published within milliseconds, not at
    // the next frame: `second` is journaled well before the call that follows
    // the sleep.
    let at = |text: &str| {
        events
            .iter()
            .find(|e| {
                e.kind == "kernel.output"
                    && e.payload["text"]
                        .as_str()
                        .is_some_and(|frame| frame.contains(text))
            })
            .map(|e| e.ts_ms)
            .unwrap()
    };
    let call = events.iter().find(|e| e.kind == "host.call").unwrap();
    assert!(
        at("second\n") + 300 <= call.ts_ms,
        "second at {}, call at {}",
        at("second\n"),
        call.ts_ms
    );
    let result = events.iter().find(|e| e.kind == "kernel.result").unwrap();
    assert!(
        result.payload.to_string().contains(REDACTED),
        "the last line's value is masked in the journal too"
    );
    // Made by the cell, its kernel seen opening it: the task's own, masked all the same,
    // tainting nothing.
    assert_eq!(task.taint(), [], "{:?}", task.taint());
    assert!(!task
        .taint()
        .iter()
        .any(|s| matches!(s, TaintSource::File { .. })));
    let reads: Vec<&serde_json::Value> = events
        .iter()
        .filter(|e| e.kind == "secrets.read")
        .map(|e| &e.payload)
        .collect();
    assert_eq!(
        reads,
        [&serde_json::json!({ "files": [{ "path": ".env", "values": 1 }], "cut": false })],
        "ignored by git, found all the same"
    );
    harness.close_task(task).unwrap();
    assert_nowhere(&dir.path().join("data"), &sink, &value);
}

/// Inside the sandbox, every other way a cell may write a secret file: a
/// subprocess in new folders, `shutil.copy`, a rename from a temporary file,
/// a write still in the buffer when it prints (its value cut between two
/// chunks), a file removed before the end of the cell, and `orcharness.write_file`.
#[test]
fn a_secret_file_written_any_other_way_is_masked_before_its_value_is_journaled() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let (harness, sink) = harness(dir.path());
    let mut task = harness.create_task(&repo, "written-2", "HEAD").unwrap();
    let cells: Vec<(&str, &str, String)> = vec![
        (
            "subprocess",
            "apps/web/.env",
            "subprocess.run([sys.executable, '-c', \
             \"import os, sys; os.makedirs('apps/web'); \
             open('apps/web/.env', 'w').write('SECRET_KEY=' + sys.argv[1])\", v], check=True)\n\
             print('subprocess', v)"
                .into(),
        ),
        (
            "copy",
            ".env.local",
            "open('creds.txt', 'w').write('DB_PASSWORD=' + v)\n\
             shutil.copy('creds.txt', '.e' + 'nv.local')\n\
             os.remove('creds.txt')\n\
             print('copy', v)"
                .into(),
        ),
        (
            "rename",
            "apps/.env.production",
            "open('apps/next.tmp', 'w').write('STRIPE_KEY=' + v)\n\
             os.replace('apps/next.tmp', 'apps/.e' + 'nv.production')\n\
             print('rename', base64.b64encode(v.encode()).decode())"
                .into(),
        ),
        (
            "buffered",
            ".env.test",
            "with open('.e' + 'nv.test', 'w') as f:\n    \
                 f.write('AUTH_SECRET=' + v + '\\n')\n    \
                 sys.stdout.write('buffered ' + v[:5]); sys.stdout.flush(); time.sleep(0.2)\n    \
                 print(v[5:])"
                .into(),
        ),
        (
            "removed",
            ".env.staging",
            // The host call makes sure the host saw the print before the removal:
            // a file gone before the host reads the output is not known (limit).
            "open('.e' + 'nv.staging', 'w').write('SESSION_SECRET=' + v)\n\
             print('removed', v)\n\
             orcharness.info()\n\
             os.remove('.e' + 'nv.staging')"
                .into(),
        ),
        (
            "host",
            "deploy/.env.ci",
            "os.makedirs('deploy')\n\
             orcharness.write_file('deploy/.e' + 'nv.ci', 'CI_TOKEN=' + v + '\\n')\n\
             print('host', v)"
                .into(),
        ),
    ];
    let cells: Vec<(&str, &str, String)> = cells
        .into_iter()
        .map(|(name, file, code)| (name, file, format!("{}{code}", make_value(name))))
        .collect();
    let codes: Vec<&str> = cells.iter().map(|(_, _, code)| code.as_str()).collect();
    let (mut engine, read) = Recording::new(&codes);
    harness.run_turn(&mut task, "Écris", &mut engine).unwrap();

    let read = read.lock().unwrap().join("\n");
    for (name, file, _) in &cells {
        let value = value_of(&task, name);
        assert!(!read.contains(&value), "{name}: {read}");
        assert!(
            read.contains(&format!("{name} {REDACTED}")),
            "{name}: {read}"
        );
        // The task's own file taints nothing, masked all the same: its kernel opened it to
        // write or put it in place, a command it ran names it, or it had the host write it.
        assert!(masked(&task, file).is_empty(), "{name}: {:?}", task.taint());
    }
    let events = harness.journal().task_events("written-2").unwrap();
    let call = events
        .iter()
        .find(|e| e.kind == "host.call" && e.payload["method"] == "fs.write")
        .unwrap();
    assert!(
        call.payload.to_string().contains(REDACTED),
        "orcharness.write_file is masked before it runs"
    );
    let values: Vec<String> = cells
        .iter()
        .map(|(name, _, _)| value_of(&task, name))
        .collect();
    harness.close_task(task).unwrap();
    for value in values {
        assert_nowhere(&dir.path().join("data"), &sink, &value);
    }
}

/// What keeps output waiting for a look short: the kernel's loop wakes its
/// handler when asked, between two frames, without ending the cell.
#[test]
fn the_kernel_wakes_a_handler_that_asks_between_two_frames() {
    struct Waking {
        output: Vec<Duration>,
        wakes: Vec<Duration>,
        started: Instant,
    }
    impl ExecHandler for Waking {
        fn on_output(&mut self, _: Stream, _: &str) {
            self.output.push(self.started.elapsed());
        }
        fn on_host_call(&mut self, _: &str, _: &Value) -> Result<Value, String> {
            Ok(Value::Null)
        }
        fn wake_in(&self) -> Option<Duration> {
            // Once, after the first output.
            let asks = self.wakes.is_empty() && !self.output.is_empty();
            asks.then_some(Duration::from_millis(50))
        }
        fn on_wake(&mut self) {
            self.wakes.push(self.started.elapsed());
        }
    }

    let Some(python) = python() else { return };
    let env = crate::kernel::sandbox(python, Duration::from_secs(20));
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap();
    let mut handler = Waking {
        output: Vec::new(),
        wakes: Vec::new(),
        started: Instant::now(),
    };
    let code = "import time\nprint('a')\ntime.sleep(0.5)\nprint('b')";
    let outcome = kernel.exec(code, &mut handler).unwrap();
    assert_eq!(outcome.status, Outcome::Ok);
    assert_eq!(handler.wakes.len(), 1, "{:?}", handler.wakes);
    let (a, b, woken) = (handler.output[0], handler.output[1], handler.wakes[0]);
    assert!(
        a < woken && woken + Duration::from_millis(200) < b,
        "{a:?} {woken:?} {b:?}"
    );
}
