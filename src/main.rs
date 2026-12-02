mod agent;
mod api;
mod bash;
mod context;
mod proxy;
mod sandbox;

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

const USAGE: &str = "usage: leanharness run --task <text> --workdir <dir> [options]

options:
  --max-turns <n>         turn limit (default 50)
  --model <id>            Claude model (default claude-opus-5-5)
  --max-tokens <n>        max output tokens per turn (default 8192)
  --temperature <f>       sampling temperature (default: API default)
  --no-cache              disable prompt caching
  --max-output-bytes <n>  bash output kept per call, head + tail (default 16000, max 2097152)
  --timeout <s>           default bash timeout in seconds (default 120)
  --max-timeout <s>       upper bound for a timeout asked by the model (default 600)
  --skills-dir <dir>      skills directory (default <workdir>/skills)
  --journal <file>        new JSONL journal, outside the workdir (default ./leanharness-<unix time>-<pid>.jsonl,
                          or in the temp dir when . is inside the workdir)
  --base-url <url>        API base URL (default $ANTHROPIC_BASE_URL, else https://api.anthropic.com)
  --sandbox <bwrap|none>  where bash runs (default bwrap: namespaces, read-only system dirs, workdir
                          the only writable host path, network only through the egress proxy;
                          none: on the host, same proxy, no isolation)
  --secret <NAME=h1,h2>   the value is read from $NAME; bash only sees NAME=LEAN_SECRET_NAME and the
                          proxy swaps it for the value in credential headers of http:// requests to
                          h1, h2 (sent over HTTPS)
  --allow-host <h1,h2>    hosts reachable through the proxy without secrets (HTTPS tunnels allowed)

The API key is read from ANTHROPIC_API_KEY only, secrets from their variables.
The harness then re-executes itself without them in its environment (values go
through a pipe). The model loop calls the API from the host; the bwrap sandbox
never gets the key nor a secret value. With --sandbox none, bash runs as the
same user and can read the environment of the process that launched the
harness: do not export secrets there in that mode.";

const KEY_VAR: &str = "ANTHROPIC_API_KEY";
const KEY_ON_STDIN: &str = "LEANHARNESS_KEY_ON_STDIN";

/// Take the API key and the secret values out of this process's environment:
/// the first call re-executes the binary with them on a stdin pipe (a JSON
/// array: key first, then one value per name); the second reads them.
fn read_secrets(names: &[String]) -> Result<Vec<String>, String> {
    if std::env::var_os(KEY_ON_STDIN).is_some() {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| format!("reading the secrets pipe: {e}"))?;
        return serde_json::from_str(&text).map_err(|e| format!("secrets pipe: {e}"));
    }
    let all: Vec<&str> = std::iter::once(KEY_VAR)
        .chain(names.iter().map(String::as_str))
        .collect();
    let mut values = Vec::new();
    for name in &all {
        let value = std::env::var(name).ok().filter(|v| !v.is_empty());
        let value = value.ok_or(format!("{name} is not set"))?;
        // The proxy cannot tell a shorter value echoed back from ordinary text.
        if *name != KEY_VAR && value.len() < proxy::MIN_SECRET_LEN {
            let min = proxy::MIN_SECRET_LEN;
            return Err(format!("{name} is shorter than {min} bytes"));
        }
        values.push(value);
    }
    // A relay process reads the whole array, then writes it to the pipe the
    // re-executed harness reads: no write waits on a reader that has not
    // started yet, whatever the pipe capacity.
    let (reader, writer) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
    let mut relay = Command::new("/proc/self/exe")
        .arg("secrets-relay")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(writer)
        .spawn()
        .map_err(|e| format!("secrets relay: {e}"))?;
    let json = serde_json::to_string(&values).unwrap_or_default();
    relay
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(json.as_bytes())
        .map_err(|e| format!("secrets relay: {e}"))?;
    let mut args = std::env::args_os();
    let mut cmd = Command::new("/proc/self/exe");
    cmd.arg0(args.next().unwrap_or_default()).args(args);
    for name in all {
        cmd.env_remove(name);
    }
    let err = cmd.env(KEY_ON_STDIN, "1").stdin(reader).exec();
    Err(format!("re-exec without the secrets failed: {err}"))
}

/// `NAME=host1,host2`: a variable name the sandbox does not already use.
fn parse_secret(spec: &str) -> Result<(String, Vec<String>), String> {
    let (name, hosts) = spec
        .split_once('=')
        .ok_or("--secret: expected NAME=host[,host]")?;
    let valid = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let reserved = name == KEY_VAR
        || bash::ENV_ALLOWLIST.contains(&name)
        || name.to_ascii_lowercase().ends_with("_proxy");
    if !valid || reserved {
        return Err(format!("--secret: invalid or reserved name {name}"));
    }
    Ok((name.to_string(), hosts_list(hosts, "--secret")?))
}

fn hosts_list(list: &str, flag: &str) -> Result<Vec<String>, String> {
    let hosts: Vec<String> = list
        .split(',')
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();
    if hosts
        .iter()
        .any(|h| h.is_empty() || h.contains(['/', ':', '@']))
    {
        return Err(format!("{flag}: expected host names, got {list}"));
    }
    Ok(hosts)
}

type Parsed = (agent::Config, String, Vec<(String, Vec<String>)>);

fn parse(args: &[String]) -> Result<Parsed, String> {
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
        max_tokens: 8192,
        temperature: None,
        cache: true,
        max_output_bytes: 16_000,
        default_timeout: 120,
        max_timeout: 600,
        sandbox: sandbox::Backend::Bwrap,
        policy: Arc::default(),
    };
    let (mut secrets, mut allow_hosts) = (Vec::new(), Vec::new());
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
            "--workdir" => cfg.workdir = PathBuf::from(value),
            "--max-turns" => cfg.max_turns = num(value)? as u32,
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
            "--sandbox" => {
                cfg.sandbox = match value.as_str() {
                    "bwrap" => sandbox::Backend::Bwrap,
                    "none" => sandbox::Backend::None,
                    _ => return Err("--sandbox: expected bwrap or none".into()),
                }
            }
            "--secret" => {
                let (name, hosts) = parse_secret(value)?;
                // One token must never contain another (LEAN_SECRET_A, LEAN_SECRET_A_B).
                if let Some((n, _)) = secrets
                    .iter()
                    .find(|(n, _): &&(String, _)| n.starts_with(&name) || name.starts_with(n))
                {
                    return Err(format!("--secret {name} clashes with {n}"));
                }
                secrets.push((name, hosts));
            }
            "--allow-host" => allow_hosts.extend(hosts_list(value, flag)?),
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    if cfg.task.is_empty() || cfg.workdir.as_os_str().is_empty() {
        return Err("--task and --workdir are required".into());
    }
    if cfg.max_timeout == 0 {
        return Err("--max-timeout must be at least 1".into());
    }
    if cfg.max_output_bytes > bash::MAX_OUTPUT_BYTES {
        return Err(format!(
            "--max-output-bytes must be at most {} (bash output capture)",
            bash::MAX_OUTPUT_BYTES
        ));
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
    let home = std::env::var_os("HOME").and_then(|h| PathBuf::from(h).canonicalize().ok());
    if cfg.sandbox == sandbox::Backend::Bwrap && home.as_ref() == Some(&cfg.workdir) {
        return Err(
            "--workdir is $HOME: the sandbox would expose it whole (credentials, shell rc); \
                    pick a project directory"
                .into(),
        );
    }
    cfg.policy = Arc::new(proxy::Policy {
        secrets: Vec::new(),
        allow_hosts,
    });
    let base_url = base_url.unwrap_or_else(|| "https://api.anthropic.com".into());
    Ok((cfg, base_url, secrets))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("secrets-relay") {
        let mut data = Vec::new();
        let relayed = std::io::stdin()
            .read_to_end(&mut data)
            .and_then(|_| std::io::stdout().write_all(&data));
        return if relayed.is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if args.first().map(String::as_str) == Some("sandbox-init") {
        return match sandbox::init(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("sandbox-init: {e}");
                ExitCode::FAILURE
            }
        };
    }
    let (mut cfg, base_url, specs) = match parse(&args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("error: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let names: Vec<String> = specs.iter().map(|(n, _)| n.clone()).collect();
    let mut values = match read_secrets(&names) {
        Ok(values) => values.into_iter(),
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let api_key = values.next().unwrap_or_default();
    cfg.policy = Arc::new(proxy::Policy {
        secrets: specs
            .into_iter()
            .zip(values)
            .map(|((name, hosts), value)| proxy::Secret { name, value, hosts })
            .collect(),
        allow_hosts: cfg.policy.allow_hosts.clone(),
    });
    let client = match api::Client::new(&base_url, api_key.clone()) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    eprintln!("journal: {}", cfg.journal.display());
    match agent::run(&cfg, &client, &api_key) {
        Ok((stop, summary)) => {
            println!("{summary}");
            match stop.as_str() {
                "end_turn" | "stop_sequence" => ExitCode::SUCCESS,
                "max_turns" => ExitCode::from(3),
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
    fn max_output_bytes_above_capture_is_refused() {
        let too_big = (bash::MAX_OUTPUT_BYTES + 1).to_string();
        let err = parse(&args(&["--max-output-bytes", &too_big]))
            .err()
            .unwrap();
        assert!(err.contains("--max-output-bytes"));
        let max = bash::MAX_OUTPUT_BYTES.to_string();
        assert!(parse(&args(&["--max-output-bytes", &max])).is_ok());
    }

    #[test]
    fn relative_skills_dir_becomes_absolute() {
        let (cfg, _, _) = parse(&args(&["--skills-dir", "rel/skills"])).unwrap();
        assert_eq!(
            cfg.skills_dir,
            std::env::current_dir().unwrap().join("rel/skills")
        );
    }

    #[test]
    fn home_workdir_is_refused_in_bwrap_only() {
        let home = std::env::var("HOME").unwrap();
        let base = ["run", "--task", "t", "--journal", "/tmp/lh-home.jsonl"];
        let with = |extra: &[&str]| -> Vec<String> {
            base.iter()
                .chain(["--workdir", home.as_str()].iter())
                .chain(extra)
                .map(|s| s.to_string())
                .collect()
        };
        assert!(parse(&with(&[])).err().unwrap().contains("$HOME"));
        assert!(parse(&with(&["--sandbox", "none"])).is_ok());
    }

    #[test]
    fn secret_and_host_options() {
        let (cfg, _, secrets) = parse(&args(&[
            "--secret",
            "GH_TOKEN=API.github.com,uploads.github.com",
            "--allow-host",
            "pypi.org",
            "--sandbox",
            "none",
        ]))
        .unwrap();
        assert_eq!(secrets[0].0, "GH_TOKEN");
        assert_eq!(secrets[0].1, ["api.github.com", "uploads.github.com"]);
        assert_eq!(cfg.policy.allow_hosts, ["pypi.org"]);
        assert_eq!(cfg.sandbox, sandbox::Backend::None);
        for bad in [
            "ANTHROPIC_API_KEY=a.b",
            "PATH=a.b",
            "https_proxy=a.b",
            "X=",
            "X=a.b/c",
            "1X=a.b",
            "NOEQ",
        ] {
            assert!(parse(&args(&["--secret", bad])).is_err(), "{bad} accepted");
        }
        for (a, b) in [("A", "A"), ("GH", "GH_TOKEN"), ("GH_TOKEN", "GH")] {
            let both = [
                "--secret",
                &format!("{a}=x.y"),
                "--secret",
                &format!("{b}=z.y"),
            ];
            let err = parse(&args(&both)).err().unwrap();
            assert!(err.contains("clashes"), "{err}");
        }
    }
}
