//! Git reads only fixed object IDs through the sealed settings. No fetch,
//! smudge, text conversion, external diff, submodule or hook is necessary.
use super::*;
use crate::changes::{observation::Observation, settings::Settings};
use std::collections::BTreeMap;

const LIST: usize = 3 << 20;
const LARGE: usize = 16 << 20;
const TOTAL: usize = 64 << 20;
pub(super) const ENTRIES: usize = 2_000;
pub(super) const DEPTH: usize = 64;

pub(super) struct Git {
    settings: Settings,
    origin: PathBuf,
    stop: Arc<AtomicBool>,
}

pub(super) struct Tree {
    pub(super) files: BTreeMap<String, Blob>,
    pub(super) dirs: HashSet<String>,
    pub(super) bytes: usize,
    pub(super) digest: String,
}

pub(super) struct Blob {
    oid: String,
    pub(super) size: usize,
    pub(super) executable: bool,
    pub(super) digest: String,
}

fn oid(id: &str) -> bool {
    id.len() == 40
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn config_safe(line: &[u8]) -> bool {
    let end = line.iter().position(|b| *b == b'\n').unwrap_or(line.len());
    let key = &line[..end];
    let value = line.get(end + 1..).unwrap_or_default();
    match key {
        b"core.repositoryformatversion" => value == b"0",
        b"core.bare" | b"core.autocrlf" | b"core.sparsecheckout" | b"index.sparse" => {
            value.eq_ignore_ascii_case(b"false")
        }
        b"core.filemode" => value.eq_ignore_ascii_case(b"true"),
        b"core.ignorecase" | b"core.precomposeunicode" | b"core.logallrefupdates" => true,
        _ => {
            ![
                b"include".as_slice(),
                b"extensions.",
                b"core.",
                b"filter.",
                b"submodule.",
                b"lfs.",
                b"index.",
                b"worktree.",
                b"sparse.",
            ]
            .iter()
            .any(|prefix| key.starts_with(prefix))
                && !key.ends_with(b".promisor")
                && !key.ends_with(b".partialclonefilter")
        }
    }
}

impl Git {
    pub(super) fn open(origin: &Path, stop: Arc<AtomicBool>) -> Checked<Self> {
        Ok(Self {
            settings: Settings::managed(&origin.join(".git")).map_err(|_| UNAVAILABLE)?,
            origin: origin.to_owned(),
            stop,
        })
    }

    fn command(&self, root: &Path, admin: &Path) -> Command {
        let mut git = self.settings.git(root);
        git.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_DIR", admin)
            .env("GIT_WORK_TREE", root)
            .args([
                "-c",
                "core.attributesFile=/dev/null",
                "-c",
                "core.autocrlf=false",
            ]);
        git
    }

    fn project(&self, args: &[&str]) -> Command {
        let mut git = self.command(&self.origin, &self.origin.join(".git"));
        git.args(args);
        git
    }

    fn run(&self, git: Command, max: usize, failure: &'static str) -> Checked<Vec<u8>> {
        if self.stop.load(Ordering::Acquire) {
            return Err(BUSY);
        }
        let output = Observation::managed(git, &self.stop, max).map_err(|error| {
            if error.kind() == std::io::ErrorKind::InvalidData {
                LARGE_TREE
            } else {
                UNAVAILABLE
            }
        })?;
        output
            .status
            .success()
            .then_some(output.stdout)
            .ok_or(failure)
    }

    pub(super) fn check_config(&self, config: &[u8]) -> Checked<()> {
        let mut git = self.project(&["config", "--no-includes", "--file", "-", "-z", "--list"]);
        git.stdin(self.settings.input(config).map_err(|_| UNAVAILABLE)?);
        let lines = self.run(git, 256 << 10, TRANSFORMS)?;
        if !lines.split(|b| *b == 0).all(config_safe) {
            return Err(TRANSFORMS);
        }
        Ok(())
    }

    pub(super) fn head(&self) -> Checked<String> {
        let git = self.project(&["rev-parse", "--verify", "HEAD^{commit}"]);
        let bytes = self.run(git, 128, "noCommit")?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| UNVERIFIED)?
            .trim_end();
        oid(text).then(|| text.to_owned()).ok_or(UNVERIFIED)
    }

    pub(super) fn tree(&self, base: &str) -> Checked<Tree> {
        if !oid(base) {
            return Err(UNVERIFIED);
        }
        let git = self.project(&["ls-tree", "--full-tree", "-r", "-t", "-l", "-z", base]);
        let raw = self.run(git, LIST, UNAVAILABLE)?;
        let mut tree = Tree {
            files: BTreeMap::new(),
            dirs: HashSet::new(),
            bytes: 0,
            digest: digest(&raw),
        };
        let mut names = HashSet::new();
        for row in records(&raw)? {
            if names.len() == ENTRIES {
                return Err(LARGE_TREE);
            }
            let (meta, path) = row.split_once('\t').ok_or(SPECIAL)?;
            if path.len() > 1024 || path.split('/').count() > DEPTH {
                return Err(LARGE_TREE);
            }
            if path.chars().any(|c| c.is_control() || c == '\\')
                || !names.insert(path.to_lowercase())
            {
                return Err(SPECIAL);
            }
            for part in path.split('/') {
                if part.eq_ignore_ascii_case(".gitattributes")
                    || part.eq_ignore_ascii_case(".gitmodules")
                {
                    return Err(TRANSFORMS);
                }
                if matches!(part, "" | "." | "..")
                    || part.eq_ignore_ascii_case(".git")
                    || part.ends_with([' ', '.'])
                    || part.eq_ignore_ascii_case("git~1")
                {
                    return Err(SPECIAL);
                }
            }
            let mut fields = meta.split_ascii_whitespace();
            let (Some(mode), Some(kind), Some(id), Some(size), None) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
            ) else {
                return Err(SPECIAL);
            };
            if !oid(id) {
                return Err(UNVERIFIED);
            }
            if (mode, kind) == ("040000", "tree") {
                tree.dirs.insert(path.to_owned());
                continue;
            }
            if kind != "blob" || !matches!(mode, "100644" | "100755") {
                return Err(SPECIAL);
            }
            let size: usize = size.parse().map_err(|_| UNAVAILABLE)?;
            if size > LARGE || size > TOTAL - tree.bytes {
                return Err(LARGE_TREE);
            }
            tree.bytes += size;
            tree.files.insert(
                path.to_owned(),
                Blob {
                    oid: id.to_owned(),
                    size,
                    executable: mode == "100755",
                    digest: String::new(),
                },
            );
        }
        Ok(tree)
    }

    /// Check the raw content of every local blob, not just its name, size,
    /// or the clean state reported by a possibly cached Git index.
    pub(super) fn load(&self, tree: &mut Tree) -> Checked<()> {
        self.load_into(tree, |_, _, _| Ok(()))
    }

    pub(super) fn load_into(
        &self,
        tree: &mut Tree,
        mut write: impl FnMut(&str, &Blob, &[u8]) -> Checked<()>,
    ) -> Checked<()> {
        let mut input = Vec::new();
        for blob in tree.files.values() {
            writeln!(input, "{}", blob.oid).map_err(|_| UNAVAILABLE)?;
        }
        let mut git = self.project(&["cat-file", "--batch"]);
        git.stdin(self.settings.input(&input).map_err(|_| UNAVAILABLE)?);
        let output = self.run(git, tree.bytes + 80 * tree.files.len(), UNAVAILABLE)?;
        let mut remaining = output.as_slice();
        let mut image = Sha256::new();
        image.update(&tree.digest);
        for (path, blob) in &mut tree.files {
            let header = format!("{} blob {}\n", blob.oid, blob.size);
            remaining = remaining
                .strip_prefix(header.as_bytes())
                .ok_or(UNAVAILABLE)?;
            let bytes = remaining.get(..blob.size).ok_or(UNAVAILABLE)?;
            blob.digest = digest(bytes);
            image.update(&blob.digest);
            write(path, blob, bytes)?;
            remaining = remaining[blob.size..]
                .strip_prefix(b"\n")
                .ok_or(UNAVAILABLE)?;
        }
        if !remaining.is_empty() {
            return Err(UNVERIFIED);
        }
        tree.digest = format!("{:x}", image.finalize());
        Ok(())
    }

    pub(super) fn pinned(&self, name: &str, base: &str) -> Checked<()> {
        let cmd = self.project(&["rev-parse", "--verify", &format!("refs/{name}^{{commit}}")]);
        if self.run(cmd, 128, UNAVAILABLE)? != format!("{base}\n").as_bytes() {
            return Err(CHANGED);
        }
        Ok(())
    }

    pub(super) fn add(&self, folder: &Path, base: &str) -> Checked<()> {
        let mut git = self.project(&["worktree", "add", "--detach", "--quiet", "--no-checkout"]);
        git.arg(folder).arg(base);
        self.run(git, 1024, UNAVAILABLE)?;
        self.settings.adopt(folder).map_err(|_| UNAVAILABLE)
    }

    pub(super) fn write(&self, folder: &Path, admin: &Path, base: &str) -> Checked<()> {
        // No post-checkout hook, no Git conversion. The same sealed
        // settings cover both building the index and writing the files.
        let mut read = self.command(folder, admin);
        read.args(["read-tree", base]);
        self.run(read, 1024, UNAVAILABLE)?;
        let mut write = self.command(folder, admin);
        write.args(["checkout-index", "--all"]);
        self.run(write, 1024, UNAVAILABLE)?;
        Ok(())
    }

    pub(super) fn check_index(&self, folder: &Path, admin: &Path, tree: &Tree) -> Checked<()> {
        let mut git = self.command(folder, admin);
        git.args(["ls-files", "-v", "--stage", "-z"]);
        let raw = self.run(git, LIST, INDEX)?;
        let mut expected = tree.files.iter();
        for row in records(&raw)? {
            let (path, blob) = expected.next().ok_or(INDEX)?;
            let mode = if blob.executable { "100755" } else { "100644" };
            if row != format!("H {mode} {} 0\t{path}", blob.oid) {
                return Err(INDEX);
            }
        }
        expected.next().is_none().then_some(()).ok_or(INDEX)
    }
}

fn records(raw: &[u8]) -> Checked<impl Iterator<Item = &str>> {
    if !raw.is_empty() && raw.last() != Some(&0) {
        return Err(UNVERIFIED);
    }
    Ok(std::str::from_utf8(raw)
        .map_err(|_| SPECIAL)?
        .split_terminator('\0'))
}
