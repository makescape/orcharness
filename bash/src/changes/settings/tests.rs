//! What is kept of the settings of a repository, and what a real Git makes of it.

use super::*;

/// The keys of a file that `write` made.
fn keys(config: &[u8]) -> Vec<String> {
    let text = std::str::from_utf8(config).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let key = |pair: &[&str]| {
        let section = pair[0].trim_matches(['[', ']']).replace(" \"", ".");
        let name = pair[1].trim().split(" = ").next().unwrap();
        format!("{}.{name}", section.replace('"', ""))
    };
    lines.chunks(2).map(key).collect()
}

#[test]
fn a_repository_names_no_program_but_those_that_install_themselves_in_it() {
    let of = |rows: &[(&str, &str, &str)]| {
        let rows = rows
            .iter()
            .map(|(scope, key, value)| format!("{scope}\0{key}\n{value}\0"));
        let (config, _, off) = sorted(rows.collect::<String>().as_bytes(), true);
        (keys(&config), off)
    };
    let none = || (Vec::<String>::new(), Vec::<String>::new());
    let known = [
        ("local", "filter.lfs.clean", "git-lfs clean -- %f"),
        ("local", "filter.lfs.process", "git-lfs filter-process"),
        ("local", "filter.lfs.required", "true"),
        ("local", "filter.git-crypt.smudge", "\"git-crypt\" smudge"),
    ];
    assert_eq!(of(&known).0, known.map(|(_, key, _)| key));
    // Git reads the user's settings itself, whatever ours hold: their filter runs, not the one
    // that is put in its place.
    let user = ("global", "filter.nb.clean", "/usr/local/bin/nbstripout");
    assert_eq!(of(&[user]), none());
    for theirs in [
        "./x",
        "git-lfs clean; ./x",
        "/tmp/git-lfs clean",
        "git lfs clean",
    ] {
        let rows = [
            user,
            known[0],
            ("local", "filter.nb.clean", theirs),
            ("local", "filter.nb.required", "true"),
            ("local", "filter.lfs.smudge", theirs),
            ("worktree", "filter.a b.c.smudge", theirs),
        ];
        assert_eq!(of(&rows), none(), "{theirs}");
    }
    // What names a program, leads to other settings or holds a secret.
    for key in [
        "core.fsmonitor",
        "core.hookspath",
        "core.sshcommand",
        "diff.external",
        "diff.x.textconv",
        "include.path",
        "extensions.worktreeconfig",
        "hook.x.command",
        "lfs.extension.x.clean",
        "remote.o.uploadpack",
        "remote.o.url",
        "http.extraheader",
        "later.program",
    ] {
        assert_eq!(of(&[("local", key, "true")]), none(), "{key}");
    }
    // The user's own hook of that kind does not run either: none does here.
    let hook = [("global", "hook.mine.command", "x")];
    assert_eq!(of(&hook).1, ["hook.mine.enabled=false"]);
    // A worktree is as partial as the one it comes from. Nothing else goes to it, nor any word of
    // the repository's.
    let rows = "worktree\0core.sparsecheckout\ntrue\0worktree\0index.sparse\n./x\0\
                worktree\0core.fsmonitor\n./x\0local\0core.sparsecheckoutcone\ntrue\0";
    let (_, partial, _) = sorted(rows.as_bytes(), true);
    let partial = String::from_utf8(partial).unwrap();
    let expected = "[core]\n\tsparsecheckout = \"true\"\n[index]\n\tsparse = \"false\"\n";
    assert_eq!(partial, expected);
    // Nobody says whose they are.
    let unscoped = "filter.nb.clean\nnbstripout\0filter.lfs.clean\ngit-lfs clean -- %f\0";
    let (config, _, _) = sorted(unscoped.as_bytes(), false);
    assert_eq!(keys(&config), ["filter.lfs.clean"]);
}

#[test]
fn git_reads_the_settings_again_as_they_were() {
    let dir = tempfile::tempdir().unwrap();
    let mut listed = "core.bare\0".to_owned();
    let values = [
        "", " a  b ", "a\"b\\c", "l\nm\tn", "# ; no", "é\u{8}", "r\r",
    ];
    for (n, value) in values.iter().enumerate() {
        listed += &format!("branch.a \"b\\ {n}.c.merge\n{value}\0core.x{n}\n{value}\0");
    }
    let file = dir.path().join("written");
    fs::write(&file, sorted(listed.as_bytes(), false).0).unwrap();
    let mut read = git(dir.path());
    read.args(["config", "-z", "--list", "--file"]).arg(&file);
    let read = read.output().unwrap().stdout;
    assert_eq!(String::from_utf8(read).unwrap(), listed);
}

/// They hold no secret, are the user's alone and go with the value.
#[test]
fn they_last_as_long_as_the_work_on_the_files() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| assert!(git(dir.path()).args(args).status().unwrap().success());
    run(&["init", "-q"]);
    run(&["config", "http.extraheader", "Authorization: secret"]);
    let settings = Settings::of(dir.path()).unwrap();
    let place = settings.dir.path().to_owned();
    let text = fs::read_to_string(place.join("config")).unwrap();
    assert!(text.contains("[core]") && !text.contains("secret"));
    assert!(place.join("objects").is_dir() && !place.join("hooks").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&place).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    drop(settings);
    assert!(!place.exists() && dir.path().join(".git/objects").is_dir());
}
