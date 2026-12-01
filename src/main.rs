mod agent;
mod api;
mod bash;
mod context;

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{SystemTime, UNIX_EPOCH};

const USAGE: &str = "usage: leanharness run (--task <text> | --task-file <file>) --workdir <dir> [options]

options:
  --max-turns <n>         turn limit: requests to the model (default 50)
  --max-tool-calls <n>    bash calls run at most; the next one is not run and the run stops
                          (default: no limit)
  --model <id>            Claude model (default claude-opus-5-5)
  --max-tokens <n>        max output tokens per turn (default 8192)
  --temperature <f>       sampling temperature (default: API default)
  --no-cache              disable prompt caching
  --max-output-bytes <n>  bash output kept per call, head + tail (default 16000)
  --timeout <s>           default bash timeout in seconds (default 120)
  --max-timeout <s>       upper bound for a timeout asked by the model (default 600)
  --skills-dir <dir>      skills directory (default <workdir>/skills)
  --journal <file>        new JSONL journal, outside the workdir (default ./leanharness-<unix time>-<pid>.jsonl,
                          or in the temp dir when . is inside the workdir)
  --base-url <url>        API base URL (default $ANTHROPIC_BASE_URL, else https://api.anthropic.com)

The API key is read from ANTHROPIC_API_KEY only. The harness then re-executes
itself without it in its environment (the key goes through a pipe), so bash can
read it neither from its own environment nor from /proc/<harness pid>/environ.
Known gap until PRD 02 (separate user or namespace): bash runs as the same user,
so it can still read the environment of the process that launched the harness.";

const KEY_VAR: &str = "ANTHROPIC_API_KEY";
const KEY_ON_STDIN: &str = "LEANHARNESS_KEY_ON_STDIN";

/// Take the API key out of this process's environment: the sandboxed shell
/// runs as the same user and could read /proc/<pid>/environ. The first call
/// re-executes the binary with the key on a stdin pipe; the second reads it.
fn read_api_key() -> Result<String, String> {
    if std::env::var_os(KEY_ON_STDIN).is_some() {
        let mut key = String::new();
        std::io::stdin()
            .read_to_string(&mut key)
            .map_err(|e| format!("reading the API key pipe: {e}"))?;
        return Ok(key);
    }
    let key = std::env::var(KEY_VAR)
        .ok()
        .filter(|k| !k.is_empty())
        .ok_or("ANTHROPIC_API_KEY is not set")?;
    let (reader, mut writer) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
    writer
        .write_all(key.as_bytes())
        .map_err(|e| format!("pipe: {e}"))?;
    drop(writer);
    let mut args = std::env::args_os();
    let err = Command::new("/proc/self/exe")
        .arg0(args.next().unwrap_or_default())
        .args(args)
        .env_remove(KEY_VAR)
        .env(KEY_ON_STDIN, "1")
        .stdin(reader)
        .exec();
    Err(format!("re-exec without the key failed: {err}"))
}

fn parse(args: &[String]) -> Result<(agent::Config, String), String> {
    if args.first().map(String::as_str) != Some("run") {
        return Err("expected the `run` subcommand".into());
    }
    let mut cfg = agent::Config {
        task: String::new(),
        workdir: PathBuf::new(),
        skills_dir: PathBuf::new(),
        journal: PathBuf::new(),
        model: "claude-opus-5-5".into(),
        max_turns: 50,
        max_tool_calls: None,
        max_tokens: 8192,
        temperature: None,
        cache: true,
        max_output_bytes: 16_000,
        default_timeout: 120,
        max_timeout: 600,
    };
    let mut base_url = std::env::var("ANTHROPIC_BASE_URL").ok();
    let mut skills_dir = None;
    let mut journal = None;
    let mut it = args[1..].iter();
    while let Some(flag) = it.next() {
        if flag == "--no-cache" {
            cfg.cache = false;
            continue;
        }
        let value = it.next().ok_or(format!("missing value for {flag}"))?;
        let num = |v: &str| {
            v.parse::<u64>()
                .map_err(|_| format!("{flag}: not a number"))
        };
        match flag.as_str() {
            "--task" => cfg.task = value.clone(),
            // Keeps the task out of the process list: a model's `pkill -f <word of the task>`
            // would otherwise kill the harness.
            // A regular file only: the re-exec reads `parse` again with the key on its
            // stdin, so /dev/stdin, a pipe or a device would hand it the key as the task.
            "--task-file" => {
                let meta =
                    std::fs::metadata(value).map_err(|e| format!("--task-file {value}: {e}"))?;
                if !meta.is_file() {
                    return Err(format!("--task-file {value}: not a regular file"));
                }
                cfg.task = std::fs::read_to_string(value)
                    .map_err(|e| format!("--task-file {value}: {e}"))?
            }
            "--workdir" => cfg.workdir = PathBuf::from(value),
            "--max-turns" => cfg.max_turns = num(value)? as u32,
            "--max-tool-calls" => cfg.max_tool_calls = Some(num(value)? as u32),
            "--model" => cfg.model = value.clone(),
            "--max-tokens" => cfg.max_tokens = num(value)? as u32,
            "--temperature" => {
                cfg.temperature = Some(value.parse().map_err(|_| "--temperature: not a number")?)
            }
            "--max-output-bytes" => cfg.max_output_bytes = num(value)? as usize,
            "--timeout" => cfg.default_timeout = num(value)?,
            "--max-timeout" => cfg.max_timeout = num(value)?,
            "--skills-dir" => skills_dir = Some(PathBuf::from(value)),
            "--journal" => journal = Some(PathBuf::from(value)),
            "--base-url" => base_url = Some(value.clone()),
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    if cfg.task.is_empty() || cfg.workdir.as_os_str().is_empty() {
        return Err("--task (or --task-file) and --workdir are required".into());
    }
    if cfg.max_timeout == 0 {
        return Err("--max-timeout must be at least 1".into());
    }
    cfg.workdir = cfg
        .workdir
        .canonicalize()
        .map_err(|e| format!("--workdir {}: {e}", cfg.workdir.display()))?;
    // Absolute: the index shows these paths to the model, whose bash runs in the workdir.
    cfg.skills_dir = match skills_dir {
        Some(dir) => std::path::absolute(&dir).map_err(|e| format!("--skills-dir: {e}"))?,
        None => cfg.workdir.join("skills"),
    };
    cfg.journal = match journal {
        Some(path) => path,
        None => {
            // Implicit journal: the current directory, or the temp dir when the
            // current directory is inside the workdir.
            let cwd = std::env::current_dir().map_err(|e| format!("current dir: {e}"))?;
            let dir = if cwd
                .canonicalize()
                .is_ok_and(|c| c.starts_with(&cfg.workdir))
            {
                std::env::temp_dir()
            } else {
                cwd
            };
            dir.join(format!(
                "leanharness-{}-{}.jsonl",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs()),
                std::process::id()
            ))
        }
    };
    let journal_dir = match cfg.journal.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let journal_dir = journal_dir
        .canonicalize()
        .map_err(|e| format!("--journal {}: {e}", cfg.journal.display()))?;
    if journal_dir.starts_with(&cfg.workdir) {
        return Err(format!(
            "--journal must be outside --workdir (the model could read or delete it): {} is inside; \
             pass --journal <file> outside the workdir",
            cfg.journal.display()
        ));
    }
    let base_url = base_url.unwrap_or_else(|| "https://api.anthropic.com".into());
    Ok((cfg, base_url))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (cfg, base_url) = match parse(&args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("error: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let api_key = match read_api_key() {
        Ok(key) => key,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    eprintln!("journal: {}", cfg.journal.display());
    let client = api::Client::new(&base_url, api_key.clone());
    match agent::run(&cfg, &client, &api_key) {
        Ok((stop, summary)) => {
            println!("{summary}");
            match stop.as_str() {
                "end_turn" | "stop_sequence" => ExitCode::SUCCESS,
                "max_turns" | "max_tool_calls" => ExitCode::from(3),
                _ => ExitCode::FAILURE,
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(extra: &[&str]) -> Vec<String> {
        let tmp = std::env::temp_dir();
        let base = ["run", "--task", "t", "--workdir", tmp.to_str().unwrap()];
        base.iter().chain(extra).map(|s| s.to_string()).collect()
    }

    #[test]
    fn zero_max_timeout_is_refused() {
        let err = parse(&args(&["--max-timeout", "0"])).err().unwrap();
        assert!(err.contains("--max-timeout"));
    }

    #[test]
    fn task_file_is_read_and_a_missing_one_refused() {
        let file = std::env::temp_dir().join(format!("lh-task-{}.md", std::process::id()));
        std::fs::write(&file, "Do X\nthen Y").unwrap();
        let tmp = std::env::temp_dir();
        let run = |task: &str| {
            let a = [
                "run",
                "--task-file",
                task,
                "--workdir",
                tmp.to_str().unwrap(),
            ];
            parse(&a.map(String::from))
        };
        assert_eq!(run(file.to_str().unwrap()).unwrap().0.task, "Do X\nthen Y");
        std::fs::remove_file(&file).unwrap();
        assert!(
            run(file.to_str().unwrap())
                .err()
                .unwrap()
                .contains("--task-file")
        );
    }

    #[test]
    fn relative_skills_dir_becomes_absolute() {
        let (cfg, _) = parse(&args(&["--skills-dir", "rel/skills"])).unwrap();
        assert_eq!(
            cfg.skills_dir,
            std::env::current_dir().unwrap().join("rel/skills")
        );
    }
}
