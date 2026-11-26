//! Files joined to a consigne. They land in the task's worktree, the one place
//! both the kernel and the engine can read, in a folder that ignores itself:
//! the checkpoints (`git add -A`) and the merge leave them out, and the user's
//! repository is not touched.
use base64::Engine as _;
use codeharness_core::engine::ModelChoice;
use codeharness_core::harness::{write_attachment, write_attachment_new};
use codeharness_core::permissions::PermissionMode;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const DIR: &str = ".codeharness-attachments";
static BATCHES: AtomicU64 = AtomicU64::new(0);
const MAX_FILES: usize = 20;
/// Decoded bytes of one consigne.
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_NAME_CHARS: usize = 120;
const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub use codeharness_rpc::session::AttachmentInput;

#[derive(Debug, PartialEq, Eq)]
pub struct Attachment {
    name: String,
    bytes: Vec<u8>,
}

/// Digests of the caller's key and complete request, never the key itself.
#[derive(Debug, Clone)]
pub(crate) struct RequestIdentity {
    pub key_digest: String,
    pub request_digest: String,
}

/// One turn as it waits for its task's thread, the only one that knows the worktree.
#[derive(Debug)]
pub struct Turn {
    pub runtime: Option<codeharness_core::harness::RuntimeOptions>,
    pub review: Option<Box<codeharness_core::harness::ReviewConfig>>,
    pub request_review: bool,
    pub consigne: String,
    pub attachments: Vec<Attachment>,
    /// The choice of the composer, when it has one.
    pub model: Option<ModelChoice>,
    /// Applied before the turn; a new task takes its own at creation.
    pub permission_mode: Option<PermissionMode>,
}

impl Turn {
    pub(crate) fn persist_attachments(
        &self,
        root: &Path,
        id: &str,
    ) -> Result<serde_json::Value, String> {
        let mut refs = Vec::new();
        for (index, attachment) in self.attachments.iter().enumerate() {
            let path = format!("queued-turns/{id}/{index}");
            write_attachment(root, &path, &attachment.bytes).map_err(|e| e.to_string())?;
            let file = std::fs::File::open(root.join(&path)).map_err(|e| e.to_string())?;
            codeharness_platform::restrict_file(&root.join(&path)).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            refs.push(serde_json::json!({
                "name": attachment.name,
                "path": path,
                "size": attachment.bytes.len(),
                "sha256": format!("{:x}", Sha256::digest(&attachment.bytes)),
            }));
        }
        // The journal may refer to these names as soon as admission commits.
        // Flush each newly created directory entry before committing that reference.
        #[cfg(unix)]
        if !self.attachments.is_empty() {
            for dir in [
                root.join("queued-turns").join(id),
                root.join("queued-turns"),
                root.to_path_buf(),
            ] {
                std::fs::File::open(dir)
                    .and_then(|directory| directory.sync_all())
                    .map_err(|e| e.to_string())?;
            }
            for dir in root.ancestors().skip(1).take(2) {
                std::fs::File::open(dir)
                    .and_then(|directory| directory.sync_all())
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(serde_json::json!(refs))
    }

    pub(crate) fn recover_attachments(
        root: &Path,
        refs: &serde_json::Value,
    ) -> Result<Vec<Attachment>, String> {
        let refs = refs
            .as_array()
            .ok_or("références des pièces jointes illisibles")?;
        let mut attachments = Vec::new();
        let mut total = 0;
        if refs.len() > MAX_FILES {
            return Err("trop de pièces jointes en attente".into());
        }
        for reference in refs {
            let path = reference["path"]
                .as_str()
                .ok_or("pièce jointe sans référence")?;
            let name = reference["name"].as_str().ok_or("pièce jointe sans nom")?;
            let (bytes, cut) =
                codeharness_core::harness::read_beneath(root, path, MAX_BYTES as u64)
                    .map_err(|e| format!("pièce jointe en attente {path} : {e}"))?;
            total += bytes.len();
            if cut || total > MAX_BYTES {
                return Err("pièces jointes en attente trop grandes".into());
            }
            // Old admissions predate integrity metadata and remain readable.
            // A partially written or malformed new record must never bypass it.
            match (reference.get("size"), reference.get("sha256")) {
                (None, None) => {}
                (Some(size), Some(hash)) => {
                    let valid_size = size.as_u64() == Some(bytes.len() as u64);
                    let valid_hash =
                        hash.as_str() == Some(format!("{:x}", Sha256::digest(&bytes)).as_str());
                    if !valid_size || !valid_hash {
                        return Err(format!("pièce jointe en attente altérée : {path}"));
                    }
                }
                _ => return Err(format!("vérification de pièce jointe incomplète : {path}")),
            }
            attachments.push(Attachment {
                name: safe_name(name),
                bytes,
            });
        }
        Ok(attachments)
    }

    /// A turn the goal loop starts: its consigne is the continuation, nothing else.
    pub(crate) fn goal(consigne: String) -> Self {
        Self {
            consigne,
            ..Self::mail()
        }
    }

    pub(crate) fn mail() -> Self {
        Self {
            runtime: None,
            review: None,
            request_review: false,
            consigne: String::new(),
            attachments: Vec::new(),
            model: None,
            permission_mode: None,
        }
    }

    pub fn with_review(
        mut self,
        config: Option<codeharness_core::harness::ReviewConfig>,
        requested: bool,
    ) -> Result<Self, String> {
        if let Some(config) = &config {
            config.validate().map_err(|e| e.to_string())?;
        }
        self.review = config.map(Box::new);
        self.request_review = requested;
        Ok(self)
    }
    pub fn with_runtime(
        mut self,
        runtime: Option<codeharness_core::harness::RuntimeOptions>,
    ) -> Self {
        self.runtime = runtime;
        self
    }
    /// Writes the files and returns the text sent to the engine.
    pub fn into_prompt(self, worktree: &Path) -> Result<String, String> {
        if self.attachments.is_empty() {
            return Ok(self.consigne);
        }
        let paths = store(worktree, &self.attachments)
            .map_err(|e| format!("pièces jointes non écrites : {e}"))?;
        // Read by the model: in English.
        let list = paths
            .iter()
            .map(|path| format!("- {path}"))
            .collect::<Vec<_>>()
            .join("\n");
        let consigne = self.consigne.trim_end();
        Ok(if consigne.is_empty() {
            format!("Look at the files attached by the user, in the task folder:\n{list}")
        } else {
            format!("{consigne}\n\nFiles attached by the user, in the task folder:\n{list}")
        })
    }
}

pub fn decode(inputs: Vec<AttachmentInput>) -> Result<Vec<Attachment>, String> {
    if inputs.len() > MAX_FILES {
        return Err(format!("{MAX_FILES} pièces jointes au plus par message"));
    }
    let mut total = 0;
    let mut attachments = Vec::with_capacity(inputs.len());
    for input in inputs {
        let bytes = data_url_bytes(&input.content)
            .ok_or_else(|| format!("pièce jointe illisible : {}", input.name))?;
        total += bytes.len();
        if total > MAX_BYTES {
            return Err(format!(
                "les pièces jointes dépassent {} Mio",
                MAX_BYTES / (1024 * 1024)
            ));
        }
        attachments.push(Attachment {
            name: safe_name(&input.name),
            bytes,
        });
    }
    Ok(attachments)
}

fn data_url_bytes(url: &str) -> Option<Vec<u8>> {
    // What a `FileReader` may give for an empty file.
    if url == "data:" {
        return Some(Vec::new());
    }
    let (head, payload) = url.strip_prefix("data:")?.split_once(',')?;
    if !head.ends_with(";base64") {
        return None;
    }
    base64::engine::general_purpose::STANDARD
        .decode(payload)
        .ok()
}

/// One path segment, valid on macOS and Windows, whatever the window sent.
fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = last
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"|?*~".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let clean = clean.trim_matches([' ', '.']);
    let mut chars = clean.chars();
    let tail = chars
        .by_ref()
        .rev()
        .take(MAX_NAME_CHARS)
        .collect::<Vec<_>>();
    let clean: String = tail.into_iter().rev().collect();
    let stem = clean.split('.').next().unwrap_or_default();
    if clean.is_empty() {
        "fichier".into()
    } else if RESERVED.iter().any(|r| stem.eq_ignore_ascii_case(r)) {
        format!("_{clean}")
    } else {
        clean
    }
}

/// Relative paths of the written files, with `/` on every platform. The agent
/// can write in this folder and the host is not sandboxed: every write walks
/// the path without following a link, even one swapped in meanwhile.
fn store(worktree: &Path, attachments: &[Attachment]) -> io::Result<Vec<String>> {
    write_attachment(worktree, &format!("{DIR}/.gitignore"), b"*\n")?;
    let start = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    // A folder of its own for each message; two tasks may share the task folder.
    let batch = format!("{start}-{}", BATCHES.fetch_add(1, Ordering::Relaxed));
    let mut taken = HashSet::new();
    let mut paths = Vec::with_capacity(attachments.len());
    for attachment in attachments {
        let mut saved = None;
        for _ in 0..1024 {
            let name = free_name(&mut taken, &attachment.name);
            let path = format!("{DIR}/{batch}/{name}");
            match write_attachment_new(worktree, &path, &attachment.bytes) {
                Ok(()) => {
                    saved = Some(path);
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        paths.push(saved.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "trop de noms de pièces jointes déjà occupés",
            )
        })?);
    }
    Ok(paths)
}

/// Two attachments may share a name, up to the case on Windows: the next one
/// becomes `2-name`, `3-name`…
fn free_name(taken: &mut HashSet<String>, name: &str) -> String {
    let mut candidate = name.to_string();
    let mut index = 1;
    while !taken.insert(candidate.to_lowercase()) {
        index += 1;
        candidate = format!("{index}-{name}");
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn input(name: &str, content: &str) -> AttachmentInput {
        AttachmentInput {
            name: name.into(),
            content: content.into(),
        }
    }

    fn turn(consigne: &str, inputs: Vec<AttachmentInput>) -> Turn {
        Turn {
            runtime: None,
            review: None,
            request_review: false,
            model: None,
            permission_mode: None,
            consigne: consigne.into(),
            attachments: decode(inputs).unwrap(),
        }
    }

    #[test]
    fn a_file_name_stays_one_safe_segment() {
        assert_eq!(safe_name("note.txt"), "note.txt");
        assert_eq!(safe_name("../../secret.txt"), "secret.txt");
        assert_eq!(safe_name("..\\..\\secret.txt"), "secret.txt");
        assert_eq!(safe_name("a:b?.txt"), "a_b_.txt");
        assert_eq!(safe_name(".."), "fichier");
        assert_eq!(safe_name(""), "fichier");
        assert_eq!(safe_name("CON.txt"), "_CON.txt");
        assert_eq!(safe_name(&format!("{}.png", "x".repeat(300))).len(), 120);
        assert!(safe_name(&format!("{}.png", "x".repeat(300))).ends_with(".png"));
    }

    #[test]
    fn only_base64_data_urls_are_read() {
        assert_eq!(
            data_url_bytes("data:text/plain;base64,aGk="),
            Some(b"hi".to_vec())
        );
        assert_eq!(data_url_bytes("data:"), Some(Vec::new()));
        assert_eq!(data_url_bytes("data:text/plain,hi"), None);
        assert_eq!(data_url_bytes("data:text/plain;base64,@@"), None);
        assert_eq!(data_url_bytes("file:///etc/passwd"), None);
    }

    #[test]
    fn too_many_files_are_refused() {
        let inputs = (0..=MAX_FILES).map(|_| input("a", "data:")).collect();
        assert!(decode(inputs).is_err());
    }

    #[test]
    fn a_turn_without_files_keeps_its_consigne() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            turn("Bonjour", vec![]).into_prompt(dir.path()).unwrap(),
            "Bonjour"
        );
        assert!(!dir.path().join(DIR).exists());
    }

    #[test]
    fn the_prompt_lists_files_written_in_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let prompt = turn(
            "Regarde",
            vec![
                input("a.txt", "data:text/plain;base64,aGk="),
                input("a.txt", "data:text/plain;base64,eW8="),
            ],
        )
        .into_prompt(dir.path())
        .unwrap();
        let paths: Vec<&str> = prompt
            .lines()
            .filter_map(|l| l.strip_prefix("- "))
            .collect();
        assert!(prompt.starts_with("Regarde\n\n"));
        assert_eq!(paths.len(), 2);
        assert!(paths[1].ends_with("/2-a.txt"));
        assert_eq!(fs::read(dir.path().join(paths[0])).unwrap(), b"hi");
        assert_eq!(fs::read(dir.path().join(paths[1])).unwrap(), b"yo");
    }

    #[test]
    fn unicode_aliases_cannot_overwrite_another_attachment() {
        let dir = tempfile::tempdir().unwrap();
        let prompt = turn(
            "test",
            vec![
                input("caſ.txt", "data:text/plain;base64,b25l"),
                input("cas.txt", "data:text/plain;base64,dHdv"),
                input("é.txt", "data:text/plain;base64,dGhyZWU="),
                input("e\u{301}.txt", "data:text/plain;base64,Zm91cg=="),
            ],
        )
        .into_prompt(dir.path())
        .unwrap();
        let paths: Vec<_> = prompt
            .lines()
            .filter_map(|line| line.strip_prefix("- "))
            .collect();
        assert_eq!(paths.len(), 4);
        for (path, expected) in paths.iter().zip(["one", "two", "three", "four"]) {
            assert_eq!(
                fs::read_to_string(dir.path().join(path)).unwrap(),
                expected,
                "{path}"
            );
        }
        assert_eq!(paths.iter().collect::<HashSet<_>>().len(), 4);
    }

    #[test]
    fn staged_attachments_detect_corruption_and_keep_legacy_records_readable() {
        let dir = tempfile::tempdir().unwrap();
        let staged = turn("x", vec![input("a.txt", "data:text/plain;base64,aGk=")]);
        let refs = staged.persist_attachments(dir.path(), "admission").unwrap();
        assert_eq!(
            Turn::recover_attachments(dir.path(), &refs).unwrap(),
            staged.attachments
        );

        let path = dir.path().join("queued-turns/admission/0");
        fs::write(&path, b"no").unwrap();
        assert!(Turn::recover_attachments(dir.path(), &refs)
            .unwrap_err()
            .contains("altérée"));
        fs::write(&path, b"h").unwrap();
        assert!(Turn::recover_attachments(dir.path(), &refs)
            .unwrap_err()
            .contains("altérée"));
        fs::write(&path, b"hi").unwrap();

        let mut incomplete = refs.clone();
        incomplete[0].as_object_mut().unwrap().remove("sha256");
        assert!(Turn::recover_attachments(dir.path(), &incomplete)
            .unwrap_err()
            .contains("incomplète"));
        incomplete[0]["sha256"] = serde_json::json!(null);
        assert!(Turn::recover_attachments(dir.path(), &incomplete).is_err());
        let mut legacy = refs;
        legacy[0].as_object_mut().unwrap().remove("size");
        legacy[0].as_object_mut().unwrap().remove("sha256");
        assert_eq!(
            Turn::recover_attachments(dir.path(), &legacy).unwrap(),
            staged.attachments
        );
    }

    #[test]
    fn names_that_collide_with_a_fallback_are_all_written() {
        let dir = tempfile::tempdir().unwrap();
        let prompt = turn(
            "x",
            vec![
                input("2-a.txt", "data:"),
                input("a.txt", "data:"),
                input("a.txt", "data:"),
            ],
        )
        .into_prompt(dir.path())
        .unwrap();
        let paths: Vec<&str> = prompt
            .lines()
            .filter_map(|l| l.strip_prefix("- "))
            .collect();
        assert_eq!(paths.len(), 3);
        assert!(paths[2].ends_with("/3-a.txt"), "{paths:?}");
    }

    #[test]
    fn a_turn_may_hold_only_files() {
        let dir = tempfile::tempdir().unwrap();
        let prompt = turn("  ", vec![input("a.txt", "data:")])
            .into_prompt(dir.path())
            .unwrap();
        assert!(prompt.starts_with("Look at the files"));
    }

    #[test]
    fn git_does_not_see_the_attachments() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        turn("x", vec![input("a.txt", "data:text/plain;base64,aGk=")])
            .into_prompt(dir.path())
            .unwrap();
        assert!(git(&["add", "-A", "--", "."]).status.success());
        assert!(git(&["status", "--porcelain"]).stdout.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_left_by_the_agent_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join(DIR)).unwrap();
        assert!(turn("x", vec![input("a.txt", "data:")])
            .into_prompt(dir.path())
            .is_err());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }
}
