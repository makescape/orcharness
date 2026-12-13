//! `fs/*` and `terminal/*`, the client methods orcharness declares: each request that does
//! something becomes a `run_code` cell orcharness writes, so the policy, the cards of the
//! mode, the kernel's sandbox (read-only in Plan, protected paths) and the journal apply
//! as to the model's own cells. A file is written by `orcharness.write_file`, whose policy
//! gives protected paths their card. Paths are the task folder's only, never `.git`.
//!
//! A terminal runs its command to the end in its cell, within the cell's time limit:
//! `terminal/create` answers once the command is over, and `terminal/output`,
//! `wait_for_exit`, `kill` and `release` read what it left. No command runs in the
//! background between two requests.
use orcharness_kernel_core::engine::ToolResult;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Component, Path};

/// Line of the cell's output that carries the answer, after this mark.
const MARK: &str = "\u{1e}orcharness-acp ";
/// Largest file read: the cell's output reaches the engine up to 256 Kio, escaped.
const READ_LIMIT: usize = 128 * 1024;
/// Output kept of a command.
const OUTPUT_LIMIT: usize = 128 * 1024;
/// A command stops before its cell does (60 s).
const COMMAND_SECONDS: u64 = 50;

/// JSON-RPC error codes of the answers.
pub const INVALID_PARAMS: i64 = -32602;
/// JSON-RPC error code for a client operation that could not be completed.
pub const FAILED: i64 = -32000;

/// What a request needs.
pub enum Plan {
    /// A cell to run, then [`finish`] with its result.
    Cell {
        /// Python source for the task kernel to execute.
        code: String,
        /// Operation used to decode the resulting cell output.
        op: Op,
    },
    /// Answered at once.
    Answer(Value),
    /// Answer with a JSON-RPC error code and diagnostic.
    Refuse(i64, String),
}

/// What a cell was for.
pub enum Op {
    /// Read a text file and return its contents.
    Read,
    /// Write a text file and acknowledge completion.
    Write,
    /// Capture a terminal command's output and status as an ACP terminal.
    Terminal {
        /// Maximum bytes retained for the terminal's output.
        limit: usize,
    },
}

/// The terminals of a session: their command is over, their output kept until released.
#[derive(Default)]
pub struct Terminals {
    next: u64,
    done: HashMap<String, Value>,
}

/// Every client method orcharness declares.
pub fn handles(method: &str) -> bool {
    method.starts_with("fs/") || method.starts_with("terminal/")
}

/// `params` of `method`, in the task folder `root`.
pub fn plan(method: &str, params: &Value, root: &Path, terminals: &mut Terminals) -> Plan {
    match plan_or_refuse(method, params, root, terminals) {
        Ok(plan) => plan,
        Err(message) => Plan::Refuse(INVALID_PARAMS, message),
    }
}

/// OpenCode's `read` accepts relative paths and calls the same kernel cell as ACP reads.
pub(crate) fn read_tool(params: &Value, root: &Path) -> Result<String, String> {
    let path = params["path"].as_str().ok_or("read: path missing")?;
    let path = root.join(path);
    let path = relative(root, path.to_str().ok_or("read: path not UTF-8")?)?;
    orcharness_kernel_core::permissions::validate_relative_path(&path)?;
    let positive = |name| match params.get(name) {
        Some(value) => value
            .as_u64()
            .filter(|value| *value > 0)
            .map(Some)
            .ok_or_else(|| format!("read: {name} must be a positive integer")),
        None => Ok(None),
    };
    Ok(read_cell(&path, positive("offset")?, positive("limit")?))
}

fn plan_or_refuse(
    method: &str,
    params: &Value,
    root: &Path,
    terminals: &mut Terminals,
) -> Result<Plan, String> {
    let text = |key: &str| {
        params[key]
            .as_str()
            .ok_or(format!("{method}: {key} missing"))
    };
    match method {
        "fs/read_text_file" => {
            let path = relative(root, text("path")?)?;
            let line = params["line"].as_u64();
            let limit = params["limit"].as_u64();
            Ok(Plan::Cell {
                code: read_cell(&path, line, limit),
                op: Op::Read,
            })
        }
        "fs/write_text_file" => {
            let path = relative(root, text("path")?)?;
            Ok(Plan::Cell {
                code: write_cell(&path, text("content")?),
                op: Op::Write,
            })
        }
        "terminal/create" => {
            let command = text("command")?;
            let args: Vec<&str> = params["args"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|a| a.as_str().ok_or("terminal/create: argument not text"))
                .collect::<Result<_, _>>()?;
            let mut env = serde_json::Map::new();
            for variable in params["env"].as_array().into_iter().flatten() {
                let (Some(name), Some(value)) =
                    (variable["name"].as_str(), variable["value"].as_str())
                else {
                    return Err("terminal/create: variable without a name or a value".into());
                };
                env.insert(name.into(), json!(value));
            }
            let cwd = match params["cwd"].as_str() {
                Some(cwd) => relative_dir(root, cwd)?,
                None => String::new(),
            };
            let limit = params["outputByteLimit"]
                .as_u64()
                .map_or(OUTPUT_LIMIT, |l| (l as usize).min(OUTPUT_LIMIT));
            Ok(Plan::Cell {
                code: terminal_cell(command, &args, &Value::Object(env), &cwd, limit),
                op: Op::Terminal { limit },
            })
        }
        "terminal/output" | "terminal/wait_for_exit" | "terminal/kill" | "terminal/release" => {
            let id = text("terminalId")?;
            let done = terminals
                .done
                .get(id)
                .ok_or(format!("unknown terminal: {id}"))?;
            let exit = json!({ "exitCode": done["exitCode"], "signal": done["signal"] });
            Ok(Plan::Answer(match method {
                "terminal/output" => json!({
                    "output": done["output"], "truncated": done["truncated"], "exitStatus": exit,
                }),
                "terminal/wait_for_exit" => exit,
                // The command is over: nothing to kill.
                "terminal/kill" => json!({}),
                _ => {
                    terminals.done.remove(id);
                    json!({})
                }
            }))
        }
        _ => Ok(Plan::Refuse(-32601, format!("{method} not supported"))),
    }
}

/// The answer to the request once its cell has run: `Err` with the reason otherwise.
pub fn finish(op: Op, result: &ToolResult, terminals: &mut Terminals) -> Result<Value, String> {
    let output = match result {
        ToolResult::Denied { reason, .. } => {
            return Err(format!("refused by orcharness: {reason}"))
        }
        ToolResult::Completed { output, .. } => output,
    };
    let answer = output["stdout"]
        .as_str()
        .unwrap_or_default()
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(MARK))
        .and_then(|line| serde_json::from_str::<Value>(line).ok());
    let Some(answer) = answer else {
        let error = output["error"].as_str().unwrap_or("unreadable output");
        let first = error.lines().rev().find(|l| !l.trim().is_empty());
        return Err(first.unwrap_or(error).trim().to_owned());
    };
    if let Some(error) = answer["error"].as_str() {
        return Err(error.to_owned());
    }
    match op {
        Op::Read => Ok(json!({ "content": answer["content"] })),
        Op::Write => Ok(json!({})),
        Op::Terminal { .. } => {
            terminals.next += 1;
            let id = format!("term-{}", terminals.next);
            terminals.done.insert(id.clone(), answer);
            Ok(json!({ "terminalId": id }))
        }
    }
}

/// `path` relative to `root`, which it must be under: an absolute path, as ACP requires.
fn relative(root: &Path, path: &str) -> Result<String, String> {
    let rel = relative_dir(root, path)?;
    if rel.is_empty() {
        return Err(format!("{path}: a folder, not a file"));
    }
    Ok(rel)
}

/// The same for a folder, `root` itself being "".
fn relative_dir(root: &Path, path: &str) -> Result<String, String> {
    let given = Path::new(path);
    if !given.is_absolute() {
        return Err(format!("{path}: path not absolute"));
    }
    let canonical = orcharness_kernel_platform::canonicalize(root).ok();
    let rest = given
        .strip_prefix(root)
        .ok()
        .or_else(|| {
            canonical
                .as_deref()
                .and_then(|c| given.strip_prefix(c).ok())
        })
        .ok_or(format!("{path}: outside the task folder"))?;
    let mut parts = Vec::new();
    for component in rest.components() {
        match component {
            Component::Normal(part) if part.eq_ignore_ascii_case(".git") => {
                return Err(format!("{path}: .git is forbidden"))
            }
            Component::Normal(part) => parts.push(
                part.to_str()
                    .ok_or(format!("{path}: name not UTF-8"))?
                    .to_owned(),
            ),
            Component::CurDir => {}
            _ => return Err(format!("{path}: path not normalized")),
        }
    }
    Ok(parts.join("/"))
}

/// A JSON value is a Python literal too, for strings, numbers and lists of them.
fn py(value: Value) -> String {
    value.to_string()
}

const READ_CELL: &str = r#"# fs/read_text_file {PATH}
def _orcharness_kernel_acp(path, line, limit):
    import os
    import stat
    from contextlib import ExitStack

    try:
        with ExitStack() as stack:
            directories = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
            parent = os.open('.', directories)
            stack.callback(os.close, parent)
            *parts, name = path.split('/')
            for part in parts:
                parent = os.open(part, directories, dir_fd=parent)
                stack.callback(os.close, parent)
            flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
            with open(name, 'rb', opener=lambda name, _: os.open(name, flags, dir_fd=parent)) as file:
                if not stat.S_ISREG(os.fstat(file.fileno()).st_mode):
                    return {'error': 'read requires a regular text file'}
                data = file.read({LIMIT} + 1)
    except OSError as e:
        return {'error': f'{type(e).__name__}: {e}'}
    if len(data) > {LIMIT}:
        return {'error': 'file larger than {LIMIT} bytes'}
    text = data.decode('utf-8', 'replace')
    if line is not None or limit is not None:
        lines = text.splitlines(keepends=True)
        start = max((line or 1) - 1, 0)
        text = ''.join(lines[start:] if limit is None else lines[start:start + limit])
    return {'content': text}
print({MARK} + __import__('json').dumps(_orcharness_kernel_acp({PATH_PY}, {LINE}, {LINES}), ensure_ascii=False))
del _orcharness_kernel_acp
"#;

const WRITE_CELL: &str = r#"# fs/write_text_file {PATH}
orcharness.write_file({PATH_PY}, {CONTENT})
print({MARK} + '{}')
"#;

const TERMINAL_CELL: &str = r#"# terminal/create: {SHOWN}
def _orcharness_kernel_acp(argv, env, cwd):
    import os, signal, subprocess
    merged = dict(os.environ)
    merged.update(env)
    try:
        done = subprocess.run(argv, cwd=cwd or None, env=merged, stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout={SECONDS})
        out, code, sig = done.stdout, done.returncode, None
    except subprocess.TimeoutExpired as e:
        out, code, sig = (e.output or b'') + b'\n[stopped after {SECONDS} s]\n', None, 'SIGKILL'
    except OSError as e:
        return {'error': f'{type(e).__name__}: {e}'}
    if code is not None and code < 0:
        try:
            sig = signal.Signals(-code).name
        except ValueError:
            sig = str(-code)
        code = None
    kept = out[-{LIMIT}:] if len(out) > {LIMIT} else out
    while kept and kept[0] & 0xC0 == 0x80:
        kept = kept[1:]
    return {'output': kept.decode('utf-8', 'replace'), 'truncated': len(kept) < len(out),
            'exitCode': code, 'signal': sig}
print({MARK} + __import__('json').dumps(_orcharness_kernel_acp({ARGV}, {ENV}, {CWD}), ensure_ascii=False))
del _orcharness_kernel_acp
"#;

/// The first line says what the cell does: the thread and the card show it. Values go
/// in as literals, never as code, in one pass: what a value holds is never read as a
/// placeholder.
fn fill(template: &str, values: &[(&str, String)]) -> String {
    let mark = py(json!(MARK));
    let mut code = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find('{') {
        code.push_str(&rest[..at]);
        rest = &rest[at..];
        let found = std::iter::once(("{MARK}", mark.as_str()))
            .chain(values.iter().map(|(key, value)| (*key, value.as_str())))
            .find(|(key, _)| rest.starts_with(key));
        match found {
            Some((key, value)) => {
                code.push_str(value);
                rest = &rest[key.len()..];
            }
            None => {
                code.push('{');
                rest = &rest[1..];
            }
        }
    }
    code.push_str(rest);
    code
}

/// A path or a command as the first line shows it: on that line only.
fn shown(text: &str) -> String {
    text.replace(['\n', '\r'], " ")
}

fn read_cell(path: &str, line: Option<u64>, limit: Option<u64>) -> String {
    let optional = |value: Option<u64>| value.map_or_else(|| "None".into(), |v| v.to_string());
    fill(
        READ_CELL,
        &[
            ("{PATH_PY}", py(json!(path))),
            ("{LIMIT}", READ_LIMIT.to_string()),
            ("{LINES}", optional(limit)),
            ("{LINE}", optional(line)),
            ("{PATH}", shown(path)),
        ],
    )
}

fn write_cell(path: &str, content: &str) -> String {
    fill(
        WRITE_CELL,
        &[
            ("{PATH_PY}", py(json!(path))),
            ("{CONTENT}", py(json!(content))),
            ("{PATH}", shown(path)),
        ],
    )
}

fn terminal_cell(command: &str, args: &[&str], env: &Value, cwd: &str, limit: usize) -> String {
    let argv: Vec<&str> = std::iter::once(command)
        .chain(args.iter().copied())
        .collect();
    fill(
        TERMINAL_CELL,
        &[
            ("{ARGV}", py(json!(argv))),
            ("{ENV}", py(env.clone())),
            ("{CWD}", py(json!(cwd))),
            ("{SECONDS}", COMMAND_SECONDS.to_string()),
            ("{LIMIT}", limit.to_string()),
            ("{SHOWN}", shown(&argv.join(" "))),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Unix paths, and ACP agents do not run on Windows yet (`bridge::Bridge::start`).
    #[cfg(unix)]
    #[test]
    fn paths_stay_in_the_task_folder_and_out_of_git() {
        let root = Path::new("/w/task");
        assert_eq!(relative(root, "/w/task/src/a.rs").unwrap(), "src/a.rs");
        assert_eq!(relative(root, "/w/task/./b").unwrap(), "b");
        assert!(relative(root, "src/a.rs")
            .unwrap_err()
            .contains("not absolute"));
        assert!(relative(root, "/w/other/a")
            .unwrap_err()
            .contains("outside"));
        assert!(relative(root, "/w/task/../other/a").is_err());
        assert!(relative(root, "/w/task/.git/config")
            .unwrap_err()
            .contains(".git"));
        assert!(relative(root, "/w/task/sub/.git/HEAD").is_err());
        assert!(relative(root, "/w/task").is_err());
        assert_eq!(relative_dir(root, "/w/task").unwrap(), "");
    }

    // Unix paths, and ACP agents do not run on Windows yet (`bridge::Bridge::start`).
    #[cfg(unix)]
    #[test]
    fn each_request_that_acts_becomes_a_cell_that_says_what_it_does() {
        let root = Path::new("/w/task");
        let mut terminals = Terminals::default();
        let write = json!({ "sessionId": "s", "path": "/w/task/a.txt", "content": "x\"\n" });
        let Plan::Cell { code, .. } = plan("fs/write_text_file", &write, root, &mut terminals)
        else {
            panic!("a write is a cell");
        };
        assert!(code.starts_with("# fs/write_text_file a.txt\n"));
        assert!(code.contains("orcharness.write_file(\"a.txt\", \"x\\\"\\n\")"));
        let run =
            json!({ "sessionId": "s", "command": "ls", "args": ["-l"], "cwd": "/w/task/src" });
        let Plan::Cell { code, .. } = plan("terminal/create", &run, root, &mut terminals) else {
            panic!("a command is a cell");
        };
        assert!(code.starts_with("# terminal/create: ls -l\n"));
        assert!(code.contains("_orcharness_kernel_acp([\"ls\",\"-l\"], {}, \"src\")"));
        let outside = json!({ "sessionId": "s", "path": "/etc/passwd" });
        assert!(matches!(
            plan("fs/read_text_file", &outside, root, &mut terminals),
            Plan::Refuse(INVALID_PARAMS, _)
        ));
        let unknown = json!({ "sessionId": "s", "terminalId": "term-9" });
        assert!(matches!(
            plan("terminal/output", &unknown, root, &mut terminals),
            Plan::Refuse(..)
        ));
    }

    /// A path or a content that holds a placeholder stays a literal: one pass.
    #[test]
    fn values_never_become_code() {
        let code = write_cell("a{CONTENT}\nb", "{PATH_PY}\"); import os #");
        assert_eq!(
            code,
            "# fs/write_text_file a{CONTENT} b\n\
             orcharness.write_file(\"a{CONTENT}\\nb\", \"{PATH_PY}\\\"); import os #\")\n\
             print(\"\\u001eorcharness-acp \" + '{}')\n"
        );
    }

    #[test]
    fn a_terminal_keeps_its_output_until_it_is_released() {
        let mut terminals = Terminals::default();
        let output = json!({ "status": "ok", "stdout": format!(
            "noise\n{MARK}{}\n",
            json!({ "output": "hi\n", "truncated": false, "exitCode": 3, "signal": null })
        ) });
        let result = ToolResult::Completed {
            id: "c".into(),
            output,
            images: Vec::new(),
        };
        let created = finish(Op::Terminal { limit: 10 }, &result, &mut terminals).unwrap();
        let id = created["terminalId"].as_str().unwrap();
        let ask = |method: &str, terminals: &mut Terminals| match plan(
            method,
            &json!({ "sessionId": "s", "terminalId": id }),
            Path::new("/w"),
            terminals,
        ) {
            Plan::Answer(answer) => answer,
            _ => panic!("{method} is answered at once"),
        };
        let out = ask("terminal/output", &mut terminals);
        assert_eq!(out["output"], "hi\n");
        assert_eq!(out["exitStatus"]["exitCode"], 3);
        assert_eq!(ask("terminal/wait_for_exit", &mut terminals)["exitCode"], 3);
        ask("terminal/release", &mut terminals);
        assert!(terminals.done.is_empty());
    }

    #[test]
    fn a_refused_or_failed_cell_is_an_error_for_the_agent() {
        let mut terminals = Terminals::default();
        let denied = ToolResult::Denied {
            id: "c".into(),
            reason: "protected path".into(),
        };
        let error = finish(Op::Write, &denied, &mut terminals).unwrap_err();
        assert!(error.contains("protected path"));
        let failed = ToolResult::Completed {
            id: "c".into(),
            output: json!({ "status": "error", "stdout": "", "error": "Traceback\nPermissionError: no" }),
            images: Vec::new(),
        };
        let error = finish(Op::Write, &failed, &mut terminals).unwrap_err();
        assert_eq!(error, "PermissionError: no");
        let read = ToolResult::Completed {
            id: "c".into(),
            output: json!({ "status": "ok", "stdout": format!("{MARK}{{\"error\": \"FileNotFoundError: x\"}}\n") }),
            images: Vec::new(),
        };
        assert_eq!(
            finish(Op::Read, &read, &mut terminals).unwrap_err(),
            "FileNotFoundError: x"
        );
    }
}
