//! Files joined to a message, as Kernel takes them (`kernel/host/src/attachments.rs`): written
//! in the session's folder, in `.orcharness-attachments`, which Git ignores, and listed after the
//! text. The model reads them with bash, and the images with `view_media`.

mod returned;
pub(crate) use returned::Manifest;

use crate::os;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{Error, ErrorKind, Read, Result as IoResult, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const DIR: &str = ".orcharness-attachments";
const MAX_FILES: usize = 20;
/// Decoded bytes of one message.
const MAX_BYTES: usize = 64 << 20;
const MAX_NAME_CHARS: usize = 120;
static BATCHES: AtomicU64 = AtomicU64::new(0);

pub struct Attachment {
    name: String,
    bytes: Vec<u8>,
    sha256: String,
}

/// `[{name, content}]`, each content a base64 `data:` URL. Nothing is written yet.
pub fn decode(inputs: &Value) -> Result<Vec<Attachment>, String> {
    let none = Vec::new();
    let inputs = match inputs {
        Value::Null => &none,
        Value::Array(inputs) => inputs,
        _ => return Err("attachments: a list is expected".into()),
    };
    if inputs.len() > MAX_FILES {
        return Err(format!("{MAX_FILES} attachments at most per message"));
    }
    let mut total = 0;
    let mut files = Vec::with_capacity(inputs.len());
    for (index, input) in inputs.iter().enumerate() {
        // Named by its place, never by what the client sent.
        let invalid = || format!("attachments[{index}].content: a base64 data: URL is expected");
        let url = input["content"].as_str().ok_or_else(invalid)?;
        // Bound the allocation before decoding, then count the padded final group exactly.
        if let Some((_, body)) = url.split_once(',')
            && body.len() > (MAX_BYTES - total).div_ceil(3) * 4
        {
            return Err(format!("the attachments are over {} MiB", MAX_BYTES >> 20));
        }
        let bytes = data_url(url).ok_or_else(invalid)?;
        total += bytes.len();
        if total > MAX_BYTES {
            return Err(format!("the attachments are over {} MiB", MAX_BYTES >> 20));
        }
        let name = safe_name(input["name"].as_str().unwrap_or_default());
        // Bind the receipt to the request before the session lock, never to a later disk read.
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        files.push(Attachment {
            name,
            bytes,
            sha256,
        });
    }
    Ok(files)
}

/// The prompt for the engine and the host's ordered proof for the editor.
pub fn join(
    folder: &Path,
    text: &str,
    files: &[Attachment],
) -> Result<(String, Vec<Value>), String> {
    if files.is_empty() {
        return Ok((text.to_owned(), Vec::new()));
    }
    let paths =
        store(folder, files).map_err(|error| format!("attachments not written: {error}"))?;
    let prompt = render(text, &paths);
    let manifest = files
        .iter()
        .zip(paths)
        .map(|(file, path)| {
            json!({
                "name":file.name, "path":path, "size":file.bytes.len(), "sha256":file.sha256,
            })
        })
        .collect();
    Ok((prompt, manifest))
}

/// The files a model that listens takes as they are, for `--sound` of the run.
pub fn sounds(files: &[Attachment], manifest: &[Value]) -> Vec<String> {
    let kept = files.iter().zip(manifest);
    kept.filter(|(file, _)| crate::sound::media_type(&file.name, &file.bytes).is_some())
        .filter_map(|(file, kept)| Some(format!("{}:{}", file.sha256, kept["path"].as_str()?)))
        .collect()
}

/// `data:audio/wav;base64,…` of one of them. A command may write in the work folder: only the
/// bytes the user sent go to the model.
pub fn sound(folder: &Path, (sha256, path): &(String, PathBuf)) -> Result<String, String> {
    let name = path.to_string_lossy();
    let changed = || format!("The recording {name} changed before it was sent. Send it again.");
    let mut options = OpenOptions::new();
    let mut bytes = Vec::new();
    os::nofollow(options.read(true))
        .open(folder.join(path))
        .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("The recording {name} cannot be read: {error}"))?;
    if format!("{:x}", Sha256::digest(&bytes)) != *sha256 {
        return Err(changed());
    }
    let media = crate::sound::media_type(&name, &bytes).ok_or_else(changed)?;
    Ok(format!(
        "data:{media};base64,{}",
        crate::proxy::base64(&bytes)
    ))
}

fn render(text: &str, paths: &[String]) -> String {
    let list: Vec<String> = paths.iter().map(|path| format!("- {path}")).collect();
    let (text, list) = (text.trim_end(), list.join("\n"));
    if text.is_empty() {
        format!("Look at the files attached by the user, in the task folder:\n{list}")
    } else {
        format!("{text}\n\nFiles attached by the user, in the task folder:\n{list}")
    }
}

/// Commands of earlier turns could write here: no link is followed and nothing is replaced.
/// None of this session runs meanwhile.
fn store(folder: &Path, files: &[Attachment]) -> IoResult<Vec<String>> {
    let root = folder.join(DIR);
    match fs::create_dir(&root) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    if !fs::symlink_metadata(&root)?.is_dir() {
        return Err(Error::other(format!("{DIR} is not a folder")));
    }
    match create(&root.join(".gitignore"), b"*\n") {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    let batch = format!(
        "{}-{}",
        crate::daemon::now_millis(),
        BATCHES.fetch_add(1, Ordering::Relaxed)
    );
    fs::create_dir(root.join(&batch))?;
    let mut paths: Vec<String> = Vec::with_capacity(files.len());
    for file in files {
        // Two files may share a name, up to its case on macOS: `2-name`, `3-name`…
        let mut name = file.name.clone();
        let mut index = 1;
        let path = loop {
            match create(&root.join(&batch).join(&name), &file.bytes) {
                Ok(()) => break format!("{DIR}/{batch}/{name}"),
                Err(error) if error.kind() == ErrorKind::AlreadyExists && index <= MAX_FILES => {
                    index += 1;
                    name = format!("{index}-{}", file.name);
                }
                Err(error) => return Err(error),
            }
        };
        paths.push(path);
    }
    Ok(paths)
}

fn create(path: &Path, bytes: &[u8]) -> IoResult<()> {
    let mut options = OpenOptions::new();
    os::nofollow(options.write(true).create_new(true))
        .open(path)?
        .write_all(bytes)
}

/// One path segment, whatever the client sent.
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
    let skipped = clean.chars().count().saturating_sub(MAX_NAME_CHARS);
    let clean: String = clean.chars().skip(skipped).collect();
    // Truncation can expose a leading dot or space. Saved names round-trip.
    let clean = clean.trim_matches([' ', '.']);
    if clean.is_empty() {
        "file".into()
    } else {
        clean.to_owned()
    }
}

fn data_url(url: &str) -> Option<Vec<u8>> {
    // What a `FileReader` may give for an empty file.
    if url == "data:" {
        return Some(Vec::new());
    }
    let (head, payload) = url.strip_prefix("data:")?.split_once(',')?;
    head.ends_with(";base64").then(|| base64(payload))?
}

/// Standard base64 with its padding, as a browser writes it; anything else is refused.
fn base64(text: &str) -> Option<Vec<u8>> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(4) {
        return None;
    }
    let body = text
        .strip_suffix(b"==")
        .or(text.strip_suffix(b"="))
        .unwrap_or(text);
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut held) = (0u32, 0);
    for byte in body {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(value);
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
            bits &= (1 << held) - 1;
        }
    }
    (bits == 0).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn folder(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("lh-att-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        path
    }

    /// A command, or another session of the folder, may replace the file before the turn sends it.
    #[test]
    fn a_sound_goes_as_the_user_sent_it_or_not_at_all() {
        let dir = folder("sound");
        let url = "data:audio/wav;base64,UklGRgQAAABXQVZF";
        let sent = json!([{"name": "a.wav", "content": url}, {"name": "b.txt", "content": url}]);
        let files = decode(&sent).unwrap();
        let (_, manifest) = join(&dir, "", &files).unwrap();
        let named = sounds(&files, &manifest);
        assert_eq!(named.len(), 1, "{named:?}");
        let (sha256, path) = named[0].split_once(':').unwrap();
        let kept = (sha256.to_owned(), PathBuf::from(path));
        assert_eq!(sound(&dir, &kept).unwrap(), url);

        let file = dir.join(path);
        fs::write(&file, b"RIFF\x04\0\0\0WAVE another").unwrap();
        let changed = sound(&dir, &kept).unwrap_err();
        assert!(changed.contains("changed before it was sent"), "{changed}");
        fs::remove_file(&file).unwrap();
        #[cfg(unix)]
        {
            // Even to the same bytes: a link is not the file the user sent.
            fs::write(dir.join("secret"), b"RIFF\x04\0\0\0WAVE").unwrap();
            std::os::unix::fs::symlink(dir.join("secret"), &file).unwrap();
            assert!(sound(&dir, &kept).unwrap_err().contains("cannot be read"));
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn files_are_written_beside_the_project_and_named_in_the_message() {
        let dir = folder("write");
        let all: Vec<u8> = (0..=255).collect();
        let files = decode(&json!([
            {"name": "../a b.bin", "content": format!("data:x/y;base64,{}", crate::proxy::base64(&all))},
            {"name": "a b.bin", "content": "data:text/plain;base64,aGk="},
            {"name": "", "content": "data:"},
        ]))
        .unwrap();
        let (message, manifest) = join(&dir, "Read \n", &files).unwrap();
        assert_eq!(manifest.len(), 3);
        let (text, list) = message
            .split_once("\n\nFiles attached by the user, in the task folder:\n")
            .unwrap();
        assert_eq!(text, "Read");
        let paths: Vec<&str> = list
            .lines()
            .map(|line| line.strip_prefix("- ").unwrap())
            .collect();
        assert!(paths[0].starts_with(".orcharness-attachments/") && paths[0].ends_with("/a b.bin"));
        assert!(paths[1].ends_with("/2-a b.bin") && paths[2].ends_with("/file"));
        assert_eq!(fs::read(dir.join(paths[0])).unwrap(), all);
        assert_eq!(fs::read(dir.join(paths[1])).unwrap(), b"hi");
        assert_eq!(fs::read(dir.join(DIR).join(".gitignore")).unwrap(), b"*\n");
        let (alone, _) = join(&dir, "", &files[1..2]).unwrap();
        assert!(
            alone.starts_with("Look at the files attached by the user, in the task folder:\n- ")
        );
        assert_eq!(
            join(&dir, "As is \n", &[]).unwrap(),
            ("As is \n".into(), vec![])
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_bad_file_or_a_link_in_place_of_the_folder_is_refused() {
        for content in [
            "hi",
            "data:text/plain,hi",
            "data:x;base64,a",
            "data:x;base64,aGl=",
            "data:x;base64,a-k=",
        ] {
            let refused = decode(&json!([{"name": "secret.txt", "content": content}]));
            let error = refused.err().expect(content);
            assert!(error.starts_with("attachments[0].content") && !error.contains("secret"));
        }
        let many: Vec<Value> = (0..21)
            .map(|_| json!({"name": "a", "content": "data:"}))
            .collect();
        assert!(decode(&json!(many)).is_err());
        let (dir, elsewhere) = (folder("link"), folder("elsewhere"));
        os::link(&elsewhere, &dir.join(DIR)).unwrap();
        let files = decode(&json!([{"name": "a", "content": "data:"}])).unwrap();
        assert!(
            join(&dir, "x", &files)
                .unwrap_err()
                .contains("not a folder")
        );
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
        fs::remove_dir_all(elsewhere).unwrap();
    }
}
