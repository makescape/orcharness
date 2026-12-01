//! End-to-end tests against a local mock of the Messages API. No real API
//! call, no real key: the key below is a fake value used to check it never
//! leaks into the sandbox, the journal or the model context.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

const FAKE_KEY: &str = "sk-ant-test-FAKE-0123456789";

struct Captured {
    bodies: Vec<Value>,
    api_keys: Vec<String>,
}

/// Serve JSON `responses` with status 200, in order (the last one repeats),
/// and record each request.
fn mock(responses: Vec<Value>) -> (String, Arc<Mutex<Captured>>) {
    serve(
        responses
            .iter()
            .map(|r| {
                let r = r.to_string();
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{r}",
                    r.len()
                )
            })
            .collect(),
    )
}

/// Serve raw HTTP `responses` in order (the last one repeats).
fn serve(responses: Vec<String>) -> (String, Arc<Mutex<Captured>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let captured = Arc::new(Mutex::new(Captured {
        bodies: vec![],
        api_keys: vec![],
    }));
    let cap = Arc::clone(&captured);
    std::thread::spawn(move || {
        for (i, stream) in listener.incoming().enumerate() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut len, mut key) = (0usize, String::new());
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap_or((line, ""));
                match name.to_ascii_lowercase().as_str() {
                    "content-length" => len = value.trim().parse().unwrap(),
                    "x-api-key" => key = value.trim().to_string(),
                    _ => {}
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            {
                let mut c = cap.lock().unwrap();
                c.bodies.push(serde_json::from_slice(&body).unwrap());
                c.api_keys.push(key);
            }
            stream
                .write_all(responses[i.min(responses.len() - 1)].as_bytes())
                .unwrap();
        }
    });
    (url, captured)
}

fn tool_use(id: &str, command: &str) -> Value {
    json!({
        "content": [
            {"type": "text", "text": "Running."},
            {"type": "tool_use", "id": id, "name": "bash", "input": {"command": command}}
        ],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 100, "output_tokens": 20,
                  "cache_creation_input_tokens": 500, "cache_read_input_tokens": 0}
    })
}

fn end_turn() -> Value {
    json!({
        "content": [{"type": "text", "text": "Done."}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 30, "output_tokens": 5,
                  "cache_creation_input_tokens": 0, "cache_read_input_tokens": 500}
    })
}

fn workdir(name: &str) -> PathBuf {
    // The journal goes next to the workdir: it must live outside it.
    let root = std::env::temp_dir().join(format!("lh-e2e-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("work");
    std::fs::create_dir_all(dir.join("skills/deploy")).unwrap();
    std::fs::write(dir.join("AGENTS.md"), "Always write tests.\n").unwrap();
    std::fs::write(
        dir.join("skills/deploy/SKILL.md"),
        "---\nname: deploy\ndescription: How to deploy.\n---\nSKILL BODY MARKER\n",
    )
    .unwrap();
    dir
}

fn run(url: &str, dir: &PathBuf, extra: &[&str]) -> (std::process::Output, Vec<Value>) {
    let journal = dir.parent().unwrap().join("journal.jsonl");
    let out = Command::new(env!("CARGO_BIN_EXE_leanharness"))
        .args(["run", "--task", "Create out.txt", "--workdir"])
        .arg(dir)
        .arg("--journal")
        .arg(&journal)
        .args(["--base-url", url])
        .args(extra)
        .env("ANTHROPIC_API_KEY", FAKE_KEY)
        .env_remove("ANTHROPIC_BASE_URL")
        .output()
        .unwrap();
    let text = std::fs::read_to_string(&journal).unwrap_or_default();
    assert!(!text.contains(FAKE_KEY), "key leaked into journal");
    let lines = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    (out, lines)
}

#[test]
fn solves_simple_task_end_to_end() {
    let dir = workdir("ok");
    // A file holding the key simulates a leak path the model could read.
    std::fs::write(dir.join("leak.txt"), FAKE_KEY).unwrap();
    // `rev` defeats redaction: the key must not be readable from the harness environ.
    let cmd = "echo hello > out.txt && echo \"KEY=$ANTHROPIC_API_KEY\" && rev /proc/$PPID/environ; cat leak.txt";
    let (url, cap) = mock(vec![tool_use("tu_1", cmd), end_turn()]);
    let (out, journal) = run(&url, &dir, &[]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("out.txt")).unwrap(),
        "hello\n"
    );

    let cap = cap.lock().unwrap();
    assert_eq!(cap.bodies.len(), 2);
    assert!(
        cap.api_keys.iter().all(|k| k == FAKE_KEY),
        "key header sent"
    );

    // Request shape: one tool, stable cached prefix with AGENTS.md and skills index.
    let first = &cap.bodies[0];
    assert_eq!(first["tools"].as_array().unwrap().len(), 1);
    assert_eq!(first["tools"][0]["name"], "bash");
    let system = first["system"][0]["text"].as_str().unwrap();
    assert!(system.contains("Always write tests."));
    assert!(system.contains("- deploy: How to deploy."));
    assert!(!system.contains("SKILL BODY MARKER"));
    assert!(
        !system.contains("Create out.txt"),
        "task must stay out of the prefix"
    );
    assert_eq!(first["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(first["system"], cap.bodies[1]["system"]);
    assert_eq!(first["tools"], cap.bodies[1]["tools"]);

    // Tool result returned to the model, without the key.
    let second = cap.bodies[1].to_string();
    assert!(!second.contains(FAKE_KEY), "key leaked into model context");
    let reversed: String = FAKE_KEY.chars().rev().collect();
    assert!(
        !second.contains(&reversed),
        "key readable from /proc/$PPID/environ"
    );
    assert!(
        second.contains("1=NIDTS_NO_YEK_SSENRAHNAEL"),
        "environ was not read"
    );
    let result = &cap.bodies[1]["messages"][2]["content"][0];
    assert_eq!(result["type"], "tool_result");
    assert_eq!(result["tool_use_id"], "tu_1");
    let content = result["content"].as_str().unwrap();
    assert!(
        content.contains("KEY=\n"),
        "key visible in sandbox env: {content}"
    );
    assert!(content.contains("[REDACTED]"));
    assert!(content.ends_with("[exit code: 0]"));

    // Journal: assistant turn, tool, assistant turn, summary.
    let roles: Vec<&str> = journal
        .iter()
        .map(|l| l["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["assistant", "tool", "assistant", "summary"]);
    assert_eq!(journal[0]["input_tokens"], 100);
    assert_eq!(journal[0]["output_tokens"], 20);
    assert_eq!(journal[0]["cache_write_tokens"], 500);
    assert_eq!(journal[2]["cache_read_tokens"], 500);
    assert!(journal[0]["duration_ms"].is_u64());
    assert_eq!(journal[1]["command"], cmd);
    assert_eq!(journal[1]["exit_code"], 0);
    let summary = &journal[3];
    assert_eq!(summary["stop"], "end_turn");
    assert_eq!(summary["turns"], 2);
    assert_eq!(summary["input_tokens"], 130);
    assert_eq!(summary["tool_errors"], 0);
    let stdout: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(&stdout, summary);
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[test]
fn stops_at_max_turns_and_truncates_output() {
    let dir = workdir("max");
    let (url, cap) = mock(vec![tool_use("tu_x", "seq 1 5000; exit 7")]);
    let (out, journal) = run(
        &url,
        &dir,
        &[
            "--max-turns",
            "2",
            "--max-output-bytes",
            "200",
            "--no-cache",
        ],
    );
    assert_eq!(out.status.code(), Some(3));
    let cap = cap.lock().unwrap();
    assert_eq!(cap.bodies.len(), 2);
    assert!(!cap.bodies[0].to_string().contains("cache_control"));
    let content = cap.bodies[1]["messages"][2]["content"][0]["content"]
        .as_str()
        .unwrap();
    assert!(content.starts_with("1\n2\n") && content.contains("bytes omitted"));
    assert!(content.contains("5000\n") && content.ends_with("[exit code: 7]"));
    let summary = journal.last().unwrap();
    assert_eq!(summary["stop"], "max_turns");
    assert_eq!(summary["turns"], 2);
    assert_eq!(journal[1]["exit_code"], 7);
    assert_eq!(journal[1]["is_error"], true);
    assert_eq!(cap.bodies[1]["messages"][2]["content"][0]["is_error"], true);
    assert_eq!(summary["tool_errors"], 2);
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[test]
fn stops_at_max_tool_calls_without_running_the_call_past_it() {
    let dir = workdir("maxcalls");
    let two = |a: &str, b: &str| {
        json!({
            "content": [
                {"type": "tool_use", "id": a, "name": "bash", "input": {"command": format!("echo {a} >> calls.txt")}},
                {"type": "tool_use", "id": b, "name": "bash", "input": {"command": format!("echo {b} >> calls.txt")}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 1, "output_tokens": 1}
        })
    };
    let (url, cap) = mock(vec![two("c1", "c2"), two("c3", "c4"), end_turn()]);
    let (out, journal) = run(&url, &dir, &["--max-tool-calls", "3"]);
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(cap.lock().unwrap().bodies.len(), 2);
    assert_eq!(
        std::fs::read_to_string(dir.join("calls.txt")).unwrap(),
        "c1\nc2\nc3\n"
    );
    let summary = journal.last().unwrap();
    assert_eq!(summary["stop"], "max_tool_calls");
    assert_eq!(summary["tool_calls"], 3);
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[test]
fn redirect_is_not_followed_with_the_key() {
    let dir = workdir("redirect");
    let (target, target_cap) = mock(vec![end_turn()]);
    let (url, _) = serve(vec![format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: {target}/v1/messages\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )]);
    let (out, journal) = run(&url, &dir, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        target_cap.lock().unwrap().bodies.is_empty(),
        "redirect followed"
    );
    assert!(journal[0]["error"].as_str().unwrap().contains("307"));
    assert_eq!(journal.last().unwrap()["stop"], "api_error");
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[test]
fn implicit_journal_leaves_workdir_dot() {
    let dir = workdir("dot");
    let (url, _) = mock(vec![end_turn()]);
    let out = Command::new(env!("CARGO_BIN_EXE_leanharness"))
        .args(["run", "--task", "x", "--workdir", ".", "--base-url", &url])
        .current_dir(&dir)
        .env("ANTHROPIC_API_KEY", FAKE_KEY)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stderr: {stderr}");
    let journal = PathBuf::from(
        stderr
            .lines()
            .find_map(|l| l.strip_prefix("journal: "))
            .unwrap(),
    );
    assert!(journal.starts_with(std::env::temp_dir()) && !journal.starts_with(&dir));
    assert!(
        std::fs::read_to_string(&journal)
            .unwrap()
            .contains("\"summary\"")
    );
    std::fs::remove_file(journal).unwrap();
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[test]
fn missing_key_fails_without_request() {
    let out = Command::new(env!("CARGO_BIN_EXE_leanharness"))
        .args(["run", "--task", "x", "--workdir"])
        .arg(std::env::temp_dir())
        .env_remove("ANTHROPIC_API_KEY")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("ANTHROPIC_API_KEY is not set"));
}

#[test]
fn tool_call_cut_by_max_tokens_is_not_run() {
    let dir = workdir("cut");
    let mut cut = tool_use("tu_c", "touch partial.txt");
    cut["stop_reason"] = json!("max_tokens");
    let (url, cap) = mock(vec![cut, end_turn()]);
    let (out, journal) = run(&url, &dir, &[]);
    assert!(out.status.success());
    assert!(!dir.join("partial.txt").exists());
    let result = &cap.lock().unwrap().bodies[1]["messages"][2]["content"][0];
    assert_eq!(result["is_error"], true);
    assert!(result["content"].as_str().unwrap().contains("max_tokens"));
    assert_eq!(journal.last().unwrap()["tool_errors"], 1);
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[test]
fn task_file_on_stdin_never_reads_the_key_pipe() {
    // The re-exec puts the key on stdin: a task read from /dev/stdin would be the key.
    let dir = workdir("stdin");
    let (url, cap) = mock(vec![end_turn()]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_leanharness"))
        .args(["run", "--task-file", "/dev/stdin", "--workdir"])
        .arg(&dir)
        .arg("--journal")
        .arg(dir.parent().unwrap().join("journal.jsonl"))
        .args(["--base-url", &url])
        .env("ANTHROPIC_API_KEY", FAKE_KEY)
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The child may exit before reading: a broken pipe here is not the test's concern.
    let _ = child.stdin.take().unwrap().write_all(b"Create out.txt");
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("regular file"));
    assert!(cap.lock().unwrap().bodies.is_empty());
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[test]
fn journal_inside_workdir_is_refused() {
    let dir = workdir("inside");
    let out = Command::new(env!("CARGO_BIN_EXE_leanharness"))
        .args(["run", "--task", "x", "--workdir"])
        .arg(&dir)
        .arg("--journal")
        .arg(dir.join("j.jsonl"))
        .env("ANTHROPIC_API_KEY", FAKE_KEY)
        .args(["--base-url", "http://127.0.0.1:9"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("outside --workdir"));
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}
