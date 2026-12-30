//! Files joined to a consigne. They land in the task's worktree, the one place
//! both the kernel and the engine can read, in a folder that ignores itself:
//! the checkpoints (`git add -A`) and the merge leave them out, and the user's
//! repository is not touched.
use base64::Engine as _;
use orcharness_kernel_core::engine::ModelChoice;
use orcharness_kernel_core::harness::{write_attachment, write_attachment_new, EditorAttachment};
use orcharness_kernel_core::output_schema::{OutputSchema, MAX_OUTPUT_SCHEMA_BYTES};
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_core::sound::Sound;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) mod returned;

const DIR: &str = ".orcharness-attachments";
static BATCHES: AtomicU64 = AtomicU64::new(0);
const MAX_FILES: usize = 20;
/// Decoded bytes of one consigne.
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_NAME_CHARS: usize = 120;
const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

use orcharness_kernel_core::image::{ToolImage, MAX_IMAGES_PER_TURN};
pub use orcharness_rpc::session::{AttachmentInput, ImageInput};

#[derive(Debug, PartialEq, Eq)]
/// A decoded file to be written in the task folder before the message is sent.
pub struct Attachment {
    name: String,
    bytes: Vec<u8>,
}

/// Digests of the caller's key and complete request, never the key itself.
#[derive(Debug, Clone)]
pub(crate) struct RequestIdentity {
    pub key_digest: String,
    pub request_digest: String,
    /// The last turn the client saw: the message is refused if there is another one now.
    pub expected_turn: Option<u32>,
    /// What the operator decides with it, journaled on its admission
    /// (`orcharness_kernel_core::harness::DecisionSubject`); `None`: a message.
    pub decision: Option<serde_json::Value>,
}

/// One turn as it waits for its task's thread, the only one that knows the worktree.
#[derive(Debug)]
pub struct Turn {
    /// Runtime options requested for this admitted turn.
    pub runtime: Option<orcharness_kernel_core::harness::RuntimeOptions>,
    /// Validated review configuration to apply to the task, when supplied.
    pub review: Option<Box<orcharness_kernel_core::harness::ReviewConfig>>,
    /// Whether to run a review in response to this turn.
    pub request_review: bool,
    /// Optional output schema supplied for the engine's final response.
    pub output_schema: Option<Box<OutputSchema>>,
    /// Enforced only for this message, including its continuations.
    pub limits: orcharness_rpc::session::TurnLimitFields,
    /// Instruction the user sent before attachment paths are added.
    pub consigne: String,
    /// Files to stage in the worktree before prompting.
    pub attachments: Vec<Attachment>,
    /// Shown to the model with the consigne ([`Engine::attach_images`]), checked here once.
    ///
    /// [`Engine::attach_images`]: orcharness_kernel_core::engine::Engine::attach_images
    pub images: Vec<ToolImage>,
    /// The choice of the composer, when it has one.
    pub model: Option<ModelChoice>,
    /// Applied before the turn; a new task takes its own at creation.
    pub permission_mode: Option<PermissionMode>,
    /// Nobody answers its cards (`orcli -p`): a session it opens gets the registry's
    /// defaults, not an app's ([`Flags::unattended`]).
    ///
    /// [`Flags::unattended`]: orcharness_kernel_core::flags::Flags::unattended
    pub unattended: bool,
    /// The client says someone answers this turn's cards (the app, orcli's interface).
    /// Absent, as from `orcli -p` and older clients, nobody is assumed to: a Docker command
    /// then keeps its card whatever the engine's classifier judged (`Task::set_attended`).
    pub attended: bool,
}

impl Turn {
    pub(crate) fn persist_inputs(
        &self,
        root: &Path,
        id: &str,
    ) -> Result<(serde_json::Value, Option<String>), String> {
        let mut refs = Vec::new();
        // Images are written beside the files, and come back as images (`image`).
        let files = self
            .attachments
            .iter()
            .enumerate()
            .map(|(index, attachment)| {
                (
                    index.to_string(),
                    attachment.name.as_str(),
                    &attachment.bytes[..],
                    false,
                )
            });
        let images = self.images.iter().enumerate().map(|(index, image)| {
            (
                format!("image-{index}"),
                image.label.as_str(),
                &image.data[..],
                true,
            )
        });
        for (file, name, bytes, image) in files.chain(images) {
            let path = format!("queued-turns/{id}/{file}");
            write_attachment(root, &path, bytes).map_err(|e| e.to_string())?;
            orcharness_kernel_platform::restrict_file(&root.join(&path))
                .map_err(|e| e.to_string())?;
            orcharness_kernel_platform::sync_file(&root.join(&path)).map_err(|e| e.to_string())?;
            let mut reference = serde_json::json!({
                "name": name,
                "path": path,
                "size": bytes.len(),
                "sha256": format!("{:x}", Sha256::digest(bytes)),
            });
            if image {
                reference["image"] = serde_json::json!(true);
            }
            refs.push(reference);
        }
        // Keep the original schema outside the redacted journal. Masking a string in an
        // enum or description after admission must never change the request on replay.
        let schema_digest = if let Some(schema) = &self.output_schema {
            let bytes = schema.document().to_string();
            let path = format!("queued-turns/{id}/output-schema.json");
            write_attachment(root, &path, bytes.as_bytes()).map_err(|e| e.to_string())?;
            orcharness_kernel_platform::restrict_file(&root.join(&path))
                .map_err(|e| e.to_string())?;
            orcharness_kernel_platform::sync_file(&root.join(&path)).map_err(|e| e.to_string())?;
            Some(format!("{:x}", Sha256::digest(bytes.as_bytes())))
        } else {
            None
        };
        // The journal may refer to these names as soon as admission commits.
        // Flush each newly created directory entry before committing that reference.
        #[cfg(unix)]
        if self.has_staged_inputs() {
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
        Ok((serde_json::json!(refs), schema_digest))
    }

    /// Whether a keyed admission writes any inputs outside the journal.
    pub(crate) fn has_staged_inputs(&self) -> bool {
        !self.attachments.is_empty() || !self.images.is_empty() || self.output_schema.is_some()
    }

    pub(crate) fn recover_output_schema(
        root: &Path,
        id: &str,
        digest: &str,
    ) -> Result<OutputSchema, String> {
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid outputSchema admission id".into());
        }
        let (bytes, cut) = orcharness_kernel_core::harness::read_beneath(
            root,
            &format!("queued-turns/{id}/output-schema.json"),
            MAX_OUTPUT_SCHEMA_BYTES as u64,
        )
        .map_err(|_| "pending outputSchema is unreadable")?;
        if cut || digest != format!("{:x}", Sha256::digest(&bytes)) {
            return Err("pending outputSchema was altered".into());
        }
        let document =
            serde_json::from_slice(&bytes).map_err(|_| "pending outputSchema is invalid JSON")?;
        OutputSchema::parse(document)
    }

    pub(crate) fn check_output_schema(
        &self,
        engine: &str,
        mode: PermissionMode,
        goal_enabled: bool,
    ) -> Result<(), String> {
        if self.output_schema.is_none() {
            return Ok(());
        }
        if engine != "codex" {
            return Err("outputSchema requires the Codex engine".into());
        }
        if mode == PermissionMode::Plan {
            return Err("outputSchema is unavailable in Plan mode".into());
        }
        if goal_enabled
            && orcharness_kernel_core::harness::GoalMessage::parse(&self.consigne).is_some()
        {
            return Err("outputSchema is unavailable for /goal commands".into());
        }
        Ok(())
    }

    /// The files and the images of a keyed admission, as [`Self::persist_attachments`]
    /// wrote them.
    pub(crate) fn recover_attachments(
        root: &Path,
        refs: &serde_json::Value,
    ) -> Result<(Vec<Attachment>, Vec<ToolImage>), String> {
        let refs = refs.as_array().ok_or("attachment references unreadable")?;
        let mut attachments = Vec::new();
        let mut images = Vec::new();
        // The limits of admission, each part on its own (`decode`, `decode_images`).
        let image_refs = refs.iter().filter(|r| r["image"] == true).count();
        if refs.len() - image_refs > MAX_FILES || image_refs > MAX_IMAGES_PER_TURN {
            return Err("too many pending attachments".into());
        }
        let mut total = 0;
        for reference in refs {
            let path = reference["path"]
                .as_str()
                .ok_or("attachment without a reference")?;
            let name = reference["name"]
                .as_str()
                .ok_or("attachment without a name")?;
            let image = reference["image"] == true;
            let limit = if image {
                orcharness_kernel_core::image::MAX_USER_IMAGE_BYTES
            } else {
                MAX_BYTES
            };
            let (bytes, cut) =
                orcharness_kernel_core::harness::read_beneath(root, path, limit as u64)
                    .map_err(|e| format!("pending attachment {path}: {e}"))?;
            if !image {
                total += bytes.len();
            }
            if cut || total > MAX_BYTES {
                return Err("pending attachments too large".into());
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
                        return Err(format!("pending attachment altered: {path}"));
                    }
                }
                _ => return Err(format!("attachment check incomplete: {path}")),
            }
            if image {
                images.push(
                    ToolImage::joined(bytes, name)
                        .map_err(|e| format!("pending image unreadable: {e}"))?,
                );
                continue;
            }
            attachments.push(Attachment {
                name: safe_name(name),
                bytes,
            });
        }
        Ok((attachments, images))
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
            unattended: false,
            attended: false,
            output_schema: None,
            limits: Default::default(),
            consigne: String::new(),
            attachments: Vec::new(),
            images: Vec::new(),
            model: None,
            permission_mode: None,
        }
    }

    /// Validates a review configuration before associating it with the turn.
    pub fn with_review(
        mut self,
        config: Option<orcharness_kernel_core::harness::ReviewConfig>,
        requested: bool,
    ) -> Result<Self, String> {
        if let Some(config) = &config {
            config.validate().map_err(|e| e.to_string())?;
        }
        self.review = config.map(Box::new);
        self.request_review = requested;
        Ok(self)
    }
    /// Associates requested runtime settings with the queued turn.
    pub fn with_runtime(
        mut self,
        runtime: Option<orcharness_kernel_core::harness::RuntimeOptions>,
    ) -> Self {
        self.runtime = runtime;
        self
    }
    /// The joined files a model that listens takes as they are.
    pub(crate) fn sounds(&self) -> Vec<Sound> {
        let sound = |file: &Attachment| Sound::of(&file.name, &file.bytes);
        self.attachments.iter().filter_map(sound).collect()
    }

    /// Writes the files and returns the text sent to the engine.
    pub fn into_prompt(self, worktree: &Path) -> Result<String, String> {
        self.prepare_prompt(worktree).map(|(prompt, _)| prompt)
    }

    pub(crate) fn prepare_prompt(
        self,
        worktree: &Path,
    ) -> Result<(String, Vec<EditorAttachment>), String> {
        if self.attachments.is_empty() {
            return Ok((self.consigne, Vec::new()));
        }
        let paths = store(worktree, &self.attachments)
            .map_err(|e| format!("attachments not written: {e}"))?;
        // Read by the model: in English.
        let list = paths
            .iter()
            .map(|path| format!("- {path}"))
            .collect::<Vec<_>>()
            .join("\n");
        let consigne = self.consigne.trim_end();
        let prompt = if consigne.is_empty() {
            format!("Look at the files attached by the user, in the task folder:\n{list}")
        } else {
            format!("{consigne}\n\nFiles attached by the user, in the task folder:\n{list}")
        };
        let files = self
            .attachments
            .into_iter()
            .zip(paths)
            .map(|(file, path)| EditorAttachment {
                name: file.name,
                path,
                size: file.bytes.len() as u64,
                sha256: format!("{:x}", Sha256::digest(&file.bytes)),
            })
            .collect();
        Ok((prompt, files))
    }
}

/// The images of one message, checked once here ([`ToolImage::from_data_url`]): the
/// message is refused, in English, on the first one that does not pass.
pub fn decode_images(inputs: Vec<ImageInput>) -> Result<Vec<ToolImage>, String> {
    if inputs.len() > MAX_IMAGES_PER_TURN {
        return Err(format!("{MAX_IMAGES_PER_TURN} images at most per message"));
    }
    inputs
        .into_iter()
        .enumerate()
        .map(|(index, input)| {
            let label = input
                .name
                .as_deref()
                .map(safe_name)
                .unwrap_or_else(|| format!("image {}", index + 1));
            ToolImage::from_data_url(&input.content, &label)
                .map_err(|error| format!("images[{index}] refused: {error}"))
        })
        .collect()
}

/// Decodes a bounded batch of base64 data URLs and assigns safe file names.
pub fn decode(inputs: Vec<AttachmentInput>) -> Result<Vec<Attachment>, String> {
    if inputs.len() > MAX_FILES {
        return Err(format!("{MAX_FILES} attachments at most per message"));
    }
    let mut total = 0;
    let mut attachments = Vec::with_capacity(inputs.len());
    for (index, input) in inputs.into_iter().enumerate() {
        // Named by its place, never by what the client sent.
        let bytes = data_url_bytes(&input.content).ok_or_else(|| {
            format!("attachments[{index}].content: a base64 data: URL is expected")
        })?;
        total += bytes.len();
        if total > MAX_BYTES {
            return Err(format!(
                "the attachments are over {} MiB",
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
        "file".into()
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
                "too many attachment names already taken",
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
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    pub(super) fn input(name: &str, content: &str) -> AttachmentInput {
        AttachmentInput {
            name: name.into(),
            content: content.into(),
        }
    }

    pub(super) fn turn(consigne: &str, inputs: Vec<AttachmentInput>) -> Turn {
        Turn {
            runtime: None,
            review: None,
            request_review: false,
            unattended: false,
            attended: false,
            output_schema: None,
            limits: Default::default(),
            model: None,
            permission_mode: None,
            consigne: consigne.into(),
            attachments: decode(inputs).unwrap(),
            images: Vec::new(),
        }
    }

    #[test]
    fn a_file_name_stays_one_safe_segment() {
        assert_eq!(safe_name("note.txt"), "note.txt");
        assert_eq!(safe_name("../../secret.txt"), "secret.txt");
        assert_eq!(safe_name("..\\..\\secret.txt"), "secret.txt");
        assert_eq!(safe_name("a:b?.txt"), "a_b_.txt");
        assert_eq!(safe_name(".."), "file");
        assert_eq!(safe_name(""), "file");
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
        let (refs, _) = staged.persist_inputs(dir.path(), "admission").unwrap();
        assert_eq!(
            Turn::recover_attachments(dir.path(), &refs).unwrap().0,
            staged.attachments
        );

        let path = dir.path().join("queued-turns/admission/0");
        fs::write(&path, b"no").unwrap();
        assert!(Turn::recover_attachments(dir.path(), &refs)
            .unwrap_err()
            .contains("altered"));
        fs::write(&path, b"h").unwrap();
        assert!(Turn::recover_attachments(dir.path(), &refs)
            .unwrap_err()
            .contains("altered"));
        fs::write(&path, b"hi").unwrap();

        let mut incomplete = refs.clone();
        incomplete[0].as_object_mut().unwrap().remove("sha256");
        assert!(Turn::recover_attachments(dir.path(), &incomplete)
            .unwrap_err()
            .contains("incomplete"));
        incomplete[0]["sha256"] = serde_json::json!(null);
        assert!(Turn::recover_attachments(dir.path(), &incomplete).is_err());
        let mut legacy = refs;
        legacy[0].as_object_mut().unwrap().remove("size");
        legacy[0].as_object_mut().unwrap().remove("sha256");
        assert_eq!(
            Turn::recover_attachments(dir.path(), &legacy).unwrap().0,
            staged.attachments
        );
    }

    /// A PNG of `width` x `height` as a data URL (structure only: no pixel is checked).
    pub(crate) fn png_url(width: u32, height: u32) -> String {
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |kind: &[u8], body: &[u8]| {
            data.extend_from_slice(&(body.len() as u32).to_be_bytes());
            data.extend_from_slice(kind);
            data.extend_from_slice(body);
            data.extend_from_slice(&[0; 4]);
        };
        let mut header = width.to_be_bytes().to_vec();
        header.extend_from_slice(&height.to_be_bytes());
        header.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(b"IHDR", &header);
        chunk(b"IDAT", &[0; 10]);
        chunk(b"IEND", &[]);
        format!(
            "data:image/png;base64,{}",
            orcharness_kernel_core::image::encode_base64(&data)
        )
    }

    /// A keyed admission is recovered under the limits it was admitted with: its files
    /// within theirs, its images within theirs, never summed under the files' limit.
    #[test]
    fn a_recovered_admission_counts_files_and_images_as_admission_did() {
        let dir = tempfile::tempdir().unwrap();
        let mut staged = Turn::mail();
        staged.attachments = vec![Attachment {
            name: "big.bin".into(),
            bytes: vec![7; MAX_BYTES - 1024 * 1024],
        }];
        // A PNG of 1.5 MiB: structure only, its IDAT padded.
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |kind: &[u8], body: &[u8]| {
            png.extend_from_slice(&(body.len() as u32).to_be_bytes());
            png.extend_from_slice(kind);
            png.extend_from_slice(body);
            png.extend_from_slice(&[0; 4]);
        };
        let mut header = 64u32.to_be_bytes().to_vec();
        header.extend_from_slice(&48u32.to_be_bytes());
        header.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(b"IHDR", &header);
        chunk(b"IDAT", &vec![0; 1536 * 1024]);
        chunk(b"IEND", &[]);
        staged.images = vec![ToolImage::check(png, "capture.png").unwrap()];
        let (refs, _) = staged.persist_inputs(dir.path(), "admission").unwrap();
        let (files, images) = Turn::recover_attachments(dir.path(), &refs).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(images.len(), 1);
    }

    #[test]
    fn staged_images_come_back_as_images_beside_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut staged = turn("x", vec![input("a.txt", "data:text/plain;base64,aGk=")]);
        staged.images = decode_images(vec![ImageInput {
            name: Some("capture.png".into()),
            content: png_url(64, 48),
        }])
        .unwrap();
        let (refs, _) = staged.persist_inputs(dir.path(), "admission").unwrap();
        assert_eq!(refs[1]["image"], true);
        let (files, images) = Turn::recover_attachments(dir.path(), &refs).unwrap();
        assert_eq!(files, staged.attachments);
        assert_eq!(images, staged.images);
        assert_eq!(images[0].label, "capture.png");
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
