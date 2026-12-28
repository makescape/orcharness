//! A repository that a cell can write beneath its folder, a submodule's or one of its own:
//! its settings name programs, and orcharness's own git, outside the sandbox, starts none.
use super::linked_git::tests::{git, Fixture};
use super::Task;
use crate::harness::Identity;
use crate::permissions::PermissionMode;
use std::path::{Path, PathBuf};

/// `box/own`, a repository of the cell's own with one commit. In a folder and file by file:
/// without namespaces, Linux lets a cell make nothing at the root nor change a mode, as
/// `git init` does.
const OWN: &str = "copy('box/template/dotgit', 'box/own/.git')\n\
    copy('box/template/files', 'box/own')\n\
    'made'";

/// What a cell writes: in `settings`, those of the repository whose files are in `folder`, a
/// filter that leaves `marker`; then a file of the same size as before, for git to ask that
/// filter whether it changed.
fn plant(folder: &str, settings: &str, marker: &Path) -> String {
    format!(
        "folder = Path({folder:?})\n\
         def settings():\n    \
             with open({settings:?}, 'a') as f:\n        \
                 f.write('[core]\\n\\tworktree = ' + os.path.abspath(folder) + '\\n')\n        \
                 f.write('[filter \"zz\"]\\n\\tclean = touch {marker}; cat\\n')\n    \
             (folder / '.gitattributes').write_text('*.zz filter=zz\\n')\n    \
             (folder / 'f.zz').write_text('bbbb\\n')\n\
         attempt(settings)",
        marker = marker.display()
    )
}

/// `name`, a project with the submodule `lib`, checked out.
fn with_submodule(fixture: &Fixture, name: &str) -> PathBuf {
    let library = fixture.project(&format!("{name}-library"));
    std::fs::write(library.join("f.zz"), "aaaa\n").unwrap();
    git(&library, &["add", "f.zz"]);
    git(&library, &["commit", "-qm", "library"]);
    let project = fixture.project(name);
    // What a cell makes a repository of, tracked under another name.
    let template = project.join("box/template");
    let files = template.join("files");
    std::fs::create_dir_all(&files).unwrap();
    git(&files, &["init", "-q"]);
    std::fs::write(files.join("f.zz"), "aaaa\n").unwrap();
    git(&files, &["add", "."]);
    git(&files, &["commit", "-qm", "own"]);
    std::fs::rename(files.join(".git"), template.join("dotgit")).unwrap();
    git(&project, &["add", "box"]);
    let file = ["-c", "protocol.file.allow=always"];
    let add = [
        "submodule",
        "--quiet",
        "add",
        library.to_str().unwrap(),
        "lib",
    ];
    git(&project, &[&file[..], &add[..]].concat());
    git(&project, &["commit", "-qam", "submodule"]);
    project
}

fn cell(fixture: &Fixture, task: &mut Task, code: &str) -> String {
    let code = format!(
        "import os\n\
         from pathlib import Path\n\
         def copy(source, to):\n    \
             for path in Path(source).rglob('*'):\n        \
                 if path.is_file():\n            \
                     made = Path(to) / path.relative_to(source)\n            \
                     made.parent.mkdir(parents=True, exist_ok=True)\n            \
                     made.write_bytes(path.read_bytes())\n\
         def attempt(act):\n    \
             try:\n        \
                 act()\n        \
                 return 'written'\n    \
             except OSError as error:\n        \
                 return type(error).__name__\n\
         {code}"
    );
    fixture.cell(task, &code).trim_matches('\'').to_owned()
}

/// A snapshot follows each cell, and a checkpoint each turn: neither runs what the cell wrote,
/// wherever the session works.
#[test]
fn a_cell_has_the_host_run_nothing_through_a_repository_beneath_its_folder() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let shared = with_submodule(&fixture, "shared");
    let alone = with_submodule(&fixture, "alone");
    let (harness, auto) = (&fixture.harness, PermissionMode::Auto);
    let worktree = harness.create_task(&shared, "in-worktree", "HEAD").unwrap();
    let copy = harness
        .create_task_in_copy(&shared, "in-copy", auto, Identity::default(), None, vec![])
        .unwrap();
    let in_place = fixture.task(&alone, "in-place", auto);
    for mut task in [worktree, copy, in_place] {
        let id = task.id.clone();
        let marker = fixture.root.join(format!("ran-{id}"));
        let ran = |what: &str| assert!(!marker.exists(), "{id}: {what} ran on the host");
        // Out of the cell's own reach: only the host could leave it.
        let itself = format!("attempt(lambda: open({marker:?}, 'w').close())");
        assert_ne!(cell(&fixture, &mut task, &itself), "written", "{id}");

        assert_eq!(cell(&fixture, &mut task, OWN), "made", "{id}");
        let own = plant("box/own", "box/own/.git/config", &marker);
        assert_eq!(cell(&fixture, &mut task, &own), "written", "{id}");
        ran("a repository of the cell's own");

        if id == "in-place" {
            // The submodule's own settings, in the project's `.git`: closed on Linux without
            // namespaces.
            let settings = plant("lib", ".git/modules/lib/config", &marker);
            cell(&fixture, &mut task, &settings);
            ran("the settings of the submodule");
            // Its `.git` file, sent to a copy of that repository.
            let sent = "copy('.git/modules/lib', 'box/lib.git')\n\
                attempt(lambda: Path('lib/.git').write_text('gitdir: ../box/lib.git\\n'))";
            assert_eq!(cell(&fixture, &mut task, sent), "written");
            let settings = plant("lib", "box/lib.git/config", &marker);
            assert_eq!(cell(&fixture, &mut task, &settings), "written");
            ran("the repository its `.git` names");
        }
        task.worktree.checkpoint("turn", &task.scratch).unwrap();
        ran("a checkpoint");
        fixture.harness.close_task(task).unwrap();
        ran("the end of the session");
    }
}
