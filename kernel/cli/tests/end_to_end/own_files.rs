//! What a task makes itself: a protected path the project did not have is the task's to
//! write, and a secret file it created is no contamination, until something else changes
//! that file. Then Docker, whose one card may cover a turn on the task's own files.
#[cfg(unix)]
use crate::support::allow;
use crate::support::{git, python, repo, tempdir, Collect, Scripted};
#[cfg(unix)]
use orcharness_kernel::analysis;
use orcharness_kernel::engine::ScriptedEngine;
use orcharness_kernel::harness::WebPage;
use orcharness_kernel::permissions::PermissionMode;
// Only the Unix tests (Docker, background commands) use these: Windows has neither.
#[cfg(unix)]
use orcharness_kernel::permissions::{Approver, Card, Decision, Scope};
use orcharness_kernel::{Harness, HarnessConfig, Task};
#[cfg(unix)]
use serde_json::{json, Value};
#[cfg(unix)]
use std::path::Path;
use std::sync::Arc;

fn fetch(url: &str, _: usize, _: &dyn Fn() -> bool) -> Result<WebPage, String> {
    Ok(WebPage {
        status: 200,
        url: url.into(),
        content_type: "text/plain".into(),
        text: "page".into(),
        truncated: false,
    })
}

const FETCH: &str = "orcharness.fetch('https://example.test').status";

/// Runs `cells` as one turn and returns the value of each, or its error.
fn turn(harness: &Harness, task: &mut Task, cells: &[&str]) -> Vec<String> {
    let known = harness.journal().task_events(&task.id).unwrap().len();
    let mut engine = ScriptedEngine::from_cells(cells);
    harness.run_turn(task, "Go", &mut engine).unwrap();
    harness.journal().task_events(&task.id).unwrap()[known..]
        .iter()
        .filter(|event| event.kind == "kernel.result")
        .map(|event| {
            let outcome = &event.payload["outcome"];
            let text = outcome["value"].as_str().or(outcome["error"].as_str());
            text.unwrap_or_default().to_owned()
        })
        .collect()
}

/// Names of the cards asked, and what taint each showed.
fn asked(approver: &Scripted) -> Vec<(String, Option<String>)> {
    let cards = approver.1.lock().unwrap();
    cards
        .iter()
        .map(|card| (card.name.clone(), card.taint.clone()))
        .collect()
}

/// `.env` and a workflow the project does not have: written by any means, without a card.
/// A `.env` changed by someone else since is protected again, from the cell and from
/// `orcharness.write_file` alike.
#[test]
fn a_protected_path_the_task_makes_is_its_own_until_someone_else_changes_it() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let approver = Scripted::new(vec![]);
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.web_fetch = Some(fetch);
    let harness = Harness::open(config, approver.clone(), Arc::new(Collect::default())).unwrap();
    let mut task = harness.create_task(&repo, "own-1", "HEAD").unwrap();
    let write = "import os\n\
                 kept = 1\n\
                 os.makedirs('.github/workflows', exist_ok=True)\n\
                 open('.github/workflows/ci.yml', 'w').write('ci')\n\
                 open('.env', 'w').write('JWT_SECRET=Zx9made-by-the-task-01\\n')";
    let again = "orcharness.write_file('.env', 'JWT_SECRET=Zx9made-by-the-task-02\\n')\n\
                 open('.env', 'a').write('PORT=3000\\n')\n\
                 orcharness.write_file('.github/workflows/cd.yml', 'cd')\n\
                 kept";
    let answers = turn(&harness, &mut task, &[write, again]);
    assert_eq!(answers[1], "1", "{answers:?}");
    let env = task.worktree.path.join(".env");
    assert_eq!(
        std::fs::read_to_string(&env).unwrap(),
        "JWT_SECRET=Zx9made-by-the-task-02\nPORT=3000\n"
    );
    assert_eq!(asked(&approver), []);

    // C2: a change the cell cannot be said to have made (neither its kernel nor a command's
    // arguments name the file: the user's hand meanwhile, as far as it knows) leaves the
    // file nobody's: the next cell finds it protected again, in a new kernel. C1 (second
    // review): so does a file made while a cell that never named it ran (below, `.github`
    // aside).
    let unnamed = "import subprocess\n\
                   subprocess.run(['sh', '-c', 'echo \"# edited\" >> \"$F\"'], env={'F': '.e' + 'nv'})";
    let answers = turn(&harness, &mut task, &[unnamed, "'kept' in globals()"]);
    assert_eq!(answers[1], "False", "{answers:?}");
    let answers = turn(
        &harness,
        &mut task,
        &["orcharness.write_file('.env', 'JWT_SECRET=Zx9made-by-the-task-02\\nPORT=3000\\n')"],
    );
    assert_eq!(asked(&approver).len(), 1, "{answers:?}");
    approver.1.lock().unwrap().clear();

    // The user puts a real key in it between two turns.
    std::fs::write(&env, "JWT_SECRET=Zx9the-key-of-the-user\n").unwrap();
    let retry = "def attempt(write):\n    \
                     try: write(); return 'written'\n    \
                     except (OSError, HostError): return 'refused'\n\
                 (attempt(lambda: open('.env', 'w').write('x')), attempt(lambda: orcharness.write_file('.env', 'x')),\n \
                  attempt(lambda: open('.github/workflows/ci.yml', 'w').write('ci 2')), 'kept' in globals())";
    let answers = turn(&harness, &mut task, &[retry]);
    assert_eq!(
        answers[0], "('refused', 'refused', 'written', False)",
        "the kernel restarted with the file protected"
    );
    assert_eq!(asked(&approver).len(), 1, "{:?}", asked(&approver));
    assert_eq!(asked(&approver)[0].0, "fs.write");
    assert!(std::fs::read_to_string(&env)
        .unwrap()
        .contains("of-the-user"));
    harness.close_task(task).unwrap();

    // Opened again, the task takes what it finds for the project's.
    let mut task = harness.reopen_task("own-1").unwrap().task;
    let answers = turn(
        &harness,
        &mut task,
        &[
            "try:\n    open('.github/workflows/ci.yml', 'w')\n    r = 'written'\n\
           except OSError:\n    r = 'refused'\nr",
        ],
    );
    assert_eq!(answers, ["'refused'"]);
    harness.close_task(task).unwrap();
}

/// The live run of 21/12/2026, in a folder holding another project whose `.env` is the
/// user's: listing it shows the name, and a README the cell writes through a helper mentions
/// `.env`. No content of the file reaches the model: nothing taints. Reading it does. What
/// counts is what the kernel opens, never what the code's text says (fifth review): the
/// documentation idioms of the reviews, written any way, taint nothing either.
#[test]
fn naming_the_users_env_in_a_listing_or_a_written_text_does_not_taint() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("tmp");
    std::fs::create_dir_all(folder.join("shop-bash3")).unwrap();
    std::fs::write(
        folder.join("shop-bash3/.env"),
        "STRIPE_KEY=Zx9the-key-of-the-user\n",
    )
    .unwrap();
    let approver = Scripted::new(vec![]);
    let config = HarnessConfig::new(dir.path().join("data"));
    let harness = Harness::open(config, approver, Arc::new(Collect::default())).unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "listed", PermissionMode::Auto, None)
        .unwrap();
    let cells = [
        "import os, glob\nfor d in sorted(glob.glob('shop*')):\n    print('==', d, sorted(os.listdir(d)))",
        "def W(path, text):\n    os.makedirs(os.path.dirname(path) or '.', exist_ok=True)\n    open(path, 'w').write(text)",
        "P = 'shop-kernel'\nW(f'{P}/README.md', '''\n```sh\ncp .env.example .env\n```\nPut `STRIPE_SECRET_KEY` in `.env`.\n''')\nW(f'{P}/.env.example', '''\n# Copy this file to .env.\nPORT=3000\n''')",
        "text = 'Copy .env.example to .env, then put `STRIPE_SECRET_KEY` in .env.'\norcharness.write_file('shop-kernel/SETUP.md', text)",
        "from pathlib import Path\ntext = Path('shop-kernel/README.md').read_text()\ntext += '\\nCopy .env.example to .env.'\nPath('shop-kernel/README.md').write_text(text)",
        "len(open('shop-kernel/README.md').read())",
        // The fifth review: files written from a dict in a loop, a config template held in a
        // variable, a README's `.replace`, f-strings through `dedent`, a helper named `write`.
        "files = {\n    'README.md': '''Setup\nCopy .env.example to .env\n''',\n    '.gitignore': '''node_modules/\n.env\n''',\n}\nfor path, body in files.items():\n    Path('shop-kernel', path).write_text(body)",
        "import json\nconfig = {'env_file': '.env', 'port': 3000, 'debug': False, 'secret': None}\nPath('shop-kernel/config.example.json').write_text(json.dumps(config, indent=2))",
        "p = Path('shop-kernel/README.md')\ntext = p.read_text()\ntext = text.replace('Setup', 'Setup\\nCopy .env.example to .env')\np.write_text(text)",
        "import textwrap\nname = 'shop'\nPath('shop-kernel/docs.md').write_text(textwrap.dedent(f'''\n    # {name}\n    Copy `.env.example` to `{'.env'}`.\n'''))",
        "def write(path, text):\n    Path(path).write_text(text)\nwrite('shop-kernel/docker-compose.yml', 'services:\\n  api:\\n    env_file: .env\\n')",
        "import subprocess\nsubprocess.run('echo .env >> shop-kernel/.gitignore', shell=True, check=True).returncode",
        "open('shop-kernel/.env.example').read().count('PORT')",
        // Commands (sixth review): a chained `echo` to `.gitignore`, a README written by a
        // here-document, `echo` then another command.
        "subprocess.run('echo node_modules/ > shop-kernel/.gitignore && echo .env >> shop-kernel/.gitignore', shell=True, check=True).returncode",
        "subprocess.run(\"cat > shop-kernel/README.md <<'EOF'\\n# Setup\\nCopy .env.example to .env\\nEOF\\n\", shell=True, check=True).returncode",
        "os.system('echo .env >> shop-kernel/.gitignore; ls shop-kernel > /dev/null')",
        // The project's own `.env`, copied from its template while the user's is beside it,
        // then read back by the task.
        "subprocess.run(['cp', '.env.example', '.env'], cwd='shop-kernel', check=True).returncode",
        "Path('shop-kernel/.env').read_text()",
        // Names, places and kinds of the user's file, never its content (seventh review).
        "subprocess.run('test -f shop-bash3/.env && ls -la shop-bash3/.env* > /dev/null', shell=True).returncode",
    ];
    let answers = turn(&harness, &mut task, &cells);
    assert!(answers.iter().all(|a| !a.contains("Error")), "{answers:?}");
    let events = harness.journal().task_events("listed").unwrap();
    assert!(
        !events.iter().any(|e| e.kind == "task.tainted"),
        "{answers:?}"
    );
    // Reading it is another matter.
    turn(
        &harness,
        &mut task,
        &["len(open('shop-bash3/.env').read())"],
    );
    let events = harness.journal().task_events("listed").unwrap();
    assert!(events.iter().any(|e| e.kind == "task.tainted"));
    harness.close_task(task).unwrap();
    // So does a command that reads it after a `cd`, or through a folder's pattern (seventh
    // review), from a folder with no `.env` of its own.
    for (index, command) in [
        "subprocess.run('cd shop-bash3 && wc -l .env', shell=True, capture_output=True).returncode",
        "subprocess.run('wc -l shop*/.env', shell=True, capture_output=True).returncode",
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("listed-{index}");
        let mut task = harness
            .create_task_in_folder_with(&folder, &id, PermissionMode::Auto, None)
            .unwrap();
        turn(
            &harness,
            &mut task,
            &[&format!("import subprocess\n{command}")],
        );
        // A new task owns nothing: `shop-kernel/.env`, made by the first, is the user's too.
        let read = orcharness_kernel::taint::TaintSource::File {
            path: "shop-bash3/.env".into(),
        };
        assert!(
            task.taint().contains(&read),
            "{command}: {:?}",
            task.taint()
        );
        harness.close_task(task).unwrap();
    }
}

/// The other way: a cell that reads the user's `.env`, however it names it, or runs a
/// command whose arguments name it, taints the task with it (fifth review).
#[test]
fn reading_the_users_env_however_it_is_named_taints() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("tmp");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(dir.path().join("x")).unwrap();
    for env in [folder.join(".env"), dir.path().join("x/.env")] {
        std::fs::write(env, "STRIPE_KEY=Zx9the-key-of-the-user\n").unwrap();
    }
    std::fs::write(
        folder.join("credentials"),
        "[default]\nkey = Zx9the-key-of-the-user\n",
    )
    .unwrap();
    // `load_dotenv` as python-dotenv reads the file: an `open` of the module's own.
    std::fs::write(
        folder.join("dotenv.py"),
        "import os\n\
         def load_dotenv(dotenv_path='.env'):\n    \
             with open(dotenv_path, encoding='utf-8') as stream:\n        \
                 for line in stream:\n            \
                     key, _, value = line.strip().partition('=')\n            \
                     os.environ.setdefault(key, value)\n    \
             return True\n",
    )
    .unwrap();
    let config = HarnessConfig::new(dir.path().join("data"));
    let harness =
        Harness::open(config, Scripted::new(vec![]), Arc::new(Collect::default())).unwrap();
    for (index, (cell, source)) in [
        ("len(open('.env').read())", ".env"),
        ("from pathlib import Path\nlen(Path('.env').read_text())", ".env"),
        ("from dotenv import load_dotenv\nload_dotenv()", ".env"),
        ("len(open('.e' + 'nv').read())", ".env"),
        (
            "import subprocess\nsubprocess.run(['cat', '../x/.env'], capture_output=True).returncode",
            "../x/.env",
        ),
        ("import os\nos.system('cat .env > /dev/null')", ".env"),
        (
            "import subprocess\nsubprocess.run(['sh', '-c', 'cat .env'], capture_output=True).returncode",
            ".env",
        ),
        (
            "import subprocess\nsubprocess.run('wc -l < .env', shell=True, capture_output=True).returncode",
            ".env",
        ),
        (
            "import subprocess\nsubprocess.run(['wc', '-l', 'credentials'], capture_output=True).returncode",
            "credentials",
        ),
        // Thirteenth review: a name the shell unescapes.
        ("import os\nos.system(r'cat \\.env > /dev/null')", ".env"),
        // Eleventh review: a pattern file given attached to its option.
        (
            "import subprocess\nsubprocess.run(['grep', '-f.env', 'dotenv.py'], capture_output=True).returncode",
            ".env",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("read-{index}");
        let mut task = harness
            .create_task_in_folder_with(&folder, &id, PermissionMode::Auto, None)
            .unwrap();
        let answers = turn(&harness, &mut task, &[cell]);
        assert_eq!(
            task.taint(),
            [orcharness_kernel::taint::TaintSource::File {
                path: source.into()
            }],
            "{cell}: {answers:?}"
        );
        harness.close_task(task).unwrap();
    }
}

/// A thread of an earlier cell that reads the user's `.env` once its cell is over: nothing
/// leaves meanwhile, and the next cell's start counts it before its first line.
#[test]
fn a_read_between_two_cells_counts_before_the_next() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("tmp");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(".env"), "STRIPE_KEY=Zx9the-key-of-the-user\n").unwrap();
    let config = HarnessConfig::new(dir.path().join("data"));
    let harness =
        Harness::open(config, Scripted::new(vec![]), Arc::new(Collect::default())).unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "between", PermissionMode::Auto, None)
        .unwrap();
    let later = "import threading, time\n\
                 def later():\n    \
                     time.sleep(0.3)\n    \
                     open('.e' + 'nv').read()\n\
                 threading.Thread(target=later, daemon=True).start()";
    turn(&harness, &mut task, &[later]);
    assert!(task.taint().is_empty(), "{:?}", task.taint());
    std::thread::sleep(std::time::Duration::from_millis(800));
    turn(&harness, &mut task, &["1"]);
    assert_eq!(
        task.taint(),
        [orcharness_kernel::taint::TaintSource::File {
            path: ".env".into()
        }]
    );
    harness.close_task(task).unwrap();
}

/// A1, C9: a benchmark run (`HarnessConfig::baseline`) keeps the conditions its scores were
/// measured in. What these cells gave on a161c85 (`parity-docker-runner`, 22/12/2026), and
/// the same today with the switch on: no network nor package cache, the system's PATH, the
/// protected path behind its card, a placeholder URL and a `.gitignore` naming `.env` taint.
#[cfg(target_os = "macos")]
#[test]
fn a_benchmark_run_keeps_the_kernel_of_its_scores() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(".env"), "KEY=Zx9the-key-of-the-user-01\n").unwrap();
    let approver = Scripted::new(vec![allow(Scope::Once)]);
    let mut config = HarnessConfig::new(dir.path().join("data"));
    orcharness_kernel_host::configure_web(&mut config);
    config.baseline = true;
    let harness = Harness::open(config, approver.clone(), Arc::new(Collect::default())).unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "bench", PermissionMode::Auto, None)
        .unwrap();
    let cells = [
        "import os, sys, json\nsystem = ('/usr/bin', '/bin', '/usr/sbin', '/sbin')\n\
         prefixes = (sys.base_prefix, os.path.realpath(sys.base_prefix), sys.prefix, os.path.realpath(sys.prefix))\n\
         json.dumps([os.environ.get('HTTPS_PROXY'), os.environ.get('npm_config_cache'),\n\
         [d for d in os.environ['PATH'].split(':') if d not in system and not d.startswith(prefixes)]])",
        "try:\n    os.makedirs('.github/workflows', exist_ok=True); open('.github/workflows/ci.yml', 'w').write('x'); r = 'written'\nexcept OSError as e:\n    r = 'refused ' + type(e).__name__\nr",
        "orcharness.write_file('.github/workflows/cd.yml', 'x'); 'written'",
        "print('postgres://app:app@db/app')",
        "open('.gitignore', 'w').write(\"\"\"\nnode_modules\n.env\n\"\"\"); 'ignore'",
        "import socket\ns = socket.socket()\ntry:\n    s.bind(('127.0.0.1', 0)); r = 'bound'\nexcept OSError as e:\n    r = e.errno\nr",
    ];
    let answers = turn(&harness, &mut task, &cells);
    assert_eq!(
        answers,
        [
            "'[null, null, []]'",
            "'refused PermissionError'",
            "'written'",
            "",
            "'ignore'",
            "1"
        ]
    );
    assert_eq!(asked(&approver), [("fs.write".to_owned(), None)]);
    let events = harness.journal().task_events("bench").unwrap();
    let sources: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "task.tainted")
        .map(|e| {
            e.payload["source"]["kind"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    assert_eq!(sources, ["redacted", "file"]);
    harness.close_task(task).unwrap();
}

/// C8: a long Docker build returned as a cell's value keeps its last lines and its status.
#[cfg(unix)]
#[test]
fn the_end_and_the_status_of_a_long_command_reach_the_model() {
    use std::os::unix::fs::PermissionsExt;
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let program = bin.join("docker");
    std::fs::write(
        &program,
        "#!/bin/sh\ni=0\nwhile [ $i -lt 400 ]; do echo \"step $i: building a layer of the image\"; i=$((i+1)); done\necho 'ERROR: failed to solve: process did not complete'\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let approver = Scripted::new(vec![allow(Scope::Turn)]);
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.host_path = Some(bin.into_os_string());
    let human = Arc::new(Human(approver));
    let harness = Harness::open(config, human, Arc::new(Collect::default())).unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "long", PermissionMode::Auto, None)
        .unwrap();
    let shown = turn(
        &harness,
        &mut task,
        &["orcharness.host_command(['docker', 'build', '.'], 'build')"],
    );
    assert!(
        shown[0].contains("ERROR: failed to solve"),
        "{}",
        &shown[0][shown[0].len().saturating_sub(300)..]
    );
    assert!(
        shown[0].ends_with("[exit 1]"),
        "{}",
        &shown[0][shown[0].len().saturating_sub(300)..]
    );
    assert!(!shown[0].contains("characters omitted"));
    harness.close_task(task).unwrap();
}

/// C1: a `.env` protected again is protected from the task's background commands too: those
/// started while it could write it are stopped.
/// C1 (third review): a cell that writes `.env` by name owns it, whatever the value it
/// writes looks like (`HOST=127.0.0.1`): no restart, and it may write it again.
#[test]
fn a_cell_that_writes_env_by_name_owns_it() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let approver = Scripted::new(vec![]);
    let config = HarnessConfig::new(dir.path().join("data"));
    let harness = Harness::open(config, approver, Arc::new(Collect::default())).unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "named-env", PermissionMode::Auto, None)
        .unwrap();
    let cells = [
        "from pathlib import Path\nkept = 1\nPath('.env').write_text('HOST=127.0.0.1')",
        "Path('.env').write_text('HOST=127.0.0.1\\nPORT=3000'); kept",
    ];
    let answers = turn(&harness, &mut task, &cells);
    assert_eq!(answers[1], "1", "{answers:?}");
    harness.close_task(task).unwrap();
}

/// C7 (second review): once the walk of secret files stops at its limit, a name the task's
/// own file has may be another file of the user's: it taints.
#[test]
fn an_owned_name_taints_when_not_every_secret_file_is_known() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let approver = Scripted::new(vec![]);
    let config = HarnessConfig::new(dir.path().join("data"));
    let harness = Harness::open(config, approver, Arc::new(Collect::default())).unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "cut", PermissionMode::Auto, None)
        .unwrap();
    turn(
        &harness,
        &mut task,
        &["open('.env', 'w').write('A=Zx9made-by-the-task-08\\n')"],
    );
    // The user adds more secret files than the walk reads, and their own `zz/.env`.
    for index in 0..40 {
        let sub = folder.join(format!("d{index:02}"));
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(
            sub.join(".npmrc"),
            format!("//r/:_authToken=Zx9token-{index:02}\n"),
        )
        .unwrap();
    }
    std::fs::create_dir_all(folder.join("zz")).unwrap();
    std::fs::write(folder.join("zz/.env"), "KEY=Zx9the-key-of-the-user-08\n").unwrap();
    turn(
        &harness,
        &mut task,
        &["import os\nos.chdir('zz')\nn = len(open('.env').read())\nos.chdir('..')\nn"],
    );
    let events = harness.journal().task_events("cut").unwrap();
    assert!(events.iter().any(|e| e.kind == "task.tainted"));
    harness.close_task(task).unwrap();
}

/// C1 (second review): a `.env` made while a cell ran that never named it is the user's as
/// far as the task knows (their editor, meanwhile): protected from the next cell.
#[cfg(unix)]
#[test]
fn a_file_made_by_no_cell_that_names_it_is_the_users() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let approver = Scripted::new(vec![]);
    let config = HarnessConfig::new(dir.path().join("data"));
    let harness = Harness::open(config, approver, Arc::new(Collect::default())).unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "unnamed", PermissionMode::Auto, None)
        .unwrap();
    let unnamed = "import subprocess\nsubprocess.run(['sh', '-c', 'echo A=Zx9made-elsewhere > .e\"\"nv']).returncode";
    let write = "try:\n    open('.env', 'a').write('x')\n    r = 'written'\nexcept OSError:\n    r = 'refused'\nr";
    let answers = turn(&harness, &mut task, &[unnamed, write]);
    assert_eq!(answers, ["0", "'refused'"]);
    harness.close_task(task).unwrap();
}

/// Unix only: Windows has no background commands (`docs/agents/windows.md`).
#[cfg(unix)]
#[test]
fn a_file_protected_again_stops_the_commands_that_could_write_it() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let approver = Scripted::new(vec![]);
    let config = HarnessConfig::new(dir.path().join("data"));
    let harness = Harness::open(config, approver, Arc::new(Collect::default())).unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "jobs", PermissionMode::Auto, None)
        .unwrap();
    let start = "open('.env', 'w').write('A=Zx9made-by-the-task-05\\n')\n\
                 job = orcharness.run(['python3', '-c', 'import time\\nwhile True:\\n    open(\".env\", \"a\").write(\"\")\\n    time.sleep(0.2)'], timeout=120)\n\
                 job.status()['status']";
    let id = cell_id(&turn(&harness, &mut task, &[start, "job.id"])[1]);
    // The user puts their key in it.
    std::fs::write(folder.join(".env"), "A=Zx9the-key-of-the-user\n").unwrap();
    let after = turn(
        &harness,
        &mut task,
        &[&format!("orcharness.job({id:?}).status()['status']")],
    );
    assert_ne!(after[0], "'running'", "{after:?}");
    harness.close_task(task).unwrap();
}

#[cfg(unix)]
fn cell_id(value: &str) -> String {
    value.trim_matches('\'').to_owned()
}

/// C3: a large `.env` the task made is the user's again once they change it past what is
/// read of it for its values. C4: the task's own root `.env` does not hide the user's
/// `shop/.env` from a cell that changed folder.
#[test]
fn a_large_own_file_and_another_of_the_same_name_stay_the_users() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir_all(folder.join("shop")).unwrap();
    let approver = Scripted::new(vec![]);
    let config = HarnessConfig::new(dir.path().join("data"));
    let harness = Harness::open(config, approver.clone(), Arc::new(Collect::default())).unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "large", PermissionMode::Auto, None)
        .unwrap();
    let make =
        "open('.env', 'w').write('JWT_SECRET=Zx9made-by-the-task-03\\n' + '# padding\\n' * 9000)";
    turn(&harness, &mut task, &[make]);
    let env = folder.join(".env");
    assert!(std::fs::metadata(&env).unwrap().len() > 64 * 1024);
    // The user adds a key at its end, past the first 64 KiB.
    let mut text = std::fs::read_to_string(&env).unwrap();
    text.push_str("STRIPE_KEY=Zx9the-key-of-the-user\n");
    std::fs::write(&env, text).unwrap();
    let write = "try:\n    open('.env', 'a').write('x')\n    r = 'written'\nexcept OSError:\n    r = 'refused'\nr";
    assert_eq!(turn(&harness, &mut task, &[write]), ["'refused'"]);

    // C4: the user's own `shop/.env`, read from `shop` by the name the task's file has.
    std::fs::write(
        folder.join("shop/.env"),
        "KEY=Zx9the-shop-key-of-the-user\n",
    )
    .unwrap();
    let other = dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let mut task = {
        harness.close_task(task).unwrap();
        harness
            .create_task_in_folder_with(&other, "named", PermissionMode::Auto, None)
            .unwrap()
    };
    std::fs::create_dir_all(other.join("shop")).unwrap();
    turn(
        &harness,
        &mut task,
        &["open('.env', 'w').write('A=Zx9made-by-the-task-04\\n')"],
    );
    std::fs::write(other.join("shop/.env"), "KEY=Zx9the-shop-key-of-the-user\n").unwrap();
    turn(
        &harness,
        &mut task,
        &["import os\nos.chdir('shop')\nn = len(open('.env').read())\nos.chdir('..')\nn"],
    );
    let events = harness.journal().task_events("named").unwrap();
    assert!(
        events.iter().any(|e| e.kind == "task.tainted"),
        "the user's shop/.env was read under the name of the task's own"
    );
    harness.close_task(task).unwrap();
}

/// An ordinary API project names `.env` in every other file, makes one and prints a
/// database URL: no page asks for a card after it. The `.env` of the user, or a key they
/// add to the task's, still taints.
#[test]
fn the_files_of_an_ordinary_project_do_not_taint_and_the_users_still_do() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let approver = Scripted::new(vec![]);
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.web_fetch = Some(fetch);
    let harness = Harness::open(config, approver.clone(), Arc::new(Collect::default())).unwrap();
    let mut task = harness.create_task(&repo, "own-2", "HEAD").unwrap();
    let project = "import os, secrets, subprocess\n\
        os.makedirs('shop')\n\
        open('shop/.gitignore', 'w').write('''node_modules\n.env\n.env.*\n!.env.example\n''')\n\
        open('shop/README.md', 'w').write('Copy .env.example to .env')\n\
        open('shop/.env.example', 'w').write('DATABASE_URL=postgres://shop:shop@localhost:5432/shop\\nJWT_SECRET=\\n')";
    let secret = "X = 'shop'\n\
        value = 'Zx9' + secrets.token_hex(12)\n\
        open(f'{X}/.env', 'w').write(open(f'{X}/.env.example').read().replace('JWT_SECRET=', 'JWT_SECRET=' + value))\n\
        print(subprocess.run('. ./.env; echo $DATABASE_URL $JWT_SECRET', shell=True, cwd=X, capture_output=True, text=True).stdout)";
    // The same on Linux, whose kernel also reads the user's home: what taints is what the
    // kernel reads, and these files are the task's own (fifth and sixth reviews).
    let answers = turn(&harness, &mut task, &[project, FETCH, secret, FETCH]);
    // Every cell ran: what `turn` gives back is a value, never an error.
    assert!(answers.iter().all(|a| !a.contains("Error")), "{answers:?}");
    assert_eq!((answers[1].as_str(), answers[3].as_str()), ("200", "200"));
    assert_eq!(asked(&approver), [], "{:?}", task.taint());
    assert!(task.taint().is_empty(), "{:?}", task.taint());
    // Masked all the same: the values of the file and the password of the URL.
    let made = std::fs::read_to_string(task.worktree.path.join("shop/.env")).unwrap();
    let made = made.split("JWT_SECRET=").nth(1).unwrap().trim();
    let events = harness.journal().task_events("own-2").unwrap();
    assert!(!events.iter().any(|event| {
        let text = event.payload.to_string();
        text.contains(made) || text.contains("shop:shop@localhost")
    }));

    // The user adds their own key: the file is theirs from then on.
    std::fs::write(
        task.worktree.path.join("shop/.env"),
        "STRIPE_KEY=Zx9the-key-of-the-user\n",
    )
    .unwrap();
    turn(
        &harness,
        &mut task,
        &["len(open('shop/.env').read())", FETCH],
    );
    let cards = asked(&approver);
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0].0, "web.fetch");
    assert!(cards[0].1.as_ref().unwrap().contains("shop/.env"));
    harness.close_task(task).unwrap();

    // Theirs from the start, wherever it is: named from its folder, it still taints.
    std::fs::create_dir(repo.join("app")).unwrap();
    std::fs::write(repo.join("app/.env.local"), "KEY=Zx9the-key-of-the-user\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "app"]);
    for (id, code) in [
        ("own-3", "open('app/.env.local').read()[:0]"),
        ("own-4", "import subprocess\nsubprocess.run('cat .env*', shell=True, cwd='app', capture_output=True).returncode"),
    ] {
        let mut task = harness.create_task(&repo, id, "HEAD").unwrap();
        turn(&harness, &mut task, &[code]);
        assert_eq!(task.taint().len(), 1, "{id}: {:?}", task.taint());
        harness.close_task(task).unwrap();
    }
}

/// A `docker` that says how it was called.
#[cfg(unix)]
pub(crate) fn fake_docker(folder: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(folder).unwrap();
    let program = folder.join("docker");
    std::fs::write(&program, "#!/bin/sh\necho \"$PWD: $*\"\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The human at the window, who alone can approve a host command.
#[cfg(unix)]
pub(crate) struct Human(pub(crate) Arc<Scripted>);

#[cfg(unix)]
impl Approver for Human {
    fn interactive_commands(&self) -> bool {
        true
    }
    fn decide(&self, card: &Card) -> orcharness_kernel::permissions::Answer {
        self.0.decide(card)
    }
}

/// A Docker setting masked on the card and in the journal still taints the task by what it
/// carries (eighth review): a value of the user's `.env` typed in the cell, a token of a known
/// format; a password the cell made shows masked and taints nothing.
#[cfg(unix)]
#[test]
fn a_masked_docker_setting_still_taints_by_what_it_carries() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    std::fs::write(
        repo.join(".env"),
        "DB_PASSWORD=Zx9known-value-of-the-user\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "env"]);
    // A Docker that says nothing: what taints is the call, never its output.
    let bin = dir.path().join("bin");
    fake_docker(&bin);
    std::fs::write(bin.join("docker"), "#!/bin/sh\nexit 0\n").unwrap();
    let approver = Scripted::new(vec![
        allow(Scope::Once),
        allow(Scope::Once),
        allow(Scope::Once),
    ]);
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.host_path = Some(bin.clone().into_os_string());
    let harness = Harness::open(
        config,
        Arc::new(Human(approver.clone())),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let docker = |id: &str, setting: &str| {
        let mut task = harness.create_task(&repo, id, "HEAD").unwrap();
        let cell = format!(
            "import secrets\n\
             orcharness.host_command(['docker', 'run', '-d', '-e', {setting}, 'postgres'], 'database')['exitCode']"
        );
        let answers = turn(&harness, &mut task, &[&cell]);
        assert_eq!(answers, ["0"], "{id}");
        let taint = task.taint().to_vec();
        let events = harness.journal().task_events(id).unwrap();
        let call = events
            .iter()
            .find(|e| e.kind == "host.call")
            .unwrap()
            .payload
            .clone();
        harness.close_task(task).unwrap();
        (taint, call)
    };
    let known = "Zx9known-value-of-the-user";
    let (taint, call) = docker("docker-known", &format!("'POSTGRES_PASSWORD={known}'"));
    assert!(
        taint.iter().any(|source| source.file() == Some(".env")),
        "{taint:?}"
    );
    assert!(!call.to_string().contains(known), "{call}");
    let token = "sk-proj-FAKEe5c4pE0nly4T3st1ngRedaction9xQ";
    let (taint, call) = docker("docker-token", &format!("'OPENAI_API_KEY={token}'"));
    assert!(
        taint.iter().any(|source| matches!(
            source,
            orcharness_kernel::taint::TaintSource::Redacted { .. }
        )),
        "{taint:?}"
    );
    assert!(!call.to_string().contains(token), "{call}");
    let (taint, call) = docker(
        "docker-made",
        "'POSTGRES_PASSWORD=' + secrets.token_hex(16)",
    );
    assert!(taint.is_empty(), "{taint:?}");
    let shown = call["params"]["argv"][4].as_str().unwrap().to_owned();
    assert!(
        shown.starts_with("POSTGRES_PASSWORD=") && !shown.contains(char::is_numeric),
        "{shown}"
    );
    let cards = approver.1.lock().unwrap().clone();
    assert_eq!(cards.len(), 3);
    for card in &cards {
        let text = card.input.to_string();
        assert!(!text.contains(known) && !text.contains(token), "{text}");
    }
}

/// What an agent does with Docker in one turn takes one card: build, compose, run, exec,
/// from a subfolder of the project. The answer covers this turn and this program only.
#[cfg(unix)]
#[test]
fn one_card_covers_docker_for_the_turn_and_nothing_else() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    std::fs::write(repo.join(".env"), "KEY=Zx9the-key-of-the-user\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "env"]);
    let bin = dir.path().join("bin");
    fake_docker(&bin);
    let deny = || Decision::Deny {
        reason: "refused by the user".into(),
    };
    // A client that offers « the whole task » gets the turn.
    let approver = Scripted::new(vec![
        allow(Scope::Task),
        deny().into(),
        allow(Scope::Once),
        deny().into(),
        allow(Scope::Turn),
        allow(Scope::Turn),
    ]);
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.host_path = Some(bin.clone().into_os_string());
    let harness = Harness::open(
        config,
        Arc::new(Human(approver.clone())),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let mut task = harness.create_task(&repo, "docker-1", "HEAD").unwrap();
    let build = "import os\nos.makedirs('shop')\nopen('shop/Dockerfile', 'w').write('FROM scratch')\n\
                 r = orcharness.host_command(['docker', 'build', '-t', 'shop', '.'], 'build the image', cwd='shop')\n\
                 r['output']";
    let compose = "orcharness.host_command(['docker', 'compose', '-f', 'shop/compose.yaml', 'up', '-d'], 'start the database')";
    let run = "os.chdir('shop')\n\
               orcharness.host_command(['docker', 'run', '-d', '-e', 'DATABASE_URL=postgres://shop:Zx9-long-password@db/shop', 'shop'], 'start the API')";
    // Another program keeps its own card, whatever Docker's covers.
    let shell = "orcharness.host_command(['/bin/sh', '-c', 'docker ps'], 'list')";
    let answers = turn(&harness, &mut task, &[build, compose, run, shell]);
    assert!(answers[0].contains("/shop: build -t shop ."), "{answers:?}");
    assert!(answers[1].contains("up -d") && answers[1].contains("[exit 0]"));
    assert!(answers[2].contains("/shop: run -d -e"), "{answers:?}");
    assert!(answers[3].contains("refused by the user"), "{answers:?}");

    let cards = approver.1.lock().unwrap().clone();
    let names: Vec<&str> = cards.iter().map(|card| card.name.as_str()).collect();
    assert_eq!(names, ["command.docker", "command.once"]);
    let docker = &cards[0];
    assert!(docker.groupable && docker.taint.is_none());
    assert_eq!(docker.input["allowForTurn"], true);
    assert_eq!(docker.input["argv"][0], "docker");
    assert!(docker.input["cwd"].as_str().unwrap().ends_with("/shop"));
    assert_eq!(docker.input["program"], json!(bin.join("docker")));
    for text in [&docker.summary, docker.input["warning"].as_str().unwrap()] {
        assert!(text.contains("account's rights on this machine"), "{text}");
    }
    assert!(!cards[1].groupable && cards[1].input.get("allowForTurn").is_none());

    // The next turn asks again; « once » covers one command, and a refusal the turn.
    let ps = "orcharness.host_command(['docker', 'ps'], 'list')['exitCode']";
    let answers = turn(&harness, &mut task, &[ps, ps, ps]);
    assert_eq!(answers[0], "0");
    assert!(answers[1].contains("refused by the user"), "{answers:?}");
    assert!(answers[2].contains("refused by the user"), "{answers:?}");
    assert_eq!(approver.1.lock().unwrap().len(), 4, "no card for the third");

    // A secret file of the user, met after the approval, ends it: one card that names it,
    // then nothing more for the rest of the turn.
    let read = "len(open('../.env').read())";
    let answers = turn(&harness, &mut task, &[ps, ps, read, ps, read, ps]);
    assert_eq!(answers[5], "0", "{answers:?}");
    let cards = approver.1.lock().unwrap().clone();
    assert_eq!(cards.len(), 6);
    assert!(cards[4]
        .taint
        .as_ref()
        .unwrap()
        .contains("a secret redacted"));
    assert!(
        // Read from `shop`: the task's folder's own `.env`.
        cards[5].taint.as_ref().unwrap().ends_with("and `.env`"),
        "{:?}",
        cards[5].taint
    );

    let events = harness.journal().task_events("docker-1").unwrap();
    let decided: Vec<&Value> = events
        .iter()
        .filter(|event| event.kind == "permission.decided" && event.payload["by"] == "grant")
        .map(|event| &event.payload["grant"]["scope"])
        .collect();
    assert_eq!(decided, ["turn"; 4], "never the task");
    assert!(!events
        .iter()
        .any(|event| event.payload.to_string().contains("Zx9-long-password")));
    assert_eq!(analysis::analyze(&events).findings, Vec::new());
    harness.close_task(task).unwrap();
}

/// Waits for an answer nobody gives: the card goes with the cell that asked.
#[cfg(unix)]
struct Away(std::sync::Mutex<Vec<String>>);

#[cfg(unix)]
impl Approver for Away {
    fn interactive_commands(&self) -> bool {
        true
    }
    fn decide(&self, _: &Card) -> orcharness_kernel::permissions::Answer {
        unreachable!("a host command's card can be withdrawn")
    }
    fn decide_while(
        &self,
        card: &Card,
        _: orcharness_kernel::permissions::CardPayload,
        gone: &dyn Fn() -> bool,
    ) -> orcharness_kernel::permissions::Answer {
        let started = std::time::Instant::now();
        while !gone() {
            assert!(started.elapsed().as_secs() < 20, "never withdrawn");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        self.0.lock().unwrap().push(card.id.clone());
        Decision::Deny {
            reason: "what asked for it ended first".into(),
        }
        .into()
    }
}

/// Stopped while its card is up, a Docker command takes its card with it, in more time
/// than a cell has: nobody refused it, and the next turn asks again.
#[cfg(unix)]
#[test]
fn a_docker_card_goes_with_the_cell_that_raised_it() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir(&folder).unwrap();
    let bin = dir.path().join("bin");
    fake_docker(&bin);
    let approver = Arc::new(Away(std::sync::Mutex::default()));
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.host_path = Some(bin.into_os_string());
    config.exec_timeout = std::time::Duration::from_secs(1);
    let harness = Harness::open(config, approver.clone(), Arc::new(Collect::default())).unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "docker-3", PermissionMode::Auto, None)
        .unwrap();
    let ps = "orcharness.host_command(['docker', 'ps'], 'list')";
    for _ in 0..2 {
        let control = task.turn_control();
        let stop = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(2));
            control.interrupt();
        });
        let answers = turn(&harness, &mut task, &[ps]);
        stop.join().unwrap();
        assert!(answers[0].contains("ended first"), "{answers:?}");
    }
    assert_eq!(approver.0.lock().unwrap().len(), 2, "asked in each turn");
    let events = harness.journal().task_events("docker-3").unwrap();
    let by: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "permission.decided" && e.payload["cardId"].is_string())
        .map(|e| e.payload["by"].clone())
        .collect();
    assert_eq!(by, [json!("harness"), json!("harness")]);
    harness.close_task(task).unwrap();
}

/// An engine whose own classifier judges each cell before it asks for it (Claude Code in
/// its `auto` mode).
#[cfg(unix)]
pub(crate) struct Judging(pub(crate) ScriptedEngine);

#[cfg(unix)]
impl orcharness_kernel::engine::Engine for Judging {
    fn name(&self) -> &str {
        "judging"
    }
    fn start_turn(&mut self, consigne: &str) -> Result<(), orcharness_kernel::engine::EngineError> {
        self.0.start_turn(consigne)
    }
    fn next(
        &mut self,
        last: Option<orcharness_kernel::engine::ToolResult>,
    ) -> Result<orcharness_kernel::engine::EngineStep, orcharness_kernel::engine::EngineError> {
        self.0.next(last)
    }
    fn judges_cells(&self) -> bool {
        true
    }
}

/// D3': a cell the engine's classifier let through runs Docker without a card of the
/// harness, as T3 Code does. A cell where it could not read `docker`, a refusal of the
/// turn and a secret file of the user still go through the card.
#[cfg(unix)]
#[test]
fn a_cell_the_engines_classifier_judged_runs_docker_without_a_card() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir_all(folder.join("shop")).unwrap();
    std::fs::write(folder.join(".env"), "KEY=Zx9the-key-of-the-user\n").unwrap();
    let bin = dir.path().join("bin");
    fake_docker(&bin);
    let approver = Scripted::new(vec![
        Decision::Deny {
            reason: "refused by the user".into(),
        }
        .into(),
        allow(Scope::Turn),
    ]);
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.host_path = Some(bin.into_os_string());
    let harness = Harness::open(
        config,
        Arc::new(Human(approver.clone())),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "judged", PermissionMode::Auto, None)
        .unwrap();
    // Someone answers this session's cards: its client said so.
    task.set_attended(true);
    let judged = |harness: &Harness, task: &mut Task, cells: &[&str]| {
        let mut engine = Judging(ScriptedEngine::from_cells(cells));
        harness.run_turn(task, "Go", &mut engine).unwrap();
        let events = harness.journal().task_events(&task.id).unwrap();
        let results: Vec<String> = events
            .iter()
            .filter(|event| event.kind == "kernel.result")
            .map(|event| {
                let outcome = &event.payload["outcome"];
                let text = outcome["value"].as_str().or(outcome["error"].as_str());
                text.unwrap_or_default().to_owned()
            })
            .collect();
        results[results.len() - cells.len()..].to_vec()
    };
    let build = "orcharness.host_command(['docker', 'build', '.'], 'build', cwd='shop')['output']";
    let ps = "orcharness.host_command(['docker', 'ps'], 'list')['exitCode']";
    // A helper of an earlier cell, whose call never says `docker`: judged all the same.
    let helper = "def dk(*args):\n    return orcharness.host_command(['dock' + 'er', *args], 'docker')['exitCode']";
    let hidden = "dk('ps')";
    let answers = judged(&harness, &mut task, &[build, ps, helper, hidden]);
    assert!(answers[0].contains("/shop: build ."), "{answers:?}");
    assert_eq!(answers[1], "0");
    assert_eq!(answers[3], "0", "{answers:?}");
    assert!(approver.1.lock().unwrap().is_empty());
    // Any other program than the resolved Docker keeps its own card, refused here.
    let other = "orcharness.host_command(['/bin/echo', 'x'], 'echo')['exitCode']";
    let answers = judged(&harness, &mut task, &[other]);
    assert!(answers[0].contains("refused by the user"), "{answers:?}");
    let cards = approver.1.lock().unwrap().clone();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].name, "command.once");
    // A secret file of the user, named since: its card, which covers the turn.
    let answers = judged(&harness, &mut task, &["len(open('.env').read())", ps, ps]);
    assert_eq!(answers[1..], ["0", "0"]);
    let cards = approver.1.lock().unwrap().clone();
    assert_eq!(cards.len(), 2);
    assert!(cards[1].taint.as_ref().unwrap().contains(".env"));
    let events = harness.journal().task_events("judged").unwrap();
    let by: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "permission.decided" && e.payload["key"] == "host:command.docker")
        .map(|e| e.payload["by"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(by, ["engine", "engine", "engine", "grant"]);
    assert_eq!(analysis::analyze(&events).findings, Vec::new());
    harness.close_task(task).unwrap();
}

/// What the engine judged does not replace the card when nobody said they answer (an
/// unattended run, an older client), nor when the user's rule asks for it.
#[cfg(unix)]
#[test]
fn an_unattended_turn_and_an_ask_rule_keep_the_docker_card_whatever_was_judged() {
    if python().is_none() {
        return;
    }
    for rule in [None, Some(orcharness_kernel::permissions::Rule::Ask)] {
        let dir = tempdir();
        let folder = dir.path().join("project");
        std::fs::create_dir_all(&folder).unwrap();
        let bin = dir.path().join("bin");
        fake_docker(&bin);
        let approver = Scripted::new(vec![allow(Scope::Once)]);
        let mut config = HarnessConfig::new(dir.path().join("data"));
        config.host_path = Some(bin.into_os_string());
        if let Some(rule) = rule {
            config
                .policy
                .rules
                .insert("host:command.docker".into(), rule);
        }
        let human = Arc::new(Human(approver.clone()));
        let harness = Harness::open(config, human, Arc::new(Collect::default())).unwrap();
        let mut task = harness
            .create_task_in_folder_with(&folder, "kept", PermissionMode::Auto, None)
            .unwrap();
        // Attended with the rule only: without it, nobody said someone answers.
        task.set_attended(rule.is_some());
        let ps = "orcharness.host_command(['docker', 'ps'], 'list')['exitCode']";
        let mut engine = Judging(ScriptedEngine::from_cells(&[ps]));
        harness.run_turn(&mut task, "Go", &mut engine).unwrap();
        assert_eq!(approver.1.lock().unwrap().len(), 1, "{rule:?}");
        harness.close_task(task).unwrap();
    }
}

/// Plays `cells`, running `before[i]` (if any) just before cell `i` is handed out.
#[cfg(unix)]
struct Between {
    cells: ScriptedEngine,
    before: Vec<Option<Box<dyn Fn() + Send>>>,
    next: usize,
}

#[cfg(unix)]
impl orcharness_kernel::engine::Engine for Between {
    fn name(&self) -> &str {
        "between"
    }
    fn start_turn(&mut self, consigne: &str) -> Result<(), orcharness_kernel::engine::EngineError> {
        self.cells.start_turn(consigne)
    }
    fn next(
        &mut self,
        last: Option<orcharness_kernel::engine::ToolResult>,
    ) -> Result<orcharness_kernel::engine::EngineStep, orcharness_kernel::engine::EngineError> {
        if let Some(Some(action)) = self.before.get(self.next) {
            action();
        }
        self.next += 1;
        self.cells.next(last)
    }
}

/// A refusal of the turn holds against a grant given before it: Docker allowed for the
/// turn, the `docker` link moved to another program whose card is refused, then moved back.
#[cfg(unix)]
#[test]
fn a_refusal_of_the_turn_holds_against_an_earlier_grant() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let (first, second, bin) = (
        dir.path().join("a"),
        dir.path().join("b"),
        dir.path().join("bin"),
    );
    fake_docker(&first);
    fake_docker(&second);
    std::fs::write(second.join("docker"), "#!/bin/sh\necho other \"$*\"\n").unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let link = bin.join("docker");
    std::os::unix::fs::symlink(first.join("docker"), &link).unwrap();
    let approver = Scripted::new(vec![
        allow(Scope::Turn),
        Decision::Deny {
            reason: "refused by the user".into(),
        }
        .into(),
    ]);
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.host_path = Some(bin.into_os_string());
    let human = Arc::new(Human(approver.clone()));
    let harness = Harness::open(config, human, Arc::new(Collect::default())).unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "swapped", PermissionMode::Auto, None)
        .unwrap();
    let point = |to: std::path::PathBuf| {
        let link = link.clone();
        Some(Box::new(move || {
            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(to.join("docker"), &link).unwrap();
        }) as Box<dyn Fn() + Send>)
    };
    let ps = "orcharness.host_command(['docker', 'ps'], 'list')['exitCode']";
    let mut engine = Between {
        cells: ScriptedEngine::from_cells(&[ps, ps, ps]),
        before: vec![None, point(second.clone()), point(first.clone())],
        next: 0,
    };
    harness.run_turn(&mut task, "Go", &mut engine).unwrap();
    let events = harness.journal().task_events("swapped").unwrap();
    let results: Vec<String> = events
        .iter()
        .filter(|e| e.kind == "kernel.result")
        .map(|e| e.payload["outcome"].to_string())
        .collect();
    assert!(results[0].contains("\"0\""), "{results:?}");
    assert!(results[1].contains("refused by the user"), "{results:?}");
    assert!(results[2].contains("refused by the user"), "{results:?}");
    assert_eq!(approver.1.lock().unwrap().len(), 2);
    harness.close_task(task).unwrap();
}

/// Waits for nobody: the first card expires, the second is answered.
#[cfg(unix)]
struct Late(std::sync::Mutex<usize>);

#[cfg(unix)]
impl Approver for Late {
    fn interactive_commands(&self) -> bool {
        true
    }
    fn decide(&self, _: &Card) -> orcharness_kernel::permissions::Answer {
        unreachable!("asked through decide_answered")
    }
    fn decide_answered(
        &self,
        _: &Card,
        _: orcharness_kernel::permissions::CardPayload,
        _: Option<&dyn Fn() -> bool>,
    ) -> Result<orcharness_kernel::permissions::Answer, orcharness_kernel::permissions::Unanswered>
    {
        let mut asked = self.0.lock().unwrap();
        *asked += 1;
        match *asked {
            1 => Err(orcharness_kernel::permissions::Unanswered::Expired(
                "nobody answered within 15 minutes".into(),
            )),
            _ => Ok(allow(Scope::Once)),
        }
    }
}

/// D4: an expired card is nobody's refusal: journaled as a timeout, and the same turn may
/// ask again.
#[cfg(unix)]
#[test]
fn an_expired_docker_card_is_not_a_refusal_of_the_user() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let bin = dir.path().join("bin");
    fake_docker(&bin);
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.host_path = Some(bin.into_os_string());
    let late = Arc::new(Late(std::sync::Mutex::new(0)));
    let harness = Harness::open(config, late.clone(), Arc::new(Collect::default())).unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "late", PermissionMode::Auto, None)
        .unwrap();
    let ps = "orcharness.host_command(['docker', 'ps'], 'list')['exitCode']";
    let answers = turn(&harness, &mut task, &[ps, ps]);
    assert!(answers[0].contains("nobody answered"), "{answers:?}");
    assert!(!answers[0].contains("refused by the user"), "{answers:?}");
    assert_eq!(answers[1], "0", "asked again in the same turn");
    let events = harness.journal().task_events("late").unwrap();
    let by: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "permission.decided" && e.payload["cardId"].is_string())
        .map(|e| e.payload["by"].clone())
        .collect();
    assert_eq!(by, [json!("timeout"), json!("human")]);
    harness.close_task(task).unwrap();
}

/// Nobody there, or Plan: no Docker.
#[cfg(unix)]
#[test]
fn docker_needs_a_human_and_auto() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir(&folder).unwrap();
    let bin = dir.path().join("bin");
    fake_docker(&bin);
    let approver = Scripted::new(vec![allow(Scope::Turn), allow(Scope::Turn)]);
    for (human, mode) in [(true, PermissionMode::Plan), (false, PermissionMode::Auto)] {
        let mut config = HarnessConfig::new(dir.path().join(format!("data-{human}")));
        config.host_path = Some(bin.clone().into_os_string());
        let seat: Arc<dyn Approver> = match human {
            true => Arc::new(Human(approver.clone())),
            false => approver.clone(),
        };
        let harness = Harness::open(config, seat, Arc::new(Collect::default())).unwrap();
        let mut task = harness
            .create_task_in_folder_with(&folder, "docker-2", mode, None)
            .unwrap();
        for method in ["command.once", "command.docker"] {
            let call = format!("orcharness.call('{method}', argv=['docker', 'ps'], reason='r')");
            let answers = turn(&harness, &mut task, &[&call]);
            assert!(answers[0].contains("HostError"), "{answers:?}");
        }
        harness.close_task(task).unwrap();
    }
    assert_eq!(asked(&approver), []);
}
